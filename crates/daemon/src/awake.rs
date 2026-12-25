//! Keeps the Mac awake while Jack works, with an assertion that macOS holds for this process.
//!
//! It prevents only idle sleep. The screen may still sleep, and closing the lid can still put the Mac to
//! sleep. When this process ends, however it ends, the system releases the assertion.

use std::ffi::{c_char, c_void, CStr};
use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use tokio::sync::watch;

const KIND: &CStr = c"PreventUserIdleSystemSleep";
/// Every user of this Mac can read it, so it says nothing about a session.
const NAME: &CStr = c"Jack is working";

/// One assertion for all sessions. A clone shares it.
#[derive(Clone, Default)]
pub(crate) struct Awake(Arc<Mutex<Weak<Assertion>>>);

impl Awake {
    /// Holds the assertion while `in_turn` is true, until its sender is gone.
    ///
    /// There is no time limit: a turn that never ends keeps the Mac awake for as long as its Jack runs.
    pub async fn follow(self, mut in_turn: watch::Receiver<bool>) {
        let mut held = None;
        loop {
            if !*in_turn.borrow_and_update() {
                held = None;
            } else if held.is_none() {
                held = self.hold();
            }
            if in_turn.changed().await.is_err() {
                return;
            }
        }
    }

    /// The assertion ends with the last guard. `None` if macOS refuses: the turn matters more.
    fn hold(&self) -> Option<Arc<Assertion>> {
        let mut shared = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(assertion) = shared.upgrade() {
            return Some(assertion);
        }
        match Assertion::new() {
            Ok(assertion) => {
                let assertion = Arc::new(assertion);
                *shared = Arc::downgrade(&assertion);
                Some(assertion)
            }
            Err(code) => {
                // Not `eprintln`, which panics when nobody reads it any more.
                let _ = writeln!(
                    std::io::stderr(),
                    "warning: the Mac may go to sleep during this turn: macOS refused to stay awake \
                     (error {code:#x})"
                );
                None
            }
        }
    }
}

/// Released on drop.
struct Assertion(u32);

impl Assertion {
    /// The error is the number that IOKit gives.
    fn new() -> Result<Self, i32> {
        let mut id = 0;
        // SAFETY: both texts end with a zero byte and live forever. This function owns the two strings
        // made of them and releases each once, also after an error; IOKit keeps its own reference. No
        // call gets a null string.
        let code = unsafe {
            let kind = CFStringCreateWithCString(std::ptr::null(), KIND.as_ptr(), UTF8);
            let name = CFStringCreateWithCString(std::ptr::null(), NAME.as_ptr(), UTF8);
            let code = if kind.is_null() || name.is_null() {
                NO_MEMORY
            } else {
                IOPMAssertionCreateWithName(kind, LEVEL_ON, name, &mut id)
            };
            for string in [kind, name] {
                if !string.is_null() {
                    CFRelease(string);
                }
            }
            code
        };
        if code == SUCCESS {
            Ok(Self(id))
        } else {
            Err(code)
        }
    }
}

impl Drop for Assertion {
    fn drop(&mut self) {
        // SAFETY: takes only a number. It came from a successful call and is released once.
        unsafe { IOPMAssertionRelease(self.0) };
    }
}

/// `kCFStringEncodingUTF8`
const UTF8: u32 = 0x0800_0100;
/// `kIOPMAssertionLevelOn`
const LEVEL_ON: u32 = 255;
/// `kIOReturnSuccess`
const SUCCESS: i32 = 0;
/// `kIOReturnNoMemory`
const NO_MEMORY: i32 = 0xe000_02bd_u32 as i32;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringCreateWithCString(
        allocator: *const c_void,
        text: *const c_char,
        encoding: u32,
    ) -> *const c_void;
    fn CFRelease(object: *const c_void);
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPMAssertionCreateWithName(
        kind: *const c_void,
        level: u32,
        name: *const c_void,
        id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}
