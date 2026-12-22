use std::future::IntoFuture;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::ai_enrichment::HttpAiEnrichmentProvider;
use crate::config::{Config, HubTransportMode};
use crate::hub::{
    AuthStore, DEFAULT_VIEWER_QUEUE_CAPACITY, DaemonConnector, HubProcessRecord, HubRuntimePaths,
    HubState, LocalSessionReadModel, MachineEventBus, MachineIdentityStore, MachineMetadata,
    MachineTransport, PreAuthAuthorizer, SessionCatalog, SessionMultiplexer, TailscaleServeManager,
    TransportSecurity, load_cloud_device_suggestions, router, spawn_attention_enricher,
};

use super::lifecycle::{
    HUB_STARTUP_LOCK_TIMEOUT, hold_hub_test_barrier, resolve_lifecycle_tailscale_request,
};
use super::{
    HUB_CONNECTION_DRAIN_TIMEOUT, HubServeArgs, PUBLICATION_PENDING, host_transport_mode,
    hub_log_line, publication_failure_is_fatal,
};

/// One hub.log breadcrumb, prefixed with an RFC 3339 UTC timestamp so the
/// log can be lined up against the service manager's journal.
/// cas-f461: stderr is what reaches the journal. Return a line only when the
/// publication failure cause differs from the last one reported, so retries
/// of the same failure stay silent.
pub(super) fn publication_cause_line(last: &mut Option<String>, cause: &str) -> Option<String> {
    if last.as_deref() == Some(cause) {
        return None;
    }
    *last = Some(cause.to_owned());
    Some(format!("cas hub: Tailscale Serve unavailable; keeping loopback-only: {cause}"))
}

/// Bind `addr`. When it leaves the port to the kernel, keep the previous hub's
/// port unless another process took it after that hub died.
async fn bind_hub_listener(
    addr: SocketAddr,
    preferred_port: Option<u16>,
) -> Result<tokio::net::TcpListener> {
    if addr.port() == 0
        && let Some(port) = preferred_port
    {
        match tokio::net::TcpListener::bind((addr.ip(), port)).await {
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {}
            bound => return bound.with_context(|| format!("bind hub listener {}:{port}", addr.ip())),
        }
    }
    tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind hub listener {addr}"))
}

