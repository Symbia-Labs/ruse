//! The window of a plugin that runs another effect: a searchable list of the installed effects,
//! and buttons to load one, open its own window, bypass it and remove it.
//!
//! A host finds the view through `kAudioUnitProperty_CocoaUI`, which names this bundle and a
//! factory class. NSBundle finds a class only when it is part of the bundle's own library, so
//! `chooser_class!` lays the factory out in the plugin's library as a compiler would, named after
//! the plugin, since every class in a process needs its own name. The factory asks the unit for
//! its token, a private property, and the token finds the plugin's extension here. The
//! view then works only through the extension's `handle`, with the ops live control uses.
//!
//! AppKit calls every method below on the main thread. None of them may panic, and none holds a
//! borrow of the view's state across a call that could come back into it.

use crate::objc::*;
use crate::sys::*;
use ruse_core::value::Json;
use ruse_core::Extension;
use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

/// The private property the factory reads: the instance's token, a `u64`. Apple keeps the ids
/// below 64000 for itself.
pub(crate) const PROP_TOKEN: u32 = 64_808;

static NEXT: AtomicU32 = AtomicU32::new(1);
static VIEW_CLASS: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static PLUGINS: Mutex<Vec<(u64, Weak<dyn Extension>)>> = Mutex::new(Vec::new());

/// A class as the Objective-C runtime lays it out in a library (`class_t` in Apple's objc4).
#[doc(hidden)]
#[repr(C)]
pub struct ObjcClass {
    pub isa: *const c_void,
    pub superclass: *const c_void,
    pub cache: *const c_void,
    pub vtable: *const c_void,
    pub data: *const ObjcClassData,
}

/// The fixed part of a class (`class_ro_t`). The factory has no variables, and its methods are
/// added at run time.
#[doc(hidden)]
#[repr(C)]
pub struct ObjcClassData {
    pub flags: u32,
    pub instance_start: u32,
    pub instance_size: u32,
    pub reserved: u32,
    pub ivar_layout: *const c_void,
    pub name: *const u8,
    pub lists: [*const c_void; 5],
}

/// The library's entry in the list of classes the runtime reads when it loads.
#[doc(hidden)]
#[repr(transparent)]
pub struct ObjcClassEntry(pub *const ObjcClass);

// SAFETY: the runtime owns these once the library loads, and guards them itself. Nothing here
// reads or writes their fields.
unsafe impl Sync for ObjcClass {}
unsafe impl Sync for ObjcClassData {}
unsafe impl Sync for ObjcClassEntry {}

