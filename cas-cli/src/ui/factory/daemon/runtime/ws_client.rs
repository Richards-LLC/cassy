use crate::ui::factory::daemon::imports::*;
use crate::ui::factory::protocol::{ClientMessage, DaemonMessage, PaneBootstrap};
use futures_util::{FutureExt, SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message as WsMessage;

const COMMANDER_WELCOME_WARN_BYTES: usize = 2 * 1024 * 1024;
const COMMANDER_KEYFRAME_WARN_BYTES: usize = 128 * 1024;
const COMMANDER_KEYFRAME_BUDGET_BYTES: usize = 256 * 1024;
const COMMANDER_KEYFRAME_HARD_BYTES: usize = 1024 * 1024;
const COMMANDER_SCROLLBACK_PAGE_HARD_BYTES: usize = 256 * 1024;
const COMMANDER_SCROLLBACK_MAX_ROWS: u16 = 200;

pub(super) fn commander_epoch() -> u64 {
    static EPOCH: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            // Keep the wire value within JavaScript's exact integer range.
            // Milliseconds still make daemon generations distinct in practice;
            // epoch/sequence resume semantics remain Phase C.
            .as_millis() as u64
    })
}

/// Encode a DaemonMessage as a WebSocket Binary frame (raw JSON, no length prefix).
/// Messages that only move terminal bytes, focus or geometry. They run in the
/// daemon loop's store-free input region (GH #1165); every other client
/// message is an operator command allowed to touch the store.
pub(super) fn is_terminal_io(msg: &ClientMessage) -> bool {
    matches!(
        msg,
        ClientMessage::Attach { .. }
            | ClientMessage::Detach
            | ClientMessage::RequestPaneKeyframe { .. }
            | ClientMessage::ScrollbackRequest { .. }
            | ClientMessage::Input { .. }
            | ClientMessage::InputFocused { .. }
            | ClientMessage::Focus { .. }
            | ClientMessage::FocusNext
            | ClientMessage::FocusPrev
            | ClientMessage::Resize { .. }
            | ClientMessage::ResizePane { .. }
            | ClientMessage::GetState
            | ClientMessage::Ping
    )
}

pub(super) fn ws_encode(msg: &DaemonMessage) -> Option<WsMessage> {
    let bytes = serde_json::to_vec(msg).ok()?;
    if matches!(msg, DaemonMessage::Welcome { .. }) && bytes.len() > COMMANDER_WELCOME_WARN_BYTES {
        tracing::warn!(
            bytes = bytes.len(),
            expected_max_bytes = COMMANDER_WELCOME_WARN_BYTES,
            "Commander Welcome exceeded the expected bounded replay envelope"
        );
    }
    if matches!(msg, DaemonMessage::PaneKeyframe { .. }) {
        if bytes.len() > COMMANDER_KEYFRAME_HARD_BYTES {
            tracing::error!(
                bytes = bytes.len(),
                hard_max_bytes = COMMANDER_KEYFRAME_HARD_BYTES,
                "refusing oversized Commander pane keyframe"
            );
            return None;
        }
        if bytes.len() > COMMANDER_KEYFRAME_WARN_BYTES {
            tracing::warn!(
                bytes = bytes.len(),
                warning_bytes = COMMANDER_KEYFRAME_WARN_BYTES,
                budget_bytes = COMMANDER_KEYFRAME_BUDGET_BYTES,
                hard_max_bytes = COMMANDER_KEYFRAME_HARD_BYTES,
                "Commander pane keyframe exceeded its warning budget"
            );
        }
    }
    if matches!(msg, DaemonMessage::ScrollbackPage { .. })
        && bytes.len() > COMMANDER_SCROLLBACK_PAGE_HARD_BYTES
    {
        tracing::error!(
            bytes = bytes.len(),
            hard_max_bytes = COMMANDER_SCROLLBACK_PAGE_HARD_BYTES,
            "refusing oversized Commander scrollback page"
        );
        return None;
    }
    Some(WsMessage::Binary(bytes))
}