pub(super) fn serve_foreground_logged(
    args: &HubServeArgs,
    tailscale_serve: bool,
    tailscale_port: u16,
    addr: SocketAddr,
    paths: HubRuntimePaths,
    mut startup_log: std::fs::File,
    nofile_limit: Option<u64>,
) -> Result<()> {
    let (tailscale_serve, tailscale_port) = resolve_lifecycle_tailscale_request(
        tailscale_serve,
        tailscale_port,
        &paths,
    )?;
    let transport_mode = if tailscale_serve {
        match host_transport_mode()? {
            // An explicit --tailscale-serve overrides the saved loopback choice.
            HubTransportMode::Loopback => HubTransportMode::Auto,
            configured => configured,
        }
    } else {
        HubTransportMode::Loopback
    };
    // AuthStore::open takes an exclusive auth.lock. Do this before claiming
    // hub.lock: a stale auth writer must never leave a launchd hub process
    // holding the machine lock while it waits indefinitely.
    let machine = MachineIdentityStore::new(paths.root()).load_or_create()?;
    let auth = AuthStore::open(paths.root(), machine.id.clone())?;
    // Commander hub is machine-scoped, so its one AI-enrichment opt-in comes
    // from the host config rather than whichever project launched the daemon.
    let ai_enrichment = dirs::home_dir()
        .map(|home| {
            Config::load(&home.join(".cas"))
                .unwrap_or_default()
                .factory()
                .ai_enrichment
        })
        .unwrap_or_default();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let launched_by = args.launched_by.clone();
    let launched_at = args.launched_at.clone();
    runtime.block_on(async move {
        // Bind before hub.lock so a failed port acquisition cannot strand a
        // machine-lock owner with no listener to diagnose or stop.
        let listener = bind_hub_listener(addr, args.preferred_port).await?;
        let actual = listener.local_addr()?;
        let lock = paths.try_acquire_instance_lock()?;
        if lock.is_none() {
            hold_hub_test_barrier(
                "CAS_TEST_HUB_STARTUP_LOCK_BARRIER",
                "startup-lock-waiter",
                "release-startup-lock",
                std::process::id(),
            )?;
        }
        // The launcher hands ownership to this process without an atomic lock
        // transfer. Let a concurrent stop finish its bounded cleanup rather
        // than treating a transient owner in that gap as a failed launch.
        let mut lock = match lock {
            Some(lock) => lock,
            None => paths.wait_for_instance_lock(HUB_STARTUP_LOCK_TIMEOUT)?,
        };
        let tailscale_manager = TailscaleServeManager::new(paths.root());
        let prior_serve_target = args.prior_tailscale_serve_port.zip(args.prior_tailscale_serve_target.clone())
            .or_else(|| paths.read_process_record().ok().and_then(|previous| {
                Some((previous.tailscale_serve_port?, previous.tailscale_serve_target?))
            }))
            .filter(|_| tailscale_serve);
        let started_at = chrono::Utc::now().to_rfc3339();
        let mut record = HubProcessRecord {
            pid: std::process::id(),
            sid: current_session_id(),
            pgid: current_process_group_id(),
            bind: actual.ip().to_string(),
            port: actual.port(),
            kernel_assigned_port: args.port == 0,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            started_at: started_at.clone(),
            cgroup: args.cgroup.clone(),
            launched_by: Some(launched_by),
            launched_at: Some(launched_at.unwrap_or(started_at)),
            public_url: None,
            // A legacy runtime record may be the only ownership evidence.
            // Carry it through pending and failed starts until publication
            // replaces it below. public_url=None and the starting lock phase
            // keep this old route from being mistaken for a ready new shim.
            tailscale_serve_port: prior_serve_target.as_ref().map(|(port, _)| *port),
            tailscale_cli: tailscale_serve.then(|| tailscale_manager.executable_display()),
            tailscale_serve_target: prior_serve_target.as_ref().map(|(_, target)| target.clone()),
            transport_warning: None,
            nofile_limit,
        };
        hold_hub_test_barrier(
            "CAS_TEST_HUB_RECORD_PUBLICATION_BARRIER",
            "hub-record-pending",
            "release-hub-record",
            record.pid,
        )?;
        paths.write_process_record(&record)?;
        hold_hub_test_barrier(
            "CAS_TEST_HUB_STARTUP_BARRIER",
            "hub-starting",
            "release-hub-startup",
            record.pid,
        )?;
        let mut startup_guard = HubStartupGuard::new(paths.clone(), tailscale_manager.clone());
        // Take over the stop signals before anything is published. By default
        // they kill the process, which would leave the mapping behind.
        let publication_cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shutdown = shutdown_on_signal(publication_cancelled.clone())?;

        let (tailscale_listener, tailscale, transport_warning) = if tailscale_serve {
            let proxy_listener =
                tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let proxy_port = proxy_listener.local_addr()?.port();
            let ensure_started = Instant::now();
            let service_startup = args.launched_by == "service";
            let startup_manager = tailscale_manager.clone().with_cancellation(publication_cancelled.clone());
            // Service Auto begins serving immediately, even if a CLI command
            // hangs. Its publication work runs beside both listeners below.
            let ensure_result = if service_startup && transport_mode == HubTransportMode::Auto {
                Err(anyhow::anyhow!(PUBLICATION_PENDING))
            } else if service_startup {
                tokio::select! {
                    result = startup_manager.ensure_for_service(proxy_port, tailscale_port, prior_serve_target.clone()) => result,
                    _ = shutdown_requested(shutdown.clone()) => Err(anyhow::anyhow!("hub stopped during startup")),
                }
            } else {
                startup_manager.ensure_with_prior_target(proxy_port, tailscale_port, prior_serve_target.clone())
            };
            let _ = writeln!(
                startup_log,
                "{}",
                hub_log_line(&format!(
                    "Tailscale Serve ensure {} in {}ms",
                    match &ensure_result {
                        Ok(_) => "succeeded".to_owned(),
                        Err(error) => format!("failed: {error:#}"),
                    },
                    ensure_started.elapsed().as_millis(),
                )),
            );
            if *shutdown.borrow() {
                // The startup guard removes the mapping and the process record.
                return Ok(());
            }
            match ensure_result {
                Ok(receipt) => (Some(proxy_listener), Some(receipt), None),
                Err(error) if publication_failure_is_fatal(transport_mode) => {
                    if service_startup {
                        // Keep the cause observable between manager restarts. The
                        // next start captures old ownership before replacing this
                        // record, and a successful publication clears the warning.
                        let _ = tailscale_manager.disable_owned();
                        record.transport_warning = Some(format!("{error:#}"));
                        paths.write_process_record(&record)?;
                        startup_guard.disarm();
                    }
                    let context = if service_startup {
                        "Tailscale Serve service startup exhausted its bounded retries"
                    } else {
                        "Hub transport required: Tailscale Serve startup failed"
                    };
                    return Err(error).context(context);
                }
                Err(error) => {
                    let warning = error.to_string();
                    if warning != PUBLICATION_PENDING
                        && let Some(line) = publication_cause_line(&mut None, &warning)
                    {
                        eprintln!("{line}");
                    }
                    tracing::warn!(%warning, "Tailscale Serve refused; keeping Commander loopback-only");
                    (Some(proxy_listener), None, Some(warning))
                }
            }
        } else {
            (None, None, None)
        };
        record.public_url = tailscale.as_ref().map(|receipt| receipt.public_url.clone());
        // Auto fallback can be a successful local start while the old Serve
        // route still points at a dead shim. Keep exact legacy ownership for
        // background recovery; public_url never advertises it as ready.
        if let Some(receipt) = &tailscale {
            record.tailscale_serve_port = Some(receipt.https_port);
            record.tailscale_serve_target = Some(receipt.local_target.clone());
        }
        record.transport_warning = transport_warning;
        paths.write_process_record(&record)?;

        let hooks = crate::hub::HubRuntimeHooks::default();
        let catalog = SessionCatalog::new(LocalSessionReadModel::with_hooks(hooks));
        let events = MachineEventBus::open(1024, paths.events_path())?;
        let attention_task = ai_enrichment.enabled.then(|| {
            let receiver = events.enable_enrichment();
            spawn_attention_enricher(
                events.clone(),
                receiver,
                Arc::new(HttpAiEnrichmentProvider::new(ai_enrichment.clone())),
            )
        });
        let connector = DaemonConnector::new(
            SessionMultiplexer::new(DEFAULT_VIEWER_QUEUE_CAPACITY),
            events.clone(),
        );
        let metadata = MachineMetadata {
            transport: MachineTransport {
                kind: if tailscale.is_some() {
                    "tailscale_serve".to_owned()
                } else {
                    "loopback".to_owned()
                },
                public_url: tailscale.as_ref().map(|receipt| receipt.public_url.clone()),
            },
            cloud_devices: load_cloud_device_suggestions(),
        };
        let mut state = HubState::new_with_hooks(
            catalog.clone(),
            Arc::new(PreAuthAuthorizer),
            machine,
            connector,
            events.clone(),
            hooks,
        )
        .with_auth(auth)
        .with_effective_origin(format!("http://{actual}"))
        .with_machine_metadata(metadata);
        if let Some(public_url) = tailscale.as_ref().map(|receipt| &receipt.public_url) {
            state = state.with_effective_origin(public_url.trim_end_matches('/'));
        }
        let (publication_stop, publication_stopped) = tokio::sync::watch::channel(false);
        let publication_task = if tailscale.is_none() && let Some(proxy) = &tailscale_listener {
            let proxy_port = proxy.local_addr()?.port();
            let manager = tailscale_manager.clone().with_cancellation(publication_cancelled.clone());
            let state = state.clone();
            let paths = paths.clone();
            let record = record.clone();
            let log = startup_log.try_clone()?;
            Some(tokio::spawn(recover_tailscale_publication(
                manager, proxy_port, tailscale_port, prior_serve_target,
                paths, record, state, log, publication_stopped,
            )))
        } else { None };
        // Agents write theme state from their own processes; announce it.
        let _theme_watch = crate::hub::watch_theme(paths.root(), events.clone())
            .map_err(|error| tracing::warn!(%error, "theme state watch is off"))
            .ok();
        let theme_store = crate::theme::store::ThemeStore::new(paths.root());
        let theme_save_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(15));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let store = theme_store.clone();
                match tokio::task::spawn_blocking(move || store.retry_library_saves()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => tracing::warn!(%error, "could not drain theme library saves"),
                    Err(error) => tracing::warn!(%error, "theme library save loop could not finish an attempt"),
                }
            }
        });
        // Session add/remove events need names only; an idle second rereads nothing.
        let event_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            let mut seen = None;
            loop {
                interval.tick().await;
                let Ok((stamp, names)) = tokio::task::spawn_blocking(move || {
                    let names = crate::ui::factory::SessionManager::new().names_if_changed(&mut seen);
                    (seen, names)
                })
                .await
                else {
                    continue;
                };
                seen = stamp;
                if let Ok(Some(names)) = names {
                    events.reconcile_sessions(names).await;
                }
            }
        });

        // cas-9b7d: upload bound projects' operator messages to the account
        // inbox, independent of viewer presence. Idle until enrolled.
        let operator_inbox_task =
            crate::hub::operator_inbox::drain::spawn_drain_loop(paths.root().to_path_buf());
        // cas-f1fb: sync registered cloud-linked stores no session has open.
        let idle_sync_loop =
            crate::hub::idle_sync::spawn_idle_sync_loop(paths.root().to_path_buf());
        let presence_task =
            crate::hub::operator_inbox::presence::spawn_presence_loop(paths.root().to_path_buf());
        // cas-2f55: delete secrets saved with a stated time once it passes.
        let secret_sweep_task = crate::hub::secret_auto_delete::spawn_sweep_loop();

        crate::hub::launch_env::warm_login_path();
        lock.set_phase("running")?;
        let result = if let Some(proxy_listener) = tailscale_listener {
            serve_with_trusted_tls_proxy(listener, state, proxy_listener, shutdown).await
        } else {
            serve_with_bounded_connection_drain(listener, router(state), shutdown).await
        };
        // Join the current CLI probe before owned-route cleanup. Cancelling
        // only its async parent would leave spawn_blocking free to republish
        // after stop. The probe reaps its own process group on cancellation.
        publication_cancelled.store(true, std::sync::atomic::Ordering::Release);
        let _ = publication_stop.send(true);
        if let Some(task) = publication_task { let _ = task.await; }
        event_task.abort();
        theme_save_task.abort();
        operator_inbox_task.abort();
        idle_sync_loop.stop();
        presence_task.abort();
        secret_sweep_task.abort();
        if let Some(task) = attention_task {
            task.abort();
        }
        let _ = lock.set_phase("stopping");
        startup_guard.disarm();
        // A service manager stops a foreground hub with SIGTERM instead of
        // routing through `cas hub stop`. Always tear down only Cassy's exact
        // owned mapping here so an uninstall/reboot cannot leave a stale
        // Tailscale Serve publication behind. A restart republishes it from
        // the same private receipt and keeps machine identity/auth untouched.
        let _ = tailscale_manager.disable_owned();
        paths.remove_process_record()?;
        #[cfg(debug_assertions)]
        hold_instance_lock_after_record_removal_for_test()?;
        result
    })
}

