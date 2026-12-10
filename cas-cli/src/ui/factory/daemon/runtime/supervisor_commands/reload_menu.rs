//! Reload Cassy on Grok and agy goes through each harness's own MCP panel, one key per quiet moment.
//! Every step is read off the screen first, so a panel that did not open ends in the supervisor
//! restart instead of keys typed into the prompt.
use std::time::{Duration, Instant};
use cas_mux::SupervisorCli::{self, Agy, Grok};

/// Between keys, so the harness has redrawn before the screen is read again.
pub(super) const KEY_PACE: Duration = Duration::from_millis(400);
const STEP_DEADLINE: Duration = Duration::from_secs(8);
/// Grok and agy reconnect Cassy asynchronously; the panel stays open this long first.
const SETTLE: Duration = Duration::from_secs(3);
pub(super) const MENU_DEADLINE: Duration = Duration::from_secs(40);
/// A restart the registry never shows is replaced by the supervisor restart after this long.
pub(super) const VERIFY_WAIT: Duration = Duration::from_secs(15);
pub(super) const VERIFY_POLL: Duration = Duration::from_secs(1);
const ESC: &[u8] = b"\x1b";
const ENTER: &[u8] = b"\r";
const DOWN: &[u8] = b"\x1b[B";
const UP: &[u8] = b"\x1b[A";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage { Opening, Confirming, Working, Closing, Verifying }

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Move { Wait, Press(&'static [u8], Stage), Done, Fail }

/// The in-flight panel walk of one Reload Cassy receipt.
pub(super) struct Menu {
    pub(super) stage: Stage,
    pub(super) started: Instant,
    pub(super) entered: Instant,
    pub(super) acted: Instant,
    /// The registry read that says whether a replacement Cassy process appeared.
    pub(super) check: Option<tokio::task::JoinHandle<bool>>,
}

impl Menu {
    pub(super) fn new() -> Self {
        let now = Instant::now();
        Self { stage: Stage::Opening, started: now, entered: now, acted: now, check: None }
    }
}

/// The agy panel's selected row and the row named `cas`, as line numbers under its heading.
fn agy_rows(screen: &str) -> Option<(usize, usize)> {
    let lines: Vec<&str> = screen.lines().collect();
    let top = lines.iter().position(|line| line.trim() == "MCP Servers")?;
    let name = |line: &str| line.split_whitespace().find(|word| word.chars().any(char::is_alphanumeric)).map(str::to_owned);
    let rows = (top + 1..lines.len()).filter(|&at| lines[at].trim_start().starts_with('>') || lines[at].starts_with("  ")).collect::<Vec<_>>();
    let selected = rows.iter().copied().find(|&at| lines[at].trim_start().starts_with('>'))?;
    let cas = rows.iter().copied().find(|&at| name(lines[at]).as_deref() == Some("cas"))?;
    Some((selected, cas))
}

/// What to do next, from what the screen and the pane's output since the command show.
pub(super) fn next(cli: SupervisorCli, stage: Stage, screen: &str, output: &str, idle: bool, since: Duration) -> Move {
    let lower = screen.to_lowercase();
    let waiting = || if since > STEP_DEADLINE { Move::Fail } else { Move::Wait };
    match (cli, stage) {
        (Grok, Stage::Opening) if lower.contains("mcp servers") && lower.contains("r refresh") => Move::Press(b"r", Stage::Working),
        (Agy, Stage::Opening) => match agy_rows(screen) {
            Some((selected, cas)) if selected == cas => Move::Press(ENTER, Stage::Confirming),
            Some((selected, cas)) => Move::Press(if cas > selected { DOWN } else { UP }, Stage::Opening),
            _ => waiting(),
        },
        (Agy, Stage::Confirming) if lower.contains("[restart]") => Move::Press(ENTER, Stage::Working),
        (Grok | Agy, Stage::Working) if since < SETTLE => Move::Wait,
        (Grok, Stage::Working) => Move::Press(ESC, Stage::Closing),
        (Agy, Stage::Working) if lower.contains("restarted server: cas") || output.to_lowercase().contains("restarted server: cas") => Move::Press(ESC, Stage::Closing),
        (_, Stage::Closing) if idle && !lower.contains("mcp servers") => Move::Done,
        (_, Stage::Closing) if since > Duration::from_secs(2) => Move::Press(ESC, Stage::Closing),
        _ => waiting(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    macro_rules! capture { ($file:literal) => { include_str!(concat!("../fixtures/native-models/", $file, ".txt")) }; }
    const NOW: Duration = Duration::ZERO;

    #[test]
    fn grok_refreshes_from_its_panel_and_agy_restarts_the_cas_row_from_its_own() {
        let grok = capture!("grok-085139-mcps-open");
        assert_eq!(next(Grok, Stage::Opening, grok, "", false, NOW), Move::Press(b"r", Stage::Working));
        assert_eq!(next(Grok, Stage::Opening, "│ ❯ │", "", true, NOW), Move::Wait, "no panel, no key");
        assert_eq!(next(Grok, Stage::Opening, "│ ❯ │", "", true, STEP_DEADLINE + KEY_PACE), Move::Fail);
        assert_eq!(next(Grok, Stage::Working, grok, "", false, KEY_PACE), Move::Wait);
        assert_eq!(next(Grok, Stage::Working, grok, "", false, SETTLE), Move::Press(ESC, Stage::Closing));
        assert_eq!(next(Grok, Stage::Closing, "", "", true, KEY_PACE), Move::Done);
        assert_eq!(next(Grok, Stage::Closing, grok, "", true, KEY_PACE), Move::Wait, "Grok draws its prompt under the panel, so the panel itself must be gone");
        assert_eq!(next(Grok, Stage::Closing, grok, "", true, STEP_DEADLINE), Move::Press(ESC, Stage::Closing));

        let (open, actions, restarted) = (capture!("agy-085216-mcp-open"), capture!("agy-085218-mcp-actions2"), capture!("agy-085224-mcp-restart"));
        assert_eq!(next(Agy, Stage::Opening, open, "", false, NOW), Move::Press(ENTER, Stage::Confirming));
        assert_eq!(next(Agy, Stage::Confirming, actions, "", false, NOW), Move::Press(ENTER, Stage::Working));
        assert_eq!(next(Agy, Stage::Confirming, open, "", false, NOW), Move::Wait, "the actions row is not up yet");
        assert_eq!(next(Agy, Stage::Working, restarted, "", false, KEY_PACE), Move::Wait);
        assert_eq!(next(Agy, Stage::Working, restarted, "", false, SETTLE), Move::Press(ESC, Stage::Closing));
        assert_eq!(next(Agy, Stage::Working, open, "", false, SETTLE), Move::Wait, "no restart line yet");
        assert_eq!(next(Agy, Stage::Working, open, "⎿  Restarted server: cas", false, SETTLE), Move::Press(ESC, Stage::Closing));
        let others = "──\n>\n──\nMCP Servers\nPlugins (~/.gemini/config/plugins)\n>  ✓ playwright\n   ✗ cas  error: gone\n   ✓ violet\nKeyboard: ↑/↓ Navigate";
        assert_eq!(next(Agy, Stage::Opening, others, "", false, NOW), Move::Press(DOWN, Stage::Opening), "step toward the cas row, never restart another");
        let below = others.replace(">  ✓ playwright", "   ✓ playwright").replace("   ✓ violet", ">  ✓ violet");
        assert_eq!(next(Agy, Stage::Opening, &below, "", false, NOW), Move::Press(UP, Stage::Opening));
        let missing = "──\n>\n──\nMCP Servers\n>  ✓ playwright\n   ✓ violet\nKeyboard: ↑/↓ Navigate";
        assert_eq!(next(Agy, Stage::Opening, missing, "", false, STEP_DEADLINE + KEY_PACE), Move::Fail, "no cas row to select, so the supervisor restarts instead");
    }
}