/// WebSocket transport adapter for the shared Commander control dispatcher.
pub(super) fn commander_control_from_ws_message(
    message: &ClientMessage,
    relay_trusted: bool,
) -> Option<super::delivery::CommanderControl> {
    super::delivery::commander_control_from_message(message, relay_trusted)
}

impl FactoryDaemon {
    fn commander_pane_bootstrap(
        &self,
        state: &crate::ui::factory::SessionState,
    ) -> Vec<PaneBootstrap> {
        let epoch = commander_epoch();
        state
            .panes
            .iter()
            .filter_map(|metadata| {
                let pane = self.app.mux.get(&metadata.id)?;
                let (rows, cols) = pane.size();
                Some(PaneBootstrap {
                    pane_id: metadata.id.clone(),
                    epoch,
                    cols,
                    rows,
                    scrollback_start_row: 0,
                    scrollback_end_row: pane.scrollback_lines(),
                })
            })
            .collect()
    }

    /// Accept new WebSocket client connections (non-blocking).
    pub(super) async fn accept_ws_clients(&mut self) -> bool {
        let listener = match self.ws_listener {
            Some(ref listener) => listener,
            None => return false,
        };

        let mut any_new = false;
        // Non-blocking: poll accept once per tick using now_or_never
        while let Some(Ok((tcp_stream, addr))) = listener.accept().now_or_never() {
            tracing::info!("WS TCP connection from {}", addr);

            let (ws_stream, relay_trusted) = match crate::ui::factory::relay_token::accept(tcp_stream, self.relay_token.as_deref()).await {
                Ok(client) => client,
                Err(e) => {
                    tracing::warn!("WS handshake failed from {}: {}", addr, e);
                    continue;
                }
            };

            if relay_trusted {
                tracing::info!("WS client from {} presented the Commander relay token", addr);
            }
            let client_id = self.next_ws_client_id;
            self.next_ws_client_id += 1;

            let (mut sink, stream) = futures_util::StreamExt::split(ws_stream);

            // Build and send Welcome message
            let state = self.build_session_state();
            let pane_bootstrap = self.commander_pane_bootstrap(&state);
            let scrollback = self.build_scrollback(&state);
            let welcome = DaemonMessage::Welcome {
                session_name: self.session_name.clone(),
                state,
                scrollback: Some(scrollback),
                protocol_version: crate::ui::factory::protocol::PROTOCOL_VERSION,
                capabilities: crate::ui::factory::protocol::daemon_capabilities(),
                pane_bootstrap,
                supervisor_commands: self.supervisor_command_entries(),
            };

            if let Some(frame) = ws_encode(&welcome) {
                if let Err(e) = sink.send(frame).await {
                    tracing::warn!("WS client {} welcome send failed: {}", client_id, e);
                    continue;
                }
            }

            tracing::info!("WS client {} connected", client_id);
            self.ws_clients.insert(
                client_id,
                WsConnection {
                    sink,
                    stream: stream.peekable(),
                    pane_sizes: HashMap::new(),
                    relay_trusted,
                },
            );
            self.queue_jobs.operator_reply_retries.clear();
            any_new = true;
        }
        any_new
    }