/// Defines `RUSE_CHOOSER_CLASS`, a subclass of NSObject with the given name, in this library.
/// `export_au!` calls it for a plugin with `window: chooser`.
#[doc(hidden)]
#[macro_export]
macro_rules! chooser_class {
    ($name:expr) => {
        extern "C" {
            #[link_name = "OBJC_CLASS_$_NSObject"]
            static RUSE_NSOBJECT: $crate::chooser::ObjcClass;
            #[link_name = "OBJC_METACLASS_$_NSObject"]
            static RUSE_NSOBJECT_META: $crate::chooser::ObjcClass;
            #[link_name = "_objc_empty_cache"]
            static RUSE_EMPTY_CACHE: $crate::chooser::ObjcClass;
        }

        #[link_section = "__DATA,__objc_const"]
        static RUSE_CHOOSER_META_DATA: $crate::chooser::ObjcClassData = $crate::chooser::ObjcClassData {
            flags: 1, // a metaclass
            instance_start: 40,
            instance_size: 40,
            reserved: 0,
            ivar_layout: ::std::ptr::null(),
            name: $name.as_ptr(),
            lists: [::std::ptr::null(); 5],
        };

        #[link_section = "__DATA,__objc_const"]
        static RUSE_CHOOSER_DATA: $crate::chooser::ObjcClassData = $crate::chooser::ObjcClassData {
            flags: 0,
            instance_start: 8,
            instance_size: 8,
            reserved: 0,
            ivar_layout: ::std::ptr::null(),
            name: $name.as_ptr(),
            lists: [::std::ptr::null(); 5],
        };

        #[link_section = "__DATA,__objc_data"]
        static RUSE_CHOOSER_META: $crate::chooser::ObjcClass = $crate::chooser::ObjcClass {
            isa: &raw const RUSE_NSOBJECT_META as *const _,
            superclass: &raw const RUSE_NSOBJECT_META as *const _,
            cache: &raw const RUSE_EMPTY_CACHE as *const _,
            vtable: ::std::ptr::null(),
            data: &raw const RUSE_CHOOSER_META_DATA,
        };

        #[link_section = "__DATA,__objc_data"]
        static RUSE_CHOOSER_CLASS: $crate::chooser::ObjcClass = $crate::chooser::ObjcClass {
            isa: &raw const RUSE_CHOOSER_META as *const _,
            superclass: &raw const RUSE_NSOBJECT as *const _,
            cache: &raw const RUSE_EMPTY_CACHE as *const _,
            vtable: ::std::ptr::null(),
            data: &raw const RUSE_CHOOSER_DATA,
        };

        #[used]
        #[link_section = "__DATA,__objc_classlist,regular,no_dead_strip"]
        static RUSE_CHOOSER_ENTRY: $crate::chooser::ObjcClassEntry = $crate::chooser::ObjcClassEntry(&raw const RUSE_CHOOSER_CLASS);

        #[used]
        #[link_section = "__DATA,__objc_imageinfo,regular,no_dead_strip"]
        static RUSE_OBJC_IMAGE_INFO: [u32; 2] = [0, 64];
    };
}

/// One instance's entry. Dropping it takes the entry out, and an open view then says so.
pub(crate) struct Token {
    pub(crate) token: u64,
    class: &'static ObjcClass,
}

impl Token {
    /// None when the library isn't in a bundle, as in a test.
    pub(crate) fn new(class: &'static ObjcClass, ext: &Arc<dyn Extension>) -> Option<Token> {
        bundle()?;
        // The process is part of it, so a unit hosted in another process never matches here.
        let token = (std::process::id() as u64) << 32 | NEXT.fetch_add(1, Ordering::Relaxed) as u64;
        PLUGINS.lock().ok()?.push((token, Arc::downgrade(ext)));
        Some(Token { token, class })
    }

    /// This bundle and the factory's class name, as an `AudioUnitCocoaViewInfo` holds them. The
    /// caller releases both.
    pub(crate) fn view_info(&self) -> Option<[CFTypeRef; 2]> {
        view_class(self.class)?;
        // SAFETY: the class is registered, so it has a name; the strings are released here, and the
        // URL is retained past the pool for the caller.
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let path = cf_string(bundle()?.to_str()?);
            let url = msg0(msg1(class("NSURL"), "fileURLWithPath:", path), "retain");
            CFRelease(path);
            objc_autoreleasePoolPop(pool);
            let name = CStr::from_ptr(class_getName(self.class as *const ObjcClass as Id)).to_str().ok()?;
            (!url.is_null()).then(|| [url as CFTypeRef, cf_string(name) as CFTypeRef])
        }
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        if let Ok(mut l) = PLUGINS.lock() {
            l.retain(|(t, _)| *t != self.token);
        }
    }
}

fn plugin(token: u64) -> Option<Weak<dyn Extension>> {
    PLUGINS.lock().ok()?.iter().find(|(t, _)| *t == token).map(|(_, e)| e.clone())
}

#[repr(C)]
struct Super {
    receiver: Id,
    class: Id,
}

type Imp = unsafe extern "C" fn();

#[link(name = "objc")]
extern "C" {
    fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn class_addMethod(class: Id, name: Sel, imp: Imp, types: *const c_char) -> i8;
    fn class_addIvar(class: Id, name: *const c_char, size: usize, alignment: u8, types: *const c_char) -> i8;
    fn object_setInstanceVariable(obj: Id, name: *const c_char, value: *mut c_void) -> *mut c_void;
    fn object_getInstanceVariable(obj: Id, name: *const c_char, out: *mut *mut c_void) -> *mut c_void;
    fn objc_msgSendSuper();
    fn class_getName(class: Id) -> *const c_char;
}

