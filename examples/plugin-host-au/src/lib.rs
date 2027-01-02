//! Plugin Host: runs another Audio Unit inside a RUSE plugin.
//!
//! Resolve and other hosts give an agent no way to set an effect's parameters. Put Plugin Host
//! in the insert instead, load the effect into it over live control, and the agent reaches every
//! parameter of that effect by name. The host saves Plugin Host's state with the project, and
//! that state carries the inner effect and its whole state, so the project reopens as it was.
//!
//! Live-control requests, beside get, set and label:
//!
//! | op | request | reply |
//! |---|---|---|
//! | `units` | `{"op":"units","match":"eq"}` | installed effects |
//! | `load` | `{"op":"load","unit":"AUNBandEQ"}` | the loaded effect and its parameters |
//! | `unload` | `{"op":"unload"}` | |
//! | `show` | `{"op":"show"}` | opens the effect's own window beside the host |
//! | `hide` | `{"op":"hide"}` | closes it |
//! | `chooser` | `{"op":"chooser"}` | the loaded effect and whether it is bypassed, for the window |
//! | `bypass` | `{"op":"bypass","on":true}` | passes the audio around the effect |
//! | `loaded` | `{"op":"loaded"}` | the loaded effect, or null |
//! | `params` | `{"op":"params"}` | each parameter with its value |
//! | `inner_get` | `{"op":"inner_get","param":"Gain 1"}` | the value |
//! | `inner_set` | `{"op":"inner_set","param":"Gain 1","value":-3}` | the value read back |
//!
//! A person uses the window the host opens for Plugin Host: a searchable list of the installed
//! effects, and buttons to load one, open its window, bypass it and remove it. The window sends
//! the same requests (`ruse_au`'s chooser).
//!
//! Everything that touches the loaded effect, apart from its audio, runs on the host's main thread
//! (`on_main`). Many effects take the thread that opens them as their window's thread, and one
//! opened on another thread can hang the host when its window opens.
//!
//! Audio Units exist on macOS only, so the crate is empty elsewhere.
#![cfg(target_os = "macos")]

use ruse_au::host::{self, Hosted, ParamDesc, Slot, UnitInfo};
use ruse_au::main_thread::{self, Missed, Wait};
use ruse_core::value::Json;
use ruse_core::{BusInfo, Channels, Extension, Layout, ParamInfo, ParamSet, Plugin, ProcessContext, Setup};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

const LAYOUT: Layout = Layout {
    inputs: &[BusInfo {
        name: "Main",
        channels: Channels::Range { min: 1, max: host::MAX_CHANNELS as u32 },
    }],
    outputs: &[BusInfo {
        name: "Main",
        channels: Channels::SameAsInput,
    }],
};

const PARAMS: &[ParamInfo] = &[
    ParamInfo::toggle("bypass", "Bypass", false),
    // Names this instance's state file. Every host saves parameter values, and some (Resolve)
    // save little else, so the effect's state also lives in a file this number names.
    ParamInfo {
        description: "Names this instance's saved state. Leave it as it is.",
        ..ParamInfo::knob("slot", "Slot", "", 0.0, MAX_SLOT, 0.0)
    },
];

/// The largest whole number a 32-bit float holds exactly.
const MAX_SLOT: f32 = 16_777_215.0;

/// This plugin's own codes. It won't load itself.
const OWN_CODES: &str = "aufx Phst Symb";

pub struct PluginHost {
    params: ParamSet,
    slot: Arc<Slot>,
    control: Arc<Control>,
}

impl Default for PluginHost {
    fn default() -> Self {
        let slot = Arc::new(Slot::default());
        let params = ParamSet::new(PARAMS);
        params.at(1).set(new_slot_number() as f32);
        let control = Arc::new_cyclic(|me| Control {
            me: me.clone(),
            slot: slot.clone(),
            loaded: Mutex::new(None),
            params: params.clone(),
            changed: Mutex::new(None),
            loading: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            waiting: Mutex::new(None),
            refused: AtomicBool::new(false),
            last: Mutex::new(Vec::new()),
        });
        let watched = Arc::downgrade(&control);
        let _ = std::thread::Builder::new().name("plugin-host state".into()).spawn(move || watch(watched));
        PluginHost { params, control, slot }
    }
}

