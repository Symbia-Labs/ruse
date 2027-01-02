//! Hosts another Audio Unit inside a RUSE plugin, so an agent can reach a plugin that only a host
//! like Resolve loads: the RUSE plugin sits in the host's insert and runs the other one inside it.
//!
//! [`Hosted`] is one loaded unit: its audio, its parameters and its saved state. [`Slot`] holds the
//! unit a plugin runs, so another thread can load a new one while the audio thread renders.
//! The unsafe code that talks to the Audio Unit API stays here, in the format crate; a plugin uses
//! the safe types.
//!
//! Open, show, hide, restore and drop a hosted unit on the main thread, through
//! [`crate::main_thread`]: many effects take the thread that opens them as their window's thread.

use crate::host_ui::Ui;
use crate::main_thread;
use crate::sys::*;
use std::ffi::{c_void, CStr};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::sync::Mutex;

/// The most channels a hosted unit runs with.
pub const MAX_CHANNELS: usize = 8;

/// A unit the system can load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitInfo {
    /// As the unit names itself, usually "Maker: Name".
    pub name: String,
    pub kind: String,
    pub subtype: String,
    pub manufacturer: String,
}

impl UnitInfo {
    /// The three codes, as auval takes them: "aufx nbeq appl".
    pub fn codes(&self) -> String {
        format!("{} {} {}", self.kind, self.subtype, self.manufacturer)
    }

    fn description(&self) -> Option<AudioComponentDescription> {
        let code = |s: &str| -> Option<OSType> { <&[u8; 4]>::try_from(s.as_bytes()).ok().map(fourcc) };
        Some(AudioComponentDescription {
            component_type: code(&self.kind)?,
            component_sub_type: code(&self.subtype)?,
            component_manufacturer: code(&self.manufacturer)?,
            component_flags: 0,
            component_flags_mask: 0,
        })
    }
}

/// One parameter of a hosted unit.
#[derive(Clone, Debug)]
pub struct ParamDesc {
    pub id: u32,
    pub name: String,
    /// "dB", "Hz" and so on, or empty.
    pub unit: String,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    /// The names of an indexed parameter's values, from min up.
    pub choices: Vec<String>,
    pub writable: bool,
}

