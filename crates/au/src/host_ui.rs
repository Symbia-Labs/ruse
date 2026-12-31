//! Shows a hosted unit's own window, so a person can see and touch what an agent set.
//!
//! The view is the one the unit gives any host: its Cocoa view (kAudioUnitProperty_CocoaUI), or
//! Apple's generic view of its parameters when it has none. It opens in a window of its own,
//! beside the host, since a host like Resolve shows only Plugin Host's own parameters.
//!
//! AppKit runs on the main thread only, so every window call is queued there. Nothing here ever
//! waits on the main thread while a lock is held, and a window is closed before its unit goes.

use crate::objc::*;
use crate::sys::*;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::Arc;

/// The window of one hosted unit. Shared with the main-thread work queued for it.
pub(crate) struct Ui {
    unit: AudioComponentInstance,
    title: String,
    // False once the unit is going: queued work then leaves it alone.
    alive: AtomicBool,
    window: AtomicPtr<c_void>,
    // Whether any window work was ever queued, so a unit never shown never waits on the main thread.
    used: AtomicBool,
}

// The unit pointer is only touched on the main thread, while `alive` says the unit is open.
unsafe impl Send for Ui {}
unsafe impl Sync for Ui {}

impl Ui {
    pub(crate) fn new(unit: AudioComponentInstance, title: &str) -> Arc<Ui> {
        Arc::new(Ui {
            unit,
            title: title.to_string(),
            alive: AtomicBool::new(true),
            window: AtomicPtr::new(null_mut()),
            used: AtomicBool::new(false),
        })
    }

    /// Opens the window, or brings it to the front. Returns at once; the window opens on the main thread.
    pub(crate) fn show(self: &Arc<Ui>) {
        self.queue(show_on_main);
    }

    /// Closes the window if it is open. Returns at once.
    pub(crate) fn hide(self: &Arc<Ui>) {
        self.queue(hide_on_main);
    }

    pub(crate) fn is_open(&self) -> bool {
        let w = self.window.load(Ordering::SeqCst);
        // SAFETY: a window pointer here is retained until `close_now` releases it and clears it.
        !w.is_null() && unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> i8 = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            f(w, sel("isVisible")) != 0
        }
    }

    fn queue(self: &Arc<Ui>, work: extern "C" fn(*mut c_void)) {
        self.used.store(true, Ordering::SeqCst);
        let ctx = Arc::into_raw(self.clone()) as *mut c_void;
        // SAFETY: the work takes back the Arc it is handed. The main queue lives for the process.
        unsafe { dispatch_async_f(&_dispatch_main_q as *const c_void, ctx, work) }
    }

    /// Before the unit is disposed: stops queued work and closes the window, on the main thread,
    /// waiting for it. The caller must hold no lock the main thread could be waiting on.
    pub(crate) fn retire(self: &Arc<Ui>) {
        self.alive.store(false, Ordering::SeqCst);
        if !self.used.load(Ordering::SeqCst) {
            return;
        }
        let ctx = Arc::into_raw(self.clone()) as *mut c_void;
        // SAFETY: as in `queue`; on the main thread already, run it here, since a sync would deadlock.
        unsafe {
            if pthread_main_np() != 0 {
                close_on_main(ctx);
            } else {
                dispatch_sync_f(&_dispatch_main_q as *const c_void, ctx, close_on_main);
            }
        }
    }

    /// Main thread only.
    unsafe fn close_now(&self) {
        let w = self.window.swap(null_mut(), Ordering::SeqCst);
        if !w.is_null() {
            msg0(w, "close");
            msg0(w, "release");
        }
    }
}

