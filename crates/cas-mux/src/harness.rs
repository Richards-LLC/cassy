use std::str::FromStr;

use serde::{Deserialize, Serialize};
pub use cas_pty::CapabilityState;

/// Supported interactive harnesses for factory panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SupervisorCli {
    Claude,
    Codex,
    /// xAI Grok Build (grok 0.2.93+). Namespaces MCP tools as
    /// `<server>__<tool>` (e.g. `cas__task`) via its own search_tool/
    /// use_tool dispatch — NOT `mcp__cas__` (Claude) or `mcp__cs__`
    /// (Codex). Maps to the Claude capability tier (hooks + subagents +
    /// textbox submit all work), but coordinates like Codex (no CC
    /// agent-teams --team-name/--agent-id; MCP + prompt injection only).
    /// See EPIC cas-8888.
    Grok,
    /// OpenCode TUI. MCP tools are projected as `<server>_<tool>` (for the
    /// injected `cas` server: `cas_task`, `cas_coordination`). Interactive
    /// Terminal injection, Ctrl+C cancellation, and plugin lifecycle behavior
    /// are pinned by the OpenCode 1.18.23 hosted-token-plan receipt. Subagent
    /// support remains disabled because it was not part of the retained run.
    OpenCode,
    /// Google Antigravity CLI (`agy` 1.5.x). Namespaces MCP tools as
    /// `mcp_<server>_<tool>` (for the `cas` server: `mcp_cas_task`). Carries the
    /// worker contract in its `-i` initial prompt (no `--rules` flag), takes
    /// Esc to cancel a turn, and gates tools through the `cas` group in
    /// `~/.gemini/config/hooks.json`.
    /// See EPIC cas-1314.
    Agy,
}

impl FromStr for SupervisorCli {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "grok" => Ok(Self::Grok),
            "opencode" => Ok(Self::OpenCode),
            "agy" => Ok(Self::Agy),
            _ => Err(format!("unsupported harness: {s}")),
        }
    }
}