    /// Process input from all WebSocket clients, returning whether any activity occurred.
    pub(super) async fn process_ws_client_input(&mut self) -> bool {
        let client_ids: Vec<usize> = self.ws_clients.keys().copied().collect();
        let mut disconnected = Vec::new();
        let mut messages: Vec<(usize, ClientMessage)> = Vec::new();

        for client_id in client_ids {
            if let Some(client) = self.ws_clients.get_mut(&client_id) {
                // Try to receive messages without blocking (poll once)
                loop {
                    match futures_util::StreamExt::next(&mut client.stream).now_or_never() {
                        Some(Some(Ok(msg))) => match msg {
                            WsMessage::Binary(data) => {
                                match serde_json::from_slice::<ClientMessage>(&data) {
                                    Ok(client_msg) => messages.push((client_id, client_msg)),
                                    Err(e) => {
                                        tracing::warn!(
                                            "WS client {} sent invalid message: {}",
                                            client_id,
                                            e
                                        );
                                    }
                                }
                            }
                            WsMessage::Text(text) => {
                                match serde_json::from_str::<ClientMessage>(&text) {
                                    Ok(client_msg) => messages.push((client_id, client_msg)),
                                    Err(e) => {
                                        tracing::warn!(
                                            "WS client {} sent invalid text message: {}",
                                            client_id,
                                            e
                                        );
                                    }
                                }
                            }
                            WsMessage::Close(_) => {
                                disconnected.push(client_id);
                                break;
                            }
                            WsMessage::Ping(_) | WsMessage::Pong(_) => {
                                // tungstenite handles ping/pong automatically
                            }
                            _ => {}
                        },
                        Some(Some(Err(_))) => {
                            disconnected.push(client_id);
                            break;
                        }
                        Some(None) => {
                            // Stream ended
                            disconnected.push(client_id);
                            break;
                        }
                        None => {
                            // No message ready (would block)
                            break;
                        }
                    }
                }
            }
        }

        for id in &disconnected {
            let had_sizes = self
                .ws_clients
                .get(id)
                .is_some_and(|c| !c.pane_sizes.is_empty());
            self.ws_clients.remove(id);
            tracing::info!("WS client {} disconnected", id);
            if had_sizes {
                self.reconcile_after_ws_disconnect();
            }
        }

        // cas-bcf50: sends that lost the store on an earlier pass go first,
        // so a client's sends stay in order. A gone client's waiting sends go
        // with it, like its other unanswered frames.
        let clients = &self.ws_clients;
        self.deferred_commander_sends.retain(|(client, _)| clients.contains_key(client));
        if !self.deferred_commander_sends.is_empty() {
            let _operator_command = cas_store::wait_budget::permit_store_access();
            for (client_id, message) in self.retry_deferred_commander_sends().await {
                if let Some(frame) = ws_encode(&message)
                    && let Some(client) = self.ws_clients.get_mut(&client_id)
                {
                    let _ = client.sink.feed(frame).now_or_never();
                }
            }
        }

        let had_activity = !messages.is_empty();
        for (client_id, msg) in messages {
            self.handle_ws_message(client_id, msg).await;
        }
        had_activity
    }

    /// Flush pending output to all WebSocket clients.
    pub(super) async fn flush_ws_client_output(&mut self) {
        let mut disconnected = Vec::new();

        let client_ids: Vec<usize> = self.ws_clients.keys().copied().collect();
        for client_id in client_ids {
            if let Some(client) = self.ws_clients.get_mut(&client_id) {
                if let Err(_) = client.sink.flush().await {
                    disconnected.push(client_id);
                }
            }
        }

        for id in disconnected {
            let had_sizes = self
                .ws_clients
                .get(&id)
                .is_some_and(|c| !c.pane_sizes.is_empty());
            self.ws_clients.remove(&id);
            tracing::info!("WS client {} disconnected (write error)", id);
            if had_sizes {
                self.reconcile_after_ws_disconnect();
            }
        }
    }

    /// Answer a work-events request from the blocking job lane (cas-8f88).
    fn submit_work_events(
        &mut self,
        client_id: usize,
        request_id: String,
        request: super::work_events::WorkEventRequest,
    ) {
        let refused = self.work_events.submit(
            &mut self.queue_jobs,
            client_id,
            request_id,
            request,
            self.app.cas_dir().to_path_buf(),
            self.app.project_path().to_path_buf(),
            self.session_name.clone(),
        );
        if let Some(reply) = refused {
            self.send_work_event_reply(reply);
        }
    }

    fn send_work_event_reply(&mut self, reply: super::work_events::WorkEventReply) {
        if let Some(frame) = ws_encode(&reply.message)
            && let Some(client) = self.ws_clients.get_mut(&reply.client_id)
        {
            let _ = client.sink.feed(frame).now_or_never();
        }
    }

