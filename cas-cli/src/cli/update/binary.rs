//! Release checks, binary installation, and post-swap refresh.

use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

use anyhow::Context;

#[cfg(target_os = "macos")]
use super::{macos_signing, report_update_warning};
use super::project_refresh::refresh_all_projects;
use super::{
    UpdateArgs, UpdateStepTracker, binary_phase_remainder, capture_phase, combined_update_receipt,
    exit_reason, live, print_indented, refresh_after_hub_restart, run_refresh_phase,
    strip_deleted_suffix,
};
use crate::cli::{Cli, hub, install_on_publish};
use crate::migration::check_migrations;
use crate::ui::components::{Formatter, Verdict};
use crate::ui::theme::{ActiveTheme, Icons};

/// GitHub repository owner
const REPO_OWNER: &str = "pippenz";

/// GitHub repository name
const REPO_NAME: &str = "cas";

/// Binary name in release assets
const BIN_NAME: &str = "cas";

/// Check if a newer version is available (binary + schema)
pub(super) fn check_for_updates(
    current_version: &str,
    cli: &Cli,
    cas_root_param: Option<&Path>,
) -> anyhow::Result<()> {
    use self_update::backends::github::Update;

    // Check binary updates
    let mut builder = Update::configure();
    builder
        .repo_owner(REPO_OWNER)
        .repo_name(REPO_NAME)
        .bin_name(BIN_NAME)
        .current_version(current_version);
    if let Some(token) = github_auth_token() {
        builder.auth_token(&token);
    }
    let updater = builder.build()?;

    let latest = updater.get_latest_release()?;
    let latest_version = latest.version.trim_start_matches('v');
    let binary_update_available = is_newer(latest_version, current_version);

    // Check schema migrations - only if cas_root is provided (Cassy is initialized)
    let schema_status = cas_root_param.and_then(|path| check_migrations(path).ok());

    let pending_migrations = schema_status.as_ref().map(|s| s.pending.len()).unwrap_or(0);

    if cli.json {
        println!(
            r#"{{"current_version":"{}","latest_version":"{}","binary_update_available":{},"schema_version":{},"pending_migrations":{}}}"#,
            current_version,
            latest_version,
            binary_update_available,
            schema_status
                .as_ref()
                .map(|s| s.current_version)
                .unwrap_or(0),
            pending_migrations
        );
        return Ok(());
    }

    let mut out = io::stdout();
    let mut fmt = Formatter::stdout(&mut out, ActiveTheme::default());
    render_check_report(
        &mut fmt,
        &CheckView {
            current_version,
            latest_version,
            binary_update_available,
            schema: schema_status.as_ref().map(|status| {
                (
                    status.current_version,
                    status.latest_version,
                    pending_migrations,
                )
            }),
        },
    )?;
    fmt.flush()?;
    Ok(())
}

/// What `cas update --check` learned, gathered so the render is a pure
/// function of data and can be pinned at a fixed width (cas-cli-craft).
pub(super) struct CheckView<'a> {
    pub(super) current_version: &'a str,
    pub(super) latest_version: &'a str,
    pub(super) binary_update_available: bool,
    /// `(applied, latest, pending)` schema versions; `None` when this
    /// directory has no Cassy store.
    pub(super) schema: Option<(u32, u32, usize)>,
}

/// Verdict → two rows → one remedy. `cas update --check` is read in one
/// glance: line one says whether anything is pending, the rows say what.
pub(super) fn render_check_report(fmt: &mut Formatter<'_>, view: &CheckView<'_>) -> io::Result<()> {
    let dot = Icons::separator_dot(fmt.unicode());
    let arrow = Icons::arrow_right(fmt.unicode());
    let pending = view.schema.map(|(_, _, pending)| pending).unwrap_or(0);
    let (verdict, word, detail) = match (view.binary_update_available, pending, view.schema) {
        (true, pending, _) => {
            let schema = if pending > 0 {
                format!(" {dot} {pending} migrations pending")
            } else {
                String::new()
            };
            (
                Verdict::Warning,
                "update available".to_string(),
                format!(
                    "{} {arrow} {}{schema}",
                    view.current_version, view.latest_version
                ),
            )
        }
        (false, pending, Some((applied, latest, _))) if pending > 0 => (
            Verdict::Warning,
            format!(
                "{pending} {} pending",
                if pending == 1 { "migration" } else { "migrations" }
            ),
            format!(
                "Cassy {} {dot} schema v{applied} {arrow} v{latest}",
                view.current_version
            ),
        ),
        (false, _, Some((applied, _, _))) => (
            Verdict::Ok,
            "up to date".to_string(),
            format!("Cassy {} {dot} schema v{applied}", view.current_version),
        ),
        (false, _, None) => (
            Verdict::Ok,
            "up to date".to_string(),
            format!(
                "Cassy {} {dot} no Cassy store in this directory",
                view.current_version
            ),
        ),
    };
    fmt.verdict(verdict, &word, &detail)?;
    fmt.rule()?;

    fmt.write_bold_plain(&format!("{:<10}", "Binary"))?;
    fmt.write_raw(&format!(
        "{} installed {dot} {} latest",
        view.current_version, view.latest_version
    ))?;
    fmt.newline()?;
    fmt.write_bold_plain(&format!("{:<10}", "Schema"))?;
    match view.schema {
        Some((applied, latest, pending)) if pending > 0 => {
            fmt.write_raw(&format!(
                "v{applied} applied {dot} v{latest} latest {dot} {pending} pending"
            ))?;
        }
        Some((applied, latest, _)) => {
            fmt.write_raw(&format!("v{applied} applied {dot} v{latest} latest"))?;
        }
        None => fmt.write_raw("not initialized in this directory (cas init)")?,
    }
    fmt.newline()?;

    if view.binary_update_available {
        fmt.newline()?;
        fmt.remedy(2, "cas update")?;
    } else if pending > 0 {
        fmt.newline()?;
        fmt.remedy(2, "cas update --schema-only")?;
    }
    if pending > 0 {
        fmt.receipt(&format!(
            "  cas update --dry-run previews the {pending} pending"
        ))?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn remove_quarantine_if_present(installed_binary: &Path) -> anyhow::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(installed_binary.as_os_str().as_bytes())
        .context("installed binary path contains a NUL byte")?;
    // SAFETY: The pointers refer to valid NUL-terminated strings.
    let result = unsafe { libc::removexattr(path.as_ptr(), c"com.apple.quarantine".as_ptr(), 0) };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ENOATTR) {
        return Ok(());
    }
    Err(error).with_context(|| {
        format!(
            "could not remove com.apple.quarantine from installed binary {}",
            installed_binary.display()
        )
    })
}

