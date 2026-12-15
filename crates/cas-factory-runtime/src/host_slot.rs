//! Load-time host slots. The application installs each host once; a later
//! install of the same host is a no-op and a different host is refused, so no
//! other caller can replace the application's host.

use std::any::TypeId;
use std::sync::OnceLock;

/// An installed host and its concrete type. The type tells apart two
/// zero-sized hosts that share an address.
pub(crate) type Slot<T> = OnceLock<(&'static T, TypeId)>;

/// Install `host`, of concrete type `host_type`, into `slot`.
///
/// # Panics
///
/// When `slot` already holds a different host.
pub(crate) fn install<T: ?Sized>(slot: &Slot<T>, host: &'static T, host_type: TypeId) {
    let (installed, installed_type) = *slot.get_or_init(|| (host, host_type));
    if installed_type != host_type || !std::ptr::addr_eq(installed, host) {
        panic!("refused a second {} host", std::any::type_name::<T>());
    }
}

/// The installed host, if any.
pub(crate) fn get<T: ?Sized>(slot: &Slot<T>) -> Option<&'static T> {
    slot.get().map(|(host, _)| *host)
}

#[cfg(test)]
mod tests {
    use std::any::TypeId;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::Slot;

    trait Host {}
    struct First;
    struct Second;
    impl Host for First {}
    impl Host for Second {}
    static FIRST: First = First;
    static SECOND: Second = Second;

    fn install<H: Host + 'static>(slot: &Slot<dyn Host>, host: &'static H) {
        super::install(slot, host as &'static dyn Host, TypeId::of::<H>());
    }

    #[test]
    fn reinstalling_keeps_the_host_and_a_different_zero_sized_host_is_refused() {
        let slot: Slot<dyn Host> = Slot::new();
        install(&slot, &FIRST);
        install(&slot, &FIRST);
        let refused = catch_unwind(AssertUnwindSafe(|| install(&slot, &SECOND)));
        assert!(refused.is_err());
        assert!(slot.get().is_some_and(|(_, host_type)| *host_type == TypeId::of::<First>()));
    }
}
