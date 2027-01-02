//! Runs Plugin Host in a program whose main thread runs an event loop, as a host's does, with
//! effects that note which thread opens, asks and closes them. JUCE and Qt effects take the thread
//! that opens them as their window's thread, so each of those must be the main thread, whoever asks.
//!
//! The test harness keeps the main thread to itself, so this is a program of its own: the checks run
//! on a second thread while the main one runs the loop.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    mac::main()
}

#[cfg(target_os = "macos")]
mod mac {
    use plugin_host_au::{PluginHost, PluginHostFactory};
    use ruse_au::main_thread::{self, Wait};
    use ruse_au::sys::*;
    use ruse_core::remote;
    use ruse_core::value::{parse, Json};
    use ruse_core::{BusInfo, Channels, Extension, Layout, ParamInfo, ParamSet, Plugin, ProcessContext, Setup};
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    type Factory = unsafe extern "C" fn(*const AudioComponentDescription) -> *mut PlugInInterface;

    #[link(name = "AudioToolbox", kind = "framework")]
    extern "C" {
        fn AudioComponentRegister(desc: *const AudioComponentDescription, name: CFStringRef, version: u32, factory: Factory) -> *mut c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopDefaultMode: CFTypeRef;
        fn CFRunLoopRunInMode(mode: CFTypeRef, seconds: f64, one: u8) -> i32;
    }
    #[link(name = "AppKit", kind = "framework")]
    extern "C" {
        fn NSApplicationLoad() -> i8;
    }

    /// What each effect saw: the call and whether it came on the main thread.
    static SEEN: Mutex<Vec<(&str, bool)>> = Mutex::new(Vec::new());
    static OPEN: AtomicUsize = AtomicUsize::new(0);

    fn note(what: &'static str) {
        SEEN.lock().unwrap().push((what, main_thread::is_main()));
    }

    struct Witness(ParamSet);

    impl Default for Witness {
        fn default() -> Self {
            note("open");
            OPEN.fetch_add(1, Ordering::SeqCst);
            Witness(ParamSet::new(&[ParamInfo::knob("gain", "Gain", "dB", -12.0, 12.0, 0.0)]))
        }
    }