#[cfg(not(target_os = "macos"))]
pub(super) fn remove_quarantine_if_present(_installed_binary: &Path) -> anyhow::Result<()> {
    Ok(())
}

#[cfg(target_os = "macos")]
fn stabilize_macos_identity(installed: &Path) {
    if let Err(error) = macos_signing::stabilize(installed) {
        report_update_warning(
            &format!("could not give {} a stable code signature: {error:#}", installed.display()),
            "The installed binary was kept. macOS may ask for privacy permissions again.",
        );
    }
}

#[cfg(not(target_os = "macos"))]
fn stabilize_macos_identity(_installed: &Path) {}

#[cfg(target_os = "macos")]
pub fn sign_installed_macos() -> anyhow::Result<()> {
    anyhow::ensure!(
        std::env::var("CAS_AGENT_ROLE").as_deref() != Ok("worker"),
        "only the supervisor can install a signing identity"
    );
    stabilize_macos_identity(&std::env::current_exe()?);
    Ok(())
}

/// Time from process creation through dyld and CLI dispatch to the post-swap
/// entry. The old updater cannot time this first launch, but its new child can
/// include the measurement in the refresh receipt the old parent merges.
#[cfg(target_os = "macos")]
pub(super) fn post_swap_first_launch_ms() -> anyhow::Result<u64> {
    use std::mem::MaybeUninit;
    use std::time::{SystemTime, UNIX_EPOCH};

    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>();
    // SAFETY: proc_pidinfo writes no more than the supplied buffer length.
    let written = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size as i32,
        )
    };
    anyhow::ensure!(
        written == size as i32,
        "could not read installed binary process start time: {}",
        io::Error::last_os_error()
    );
    // SAFETY: A full proc_bsdinfo was written above.
    let info = unsafe { info.assume_init() };
    let started_us =
        u128::from(info.pbi_start_tvsec) * 1_000_000 + u128::from(info.pbi_start_tvusec);
    let now_us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock is before the Unix epoch")?
        .as_micros();
    Ok(now_us
        .saturating_sub(started_us)
        .div_ceil(1_000)
        .min(u64::MAX as u128) as u64)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn post_swap_first_launch_ms() -> anyhow::Result<u64> {
    Ok(0)
}

/// cas-cef2 (GH #1242): running factory sessions as `(name, pinned)`, where
/// `pinned` means the daemon pinned its own executable for provisioning.
fn running_factory_sessions() -> Vec<(String, bool)> {
    crate::ui::factory::SessionManager::new()
        .list_sessions_read_only()
        .unwrap_or_default()
        .into_iter()
        .filter(|session| session.is_running)
        .map(|session| {
            let pinned = crate::ui::factory::provisioner_pin_path(&session.name).is_file();
            (session.name, pinned)
        })
        .collect()
}

/// Say how already running factories pick up the installed build.
pub(super) fn running_factory_update_notice(sessions: &[(String, bool)], version: &str) -> Option<String> {
    if sessions.is_empty() { return None; }
    Some(format!("{} running factory session(s): {}. After the hub step, cas update requests an in-place daemon update to {version} for each session. To retry one, run `cas factory reexec --session <session>`; panes and the daemon PID survive when handoff is supported. Older daemons may ignore the request; after a bounded wait they are reported as relaunch required, while their existing panes keep running.",
        sessions.len(), sessions.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", ")))
}

/// Pre-swap failures have no refresh receipt. Preserve their original error
/// for stderr; post-swap failures already own a receipt claiming the new binary.
fn binary_install_failure(cli: &Cli, current: &str, error: anyhow::Error) -> anyhow::Error {
    if cli.json {
        let mut receipt = combined_update_receipt(current, false, None, None, None);
        receipt["binary_status"] = serde_json::json!("failed");
        receipt["refresh_status"] = serde_json::json!("not_run");
        receipt["error"] = serde_json::json!({"phase": "binary", "message": format!("{error:#}")});
        println!("{receipt}");
    }
    error
}

