//! The few Objective-C and AppKit calls the windows need, made straight to the runtime, since RUSE
//! has no dependencies. AppKit runs on the main thread only.

use std::ffi::{c_char, c_void};

pub(crate) type Id = *mut c_void;
pub(crate) type Sel = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct NSSize {
    pub width: f64,
    pub height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct NSRect {
    pub x: f64,
    pub y: f64,
    pub size: NSSize,
}

#[link(name = "objc")]
extern "C" {
    pub(crate) fn objc_getClass(name: *const c_char) -> Id;
    pub(crate) fn sel_registerName(name: *const c_char) -> Sel;
    pub(crate) fn objc_msgSend();
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn objc_msgSend_stret();
    pub(crate) fn objc_autoreleasePoolPush() -> *mut c_void;
    pub(crate) fn objc_autoreleasePoolPop(pool: *mut c_void);
}

// AppKit for the window, CoreAudioKit for the generic view.
#[link(name = "AppKit", kind = "framework")]
extern "C" {}
#[link(name = "CoreAudioKit", kind = "framework")]
extern "C" {}

extern "C" {
    pub(crate) static _dispatch_main_q: c_void;
    pub(crate) fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    pub(crate) fn dispatch_sync_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    pub(crate) fn pthread_main_np() -> i32;
}

pub(crate) fn sel(name: &str) -> Sel {
    let c = std::ffi::CString::new(name).unwrap_or_default();
    // SAFETY: the name is a valid C string; selectors live for the process.
    unsafe { sel_registerName(c.as_ptr()) }
}

pub(crate) fn class(name: &str) -> Id {
    let c = std::ffi::CString::new(name).unwrap_or_default();
    // SAFETY: as above; null if the class isn't loaded.
    unsafe { objc_getClass(c.as_ptr()) }
}

// Typed views of objc_msgSend. Each is only sound for a method with that exact signature.
pub(crate) unsafe fn msg0(obj: Id, s: &str) -> Id {
    let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(obj, sel(s))
}
pub(crate) unsafe fn msg1(obj: Id, s: &str, a: *const c_void) -> Id {
    let f: unsafe extern "C" fn(Id, Sel, *const c_void) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(obj, sel(s), a)
}
pub(crate) unsafe fn msg_bool(obj: Id, s: &str, a: bool) {
    let f: unsafe extern "C" fn(Id, Sel, i8) = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(obj, sel(s), a as i8)
}
pub(crate) unsafe fn msg_int(obj: Id, s: &str, a: isize) {
    let f: unsafe extern "C" fn(Id, Sel, isize) = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(obj, sel(s), a)
}
pub(crate) unsafe fn frame_of(view: Id) -> NSRect {
    #[cfg(target_arch = "x86_64")]
    {
        let mut r = NSRect::default();
        let f: unsafe extern "C" fn(*mut NSRect, Id, Sel) = std::mem::transmute(objc_msgSend_stret as unsafe extern "C" fn());
        f(&mut r, view, sel("frame"));
        r
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let f: unsafe extern "C" fn(Id, Sel) -> NSRect = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f(view, sel("frame"))
    }
}