#[repr(C)]
struct DlInfo {
    file: *const c_char,
    base: *mut c_void,
    name: *const c_char,
    addr: *mut c_void,
}

extern "C" {
    fn dladdr(addr: *const c_void, info: *mut DlInfo) -> i32;
}

const STATE: &CStr = c"ruse_state";
const WIDTH: f64 = 460.0;
const HEIGHT: f64 = 480.0;

// Autoresizing masks.
const STICK_RIGHT: isize = 1;
const GROW_WIDTH: isize = 2;
const STICK_TOP: isize = 8;
const GROW_HEIGHT: isize = 16;

/// The `.component` this library was loaded from.
fn bundle() -> Option<&'static std::path::Path> {
    static PATH: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        let mut info = DlInfo { file: null(), base: null_mut(), name: null(), addr: null_mut() };
        // SAFETY: the address is this library's own, and dladdr fills info when it returns nonzero.
        let file = unsafe {
            if dladdr(&NEXT as *const _ as *const c_void, &mut info) == 0 || info.file.is_null() {
                return None;
            }
            CStr::from_ptr(info.file).to_str().ok()?
        };
        let macos = std::path::Path::new(file).parent()?;
        let contents = macos.parent()?;
        (macos.ends_with("Contents/MacOS")).then(|| contents.parent().map(|p| p.to_path_buf())).flatten()
    })
    .as_deref()
}

/// The view's class, made once, along with the factory's methods.
fn view_class(factory: &'static ObjcClass) -> Option<Id> {
    static VIEW: OnceLock<usize> = OnceLock::new();
    let c = *VIEW
        .get_or_init(|| {
            // Where this library sits in memory is a name no other loaded library has.
            let view = format!("RuseChooserView_{:x}", &NEXT as *const _ as usize);
            // SAFETY: each method's function has the signature its selector is called with, and
            // the type strings only describe them.
            unsafe {
                // The first message sets the class up for use, which must come before new methods.
                let c = msg0(factory as *const ObjcClass as Id, "class");
                add(c, "interfaceVersion", interface_version as unsafe extern "C" fn(Id, Sel) -> u32 as *const (), c"I@:");
                add(c, "uiViewForAudioUnit:withSize:", make_view as unsafe extern "C" fn(Id, Sel, AudioComponentInstance, NSSize) -> Id as *const (), c"@@:^v{CGSize=dd}");

                let Some(c) = subclass("NSView", &view) else { return 0 };
                class_addIvar(c, STATE.as_ptr(), std::mem::size_of::<usize>(), 3, c"^v".as_ptr());
                type Plain = unsafe extern "C" fn(Id, Sel);
                type Action = unsafe extern "C" fn(Id, Sel, Id);
                for (name, f) in [("dealloc", dealloc as Plain), ("viewDidMoveToWindow", moved)] {
                    add(c, name, f as *const (), c"v@:");
                }
                let actions: [(&str, Action); 8] = [
                    ("ruseLoad:", load_clicked),
                    ("ruseLoadNow:", load_now),
                    ("ruseOpen:", open_clicked),
                    ("ruseRemove:", remove_clicked),
                    ("ruseBypass:", bypass_clicked),
                    ("ruseTick:", tick),
                    ("controlTextDidChange:", search_changed),
                    ("tableViewSelectionDidChange:", selection_changed),
                ];
                for (name, f) in actions {
                    add(c, name, f as *const (), c"v@:@");
                }
                add(c, "control:textView:doCommandBySelector:", search_key as unsafe extern "C" fn(Id, Sel, Id, Id, Sel) -> i8 as *const (), c"c@:@@:");
                add(c, "numberOfRowsInTableView:", row_count as unsafe extern "C" fn(Id, Sel, Id) -> isize as *const (), c"q@:@");
                add(c, "tableView:objectValueForTableColumn:row:", cell_text as unsafe extern "C" fn(Id, Sel, Id, Id, isize) -> Id as *const (), c"@@:@@q");
                objc_registerClassPair(c);
                VIEW_CLASS.store(c, Ordering::Release);
                c as usize
            }
        });
    (c != 0).then_some(c as Id)
}