/// Download and install the latest (or specified) version
pub(super) fn perform_update(
    args: &UpdateArgs,
    current_version: &str,
    cli: &Cli,
) -> anyhow::Result<BinaryUpdateOutcome> {
    use self_update::Status;
    use self_update::update::ReleaseUpdate;

    crate::timings::update_begin();
    let updater = configure_updater(args, current_version, cli, io::stdin().is_terminal())
        .map_err(|error| binary_install_failure(cli, current_version, error))?;
    let updater = updater.build()
        .map_err(|error| binary_install_failure(cli, current_version, error.into()))?;
    // self_update resolves its install destination before the replacement.
    // Keep that stable path: after a Linux rename swap, current_exe() can
    // report the old process image as `/path/cas (deleted)`.
    let installed_binary = strip_deleted_suffix(updater.bin_install_path());

    // Check what we're updating to
    let latest = updater.get_latest_release()
        .map_err(|error| binary_install_failure(cli, current_version, error.into()))?;
    crate::timings::update_mark("release_check");
    let target_version = args
        .version
        .as_ref()
        .map(|v| v.trim_start_matches('v').to_string())
        .unwrap_or_else(|| latest.version.trim_start_matches('v').to_string());

    // cas-70a8: the confirmation is CAS's own, in the phase's grammar.
    // self_update's prompt came with an unwrapped release-status block, and
    // its release check printed chatter around the phase line.
    if !update_interactivity(args, cli, io::stdin().is_terminal()).no_confirm {
        if !is_newer(&target_version, current_version) && args.version.is_none() {
            return Ok(BinaryUpdateOutcome {
                version: current_version.to_owned(),
                updated: false,
                post_install_refresh: None,
                pending_post_swap: None,
                notes: Vec::new(),
            });
        }
        let _answering = crate::timings::UpdateWait::begin();
        confirm_install(current_version, &target_version)?;
    }

    // Perform the update. A run that asked first shows its download on the
    // phase line (cas-70a8): self_update's own bar ended without a newline,
    // so the phase result landed on the same line.
    let status = {
        let _download = live::during_open_phase(format!("downloading Cassy {target_version}"));
        updater.update()
    }
    .map_err(|error| binary_install_failure(
        cli,
        current_version,
        install_error(&error, current_version, &target_version),
    ))?;
    if matches!(&status, Status::Updated(_)) {
        crate::timings::update_mark("download_install");
        crate::timings::update_commit();
        // A new updater can remove quarantine before the first child launch.
        // An older parent cannot, so execute_post_swap repeats this before
        // relaunching the hub and leaves the installed binary clean.
        remove_quarantine_if_present(&installed_binary)?;
        stabilize_macos_identity(&installed_binary);
        crate::timings::update_mark("macos_identity");
    }

    // cas-91ba: once the binary is swapped, THIS process is the old image.
    // Everything the new release changes — discovery, the user-level store,
    // migration repair — must run in the installed binary, so the remaining
    // phases are delegated to it and its receipt is the authoritative one.
    let mut post_install_refresh = None;
    let mut pending_post_swap = None;
    if matches!(&status, Status::Updated(_)) && !cli.json {
        // cas-0aa5: the child draws its own phase on this terminal, so it
        // runs after the binary phase has drawn its result line.
        pending_post_swap = Some(PendingPostSwap {
            installed_binary: installed_binary.clone(),
            installed_version: match &status {
                Status::UpToDate(v) | Status::Updated(v) => v.trim_start_matches('v').to_owned(),
            },
            verbose: cli.verbose,
        });
    } else if matches!(&status, Status::Updated(_)) {
        let installed_version = match &status {
            Status::UpToDate(v) | Status::Updated(v) => v.trim_start_matches('v').to_owned(),
        };
        match run_post_swap_refresh(
            &installed_binary,
            current_version,
            &installed_version,
            cli.json,
            cli.verbose,
        ) {
            Ok(receipt) => post_install_refresh = Some(receipt),
            Err(error) => {
                // The binary IS updated, but the phases that make the update
                // take effect did not run. Say so and fail: a partial update
                // must never read as converged to a script (cas-91ba).
                let reason = format!("{error:#}");
                if cli.json {
                    let receipt = error
                        .downcast_ref::<PostSwapRefreshFailure>()
                        .and_then(|failure| failure.receipt.clone())
                        .unwrap_or_else(|| skipped_refresh_receipt(&installed_version, &reason));
                    println!("{receipt}");
                }
                return Err(error);
            }
        }
    }

    if cli.json {
        let (updated, version) = match &status {
            Status::UpToDate(v) => (false, v.as_str()),
            Status::Updated(v) => (true, v.as_str()),
        };
        return Ok(BinaryUpdateOutcome {
            version: version.trim_start_matches('v').to_owned(),
            updated,
            post_install_refresh,
            pending_post_swap: None,
            notes: Vec::new(),
        });
    }

    let (updated, version) = match &status {
        Status::UpToDate(v) => (false, v.trim_start_matches('v').to_owned()),
        Status::Updated(v) => (true, v.trim_start_matches('v').to_owned()),
    };
    let notes = binary_notes(updated, &version, &running_factory_sessions());
    Ok(BinaryUpdateOutcome {
        version,
        updated,
        post_install_refresh,
        pending_post_swap,
        notes,
    })
}