/// A number for a new instance's state file, from the clock and the process.
fn new_slot_number() -> u32 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mixed = (t as u64 ^ (std::process::id() as u64).rotate_left(32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    ((mixed >> 40) as u32 & 0xFF_FFFF).max(1)
}

/// Where the state files live, beside the live-control instance files.
fn state_dir() -> std::path::PathBuf {
    let instances = ruse_core::remote::directory();
    instances.parent().map(|p| p.join("plugin-host")).unwrap_or(instances)
}

fn state_file(slot: u32) -> std::path::PathBuf {
    state_dir().join(format!("{slot}.state"))
}

/// Keeps the state file current and loads the effect a restored slot number names. Ends when the
/// instance does. Not the audio thread.
fn watch(control: Weak<Control>) {
    let mut seen = 0u32;
    let mut written: Vec<u8> = Vec::new();
    let mut next = Instant::now() + CHECK;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let Some(c) = control.upgrade() else { return };
        let slot = c.slot_number();
        if slot != seen {
            seen = slot;
            written.clear();
            if let Ok(bytes) = std::fs::read(state_file(slot)) {
                if !bytes.is_empty() && bytes != c.snapshot() {
                    let ok = c.restore(&bytes, true);
                    log(&format!("slot {slot}: restored from its file: {ok}"));
                }
                written = bytes;
            }
        }
        c.retry();
        if Instant::now() >= next {
            let began = Instant::now();
            if c.unit().is_some() {
                let now = c.snapshot();
                if !now.is_empty() && now != written {
                    c.persist(&now);
                    written = now;
                }
            }
            // An effect that is slow to give its state is asked less often, since its window waits meanwhile.
            next = Instant::now() + CHECK.max(began.elapsed() * 50);
        }
    }
}

/// How often the state file is compared with the effect's state.
const CHECK: Duration = Duration::from_secs(2);

impl Plugin for PluginHost {
    fn layout(&self) -> Layout {
        LAYOUT
    }

    fn params(&self) -> &ParamSet {
        &self.params
    }

    fn prepare(&mut self, setup: &Setup) {
        if let Err(e) = self.slot.configure(setup.sample_rate as f64, setup.channels as usize, setup.max_block) {
            log(&format!("configure: {e}"));
        }
        self.slot.reset();
    }

    fn latency_samples(&self) -> u32 {
        self.slot.latency_samples()
    }

    fn tail_samples(&self) -> u32 {
        self.slot.tail_samples()
    }

    fn process(&mut self, channels: &mut [&mut [f32]], _ctx: &ProcessContext) {
        if self.params.at(0).get() < 0.5 {
            self.slot.render(channels);
        }
    }

    fn extension(&self) -> Option<Arc<dyn Extension>> {
        Some(self.control.clone())
    }
}

/// Loads the inner effect and answers for it, on any thread but the audio thread.
struct Control {
    me: Weak<Control>,
    slot: Arc<Slot>,
    loaded: Mutex<Option<UnitInfo>>,
    params: ParamSet,
    changed: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    // Set while something uses the effect. That is always the main thread, so a second request
    // comes from an effect that runs the event loop meanwhile, and is refused.
    loading: AtomicBool,
    // Set when the host closes the instance, for requests that wait for the main thread.
    closing: AtomicBool,
    // A saved state whose effect hasn't opened, because the main thread is busy or the effect
    // isn't installed or refused to open. The host saves it back as it came.
    waiting: Mutex<Option<Vec<u8>>>,
    // Whether the effect in `waiting` was tried and didn't open, so it isn't tried again by itself.
    refused: AtomicBool,
    // The state as last read, for a save while the effect can't be asked.
    last: Mutex<Vec<u8>>,
}

/// Clears `loading` however the load ends.
struct Loading<'a>(&'a AtomicBool);

impl Drop for Loading<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

const STATE_MAGIC: &[u8; 4] = b"RHST";

/// For a request from live control, whose client waits 30 seconds for the reply.
const REQUEST: Wait = Wait { start: Duration::from_secs(10), finish: Duration::from_secs(25), keep: false };
/// For a host that saves. Its main thread may be waiting for this save, so the wait is short.
const SAVE: Wait = Wait { start: Duration::from_secs(2), finish: Duration::from_secs(10), keep: false };
/// For a saved state coming back: it stays in line when the main thread is busy, such as while a
/// host opens its project.
const RESTORE: Wait = Wait { start: Duration::from_secs(3), finish: Duration::from_secs(25), keep: true };