unsafe fn subclass(parent: &str, name: &str) -> Option<Id> {
    let n = CString::new(name).ok()?;
    let c = objc_allocateClassPair(class(parent), n.as_ptr(), 0);
    (!c.is_null()).then_some(c)
}

/// # Safety
/// `imp` must be a function with the signature `types` and the selector call for.
unsafe fn add(c: Id, name: &str, imp: *const (), types: &CStr) {
    class_addMethod(c, sel(name), std::mem::transmute::<*const (), Imp>(imp), types.as_ptr());
}

/// An installed effect, split for the list's two columns.
struct Row {
    codes: String,
    name: String,
    maker: String,
    find: String,
}

/// What a view keeps. The subviews belong to the view, so they live as long as this does.
struct State {
    ext: Weak<dyn Extension>,
    rows: Vec<Row>,
    shown: RefCell<Vec<usize>>,
    search: Cell<Id>,
    table: Cell<Id>,
    title: Cell<Id>,
    status: Cell<Id>,
    load: Cell<Id>,
    open: Cell<Id>,
    remove: Cell<Id>,
    bypass: Cell<Id>,
    timer: Cell<Id>,
    // The effect a click asked for, loaded on the next turn so "Loading" shows first.
    pending: RefCell<Option<usize>>,
    // The last thing drawn, so a tick with nothing new touches nothing.
    drawn: RefCell<String>,
}

impl State {
    fn ask(&self, op: &str, more: Vec<(&str, Json)>) -> Result<Json, String> {
        let ext = self.ext.upgrade().ok_or("This plugin is no longer in the host.")?;
        let mut items = vec![("op", Json::str(op))];
        items.extend(more);
        let r = ext.handle(op, &Json::obj(items)).ok_or("The plugin doesn't answer that.")?;
        if r.get("ok").and_then(Json::as_bool) == Some(false) {
            return Err(r.get("error").and_then(Json::as_str).unwrap_or("That didn't work.").to_string());
        }
        Ok(r)
    }

    /// The row in `rows` that is selected in the list.
    unsafe fn selected(&self) -> Option<usize> {
        let r = msg0(self.table.get(), "selectedRow") as isize;
        self.shown.borrow().get(usize::try_from(r).ok()?).copied()
    }
}

/// The view's state, or None before it is set and after dealloc.
unsafe fn state<'a>(view: Id) -> Option<&'a State> {
    let mut p: *mut c_void = null_mut();
    object_getInstanceVariable(view, STATE.as_ptr(), &mut p);
    (p as *const State).as_ref()
}

unsafe extern "C" fn interface_version(_: Id, _: Sel) -> u32 {
    0
}

unsafe extern "C" fn make_view(_: Id, _: Sel, unit: AudioComponentInstance, _: NSSize) -> Id {
    let mut token = 0u64;
    let mut size = std::mem::size_of::<u64>() as u32;
    if AudioUnitGetProperty(unit, PROP_TOKEN, SCOPE_GLOBAL, 0, &mut token as *mut u64 as *mut c_void, &mut size) != NO_ERR {
        return null_mut();
    }
    // Set before the host learned this factory's name.
    let view_class = VIEW_CLASS.load(Ordering::Acquire);
    let Some(ext) = plugin(token).filter(|_| !view_class.is_null()) else {
        return null_mut();
    };
    let pool = objc_autoreleasePoolPush();
    let view = build(view_class, ext);
    objc_autoreleasePoolPop(pool);
    if view.is_null() {
        view
    } else {
        msg0(view, "autorelease")
    }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect { x, y, size: NSSize { width, height } }
}