/// A failed download or swap, in the reader's words: self_update's type
/// prefix (`UpdateError:`, `NetworkError:`) is dropped and the state of the
/// installed binary is said, so the next step is clear (cas-70a8).
pub(super) fn install_error(error: &self_update::errors::Error, current: &str, target: &str) -> anyhow::Error {
    let text = error.to_string();
    let cause = match text.split_once(": ") {
        Some((kind, rest)) if kind.ends_with("Error") && !kind.contains(' ') => rest.to_owned(),
        _ => text,
    };
    // One clause per line when the reason passes 80 columns (exit_reason).
    anyhow::anyhow!(exit_reason(&[
        format!("could not install Cassy {target}"),
        cause,
        format!("Cassy {current} is unchanged; rerun `cas update` to retry"),
    ]))
}

/// Ask before replacing the binary: `Enter` or `y` installs, anything else
/// keeps the current binary, as self_update's own prompt did.
fn confirm_install(current: &str, target: &str) -> anyhow::Result<()> {
    let mut out = io::stdout();
    let mut fmt = Formatter::stdout(&mut out, ActiveTheme::default());
    let arrow = Icons::arrow_right(fmt.unicode());
    fmt.write_raw("  ")?;
    fmt.mark(Verdict::Info)?;
    fmt.write_raw(" ")?;
    fmt.write_text(&format!("Cassy {current} {arrow} {target} is available"))?;
    fmt.newline()?;
    fmt.write_raw("    Download and install it now? [Y/n] ")?;
    fmt.flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    let answer = answer.trim().to_ascii_lowercase();
    if answer.is_empty() || answer == "y" || answer == "yes" {
        return Ok(());
    }
    Err(UpdateCancelled(current.to_owned()).into())
}

/// The operator declined the install; the current binary is untouched.
#[derive(Debug)]
pub(super) struct UpdateCancelled(pub(super) String);

impl std::fmt::Display for UpdateCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "update cancelled; Cassy {} is unchanged", self.0)
    }
}

impl std::error::Error for UpdateCancelled {}

/// What the binary phase adds below its result line: where to read about
/// the release, and what happens to running factories.
pub(super) fn binary_notes(updated: bool, version: &str, factory_sessions: &[(String, bool)]) -> Vec<String> {
    if !updated {
        return Vec::new();
    }
    let mut notes = vec!["cas changelog shows what's new".to_owned()];
    notes.extend(running_factory_update_notice(factory_sessions, version));
    notes
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) struct UpdateInteractivity {
    pub(super) no_confirm: bool,
    pub(super) show_output: bool,
    pub(super) show_download_progress: bool,
}

pub(super) fn update_interactivity(
    args: &UpdateArgs,
    cli: &Cli,
    stdin_is_terminal: bool,
) -> UpdateInteractivity {
    let silent = cli.json || !stdin_is_terminal;
    let no_confirm = args.yes || silent;
    // cas-0aa5 / cas-70a8: the phase line says what self_update's chatter
    // said, and the confirmation is CAS's own (`confirm_install`), so the
    // release check never prints.
    UpdateInteractivity {
        no_confirm,
        show_output: false,
        // cas-70a8 QA F01: the phase line shows the download instead.
        show_download_progress: false,
    }
}

pub(super) fn configure_updater(
    args: &UpdateArgs,
    current_version: &str,
    cli: &Cli,
    stdin_is_terminal: bool,
) -> anyhow::Result<self_update::backends::github::UpdateBuilder> {
    use self_update::backends::github::Update;

    if !args.yes && !cli.json && !stdin_is_terminal {
        anyhow::bail!("cas update requires --yes when stdin is not a TTY");
    }

    let interactivity = update_interactivity(args, cli, stdin_is_terminal);
    let mut updater = Update::configure();
    updater
        .repo_owner(REPO_OWNER)
        .repo_name(REPO_NAME)
        .bin_name(BIN_NAME)
        .current_version(current_version)
        .show_download_progress(interactivity.show_download_progress)
        .show_output(interactivity.show_output)
        // perform_update has already asked (confirm_install) when it must.
        .no_confirm(true);
    if let Some(token) = github_auth_token() {
        updater.auth_token(&token);
    }

    // Debug builds alone may point update E2E tests at a loopback release
    // server. Release builds cannot redirect binary downloads through env.
    #[cfg(debug_assertions)]
    if let Ok(api_url) = std::env::var("CAS_UPDATE_GITHUB_API_URL") {
        let parsed = url::Url::parse(&api_url).context("invalid CAS_UPDATE_GITHUB_API_URL")?;
        anyhow::ensure!(
            parsed.scheme() == "http"
                && matches!(parsed.host_str(), Some("127.0.0.1" | "::1" | "localhost"))
                && parsed.port().is_some()
                && parsed.username().is_empty()
                && parsed.password().is_none(),
            "CAS_UPDATE_GITHUB_API_URL must be an unauthenticated loopback HTTP URL with a port"
        );
        updater.with_url(api_url.trim_end_matches('/'));
    }

    if let Some(ref version) = args.version {
        updater.target_version_tag(&format!("v{}", version.trim_start_matches('v')));
    }

    Ok(updater)
}

