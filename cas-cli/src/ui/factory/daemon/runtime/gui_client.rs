use crate::ui::factory::daemon::mcp_hooks::{MCP, VERIFIER_FACTORY_STORE_BUDGET};
use crate::ui::factory::daemon::imports::*;
use crate::ui::factory::daemon::runtime::pane_size::{PaneSizeDecision, decide_pane_size};
use crate::ui::factory::protocol::{
    ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, MAX_MESSAGE_SIZE, PaneInfo, PaneKind,
    SessionState, decode_length, encode_message,
};

/// Encode a DaemonMessage into a framed byte vector, or None on error.
fn encode_frame(msg: &DaemonMessage) -> Option<Vec<u8>> {
    encode_message(msg).ok()
}

/// Queue a pre-encoded frame into a GUI client's write buffer.
fn queue_frame(client: &mut GuiConnection, frame: &[u8]) {
    client.write_buf.extend(frame);
}

/// GUI transport adapter for the shared Commander control dispatcher.
pub(super) fn commander_control_from_gui_message(
    message: &ClientMessage,
) -> Option<super::delivery::CommanderControl> {
    // cas-ca22: the GUI socket carries no relay authentication.
    super::delivery::commander_control_from_message(message, false)
}

impl FactoryDaemon {
    fn send_binding_intake_reply(&mut self, client_id: usize, reply: super::violet_intake::IntakeReply) {
        if let Some(frame) = encode_frame(&DaemonMessage::BindingIntake { reply })
            && let Some(client) = self.gui_clients.get_mut(&client_id) {
            queue_frame(client, &frame);
        }
    }

    pub(super) fn finish_binding_intake_replies(&mut self) {
        for (client, reply) in self.binding_intake.replies() {
            self.send_binding_intake_reply(client, reply);
        }
    }

    fn send_verifier_reply(&mut self, client_id: usize, dispatch_id: String, result: Result<(), String>) {
        let reply = match result {
            Ok(()) => DaemonMessage::VerifierLaunched { dispatch_id },
            Err(message) => {
                tracing::warn!(%dispatch_id, %message, "verifier launch refused");
                DaemonMessage::Error { message, client_ref: Some(dispatch_id) }
            }
        };
        if let Some(frame) = encode_frame(&reply)
            && let Some(client) = self.gui_clients.get_mut(&client_id) {
            queue_frame(client, &frame);
        }
    }

    fn finish_verifier_launches(&mut self) {
        use super::prompt_queue_jobs::ExternalOutcome;
        self.queue_jobs.apply_completions();
        for completion in self.queue_jobs.take_external_completions_where(|kind| kind == "VerifierLaunch") {
            let Some(key) = completion.key.strip_prefix("VerifierLaunch:") else { continue; };
            let Some((client, dispatch)) = key.split_once(':') else { continue; };
            let Ok(client) = client.parse::<usize>() else { continue; };
            let result = match completion.outcome {
                Ok(ExternalOutcome::Done(value)) => value.downcast::<Result<(), String>>()
                    .map(|result| *result).unwrap_or_else(|_| Err("verifier_factory_launch_result_type".into())),
                Ok(ExternalOutcome::Dropped) => Err("verifier_factory_launch_dropped".into()),
                Err(error) => Err(format!("verifier_factory_launch_panicked: {}", error.message)),
            };
            self.send_verifier_reply(client, dispatch.to_string(), result);
        }
    }