impl Control {
    /// Runs `f` on the main thread, with nothing else using the effect. None when the effect is in use.
    fn on_main<R: Send + 'static>(&self, wait: Wait, f: impl FnOnce(&Control) -> R + Send + 'static) -> Result<Option<R>, Missed> {
        let me = self.me.clone();
        main_thread::run(wait, || self.closing.load(Ordering::SeqCst), move || {
            let c = me.upgrade()?;
            let _using = c.start_loading().ok()?;
            Some(f(&c))
        })
    }

    fn load(&self, info: &UnitInfo, state: Option<&[u8]>) -> Result<(), String> {
        if info.codes() == OWN_CODES {
            return Err("Plugin Host won't load itself".into());
        }
        let h = Hosted::open(info)?;
        let restored = match state {
            Some(bytes) => h.restore(bytes),
            None => Ok(()),
        };
        let info = h.info().clone();
        self.slot.install(Some(h))?;
        if let Ok(mut l) = self.loaded.lock() {
            *l = Some(info);
        }
        self.hold(None);
        restored
    }

    /// Keeps a saved state whose effect isn't open, or lets go of it.
    fn hold(&self, state: Option<Vec<u8>>) {
        self.refused.store(false, Ordering::SeqCst);
        if let Ok(mut w) = self.waiting.lock() {
            *w = state;
        }
    }

    fn held(&self) -> Option<Vec<u8>> {
        self.waiting.lock().ok().and_then(|w| w.clone())
    }

    fn start_loading(&self) -> Result<Loading<'_>, String> {
        if self.loading.swap(true, Ordering::SeqCst) {
            return Err("an effect is still loading; try again in a moment".into());
        }
        Ok(Loading(&self.loading))
    }

    fn slot_number(&self) -> u32 {
        self.params.at(1).get().round().clamp(0.0, MAX_SLOT) as u32
    }

    /// Writes the state to this instance's file.
    fn persist(&self, bytes: &[u8]) {
        let slot = self.slot_number();
        if slot == 0 {
            return;
        }
        // Only you can read or write it, like the live-control files: what it names loads into the host.
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let dir = state_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        // Beside it, then in its place: another instance may read it at any moment.
        let fresh = dir.join(format!("{slot}.{}.new", std::process::id()));
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&fresh)
            .and_then(|mut f| {
                f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                f.write_all(bytes)
            })
            .and_then(|_| std::fs::rename(&fresh, state_file(slot)));
        if let Err(e) = written {
            log(&format!("slot {slot}: could not write its file: {e}"));
        }
    }

    /// Tells the host the state changed, so a host that caches it reads it again.
    fn tell_host(&self) {
        let f = self.changed.lock().ok().and_then(|mut g| g.take());
        if let Some(f) = f {
            f();
            if let Ok(mut g) = self.changed.lock() {
                *g = Some(f);
            }
        }
    }

    /// After a change from outside the host: the file first, then the host. On the main thread,
    /// inside `on_main`. A host told of a change may ask for the state at once, while this still
    /// uses the effect, and gets what `refresh` read.
    fn changed_from_outside(&self) {
        self.persist(&self.refresh());
        self.tell_host();
    }

    fn unit(&self) -> Option<UnitInfo> {
        self.loaded.lock().ok().and_then(|l| l.clone())
    }

    fn reply(&self, op: &str, req: &Json) -> Result<Json, String> {
        match op {
            "units" => {
                let filter = req.get("match").and_then(Json::as_str).unwrap_or("").to_lowercase();
                let units = host::effects()
                    .into_iter()
                    .filter(|u| u.codes() != OWN_CODES)
                    .filter(|u| filter.is_empty() || u.name.to_lowercase().contains(&filter))
                    .map(|u| unit_json(&u))
                    .collect();
                Ok(Json::obj(vec![("units", Json::Arr(units))]))
            }
            "load" => {
                let query = req.get("unit").and_then(Json::as_str).ok_or("load needs unit: a name or codes such as 'aufx nbeq appl'")?;
                let info = host::find(query)?;
                self.load(&info, None)?;
                log(&format!("load {} ({})", info.name, info.codes()));
                self.changed_from_outside();
                Ok(Json::obj(vec![("loaded", self.loaded_json()), ("params", self.params_json())]))
            }
            "unload" => {
                self.slot.install(None)?;
                if let Ok(mut l) = self.loaded.lock() {
                    *l = None;
                }
                self.hold(None);
                self.changed_from_outside();
                Ok(Json::obj(vec![("loaded", Json::Null)]))
            }
            // Never waits on the effect, so the window can ask often.
            "chooser" => {
                let mut items = vec![("loaded", self.loaded_json()), ("bypass", Json::Bool(self.params.at(0).get() >= 0.5))];
                if let Some((_, name, _)) = self.held().as_deref().and_then(parse_state) {
                    items.push(("waiting", Json::str(name)));
                }
                Ok(Json::obj(items))
            }
            "bypass" => {
                let on = req.get("on").and_then(Json::as_bool).ok_or("bypass needs on: true or false")?;
                self.params.at(0).set(on as u8 as f32);
                self.tell_host();
                Ok(Json::obj(vec![("bypass", Json::Bool(on))]))
            }
            "loaded" => Ok(Json::obj(vec![
                ("loaded", self.loaded_json()),
                ("window_open", Json::Bool(self.slot.with(|h| h.window_open()).unwrap_or(false))),
                ("latency_samples", Json::Num(self.slot.latency_samples() as f64)),
                ("tail_samples", Json::Num(self.slot.tail_samples() as f64)),
            ])),
            "show" => {
                self.slot.with(|h| h.show_window()).ok_or("nothing is loaded")?;
                Ok(Json::obj(vec![("loaded", self.loaded_json()), ("window", Json::str("opening"))]))
            }
            "hide" => {
                self.slot.with(|h| h.hide_window()).ok_or("nothing is loaded")?;
                Ok(Json::obj(vec![("window", Json::str("closing"))]))
            }
            "params" => Ok(Json::obj(vec![("loaded", self.loaded_json()), ("params", self.params_json())])),
            "inner_get" => {
                let p = self.param(req)?;
                let v = self.slot.with(|h| h.get(p.id)).flatten().ok_or("the effect would not read it")?;
                Ok(Json::obj(vec![("param", param_json(&p, Some(v)))]))
            }
            "inner_set" => {
                let p = self.param(req)?;
                let value = value_of(&p, req.get("value").ok_or("inner_set needs value")?)?;
                if value < p.min || value > p.max {
                    return Err(format!("{} runs from {} to {}", p.name, p.min, p.max));
                }
                let v = self.slot.with(|h| h.set(p.id, value)).ok_or("nothing is loaded")??;
                self.changed_from_outside();
                Ok(Json::obj(vec![("param", param_json(&p, Some(v))), ("confirmed", Json::Bool((v - value).abs() <= 1e-4 * (1.0 + value.abs())))]))
            }
            _ => Err(String::new()),
        }
    }

    fn loaded_json(&self) -> Json {
        self.unit().map(|u| unit_json(&u)).unwrap_or(Json::Null)
    }

    fn params_json(&self) -> Json {
        let list = self
            .slot
            .with(|h| h.params().into_iter().map(|p| { let v = h.get(p.id); param_json(&p, v) }).collect::<Vec<_>>())
            .unwrap_or_default();
        Json::Arr(list)
    }

    /// The parameter a request names, by id, exact name, or the one name that contains the text.
    fn param(&self, req: &Json) -> Result<ParamDesc, String> {
        let which = req.get("param").ok_or("name the param, by name or id")?;
        let params = self.slot.with(|h| h.params()).ok_or("nothing is loaded")?;
        if let Some(id) = which.as_f64() {
            return params.into_iter().find(|p| p.id as f64 == id).ok_or(format!("no parameter has id {id}"));
        }
        let text = which.as_str().ok_or("param is a name or an id")?.trim().to_lowercase();
        if let Some(p) = params.iter().find(|p| p.name.to_lowercase() == text || p.id.to_string() == text) {
            return Ok(p.clone());
        }
        let near: Vec<&ParamDesc> = params.iter().filter(|p| p.name.to_lowercase().contains(&text)).collect();
        match near.len() {
            1 => Ok(near[0].clone()),
            0 => Err(format!("no parameter is named '{text}'")),
            n => Err(format!("'{text}' matches {n}: {}", near.iter().take(12).map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "))),
        }
    }
}

impl Extension for Control {
    fn handle(&self, op: &str, request: &Json) -> Option<Json> {
        let result = match op {
            "load" | "unload" | "show" | "hide" | "loaded" | "params" | "inner_get" | "inner_set" => {
                let (name, req) = (op.to_string(), request.clone());
                match self.on_main(REQUEST, move |c| c.reply(&name, &req)) {
                    Ok(Some(r)) => r,
                    Ok(None) => Err("the effect is busy; try again in a moment".into()),
                    Err(Missed::NotStarted) => Err("the host's main thread is busy, so nothing was changed; try again in a moment".into()),
                    Err(Missed::StillRunning) => Err("the effect hasn't finished, and goes on by itself; ask for loaded in a moment".into()),
                    Err(Missed::Stopped) => Err("the host is closing this instance".into()),
                    Err(Missed::Failed) => Err("that failed inside Plugin Host".into()),
                }
            }
            _ => self.reply(op, request),
        };
        match result {
            Err(e) if e.is_empty() => None,
            Err(e) => Some(Json::obj(vec![("ok", Json::Bool(false)), ("error", Json::str(e))])),
            Ok(Json::Obj(mut items)) => {
                items.insert(0, ("ok".to_string(), Json::Bool(true)));
                Some(Json::Obj(items))
            }
            Ok(other) => Some(other),
        }
    }

    fn save(&self) -> Vec<u8> {
        let out = self.snapshot();
        log(&format!("save: slot {}, {}, {} bytes", self.slot_number(), self.unit().map(|u| u.name).unwrap_or("nothing loaded".into()), out.len()));
        out
    }

    fn load(&self, bytes: &[u8]) -> bool {
        let ok = self.restore(bytes, false);
        log(&format!("load from the host: {} bytes: {ok}", bytes.len()));
        ok
    }

    fn latency_samples(&self) -> Option<u32> {
        Some(self.slot.latency_samples())
    }

    fn tail_samples(&self) -> Option<u32> {
        Some(self.slot.tail_samples())
    }

    fn closing(&self) {
        self.closing.store(true, Ordering::SeqCst);
    }

    fn attach(&self, state_changed: Box<dyn Fn() + Send + Sync>) {
        if let Ok(mut g) = self.changed.lock() {
            *g = Some(state_changed);
        }
    }
}

impl Control {
    /// The inner effect's codes and name, then its whole state. Empty with nothing loaded. A saved
    /// state whose effect isn't open comes back as it was, and while the effect can't be asked, so
    /// does the last one read: a host that saves then must not lose the effect or its settings.
    fn snapshot(&self) -> Vec<u8> {
        if let Some(held) = self.held() {
            return held;
        }
        match self.on_main(SAVE, |c| c.refresh()) {
            Ok(Some(now)) => now,
            _ => self.last.lock().map(|l| l.clone()).unwrap_or_default(),
        }
    }

    /// Reads the state and keeps it as the last one. On the main thread, inside `on_main`.
    fn refresh(&self) -> Vec<u8> {
        let now = self.read_state();
        let Ok(mut last) = self.last.lock() else { return now.unwrap_or_default() };
        if let Some(now) = now {
            *last = now;
        }
        last.clone()
    }

    /// The state as the effect gives it now, on the main thread. None when the effect gives none.
    /// The name comes from the same effect as the state, whatever loads or unloads meanwhile.
    fn read_state(&self) -> Option<Vec<u8>> {
        let Some((info, state)) = self.slot.with(|h| (h.info().clone(), h.state())) else {
            return Some(Vec::new());
        };
        Some(state_bytes(&info.codes(), &info.name, &state?))
    }

    /// Loads the effect a saved state names and gives it its settings. True also when that is still
    /// to come, in line for the main thread. `tell` tells the host afterward.
    fn restore(&self, bytes: &[u8], tell: bool) -> bool {
        if parse_state(bytes).is_none() {
            return false;
        }
        self.hold(Some(bytes.to_vec()));
        self.open_held(RESTORE, tell)
    }

    /// Tries a saved state again that came while something else used the effect.
    fn retry(&self) {
        if self.held().is_some() && !self.refused.load(Ordering::SeqCst) {
            self.open_held(Wait { keep: false, ..RESTORE }, true);
        }
    }

    fn open_held(&self, wait: Wait, tell: bool) -> bool {
        let done = self.on_main(wait, move |c| {
            // The newest one, or none when something else was loaded since.
            let Some(held) = c.held() else { return true };
            let ok = c.restore_now(&held);
            c.refused.store(!ok, Ordering::SeqCst);
            c.refresh();
            if tell {
                c.tell_host();
            }
            ok
        });
        match done {
            Ok(Some(ok)) => ok,
            Ok(None) | Err(Missed::NotStarted | Missed::StillRunning) => {
                log("restore: the effect or the main thread is busy; it opens when that is free");
                true
            }
            Err(Missed::Stopped | Missed::Failed) => false,
        }
    }

    fn restore_now(&self, bytes: &[u8]) -> bool {
        let Some((codes, name, state)) = parse_state(bytes) else {
            return false;
        };
        let mut parts = codes.split(' ');
        let info = UnitInfo {
            kind: parts.next().unwrap_or("").to_string(),
            subtype: parts.next().unwrap_or("").to_string(),
            manufacturer: parts.next().unwrap_or("").to_string(),
            name,
        };
        // A project reopening loads the same effect again: skip the reload, restore the state.
        let same = self.unit().map(|u| u.codes() == codes).unwrap_or(false);
        let result = if same {
            let r = self.slot.with(|h| h.restore(state)).unwrap_or(Err("nothing is loaded".into()));
            self.hold(None);
            r
        } else {
            let r = self.load(&info, Some(state));
            // It didn't open: the effect before it goes, and the saved state stays for the next save.
            if r.is_err() && self.held().is_some() {
                let _ = self.slot.install(None);
                if let Ok(mut l) = self.loaded.lock() {
                    *l = None;
                }
            }
            r
        };
        if let Err(e) = &result {
            log(&format!("restore {} ({codes}): {e}", info.name));
        }
        result.is_ok()
    }
}

/// A saved state: what `parse_state` reads.
fn state_bytes(codes: &str, name: &str, state: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(STATE_MAGIC);
    for text in [codes, name] {
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        out.extend_from_slice(text.as_bytes());
    }
    out.extend_from_slice(&(state.len() as u64).to_le_bytes());
    out.extend_from_slice(state);
    out
}

fn parse_state(bytes: &[u8]) -> Option<(String, String, &[u8])> {
    if bytes.get(..4)? != STATE_MAGIC {
        return None;
    }
    let mut at = 4;
    let mut text = || -> Option<String> {
        let n = u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize;
        let s = String::from_utf8(bytes.get(at + 4..at + 4 + n)?.to_vec()).ok()?;
        at += 4 + n;
        Some(s)
    };
    let codes = text()?;
    let name = text()?;
    let n = u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?) as usize;
    Some((codes, name, bytes.get(at + 8..at + 8 + n)?))
}