/// What the binary phase produced, including the refresh the newly installed
/// binary already performed on our behalf (cas-91ba).
pub(super) struct BinaryUpdateOutcome {
    pub(super) version: String,
    pub(super) updated: bool,
    /// `Some` when the installed binary ran the post-install phases. In
    /// `--json` it holds that child's receipt; otherwise `Null`, because the
    /// child printed its own human output.
    pub(super) post_install_refresh: Option<serde_json::Value>,
    /// Human mode: the swap happened and the installed binary still has to
    /// run the remaining phases on this terminal, after the binary phase line.
    pub(super) pending_post_swap: Option<PendingPostSwap>,
    /// Lines for below the binary phase's result, in human mode.
    pub(super) notes: Vec<String>,
}

/// The installed binary that must run the post-swap phases.
pub(super) struct PendingPostSwap {
    installed_binary: PathBuf,
    installed_version: String,
    verbose: bool,
}

/// Run the post-swap phases in the installed binary, which renders them as
/// phase 2 of this update on the inherited terminal.
pub(super) fn finish_post_swap(pending: &PendingPostSwap, current_version: &str) -> anyhow::Result<()> {
    run_post_swap_refresh(
        &pending.installed_binary,
        current_version,
        &pending.installed_version,
        false,
        pending.verbose,
    )
    .map(|_| ())
}

/// A post-swap child started, but its refresh did not complete successfully.
///
/// Keep the receipt beside the error so the parent can still emit the
/// per-project diagnosis in `--json` mode. A plain `anyhow!` error loses that
/// distinction and makes the caller fall back to the misleading "skipped"
/// receipt (cas-c650).
#[derive(Debug)]
pub(super) struct PostSwapRefreshFailure {
    pub(super) receipt: Option<serde_json::Value>,
    message: String,
}

impl PostSwapRefreshFailure {
    fn new(receipt: serde_json::Value, message: String) -> Self {
        Self {
            receipt: Some(receipt),
            message,
        }
    }
}

impl std::fmt::Display for PostSwapRefreshFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PostSwapRefreshFailure {}

pub(super) fn execute_post_swap(args: &UpdateArgs, cli: &Cli, current_version: &str) -> anyhow::Result<()> {
    crate::timings::update_adopt();
    crate::timings::update_mark("first_exec");
    // cas-bacf: Commander shows "Updating" until the reloaded MCPs register.
    let _updating = (!args.dry_run).then(|| crate::factory_binary_skew::UpdateInFlight::begin(current_version));
    let first_launch_ms = post_swap_first_launch_ms()?;
    // Keep the old version available to the internal protocol and future
    // diagnostics without rendering it into the normal update receipt.
    let _previous_version = args
        .from
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("post-swap mode requires --from"))?;
    let installed = std::env::current_exe()?;
    remove_quarantine_if_present(&installed)?;
    // Compatibility with parents that could not sign before the first launch.
    stabilize_macos_identity(&installed);
    install_on_publish::refresh_installed();
    // The hub goes first so it picks up the new binary immediately rather than
    // waiting behind a full refresh. Its verification is drawn from data in
    // the findings; anything else it printed still reaches the operator.
    let (hub_restart, hub_output) =
        capture_phase(!cli.json, || hub::restart_stale_hub(current_version, cli));
    let hub_restart = hub_restart?;
    crate::timings::update_mark("hub_reload");
    print_indented(&binary_phase_remainder(&hub_output, current_version, Some(&hub_restart)))?;

    // These are the phases that must not run in the pre-update image. To the
    // operator they are phase 2 of the update the parent started.
    let mut steps = UpdateStepTracker::resuming(1, 2, !cli.json);
    let hub_proof = hub_restart.clone();
    refresh_after_hub_restart(hub_restart, |error| {
        run_refresh_phase(&mut steps, cli, true, || {
            refresh_all_projects(
                args,
                cli,
                None,
                error,
                Some(&hub_proof),
                Some(first_launch_ms),
            )
        })
    })?;
    crate::timings::update_mark("project_refresh");
    if hub_proof.action == "failed" {
        anyhow::bail!(
            "hub recovery failed after one retry: {}; {}",
            hub_proof.failure.as_deref().unwrap_or("unknown verification error"),
            hub_proof.remedy.as_deref().unwrap_or("Run `cas hub restart --force`."),
        );
    }
    Ok(())
}

pub(super) fn build_post_swap_command(
    installed_binary: &Path,
    previous_version: &str,
    json: bool,
) -> crate::bounded_process::Command {
    build_post_swap_command_with_receipt(installed_binary, previous_version, json, false, None)
}

pub(super) fn build_post_swap_command_with_receipt(
    installed_binary: &Path,
    previous_version: &str,
    json: bool,
    verbose: bool,
    receipt_path: Option<&Path>,
) -> crate::bounded_process::Command {
    let mut command = crate::bounded_process::Command::new(installed_binary);
    command.args(["update", "--post-swap", "--from"]);
    command.arg(previous_version);
    if json {
        command.arg("--json");
    }
    if verbose {
        command.arg("--verbose");
    }
    if let Some(receipt_path) = receipt_path {
        command.args(["--refresh-receipt"]);
        command.arg(receipt_path);
    }
    if let Some(run) = crate::timings::update_run() {
        command.env(crate::timings::UPDATE_RUN_ENV, run);
    }
    command
}

