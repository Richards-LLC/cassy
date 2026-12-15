use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};

use super::LoginState;
use crate::accounts::Provider;

const REUSE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug)]
pub(super) struct LoginObservation {
    pub(super) state: LoginState,
    pub(super) at: DateTime<Utc>,
}

type AuthRevision = [Option<(u64, SystemTime)>; 2];

#[derive(Default)]
struct Slot {
    latest: Option<(LoginObservation, Instant, AuthRevision)>,
    probing: bool,
}

type Entry = Arc<(Mutex<Slot>, Condvar)>;

fn ledger() -> &'static Mutex<HashMap<(&'static str, PathBuf), Entry>> {
    static LEDGER: OnceLock<Mutex<HashMap<(&'static str, PathBuf), Entry>>> = OnceLock::new();
    LEDGER.get_or_init(Default::default)
}

pub(super) fn observe(
    provider: Provider,
    folder: &Path,
    probe: impl FnOnce() -> LoginState,
) -> LoginObservation {
    let key = (
        provider.name(),
        folder.canonicalize().unwrap_or_else(|_| folder.to_owned()),
    );
    let entry = ledger()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(key)
        .or_default()
        .clone();
    let (slot, finished) = &*entry;
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    let metadata_path = if provider == Provider::Claude
        && folder.file_name().is_some_and(|name| name == ".claude")
    {
        folder.parent().unwrap_or(folder).join(".claude.json")
    } else {
        folder.join(".claude.json")
    };
    let revision = [folder.join(provider.credentials()), metadata_path].map(|path| {
        let metadata = std::fs::metadata(path).ok()?;
        Some((metadata.len(), metadata.modified().ok()?))
    });
    let mut waited = false;
    while guard.probing {
        waited = true;
        guard = finished.wait(guard).unwrap_or_else(PoisonError::into_inner);
    }
    if let Some((seen, taken, previous_revision)) = guard.latest
        && previous_revision == revision
        && (waited || (seen.state != LoginState::Unknown && taken.elapsed() < REUSE))
    {
        return seen;
    }
    guard.probing = true;
    drop(guard);
    let state = std::panic::catch_unwind(std::panic::AssertUnwindSafe(probe))
        .unwrap_or(LoginState::Unknown);
    let seen = LoginObservation {
        state,
        at: Utc::now(),
    };
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    guard.latest = Some((seen, Instant::now(), revision));
    guard.probing = false;
    finished.notify_all();
    seen
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn login_observations_refresh_after_unknown_expiry_or_credential_changes() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(".claude-daniel");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(
            observe(Provider::Claude, &folder, || LoginState::Unknown).state,
            LoginState::Unknown
        );
        let seen = observe(Provider::Claude, &folder, || LoginState::LoggedIn);
        assert_eq!(seen.state, LoginState::LoggedIn);
        assert_eq!(
            observe(Provider::Claude, &folder, || panic!("cached")).at,
            seen.at
        );
        std::fs::write(folder.join(Provider::Claude.credentials()), "{}").unwrap();
        assert_eq!(
            observe(Provider::Claude, &folder, || LoginState::LoggedOut).state,
            LoginState::LoggedOut
        );
        let entry = ledger()
            .lock()
            .unwrap()
            .get(&(Provider::Claude.name(), folder.canonicalize().unwrap()))
            .unwrap()
            .clone();
        entry.0.lock().unwrap().latest.as_mut().unwrap().1 = Instant::now() - REUSE;
        assert_eq!(
            observe(Provider::Claude, &folder, || LoginState::LoggedIn).state,
            LoginState::LoggedIn
        );
    }
}
