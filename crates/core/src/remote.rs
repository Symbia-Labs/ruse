//! Live control of a running plugin from outside its host.
//!
//! A host such as DaVinci Resolve gives an agent no way to reach a plugin's parameters.
//! So each running instance listens on its own port on 127.0.0.1 and writes a small file
//! that says where: `~/Library/Application Support/RUSE/instances/<pid>-<port>.json` with
//! the plugin, the host process, the port and a token. The file is readable only by its
//! owner, and every request must carry the token.
//!
//! The protocol is one JSON request per line, one JSON reply per line:
//!
//! - `{"token": "...", "op": "get"}`: the parameters with their values (the same
//!   description an MCP client reads), plus the instance's label.
//! - `{"token": "...", "op": "set", "values": {"freq": 120, "type": "bell", "on": true}}`:
//!   writes knobs in their units, choices by name or index, toggles as true or false,
//!   through the control-side write path, then replies with the values read back.
//!   `"channel": n` writes one channel of per-channel parameters.
//! - `{"token": "...", "op": "label", "label": "Kick"}`: names the instance (for example
//!   after its track), kept in its file so the next reader can find it.
//!
//! Nothing here touches the audio thread: writes go through `ParamSet::set_plain_ch`,
//! which the plugin reads at its next block. The listener stops, and the file goes, when
//! the instance is dropped.

use crate::json::describe_params;
use crate::param::{Kind, ParamSet};
use crate::plugin::Extension;
use crate::value::{parse, Json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Who the instance is, written to its file.
#[derive(Clone, Debug)]
pub struct Identity {
    /// The plugin's name, such as "channel-eq".
    pub plugin: String,
    /// "au" or "clap".
    pub format: &'static str,
}

/// Called after a write from outside, with the parameter's index in the set and the
/// channel written (None for all). A format wrapper uses it to tell the host the value
/// changed, so the host keeps it: Resolve saves the values it was told about, not the
/// plugin's own.
pub type OnSet = Box<dyn Fn(usize, Option<usize>) + Send + Sync>;

/// A running instance's listener. Dropping it stops the listener and removes the file.
pub struct Remote {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<TcpListener>>,
    file: PathBuf,
    pub port: u16,
}

/// Where instances list themselves. `RUSE_INSTANCES` overrides it (tests, a second user).
pub fn directory() -> PathBuf {
    if let Some(d) = std::env::var_os("RUSE_INSTANCES").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    home.join("Library/Application Support/RUSE/instances")
}

fn token() -> String {
    let mut b = [0u8; 16];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_ok();
    if !ok {
        // No /dev/urandom: mix the clock, the process and an address. The file's
        // permissions are the real guard; the token keeps out other users' processes.
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let x = t ^ ((std::process::id() as u128) << 64) ^ (&b as *const _ as usize as u128);
        b.copy_from_slice(&x.to_le_bytes());
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn host_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

fn write_private(path: &PathBuf, text: &str) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)?.write_all(text.as_bytes())
}

struct Card {
    id: String,
    identity: Identity,
    port: u16,
    token: String,
    label: String,
}

impl Card {
    /// What the file holds: the reply's card plus the token.
    fn file_json(&self) -> Json {
        let mut j = self.json();
        if let Json::Obj(o) = &mut j {
            o.push(("token".to_string(), Json::str(self.token.clone())));
        }
        j
    }

    /// What a reply shows: never the token, so it stays out of an agent's context and logs.
    fn json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::str(self.id.clone())),
            ("plugin", Json::str(self.identity.plugin.clone())),
            ("format", Json::str(self.identity.format)),
            ("host", Json::str(host_name())),
            ("pid", Json::Num(std::process::id() as f64)),
            ("port", Json::Num(self.port as f64)),
            ("label", Json::str(self.label.clone())),
        ])
    }
}

impl Remote {
    /// Starts listening for this instance. Returns None, and the plugin runs as before,
    /// when the port or the file can't be made. `RUSE_REMOTE=0` turns it off.
    pub fn start(params: ParamSet, identity: Identity) -> Option<Remote> {
        Remote::start_with(params, identity, None)
    }

    /// As `start`, calling `on_set` after each value written from outside.
    pub fn start_with(params: ParamSet, identity: Identity, on_set: Option<OnSet>) -> Option<Remote> {
        Remote::start_full(params, identity, on_set, None)
    }