/// Run the post-install phases with the freshly installed binary (cas-91ba).
///
/// The phases after the swap — schema migrations, the all-projects refresh,
/// the user-level store and skills sync — are exactly the behaviour the new
/// release changes, so running them in the pre-update process image reports
/// the old version's results and forces the operator to run `cas update`
/// twice. The child is the newly installed binary, so its receipt is the
/// authoritative one.
///
/// In `--json` the child's stdout is captured and returned so the parent can
/// emit ONE combined document; otherwise the child inherits stdio and the
/// operator watches the phases live.
pub(super) fn run_post_swap_refresh(
    installed_binary: &Path,
    previous_version: &str,
    installed_version: &str,
    json: bool,
    verbose: bool,
) -> anyhow::Result<serde_json::Value> {
    let receipt_file = tempfile::NamedTempFile::new()
        .context("could not create a post-swap refresh receipt file")?;
    let receipt_path = receipt_file.path().to_owned();
    let mut command = build_post_swap_command_with_receipt(
        installed_binary,
        previous_version,
        json,
        verbose,
        Some(&receipt_path),
    );
    let rerun_hint = post_swap_rerun_hint(installed_version, installed_binary);

    if !json {
        let status = match command.status() {
            Ok(status) => status,
            Err(error) => {
                let message =
                    format!("{rerun_hint} (could not start the installed binary): {error}");
                return Err(PostSwapRefreshFailure::new(
                    refresh_spawn_failure_receipt(installed_version, &message),
                    message,
                )
                .into());
            }
        };
        if !status.success() {
            let child_receipt = read_refresh_receipt(&receipt_path);
            let Some(child_receipt) = child_receipt else {
                let message = post_swap_refresh_unreported_hint(installed_version, status, "");
                return Err(PostSwapRefreshFailure::new(
                    refresh_failed_without_receipt(
                        installed_version,
                        "refresh_failed_no_receipt",
                        &message,
                    ),
                    message,
                )
                .into());
            };
            verify_child_refresh_receipt(&child_receipt, installed_version, installed_binary)?;
            let message =
                post_swap_refresh_failed_hint(installed_version, status, "", Some(&child_receipt));
            return Err(PostSwapRefreshFailure::new(
                refresh_failed_receipt(installed_version, child_receipt, status, "", &message),
                message,
            )
            .into());
        }
        // The child inherited stdio, so use its side-channel receipt when
        // available; retain the version probe for older installed children.
        if let Some(child_receipt) = read_refresh_receipt(&receipt_path) {
            verify_child_refresh_receipt(&child_receipt, installed_version, installed_binary)?;
        } else {
            verify_refresh_binary_version(
                reported_binary_version(installed_binary).as_deref(),
                installed_version,
                installed_binary,
            )?;
        }
        return Ok(serde_json::Value::Null);
    }

    let output = match command.output() {
        Ok(output) => output,
        Err(error) => {
            let message = format!("{rerun_hint} (could not start the installed binary): {error}");
            return Err(PostSwapRefreshFailure::new(
                refresh_spawn_failure_receipt(installed_version, &message),
                message,
            )
            .into());
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let Some(child_receipt) =
            parse_refresh_receipt(&stdout).or_else(|| read_refresh_receipt(&receipt_path))
        else {
            let message =
                post_swap_refresh_unreported_hint(installed_version, output.status, stderr.trim());
            return Err(PostSwapRefreshFailure::new(
                refresh_failed_without_receipt(
                    installed_version,
                    "refresh_failed_no_receipt",
                    &message,
                ),
                message,
            )
            .into());
        };
        verify_child_refresh_receipt(&child_receipt, installed_version, installed_binary)?;
        let message = post_swap_refresh_failed_hint(
            installed_version,
            output.status,
            stderr.trim(),
            Some(&child_receipt),
        );
        let receipt = refresh_failed_receipt(
            installed_version,
            child_receipt,
            output.status,
            stderr.trim(),
            &message,
        );
        return Err(PostSwapRefreshFailure::new(receipt, message).into());
    }
    // The child may print progress lines before its receipt; the receipt is
    // the last JSON document on stdout.
    let receipt = parse_refresh_receipt(&stdout)
        .or_else(|| read_refresh_receipt(&receipt_path))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "{rerun_hint} (its output carried no JSON receipt: {})",
                stdout.trim()
            )
        })?;
    verify_child_refresh_receipt(&receipt, installed_version, installed_binary)?;
    Ok(receipt)
}

/// The child may print progress lines before its machine-readable receipt.
/// Only object receipts can prove that the refresh path ran.
fn parse_refresh_receipt(stdout: &str) -> Option<serde_json::Value> {
    stdout
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
        .filter(|receipt| receipt.is_object() && receipt.get("refresh_binary_version").is_some())
}

pub(super) fn read_refresh_receipt(path: &Path) -> Option<serde_json::Value> {
    let contents = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(contents.trim())
        .ok()
        .filter(|receipt: &serde_json::Value| {
            receipt.is_object() && receipt.get("refresh_binary_version").is_some()
        })
}

