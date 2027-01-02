//! Runs work on the main thread, where a hosted effect expects to be opened, shown and closed.
//!
//! Many effects take the thread that opens them as their user-interface thread: JUCE and Qt both
//! do. An effect opened on another thread then waits, when its window opens on the main thread,
//! for a thread that never runs its events, and the host's main thread hangs with it. So everything
//! that touches a hosted effect, apart from its audio, goes through here.
//!
//! Work runs from a timer on the main run loop, not from the main dispatch queue: an effect that
//! runs the loop itself while it opens (an alert, a login) still gets its own main-queue work.

use crate::objc::pthread_main_np;
use crate::sys::{CFRelease, CFTypeRef};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::null;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Why `run` has no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missed {
    /// The main thread was busy and the work didn't start. It was taken back, unless `Wait::keep` is set.
    NotStarted,
    /// The work started and hasn't finished. It goes on by itself.
    StillRunning,
    /// `stop` said to give up before the work started. It was taken back.
    Stopped,
    /// The work panicked.
    Failed,
}

/// How long `run` waits.
#[derive(Clone, Copy, Debug)]
pub struct Wait {
    /// For the main thread to begin the work.
    pub start: Duration,
    /// For the whole of it.
    pub finish: Duration,
    /// Leave the work in line after `start` runs out, to run when the main thread is free.
    pub keep: bool,
}

/// How long the main run loop must be absent before the work runs on the calling thread instead.
const NO_LOOP: Duration = Duration::from_secs(1);

type Work = Box<dyn FnOnce() + Send>;

struct Job(Mutex<Option<Work>>);

impl Job {
    fn take(&self) -> Option<Work> {
        self.0.lock().ok().and_then(|mut w| w.take())
    }
}

#[repr(C)]
struct TimerContext {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: Option<extern "C" fn(*const c_void)>,
    describe: *const c_void,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopCommonModes: CFTypeRef;
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopCopyCurrentMode(run_loop: *mut c_void) -> CFTypeRef;
    fn CFRunLoopAddTimer(run_loop: *mut c_void, timer: *mut c_void, mode: CFTypeRef);
    fn CFRunLoopWakeUp(run_loop: *mut c_void);
    fn CFRunLoopTimerCreate(
        allocator: *const c_void,
        fire: f64,
        interval: f64,
        flags: usize,
        order: isize,
        call: extern "C" fn(*mut c_void, *mut c_void),
        context: *const TimerContext,
    ) -> *mut c_void;
    fn CFAbsoluteTimeGetCurrent() -> f64;
}

pub fn is_main() -> bool {
    // SAFETY: takes nothing and always answers.
    unsafe { pthread_main_np() != 0 }
}

/// Whether the main thread runs an event loop, as it does in any host with windows. A command-line
/// program may not.
pub(crate) fn has_loop() -> bool {
    // SAFETY: the main run loop lives for the process; the mode's name is released here.
    unsafe {
        let mode = CFRunLoopCopyCurrentMode(CFRunLoopGetMain());
        if !mode.is_null() {
            CFRelease(mode);
        }
        !mode.is_null()
    }
}

extern "C" fn fire(_timer: *mut c_void, info: *mut c_void) {
    // SAFETY: info is the Job the timer's context owns until `release`.
    let job = unsafe { &*(info as *const Job) };
    if let Some(work) = job.take() {
        // A panic must not cross into the run loop. `run` reports it as Failed.
        let _ = catch_unwind(AssertUnwindSafe(work));
    }
}

extern "C" fn release(info: *const c_void) {
    // SAFETY: info came from Arc::into_raw in `post_job`, and the timer releases it once.
    drop(unsafe { Arc::from_raw(info as *const Job) });
}

fn post_job(job: Arc<Job>) {
    let context = TimerContext {
        version: 0,
        info: Arc::into_raw(job) as *mut c_void,
        retain: null(),
        release: Some(release),
        describe: null(),
    };
    // SAFETY: the context is copied; the run loop keeps the timer until it fires, once.
    unsafe {
        let main = CFRunLoopGetMain();
        let timer = CFRunLoopTimerCreate(null(), CFAbsoluteTimeGetCurrent(), 0.0, 0, 0, fire, &context);
        if timer.is_null() {
            release(context.info);
            return;
        }
        CFRunLoopAddTimer(main, timer, kCFRunLoopCommonModes);
        CFRelease(timer as CFTypeRef);
        CFRunLoopWakeUp(main);
    }
}

/// Puts work in line for the main thread and returns at once, on the main thread too.
pub fn post(work: impl FnOnce() + Send + 'static) {
    post_job(Arc::new(Job(Mutex::new(Some(Box::new(work))))));
}

/// Runs `work` on the main thread and waits for its answer, or runs it here when this is the main
/// thread or there is no main run loop (a command-line program, a test). The caller must hold no
/// lock that the main thread could be waiting for. `stop` ends the wait early.
pub fn run<R: Send + 'static>(wait: Wait, stop: impl Fn() -> bool, work: impl FnOnce() -> R + Send + 'static) -> Result<R, Missed> {
    if is_main() {
        return Ok(work());
    }
    let (tell, answer) = mpsc::channel();
    let job = Arc::new(Job(Mutex::new(Some(Box::new(move || {
        let _ = tell.send(work());
    })))));
    post_job(job.clone());
    let began = Instant::now();
    let mut loop_seen = began;
    let waiting = || job.0.lock().map(|w| w.is_some()).unwrap_or(false);
    loop {
        match answer.recv_timeout(Duration::from_millis(20)) {
            Ok(r) => return Ok(r),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Missed::Failed),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if waiting() {
            if has_loop() {
                loop_seen = Instant::now();
            }
            let missed = if stop() {
                Missed::Stopped
            } else if loop_seen.elapsed() >= NO_LOOP {
                if let Some(work) = job.take() {
                    work();
                }
                continue;
            } else if began.elapsed() >= wait.start {
                if wait.keep {
                    return Err(Missed::NotStarted);
                }
                Missed::NotStarted
            } else {
                continue;
            };
            // The main thread may have begun it since the check above; then wait for it.
            if job.take().is_some() {
                return Err(missed);
            }
        } else if stop() || began.elapsed() >= wait.finish {
            return Err(Missed::StillRunning);
        }
    }
}
