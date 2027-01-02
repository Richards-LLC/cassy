use super::*;
use std::sync::{Arc, Mutex};

/// An ACP server that refuses a second prompt, asks before it writes, ends a
/// refused turn without a word and answers a background task after the turn,
/// as `opencode acp` 2.7.0 did.
const SERVER: &str = r#"
import json, sys, threading, time
def send(**message):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n"); sys.stdout.flush()
def say(text, message):
    send(method="session/update", params={"update": {"sessionUpdate": "agent_message_chunk", "messageId": message, "content": {"text": text}}})
running = None
permission = False
opened = 0
held = None
steering = sys.argv[1:]
injected = []
late_steer = None
def later():
    time.sleep(0.3); say("WOKE", "m2")
def think():
    while running: time.sleep(0.02); send(method="session/update", params={"update": {"sessionUpdate": "agent_thought_chunk", "content": {"text": "x"}}})
for line in sys.stdin:
    m = json.loads(line); method, id = m.get("method"), m.get("id")
    if method == "initialize":
        send(id=id, result={"_meta": {"steering": {"supported": True}}} if steering else {})
    elif method == "session/resume":
        assert m["params"]["sessionId"] == "ses_previous"
        send(id=id, result={})
    elif method == "session/new":
        if held is not None:
            send(id=held, error={"message": "Session already has an active ACP prompt: ses_1"})
            held = None
        opened += 1
        send(id=id, **({"error": {"message": "no room"}} if opened == 2 else {"result": {"sessionId": f"ses_{opened}", "models": {"currentModelId": "gemini-4-neon-high"}}}))
    elif method == "session/set_model":
        assert m["params"]["modelId"] == "gemini-4-neon-low"
        send(id=id, result={})
    elif method == "session/prompt":
        text = m["params"]["prompt"][0]["text"]
        if permission:
            send(id=id, error={"code": -32603, "message": "waiting for a permission or question answer"})
        elif text in ("closed session", "always busy"):
            detail = "session no longer exists" if text == "closed session" else "the running prompt is being cancelled"
            send(id=id, error={"code": -32603, "message": "Internal error", "data": {"message": detail}})
        elif running: send(id=id, error={"message": "Session already has an active ACP prompt: ses_1"}); say("REFUSED SECOND PROMPT", "x")
        elif text == "old question" and m["params"]["sessionId"] == "ses_1": held = id
        elif text == "write":
            running = id
            permission = True
            send(id=0, method="session/request_permission", params={"sessionId": "ses_1", "toolCall": {"name": "write", "rawInput": {"path": "/outside"}},
                "options": [{"optionId": "once", "kind": "allow_once"}, {"optionId": "no", "kind": "reject_once"}]})
        elif text == "background": say("STARTED", "m1"); send(id=id, result={"stopReason": "end_turn"}); threading.Thread(target=later).start()
        elif text == "long": running = id; threading.Thread(target=think).start()
        else:
            if text == "/compact typed": send(method="session/update", params={"update": {"sessionUpdate": "available_commands_update", "availableCommands": [{"name": "compact"}]}})
            say("GOT " + text.replace("\n", "/") + " @" + m["params"]["sessionId"], str(id)); send(id=id, result={"stopReason": "end_turn"})
    elif method == "_session/steering":
        assert steering and running and m["params"]["sessionId"] == "ses_1"
        text = m["params"]["prompt"][0]["text"]
        if steering == ["refuse"]:
            send(id=id, error={"code": -32603, "message": "waiting for a permission or question answer"})
        elif steering == ["late"]:
            late_steer = id
        else:
            injected.append(text)
            send(id=id, result={"outcome": "injected"})
    elif method == "session/cancel": send(id=running, result={"stopReason": "cancelled"}); running = None
    elif method is None:
        allowed = m["result"]["outcome"]["optionId"] == "once"
        if injected: say("NEXT STEP " + ", ".join(injected), "step"); injected.clear()
        send(id=running, result={"stopReason": "end_turn" if allowed else "cancelled"})
        running = None; permission = False
        if late_steer is not None:
            send(id=late_steer, result={"outcome": "promptRequired", "reason": "noRunningTurn"})
            late_steer = None
    elif id is not None: send(id=id, result={})
"#;

#[derive(Clone, Default)]
struct Shown(Arc<Mutex<Vec<u8>>>);