fn post_swap_refresh_failed_hint(
    installed_version: &str,
    status: std::process::ExitStatus,
    stderr: &str,
    receipt: Option<&serde_json::Value>,
) -> String {
    let stderr = stderr.trim();
    let failure_details = receipt.and_then(refresh_failure_details);
    let diagnosis = failure_details.map_or_else(
        || {
            "inspect the per-project refresh results and resolve the reported failures before rerunning `cas update --all-projects`".to_owned()
        },
        |details| {
            format!(
                "failed project(s): {details}; resolve the reported project/cloud errors before rerunning `cas update --all-projects`"
            )
        },
    );
    if stderr.is_empty() {
        format!(
            "binary updated to {installed_version}; post-swap refresh ran and failed (exit status {status}); {diagnosis}"
        )
    } else {
        format!(
            "binary updated to {installed_version}; post-swap refresh ran and failed (exit status {status}): {stderr}; {diagnosis}"
        )
    }
}

fn refresh_failure_details(receipt: &serde_json::Value) -> Option<String> {
    let projects = receipt.get("projects")?.as_array()?;
    let mut failures = Vec::new();
    for project in projects {
        let Some(name) = project.get("project").and_then(|value| value.as_str()) else {
            continue;
        };
        let phases = [
            ("migration", project.get("migration")),
            ("search_index", project.get("search_index")),
            ("skills", project.get("skills")),
            ("membership", project.get("membership")),
            ("cloud_sync", project.get("cloud_sync")),
        ];
        let failed_phases = phases
            .into_iter()
            .filter_map(|(phase, value)| {
                let detail = value?.as_str()?;
                detail
                    .starts_with("FAILED:")
                    .then(|| format!("{phase}: {detail}"))
            })
            .collect::<Vec<_>>();
        if !failed_phases.is_empty() {
            failures.push(format!("{name} ({})", failed_phases.join(", ")));
        }
    }
    (!failures.is_empty()).then(|| failures.join("; "))
}

fn post_swap_refresh_unreported_hint(
    installed_version: &str,
    status: std::process::ExitStatus,
    stderr: &str,
) -> String {
    let stderr = stderr.trim();
    if stderr.is_empty() {
        format!(
            "binary updated to {installed_version}; post-swap child exited with status {status} without a refresh receipt; the refresh outcome is unknown — inspect the child diagnostics before rerunning `cas update --all-projects`"
        )
    } else {
        format!(
            "binary updated to {installed_version}; post-swap child exited with status {status} without a refresh receipt: {stderr}; the refresh outcome is unknown — inspect the child diagnostics before rerunning `cas update --all-projects`"
        )
    }
}

fn refresh_failed_receipt(
    installed_version: &str,
    child_receipt: serde_json::Value,
    status: std::process::ExitStatus,
    stderr: &str,
    message: &str,
) -> serde_json::Value {
    let mut receipt = match child_receipt {
        serde_json::Value::Object(receipt) => receipt,
        _ => {
            return refresh_failed_without_receipt(
                installed_version,
                "refresh_failed_no_receipt",
                message,
            );
        }
    };
    receipt.insert("binary_updated".to_owned(), serde_json::Value::Bool(true));
    receipt.insert(
        "version".to_owned(),
        serde_json::Value::String(installed_version.to_owned()),
    );
    receipt.insert(
        "refresh_status".to_owned(),
        serde_json::Value::String("refresh_failed".to_owned()),
    );
    receipt.insert(
        "refresh_exit_status".to_owned(),
        serde_json::Value::String(status.to_string()),
    );
    if !stderr.trim().is_empty() {
        receipt.insert(
            "refresh_stderr".to_owned(),
            serde_json::Value::String(stderr.trim().to_owned()),
        );
    }
    receipt.insert(
        "message".to_owned(),
        serde_json::Value::String(message.to_owned()),
    );
    serde_json::Value::Object(receipt)
}

fn refresh_spawn_failure_receipt(installed_version: &str, message: &str) -> serde_json::Value {
    serde_json::json!({
        "binary_updated": true,
        "version": installed_version,
        "refresh_binary_version": serde_json::Value::Null,
        "refresh_status": "spawn_failed",
        "message": message,
    })
}

fn refresh_failed_without_receipt(
    installed_version: &str,
    status: &str,
    message: &str,
) -> serde_json::Value {
    serde_json::json!({
        "binary_updated": true,
        "version": installed_version,
        "refresh_binary_version": serde_json::Value::Null,
        "refresh_status": status,
        "message": message,
    })
}

/// `<binary> --version` reduced to the bare semver, or None when it cannot be
/// asked.
fn reported_binary_version(binary: &Path) -> Option<String> {
    let output = crate::bounded_process::Command::new(binary).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    parse_reported_version(&String::from_utf8_lossy(&output.stdout))
}

/// The semver inside a `--version` line, or None when there is none.
///
/// Clap prints `cas <semver> (<hash>[-dirty] <date>)`, so the last whitespace
/// token is the build date (`2026-09-04)`), not a version. Take the first token
/// that is actually a semver instead, with the optional `v` prefix stripped.
pub(super) fn parse_reported_version(output: &str) -> Option<String> {
    output.split_whitespace().find_map(|token| {
        let candidate = token.strip_prefix('v').unwrap_or(token);
        is_semver_token(candidate).then(|| candidate.to_string())
    })
}