unsafe fn with_frame(name: &str, r: NSRect) -> Id {
    let f: unsafe extern "C" fn(Id, Sel, NSRect) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(msg0(class(name), "alloc"), sel("initWithFrame:"), r)
}

/// Puts a view in its place in `parent`, which keeps it.
unsafe fn place(parent: Id, v: Id, r: NSRect, mask: isize) -> Id {
    let f: unsafe extern "C" fn(Id, Sel, NSRect) = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(v, sel("setFrame:"), r);
    msg_int(v, "setAutoresizingMask:", mask);
    msg1(parent, "addSubview:", v);
    v
}

/// Calls a method that takes one string.
unsafe fn say(obj: Id, method: &str, text: &str) {
    let s = cf_string(text);
    if !s.is_null() {
        msg1(obj, method, s);
        CFRelease(s);
    }
}

unsafe fn label(text: &str) -> Id {
    let s = cf_string(text);
    let l = msg1(class("NSTextField"), "labelWithString:", s);
    CFRelease(s);
    msg_int(l, "setLineBreakMode:", 4); // an ellipsis at the end
    l
}

unsafe fn button(make: &str, text: &str, target: Id, action: &str) -> Id {
    let s = cf_string(text);
    let f: unsafe extern "C" fn(Id, Sel, CFStringRef, Id, Sel) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let b = f(class("NSButton"), sel(make), s, target, sel(action));
    CFRelease(s);
    b
}

unsafe fn column(table: Id, id: &str, title: &str, width: f64) {
    let s = cf_string(id);
    let c = msg1(msg0(class("NSTableColumn"), "alloc"), "initWithIdentifier:", s);
    CFRelease(s);
    let set: unsafe extern "C" fn(Id, Sel, f64) = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    set(c, sel("setWidth:"), width);
    msg_bool(c, "setEditable:", false);
    say(msg0(c, "headerCell"), "setStringValue:", title);
    msg1(table, "addTableColumn:", c);
    msg0(c, "release");
}

fn rows(state: &Json) -> Vec<Row> {
    let text = |u: &Json, k: &str| u.get(k).and_then(Json::as_str).unwrap_or("").to_string();
    state
        .get("units")
        .and_then(Json::as_array)
        .unwrap_or(&[])
        .iter()
        .map(|u| {
            let full = text(u, "name");
            let (maker, name) = full.split_once(": ").unwrap_or(("", &full));
            Row { codes: text(u, "codes"), name: name.to_string(), maker: maker.to_string(), find: full.to_lowercase() }
        })
        .collect()
}

