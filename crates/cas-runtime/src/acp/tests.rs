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
def later():
    time.sleep(0.3); say("WOKE", "m2")
def think():
    while running: time.sleep(0.02); send(method="session/update", params={"update": {"sessionUpdate": "agent_thought_chunk", "content": {"text": "x"}}})
for line in sys.stdin:
    m = json.loads(line); method, id = m.get("method"), m.get("id")
    if method == "session/new": send(id=id, result={"sessionId": "ses_1"})
    elif method == "session/prompt":
        text = m["params"]["prompt"][0]["text"]
        if running: send(id=id, error={"message": "Session already has an active ACP prompt: ses_1"}); say("REFUSED SECOND PROMPT", "x")
        elif text == "write": 
            running = id
            send(id=0, method="session/request_permission", params={"sessionId": "ses_1", "toolCall": {"name": "write", "rawInput": {"path": "/outside"}},
                "options": [{"optionId": "once", "kind": "allow_once"}, {"optionId": "no", "kind": "reject_once"}]})
        elif text == "background": say("STARTED", "m1"); send(id=id, result={"stopReason": "end_turn"}); threading.Thread(target=later).start()
        elif text == "long": running = id; threading.Thread(target=think).start()
        else: say("GOT " + text.replace("\n", "/"), str(id)); send(id=id, result={"stopReason": "end_turn"})
    elif method == "session/cancel": send(id=running, result={"stopReason": "cancelled"}); running = None
    elif method is None: assert m["result"]["outcome"]["optionId"] == "no"; send(id=running, result={"stopReason": "cancelled"}); running = None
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

/// One live pane: a refusal reaches the model with its reason, a background
/// reply shows after its turn, a prompt typed mid-turn waits, Esc cancels a
/// model that is still writing, and
/// the server is gone within the pane's stop limit.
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
    let options = HostOptions { harness: cas_mux::SupervisorCli::OpenCode, model: None, prompt: None,
        command: ["python3", "-c", SERVER].map(String::from).to_vec() };
    let mut host = Host::new(adapter, options, bin.path().into(), Box::new(shown.clone()), events.clone());
    std::thread::scope(|scope| {
        let running = scope.spawn(move || {
            host.open(None).unwrap();
            host.serve(&inbox).unwrap();
            let started = Instant::now();
            host.client.take().unwrap().shut_down("ses_1");
            started.elapsed()
        });
        let key = |bytes: &[u8]| events.send(Event::Input(bytes.to_vec())).unwrap();
        key(b"\x1b[200~write\x1b[201~\r");
        shown.wait_for("GOT [system-reminder] Cassy refused a tool call and nothing ran: outside the worktree [H-29]");
        key(b"background\r");
        shown.wait_for("WOKE");
        key(b"long\r");
        key(b"next\r");
        key(b"last\r");
        shown.wait_for("esc interrupt");
        key(b"\x1b");
        shown.wait_for("GOT next//last");
        events.send(Event::InputClosed).unwrap();
        assert!(running.join().unwrap() < Duration::from_secs(3));
    });
    let text = String::from_utf8_lossy(&shown.0.lock().unwrap()).into_owned();
    assert!(!text.contains("REFUSED SECOND PROMPT"), "{text}");
    assert_eq!(std::fs::read_to_string(bin.path().join("opencode/sessions/opencode-test.acp-session")).unwrap(), "ses_1");
}

#[test]
fn the_composer_reads_split_pastes_and_tells_esc_from_a_sequence() {
    let mut composer = Composer::default();
    assert!(composer.feed(b"\x1b[20").is_empty());
    assert!(composer.feed(b"0~two\r\nlines\x1b[20").is_empty() && composer.rest().is_empty());
    assert_eq!(composer.feed(b"1~\r"), [Key::Submit("two\r\nlines".into())]);
    // An arrow key types nothing, and Backspace takes a whole character.
    assert!(composer.feed("é\x7fok\x1b[A".as_bytes()).is_empty());
    assert!(composer.feed(b"\x1b").is_empty());
    assert_eq!(composer.rest(), [Key::Cancel]);
    assert_eq!(composer.feed(b"\r"), [Key::Submit("ok".into())]);
}
