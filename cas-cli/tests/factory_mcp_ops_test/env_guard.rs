//! The factory suite's non-reentrant environment guard.
use crate::test_env_guard::TestEnvGuard;

thread_local! {
    /// Existing tests sometimes apply request-specific environment overrides
    /// before constructing `FactoryTestEnv`. Let the fixture reuse that guard
    /// instead of attempting to nest the canonical non-reentrant lock.
    static FACTORY_ENV_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Factory-specific wrapper around the suite's canonical process-state guard.
///
/// Every `FactoryTestEnv` gets a temporary HOME, making Codex deterministically
/// unavailable without mutating process-global PATH. Tests that explicitly
/// exercise Codex availability run in isolated children whose `Command`
/// supplies both HOME and PATH.
pub(super) struct EnvGuard {
    pub(super) _guard: TestEnvGuard,
}

impl EnvGuard {
    pub(super) fn set(vars: &[(&str, &str)]) -> Self {
        let mut guard = Self::begin();
        for (key, value) in vars {
            guard.set(*key, *value);
        }
        Self { _guard: guard }
    }

    pub(super) fn set_optional(vars: &[(&str, Option<&str>)]) -> Self {
        let mut guard = Self::begin();
        for (key, value) in vars {
            match value {
                Some(value) => guard.set(*key, *value),
                None => guard.remove(*key),
            }
        }
        Self { _guard: guard }
    }

    pub(super) fn ensure_isolated_home() -> Option<Self> {
        if FACTORY_ENV_ACTIVE.with(std::cell::Cell::get) {
            None
        } else {
            Some(Self::set(&[]))
        }
    }

    fn begin() -> TestEnvGuard {
        FACTORY_ENV_ACTIVE.with(|active| {
            assert!(
                !active.replace(true),
                "nested factory environment guard; reuse the active fixture guard"
            );
        });
        TestEnvGuard::temp_home()
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        FACTORY_ENV_ACTIVE.with(|active| active.set(false));
    }
}