extern "C" fn show_on_main(ctx: *mut c_void) {
    // SAFETY: ctx came from Arc::into_raw in `queue`. This runs on the main thread, where AppKit
    // lives, and `alive` is checked there, before the unit is used: `retire` clears it and then
    // waits for the main thread, so the unit is open for as long as this runs.
    unsafe {
        let ui = Arc::from_raw(ctx as *const Ui);
        if !ui.alive.load(Ordering::SeqCst) {
            return;
        }
        let existing = ui.window.load(Ordering::SeqCst);
        if !existing.is_null() {
            msg1(existing, "makeKeyAndOrderFront:", null());
            return;
        }
        let pool = objc_autoreleasePoolPush();
        let view = cocoa_view(ui.unit).or_else(|| generic_view(ui.unit));
        if let Some(view) = view {
            let mut frame = frame_of(view);
            if frame.size.width < 50.0 || frame.size.height < 30.0 {
                frame.size = NSSize { width: 480.0, height: 320.0 };
            }
            frame.x = 0.0;
            frame.y = 0.0;
            let window = msg0(class("NSWindow"), "alloc");
            // titled | closable | miniaturizable, buffered backing.
            let init: unsafe extern "C" fn(Id, Sel, NSRect, usize, usize, i8) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let window = init(window, sel("initWithContentRect:styleMask:backing:defer:"), frame, 1 | 2 | 4, 2, 0);
            if !window.is_null() {
                msg_bool(window, "setReleasedWhenClosed:", false);
                msg1(window, "setContentView:", view);
                let title = cf_string(&ui.title);
                msg1(window, "setTitle:", title);
                CFRelease(title);
                // Floating, so it stays over the host's window.
                msg_int(window, "setLevel:", 3);
                msg0(window, "center");
                msg1(window, "makeKeyAndOrderFront:", null());
                ui.window.store(window, Ordering::SeqCst);
            }
        }
        objc_autoreleasePoolPop(pool);
    }
}

extern "C" fn hide_on_main(ctx: *mut c_void) {
    // SAFETY: as in show_on_main.
    unsafe {
        let ui = Arc::from_raw(ctx as *const Ui);
        ui.close_now();
    }
}

extern "C" fn close_on_main(ctx: *mut c_void) {
    // SAFETY: as in show_on_main; called by `retire` on the main thread.
    unsafe {
        let ui = Arc::from_raw(ctx as *const Ui);
        ui.close_now();
    }
}

/// The unit's own Cocoa view, autoreleased, or None if it has none.
///
/// # Safety
/// Main thread only, with `unit` open.
unsafe fn cocoa_view(unit: AudioComponentInstance) -> Option<Id> {
    let mut size: u32 = 0;
    let mut writable: u8 = 0;
    if AudioUnitGetPropertyInfo(unit, PROP_COCOA_UI, SCOPE_GLOBAL, 0, &mut size, &mut writable) != NO_ERR || (size as usize) < 2 * size_of::<usize>() {
        return None;
    }
    // AudioUnitCocoaViewInfo: a bundle URL, then one or more class names. The caller releases all of them.
    let count = size as usize / size_of::<usize>();
    let mut info = vec![null::<c_void>(); count];
    if AudioUnitGetProperty(unit, PROP_COCOA_UI, SCOPE_GLOBAL, 0, info.as_mut_ptr() as *mut c_void, &mut size) != NO_ERR {
        return None;
    }
    let (url, class_name) = (info[0], info[1]);
    let mut view = None;
    if !url.is_null() && !class_name.is_null() {
        // NSURL and NSString are the same objects as CFURL and CFString.
        let bundle = msg1(class("NSBundle"), "bundleWithURL:", url);
        if !bundle.is_null() {
            let cls = msg1(bundle, "classNamed:", class_name);
            if !cls.is_null() {
                let factory = msg0(msg0(cls, "alloc"), "init");
                if !factory.is_null() {
                    let make: unsafe extern "C" fn(Id, Sel, AudioComponentInstance, NSSize) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
                    let v = make(factory, sel("uiViewForAudioUnit:withSize:"), unit, NSSize { width: 0.0, height: 0.0 });
                    msg0(factory, "release");
                    if !v.is_null() {
                        view = Some(v);
                    }
                }
            }
        }
    }
    for p in info.iter().filter(|p| !p.is_null()) {
        CFRelease(*p);
    }
    view
}

/// Apple's view of the unit's parameters, autoreleased.
///
/// # Safety
/// Main thread only, with `unit` open.
unsafe fn generic_view(unit: AudioComponentInstance) -> Option<Id> {
    let cls = class("AUGenericView");
    if cls.is_null() {
        return None;
    }
    let v = msg1(msg0(cls, "alloc"), "initWithAudioUnit:", unit);
    (!v.is_null()).then(|| msg0(v, "autorelease"))
}

fn size_of<T>() -> usize {
    std::mem::size_of::<T>()
}