impl Write for Shown {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Shown {
    fn wait_for(&self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let shown = String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned();
            if shown.contains(text) {
                return;
            }
            assert!(Instant::now() < deadline, "no {text:?} in {shown}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// The same keys before and after discovery on both servers. The fake advertises
/// commands only in response to the typed /compact, last in the batch.
#[test]
fn startup_and_discovered_commands_keep_typed_and_pasted_input_separate() {
    use cas_mux::SupervisorCli::{Agy, OpenCode};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    env.set("CAS_ROOT", dir.path());
    env.set("CAS_SESSION_ID", "commands");
    for harness in [Agy, OpenCode] {
        let shown = Shown::default();
        let (events, inbox) = channel();
        let options = HostOptions { harness, model: None, effort: (harness == Agy).then(|| "low".into()), prompt: None,
            command: ["python3", "-c", SERVER].map(String::from).to_vec() };
        let mut host = Host::new(cas_mux::transport::adapter(harness).unwrap(), options, dir.path().into(), Box::new(shown.clone()), events);
        host.open(None).unwrap();
        if harness == Agy { assert_eq!(host.model.as_deref(), Some("gemini-4-neon-low")); }
        for discovered in [false, true] {
            assert_eq!(host.session.offered.is_some(), discovered);
            for line in ["/model", "/models", "/rewind", "/unknown", "/tmp/file", "/compact typed"] {
                for input in [format!("\x1b[200~{line}\x1b[201~\r"), format!("{line}\r")] {
                    let keys = host.composer.feed(input.as_bytes());
                    host.keys(keys).unwrap();
                    while host.prompting() {
                        let Event::Wire(_, Wire::Message(message)) = inbox.recv_timeout(Duration::from_secs(10)).unwrap() else { panic!("server closed") };
                        host.message(message).unwrap();
                    }
                }
            }
            let text = String::from_utf8(std::mem::take(&mut *shown.0.lock().unwrap())).unwrap();
            for name in ["/model", "/models", "/rewind", "/unknown"] {
                assert!(text.contains(&format!("✗ {name} is not available")) && !text.contains(&format!("GOT {name} ")), "{text}");
                assert!(text.contains(&format!("GOT Message:/{name} @ses_1")), "{text}");
            }
            for line in ["/tmp/file", "/compact typed"] {
                assert!(text.contains(&format!("GOT {line} @ses_1")) && text.contains(&format!("GOT Message:/{line} @ses_1")), "{text}");
            }
        }
        host.shut_down();
    }
}

#[test]
fn restarted_opencode_host_prompts_the_resumed_conversation() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    env.set("CAS_ROOT", dir.path());
    env.set("CAS_SESSION_ID", "replacement");
    env.set("CAS_OPENCODE_RESUME_SESSION_ID", "ses_previous");
    let shown = Shown::default();
    let (events, inbox) = channel();
    let harness = cas_mux::SupervisorCli::OpenCode;
    let options = HostOptions { harness, model: None, effort: None, prompt: None,
        command: ["python3", "-c", SERVER].map(String::from).to_vec() };
    let mut host = Host::new(cas_mux::transport::adapter(harness).unwrap(), options, dir.path().into(), Box::new(shown.clone()), events);
    host.open_launch_session().unwrap();
    assert_eq!(std::fs::read_to_string(dir.path().join("opencode/sessions/replacement.acp-session")).unwrap(), "ses_previous");
    host.prompt("continue".into()).unwrap();
    while host.prompting() { host.message(receive(&inbox)).unwrap(); }
    shown.wait_for("GOT continue @ses_previous");
    host.shut_down();
}

fn test_host(cwd: &Path, harness: cas_mux::SupervisorCli, server_args: &[&str]) -> (Host, Receiver<Event>, Shown) {
    let shown = Shown::default();
    let (events, inbox) = channel();
    let options = HostOptions { harness, model: None, effort: None, prompt: None,
        command: ["python3", "-c", SERVER].into_iter().chain(server_args.iter().copied()).map(String::from).collect() };
    let mut host = Host::new(cas_mux::transport::adapter(harness).unwrap(), options, cwd.into(), Box::new(shown.clone()), events);
    host.open(None).unwrap();
    (host, inbox, shown)
}

fn receive(inbox: &Receiver<Event>) -> Value {
    match inbox.recv_timeout(Duration::from_secs(10)).unwrap() {
        Event::Wire(_, Wire::Message(message)) => message,
        _ => panic!("expected ACP message"),
    }
}

#[test]
fn opencode_steering_injects_in_order_or_falls_back_to_ordinary_prompts() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    env.set("CAS_ROOT", dir.path());
    env.set("CAS_SESSION_ID", "steering");
    for (mode, replies_before_turn_end) in [("inject", 2), ("refuse", 1), ("late", 0), ("unsupported", 0)] {
        let args = [mode];
        let (mut host, inbox, shown) = test_host(dir.path(), cas_mux::SupervisorCli::OpenCode,
            if mode == "unsupported" { &[] } else { &args });
        host.prompt("write".into()).unwrap();
        let request = receive(&inbox);
        assert_eq!(request["method"], "session/request_permission");
        host.prompt("first".into()).unwrap();
        host.prompt("second".into()).unwrap();
        for _ in 0..replies_before_turn_end {
            let ack = receive(&inbox);
            if mode == "inject" {
                assert_eq!(ack["result"]["outcome"], "injected");
            } else {
                assert_eq!(ack["error"]["code"], -32603);
            }
            host.message(ack).unwrap();
            assert!(host.prompting(), "steering must leave the original turn running");
        }
        host.rule(&request["params"]["sessionId"], request["id"].clone(), &request["params"]["options"], None).unwrap();
        while !host.calls.is_empty() {
            host.message(receive(&inbox)).unwrap();
        }
        host.shut_down();
        let output = String::from_utf8(shown.0.lock().unwrap().clone()).unwrap();
        let delivered: Vec<_> = output.lines().filter(|s| s.starts_with("NEXT STEP ") || s.starts_with("GOT ")).collect();
        match mode {
            "inject" => assert_eq!(delivered, ["NEXT STEP first, second"]),
            "unsupported" => assert_eq!(delivered, ["GOT first//second @ses_1"]),
            _ => assert_eq!(delivered, ["GOT first @ses_1", "GOT second @ses_1"]),
        }
    }
}

#[test]
fn permission_wait_retries_prompts_in_send_order() {
    let dir = tempfile::tempdir().unwrap();
    let (mut host, inbox, shown) = test_host(dir.path(), cas_mux::SupervisorCli::Agy, &[]);
    host.prompt("write".into()).unwrap();
    let request = receive(&inbox);
    assert_eq!(request["method"], "session/request_permission");
    for text in ["first", "second"] {
        host.prompt(text.into()).unwrap();
    }
    for _ in 0..2 {
        let refusal = receive(&inbox);
        assert_eq!(refusal["error"]["code"], -32603);
        host.message(refusal).unwrap();
    }
    host.prompt("third".into()).unwrap();
    let at = host.session.retry_at.expect("refused prompts should wait for retry");
    host.retry_due(at - Duration::from_millis(1)).unwrap();
    assert_eq!(host.calls.len(), 1, "only the tool's original prompt is in flight");
    host.rule(&request["params"]["sessionId"], request["id"].clone(), &request["params"]["options"], None).unwrap();
    host.message(receive(&inbox)).unwrap();
    host.retry_due(at).unwrap();
    while host.prompting() {
        host.message(receive(&inbox)).unwrap();
    }
    host.shut_down();
    let output = String::from_utf8(shown.0.lock().unwrap().clone()).unwrap();
    let deliveries: Vec<_> = output.lines().filter(|line| line.starts_with("GOT ")).collect();
    assert_eq!(deliveries, ["GOT first @ses_1", "GOT second @ses_1", "GOT third @ses_1"]);
}

#[test]
fn permanent_and_exhausted_prompt_errors_report_the_failed_message() {
    let dir = tempfile::tempdir().unwrap();
    let (mut host, inbox, shown) = test_host(dir.path(), cas_mux::SupervisorCli::Agy, &[]);
    for (text, reason, retries) in [
        ("closed session", "session no longer exists", 0),
        ("always busy", "the running prompt is being cancelled", MAX_PROMPT_RETRIES),
    ] {
        host.prompt(text.into()).unwrap();
        for _ in 0..retries {
            host.message(receive(&inbox)).unwrap();
            host.retry_due(host.session.retry_at.expect("retry scheduled")).unwrap();
        }
        host.message(receive(&inbox)).unwrap();
        assert!(!host.session.has_pending() && host.session.retry_at.is_none() && !host.prompting());
        let output = String::from_utf8(std::mem::take(&mut *shown.0.lock().unwrap())).unwrap();
        assert!(output.contains(&format!("ACP prompt failed (attempt {}): {reason}\r\n│ {text}", retries + 1)), "{output}");
    }
    host.shut_down();
}

/// One live pane: a refusal reaches the model with its reason, a background
/// reply shows after its turn, a prompt typed mid-turn waits, and Esc cancels a
/// model that is still writing along with the draft. Pasted text is never run,
/// a cancel stops a `!` line, and `/clear` parts what was sent before it from
/// what was sent after it, also when no conversation opens.
#[test]
fn the_pane_host_carries_refusals_background_replies_queued_prompts_and_cancel() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let bin = tempfile::tempdir().unwrap();
    // The real guard command, with a fixed ruling.
    let guard = bin.path().join("cas");
    std::fs::write(&guard, "#!/bin/sh\ncat >/dev/null\necho '{\"hookSpecificOutput\":{\"permissionDecision\":\"deny\",\"permissionDecisionReason\":\"outside the worktree [H-29]\"}}'\n").unwrap();
    std::fs::set_permissions(&guard, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap();
    env.set("PATH", format!("{}:{path}", bin.path().display()));
    env.set("CAS_ROOT", bin.path());
    env.set("CAS_SESSION_ID", "opencode-test");

    let shown = Shown::default();
    let (events, inbox) = channel();
    let adapter = cas_mux::transport::adapter(cas_mux::SupervisorCli::OpenCode).unwrap();
    let options = HostOptions { harness: cas_mux::SupervisorCli::OpenCode, model: None, effort: None, prompt: None,
        command: ["python3", "-c", SERVER].map(String::from).to_vec() };
    let mut host = Host::new(adapter, options, bin.path().into(), Box::new(shown.clone()), events.clone());
    std::thread::scope(|scope| {
        let running = scope.spawn(move || {
            host.open(None).unwrap();
            host.serve(&inbox).unwrap();
            let started = Instant::now();
            host.shut_down();
            started.elapsed()
        });
        let key = |bytes: &[u8]| events.send(Event::Input(bytes.to_vec())).unwrap();
        key(b"\x1b[200~write\x1b[201~\r");
        shown.wait_for("GOT [system-reminder] Cassy refused a tool call and nothing ran: outside the worktree [H-29]");
        key(b"background\r");
        shown.wait_for("WOKE");
        key(b"long\r");
        key(b"next\r");
        key(b"last\rabandoned");
        shown.wait_for("esc interrupt");
        key(b"\x1b");
        shown.wait_for("GOT next//last");
        key(b"\x1b[200~!touch pasted\x1b[201~\r");
        shown.wait_for("GOT !touch pasted @ses_1");
        key(b"!sleep 300\r\x03");
        // A `!` line shows once it has ended.
        shown.wait_for("● ! sleep 300\r");
        key(b"long\rbefore\r/clear\rafter\r\x03");
        shown.wait_for("GOT before @ses_1");
        shown.wait_for("✗ Not sent: after");
        key(b"still\r");
        shown.wait_for("GOT still @ses_1");
        // The old prompt's rejection arrives between session/new and its answer.
        key(b"old question\r/clear\r");
        shown.wait_for("Clear cancelled pending retries");
        shown.wait_for("● New conversation");
        shown.wait_for("GOT after @ses_3");
        key(b"/exit\r");
        assert!(running.join().unwrap() < Duration::from_secs(3));
    });
    let text = String::from_utf8_lossy(&shown.0.lock().unwrap()).into_owned();
    assert!(!text.contains("REFUSED SECOND PROMPT") && !text.contains("GOT old question") && !text.contains("GOT after @ses_1"), "{text}");
    assert!(!bin.path().join("pasted").exists());
    assert_eq!(std::fs::read_to_string(bin.path().join("opencode/sessions/opencode-test.acp-session")).unwrap(), "ses_3");
}

/// A real pane: a cancel ends one `!` line with its background child and leaves
/// the host running, killing the pane outright leaves nothing of the next one, and
/// neither does a typed `/exit`, which still reports its own exit code.
#[test]
fn a_shell_line_ends_with_its_cancel_or_with_its_pane() {
    if std::env::var_os("CAS_ACP_HOST_CHILD").is_some() {
        let command = ["python3", "-c", SERVER].map(String::from).to_vec();
        return run(HostOptions { harness: cas_mux::SupervisorCli::OpenCode, model: None, effort: None, prompt: None, command }).unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_string_lossy().into_owned();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let _inside = runtime.enter();
    let config = cas_pty::PtyConfig {
        command: std::env::current_exe().unwrap().to_string_lossy().into_owned(),
        args: ["--exact", "acp::tests::a_shell_line_ends_with_its_cancel_or_with_its_pane", "--nocapture"].map(String::from).to_vec(),
        cwd: Some(dir.path().into()),
        env: [("CAS_ACP_HOST_CHILD", "1"), ("CAS_ROOT", &root), ("CAS_SESSION_ID", "opencode-pane")].map(|(key, value)| (key.into(), value.into())).to_vec(),
        env_remove: vec![], rows: 24, cols: 80,
    };
    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let started = |name: &str| {
        let read = || std::fs::read_to_string(dir.path().join(name)).unwrap_or_default();
        wait(&format!("{name} never started"), &|| read().ends_with('\n'));
        read().split_whitespace().map(|pid| pid.parse().unwrap()).collect::<Vec<libc::pid_t>>()
    };
    // SAFETY: signal 0 only asks whether the process exists.
    let gone = |pids: &[libc::pid_t]| pids.iter().all(|pid| unsafe { libc::kill(*pid, 0) } != 0);
    let line = |name: &str| format!("!sleep 300 & echo $$ $! > {name}; sleep 300\r");

    let next = |pty: &mut cas_pty::Pty| runtime.block_on(async { tokio::time::timeout(Duration::from_secs(20), pty.recv()).await }).unwrap().unwrap();
    let open = || {
        let mut pty = cas_pty::Pty::spawn("acp-pane", config.clone()).unwrap();
        let mut drawn = String::new();
        while !drawn.contains("OpenCode over ACP") {
            let cas_pty::PtyEvent::Output(bytes) = next(&mut pty) else { panic!("no prompt in {drawn}") };
            drawn.push_str(&String::from_utf8_lossy(&bytes));
        }
        pty
    };
    let mut pty = open();
    runtime.block_on(pty.write_str(&line("first"))).unwrap();
    let first = started("first");
    runtime.block_on(pty.write_str("\x03")).unwrap();
    wait("the cancelled line is still running", &|| gone(&first));
    runtime.block_on(pty.write_str(&line("second"))).unwrap();
    let second = started("second");
    assert!(!gone(&second));
    pty.kill_tree_force();
    wait("the line outlived its pane", &|| gone(&second));

    let mut pty = open();
    pty.end_group_with_child();
    runtime.block_on(pty.write_str("!nohup sleep 300 & echo $! > third\r")).unwrap();
    let third = started("third");
    runtime.block_on(pty.write_str("/exit\r")).unwrap();
    let code = loop {
        if let cas_pty::PtyEvent::Exited(code) = next(&mut pty) { break code; }
    };
    assert_eq!(code, Some(0));
    wait("the line outlived the pane it was typed in", &|| gone(&third));
}

#[test]
fn the_composer_tells_prompts_from_commands_and_esc_from_a_sequence() {
    let mut composer = Composer::default();
    assert!(composer.feed(b"\x1b[20").is_empty());
    assert!(composer.feed(b"0~two\r\nlines\x1b[20").is_empty() && composer.rest().is_empty());
    assert_eq!(composer.feed(b"1~\r"), [Key::Text("two\r\nlines".into())]);
    // An arrow key types nothing, and Backspace takes a whole character.
    assert!(composer.feed("é\x7fok\x1b[A".as_bytes()).is_empty());
    assert!(composer.feed(b"\x1b").is_empty());
    assert_eq!(composer.rest(), [Key::Cancel]);
    assert_eq!(composer.draft(), "", "a cancelled draft never joins the next prompt");

    // Only a typed first character makes a command, and only while it is there.
    for (input, key) in [
        ("\u{3000}\x1b[200~!ls\x1b[201~\r", Key::Text("!ls".into())),
        ("/\x7f\x1b[200~!ls\x1b[201~\r", Key::Text("!ls".into())),
        ("!l\x7f\x1b[200~s\x1b[201~\r", Key::Command("!s".into())),
    ] {
        assert_eq!(composer.feed(input.as_bytes()), [key], "{input:?}");
    }

    let (acp, cli) = (cas_mux::transport::of_kind(cas_mux::transport::TransportKind::Acp), cas_mux::SupervisorCli::OpenCode);
    let mut sent = |bytes: Vec<u8>| { composer.feed(b"!stale "); composer.feed(&[&bytes[..], b"\r"].concat()) };
    assert_eq!(sent(acp.prompt_bytes(cli, "!a\x1b[201~\r/exit")), [Key::Text("!a[201~\r/exit".into())]);
    assert_eq!(sent(acp.command_bytes(cli, "/clear")), [Key::Command("/clear".into())]);
    assert_eq!(sent(acp.shell_bytes(cli, "ls")), [Key::Command("!ls".into())]);
}
