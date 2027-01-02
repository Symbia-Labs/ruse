//! Live control of a running plugin from outside its host.
//!
//! A host such as DaVinci Resolve gives an agent no way to reach a plugin's parameters.
//! So each running instance listens on its own port on 127.0.0.1 and writes a small file
//! that says where: `~/Library/Application Support/RUSE/instances/<pid>-<port>.json` with
//! the plugin, the host process, the port and a token. The file is readable only by its
//! owner, and every request must carry the token.
//!
//! Some hosts run a plugin in a sandbox that refuses a listening port: Logic's Audio Unit
//! process is one. The instance then listens on a Unix socket, `<pid>-s<n>.sock`, and its file
//! is `<pid>-s<n>.card`, with the socket's path in place of a port. It isn't named `.json`,
//! because readers older than it delete a `.json` file whose port doesn't answer.
//! When neither way works, the reason goes to `live-control.log` beside the folder.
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
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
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
    thread: Option<JoinHandle<Listener>>,
    file: PathBuf,
    socket: Option<PathBuf>,
    ext: Option<Arc<dyn Extension>>,
    /// The port, or 0 for an instance that listens on a Unix socket.
    pub port: u16,
}

/// What an instance listens on.
enum Listener {
    Tcp(TcpListener),
    #[cfg(unix)]
    Unix(UnixListener),
}

/// One connection, of either kind.
enum Stream {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(UnixStream),
}

impl Listener {
    /// A free port on 127.0.0.1, which the system gives to one listener at a time.
    fn tcp() -> std::io::Result<(Listener, u16)> {
        let l = TcpListener::bind(("127.0.0.1", 0))?;
        l.set_nonblocking(true)?;
        let port = l.local_addr()?.port();
        Ok((Listener::Tcp(l), port))
    }