fn unit_json(u: &UnitInfo) -> Json {
    Json::obj(vec![("name", Json::str(&u.name)), ("codes", Json::str(u.codes()))])
}

fn param_json(p: &ParamDesc, value: Option<f32>) -> Json {
    let mut items = vec![
        ("id", Json::Num(p.id as f64)),
        ("name", Json::str(&p.name)),
        ("unit", Json::str(&p.unit)),
        ("min", Json::Num(p.min as f64)),
        ("max", Json::Num(p.max as f64)),
        ("default", Json::Num(p.default as f64)),
    ];
    if let Some(v) = value {
        items.push(("value", Json::Num(v as f64)));
        if let Some(c) = choice_name(p, v) {
            items.push(("text", Json::str(c)));
        }
    }
    if !p.choices.is_empty() {
        items.push(("choices", Json::Arr(p.choices.iter().map(Json::str).collect())));
    }
    if !p.writable {
        items.push(("read_only", Json::Bool(true)));
    }
    Json::obj(items)
}

fn choice_name(p: &ParamDesc, v: f32) -> Option<&str> {
    let i = (v - p.min).round();
    (i >= 0.0).then(|| p.choices.get(i as usize).map(String::as_str)).flatten()
}

/// A number, a choice's name, or true and false for an on/off parameter.
fn value_of(p: &ParamDesc, v: &Json) -> Result<f32, String> {
    if let Some(n) = v.as_f64() {
        return Ok(n as f32);
    }
    if let Some(b) = v.as_bool() {
        return Ok(if b { p.max } else { p.min });
    }
    let text = v.as_str().ok_or("value is a number, a choice's name or true/false")?;
    p.choices
        .iter()
        .position(|c| c.eq_ignore_ascii_case(text.trim()))
        .map(|i| p.min + i as f32)
        .ok_or_else(|| format!("{} has no choice '{text}'; it has {}", p.name, p.choices.join(", ")))
}

