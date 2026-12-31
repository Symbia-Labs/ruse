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
//! Audio Units exist on macOS only, so the crate is empty elsewhere.
#![cfg(target_os = "macos")]

use ruse_au::host::{self, Hosted, ParamDesc, Slot, UnitInfo};
use ruse_core::value::Json;
use ruse_core::{BusInfo, Channels, Extension, Layout, ParamInfo, ParamSet, Plugin, ProcessContext, Setup};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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
        let control = Arc::new(Control {
            slot: slot.clone(),
            loaded: Mutex::new(None),
            params: params.clone(),
            changed: Mutex::new(None),
            loading: AtomicBool::new(false),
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
fn watch(control: std::sync::Weak<Control>) {
    let mut seen = 0u32;
    let mut written: Vec<u8> = Vec::new();
    let mut tick = 0u32;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let Some(c) = control.upgrade() else { return };
        let slot = c.slot_number();
        if slot != seen {
            seen = slot;
            written.clear();
            if let Ok(bytes) = std::fs::read(state_file(slot)) {
                if !bytes.is_empty() && bytes != c.snapshot() {
                    let ok = c.restore(&bytes);
                    log(&format!("slot {slot}: restored from its file: {ok}"));
                    c.tell_host();
                }
                written = bytes;
            }
        }
        tick += 1;
        if tick.is_multiple_of(8) && c.unit().is_some() {
            let now = c.snapshot();
            if now != written {
                c.persist(&now);
                written = now;
            }
        }
    }
}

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
    slot: Arc<Slot>,
    loaded: Mutex<Option<UnitInfo>>,
    params: ParamSet,
    changed: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    // Set while an effect loads. The window and live control are on different threads, and an
    // effect may need the main thread to load, so a second request is refused, not left waiting.
    loading: AtomicBool,
}

/// Clears `loading` however the load ends.
struct Loading<'a>(&'a AtomicBool);

impl Drop for Loading<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

const STATE_MAGIC: &[u8; 4] = b"RHST";

impl Control {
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
        restored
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
        let path = state_file(slot);
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .and_then(|mut f| {
                f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                f.write_all(bytes)
            });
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

    /// After a change from outside the host: the file first, then the host.
    fn changed_from_outside(&self) {
        self.persist(&self.snapshot());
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
                let _loading = self.start_loading()?;
                self.load(&info, None)?;
                log(&format!("load {} ({})", info.name, info.codes()));
                self.changed_from_outside();
                Ok(Json::obj(vec![("loaded", self.loaded_json()), ("params", self.params_json())]))
            }
            "unload" => {
                let _loading = self.start_loading()?;
                self.slot.install(None)?;
                if let Ok(mut l) = self.loaded.lock() {
                    *l = None;
                }
                self.changed_from_outside();
                Ok(Json::obj(vec![("loaded", Json::Null)]))
            }
            // Never waits on the effect, so the window can ask often.
            "chooser" => Ok(Json::obj(vec![("loaded", self.loaded_json()), ("bypass", Json::Bool(self.params.at(0).get() >= 0.5))])),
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
                let _loading = self.start_loading()?;
                self.slot.with(|h| h.show_window()).ok_or("nothing is loaded")?;
                Ok(Json::obj(vec![("loaded", self.loaded_json()), ("window", Json::str("opening"))]))
            }
            "hide" => {
                let _loading = self.start_loading()?;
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
        match self.reply(op, request) {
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
        let ok = self.restore(bytes);
        log(&format!("load from the host: {} bytes: {ok}", bytes.len()));
        ok
    }

    fn latency_samples(&self) -> Option<u32> {
        Some(self.slot.latency_samples())
    }

    fn tail_samples(&self) -> Option<u32> {
        Some(self.slot.tail_samples())
    }

    fn attach(&self, state_changed: Box<dyn Fn() + Send + Sync>) {
        if let Ok(mut g) = self.changed.lock() {
            *g = Some(state_changed);
        }
    }
}

impl Control {
    /// The inner effect's codes and name, then its whole state. Empty with nothing loaded.
    fn snapshot(&self) -> Vec<u8> {
        let Some(info) = self.unit() else {
            return Vec::new();
        };
        let state = self.slot.with(|h| h.state()).flatten().unwrap_or_default();
        let mut out = Vec::new();
        out.extend_from_slice(STATE_MAGIC);
        for text in [info.codes(), info.name.clone()] {
            out.extend_from_slice(&(text.len() as u32).to_le_bytes());
            out.extend_from_slice(text.as_bytes());
        }
        out.extend_from_slice(&(state.len() as u64).to_le_bytes());
        out.extend_from_slice(&state);
        out
    }

    fn restore(&self, bytes: &[u8]) -> bool {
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
            self.slot.with(|h| h.restore(state)).unwrap_or(Err("nothing is loaded".into()))
        } else {
            self.load(&info, Some(state))
        };
        if let Err(e) = &result {
            log(&format!("restore {} ({codes}): {e}", info.name));
        }
        result.is_ok()
    }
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

    /// What the window asks: the list without Plugin Host itself, what is loaded, and bypass. And a
    /// request that would reach the effect is refused while another load runs, never left waiting.
    #[test]
    fn answers_the_window() {
        let a = PluginHost::default();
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
        let mut a = PluginHost::default();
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
        let b = PluginHost::default();
        let ext_b = b.extension().unwrap();
        assert!(ext_b.load(&saved));
        let got = ext_b.handle("inner_get", &Json::obj(vec![("param", id)])).unwrap();
        let v = got.get("param").and_then(|p| p.get("value")).and_then(Json::as_f64).unwrap();
        assert!((v + 7.0).abs() < 1e-3, "{}", got.compact());

        // A host that keeps only parameter values: setting the slot number brings the effect back.
        let c = PluginHost::default();
        c.params().at(1).set(a.control.slot_number() as f32);
        let ext_c = c.extension().unwrap();
        let mut back = None;
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let r = ext_c.handle("inner_get", &Json::obj(vec![("param", gain.get("id").unwrap().clone())])).unwrap();
            if let Some(v) = r.get("param").and_then(|p| p.get("value")).and_then(Json::as_f64) {
                back = Some(v);
                break;
            }
        }
        assert!((back.expect("the slot's file restored the effect") + 7.0).abs() < 1e-3);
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
        let mut a = PluginHost::default();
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
        let b = PluginHost::default();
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
            "{name}: {} params, '{pname}' {now} -> {read}, restored {back} from {} bytes, {:.1}s",
            params.len(),
            saved.len(),
            started.elapsed().as_secs_f32()
        ))
    }
}