    impl Drop for Witness {
        fn drop(&mut self) {
            note("close");
            OPEN.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct Asked;
    impl Extension for Asked {
        fn save(&self) -> Vec<u8> {
            note("save");
            b"x".to_vec()
        }
        fn load(&self, _: &[u8]) -> bool {
            note("restore");
            true
        }
    }

    impl Plugin for Witness {
        fn layout(&self) -> Layout {
            Layout {
                inputs: &[BusInfo { name: "Main", channels: Channels::Range { min: 1, max: 2 } }],
                outputs: &[BusInfo { name: "Main", channels: Channels::SameAsInput }],
            }
        }
        fn params(&self) -> &ParamSet {
            &self.0
        }
        fn prepare(&mut self, _: &Setup) {}
        fn process(&mut self, _: &mut [&mut [f32]], _: &ProcessContext) {}
        fn extension(&self) -> Option<Arc<dyn Extension>> {
            Some(Arc::new(Asked))
        }
    }

    ruse_au::export_au! { plugin: Witness, factory: WitnessFactory }

    fn description(subtype: &[u8; 4], maker: &[u8; 4]) -> AudioComponentDescription {
        AudioComponentDescription {
            component_type: fourcc(b"aufx"),
            component_sub_type: fourcc(subtype),
            component_manufacturer: fourcc(maker),
            component_flags: 0,
            component_flags_mask: 0,
        }
    }

    fn register(subtype: &[u8; 4], maker: &[u8; 4], name: &str, factory: Factory) {
        // SAFETY: the description is copied, and the name lives on.
        let c = unsafe { AudioComponentRegister(&description(subtype, maker), cf_string(name), 1, factory) };
        assert!(!c.is_null(), "{name} registers");
    }

    fn ask(ext: &Arc<dyn Extension>, text: &str) -> Json {
        let req = parse(text).unwrap();
        let op = req.get("op").and_then(Json::as_str).unwrap().to_string();
        ext.handle(&op, &req).unwrap()
    }

    fn ok(r: &Json) -> bool {
        r.get("ok") == Some(&Json::Bool(true))
    }

    fn settle(what: &str, done: impl Fn() -> bool) {
        let began = Instant::now();
        while !done() {
            assert!(began.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Keeps the main thread from its loop for a while, as a host opening a project does.
    fn block_main(time: Duration) {
        main_thread::post(move || std::thread::sleep(time));
        std::thread::sleep(Duration::from_millis(100));
    }

    fn all_on_main(what: &str) {
        let seen = std::mem::take(&mut *SEEN.lock().unwrap());
        assert!(!seen.is_empty(), "{what}: the effect was used");
        assert!(seen.iter().all(|(_, main)| *main), "{what}: {seen:?}");
    }

    const ONE: &str = r#"{"op":"load","unit":"aufx Wit1 Test"}"#;
    const TWO: &str = r#"{"op":"load","unit":"aufx Wit2 Test"}"#;

    /// An agent loads an effect, opens its window and swaps it, all from the live-control thread.
    fn swaps_from_another_thread() {
        let mut host = PluginHost::default();
        host.prepare(&Setup { sample_rate: 48000.0, channels: 2, max_block: 512 });
        let ext = host.extension().unwrap();
        // A host reads the state as soon as it is told of a change. It must get the new one.
        let told = Arc::new(Mutex::new(Vec::new()));
        let (reader, told2) = (Arc::downgrade(&ext), told.clone());
        ext.attach(Box::new(move || {
            if let Some(e) = reader.upgrade() {
                *told2.lock().unwrap() = e.save();
            }
        }));
        for round in 0..3 {
            for load in [ONE, TWO] {
                let began = Instant::now();
                let r = ask(&ext, load);
                assert!(ok(&r), "{}", r.compact());
                let code = if load == ONE { &b"aufx Wit1 Test"[..] } else { b"aufx Wit2 Test" };
                assert_eq!(&told.lock().unwrap()[8..8 + code.len()], code, "the host read the loaded effect");
                assert!(ok(&ask(&ext, r#"{"op":"show"}"#)));
                settle("its window opens", || ask(&ext, r#"{"op":"loaded"}"#).get("window_open") == Some(&Json::Bool(true)));
                assert!(ok(&ask(&ext, r#"{"op":"inner_set","param":"Gain","value":-3}"#)));
                let saved = ext.save();
                assert_eq!(&saved[8..8 + code.len()], code, "the saved name is the loaded effect's");
                assert!(began.elapsed() < Duration::from_secs(5), "round {round} took {:?}", began.elapsed());
            }
        }
        assert!(ok(&ask(&ext, r#"{"op":"unload"}"#)));
        assert_eq!(OPEN.load(Ordering::SeqCst), 0, "every effect was closed");
        all_on_main("swap");
    }

    /// A host restores a project on a thread of its own while its main thread is busy. The effect
    /// opens when the main thread is free, and a save before that loses nothing.
    fn restores_while_the_main_thread_is_busy() {
        let first = PluginHost::default();
        let ext = first.extension().unwrap();
        assert!(ok(&ask(&ext, ONE)));
        let saved = ext.save();

        let second = PluginHost::default();
        let again = second.extension().unwrap();
        block_main(Duration::from_secs(8));
        let began = Instant::now();
        assert!(again.load(&saved));
        assert!(again.save() == saved, "a save before the effect opens keeps it");
        assert!(ext.save() == saved, "and so does one while the effect can't be asked");
        let r = ask(&again, r#"{"op":"chooser"}"#);
        assert_eq!(r.get("loaded"), Some(&Json::Null), "{}", r.compact());
        assert!(began.elapsed() < Duration::from_secs(7), "the host didn't wait for its main thread: {:?}", began.elapsed());
        settle("the effect opens", || ask(&again, r#"{"op":"chooser"}"#).get("loaded") != Some(&Json::Null));
        assert!(ok(&ask(&again, r#"{"op":"inner_get","param":"Gain"}"#)));
        // Dropped here, not on the main thread: the effects still close there.
        drop((ext, again, first, second));
        settle("the effects close", || OPEN.load(Ordering::SeqCst) == 0);
        all_on_main("restore");
    }

    /// The host closes Plugin Host on its main thread while an agent's load waits for that thread.
    fn closes_while_a_request_waits() {
        let soon = Wait { start: Duration::from_secs(5), finish: Duration::from_secs(20), keep: false };
        let unit = main_thread::run(soon, || false, || {
            let mut unit: AudioComponentInstance = null_mut();
            // SAFETY: the component was registered in main, and the instance is checked below.
            unsafe {
                let c = AudioComponentFindNext(null_mut(), &description(b"PhsT", b"Test"));
                assert_eq!(AudioComponentInstanceNew(c, &mut unit), NO_ERR);
            }
            unit as usize
        })
        .unwrap();
        let listed = remote::instances();
        assert_eq!(listed.len(), 1, "{listed:?}");
        let it = listed[0].clone();
        let asking = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            it.request(parse(ONE).unwrap())
        });
        // The main thread is busy when the request comes, and then closes the unit, before the
        // request gets its turn.
        let took = main_thread::run(soon, || false, move || {
            std::thread::sleep(Duration::from_secs(1));
            let began = Instant::now();
            // SAFETY: the unit opened above, closed once.
            unsafe { AudioComponentInstanceDispose(unit as AudioComponentInstance) };
            began.elapsed()
        })
        .unwrap();
        assert!(took < Duration::from_secs(2), "closing took {took:?}");
        let reply = asking.join().unwrap();
        assert!(!reply.as_ref().is_ok_and(ok), "the load didn't happen: {reply:?}");
        settle("the effect closes", || OPEN.load(Ordering::SeqCst) == 0);
        assert!(remote::instances().is_empty());
    }

    pub fn main() {
        let dir = std::env::temp_dir().join(format!("ruse-main-{}", std::process::id()));
        std::env::set_var("RUSE_INSTANCES", dir.join("instances"));
        register(b"Wit1", b"Test", "Test: Witness One", WitnessFactory);
        register(b"Wit2", b"Test", "Test: Witness Two", WitnessFactory);
        register(b"PhsT", b"Test", "Test: Plugin Host", PluginHostFactory);
        // SAFETY: once, on the main thread, before any window.
        unsafe { NSApplicationLoad() };
        let checks = std::thread::spawn(|| {
            for (name, check) in [
                ("swaps_from_another_thread", swaps_from_another_thread as fn()),
                ("restores_while_the_main_thread_is_busy", restores_while_the_main_thread_is_busy),
                ("closes_while_a_request_waits", closes_while_a_request_waits),
            ] {
                check();
                println!("test {name} ... ok");
            }
        });
        let began = Instant::now();
        while !checks.is_finished() {
            assert!(began.elapsed() < Duration::from_secs(120), "a check hangs");
            // SAFETY: on the main thread. Returns at once when the loop has nothing to wait for.
            let r = unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.25, 0) };
            if r == 1 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let failed = checks.join().is_err();
        let _ = std::fs::remove_dir_all(&dir);
        std::process::exit(failed as i32);
    }
}