/// What the spike needs to see: when the host saves and restores the state. Never on the audio thread.
fn log(line: &str) {
    use std::io::Write;
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let dir = std::path::Path::new(&home).join("Library/Logs/RUSE");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("plugin-host.log")) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = writeln!(f, "{t} [{}] {line}", std::process::id());
    }
}

ruse_au::export_au! {
    plugin: PluginHost,
    factory: PluginHostFactory,
    window: chooser,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Plugin Host whose files go to a folder of the tests' own, not to the person's.
    fn plugin_host() -> PluginHost {
        static FOLDER: std::sync::Once = std::sync::Once::new();
        FOLDER.call_once(|| {
            let dir = std::env::temp_dir().join(format!("ruse-plugin-host-{}", std::process::id()));
            std::env::set_var("RUSE_INSTANCES", dir.join("instances"));
        });
        PluginHost::default()
    }

    #[test]
    fn a_saved_state_reads_back() {
        let mut b = Vec::new();
        b.extend_from_slice(STATE_MAGIC);
        for t in ["aufx nbeq appl", "Apple: AUNBandEQ"] {
            b.extend_from_slice(&(t.len() as u32).to_le_bytes());
            b.extend_from_slice(t.as_bytes());
        }
        b.extend_from_slice(&3u64.to_le_bytes());
        b.extend_from_slice(b"abc");
        let (codes, name, state) = parse_state(&b).unwrap();
        assert_eq!((codes.as_str(), name.as_str(), state), ("aufx nbeq appl", "Apple: AUNBandEQ", &b"abc"[..]));
        assert!(parse_state(&b[..b.len() - 1]).is_none());
    }

    /// A project whose effect isn't on this Mac keeps the effect's settings when it is saved again.
    #[test]
    fn keeps_the_settings_of_an_effect_that_does_not_open() {
        let a = plugin_host();
        let ext = a.extension().unwrap();
        let saved = state_bytes("aufx none none", "Nobody: Nothing", b"its settings");
        assert!(!ext.load(&saved));
        assert_eq!(ext.save(), saved);
        let now = ext.handle("chooser", &Json::obj(vec![])).unwrap();
        assert_eq!(now.get("waiting").and_then(Json::as_str), Some("Nobody: Nothing"));
        ext.handle("unload", &Json::obj(vec![])).unwrap();
        assert!(ext.save().is_empty(), "removing it lets go of them");
        let _ = std::fs::remove_file(state_file(a.control.slot_number()));
    }

    /// What the window asks: the list without Plugin Host itself, what is loaded, and bypass. And a
    /// request that would reach the effect is refused while another load runs, never left waiting.
    #[test]
    fn answers_the_window() {
        let a = plugin_host();
        let ext = a.extension().unwrap();
        let ask = |text: &str| {
            let req = ruse_core::value::parse(text).unwrap();
            let op = req.get("op").and_then(Json::as_str).unwrap().to_string();
            ext.handle(&op, &req).unwrap()
        };
        let units = ask(r#"{"op":"units"}"#);
        let units = units.get("units").and_then(Json::as_array).unwrap();
        assert!(!units.is_empty());
        assert!(units.iter().all(|u| u.get("codes").and_then(Json::as_str) != Some(OWN_CODES)));

        let now = ask(r#"{"op":"chooser"}"#);
        assert_eq!((now.get("loaded"), now.get("bypass")), (Some(&Json::Null), Some(&Json::Bool(false))));
        ask(r#"{"op":"bypass","on":true}"#);
        assert_eq!(a.params().at(0).get(), 1.0);
        assert_eq!(ask(r#"{"op":"chooser"}"#).get("bypass"), Some(&Json::Bool(true)));

        let loading = a.control.start_loading().unwrap();
        for op in [r#"{"op":"load","unit":"aufx nbeq appl"}"#, r#"{"op":"unload"}"#, r#"{"op":"show"}"#, r#"{"op":"hide"}"#] {
            assert_eq!(ask(op).get("ok"), Some(&Json::Bool(false)), "{op}");
        }
        assert_eq!(ask(r#"{"op":"chooser"}"#).get("ok"), Some(&Json::Bool(true)));
        drop(loading);
        assert_eq!(ask(r#"{"op":"unload"}"#).get("ok"), Some(&Json::Bool(true)));
        let _ = std::fs::remove_file(state_file(a.control.slot_number()));
    }

    /// Loads Apple's AUNBandEQ, runs audio through it, sets a band by name and brings its state
    /// back in a second instance, the way a host reopening a project does.
    #[test]
    fn hosts_apples_band_eq() {
        let mut a = plugin_host();
        a.prepare(&Setup { sample_rate: 48000.0, channels: 2, max_block: 512 });
        let ext = a.extension().unwrap();
        let r = ext.handle("load", &ruse_core::value::parse(r#"{"unit":"aufx nbeq appl"}"#).unwrap()).unwrap();
        assert_eq!(r.get("ok"), Some(&Json::Bool(true)), "{}", r.compact());
        let params = r.get("params").and_then(Json::as_array).unwrap();
        assert!(!params.is_empty());

        let gain = params.iter().find(|p| p.get("unit").and_then(Json::as_str) == Some("dB")).unwrap();
        let id = gain.get("id").unwrap().clone();
        let set = ext.handle("inner_set", &Json::obj(vec![("param", id.clone()), ("value", Json::Num(-7.0))])).unwrap();
        assert_eq!(set.get("confirmed"), Some(&Json::Bool(true)), "{}", set.compact());

        let mut l = vec![0.25f32; 1500];
        let mut r = vec![-0.25f32; 1500];
        a.process(&mut [&mut l[..], &mut r[..]], &ProcessContext::offline(48000.0));
        assert!(l.iter().chain(r.iter()).all(|v| v.is_finite()));

        let saved = ext.save();
        assert_eq!(std::fs::read(state_file(a.control.slot_number())).ok().as_deref(), Some(&saved[..]), "the state file follows each change");
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(state_file(a.control.slot_number())).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "only the owner reads the state file");
        }
        let b = plugin_host();
        let ext_b = b.extension().unwrap();
        assert!(ext_b.load(&saved));
        let got = ext_b.handle("inner_get", &Json::obj(vec![("param", id)])).unwrap();
        let v = got.get("param").and_then(|p| p.get("value")).and_then(Json::as_f64).unwrap();
        assert!((v + 7.0).abs() < 1e-3, "{}", got.compact());

        // A host that keeps only parameter values: setting the slot number brings the effect back.
        let c = plugin_host();
        c.params().at(1).set(a.control.slot_number() as f32);
        let ext_c = c.extension().unwrap();
        let mut back = None;
        let mut said = String::new();
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let r = ext_c.handle("inner_get", &Json::obj(vec![("param", gain.get("id").unwrap().clone())])).unwrap();
            if let Some(v) = r.get("param").and_then(|p| p.get("value")).and_then(Json::as_f64) {
                back = Some(v);
                break;
            }
            said = format!("{} {}", r.compact(), ext_c.handle("chooser", &Json::obj(vec![])).unwrap().compact());
        }
        assert!((back.unwrap_or_else(|| panic!("the slot's file didn't restore the effect: {said}")) + 7.0).abs() < 1e-3);
        let _ = std::fs::remove_file(state_file(a.control.slot_number()));
    }

    /// Hosts each effect named in RUSE_TEST_UNITS (names or codes, separated by ';'), the way
    /// Plugin Host does in a session: loads it, renders, moves one parameter, and checks that a
    /// second instance gets the value back from the saved state. Run it by hand on a Mac with
    /// those effects: RUSE_TEST_UNITS='Guitar Rig 6;UAD' cargo test -p plugin-host-au -- --ignored
    #[test]
    #[ignore]
    fn hosts_installed_effects() {
        let Ok(list) = std::env::var("RUSE_TEST_UNITS") else {
            return;
        };
        let mut failed = Vec::new();
        for query in list.split(';').map(str::trim).filter(|q| !q.is_empty()) {
            match host_one(query) {
                Ok(note) => println!("PASS {query}: {note}"),
                Err(e) => {
                    println!("FAIL {query}: {e}");
                    failed.push(query.to_string());
                }
            }
        }
        assert!(failed.is_empty(), "failed: {failed:?}");
    }

    fn host_one(query: &str) -> Result<String, String> {
        let started = std::time::Instant::now();
        let mut a = plugin_host();
        a.prepare(&Setup { sample_rate: 48000.0, channels: 2, max_block: 512 });
        let ext = a.extension().unwrap();
        let r = ext.handle("load", &Json::obj(vec![("unit", Json::str(query))])).unwrap();
        if r.get("ok") != Some(&Json::Bool(true)) {
            return Err(r.compact());
        }
        let name = r.get("loaded").and_then(|l| l.get("name")).and_then(Json::as_str).unwrap_or("").to_string();
        let params = r.get("params").and_then(Json::as_array).unwrap_or(&[]).to_vec();
        let mut l = vec![0.1f32; 4096];
        let mut rr = vec![-0.1f32; 4096];
        a.process(&mut [&mut l[..], &mut rr[..]], &ProcessContext::offline(48000.0));
        if !l.iter().chain(rr.iter()).all(|v| v.is_finite()) {
            return Err("rendered a non-finite sample".into());
        }
        // A writable, continuous parameter, moved a third of the way from its value.
        let pick = params.iter().find(|p| {
            p.get("read_only").is_none()
                && p.get("choices").is_none()
                && p.get("max").and_then(Json::as_f64).unwrap_or(0.0) > p.get("min").and_then(Json::as_f64).unwrap_or(0.0)
        });
        let Some(p) = pick else {
            return Ok(format!("{name}: {} params, none writable and continuous; rendered", params.len()));
        };
        let (min, max) = (p.get("min").and_then(Json::as_f64).unwrap(), p.get("max").and_then(Json::as_f64).unwrap());
        let now = p.get("value").and_then(Json::as_f64).unwrap_or(min);
        let target = if now < (min + max) / 2.0 { now + (max - now) / 3.0 } else { now - (now - min) / 3.0 };
        let id = p.get("id").unwrap().clone();
        let set = ext.handle("inner_set", &Json::obj(vec![("param", id.clone()), ("value", Json::Num(target))])).unwrap();
        let read = set.get("param").and_then(|p| p.get("value")).and_then(Json::as_f64).ok_or(set.compact())?;
        let saved = ext.save();
        let b = plugin_host();
        let ext_b = b.extension().unwrap();
        if !ext_b.load(&saved) {
            return Err(format!("{name}: a second instance would not load {} bytes of state", saved.len()));
        }
        let got = ext_b.handle("inner_get", &Json::obj(vec![("param", id)])).unwrap();
        let back = got.get("param").and_then(|p| p.get("value")).and_then(Json::as_f64).ok_or(got.compact())?;
        let pname = p.get("name").and_then(Json::as_str).unwrap_or("?");
        if (back - read).abs() > 1e-3 * (1.0 + read.abs()) {
            return Err(format!("{name}: '{pname}' set to {read}, came back as {back}"));
        }
        let _ = std::fs::remove_file(state_file(a.control.slot_number()));
        Ok(format!(
            "{name}: {} params, '{pname}' {now} -> {read}{}, restored {back} from {} bytes, {:.1}s",
            params.len(),
            if read == now { " (it did not move, so the restore shows little)" } else { "" },
            saved.len(),
            started.elapsed().as_secs_f32()
        ))
    }
}