    /// As `start_with`, passing requests with any other `op` to the plugin's extension.
    pub fn start_full(params: ParamSet, identity: Identity, on_set: Option<OnSet>, ext: Option<Arc<dyn Extension>>) -> Option<Remote> {
        if std::env::var("RUSE_REMOTE").is_ok_and(|v| v == "0") {
            return None;
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
        listener.set_nonblocking(true).ok()?;
        let port = listener.local_addr().ok()?.port();
        let dir = directory();
        std::fs::create_dir_all(&dir).ok()?;
        // The port, not a counter: every plugin is a library with its own statics, so two
        // plugins in one host would count the same numbers and overwrite each other's file.
        // The system gives a port to one listener at a time.
        let id = format!("{}-{port}", std::process::id());
        let file = dir.join(format!("{id}.json"));
        let card = Arc::new(Mutex::new(Card { id, identity, port, token: token(), label: String::new() }));
        write_private(&file, &card.lock().ok()?.file_json().pretty()).ok()?;
        let stop = Arc::new(AtomicBool::new(false));
        let (stop2, file2) = (stop.clone(), file.clone());
        let thread = std::thread::Builder::new()
            .name("ruse-remote".into())
            .spawn(move || serve(listener, params, card, file2, stop2, on_set, ext))
            .ok()?;
        Some(Remote { stop, thread: Some(thread), file, port })
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // The listener comes back from the thread and closes after the file is gone. Closed
        // sooner, its port could go to a new instance, whose file has this same name.
        let _listener = self.thread.take().and_then(|t| t.join().ok());
        let _ = std::fs::remove_file(&self.file);
    }
}

struct Hooks {
    on_set: Option<OnSet>,
    ext: Option<Arc<dyn Extension>>,
}

fn serve(listener: TcpListener, params: ParamSet, card: Arc<Mutex<Card>>, file: PathBuf, stop: Arc<AtomicBool>, on_set: Option<OnSet>, ext: Option<Arc<dyn Extension>>) -> TcpListener {
    let hooks = Hooks { on_set, ext };
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                // One client at a time, briefly: a request is a line and its reply.
                let _ = talk(stream, &params, &card, &file, &stop, &hooks);
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    listener
}

fn talk(stream: TcpStream, params: &ParamSet, card: &Mutex<Card>, file: &PathBuf, stop: &AtomicBool, hooks: &Hooks) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_millis(100)))?;
    let mut out = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    while !stop.load(Ordering::Relaxed) {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return Ok(()),
            Ok(_) => {
                let reply = answer(line.trim(), params, card, file, hooks);
                out.write_all(reply.compact().as_bytes())?;
                out.write_all(b"\n")?;
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn error(msg: impl Into<String>) -> Json {
    Json::obj(vec![("ok", Json::Bool(false)), ("error", Json::str(msg))])
}

/// Answers one request line.
fn answer(line: &str, params: &ParamSet, card: &Mutex<Card>, file: &PathBuf, hooks: &Hooks) -> Json {
    let Ok(req) = parse(line) else { return error("a request is one JSON object per line") };
    let Ok(mut c) = card.lock() else { return error("instance is shutting down") };
    if req.get("token").and_then(Json::as_str) != Some(c.token.as_str()) {
        return error("wrong or missing token; read it from the instance's file");
    }
    let state = |c: &Card| {
        let described = parse(&describe_params(params)).unwrap_or(Json::Null);
        Json::obj(vec![("ok", Json::Bool(true)), ("instance", c.json()), ("state", described)])
    };
    match req.get("op").and_then(Json::as_str) {
        Some("get") => state(&c),
        Some("label") => {
            let Some(l) = req.get("label").and_then(Json::as_str) else { return error("label is required") };
            c.label = l.to_string();
            let _ = write_private(file, &c.file_json().pretty());
            state(&c)
        }
        Some("set") => {
            let Some(Json::Obj(values)) = req.get("values") else { return error("values is an object of parameter id to value") };
            let channel = req.get("channel").and_then(Json::as_f64).map(|n| n as usize);
            let mut errors = Vec::new();
            for (id, v) in values {
                match plain_value(params, id, v).and_then(|plain| params.set_plain_ch(id, channel, plain)) {
                    Ok(_) => {
                        if let (Some(f), Some(i)) = (hooks.on_set.as_ref(), params.iter().position(|p| p.info().id == id.as_str())) {
                            f(i, channel);
                        }
                    }
                    Err(e) => errors.push(Json::str(e)),
                }
            }
            let mut reply = state(&c);
            if !errors.is_empty() {
                if let Json::Obj(o) = &mut reply {
                    o[0].1 = Json::Bool(false);
                    o.push(("errors".to_string(), Json::Arr(errors)));
                }
            }
            reply
        }
        Some(op) => match hooks.ext.as_ref().and_then(|e| e.handle(op, &req)) {
            Some(reply) => reply,
            None => error(format!("op is get, set or label, not '{op}'")),
        },
        None => error("op is get, set or label"),
    }
}

/// A request's value as the parameter's plain value: a number in its units, a choice by
/// name or index, a toggle as a bool.
fn plain_value(params: &ParamSet, id: &str, v: &Json) -> Result<f32, String> {
    let p = params.by_id(id).ok_or_else(|| format!("no parameter with id '{id}'"))?;
    let info = p.info();
    let n = match (v, info.kind) {
        (Json::Num(n), _) => *n as f32,
        (Json::Bool(b), Kind::Toggle) => *b as u8 as f32,
        (Json::Str(s), Kind::Choice) => info
            .choices
            .iter()
            .position(|c| c.eq_ignore_ascii_case(s))
            .ok_or_else(|| format!("'{id}' is one of {}", info.choices.join(", ")))? as f32,
        (Json::Str(s), Kind::Toggle) => match s.as_str() {
            "on" | "true" => 1.0,
            "off" | "false" => 0.0,
            _ => return Err(format!("'{id}' is on or off")),
        },
        _ => return Err(format!("'{id}' takes a number{}", if info.kind == Kind::Choice { " or a choice's name" } else { "" })),
    };
    if !n.is_finite() {
        return Err(format!("'{id}' needs a finite number"));
    }
    if info.kind != Kind::Choice && info.kind != Kind::Toggle && (n < info.min || n > info.max) {
        return Err(format!("'{id}' is {} to {} {}, not {n}", info.min, info.max, info.unit));
    }
    Ok(n)
}

// ---- the client side: finding running instances and talking to them ----

/// A running instance as its file lists it.
#[derive(Clone, Debug)]
pub struct Listed {
    pub id: String,
    pub plugin: String,
    pub format: String,
    pub host: String,
    pub pid: u32,
    pub port: u16,
    pub label: String,
    token: String,
}

impl Listed {
    pub fn json(&self) -> Json {
        Json::obj(vec![
            ("id", Json::str(self.id.clone())),
            ("plugin", Json::str(self.plugin.clone())),
            ("format", Json::str(self.format.clone())),
            ("host", Json::str(self.host.clone())),
            ("pid", Json::Num(self.pid as f64)),
            ("label", Json::str(self.label.clone())),
        ])
    }

    /// Sends one request (the token is added) and returns the reply.
    pub fn request(&self, mut req: Json) -> Result<Json, String> {
        if let Json::Obj(o) = &mut req {
            o.retain(|(k, _)| k != "token");
            o.push(("token".to_string(), Json::str(self.token.clone())));
        }
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], self.port));
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500))
            .map_err(|e| format!("instance {} isn't answering: {e}", self.id))?;
        s.set_read_timeout(Some(Duration::from_secs(30))).map_err(|e| e.to_string())?;
        s.write_all(format!("{}\n", req.compact()).as_bytes()).map_err(|e| e.to_string())?;
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).map_err(|e| format!("no reply from instance {}: {e}", self.id))?;
        parse(line.trim())
    }
}