/// Auto publication recovers in place; the listeners, pairing state and
/// process identity survive every failure. Foreign handlers still pass through
/// the manager's exact ownership checks on every attempt.
async fn recover_tailscale_publication<R: crate::hub::SessionReadModel>(
    manager: TailscaleServeManager,
    proxy_port: u16,
    https_port: u16,
    prior_target: Option<(u16, String)>,
    paths: HubRuntimePaths,
    mut record: HubProcessRecord,
    state: HubState<R>,
    mut log: std::fs::File,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    let mut delay = Duration::from_secs(1);
    let mut last_cause = record.transport_warning.clone();
    loop {
        if *stop.borrow() { return; }
        let attempt_manager = manager.clone();
        let prior = prior_target.clone();
        let result = tokio::task::spawn_blocking(move || {
            attempt_manager.ensure_with_prior_target(proxy_port, https_port, prior)
        }).await;
        if *stop.borrow() { return; }
        let result = result.unwrap_or_else(|error| Err(anyhow::anyhow!("Tailscale publication task failed: {error}")));
        match result {
            Ok(receipt) => {
                record.public_url = Some(receipt.public_url.clone());
                record.tailscale_serve_port = Some(receipt.https_port);
                record.tailscale_serve_target = Some(receipt.local_target);
                record.transport_warning = None;
                match paths.write_process_record(&record) {
                    Ok(()) => {
                        state.publish_tailscale_transport(&receipt.public_url);
                        let _ = writeln!(log, "{}", hub_log_line("Tailscale Serve publication recovered in background"));
                        return;
                    }
                    Err(error) => {
                        // Retry persistence too; the owned receipt safely
                        // recognizes this same live shim on the next pass.
                        record.public_url = None;
                        record.transport_warning = Some(format!("Cannot record Tailscale publication: {error}"));
                    }
                }
            }
            Err(error) => {
                record.transport_warning = Some(format!("{error:#}"));
                let _ = paths.write_process_record(&record);
            }
        }
        if let Some(warning) = &record.transport_warning {
            let _ = writeln!(log, "{}", hub_log_line(&format!(
                "Tailscale Serve unavailable; keeping loopback and retrying in {}s: {warning}", delay.as_secs())));
            if let Some(line) = publication_cause_line(&mut last_cause, warning) {
                eprintln!("{line}");
            }
        }
        tokio::select! {
            _ = stop.changed() => return,
            _ = tokio::time::sleep(delay) => {},
        }
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

struct HubStartupGuard {
    paths: HubRuntimePaths,
    tailscale_manager: TailscaleServeManager,
    armed: bool,
}

impl HubStartupGuard {
    fn new(paths: HubRuntimePaths, tailscale_manager: TailscaleServeManager) -> Self {
        Self {
            paths,
            tailscale_manager,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for HubStartupGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.tailscale_manager.disable_owned();
            let _ = self.paths.remove_process_record();
        }
    }
}

async fn serve_with_bounded_connection_drain(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    stop: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let server = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_requested(shutdown_rx))
        .into_future();
    tokio::pin!(server);

    tokio::select! {
        result = &mut server => result.context("Commander hub server failed"),
        _ = shutdown_requested(stop) => {
            let _ = shutdown_tx.send(true);
            match tokio::time::timeout(HUB_CONNECTION_DRAIN_TIMEOUT, &mut server).await {
                Ok(result) => result.context("Commander hub server failed"),
                Err(_) => {
                    // Axum's graceful shutdown deliberately waits for upgraded
                    // WebSockets and other active requests forever. Returning
                    // drops the server future; the enclosing runtime then closes
                    // those tasks so Commander clients observe a non-normal close
                    // and reconnect to the replacement hub.
                    tracing::warn!(
                        timeout_seconds = HUB_CONNECTION_DRAIN_TIMEOUT.as_secs_f64(),
                        "Commander connection drain expired; force-closing live clients"
                    );
                    Ok(())
                }
            }
        }
    }
}

#[cfg(debug_assertions)]
fn hold_instance_lock_after_record_removal_for_test() -> Result<()> {
    use std::fs;
    use std::fs::OpenOptions;
    use std::path::PathBuf;

    let Some(root) = std::env::var_os("CAS_TEST_HUB_LOCK_RELEASE_BARRIER") else {
        return Ok(());
    };
    let root = PathBuf::from(root);
    fs::create_dir_all(&root)?;
    let claim = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join("claimed"));
    match claim {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    fs::write(root.join("record-removed-lock-held"), b"ready\n")?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while !root.join("release").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    anyhow::ensure!(
        root.join("release").exists(),
        "test hub lock-release barrier timed out"
    );
    Ok(())
}

async fn serve_with_trusted_tls_proxy<R: crate::hub::SessionReadModel>(
    plaintext_listener: tokio::net::TcpListener,
    state: HubState<R>,
    trusted_proxy_listener: tokio::net::TcpListener,
    stop: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let plaintext = axum::serve(plaintext_listener, router(state.clone()))
        .with_graceful_shutdown(shutdown_requested(shutdown_rx.clone()))
        .into_future();
    let trusted_proxy = axum::serve(
        trusted_proxy_listener,
        router(state.with_response_transport(TransportSecurity::TrustedLoopbackTlsProxy)),
    )
    .with_graceful_shutdown(shutdown_requested(shutdown_rx))
    .into_future();
    tokio::pin!(plaintext);
    tokio::pin!(trusted_proxy);

    enum FirstExit {
        Shutdown,
        Plaintext(std::io::Result<()>),
        TrustedProxy(std::io::Result<()>),
    }
    let first = tokio::select! {
        _ = shutdown_requested(stop) => FirstExit::Shutdown,
        result = &mut plaintext => FirstExit::Plaintext(result),
        result = &mut trusted_proxy => FirstExit::TrustedProxy(result),
    };
    let _ = shutdown_tx.send(true);

    match first {
        FirstExit::Shutdown => {
            match tokio::time::timeout(HUB_CONNECTION_DRAIN_TIMEOUT, async {
                tokio::join!(&mut plaintext, &mut trusted_proxy)
            })
            .await
            {
                Ok((plaintext, trusted_proxy)) => {
                    plaintext.context("Commander loopback listener failed")?;
                    trusted_proxy.context("Commander trusted proxy listener failed")?;
                }
                Err(_) => {
                    tracing::warn!(
                        timeout_seconds = HUB_CONNECTION_DRAIN_TIMEOUT.as_secs_f64(),
                        "Commander connection drain expired; force-closing live clients"
                    );
                }
            }
            Ok(())
        }
        FirstExit::Plaintext(result) => {
            let _ = trusted_proxy.await;
            result.context("Commander loopback listener failed")?;
            anyhow::bail!("Commander loopback listener exited unexpectedly")
        }
        FirstExit::TrustedProxy(result) => {
            let _ = plaintext.await;
            result.context("Commander trusted proxy listener failed")?;
            anyhow::bail!("Commander trusted proxy listener exited unexpectedly")
        }
    }
}

async fn shutdown_requested(mut receiver: tokio::sync::watch::Receiver<bool>) {
    if *receiver.borrow_and_update() {
        return;
    }
    let _ = receiver.changed().await;
}

/// Installs the stop-signal handlers before returning. The receiver turns true
/// on the first signal and stays true, so a stop that arrives during startup is
/// still seen once the hub serves. `cancelled` then ends any Tailscale command
/// in flight.
fn shutdown_on_signal(
    cancelled: Arc<std::sync::atomic::AtomicBool>,
) -> Result<tokio::sync::watch::Receiver<bool>> {
    let (requested, receiver) = tokio::sync::watch::channel(false);
    #[cfg(unix)]
    let signalled = {
        use tokio::signal::unix::{SignalKind, signal};
        let mut interrupt = signal(SignalKind::interrupt()).context("install SIGINT handler")?;
        let mut terminate = signal(SignalKind::terminate()).context("install SIGTERM handler")?;
        async move {
            tokio::select! {
                _ = interrupt.recv() => {},
                _ = terminate.recv() => {},
            }
        }
    };
    #[cfg(not(unix))]
    let signalled = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    tokio::spawn(async move {
        signalled.await;
        // Requested first: a command that fails because it was cancelled must
        // find the stop already visible.
        let _ = requested.send(true);
        cancelled.store(true, std::sync::atomic::Ordering::Release);
    });
    Ok(receiver)
}

fn current_session_id() -> Option<u32> {
    #[cfg(unix)]
    {
        // SAFETY: getsid(0) only reads the calling process's session id.
        let sid = unsafe { libc::getsid(0) };
        (sid >= 0).then_some(sid as u32)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn current_process_group_id() -> Option<u32> {
    #[cfg(unix)]
    {
        // SAFETY: getpgrp only reads the calling process's process-group id.
        let pgid = unsafe { libc::getpgrp() };
        (pgid >= 0).then_some(pgid as u32)
    }
    #[cfg(not(unix))]
    {
        None
    }
}
