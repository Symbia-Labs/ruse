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
//! | `loaded` | `{"op":"loaded"}` | the loaded effect, or null |
//! | `params` | `{"op":"params"}` | each parameter with its value |
//! | `inner_get` | `{"op":"inner_get","param":"Gain 1"}` | the value |
//! | `inner_set` | `{"op":"inner_set","param":"Gain 1","value":-3}` | the value read back |
//!
//! Audio Units exist on macOS only, so the crate is empty elsewhere.
#![cfg(target_os = "macos")]

use ruse_au::host::{self, Hosted, ParamDesc, Slot, UnitInfo};
use ruse_core::value::Json;
use ruse_core::{BusInfo, Channels, Extension, Layout, ParamInfo, ParamSet, Plugin, ProcessContext, Setup};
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

const PARAMS: &[ParamInfo] = &[ParamInfo::toggle("bypass", "Bypass", false)];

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
        PluginHost {
            params: ParamSet::new(PARAMS),
            control: Arc::new(Control {
                slot: slot.clone(),
                loaded: Mutex::new(None),
            }),
            slot,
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

    fn unit(&self) -> Option<UnitInfo> {
        self.loaded.lock().ok().and_then(|l| l.clone())
    }

    fn reply(&self, op: &str, req: &Json) -> Result<Json, String> {
        match op {
            "units" => {
                let filter = req.get("match").and_then(Json::as_str).unwrap_or("").to_lowercase();
                let units = host::effects()
                    .into_iter()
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
                Ok(Json::obj(vec![("loaded", self.loaded_json()), ("params", self.params_json())]))
            }
            "unload" => {
                self.slot.install(None)?;
                if let Ok(mut l) = self.loaded.lock() {
                    *l = None;
                }
                Ok(Json::obj(vec![("loaded", Json::Null)]))
            }
            "loaded" => Ok(Json::obj(vec![("loaded", self.loaded_json())])),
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

    /// The inner effect's codes and name, then its whole state.
    fn save(&self) -> Vec<u8> {
        let Some(info) = self.unit() else {
            log("save: nothing loaded");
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
        log(&format!("save: {} with {} bytes of state", info.name, state.len()));
        out
    }

    fn load(&self, bytes: &[u8]) -> bool {
        let Some((codes, name, state)) = parse_state(bytes) else {
            log("load: not a Plugin Host state");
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
        log(&format!("load: {} ({codes}), {} bytes of state: {:?}", info.name, state.len(), result));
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
        let b = PluginHost::default();
        let ext_b = b.extension().unwrap();
        assert!(ext_b.load(&saved));
        let got = ext_b.handle("inner_get", &Json::obj(vec![("param", id)])).unwrap();
        let v = got.get("param").and_then(|p| p.get("value")).and_then(Json::as_f64).unwrap();
        assert!((v + 7.0).abs() < 1e-3, "{}", got.compact());
    }
}