unsafe fn build(view_class: Id, ext: Weak<dyn Extension>) -> Id {
    let init: unsafe extern "C" fn(Id, Sel, NSRect) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let view = init(msg0(view_class, "alloc"), sel("initWithFrame:"), rect(0.0, 0.0, WIDTH, HEIGHT));
    if view.is_null() {
        return view;
    }
    msg_int(view, "setAutoresizingMask:", GROW_WIDTH | GROW_HEIGHT);

    let nil = || Cell::new(null_mut());
    let mut s = State {
        ext,
        rows: Vec::new(),
        shown: RefCell::new(Vec::new()),
        search: nil(),
        table: nil(),
        title: nil(),
        status: nil(),
        load: nil(),
        open: nil(),
        remove: nil(),
        bypass: nil(),
        timer: nil(),
        pending: RefCell::new(None),
        drawn: RefCell::new(String::new()),
    };
    s.rows = s.ask("units", vec![]).map(|r| rows(&r)).unwrap_or_default();

    let right = STICK_RIGHT | STICK_TOP;
    s.title.set(place(view, label("No effect loaded"), rect(16.0, 444.0, WIDTH - 32.0, 20.0), GROW_WIDTH | STICK_TOP));
    let bold: unsafe extern "C" fn(Id, Sel, f64) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    msg1(s.title.get(), "setFont:", bold(class("NSFont"), sel("boldSystemFontOfSize:"), 14.0));
    s.open.set(place(view, button("buttonWithTitle:target:action:", "Open its window", view, "ruseOpen:"), rect(12.0, 406.0, 140.0, 30.0), 4 | STICK_TOP));
    s.remove.set(place(view, button("buttonWithTitle:target:action:", "Remove", view, "ruseRemove:"), rect(154.0, 406.0, 90.0, 30.0), 4 | STICK_TOP));
    s.bypass.set(place(view, button("checkboxWithTitle:target:action:", "Bypass", view, "ruseBypass:"), rect(WIDTH - 90.0, 410.0, 76.0, 22.0), right));

    let search = with_frame("NSSearchField", rect(0.0, 0.0, 10.0, 10.0));
    say(search, "setPlaceholderString:", "Search effects by name or maker");
    msg1(search, "setDelegate:", view);
    s.search.set(place(view, search, rect(16.0, 370.0, WIDTH - 32.0, 24.0), GROW_WIDTH | STICK_TOP));
    msg0(search, "release");

    let table = with_frame("NSTableView", rect(0.0, 0.0, WIDTH - 32.0, 300.0));
    column(table, "name", "Effect", 250.0);
    column(table, "maker", "Maker", 150.0);
    msg_bool(table, "setUsesAlternatingRowBackgroundColors:", true);
    msg_bool(table, "setAllowsMultipleSelection:", false);
    msg_bool(table, "setAllowsColumnReordering:", false);
    msg1(table, "setTarget:", view);
    msg1(table, "setDoubleAction:", sel("ruseLoad:"));
    s.table.set(table);
    let scroll = with_frame("NSScrollView", rect(0.0, 0.0, 10.0, 10.0));
    msg_bool(scroll, "setHasVerticalScroller:", true);
    msg_int(scroll, "setBorderType:", 1);
    msg1(scroll, "setDocumentView:", table);
    place(view, scroll, rect(16.0, 52.0, WIDTH - 32.0, 308.0), GROW_WIDTH | GROW_HEIGHT);
    msg0(scroll, "release");
    msg0(table, "release");

    s.status.set(place(view, label(""), rect(16.0, 18.0, WIDTH - 124.0, 18.0), GROW_WIDTH));
    s.load.set(place(view, button("buttonWithTitle:target:action:", "Load", view, "ruseLoad:"), rect(WIDTH - 104.0, 12.0, 92.0, 30.0), STICK_RIGHT));
    // Return loads the selected effect wherever the focus is.
    say(s.load.get(), "setKeyEquivalent:", "\r");

    object_setInstanceVariable(view, STATE.as_ptr(), Box::into_raw(Box::new(s)) as *mut c_void);
    // The table asks for its rows from here on, so the state comes first.
    msg1(table, "setDataSource:", view);
    msg1(table, "setDelegate:", view);
    filter(view);
    refresh(view);
    view
}

unsafe extern "C" fn dealloc(this: Id, _: Sel) {
    let mut p: *mut c_void = null_mut();
    object_getInstanceVariable(this, STATE.as_ptr(), &mut p);
    if !p.is_null() {
        object_setInstanceVariable(this, STATE.as_ptr(), null_mut());
        let s = Box::from_raw(p as *mut State);
        // The subviews may outlive this view for a moment; none may call it back.
        msg1(s.table.get(), "setDataSource:", null());
        msg1(s.table.get(), "setDelegate:", null());
        msg1(s.table.get(), "setTarget:", null());
        msg1(s.search.get(), "setDelegate:", null());
        for b in [&s.load, &s.open, &s.remove, &s.bypass] {
            msg1(b.get(), "setTarget:", null());
        }
    }
    let sup = Super { receiver: this, class: class("NSView") };
    let f: unsafe extern "C" fn(*const Super, Sel) = std::mem::transmute(objc_msgSendSuper as unsafe extern "C" fn());
    f(&sup, sel("dealloc"));
}