    /// A socket of this process's own in `dir`, with its id. Two plugins in one host are two
    /// libraries, so the socket file, which only one of them can create, decides the number.
    #[cfg(unix)]
    fn unix(dir: &Path) -> std::io::Result<(Listener, String, PathBuf)> {
        use std::os::unix::fs::PermissionsExt;
        for n in 0..10_000 {
            let id = format!("{}-s{n}", std::process::id());
            let path = dir.join(format!("{id}.sock"));
            match UnixListener::bind(&path) {
                Ok(l) => {
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
                    l.set_nonblocking(true)?;
                    return Ok((Listener::Unix(l), id, path));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {}
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::other("no free socket name"))
    }

    fn accept(&self) -> std::io::Result<Stream> {
        match self {
            Listener::Tcp(l) => l.accept().map(|(s, _)| Stream::Tcp(s)),
            #[cfg(unix)]
            Listener::Unix(l) => l.accept().map(|(s, _)| Stream::Unix(s)),
        }
    }
}

impl Stream {
    fn read_timeout(&self, limit: Duration) -> std::io::Result<()> {
        match self {
            Stream::Tcp(s) => s.set_nonblocking(false).and_then(|_| s.set_read_timeout(Some(limit))),
            #[cfg(unix)]
            Stream::Unix(s) => s.set_nonblocking(false).and_then(|_| s.set_read_timeout(Some(limit))),
        }
    }

    fn another(&self) -> std::io::Result<Stream> {
        Ok(match self {
            Stream::Tcp(s) => Stream::Tcp(s.try_clone()?),
            #[cfg(unix)]
            Stream::Unix(s) => Stream::Unix(s.try_clone()?),
        })
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Tcp(s) => s.read(buf),
            #[cfg(unix)]
            Stream::Unix(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Tcp(s) => s.write(buf),
            #[cfg(unix)]
            Stream::Unix(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Tcp(s) => s.flush(),
            #[cfg(unix)]
            Stream::Unix(s) => s.flush(),
        }
    }
}

/// Says why an instance has no live control, since a plugin in a host has nowhere else to say it.
fn log_failure(why: &str) {
    let dir = directory();
    let Some(dir) = dir.parent() else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("live-control.log")) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = writeln!(f, "{t} [{} {}] {why}", std::process::id(), host_name());
    }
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
    socket: Option<PathBuf>,
    token: String,
    label: String,
}

impl Card {
    /// What the file holds: the reply's card plus the token.
    fn file_json(&self) -> Json {
        let mut j = self.json();
        if let Json::Obj(o) = &mut j {
            if let Some(path) = &self.socket {
                o.push(("socket".to_string(), Json::str(path.to_string_lossy())));
            }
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
        match Remote::listen(params, identity, on_set, ext, Listener::tcp()) {
            Ok(r) => Some(r),
            Err(why) => {
                log_failure(&format!("no live control: {why}"));
                None
            }
        }
    }

    /// Starts on the port, or on a Unix socket when the host's sandbox refused one.
    fn listen(
        params: ParamSet,
        identity: Identity,
        on_set: Option<OnSet>,
        ext: Option<Arc<dyn Extension>>,
        tcp: std::io::Result<(Listener, u16)>,
    ) -> Result<Remote, String> {
        let dir = directory();
        std::fs::create_dir_all(&dir).map_err(|e| format!("could not make {}: {e}", dir.display()))?;
        // The port, not a counter: every plugin is a library with its own statics, so two
        // plugins in one host would count the same numbers and overwrite each other's file.
        let (listener, id, port, socket) = match tcp {
            Ok((l, port)) => (l, format!("{}-{port}", std::process::id()), port, None),
            #[cfg(unix)]
            Err(e) => {
                let (l, id, path) = Listener::unix(&dir).map_err(|u| format!("no port ({e}) and no socket ({u})"))?;
                (l, id, 0, Some(path))
            }
            #[cfg(not(unix))]
            Err(e) => return Err(format!("no port: {e}")),
        };
        let file = dir.join(format!("{id}.{}", if socket.is_some() { "card" } else { "json" }));
        let text;
        let card = {
            let c = Card { id, identity, port, socket: socket.clone(), token: token(), label: String::new() };
            text = c.file_json().pretty();
            Arc::new(Mutex::new(c))
        };
        let stop = Arc::new(AtomicBool::new(false));
        let (stop2, file2) = (stop.clone(), file.clone());
        let hooks = Hooks { on_set, ext: ext.clone() };
        let started = write_private(&file, &text).map_err(|e| format!("could not write {}: {e}", file.display())).and_then(|_| {
            std::thread::Builder::new()
                .name("ruse-remote".into())
                .spawn(move || serve(listener, params, card, file2, stop2, hooks))
                .map_err(|e| format!("could not start its thread: {e}"))
        });
        match started {
            Ok(thread) => Ok(Remote { stop, thread: Some(thread), file, socket, ext, port }),
            Err(e) => {
                let _ = std::fs::remove_file(&file);
                if let Some(s) = &socket {
                    let _ = std::fs::remove_file(s);
                }
                Err(e)
            }
        }
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // The thread may be inside a request that waits for this very thread.
        if let Some(e) = &self.ext {
            e.closing();
        }
        // The listener comes back from the thread and closes after the file is gone. Closed
        // sooner, its port could go to a new instance, whose file has this same name.
        let _listener = self.thread.take().and_then(|t| t.join().ok());
        let _ = std::fs::remove_file(&self.file);
        if let Some(s) = &self.socket {
            let _ = std::fs::remove_file(s);
        }
    }
}

struct Hooks {
    on_set: Option<OnSet>,
    ext: Option<Arc<dyn Extension>>,
}

fn serve(listener: Listener, params: ParamSet, card: Arc<Mutex<Card>>, file: PathBuf, stop: Arc<AtomicBool>, hooks: Hooks) -> Listener {
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok(stream) => {
                // One client at a time, briefly: a request is a line and its reply.
                let _ = talk(stream, &params, &card, &file, &stop, &hooks);
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    listener
}

fn talk(stream: Stream, params: &ParamSet, card: &Mutex<Card>, file: &PathBuf, stop: &AtomicBool, hooks: &Hooks) -> std::io::Result<()> {
    stream.read_timeout(Duration::from_millis(100))?;
    let mut out = stream.another()?;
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
    /// 0 for an instance that listens on `socket`.
    pub port: u16,
    /// The Unix socket of an instance whose host allows no port.
    pub socket: Option<PathBuf>,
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

    fn connect(&self, limit: Duration) -> std::io::Result<Stream> {
        match &self.socket {
            #[cfg(unix)]
            Some(path) => UnixStream::connect(path).map(Stream::Unix),
            _ if self.port == 0 => Err(std::io::ErrorKind::NotFound.into()),
            _ => TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], self.port)), limit).map(Stream::Tcp),
        }
    }

    /// Sends one request (the token is added) and returns the reply.
    pub fn request(&self, mut req: Json) -> Result<Json, String> {
        if let Json::Obj(o) = &mut req {
            o.retain(|(k, _)| k != "token");
            o.push(("token".to_string(), Json::str(self.token.clone())));
        }
        let mut s = self.connect(Duration::from_millis(500)).map_err(|e| format!("instance {} isn't answering: {e}", self.id))?;
        s.read_timeout(Duration::from_secs(30)).map_err(|e| e.to_string())?;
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
        if !matches!(path.extension().and_then(|x| x.to_str()), Some("json" | "card")) {
            continue;
        }
        let Some(card) = std::fs::read_to_string(&path).ok().and_then(|t| parse(&t).ok()) else { continue };
        let s = |k: &str| card.get(k).and_then(Json::as_str).unwrap_or("").to_string();
        let n = |k: &str| card.get(k).and_then(Json::as_f64).unwrap_or(0.0);
        let l = Listed { id: s("id"), plugin: s("plugin"), format: s("format"), host: s("host"), pid: n("pid") as u32, port: n("port") as u16, socket: card.get("socket").and_then(Json::as_str).map(PathBuf::from), label: s("label"), token: s("token") };
        if l.connect(Duration::from_millis(200)).is_err() {
            let _ = std::fs::remove_file(&path);
            // Only the socket beside the file, whatever the file says.
            if l.socket.is_some() {
                let _ = std::fs::remove_file(path.with_extension("sock"));
            }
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

    /// The folder is named by an environment variable, so the tests that use it take turns.
    static TURN: Mutex<()> = Mutex::new(());

    /// Where the host's sandbox refuses a port, as Logic's Audio Unit process does, the instance
    /// is found and set through its socket, and closing it takes both files away.
    #[cfg(unix)]
    #[test]
    fn an_instance_without_a_port_listens_on_a_socket() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("ruse-sock-{}", std::process::id()));
        std::env::set_var("RUSE_INSTANCES", &dir);
        let refused = || Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        let start = |name: &str| {
            let params = set();
            let r = Remote::listen(params.clone(), Identity { plugin: name.into(), format: "au" }, None, None, refused()).expect("starts");
            (params, r)
        };
        let (a, first) = start("one");
        let (b, second) = start("two");
        let ids: Vec<String> = instances().into_iter().map(|l| l.id).collect();
        assert_eq!(ids, [format!("{}-s0", std::process::id()), format!("{}-s1", std::process::id())]);
        // A reader that knows only ports skips it, and so doesn't delete it.
        assert!(std::fs::read_dir(&dir).unwrap().flatten().all(|e| e.path().extension().unwrap() != "json"));
        for name in [format!("{}-s0.sock", std::process::id()), format!("{}-s0.card", std::process::id())] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let r = find("two").unwrap().request(parse(r#"{"op":"set","values":{"gain":-4}}"#).unwrap()).unwrap();
        assert_eq!(r.get("ok").and_then(Json::as_bool), Some(true), "{}", r.compact());
        assert_eq!((a.by_id("gain").unwrap().get(), b.by_id("gain").unwrap().get()), (0.0, -4.0));
        assert!(find("one").unwrap().request(parse(r#"{"op":"label","label":"Kick"}"#).unwrap()).is_ok());
        assert_eq!(find("kick").unwrap().plugin, "one");
        drop((first, second));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "the files go with the instances");

        // What a crashed host leaves is cleared, and its number used again.
        drop(UnixListener::bind(dir.join("1-s0.sock")).unwrap());
        std::fs::write(dir.join("1-s0.card"), format!(r#"{{"id":"1-s0","socket":"{}"}}"#, dir.join("1-s0.sock").display())).unwrap();
        assert!(instances().is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_running_instance_is_listed_set_and_read_back() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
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
