use super::*;

#[test]
fn tail_keeps_a_first_line_that_starts_exactly_at_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let old = "{\"type\":\"old\"}\n";
    let last = "{\"type\":\"last\"}\n";
    let line = |pad: usize| format!("{{\"type\":\"first\",\"pad\":\"{}\"}}\n", "x".repeat(pad));
    let first = line(TAIL_BYTES as usize - last.len() - line(0).len());
    assert_eq!(first.len() + last.len(), TAIL_BYTES as usize);
    std::fs::write(&path, format!("{old}{first}{last}")).unwrap();
    let mut seen = Vec::new();
    tail_records(&path, |record| seen.push(record["type"].as_str().unwrap().to_owned()));
    assert_eq!(seen, ["first", "last"]);
}

#[test]
fn sidecars_cannot_stand_in_for_the_interactive_harness() {
    assert!(is_harness_command(b"/vendor/bin/codex\0--model\0test\0"));
    assert!(is_harness_command(
        b"/home/test/.local/bin/claude\0--agent-name\0wolf\0"
    ));
    assert!(!is_harness_command(b"/vendor/bin/codex-code-mode-host\0"));
    assert!(!is_harness_command(b"cas\0serve\0"));
    assert!(!is_harness_command(b"cargo\0test\0codex\0"));
}