/// Every instance whose file is in the directory and whose listener answers. Files left
/// by a host that quit or crashed are removed.
pub fn instances() -> Vec<Listed> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir(directory()) else { return out };
    for e in dir.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let Some(card) = std::fs::read_to_string(&path).ok().and_then(|t| parse(&t).ok()) else { continue };
        let s = |k: &str| card.get(k).and_then(Json::as_str).unwrap_or("").to_string();
        let n = |k: &str| card.get(k).and_then(Json::as_f64).unwrap_or(0.0);
        let l = Listed { id: s("id"), plugin: s("plugin"), format: s("format"), host: s("host"), pid: n("pid") as u32, port: n("port") as u16, label: s("label"), token: s("token") };
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], l.port));
        if l.port == 0 || TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err() {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        out.push(l);
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Finds one instance by its id, its label, or its plugin's name when only one is running.
pub fn find(which: &str) -> Result<Listed, String> {
    let all = instances();
    let w = which.trim();
    let named = |f: &dyn Fn(&Listed) -> bool| all.iter().filter(|l| f(l)).cloned().collect::<Vec<_>>();
    for found in [
        named(&|l| l.id == w),
        named(&|l| !l.label.is_empty() && l.label.eq_ignore_ascii_case(w)),
        named(&|l| l.plugin.eq_ignore_ascii_case(w)),
    ] {
        match found.len() {
            0 => continue,
            1 => return Ok(found[0].clone()),
            n => {
                return Err(format!(
                    "{n} running instances match '{w}': {}. Name one by id, or label them",
                    found.iter().map(|l| l.id.clone()).collect::<Vec<_>>().join(", ")
                ))
            }
        }
    }
    Err(if all.is_empty() {
        "no RUSE plugin is running in a host".to_string()
    } else {
        format!("no running instance is '{w}'; running: {}", all.iter().map(|l| format!("{} ({})", l.id, l.plugin)).collect::<Vec<_>>().join(", "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::param::ParamInfo;

    const CHOICES: &[&str] = &["bell", "shelf"];

    fn set() -> ParamSet {
        ParamSet::new(&[
            ParamInfo::knob("gain", "Gain", "dB", -12.0, 12.0, 0.0),
            ParamInfo::choice("shape", "Shape", CHOICES, 0),
        ])
    }

    fn ask(stream: &mut TcpStream, req: &str) -> Json {
        stream.write_all(req.as_bytes()).unwrap();
        stream.write_all(b"\n").unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
        parse(line.trim()).unwrap()
    }

    #[test]
    fn a_running_instance_is_listed_set_and_read_back() {
        let dir = std::env::temp_dir().join(format!("ruse-remote-test-{}", std::process::id()));
        std::env::set_var("RUSE_INSTANCES", &dir);
        let params = set();
        let told = Arc::new(Mutex::new(Vec::new()));
        let t2 = told.clone();
        let remote = Remote::start_with(
            params.clone(),
            Identity { plugin: "test-eq".into(), format: "au" },
            Some(Box::new(move |i, ch| t2.lock().unwrap().push((i, ch)))),
        )
        .expect("starts");

        // The file lists it, privately.
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(files.len(), 1);
        // Named by its port, which no other plugin library in the process can hold.
        let name = format!("{}-{}", std::process::id(), remote.port);
        assert_eq!(files[0].file_stem().and_then(|f| f.to_str()), Some(name.as_str()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&files[0]).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let card = parse(&std::fs::read_to_string(&files[0]).unwrap()).unwrap();
        assert_eq!(card.get("id").and_then(Json::as_str), Some(name.as_str()));
        assert_eq!(card.get("plugin").and_then(Json::as_str), Some("test-eq"));
        assert_eq!(card.get("port").and_then(Json::as_f64), Some(remote.port as f64));
        let tok = card.get("token").and_then(Json::as_str).unwrap().to_string();

        let mut s = TcpStream::connect(("127.0.0.1", remote.port)).unwrap();
        let bad = ask(&mut s, r#"{"token":"nope","op":"get"}"#);
        assert_eq!(bad.get("ok").and_then(Json::as_bool), Some(false));

        let r = ask(&mut s, &format!(r#"{{"token":"{tok}","op":"set","values":{{"gain":-3.5,"shape":"shelf"}}}}"#));
        assert_eq!(r.get("ok").and_then(Json::as_bool), Some(true), "{}", r.compact());
        assert_eq!(params.by_id("gain").unwrap().get(), -3.5);
        assert_eq!(params.by_id("shape").unwrap().get(), 1.0);
        assert_eq!(*told.lock().unwrap(), vec![(0, None), (1, None)], "the wrapper is told, to tell the host");
        assert!(!r.compact().contains(&tok), "replies never carry the token");

        let r = ask(&mut s, &format!(r#"{{"token":"{tok}","op":"set","values":{{"gain":40}}}}"#));
        assert_eq!(r.get("ok").and_then(Json::as_bool), Some(false));
        assert_eq!(params.by_id("gain").unwrap().get(), -3.5);

        let r = ask(&mut s, &format!(r#"{{"token":"{tok}","op":"label","label":"Kick"}}"#));
        assert_eq!(r.get("instance").and_then(|i| i.get("label")).and_then(Json::as_str), Some("Kick"));
        let card = parse(&std::fs::read_to_string(&files[0]).unwrap()).unwrap();
        assert_eq!(card.get("label").and_then(Json::as_str), Some("Kick"));
        drop(s);

        // The client side finds it by label and plugin, and talks to it.
        let found = find("kick").unwrap();
        assert_eq!(found.plugin, "test-eq");
        assert_eq!(find("test-eq").unwrap().id, found.id);
        let r = found.request(parse(r#"{"op":"set","values":{"gain":6}}"#).unwrap()).unwrap();
        assert_eq!(r.get("ok").and_then(Json::as_bool), Some(true));
        assert_eq!(params.by_id("gain").unwrap().get(), 6.0);

        drop(remote);
        assert!(instances().is_empty());
        assert!(!files[0].exists(), "the file goes with the instance");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