    /// Accept new GUI client connections (non-blocking).
    pub(super) fn accept_gui_clients(&mut self) -> bool {
        let mut any_new = false;
        loop {
            match self.gui_listener.accept() {
                Ok((mut stream, _addr)) => {
                    if stream.set_nonblocking(true).is_err() {
                        continue;
                    }

                    let client_id = self.next_gui_client_id;
                    self.next_gui_client_id += 1;

                    // Build and send Welcome message with current state
                    let state = self.build_session_state();
                    let scrollback = self.build_scrollback(&state);
                    let welcome = DaemonMessage::Welcome {
                        session_name: self.session_name.clone(),
                        state,
                        scrollback: Some(scrollback),
                        protocol_version: crate::ui::factory::protocol::PROTOCOL_VERSION,
                        capabilities: crate::ui::factory::protocol::local_gui_capabilities(),
                        pane_bootstrap: Vec::new(),
                        supervisor_commands: self.supervisor_command_entries(),
                    };

                    let frame = match encode_frame(&welcome) {
                        Some(f) => f,
                        None => continue,
                    };

                    // Blocking write for the initial Welcome
                    let _ = stream.set_nonblocking(false);
                    if let Err(error) = stream.write_all(&frame) {
                        // A one-shot sender may already have closed. Its inbound
                        // frames still belong to process_gui_client_input.
                        tracing::debug!(client_id, %error, "GUI welcome write failed; draining input");
                    }
                    let _ = stream.set_nonblocking(true);
                    let Ok(stream) = tokio::io::unix::AsyncFd::with_interest(
                        stream,
                        tokio::io::Interest::READABLE,
                    ) else {
                        continue;
                    };

                    tracing::info!("GUI client {} connected", client_id);
                    self.gui_clients.insert(client_id, GuiConnection {
                        stream,
                        read_buf: Vec::with_capacity(4096),
                        write_buf: VecDeque::with_capacity(8192),
                        pane_sizes: HashMap::new(),
                    });
                    any_new = true;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        any_new
    }

    /// Process input from all GUI clients, returning whether any activity occurred.
    pub(super) async fn process_gui_client_input(&mut self) -> bool {
        self.finish_verifier_launches();
        let client_ids: Vec<usize> = self.gui_clients.keys().copied().collect();
        let mut disconnected = Vec::new();
        let mut messages: Vec<(usize, ClientMessage)> = Vec::new();

        for client_id in client_ids {
            if let Some(client) = self.gui_clients.get_mut(&client_id) {
                // Read available bytes
                let mut buf = [0u8; 4096];
                loop {
                    match client.stream.get_mut().read(&mut buf) {
                        Ok(0) => {
                            disconnected.push(client_id);
                            break;
                        }
                        Ok(n) => {
                            client.read_buf.extend_from_slice(&buf[..n]);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(_) => {
                            disconnected.push(client_id);
                            break;
                        }
                    }
                }

                // Parse complete messages from the read buffer
                loop {
                    if client.read_buf.len() < FRAME_HEADER_SIZE {
                        break;
                    }
                    let header: [u8; FRAME_HEADER_SIZE] =
                        client.read_buf[..FRAME_HEADER_SIZE].try_into().unwrap();
                    let msg_len = decode_length(&header);
                    if msg_len > MAX_MESSAGE_SIZE {
                        tracing::warn!(
                            "GUI client {} sent oversized message ({} bytes)",
                            client_id,
                            msg_len
                        );
                        disconnected.push(client_id);
                        break;
                    }
                    let total = FRAME_HEADER_SIZE + msg_len;
                    if client.read_buf.len() < total {
                        break;
                    }
                    let json_bytes = &client.read_buf[FRAME_HEADER_SIZE..total];
                    match serde_json::from_slice::<ClientMessage>(json_bytes) {
                        Ok(msg) => messages.push((client_id, msg)),
                        Err(e) => {
                            tracing::warn!("GUI client {} sent invalid message: {}", client_id, e);
                        }
                    }
                    client.read_buf.drain(..total);
                }
            }
        }

        for id in &disconnected {
            let had_sizes = self
                .gui_clients
                .get(id)
                .is_some_and(|c| !c.pane_sizes.is_empty());
            self.gui_clients.remove(id);
            tracing::info!("GUI client {} disconnected", id);
            if had_sizes {
                self.reconcile_after_gui_disconnect();
            }
        }

        let had_activity = !messages.is_empty();
        for (client_id, msg) in messages {
            self.handle_gui_message(client_id, msg).await;
        }
        had_activity
    }

    /// Flush pending output to all GUI clients.
    pub(super) fn flush_gui_client_output(&mut self) {
        // A failed output write does not imply an empty input half. A sender
        // can send Input and close after this pass's input read (cas-b235).
        // Only process_gui_client_input may remove it, after draining frames.
        for client in self.gui_clients.values_mut() {
            if client.write_buf.is_empty() {
                continue;
            }
            let (front, back) = client.write_buf.as_slices();
            let chunk = if !front.is_empty() { front } else { back };
            match client.stream.get_mut().write(chunk) {
                Ok(0) => client.write_buf.clear(),
                Ok(n) => {
                    client.write_buf.drain(..n);
                }
                Err(e) => match e.kind() {
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted => {}
                    _ => client.write_buf.clear(),
                },
            }
        }
    }

    /// Forward per-pane PTY output to all connected GUI clients.
    pub(super) fn forward_pane_output_to_gui(&mut self, pane_id: &str, data: &[u8]) {
        if self.gui_clients.is_empty() || data.is_empty() {
            return;
        }
        let msg = DaemonMessage::Output {
            pane_id: pane_id.to_string(),
            data: data.to_vec(),
        };
        if let Some(frame) = encode_frame(&msg) {
            for client in self.gui_clients.values_mut() {
                queue_frame(client, &frame);
            }
        }
    }

    /// Notify all protocol clients (GUI + WS) that a pane was added.
    pub(super) fn notify_pane_added(&mut self, pane_id: &str, kind: cas_mux::PaneKind) {
        if self.gui_clients.is_empty() && self.ws_clients.is_empty() {
            return;
        }
        let (input_bytes_received, input_bytes_written) = self.app.mux.get(pane_id)
            .map(|pane| pane.input_byte_counts()).unwrap_or_default();
        let msg = DaemonMessage::PaneAdded {
            pane: PaneInfo {
                id: pane_id.to_string(),
                kind: PaneKind::from(kind),
                focused: false,
                title: pane_id.to_string(),
                exited: false,
                input_bytes_received,
                input_bytes_written,
            },
        };
        self.broadcast_daemon_message(&msg);
    }

    /// Notify all protocol clients (GUI + WS) that a pane was removed.
    pub(super) fn notify_pane_removed(&mut self, pane_id: &str) {
        if self.gui_clients.is_empty() && self.ws_clients.is_empty() {
            return;
        }
        let msg = DaemonMessage::PaneRemoved {
            pane_id: pane_id.to_string(),
        };
        self.broadcast_daemon_message(&msg);
    }

    /// Notify all protocol clients (GUI + WS) that a pane exited.
    pub(super) fn notify_pane_exited(&mut self, pane_id: &str, exit_code: Option<i32>) {
        if self.gui_clients.is_empty() && self.ws_clients.is_empty() {
            return;
        }
        let msg = DaemonMessage::PaneExited {
            pane_id: pane_id.to_string(),
            exit_code,
        };
        self.broadcast_daemon_message(&msg);
    }

    /// Send periodic state updates to all protocol clients (GUI + WS).
    pub(super) fn send_state_update(&mut self) {
        if self.gui_clients.is_empty() && self.ws_clients.is_empty() {
            return;
        }
        let state = self.build_session_state();
        let msg = DaemonMessage::StateUpdate { state };
        self.broadcast_daemon_message(&msg);
    }

    // Legacy aliases for backward compatibility with callers
    pub(super) fn gui_notify_pane_added(&mut self, pane_id: &str, kind: cas_mux::PaneKind) {
        self.notify_pane_added(pane_id, kind);
    }
    pub(super) fn gui_notify_pane_removed(&mut self, pane_id: &str) {
        self.notify_pane_removed(pane_id);
    }
    pub(super) fn gui_notify_pane_exited(&mut self, pane_id: &str, exit_code: Option<i32>) {
        self.notify_pane_exited(pane_id, exit_code);
    }
    #[allow(dead_code)]
    pub(super) fn gui_send_state_update(&mut self) {
        self.send_state_update();
    }

    /// Handle a single ClientMessage from a GUI client.
    async fn handle_gui_message(&mut self, client_id: usize, msg: ClientMessage) {
        // GH #1165: operator commands may touch the store under the pass
        // wait budget; terminal IO may not.
        let _operator_command = (!super::ws_client::is_terminal_io(&msg))
            .then(cas_store::wait_budget::permit_store_access);
        if let Some(control) = commander_control_from_gui_message(&msg) {
            let error_prefix = control.error_prefix();
            let client_ref = control.client_ref().map(str::to_owned);
            match self.dispatch_commander_control(control).await {
                Ok(Some(message)) => {
                    if let Some(frame) = encode_frame(&message)
                        && let Some(client) = self.gui_clients.get_mut(&client_id)
                    {
                        queue_frame(client, &frame);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    if let Some(frame) = encode_frame(&DaemonMessage::Error {
                        message: format!("{error_prefix}: {error}"),
                        client_ref,
                    }) && let Some(client) = self.gui_clients.get_mut(&client_id)
                    {
                        queue_frame(client, &frame);
                    }
                }
            }
            return;
        }

        match msg {
            ClientMessage::LaunchVerifier { dispatch_id } => {
                use super::jobs::{Criticality, JobSpec, Lane, Submitted};
                let root = self.app.cas_dir().to_path_buf();
                let session = self.session_name.clone();
                let dispatch = dispatch_id.clone();
                // Claim and authority checks stay exact, but never inherit the
                // client-input thread's 50 ms pass budget (cas-d0f6).
                let submitted = self.queue_jobs.submit_external(JobSpec {
                    kind: "VerifierLaunch",
                    key: format!("VerifierLaunch:{client_id}:{dispatch_id}"),
                    lane: Lane::External,
                    criticality: Criticality::Critical,
                    generation: 0,
                    budget: VERIFIER_FACTORY_STORE_BUDGET,
                }, move || {
                    let _budget = cas_store::wait_budget::bound_waits_for(VERIFIER_FACTORY_STORE_BUDGET);
                    Box::new((MCP.launch_factory_verifier)(
                        &root, &session, &dispatch,
                    ).map(|_| ()))
                });
                if !matches!(submitted, Submitted::Queued | Submitted::QueuedBehindKey
                    | Submitted::QueuedDroppedOldest { .. } | Submitted::Coalesced { .. }) {
                    self.send_verifier_reply(client_id, dispatch_id,
                        Err(format!("verifier_factory_launch_queue_closed: {submitted:?}")));
                }
            }

            ClientMessage::Reexec { binary, version, nonce } => {
                use std::os::fd::AsRawFd;
                let reply = self.gui_clients.get(&client_id).map(|client| (
                    client.stream.as_raw_fd(), client.write_buf.iter().copied().collect(),
                ));
                if let Err(error) = self.reexec(&binary, &version, reply, &nonce).await {
                    if let Some(frame) = encode_frame(&DaemonMessage::Error {
                        message: format!("{error:#}"), client_ref: Some(nonce),
                    }) && let Some(client) = self.gui_clients.get_mut(&client_id) {
                        queue_frame(client, &frame);
                    }
                }
            }

            ClientMessage::BindingIntakePause { request } => {
                use super::violet_intake::CurrentRuntimeIdentity;
                let nonce = request.nonce;
                let result = (|| {
                    let root = self.app.cas_dir();
                    let identity = super::violet_intake::RuntimeIdentity::current(root, &self.session_name)?;
                    let cloud = crate::cloud::CloudConfig::load_from_cas_dir(root).map_err(|e| e.to_string())?;
                    if cloud.active_team_id().as_deref() != Some(request.scope.team_id.as_str())
                        || crate::cloud::resolve_canonical_id(root).as_deref() != Some(request.scope.canonical_project_id.as_str()) {
                        return Err("pause scope does not match the runtime project/team".into());
                    }
                    self.binding_intake.pause(client_id, request, identity)
                })();
                if let Err(error) = result {
                    self.send_binding_intake_reply(client_id, super::violet_intake::IntakeReply::refused(nonce, error));
                }
            }
            ClientMessage::BindingIntakeStatus { nonce } => {
                let reply = match crate::coordination::binding_intake::IntakeJournal::new(self.app.cas_dir()).read() {
                    Ok(state) if !nonce.is_nil() => super::violet_intake::IntakeReply { nonce, state: Some(state), acknowledgement: None, error: None },
                    Ok(_) => super::violet_intake::IntakeReply::refused(nonce, "missing status nonce"),
                    Err(error) => super::violet_intake::IntakeReply::refused(nonce, error),
                };
                self.send_binding_intake_reply(client_id, reply);
            }
            ClientMessage::OperatorReplyDelivered { .. }
            | ClientMessage::OperatorReplyPersisted { .. }
            | ClientMessage::OperatorNoticePersisted { .. } => {
                // Delivery receipts are emitted by the authenticated hub
                // connector, never by the local GUI client.
            }
            ClientMessage::ConversationHistoryRequest { .. }
            | ClientMessage::WorkEventsRequest { .. }
            | ClientMessage::WorkEventDetailRequest { .. } => {
                // Durable conversation history is a paired Commander surface;
                // the local GUI has no authenticated device scope to attach.
            }
            ClientMessage::Attach { request_scrollback } => {
                let state = self.build_session_state();
                let scrollback = request_scrollback.then(|| self.build_scrollback(&state));
                let welcome = DaemonMessage::Welcome {
                    session_name: self.session_name.clone(),
                    state,
                    scrollback,
                    protocol_version: crate::ui::factory::protocol::PROTOCOL_VERSION,
                    capabilities: crate::ui::factory::protocol::local_gui_capabilities(),
                    pane_bootstrap: Vec::new(),
                    supervisor_commands: self.supervisor_command_entries(),
                };
                if let Some(frame) = encode_frame(&welcome) {
                    if let Some(client) = self.gui_clients.get_mut(&client_id) {
                        queue_frame(client, &frame);
                    }
                }
            }
            ClientMessage::Detach => {
                if let Some(frame) = encode_frame(&DaemonMessage::Detached) {
                    if let Some(client) = self.gui_clients.get_mut(&client_id) {
                        queue_frame(client, &frame);
                    }
                }
                let had_sizes = self
                    .gui_clients
                    .get(&client_id)
                    .is_some_and(|c| !c.pane_sizes.is_empty());
                self.gui_clients.remove(&client_id);
                tracing::info!("GUI client {} detached", client_id);
                if had_sizes {
                    self.reconcile_after_gui_disconnect();
                }
            }
            ClientMessage::Input { pane_id, data } => {
                let actual = self.resolve_pane_name(&pane_id);
                // Unified KeyStream submit API (cas-7f6f). Paste/drop are not
                // delivered on this message path.
                let _ = self
                    .app
                    .mux
                    .deliver_user_input_to(&actual, &data, cas_mux::UserInputKind::KeyStream)
                    .await;
            }
            ClientMessage::InputFocused { data } => {
                let _ = self
                    .app
                    .mux
                    .deliver_user_input(&data, cas_mux::UserInputKind::KeyStream)
                    .await;
            }
            ClientMessage::Focus { pane_id } => {
                let actual = self.resolve_pane_name(&pane_id);
                let _ = self.app.mux.focus(&actual);
            }
            ClientMessage::FocusNext => {
                self.app.mux.focus_next();
            }
            ClientMessage::FocusPrev => {
                self.app.mux.focus_prev();
            }
            ClientMessage::Resize { cols, rows } => {
                tracing::debug!(
                    "GUI client {} reported global resize: {}x{}",
                    client_id,
                    cols,
                    rows
                );
            }
            ClientMessage::ResizePane {
                pane_id,
                cols,
                rows,
            } => {
                let actual = self.resolve_pane_name(&pane_id);

                // Store this client's size for the pane
                if let Some(client) = self.gui_clients.get_mut(&client_id) {
                    client.pane_sizes.insert(actual.clone(), (cols, rows));
                }

                // A viewer's size is a request, not a command (cas-37f8): reply
                // with the authoritative size whenever it differs so the client
                // renders that instead of retrying.
                if let Some(decision) = self.apply_effective_pane_size(&actual)
                    && (decision.cols != cols || decision.rows != rows)
                {
                    let reply = DaemonMessage::PaneSize {
                        pane_id: actual.clone(),
                        cols: decision.cols,
                        rows: decision.rows,
                        authority: decision.authority,
                    };
                    if let Some(frame) = encode_frame(&reply)
                        && let Some(client) = self.gui_clients.get_mut(&client_id)
                    {
                        queue_frame(client, &frame);
                    }
                }
            }
            ClientMessage::SpawnWorkers {
                count,
                names,
                specs,
            } => {
                if names.is_empty() {
                    self.app.spawning_count += count;
                    for i in 0..count {
                        let spec = specs.get(i).cloned().flatten();
                        self.pending_spawns.push_back(PendingSpawn::Anonymous {
                            request_id: None,
                            isolate: false,
                            spec,
                            // cas-6913: task_id pre-assignment is MCP-only for
                            // now — the GUI client protocol has no task_id field.
                            task_id: None,
                        });
                    }
                } else {
                    self.app.spawning_count += names.len();
                    for (i, name) in names.into_iter().enumerate() {
                        let spec = specs.get(i).cloned().flatten();
                        self.pending_spawns.push_back(PendingSpawn::Named {
                            request_id: None,
                            name,
                            isolate: false,
                            spec,
                            task_id: None,
                        });
                    }
                }
            }
            ClientMessage::ShutdownWorkers { count, names } => {
                self.pending_spawns.push_back(PendingSpawn::Shutdown {
                    request_id: None,
                    count: Some(count),
                    names,
                    force: false,
                    expected_generation: None,
                });
            }
            ClientMessage::Inject {
                pane_id,
                prompt,
                urgent,
            } => {
                let actual = self.resolve_pane_name(&pane_id);
                if urgent {
                    // Urgent: interrupt-and-redirect by name via the PTY,
                    // bypassing the inbox even in teams mode (cas-c931).
                    // cas-ab80: frame Codex payloads with the same sender
                    // contract as normal delivery (director is the inject source).
                    let harness = self.app.harness_for(&actual);
                    let payload = super::delivery::prepare_pty_machine_delivery(
                        self.app.cas_dir(),
                        &actual,
                        harness,
                        super::teams::DIRECTOR_AGENT_NAME,
                        &prompt,
                        None,
                    );
                    let settle = self.urgent_settle_duration(&actual);
                    // cas-786a6: a command; the payload follows the settle on
                    // a later pass and its outcome is logged there.
                    self.begin_operator_urgent_inject(&actual, &payload, settle)
                        .await;
                } else {
                    // Recipient-aware routing (cas-b68a): inject reaches a Codex pane
                    // via PTY even when the supervisor runs Claude teams.
                    // color=Some(DIRECTOR_AGENT_COLOR): D-4 (cas-405f) — match the
                    // director's config.json color so the inbox bubble isn't misattributed.
                    let _ = self
                        .deliver_to_worker(
                            &actual,
                            super::teams::DIRECTOR_AGENT_NAME,
                            &prompt,
                            None,
                            Some(super::teams::DIRECTOR_AGENT_COLOR),
                            None,
                            None,
                            None,
                        )
                        .await;
                }
            }
            ClientMessage::InterruptPane { .. } | ClientMessage::SendMessage { .. }
            | ClientMessage::SupervisorCommand { .. } | ClientMessage::SupervisorCommandStatus { .. }
            | ClientMessage::SupervisorCommandStep { .. } | ClientMessage::SupervisorCommandCancel { .. } => {
                unreachable!("Commander controls return through the shared dispatcher")
            }
            ClientMessage::RequestPaneKeyframe { .. } | ClientMessage::ScrollbackRequest { .. } => {
                if let Some(frame) = encode_frame(&DaemonMessage::Error {
                    message: "pane keyframes and paged scrollback require the WebSocket transport"
                        .to_string(),
                    client_ref: None,
                }) && let Some(client) = self.gui_clients.get_mut(&client_id)
                {
                    queue_frame(client, &frame);
                }
            }
            ClientMessage::GetState => {
                let state = self.build_session_state();
                let msg = DaemonMessage::StateUpdate { state };
                if let Some(frame) = encode_frame(&msg) {
                    if let Some(client) = self.gui_clients.get_mut(&client_id) {
                        queue_frame(client, &frame);
                    }
                }
            }
            ClientMessage::Ping => {
                if let Some(frame) = encode_frame(&DaemonMessage::Pong) {
                    if let Some(client) = self.gui_clients.get_mut(&client_id) {
                        queue_frame(client, &frame);
                    }
                }
            }
            ClientMessage::Interrupt => {
                let _ = self.app.mux.interrupt_focused().await;
            }
            ClientMessage::SpawnShell { name, shell } => {
                self.pending_spawns
                    .push_back(PendingSpawn::Shell { name, shell });
            }
            ClientMessage::KillShell { name } => {
                self.pending_spawns
                    .push_back(PendingSpawn::KillShell { name });
            }
        }
    }

    /// Build a SessionState snapshot from current daemon state.
    pub(super) fn build_session_state(&self) -> SessionState {
        let focused = self.app.mux.focused().map(|p| p.id().to_string());
        let mut panes = Vec::new();

        // Add supervisor
        let sup_name = self.app.supervisor_name().to_string();
        let sup_exited = self.app.mux.get(&sup_name).is_some_and(|p| p.has_exited());
        let (input_bytes_received, input_bytes_written) = self.app.mux.get(&sup_name)
            .map(|pane| pane.input_byte_counts()).unwrap_or_default();
        panes.push(PaneInfo {
            id: sup_name.clone(),
            kind: PaneKind::Supervisor,
            focused: focused.as_deref() == Some(&sup_name),
            title: sup_name.clone(),
            exited: sup_exited,
            input_bytes_received,
            input_bytes_written,
        });

        // Add workers
        for name in self.app.worker_names() {
            let exited = self.app.mux.get(name).is_some_and(|p| p.has_exited());
            let (input_bytes_received, input_bytes_written) = self.app.mux.get(name)
                .map(|pane| pane.input_byte_counts()).unwrap_or_default();
            panes.push(PaneInfo {
                id: name.clone(),
                kind: PaneKind::Worker,
                focused: focused.as_deref() == Some(name.as_str()),
                title: name.clone(),
                exited,
                input_bytes_received,
                input_bytes_written,
            });
        }

        SessionState {
            focused_pane: focused,
            panes,
            epic_id: self.app.epic_state().epic_id().map(|s| s.to_string()),
            epic_title: self.app.epic_state().epic_title().map(|s| s.to_string()),
            cols: self.cols,
            rows: self.rows,
        }
    }

    /// Build bounded replay buffers for panes that still belong to this session.
    ///
    /// `pane_buffers` can retain output for departed panes until cleanup catches
    /// up. Never serialize those stale buffers into every new client attach.
    pub(super) fn build_scrollback(
        &self,
        state: &SessionState,
    ) -> std::collections::HashMap<String, Vec<Vec<u8>>> {
        let mut scrollback = std::collections::HashMap::new();
        for pane in &state.panes {
            if let Some(buffer) = self.pane_buffers.get(&pane.id) {
                let bytes = buffer.as_bytes();
                if !bytes.is_empty() {
                    scrollback.insert(pane.id.clone(), vec![bytes]);
                }
            }
        }
        scrollback
    }

    /// Resolve "supervisor" to the actual pane name.
    pub(super) fn resolve_pane_name(&self, name: &str) -> String {
        if name == "supervisor" {
            self.app.supervisor_name().to_string()
        } else {
            name.to_string()
        }
    }

    /// Broadcast a DaemonMessage to all connected GUI and WebSocket clients.
    pub(super) fn broadcast_daemon_message(&mut self, msg: &DaemonMessage) {
        if !self.gui_clients.is_empty() {
            if let Some(frame) = encode_frame(msg) {
                for client in self.gui_clients.values_mut() {
                    queue_frame(client, &frame);
                }
            }
        }
        if !self.ws_clients.is_empty() {
            self.ws_broadcast(msg);
        }
    }

    /// Broadcast a DaemonMessage to all connected GUI clients only.
    #[allow(dead_code)]
    fn gui_broadcast(&mut self, msg: &DaemonMessage) {
        if let Some(frame) = encode_frame(msg) {
            for client in self.gui_clients.values_mut() {
                queue_frame(client, &frame);
            }
        }
    }

    /// Recalculate effective pane sizes after a GUI client disconnects.
    /// The disconnected client may have been the smallest, so panes can expand.
    fn reconcile_after_gui_disconnect(&mut self) {
        // Collect all pane IDs that any remaining GUI or WS client has sizes for
        let mut pane_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        for client in self.gui_clients.values() {
            pane_ids.extend(client.pane_sizes.keys().cloned());
        }
        for client in self.ws_clients.values() {
            pane_ids.extend(client.pane_sizes.keys().cloned());
        }
        // Also include panes with a dashboard slot or web sizes
        pane_ids.extend(self.dashboard_pane_ids());
        pane_ids.extend(self.web_pane_sizes.keys().cloned());

        for pane_id in pane_ids {
            self.apply_effective_pane_size(&pane_id);
        }
    }

    /// The size the operator's local dashboard has allocated to this pane, or
    /// `None` when no local dashboard is attached (headless / remote-only).
    ///
    /// The allocation is read from the app's live layout on every call. It
    /// used to come from a snapshot refreshed only on terminal resizes, which
    /// went stale when workers spawned, the sidecar toggled or the split
    /// changed; the next viewer attach then re-applied the old width
    /// (cas-06a2). The live full-mode client check is what makes a
    /// remote-only session fall back to viewer-driven geometry (cas-37f8).
    pub(super) fn local_dashboard_pane_size(&self, pane_id: &str) -> Option<(u16, u16)> {
        let dashboard_attached = self
            .clients
            .values()
            .any(|client| client.view_mode == ClientViewMode::Full);
        if !dashboard_attached {
            return None;
        }
        self.app.dashboard_pane_size(pane_id)
    }

    /// Every pane that has a slot in the dashboard layout right now.
    pub(super) fn dashboard_pane_ids(&self) -> Vec<String> {
        self.app
            .dashboard_pane_allocation()
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }

    /// Calculate and apply the effective size for a pane across all client types
    /// (TUI, GUI, WebSocket/hub, relay web).
    ///
    /// While the operator's local dashboard is attached it owns the geometry:
    /// remote viewers render the authoritative size on their side and can never
    /// shrink the PTY (cas-37f8). With no dashboard attached, the smallest
    /// viewer wins so every viewer can display the content without clipping.
    pub(super) fn apply_effective_pane_size(&mut self, pane_id: &str) -> Option<PaneSizeDecision> {
        let mut viewers: Vec<(u16, u16)> = Vec::new();
        for client in self.gui_clients.values() {
            if let Some(&size) = client.pane_sizes.get(pane_id) {
                viewers.push(size);
            }
        }
        for client in self.ws_clients.values() {
            if let Some(&size) = client.pane_sizes.get(pane_id) {
                viewers.push(size);
            }
        }
        if let Some(&size) = self.web_pane_sizes.get(pane_id) {
            viewers.push(size);
        }

        let decision = decide_pane_size(self.local_dashboard_pane_size(pane_id), viewers)?;

        if decision.refused_viewer_shrink {
            tracing::info!(
                pane = pane_id,
                cols = decision.cols,
                rows = decision.rows,
                "refused a viewer's request to shrink pane below the local dashboard size"
            );
        }

        if let Some(pane) = self.app.mux.get_mut(pane_id) {
            if pane.cols() != decision.cols || pane.rows() != decision.rows {
                let _ = pane.resize(decision.rows, decision.cols);
                tracing::info!(
                    "Pane '{}' resized to {}x{} ({:?} authority)",
                    pane_id,
                    decision.cols,
                    decision.rows,
                    decision.authority,
                );
            }
        }

        Some(decision)
    }

    /// After a TUI layout resize, re-apply effective sizes for panes that also
    /// have GUI, WebSocket or web viewers, so their PTY matches the decision
    /// across every viewer.
    pub(super) fn reconcile_viewer_constrained_panes(&mut self) {
        // Re-apply effective sizes for any panes that have GUI or web constraints
        for pane_id in self.dashboard_pane_ids() {
            let has_gui = self
                .gui_clients
                .values()
                .any(|c| c.pane_sizes.contains_key(&pane_id));
            let has_ws = self
                .ws_clients
                .values()
                .any(|c| c.pane_sizes.contains_key(&pane_id));
            let has_web = self.web_pane_sizes.contains_key(&pane_id);
            if has_gui || has_ws || has_web {
                self.apply_effective_pane_size(&pane_id);
            }
        }
    }
}

#[cfg(test)]
mod verifier_tests {
    use super::*;

    #[tokio::test]
    async fn verifier_store_lookup_runs_outside_client_input_cas_d0f6() {
        use super::super::lifecycle::{DaemonLifecycleHost, DaemonLifecycleTestHooks};
        use crate::ui::factory::daemon::mcp_hooks::VERIFIER_FACTORY_STORE_BUDGET;
        assert!(VERIFIER_FACTORY_STORE_BUDGET < DaemonLifecycleHost::VERIFIER_FACTORY_REQUEST_TIMEOUT);
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let mut daemon = super::super::provisioning_tests::daemon(&root);
        daemon.queue_jobs = super::super::prompt_queue_jobs::QueueJobs::start(
            root.clone(), daemon.app.project_scope(),
        );
        let (stream, _peer) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        daemon.gui_clients.insert(7, GuiConnection {
            stream: tokio::io::unix::AsyncFd::with_interest(stream, tokio::io::Interest::READABLE).unwrap(),
            read_buf: Vec::new(), write_buf: VecDeque::new(), pane_sizes: HashMap::new(),
        });
        use cas_store::{AgentStore, TaskStore};
        let mut owner = cas_types::Agent::new_with_role(
            "owner-d0f6".into(), "owner".into(), cas_types::AgentRole::Supervisor,
        );
        owner.factory_session = Some("different-session".into());
        crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
        let task = cas_types::Task::new("cas-d0f6-review".into(), "Review".into());
        crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root, &task.id, &owner.id, &owner.id,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(5), false,
        ).unwrap();
        let shared = cas_store::shared_db::shared_connection(&root.join("cas.db")).unwrap();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let _guard = shared.lock().unwrap();
            held_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        held_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        {
            let _budget = cas_store::wait_budget::bound_waits_for(Duration::ZERO);
            daemon.handle_gui_message(7, ClientMessage::LaunchVerifier {
                dispatch_id: dispatch.id.clone(),
            }).await;
        }
        // Release even on the red path, so an assertion never strands the lane.
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        // No reply is sent before the real store lookup has finished off-loop.
        assert!(daemon.gui_clients[&7].write_buf.is_empty());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                daemon.process_gui_client_input().await;
                if !daemon.gui_clients[&7].write_buf.is_empty() { break; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        let bytes: Vec<_> = daemon.gui_clients.get_mut(&7).unwrap().write_buf.drain(..).collect();
        let reply: DaemonMessage = serde_json::from_slice(&bytes[FRAME_HEADER_SIZE..]).unwrap();
        assert!(matches!(reply, DaemonMessage::Error { client_ref: Some(id), message }
            if id == dispatch.id && message.starts_with("verifier_factory_scope:")));
    }
}