impl SupervisorCli {
    /// What an operator calls the harness; `backend().name()` is its lowercase internal id.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Grok => "Grok",
            Self::OpenCode => "OpenCode",
            Self::Agy => "Antigravity",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessCapabilities {
    /// Optional feature support without launch context stays unknown. These
    /// declarations never select independent-review requirements.
    pub supports_hooks: CapabilityState,
    pub supports_subagents: CapabilityState,
    /// Whether this harness's turn-cancel (Esc) returns to an input-ready
    /// state promptly enough that a flat post-cancel sleep is safe before
    /// injecting a follow-up prompt. Consumed by
    /// `Mux::wait_for_injection_readiness` (cas-4208): `true` (Claude, Grok)
    /// keeps the old flat-sleep-only settle verbatim; `false` (Codex) — whose
    /// TUI renders a transitional "Conversation interrupted" banner after Esc
    /// that a flat sleep can silently race, swallowing the follow-up submit —
    /// gets an active `pane_bytes_received` quiescence poll instead of a
    /// guessed constant.
    pub supports_textbox_submit: bool,
    /// Whether PTY prompt injection must wrap the payload in explicit
    /// bracketed-paste delimiters (`ESC[200~` … `ESC[201~`) before the
    /// trailing CR that submits it (cas-5fff).
    ///
    /// Codex's TUI runs a **paste-burst detector** over unframed input: a
    /// single large write is classified as a paste that is still arriving, so
    /// the CR that follows is consumed as the paste's terminator (inserted as
    /// a newline) instead of being read as an Enter keypress. The payload is
    /// left in the composer as an unsubmitted draft and every later message
    /// types more text into that same stuck draft — the exact "delivered but
    /// no turn ever starts" signature reported in cas-5fff.
    ///
    /// Live-measured against `codex` 0.146.0 through this crate's own
    /// `Mux`/`Pane` code (`tests/nonurgent_idle_codex_runtime.rs`):
    /// - ~78-byte single-line payload + CR → submits.
    /// - 1045-byte payload + CR → swallowed, draft left in the composer.
    /// - Same 1045 bytes with every newline replaced by a space → **also**
    ///   swallowed, so the trigger is burst SIZE, not newlines.
    /// - Sending the CR at confirmed output quiescence (measured at +375ms,
    ///   i.e. *earlier* than the old blind 500ms settle) → still swallowed,
    ///   so this is NOT a settle-timing race and cannot be tuned away.
    /// - Same payload wrapped in `ESC[200~`…`ESC[201~` + CR → submits, and
    ///   the model replies.
    ///
    /// Declaring the paste's end removes the ambiguity, which is why this is a
    /// deterministic fix rather than a longer guess. Claude also requires explicit paste framing (cas-0df9): on macOS a
    /// large master write splits at 1022 bytes. Its >800-byte paste detector
    /// can handle the first chunk as a paste and the remainder as ordinary
    /// keys, losing the envelope. Explicit paste buffers across those reads.
    /// Grok and OpenCode retain their existing transport contract.
    pub requires_bracketed_paste_injection: bool,
    pub tool_prefix: &'static str,
}

/// Bracketed-paste start sequence (`ESC[200~`).
pub const PASTE_START: &[u8] = b"\x1b[200~";
/// Bracketed-paste end sequence (`ESC[201~`).
pub const PASTE_END: &[u8] = b"\x1b[201~";

/// Build the exact byte payload written to a PTY for a prompt injection,
/// excluding the trailing submit CR (cas-5fff).
///
/// Pure and exhaustively unit-testable so the framing contract can't drift
/// between the normal and urgent injection paths, both of which funnel
/// through `Pane::inject_prompt`.
pub fn injection_payload_bytes(harness: SupervisorCli, text: &str) -> Vec<u8> {
    let backend = harness.backend();
    if backend.capabilities().requires_bracketed_paste_injection {
        let mut out = Vec::with_capacity(text.len() + PASTE_START.len() + PASTE_END.len());
        out.extend_from_slice(PASTE_START);
        out.extend_from_slice(text.as_bytes());
        out.extend_from_slice(PASTE_END);
        out
    } else {
        let end = if harness == SupervisorCli::OpenCode { mention_end(text) } else { b"" };
        [backend.composer_clear_bytes(), text.as_bytes(), end].concat()
    }
}

/// The bytes that put a `!` line in the composer. OpenCode enters its shell mode
/// on a typed `!` only (a pasted `!ls` goes to the model as a message) and
/// leaves it on the Backspace of its composer clear, so the line is pasted.
pub fn shell_payload_bytes(harness: SupervisorCli, command: &str) -> Vec<u8> {
    if harness == SupervisorCli::OpenCode {
        [b"!", PASTE_START, command.as_bytes(), mention_end(command), PASTE_END].concat()
    } else {
        injection_payload_bytes(harness, &format!("!{command}"))
    }
}

/// OpenCode opens its mention list on a trailing `@word`, and the list keeps
/// Enter from submitting. A space closes it.
fn mention_end(text: &str) -> &'static [u8] {
    match text.split_whitespace().next_back() {
        Some(word) if word.starts_with('@') => b" ",
        _ => b"",
    }
}

#[cfg(test)]
mod tests {
    //! cas-9a31 (EPIC cas-8888, Phase 1): Grok harness-core coverage.
    use super::*;

    #[test]
    fn grok_as_str_and_from_str_round_trip() {
        assert_eq!(SupervisorCli::Grok.backend().name(), "grok");
        assert_eq!(SupervisorCli::from_str("grok"), Ok(SupervisorCli::Grok));
        // Case/whitespace tolerance, matching Claude/Codex's existing contract.
        assert_eq!(SupervisorCli::from_str("Grok"), Ok(SupervisorCli::Grok));
        assert_eq!(SupervisorCli::from_str("  grok  "), Ok(SupervisorCli::Grok));
    }

