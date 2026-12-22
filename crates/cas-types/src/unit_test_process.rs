//! The one answer to "is this a unit-test process?".
//!
//! `cfg!(test)` is true only in the crate whose own tests are compiling, so a
//! library that asks it runs with production behaviour in every other crate's
//! tests. This flag belongs to the process instead. It lives here because
//! every workspace crate can reach cas-types; `cas_runtime` re-exports it.

use std::sync::atomic::{AtomicBool, Ordering};

static UNIT_TEST_PROCESS: AtomicBool = AtomicBool::new(false);

/// Whether this process is running Cassy unit tests. Always false in a built
/// `cas`: only `cfg(test)` code marks the process.
pub fn in_unit_test_process() -> bool {
    UNIT_TEST_PROCESS.load(Ordering::Relaxed)
}

/// Called before main by unit-test harnesses.
#[doc(hidden)]
pub fn mark_unit_test_process() {
    UNIT_TEST_PROCESS.store(true, Ordering::Relaxed);
}

/// Mark the calling crate's own unit-test binary before its tests start.
/// Expands to nothing outside `cfg(test)`.
#[doc(hidden)]
#[macro_export]
macro_rules! mark_unit_test_process {
    () => {
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        mod unit_test_process {
            // The loader calls this before the test harness starts any test threads.
            #[used]
            #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
            #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
            static INIT: extern "C" fn() = mark;

            extern "C" fn mark() {
                $crate::mark_unit_test_process();
            }
        }
    };
}
