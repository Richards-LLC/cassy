//! Load-time host slots. The application installs each host once; a later
//! install of the same host is a no-op and a different host is refused, so no
//! other caller can replace the application's host.

use std::sync::OnceLock;

/// Install `host` into `slot`.
///
/// # Panics
///
/// When `slot` already holds a different host.
pub(crate) fn install<T: ?Sized>(slot: &OnceLock<&'static T>, host: &'static T) {
    let installed: &'static T = *slot.get_or_init(|| host);
    if !std::ptr::addr_eq(installed, host) {
        panic!("refused a second {} host", std::any::type_name::<T>());
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::OnceLock;

    trait Host {}
    impl Host for u8 {}
    static FIRST: u8 = 1;
    static OTHER: u8 = 2;

    #[test]
    fn reinstalling_keeps_the_host_and_a_different_host_is_refused() {
        let (first, other): (&'static dyn Host, &'static dyn Host) = (&FIRST, &OTHER);
        let slot = OnceLock::new();
        super::install(&slot, first);
        super::install(&slot, first);
        let refused = catch_unwind(AssertUnwindSafe(|| super::install(&slot, other)));
        assert!(refused.is_err());
        assert!(std::ptr::addr_eq(*slot.get().unwrap(), first));
    }
}