    #[test]
    fn grok_capabilities_match_claude_tier_with_its_own_tool_prefix() {
        let caps = SupervisorCli::Grok.backend().capabilities();
        assert!(
            caps.supports_hooks == CapabilityState::Supported,
            "Grok's SessionStart/PreToolUse/PostToolUse/Stop hooks are fully wired \
             (verified live per EPIC cas-8888)"
        );
        assert!(
            caps.supports_subagents == CapabilityState::Supported,
            "Grok supports the same subagent model as Claude"
        );
        assert!(
            caps.supports_textbox_submit,
            "Grok supports textbox-submit interaction like Claude"
        );
        assert_eq!(
            caps.tool_prefix, "cas__",
            "Grok namespaces MCP tools as <server>__<tool> (cas__task), \
             distinct from Claude's mcp__cas__ and Codex's mcp__cs__"
        );
    }

    #[test]
    fn grok_serde_round_trips_as_lowercase_grok() {
        let json = serde_json::to_string(&SupervisorCli::Grok).unwrap();
        assert_eq!(json, "\"grok\"");
        let back: SupervisorCli = serde_json::from_str(&json).unwrap();
        assert_eq!(back, SupervisorCli::Grok);
    }

    #[test]
    fn opencode_selector_round_trips_with_its_native_tool_prefix() {
        assert_eq!(SupervisorCli::OpenCode.backend().name(), "opencode");
        assert_eq!(
            SupervisorCli::from_str("opencode"),
            Ok(SupervisorCli::OpenCode)
        );
        assert_eq!(
            SupervisorCli::from_str(" OpenCode "),
            Ok(SupervisorCli::OpenCode)
        );
        assert_eq!(
            serde_json::to_string(&SupervisorCli::OpenCode).unwrap(),
            "\"opencode\""
        );
        assert_eq!(
            serde_json::from_str::<SupervisorCli>("\"opencode\"").unwrap(),
            SupervisorCli::OpenCode
        );
        assert_eq!(
            SupervisorCli::OpenCode.backend().capabilities().tool_prefix,
            "cas_"
        );
    }

    #[test]
    fn opencode_capabilities_match_live_measurements() {
        let caps = SupervisorCli::OpenCode.backend().capabilities();
        assert_eq!(caps.supports_hooks, CapabilityState::Supported);
        assert_eq!(caps.supports_subagents, CapabilityState::Unknown);
        assert!(!caps.supports_textbox_submit);
        assert!(!caps.requires_bracketed_paste_injection);
    }

    #[test]
    fn from_str_rejects_unknown_harness() {
        assert!(SupervisorCli::from_str("gemini").is_err());
    }

    #[test]
    fn claude_and_codex_capabilities_unchanged_by_the_grok_addition() {
        // Regression pin: adding Grok must not perturb the existing two.
        let claude = SupervisorCli::Claude.backend().capabilities();
        assert!(
            claude.supports_hooks == CapabilityState::Supported
                && claude.supports_subagents == CapabilityState::Supported
                && claude.supports_textbox_submit
        );
        assert_eq!(claude.tool_prefix, "mcp__cas__");

        let codex = SupervisorCli::Codex.backend().capabilities();
        assert_eq!(codex.supports_hooks, CapabilityState::Unknown);
        assert_eq!(codex.supports_subagents, CapabilityState::Unknown);
        assert!(!codex.supports_textbox_submit);
        assert_eq!(codex.tool_prefix, "mcp__cs__");
    }

    /// Claude and Codex both require explicit paste framing. Pinned explicitly
    /// because getting this wrong is silent — an unframed Codex injection
    /// still "succeeds" at the PTY layer and simply never starts a turn.
    #[test]
    fn claude_and_codex_require_bracketed_paste_injection() {
        assert!(
            SupervisorCli::Codex
                .backend()
                .capabilities()
                .requires_bracketed_paste_injection
        );
        assert!(
            SupervisorCli::Claude
                .backend()
                .capabilities()
                .requires_bracketed_paste_injection
        );
        assert!(
            !SupervisorCli::Grok
                .backend()
                .capabilities()
                .requires_bracketed_paste_injection
        );
    }

