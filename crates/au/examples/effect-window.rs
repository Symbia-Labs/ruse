//! Opens an installed effect and its window in a program of its own, and says whether the main
//! thread still answers. It shows which thread an effect has to be opened on, without a host:
//!
//! cargo run -p ruse-au --example effect-window -- "aufx nbeq appl" main
//! cargo run -p ruse-au --example effect-window -- "aufx nbeq appl" background
//!
//! `background` opens the effect on a second thread and its window on the main one, as Plugin Host
//! did before 0.2.1. Opens no audio device. Ends by itself, in about 20 seconds at most.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    mac::main()
}

#[cfg(target_os = "macos")]
mod mac {
    use ruse_au::host::{find, Hosted};
    use ruse_au::main_thread::{self, Wait};
    use std::ffi::{c_char, c_void};
    use std::time::{Duration, Instant};

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn objc_msgSend();
    }

    unsafe fn send(to: *mut c_void, name: &std::ffi::CStr) -> *mut c_void {
        let f: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(to, sel_registerName(name.as_ptr()))
    }

    fn open(codes: &str) -> Hosted {
        let info = find(codes).expect("an installed effect");
        let mut h = Hosted::open(&info).expect("it opens");
        h.configure(48000.0, 2, 512).expect("it starts");
        h
    }

    /// Whether the main thread runs something within two seconds.
    fn answers() -> bool {
        let wait = Wait { start: Duration::from_secs(2), finish: Duration::from_secs(2), keep: false };
        main_thread::run(wait, || false, || ()).is_ok()
    }

    fn end(text: &str) -> ! {
        println!("{text}");
        // SAFETY: leaves without cleaning up, since the main thread may be stuck.
        unsafe { libc_exit(0) }
    }

    extern "C" {
        #[link_name = "_exit"]
        fn libc_exit(code: i32) -> !;
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().collect();
        let (codes, background) = match args.get(1..3) {
            Some([c, m]) if m == "main" || m == "background" => (c.clone(), m == "background"),
            _ => end("usage: effect-window \"aufx nbeq appl\" main|background"),
        };
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(1));
            let long = Wait { start: Duration::from_secs(5), finish: Duration::from_secs(15), keep: false };
            let hosted = if background {
                open(&codes)
            } else {
                let c = codes.clone();
                main_thread::run(long, || false, move || open(&c)).unwrap_or_else(|e| end(&format!("the effect did not open: {e:?}")))
            };
            println!("{} opened on the {} thread", hosted.info().name, if background { "background" } else { "main" });
            hosted.show_window();
            let began = Instant::now();
            while began.elapsed() < Duration::from_secs(6) {
                std::thread::sleep(Duration::from_millis(500));
                if !answers() {
                    end("HUNG: the main thread stopped answering after the window was asked for");
                }
            }
            let seen = hosted.window_open();
            println!("window open: {seen}; the main thread answers");
            drop(hosted);
            std::thread::sleep(Duration::from_secs(1));
            end(if answers() { "OK: closed, and the main thread answers" } else { "HUNG: the main thread stopped answering after the effect was closed" });
        });
        // SAFETY: on the main thread, as AppKit needs. `run` doesn't return.
        unsafe {
            let app = send(objc_getClass(c"NSApplication".as_ptr()), c"sharedApplication");
            send(app, c"run");
        }
    }
}