/// Follows the plugin while the view is in a window. The timer retains the view, so it must go
/// when the view leaves the window.
unsafe extern "C" fn moved(this: Id, _: Sel) {
    let Some(s) = state(this) else { return };
    let old = s.timer.replace(null_mut());
    if !old.is_null() {
        msg0(old, "invalidate");
    }
    let window = msg0(this, "window");
    if window.is_null() {
        return;
    }
    let f: unsafe extern "C" fn(Id, Sel, f64, Id, Sel, Id, i8) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    s.timer.set(f(class("NSTimer"), sel("scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:"), 0.5, this, sel("ruseTick:"), null_mut(), 1));
    msg1(window, "setInitialFirstResponder:", s.search.get());
    refresh(this);
}

unsafe extern "C" fn tick(this: Id, _: Sel, _: Id) {
    refresh(this);
}

/// Draws what the plugin runs now, which live control or the host may have changed.
unsafe fn refresh(view: Id) {
    let Some(s) = state(view) else { return };
    let r = s.ask("chooser", vec![]);
    let now = match &r {
        Ok(j) => j.compact(),
        Err(e) => e.clone(),
    };
    if *s.drawn.borrow() == now {
        return;
    }
    *s.drawn.borrow_mut() = now;
    let name = r.as_ref().ok().and_then(|j| j.get("loaded")).and_then(|l| l.get("name")).and_then(Json::as_str);
    // A saved effect that hasn't opened here, whose settings the plugin still holds.
    let waiting = r.as_ref().ok().and_then(|j| j.get("waiting")).and_then(Json::as_str).map(|n| format!("{n} is not open"));
    let text = match (&r, name, &waiting) {
        (Err(e), _, _) => e.as_str(),
        (_, Some(n), _) => n,
        (_, _, Some(w)) => w,
        _ => "No effect loaded",
    };
    say(s.title.get(), "setStringValue:", text);
    msg_bool(s.open.get(), "setEnabled:", name.is_some());
    msg_bool(s.remove.get(), "setEnabled:", name.is_some());
    msg_bool(s.bypass.get(), "setEnabled:", r.is_ok());
    let bypassed = r.as_ref().ok().and_then(|j| j.get("bypass")).and_then(Json::as_bool).unwrap_or(false);
    msg_int(s.bypass.get(), "setState:", bypassed as isize);
}

/// Shows the rows that contain every word in the search field, with the first one selected.
unsafe fn filter(view: Id) {
    let Some(s) = state(view) else { return };
    let text = string_from_cf(msg0(s.search.get(), "stringValue") as CFStringRef).unwrap_or_default().to_lowercase();
    let words: Vec<&str> = text.split_whitespace().collect();
    let shown: Vec<usize> = (0..s.rows.len()).filter(|&i| words.iter().all(|w| s.rows[i].find.contains(w))).collect();
    let n = shown.len();
    *s.shown.borrow_mut() = shown;
    msg0(s.table.get(), "reloadData");
    if words.is_empty() || n == 0 {
        msg1(s.table.get(), "deselectAll:", null());
    } else {
        select(s, 0);
    }
    let status = match (n, words.is_empty()) {
        (0, false) => "No effect matches that search.".to_string(),
        (1, _) => "1 effect".to_string(),
        (n, true) => format!("{n} effects"),
        (n, false) => format!("{n} of {} effects", s.rows.len()),
    };
    say(s.status.get(), "setStringValue:", &status);
    selection_changed(view, null(), null_mut());
}

unsafe fn select(s: &State, row: usize) {
    let set = msg1(class("NSIndexSet"), "indexSetWithIndex:", row as *const c_void);
    let f: unsafe extern "C" fn(Id, Sel, Id, i8) = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(s.table.get(), sel("selectRowIndexes:byExtendingSelection:"), set, 0);
    msg_int(s.table.get(), "scrollRowToVisible:", row as isize);
}

unsafe extern "C" fn search_changed(this: Id, _: Sel, _: Id) {
    filter(this);
}