    /// Claude and Codex payloads share the framing seam used by normal and urgent delivery.
    #[test]
    fn injection_payload_is_bracketed_for_claude_and_codex() {
        let text = "Message from supervisor: re-close cas-ae2f\n\nSecond paragraph.";

        for harness in [SupervisorCli::Claude, SupervisorCli::Codex] {
            let payload = injection_payload_bytes(harness, text);
            assert!(
                payload.starts_with(PASTE_START),
                "{harness:?} opens the paste"
            );
            assert!(payload.ends_with(PASTE_END), "{harness:?} closes the paste");
            assert_eq!(
                &payload[PASTE_START.len()..payload.len() - PASTE_END.len()],
                text.as_bytes()
            );
        }
        assert_eq!(
            injection_payload_bytes(SupervisorCli::Grok, text),
            text.as_bytes()
        );
    }

    /// Live on OpenCode 2.6.7: a Backspace after `!` sent the line to the model,
    /// and a trailing `@word` was never submitted.
    #[test]
    fn opencode_lines_stay_in_shell_mode_and_submit() {
        let shell = |line| shell_payload_bytes(SupervisorCli::OpenCode, line);
        assert_eq!(shell("ls"), b"!\x1b[200~ls\x1b[201~");
        assert_eq!(shell("echo @nine"), b"!\x1b[200~echo @nine \x1b[201~");
        assert!(injection_payload_bytes(SupervisorCli::OpenCode, "ask @viv").ends_with(b"ask @viv "));
        assert!(injection_payload_bytes(SupervisorCli::OpenCode, "/exit").ends_with(b"/exit"));
    }

    /// The delimiters must be the real terminal sequences — a typo here would
    /// be injected verbatim into the worker's prompt and, worse, would restore
    /// the original swallow.
    #[test]
    // pin: Bracketed-paste delimiters are the terminal standard wire bytes, required by every injected worker prompt.
    fn bracketed_paste_delimiters_are_the_standard_sequences() {
        assert_eq!(PASTE_START, b"\x1b[200~");
        assert_eq!(PASTE_END, b"\x1b[201~");
    }

    /// Empty payloads must not gain delimiters-only noise beyond the framing
    /// itself, and must not panic on the slice arithmetic above.
    #[test]
    fn injection_payload_handles_empty_text() {
        let codex = injection_payload_bytes(SupervisorCli::Codex, "");
        assert_eq!(codex.len(), PASTE_START.len() + PASTE_END.len());
        assert_eq!(injection_payload_bytes(SupervisorCli::Claude, ""), codex);
    }

    /// cas-7f6f: Grok cancels with Ctrl+C; Claude/Codex keep Esc. cas-ef31:
    /// agy 1.5.26 cancels a running turn on Esc (measured live).
    #[test]
    fn turn_cancel_bytes_are_harness_aware() {
        assert_eq!(SupervisorCli::Claude.backend().turn_cancel_bytes(), &[0x1b]);
        assert_eq!(SupervisorCli::Codex.backend().turn_cancel_bytes(), &[0x1b]);
        assert_eq!(SupervisorCli::Agy.backend().turn_cancel_bytes(), &[0x1b]);
        assert_eq!(SupervisorCli::Grok.backend().turn_cancel_bytes(), &[0x03]);
        // OpenCode 2.x quits on Ctrl+C, and cancels only on a second Esc.
        let opencode = SupervisorCli::OpenCode.backend();
        let keys = [&[opencode.turn_cancel_bytes()][..], opencode.turn_cancel_follow_up()].concat().concat();
        assert!(!keys.contains(&0x03));
        assert!(keys.iter().filter(|key| **key == 0x1b).count() >= 2);
    }
}