/// `major.minor.patch` in digits, plus an optional `-pre`/`+build` suffix.
fn is_semver_token(token: &str) -> bool {
    let core_end = token.find(['-', '+']).unwrap_or(token.len());
    let (core, suffix) = token.split_at(core_end);

    let mut parts = core.split('.');
    let core_is_semver = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(major), Some(minor), Some(patch), None) => [major, minor, patch]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())),
        _ => false,
    };
    if !core_is_semver {
        return false;
    }

    // A suffix must carry something after its `-`/`+` and stay inside the
    // characters semver allows, so `3.15.5-` or `3.15.5-(x)` do not pass.
    suffix.is_empty()
        || (suffix.len() > 1
            && suffix[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'+'))
}

/// The operator-facing line for a swap whose post-install phases did not run.
fn post_swap_rerun_hint(installed_version: &str, installed_binary: &Path) -> String {
    format!(
        "binary updated to {installed_version}; refresh did not run — run `cas update` again \
         (the installed binary at {} could not perform the post-install phases)",
        installed_binary.display()
    )
}

/// The parent's startup reads precede the child process's repair. Resolve
/// only maintenance paths the verified child actually represented, including
/// reported failures. Absent/unverified receipts leave notices for final replay.
fn verify_child_refresh_receipt(
    receipt: &serde_json::Value,
    installed_version: &str,
    installed_binary: &Path,
) -> anyhow::Result<()> {
    verify_refresh_binary_version(
        receipt
            .get("refresh_binary_version")
            .and_then(|v| v.as_str()),
        installed_version,
        installed_binary,
    )?;
    let projects = receipt
        .get("projects")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|project| project.get("retired_toml"));
    let user = receipt
        .pointer("/user_level_store/retired_toml")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten();
    for maintenance in projects.chain(user) {
        let represented = match maintenance.get("status").and_then(|v| v.as_str()) {
            Some("repaired" | "unchanged" | "missing" | "planned") => true,
            Some("failed") => maintenance.get("error").and_then(|v| v.as_str()).is_some(),
            _ => false,
        };
        if !represented {
            continue;
        }
        if let Some(path) = maintenance
            .get("path")
            .and_then(|v| v.as_str())
            .map(Path::new)
            && path.is_absolute()
            && path.file_name() == Some(std::ffi::OsStr::new("config.toml"))
            && let Some(root) = path.parent()
        {
            crate::config::represented_retired_config(root);
        }
    }
    Ok(())
}

/// The child must be the binary we just installed. A version it does not
/// report — or reports differently — means something else answered (a stale
/// `cas` earlier on PATH, a wrapper script), and its refresh proves nothing.
pub(super) fn verify_refresh_binary_version(
    reported: Option<&str>,
    installed_version: &str,
    installed_binary: &Path,
) -> anyhow::Result<()> {
    let reported = reported.map(str::trim).unwrap_or_default();
    if reported == installed_version.trim() {
        return Ok(());
    }
    anyhow::bail!(
        "the refresh ran as version {reported:?} but {} was just installed as {installed_version}; \
         refusing to report a converged update — run `cas update` again",
        installed_binary.display()
    )
}

/// The receipt for a swap whose post-install phases could not run (cas-91ba).
pub(super) fn skipped_refresh_receipt(installed_version: &str, reason: &str) -> serde_json::Value {
    serde_json::json!({
        "binary_updated": true,
        "version": installed_version,
        "refresh_binary_version": serde_json::Value::Null,
        "refresh_status": "skipped",
        "message": reason,
    })
}

fn run_post_swap_hook(
    installed_binary: &Path,
    previous_version: &str,
    json: bool,
) -> anyhow::Result<()> {
    let status = build_post_swap_command(installed_binary, previous_version, json)
        .status()
        .with_context(|| {
            format!(
                "run post-update hook from installed binary {}",
                installed_binary.display()
            )
        })?;
    if !status.success() {
        anyhow::bail!(
            "post-update hook from {} exited with {status}",
            installed_binary.display()
        );
    }
    Ok(())
}

/// Try to get a GitHub auth token from `gh auth token` or GITHUB_TOKEN env var.
fn github_auth_token() -> Option<String> {
    // Try GITHUB_TOKEN env var first
    if let Ok(token) = std::env::var("GITHUB_TOKEN") {
        if !token.is_empty() {
            return Some(token);
        }
    }
    // Fall back to `gh auth token`
    crate::gh_budget::output(
        crate::bounded_process::Command::new("gh").args(["auth", "token"]),
        std::time::Duration::from_secs(10),
    )
    .ok()
        .and_then(|o| {
            if o.status.success() {
                String::from_utf8(o.stdout)
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            } else {
                None
            }
        })
}

/// Compare semantic versions to check if `new` is newer than `current`
pub(super) fn is_newer(new: &str, current: &str) -> bool {
    let parse = |v: &str| -> Option<(u32, u32, u32)> {
        let parts: Vec<&str> = v.trim_start_matches('v').split('.').collect();
        if parts.len() >= 3 {
            Some((
                parts[0].parse().ok()?,
                parts[1].parse().ok()?,
                parts[2].split('-').next()?.parse().ok()?,
            ))
        } else {
            None
        }
    };

    match (parse(new), parse(current)) {
        (Some((n1, n2, n3)), Some((c1, c2, c3))) => (n1, n2, n3) > (c1, c2, c3),
        _ => false,
    }
}