    /// One loop pass for WebSocket clients: hand finished work-event answers
    /// to their clients, then flush buffered frames.
    ///
    /// cas-e1d3: answers are collected on every pass, connected or not. An
    /// answer whose client has gone is dropped rather than held until some
    /// client reconnects; a reconnecting client asks again. Nothing waits.
    pub(super) async fn serve_ws_clients(&mut self) {
        self.deliver_work_events();
        if !self.ws_clients.is_empty() {
            self.flush_ws_client_output().await;
        }
    }

    /// Probe the stream for clients that follow it, and hand finished
    /// work-event answers and change notices to their clients (cas-ff22).
    pub(super) fn deliver_work_events(&mut self) {
        let now = std::time::Instant::now();
        let clients = &self.ws_clients;
        if self.work_events.probe_due(now, |client| clients.contains_key(&client)) {
            self.work_events.start_probe(
                &mut self.queue_jobs,
                now,
                self.app.cas_dir().to_path_buf(),
                self.app.project_path().to_path_buf(),
                self.session_name.clone(),
            );
        }
        for reply in self.work_events.take(&mut self.queue_jobs) {
            self.send_work_event_reply(reply);
        }
    }

    /// Broadcast a DaemonMessage to all connected WebSocket clients.
    pub(super) fn ws_broadcast(&mut self, msg: &DaemonMessage) {
        if let Some(frame) = ws_encode(msg) {
            for client in self.ws_clients.values_mut() {
                // feed() buffers without flushing — flush happens in flush_ws_client_output()
                let _ = client.sink.feed(frame.clone()).now_or_never();
            }
        }
    }