/// The effects installed on this Mac, Apple's included, sorted by name.
pub fn effects() -> Vec<UnitInfo> {
    let mut out = Vec::new();
    for kind in [fourcc(b"aufx"), fourcc(b"aumf")] {
        let desc = AudioComponentDescription {
            component_type: kind,
            component_sub_type: 0,
            component_manufacturer: 0,
            component_flags: 0,
            component_flags_mask: 0,
        };
        let mut c: AudioComponent = null_mut();
        loop {
            // SAFETY: desc is a valid description and c is null or a component the system handed back.
            c = unsafe { AudioComponentFindNext(c, &desc) };
            if c.is_null() {
                break;
            }
            if let Some(info) = unsafe { component_info(c) } {
                out.push(info);
            }
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// # Safety
/// `c` must be a component from `AudioComponentFindNext`.
unsafe fn component_info(c: AudioComponent) -> Option<UnitInfo> {
    let mut d = AudioComponentDescription {
        component_type: 0,
        component_sub_type: 0,
        component_manufacturer: 0,
        component_flags: 0,
        component_flags_mask: 0,
    };
    if AudioComponentGetDescription(c, &mut d) != NO_ERR {
        return None;
    }
    let mut name: CFStringRef = null();
    let name = if AudioComponentCopyName(c, &mut name) == NO_ERR && !name.is_null() {
        let s = string_from_cf(name);
        CFRelease(name);
        s.unwrap_or_default()
    } else {
        String::new()
    };
    Some(UnitInfo {
        name,
        kind: fourcc_string(d.component_type),
        subtype: fourcc_string(d.component_sub_type),
        manufacturer: fourcc_string(d.component_manufacturer),
    })
}

/// Finds an installed effect by its codes ("aufx nbeq appl") or its name: an exact name first,
/// then the one name that contains the text. Case doesn't matter.
pub fn find(query: &str) -> Result<UnitInfo, String> {
    let q = query.trim();
    let all = effects();
    let parts: Vec<&str> = q.split_whitespace().collect();
    if parts.len() == 3 && parts.iter().all(|p| p.len() == 4) {
        if let Some(u) = all.iter().find(|u| u.kind == parts[0] && u.subtype == parts[1] && u.manufacturer == parts[2]) {
            return Ok(u.clone());
        }
    }
    let lower = q.to_lowercase();
    if let Some(u) = all.iter().find(|u| u.name.to_lowercase() == lower || u.name.to_lowercase().ends_with(&format!(": {lower}"))) {
        return Ok(u.clone());
    }
    let near: Vec<&UnitInfo> = all.iter().filter(|u| u.name.to_lowercase().contains(&lower)).collect();
    match near.len() {
        1 => Ok(near[0].clone()),
        0 => Err(format!("no installed effect is named '{q}'")),
        _ => Err(format!(
            "'{q}' matches {} effects: {}",
            near.len(),
            near.iter().take(12).map(|u| u.name.as_str()).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// The input the hosted unit pulls during a render: copies of the host's samples, so the unit can
/// write its output over the host's buffers.
struct Feed {
    scratch: Vec<Vec<f32>>,
    channels: usize,
}

/// An `AudioBufferList` with room for every channel, laid out as the C list with more entries.
#[repr(C)]
struct List {
    number_buffers: u32,
    buffers: [AudioBuffer; MAX_CHANNELS],
}

/// One loaded Audio Unit.
pub struct Hosted {
    unit: AudioComponentInstance,
    info: UnitInfo,
    // Boxed so the render callback's pointer to it stays put.
    feed: Box<Feed>,
    list: Box<List>,
    sample_time: f64,
    max_frames: usize,
    ready: bool,
    ui: std::sync::Arc<Ui>,
}

// The unit is used by one thread at a time: the audio thread renders, and the others reach it
// only through Slot, which keeps a new unit or a dropped one away from a render under way.
unsafe impl Send for Hosted {}
unsafe impl Sync for Hosted {}

unsafe extern "C" fn pull_input(
    ref_con: *mut c_void,
    _flags: *mut AudioUnitRenderActionFlags,
    _time: *const AudioTimeStamp,
    _bus: u32,
    frames: u32,
    io: *mut AudioBufferList,
) -> OSStatus {
    // SAFETY: ref_con is the Feed this module registered, which outlives the unit, and io is the
    // unit's list of `number_buffers` buffers. Nothing here allocates.
    let feed = &*(ref_con as *const Feed);
    if io.is_null() || feed.channels == 0 {
        return PARAM_ERR;
    }
    let n = (*io).number_buffers as usize;
    let buffers = std::slice::from_raw_parts_mut((*io).buffers.as_mut_ptr(), n);
    let frames = frames as usize;
    for (i, b) in buffers.iter_mut().enumerate() {
        let src = &feed.scratch[i.min(feed.channels - 1)];
        let len = frames.min(src.len());
        if b.data.is_null() {
            b.data = src.as_ptr() as *mut c_void;
            b.data_byte_size = (len * 4) as u32;
        } else {
            let room = (b.data_byte_size as usize / 4).min(len);
            std::ptr::copy_nonoverlapping(src.as_ptr(), b.data as *mut f32, room);
        }
    }
    NO_ERR
}

impl Hosted {
    /// Loads a unit. It renders once `configure` has run.
    pub fn open(info: &UnitInfo) -> Result<Hosted, String> {
        let desc = info.description().ok_or("the codes must be four characters each")?;
        // SAFETY: desc is valid; the instance is checked before use and disposed in Drop.
        unsafe {
            let c = AudioComponentFindNext(null_mut(), &desc);
            if c.is_null() {
                return Err(format!("{} is not installed", info.codes()));
            }
            let mut unit: AudioComponentInstance = null_mut();
            let s = AudioComponentInstanceNew(c, &mut unit);
            if s != NO_ERR || unit.is_null() {
                return Err(format!("{} did not open (error {s})", info.codes()));
            }
            let info = component_info(c).unwrap_or_else(|| info.clone());
            let title = info.name.clone();
            let mut h = Hosted {
                unit,
                info,
                feed: Box::new(Feed { scratch: Vec::new(), channels: 0 }),
                list: Box::new(List {
                    number_buffers: 0,
                    buffers: [AudioBuffer {
                        number_channels: 1,
                        data_byte_size: 0,
                        data: null_mut(),
                    }; MAX_CHANNELS],
                }),
                sample_time: 0.0,
                max_frames: 0,
                ready: false,
                ui: Ui::new(unit, &title),
            };
            let cb = AURenderCallbackStruct {
                input_proc: Some(pull_input),
                input_proc_ref_con: &mut *h.feed as *mut Feed as *mut c_void,
            };
            let s = AudioUnitSetProperty(unit, PROP_SET_RENDER_CALLBACK, SCOPE_INPUT, 0, &cb as *const _ as *const c_void, size_of_u32::<AURenderCallbackStruct>());
            if s != NO_ERR {
                return Err(format!("{} took no input callback (error {s})", h.info.name));
            }
            Ok(h)
        }
    }

    pub fn info(&self) -> &UnitInfo {
        &self.info
    }

    /// Opens the unit's own window (its Cocoa view, or Apple's generic one), or brings it to the
    /// front. Returns at once: the window opens on the main thread, so a process without a running
    /// main thread (a test) never shows it.
    pub fn show_window(&self) {
        self.ui.show();
    }

    /// Closes the unit's window. Returns at once.
    pub fn hide_window(&self) {
        self.ui.hide();
    }

    /// Whether the unit's window is on screen.
    pub fn window_open(&self) -> bool {
        self.ui.is_open()
    }

    /// Sets the sample rate, channels and largest block, then initializes the unit. Not while it renders.
    pub fn configure(&mut self, sample_rate: f64, channels: usize, max_frames: usize) -> Result<(), String> {
        let channels = channels.clamp(1, MAX_CHANNELS);
        let max_frames = max_frames.max(1);
        self.feed.scratch = (0..channels).map(|_| vec![0.0; max_frames]).collect();
        self.feed.channels = channels;
        self.max_frames = max_frames;
        // SAFETY: the unit is open, and the caller keeps renders away (see Slot).
        unsafe {
            if self.ready {
                AudioUnitUninitialize(self.unit);
                self.ready = false;
            }
            let format = AudioStreamBasicDescription::float_planar(sample_rate, channels as u32);
            for scope in [SCOPE_INPUT, SCOPE_OUTPUT] {
                let s = AudioUnitSetProperty(self.unit, PROP_STREAM_FORMAT, scope, 0, &format as *const _ as *const c_void, size_of_u32::<AudioStreamBasicDescription>());
                if s != NO_ERR {
                    return Err(format!("{} does not take {channels} channels at {sample_rate} Hz (error {s})", self.info.name));
                }
            }
            let frames = max_frames as u32;
            AudioUnitSetProperty(self.unit, PROP_MAXIMUM_FRAMES_PER_SLICE, SCOPE_GLOBAL, 0, &frames as *const u32 as *const c_void, 4);
            let s = AudioUnitInitialize(self.unit);
            if s != NO_ERR {
                return Err(format!("{} did not initialize (error {s})", self.info.name));
            }
        }
        self.ready = true;
        Ok(())
    }

    /// Runs the unit over the channels in place. Doesn't allocate. False if it isn't ready or fails,
    /// which leaves the audio as it came in.
    pub fn render(&mut self, channels: &mut [&mut [f32]]) -> bool {
        if !self.ready || channels.is_empty() {
            return false;
        }
        let n = channels.len().min(self.feed.channels);
        let total = channels[0].len();
        let mut at = 0;
        while at < total {
            let frames = (total - at).min(self.max_frames);
            for c in 0..self.feed.channels {
                let src = &channels[c.min(channels.len() - 1)][at..at + frames];
                self.feed.scratch[c][..frames].copy_from_slice(src);
            }
            self.list.number_buffers = self.feed.channels as u32;
            for c in 0..self.feed.channels {
                let b = &mut self.list.buffers[c];
                b.number_channels = 1;
                b.data_byte_size = (frames * 4) as u32;
                b.data = if c < n { channels[c][at..].as_mut_ptr() as *mut c_void } else { null_mut() };
            }
            let time = AudioTimeStamp {
                sample_time: self.sample_time,
                host_time: 0,
                rate_scalar: 0.0,
                word_clock_time: 0,
                smpte_time: SmpteTime::default(),
                flags: TIMESTAMP_SAMPLE_TIME_VALID,
                reserved: 0,
            };
            let mut flags: AudioUnitRenderActionFlags = 0;
            // SAFETY: the list holds `feed.channels` buffers of `frames` samples each, the unit is
            // initialized for that many channels and frames, and its input callback reads the feed.
            let s = unsafe { AudioUnitRender(self.unit, &mut flags, &time, 0, frames as u32, &mut *self.list as *mut List as *mut AudioBufferList) };
            if s != NO_ERR {
                return false;
            }
            // A unit may hand back its own buffers instead of filling ours.
            for (b, ch) in self.list.buffers.iter().zip(channels.iter_mut()).take(n) {
                let ours = ch[at..].as_mut_ptr() as *mut c_void;
                if !b.data.is_null() && b.data != ours {
                    // SAFETY: the unit's buffer holds at least `frames` samples for this render.
                    let theirs = unsafe { std::slice::from_raw_parts(b.data as *const f32, frames) };
                    ch[at..at + frames].copy_from_slice(theirs);
                }
            }
            self.sample_time += frames as f64;
            at += frames;
        }
        true
    }

    /// Clears the unit's tails and delay lines.
    pub fn reset(&mut self) {
        // SAFETY: the unit is open.
        unsafe {
            AudioUnitReset(self.unit, SCOPE_GLOBAL, 0);
        }
    }

    /// Every parameter in the global scope.
    pub fn params(&self) -> Vec<ParamDesc> {
        let mut out = Vec::new();
        // SAFETY: sizes come from the unit, and each info struct is the size the API defines.
        unsafe {
            let mut size: u32 = 0;
            let mut writable: u8 = 0;
            if AudioUnitGetPropertyInfo(self.unit, PROP_PARAMETER_LIST, SCOPE_GLOBAL, 0, &mut size, &mut writable) != NO_ERR || size == 0 {
                return out;
            }
            let mut ids = vec![0u32; size as usize / 4];
            if AudioUnitGetProperty(self.unit, PROP_PARAMETER_LIST, SCOPE_GLOBAL, 0, ids.as_mut_ptr() as *mut c_void, &mut size) != NO_ERR {
                return out;
            }
            ids.truncate(size as usize / 4);
            for id in ids {
                let mut p: AudioUnitParameterInfo = std::mem::zeroed();
                let mut sz = size_of_u32::<AudioUnitParameterInfo>();
                if AudioUnitGetProperty(self.unit, PROP_PARAMETER_INFO, SCOPE_GLOBAL, id, &mut p as *mut _ as *mut c_void, &mut sz) != NO_ERR {
                    continue;
                }
                let mut name = String::new();
                if p.flags & PARAM_FLAG_HAS_CF_NAME_STRING != 0 && !p.cf_name_string.is_null() {
                    name = string_from_cf(p.cf_name_string).unwrap_or_default();
                    if p.flags & PARAM_FLAG_CF_NAME_RELEASE != 0 {
                        CFRelease(p.cf_name_string);
                    }
                }
                if name.is_empty() {
                    name = CStr::from_ptr(p.name.as_ptr()).to_string_lossy().into_owned();
                }
                let mut choices = Vec::new();
                if p.unit == UNIT_INDEXED || p.flags & PARAM_FLAG_VALUES_HAVE_STRINGS != 0 {
                    let mut list: CFArrayRef = null();
                    let mut sz = size_of_u32::<CFArrayRef>();
                    if AudioUnitGetProperty(self.unit, PROP_PARAMETER_VALUE_STRINGS, SCOPE_GLOBAL, id, &mut list as *mut _ as *mut c_void, &mut sz) == NO_ERR && !list.is_null() {
                        for i in 0..CFArrayGetCount(list) {
                            choices.push(string_from_cf(CFArrayGetValueAtIndex(list, i)).unwrap_or_default());
                        }
                        CFRelease(list);
                    }
                }
                out.push(ParamDesc {
                    id,
                    name,
                    unit: unit_name(p.unit).to_string(),
                    min: p.min_value,
                    max: p.max_value,
                    default: p.default_value,
                    choices,
                    writable: p.flags & PARAM_FLAG_IS_WRITABLE != 0,
                });
            }
        }
        out
    }

    pub fn get(&self, id: u32) -> Option<f32> {
        let mut v = 0.0f32;
        // SAFETY: the unit is open.
        (unsafe { AudioUnitGetParameter(self.unit, id, SCOPE_GLOBAL, 0, &mut v) } == NO_ERR).then_some(v)
    }

    /// Sets a parameter and reads it back, then tells the unit's listeners (its own window among them).
    pub fn set(&self, id: u32, value: f32) -> Result<f32, String> {
        // SAFETY: the unit is open.
        let s = unsafe { AudioUnitSetParameter(self.unit, id, SCOPE_GLOBAL, 0, value, 0) };
        if s != NO_ERR {
            return Err(format!("{} refused parameter {id} (error {s})", self.info.name));
        }
        let p = AudioUnitParameter {
            audio_unit: self.unit,
            parameter_id: id,
            scope: SCOPE_GLOBAL,
            element: 0,
        };
        // SAFETY: p names this open unit; null listener and object notify every listener.
        unsafe {
            AUParameterListenerNotify(null_mut(), null_mut(), &p);
        }
        self.get(id).ok_or_else(|| format!("{} would not read parameter {id} back", self.info.name))
    }

    /// The unit's whole state, as it gives it to a host saving a project: its class info, as a binary plist.
    pub fn state(&self) -> Option<Vec<u8>> {
        // SAFETY: class info is a property list the caller owns and releases; so is the data made from it.
        unsafe {
            let mut list: CFTypeRef = null();
            let mut sz = size_of_u32::<CFTypeRef>();
            if AudioUnitGetProperty(self.unit, PROP_CLASS_INFO, SCOPE_GLOBAL, 0, &mut list as *mut _ as *mut c_void, &mut sz) != NO_ERR || list.is_null() {
                return None;
            }
            let data = CFPropertyListCreateData(null(), list, CF_PROPERTY_LIST_BINARY, 0, null_mut());
            CFRelease(list);
            if data.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(CFDataGetBytePtr(data), CFDataGetLength(data).max(0) as usize).to_vec();
            CFRelease(data);
            Some(bytes)
        }
    }

    /// Restores a state `state` made. Then tells listeners that the values changed.
    pub fn restore(&self, bytes: &[u8]) -> Result<(), String> {
        // SAFETY: the data and the list made from it are released here; the unit copies what it keeps.
        let s = unsafe {
            let data = CFDataCreate(null(), bytes.as_ptr(), bytes.len() as isize);
            if data.is_null() {
                return Err("could not hold the state".into());
            }
            let list = CFPropertyListCreateWithData(null(), data, 0, null_mut(), null_mut());
            CFRelease(data);
            if list.is_null() {
                return Err("the saved state is not a property list".into());
            }
            let s = AudioUnitSetProperty(self.unit, PROP_CLASS_INFO, SCOPE_GLOBAL, 0, &list as *const CFTypeRef as *const c_void, size_of_u32::<CFTypeRef>());
            CFRelease(list);
            s
        };
        if s != NO_ERR {
            return Err(format!("{} refused the saved state (error {s})", self.info.name));
        }
        for p in self.params() {
            let ap = AudioUnitParameter {
                audio_unit: self.unit,
                parameter_id: p.id,
                scope: SCOPE_GLOBAL,
                element: 0,
            };
            // SAFETY: as in `set`.
            unsafe {
                AUParameterListenerNotify(null_mut(), null_mut(), &ap);
            }
        }
        Ok(())
    }

    /// The unit's latency in seconds.
    pub fn latency_seconds(&self) -> f64 {
        self.seconds(PROP_LATENCY)
    }

    /// How long the unit rings after its input stops, in seconds.
    pub fn tail_seconds(&self) -> f64 {
        self.seconds(PROP_TAIL_TIME)
    }

    fn seconds(&self, prop: u32) -> f64 {
        let mut v = 0.0f64;
        let mut sz = 8u32;
        // SAFETY: both properties are a Float64.
        let s = unsafe { AudioUnitGetProperty(self.unit, prop, SCOPE_GLOBAL, 0, &mut v as *mut f64 as *mut c_void, &mut sz) };
        if s == NO_ERR && v.is_finite() {
            v.max(0.0)
        } else {
            0.0
        }
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        let unit = self.unit as usize;
        let ready = self.ready;
        let ui = self.ui.clone();
        // Its input callback reads the feed until the unit is gone.
        let feed = std::mem::replace(&mut self.feed, Box::new(Feed { scratch: Vec::new(), channels: 0 }));
        let close = move || {
            // The window goes first, while the unit is still open.
            ui.retire();
            let unit = unit as AudioComponentInstance;
            // SAFETY: the unit is open and nothing renders it any more (see Slot::install).
            unsafe {
                if ready {
                    AudioUnitUninitialize(unit);
                }
                AudioComponentInstanceDispose(unit);
            }
            drop(feed);
        };
        // Never waits for the main thread, which may be waiting for this one. Without a main run
        // loop no window was ever opened, so the unit can go here.
        if main_thread::is_main() || !main_thread::has_loop() {
            close();
        } else {
            main_thread::post(close);
        }
    }
}

fn size_of_u32<T>() -> u32 {
    std::mem::size_of::<T>() as u32
}

fn unit_name(unit: u32) -> &'static str {
    match unit {
        UNIT_HERTZ => "Hz",
        UNIT_DECIBELS => "dB",
        UNIT_PERCENT => "%",
        UNIT_SECONDS => "s",
        UNIT_MILLISECONDS => "ms",
        UNIT_BOOLEAN => "on/off",
        UNIT_INDEXED => "choice",
        _ => "",
    }
}

/// The unit a plugin runs. The audio thread renders through `render`, which never blocks; other
/// threads load, configure and reach the unit through the rest, one at a time.
pub struct Slot {
    current: AtomicPtr<Hosted>,
    rendering: AtomicBool,
    control: Mutex<Setup>,
    // The loaded unit's latency and tail in samples, kept for any thread, the audio thread included.
    latency: AtomicU32,
    tail: AtomicU32,
}

/// What the unit runs at, kept so a unit loaded later starts the same way.
#[derive(Clone, Copy)]
struct Setup {
    sample_rate: f64,
    channels: usize,
    max_frames: usize,
}

impl Default for Slot {
    fn default() -> Self {
        Slot {
            current: AtomicPtr::new(null_mut()),
            rendering: AtomicBool::new(false),
            control: Mutex::new(Setup {
                sample_rate: 48000.0,
                channels: 2,
                max_frames: 1024,
            }),
            latency: AtomicU32::new(0),
            tail: AtomicU32::new(0),
        }
    }
}

impl Slot {
    /// The loaded unit's latency in samples at the current rate. Doesn't block.
    pub fn latency_samples(&self) -> u32 {
        self.latency.load(Ordering::Relaxed)
    }

    /// How long the loaded unit rings on, in samples. Doesn't block.
    pub fn tail_samples(&self) -> u32 {
        self.tail.load(Ordering::Relaxed)
    }

    fn measure(&self, unit: Option<&Hosted>, sample_rate: f64) {
        let (l, t) = unit.map(|h| (h.latency_seconds(), h.tail_seconds())).unwrap_or((0.0, 0.0));
        self.latency.store((l * sample_rate).round().min(u32::MAX as f64) as u32, Ordering::Relaxed);
        self.tail.store((t * sample_rate).ceil().min(u32::MAX as f64) as u32, Ordering::Relaxed);
    }

    /// Runs the loaded unit over the channels in place. Never blocks or allocates. False when
    /// nothing is loaded or the unit failed, which leaves the audio as it was.
    pub fn render(&self, channels: &mut [&mut [f32]]) -> bool {
        self.rendering.store(true, Ordering::SeqCst);
        let p = self.current.load(Ordering::SeqCst);
        // SAFETY: `install` swaps the pointer and then waits until `rendering` is false before it
        // drops the old unit, so the unit seen here stays alive until the store below. Only this
        // thread renders, and `configure` runs while the host isn't rendering.
        let done = !p.is_null() && unsafe { (*p).render(channels) };
        self.rendering.store(false, Ordering::SeqCst);
        done
    }

    /// Sets what the unit runs at and configures the loaded one. Call while the host isn't rendering.
    pub fn configure(&self, sample_rate: f64, channels: usize, max_frames: usize) -> Result<(), String> {
        let mut setup = self.control.lock().map_err(|_| "the slot's lock is poisoned")?;
        *setup = Setup {
            sample_rate,
            channels,
            max_frames,
        };
        let p = self.current.load(Ordering::SeqCst);
        if p.is_null() {
            self.measure(None, sample_rate);
            return Ok(());
        }
        // SAFETY: the lock keeps install away, and the caller keeps the render away.
        let r = unsafe { (*p).configure(sample_rate, channels, max_frames) };
        self.measure(Some(unsafe { &*p }), sample_rate);
        r
    }

    /// Clears the loaded unit's tails. Call while the host isn't rendering.
    pub fn reset(&self) {
        if let Ok(_setup) = self.control.lock() {
            let p = self.current.load(Ordering::SeqCst);
            if !p.is_null() {
                // SAFETY: as in `configure`.
                unsafe { (*p).reset() }
            }
        }
    }

    /// Configures a unit the way the slot runs and puts it in place of the one loaded, or empties
    /// the slot with None. The old unit is dropped once no render uses it.
    pub fn install(&self, unit: Option<Hosted>) -> Result<(), String> {
        let setup = self.control.lock().map_err(|_| "the slot's lock is poisoned")?;
        let new = match unit {
            Some(mut h) => {
                h.configure(setup.sample_rate, setup.channels, setup.max_frames)?;
                self.measure(Some(&h), setup.sample_rate);
                Box::into_raw(Box::new(h))
            }
            None => {
                self.measure(None, setup.sample_rate);
                null_mut()
            }
        };
        let old = self.current.swap(new, Ordering::SeqCst);
        while self.rendering.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        // Dropped after the lock, since an effect may call its host while it closes.
        drop(setup);
        if !old.is_null() {
            // SAFETY: old came from Box::into_raw above; it is out of the slot, and no render holds it.
            drop(unsafe { Box::from_raw(old) });
        }
        Ok(())
    }

    /// Runs `f` on the loaded unit, away from loads. None if nothing is loaded.
    pub fn with<R>(&self, f: impl FnOnce(&Hosted) -> R) -> Option<R> {
        let _setup = self.control.lock().ok()?;
        let p = self.current.load(Ordering::SeqCst);
        // SAFETY: the lock keeps install from dropping the unit while f runs.
        (!p.is_null()).then(|| f(unsafe { &*p }))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let p = *self.current.get_mut();
        if !p.is_null() {
            // SAFETY: p came from Box::into_raw in install, and a slot being dropped renders nothing.
            drop(unsafe { Box::from_raw(p) });
        }
    }
}