unsafe extern "C" fn selection_changed(this: Id, _: Sel, _: Id) {
    let Some(s) = state(this) else { return };
    let ready = s.selected().is_some() && s.pending.borrow().is_none();
    msg_bool(s.load.get(), "setEnabled:", ready);
}

/// Up and down move through the list, and Return loads, without leaving the search field.
unsafe extern "C" fn search_key(this: Id, _: Sel, _: Id, _: Id, command: Sel) -> i8 {
    let Some(s) = state(this) else { return 0 };
    let last = s.shown.borrow().len();
    let at = msg0(s.table.get(), "selectedRow") as isize;
    if command == sel("moveDown:") {
        if last > 0 {
            select(s, ((at + 1).max(0) as usize).min(last - 1));
        }
    } else if command == sel("moveUp:") {
        if last > 0 {
            select(s, (at - 1).max(0) as usize);
        }
    } else if command == sel("insertNewline:") {
        load_clicked(this, null(), null_mut());
    } else {
        return 0;
    }
    1
}

unsafe extern "C" fn row_count(this: Id, _: Sel, _: Id) -> isize {
    state(this).map_or(0, |s| s.shown.borrow().len() as isize)
}

unsafe extern "C" fn cell_text(this: Id, _: Sel, _: Id, column: Id, row: isize) -> Id {
    let Some(s) = state(this) else { return null_mut() };
    let Some(r) = usize::try_from(row).ok().and_then(|r| s.shown.borrow().get(r).copied()).and_then(|i| s.rows.get(i)) else {
        return null_mut();
    };
    let id = if column.is_null() { None } else { string_from_cf(msg0(column, "identifier") as CFStringRef) };
    let text = if id.as_deref() == Some("maker") { &r.maker } else { &r.name };
    msg0(cf_string(text) as Id, "autorelease")
}

unsafe extern "C" fn load_clicked(this: Id, _: Sel, _: Id) {
    let Some(s) = state(this) else { return };
    let Some(row) = s.selected() else { return };
    if s.pending.borrow().is_some() {
        return;
    }
    *s.pending.borrow_mut() = Some(row);
    msg_bool(s.load.get(), "setEnabled:", false);
    if let Some(r) = s.rows.get(row) {
        say(s.status.get(), "setStringValue:", &format!("Loading {}…", r.name));
    }
    let f: unsafe extern "C" fn(Id, Sel, Sel, Id, f64) = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    f(this, sel("performSelector:withObject:afterDelay:"), sel("ruseLoadNow:"), null_mut(), 0.03);
}

unsafe extern "C" fn load_now(this: Id, _: Sel, _: Id) {
    let Some(s) = state(this) else { return };
    let row = *s.pending.borrow();
    if let Some(r) = row.and_then(|i| s.rows.get(i)) {
        let done = s.ask("load", vec![("unit", Json::str(&r.codes))]).and_then(|_| s.ask("show", vec![]));
        let text = match done {
            Ok(_) => format!("Loaded {}", r.name),
            Err(e) => e,
        };
        say(s.status.get(), "setStringValue:", &text);
    }
    *s.pending.borrow_mut() = None;
    selection_changed(this, null(), null_mut());
    refresh(this);
}

unsafe fn act(view: Id, op: &str, more: Vec<(&str, Json)>, done: &str) {
    let Some(s) = state(view) else { return };
    let text = match s.ask(op, more) {
        Ok(_) => done.to_string(),
        Err(e) => e,
    };
    say(s.status.get(), "setStringValue:", &text);
    s.drawn.borrow_mut().clear();
    refresh(view);
}

unsafe extern "C" fn open_clicked(this: Id, _: Sel, _: Id) {
    act(this, "show", vec![], "");
}

unsafe extern "C" fn remove_clicked(this: Id, _: Sel, _: Id) {
    act(this, "unload", vec![], "Removed");
}

unsafe extern "C" fn bypass_clicked(this: Id, _: Sel, sender: Id) {
    let on = msg0(sender, "state") as isize == 1;
    act(this, "bypass", vec![("on", Json::Bool(on))], if on { "Bypassed" } else { "" });
}