    /// Handle a single ClientMessage from a WebSocket client.
    /// Reuses handle_gui_message logic but routes responses to the WS client.
    pub(super) async fn handle_ws_message(&mut self, client_id: usize, msg: ClientMessage) {
        // GH #1165: operator commands (replies, history, spawn, inject) may
        // touch the store under the pass wait budget; terminal IO may not.
        let _operator_command =
            (!is_terminal_io(&msg)).then(cas_store::wait_budget::permit_store_access);
        let relay_trusted = self
            .ws_clients
            .get(&client_id)
            .is_some_and(|client| client.relay_trusted);
        if let Some(control) = commander_control_from_ws_message(&msg, relay_trusted) {
            if let Some(message) = self.commander_control_for_client(client_id, control).await
                && let Some(frame) = ws_encode(&message)
                && let Some(client) = self.ws_clients.get_mut(&client_id)
            {
                let _ = client.sink.feed(frame).now_or_never();
            }
            return;
        }

        match msg {
            ClientMessage::LaunchVerifier { dispatch_id } => {
                if let Some(frame) = ws_encode(&DaemonMessage::Error {
                    message: "Verifier launch requires the local factory socket".into(), client_ref: Some(dispatch_id),
                }) && let Some(client) = self.ws_clients.get_mut(&client_id) {
                    let _ = client.sink.feed(frame).now_or_never();
                }
            }

            ClientMessage::Reexec { nonce, .. } => {
                if let Some(frame) = ws_encode(&DaemonMessage::Error {
                    message: "Daemon reexec requires the local factory socket".into(), client_ref: Some(nonce),
                }) && let Some(client) = self.ws_clients.get_mut(&client_id) {
                    let _ = client.sink.feed(frame).now_or_never();
                }
            }

            ClientMessage::BindingIntakePause { request: super::violet_intake::PauseRequest { nonce, .. } }
            | ClientMessage::BindingIntakeStatus { nonce } => {
                let reply = super::violet_intake::IntakeReply::refused(nonce, "binding intake control requires the local Unix GUI socket; WS/relay refused");
                if let Some(frame) = ws_encode(&DaemonMessage::BindingIntake { reply })
                    && let Some(client) = self.ws_clients.get_mut(&client_id) {
                    let _ = client.sink.feed(frame).now_or_never();
                }
            }
            ClientMessage::OperatorNoticePersisted { notification_id, device_id } => {
                if let Err(error) = self.persist_operator_notice_receipt(notification_id, &device_id) {
                    tracing::warn!(notification_id, %error, "ignored invalid Commander notice-persisted receipt");
                }
            }
            ClientMessage::OperatorReplyPersisted { notification_id, device_id } => {
                let result = self.persist_operator_reply_receipt(notification_id, &device_id);
                if let Err(error) = result {
                    tracing::warn!(notification_id, %error, "ignored invalid Commander device-persisted receipt");
                }
            }
            ClientMessage::OperatorReplyDelivered {
                notification_id,
                device_id,
            } => {
                if let Err(error) = self.acknowledge_operator_reply(notification_id, &device_id) {
                    tracing::warn!(
                        notification_id,
                        device_id,
                        %error,
                        "ignored invalid Commander operator-reply receipt"
                    );
                }
            }
            ClientMessage::ConversationHistoryRequest {
                request_id,
                before,
                limit,
                device_id,
            } => {
                match self.conversation_history_page(request_id.clone(), &device_id, before, limit)
                {
                    Ok(message) => {
                        if let Some(frame) = ws_encode(&message)
                            && let Some(client) = self.ws_clients.get_mut(&client_id)
                        {
                            let _ = client.sink.feed(frame).now_or_never();
                        }
                    }
                    Err(error) => {
                        if let Some(frame) = ws_encode(&DaemonMessage::Error {
                            message: format!("conversation history failed: {error}"),
                            client_ref: Some(request_id),
                        }) && let Some(client) = self.ws_clients.get_mut(&client_id)
                        {
                            let _ = client.sink.feed(frame).now_or_never();
                        }
                    }
                }
            }
            ClientMessage::WorkEventsRequest { request_id, before, limit, agent } => {
                self.submit_work_events(client_id, request_id, super::work_events::WorkEventRequest::Page { before, limit, agent });
            }
            ClientMessage::WorkEventDetailRequest { request_id, event_id } => {
                self.submit_work_events(client_id, request_id, super::work_events::WorkEventRequest::Detail { event_id });
            }
            ClientMessage::Attach { request_scrollback } => {
                let state = self.build_session_state();
                let pane_bootstrap = self.commander_pane_bootstrap(&state);
                let scrollback = request_scrollback.then(|| self.build_scrollback(&state));
                let welcome = DaemonMessage::Welcome {
                    session_name: self.session_name.clone(),
                    state,
                    scrollback,
                    protocol_version: crate::ui::factory::protocol::PROTOCOL_VERSION,
                    capabilities: crate::ui::factory::protocol::daemon_capabilities(),
                    pane_bootstrap,
                    supervisor_commands: self.supervisor_command_entries(),
                };
                if let Some(frame) = ws_encode(&welcome) {
                    if let Some(client) = self.ws_clients.get_mut(&client_id) {
                        let _ = client.sink.feed(frame).now_or_never();
                    }
                }
            }
            ClientMessage::RequestPaneKeyframe { pane_id } => {
                let actual = self.resolve_pane_name(&pane_id);
                self.terminal_exchange.request(client_id, actual);
            }
            ClientMessage::ScrollbackRequest {
                pane_id,
                generation,
                start_row,
                count,
            } => {
                let actual = self.resolve_pane_name(&pane_id);
                if generation != commander_epoch() {
                    if let Some(frame) = ws_encode(&DaemonMessage::Error {
                        message: format!("scrollback generation expired for pane '{actual}'"),
                        client_ref: None,
                    }) && let Some(client) = self.ws_clients.get_mut(&client_id)
                    {
                        let _ = client.sink.feed(frame).now_or_never();
                    }
                    return;
                }
                let requested = count.min(COMMANDER_SCROLLBACK_MAX_ROWS);
                let mut rows = self
                    .app
                    .mux
                    .get(&actual)
                    .map(|pane| pane.scrollback_page(start_row, requested))
                    .unwrap_or_default();
                let mut page = DaemonMessage::ScrollbackPage {
                    pane_id: actual,
                    generation,
                    start_row,
                    next_row: rows.last().map(|row| row.screen_row.saturating_add(1)),
                    rows: Vec::new(),
                };
                loop {
                    if let DaemonMessage::ScrollbackPage {
                        rows: page_rows,
                        next_row,
                        ..
                    } = &mut page
                    {
                        *page_rows = rows.clone();
                        *next_row = rows.last().map(|row| row.screen_row.saturating_add(1));
                    }
                    if serde_json::to_vec(&page)
                        .is_ok_and(|bytes| bytes.len() <= COMMANDER_SCROLLBACK_PAGE_HARD_BYTES)
                        || rows.is_empty()
                    {
                        break;
                    }
                    rows.pop();
                }
                if let Some(frame) = ws_encode(&page)
                    && let Some(client) = self.ws_clients.get_mut(&client_id)
                {
                    let _ = client.sink.feed(frame).now_or_never();
                }
            }
            ClientMessage::Detach => {
                if let Some(frame) = ws_encode(&DaemonMessage::Detached) {
                    if let Some(client) = self.ws_clients.get_mut(&client_id) {
                        let _ = client.sink.send(frame).await;
                    }
                }
                let had_sizes = self
                    .ws_clients
                    .get(&client_id)
                    .is_some_and(|c| !c.pane_sizes.is_empty());
                self.ws_clients.remove(&client_id);
                tracing::info!("WS client {} detached", client_id);
                if had_sizes {
                    self.reconcile_after_ws_disconnect();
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
                    "WS client {} reported global resize: {}x{}",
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
                if let Some(client) = self.ws_clients.get_mut(&client_id) {
                    client.pane_sizes.insert(actual.clone(), (cols, rows));
                }
                // The size a viewer asks for is a request, not a command: while
                // the operator's dashboard is attached it owns the geometry.
                // Tell the viewer the authoritative size so it renders that
                // instead of retrying the resize (cas-37f8).
                if let Some(decision) = self.apply_effective_pane_size(&actual)
                    && (decision.cols != cols || decision.rows != rows)
                {
                    let reply = DaemonMessage::PaneSize {
                        pane_id: actual.clone(),
                        cols: decision.cols,
                        rows: decision.rows,
                        authority: decision.authority,
                    };
                    if let Some(frame) = ws_encode(&reply)
                        && let Some(client) = self.ws_clients.get_mut(&client_id)
                    {
                        let _ = client.sink.feed(frame).now_or_never();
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
                            // now — the WS client protocol has no task_id field.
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
            ClientMessage::GetState => {
                let state = self.build_session_state();
                let msg = DaemonMessage::StateUpdate { state };
                if let Some(frame) = ws_encode(&msg) {
                    if let Some(client) = self.ws_clients.get_mut(&client_id) {
                        let _ = client.sink.feed(frame).now_or_never();
                    }
                }
            }
            ClientMessage::Ping => {
                if let Some(frame) = ws_encode(&DaemonMessage::Pong) {
                    if let Some(client) = self.ws_clients.get_mut(&client_id) {
                        let _ = client.sink.feed(frame).now_or_never();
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

    /// Recalculate effective pane sizes after a WS client disconnects.
    fn reconcile_after_ws_disconnect(&mut self) {
        let mut pane_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        for client in self.ws_clients.values() {
            pane_ids.extend(client.pane_sizes.keys().cloned());
        }
        for client in self.gui_clients.values() {
            pane_ids.extend(client.pane_sizes.keys().cloned());
        }
        pane_ids.extend(self.dashboard_pane_ids());
        pane_ids.extend(self.web_pane_sizes.keys().cloned());

        for pane_id in pane_ids {
            self.apply_effective_pane_size(&pane_id);
        }
    }
}
