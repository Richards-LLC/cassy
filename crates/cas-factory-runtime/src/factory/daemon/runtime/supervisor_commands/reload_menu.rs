//! Reload Cassy on Grok and agy goes through each harness's own MCP panel, one key per quiet moment.
//! Every step is read off the screen first, and the walk owns the pane only while nobody else has
//! typed, no turn has started and its own panel is still up: the moment that stops holding it sends
//! no further key, and a restart waits for the same quiet moment any queued command waits for.
use std::time::{Duration, Instant};
use cas_mux::SupervisorCli::{self, Agy, Grok};

/// Between keys, so the harness has redrawn before the screen is read again.
pub(super) const KEY_PACE: Duration = Duration::from_millis(400);
const STEP_DEADLINE: Duration = Duration::from_secs(8);
/// Grok and agy reconnect Cassy asynchronously; the panel stays open this long first.
const SETTLE: Duration = Duration::from_secs(3);
/// agy prints its restart line only once a cold Cassy has started again.
const RESTART_DEADLINE: Duration = Duration::from_secs(30);
/// A panel that did not close is asked again after this long.
const CLOSE_RETRY: Duration = Duration::from_secs(2);
/// A panel no walk owns and nobody types in is closed after this long (cas-1837).
pub(super) const STRAY_GRACE: Duration = Duration::from_secs(30);
pub(super) const MENU_DEADLINE: Duration = Duration::from_secs(60);
/// A restart the registry never shows is replaced by the supervisor restart after this long.
pub(super) const VERIFY_WAIT: Duration = Duration::from_secs(15);
pub(super) const VERIFY_POLL: Duration = Duration::from_secs(1);
pub(super) const ESC: &[u8] = b"\x1b";
const ENTER: &[u8] = b"\r";
const DOWN: &[u8] = b"\x1b[B";
const UP: &[u8] = b"\x1b[A";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage { Opening, Confirming, Working, Closing, Verifying }

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Move { Wait, Press(&'static [u8], Stage), Again(&'static [u8]), Done, Fail }

/// What a walk does once its panel is closed, when it did not run to the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum End {
    /// The panel did not do the reload: the supervisor restarts at its next quiet moment.
    Restart,
    /// The receipt already ended; only the panel is left to close.
    Detached,
}

/// What the daemon sees of the pane and the daemon right now.
pub(super) struct Seen<'a> {
    pub(super) cli: SupervisorCli,
    pub(super) pane: (&'a str, Instant),
    pub(super) seq: u64,
    pub(super) inject_pending: bool,
    pub(super) restarting: bool,
    pub(super) screen: &'a str,
}

/// The in-flight panel walk of one Reload Cassy receipt.
pub(super) struct Menu {
    pub(super) stage: Stage,
    pub(super) started: Instant,
    pub(super) entered: Instant,
    pub(super) acted: Instant,
    /// The registry read that says whether a replacement Cassy process appeared.
    pub(super) check: Option<tokio::task::JoinHandle<bool>>,
    /// The pane this walk typed into, by id and creation time; a restored walk binds on its first tick.
    pub(super) pane: Option<(String, Instant)>,
    /// The pane's client input count when the walk began; anything else typing moves it.
    pub(super) seq: u64,
    /// The panel has been on screen at least once.
    pub(super) opened: bool,
    pub(super) end: Option<End>,
}

impl Menu {
    pub(super) fn new(pane: &cas_mux::Pane) -> Self {
        let now = Instant::now();
        Self { stage: Stage::Opening, started: now, entered: now, acted: now, check: None,
            pane: Some((pane.id().to_owned(), pane.spawned_at())), seq: pane.input_seq(), opened: false, end: None }
    }

    /// A walk a daemon restart interrupted: close its panel if it is still up, then end.
    pub(super) fn restored() -> Self {
        let now = Instant::now();
        Self { stage: Stage::Closing, started: now, entered: now, acted: now.checked_sub(CLOSE_RETRY).unwrap_or(now), check: None,
            pane: None, seq: 0, opened: false, end: Some(End::Detached) }
    }

    /// Why this walk no longer owns the pane, or `None` while it does. A walk that lost it sends no key.
    pub(super) fn lost(&self, seen: &Seen) -> Option<&'static str> {
        if self.pane.as_ref().is_some_and(|(id, spawned)| id != seen.pane.0 || *spawned != seen.pane.1) { return Some("the supervisor's pane was replaced"); }
        if seen.restarting { return Some("the supervisor is restarting"); }
        if self.stage == Stage::Verifying { return None; }
        if seen.seq != self.seq { return Some("someone typed in the supervisor's pane"); }
        if seen.inject_pending { return Some("another message was being typed into the supervisor's pane"); }
        if super::turn_running(seen.screen) { return Some("a turn started in the supervisor"); }
        if self.opened && self.stage != Stage::Closing && !panel_visible(seen.cli, seen.screen) { return Some("the MCP panel was closed before the reload finished"); }
        None
    }
}

/// The harness's own MCP panel is on screen. agy's is its heading, a selected row, then its key
/// footer ending with the Esc binding at any wrap, with only the status row below. Transcript text
/// never matches, as no Escape removes it (cas-1837).
pub(super) fn panel_visible(cli: SupervisorCli, screen: &str) -> bool {
    match cli {
        Grok => { let lower = screen.to_lowercase(); lower.contains("mcp servers") && lower.contains("r refresh") }
        Agy => {
            let lines: Vec<&str> = screen.lines().collect();
            let Some(top) = lines.iter().rposition(|line| line.trim() == "MCP Servers") else { return false };
            let Some(keys) = (top..lines.len()).find(|&at| lines[at].trim_start().starts_with("Keyboard:")) else { return false };
            let end = (keys..lines.len()).find(|&at| lines[at].trim().is_empty()).unwrap_or(lines.len());
            let footer: String = lines[keys..end].concat().split_whitespace().collect();
            lines[top..keys].iter().any(|line| line.trim_start().starts_with('>'))
                && (footer.ends_with("escExit") || footer.ends_with("escCancel"))
                && lines[end..].iter().filter(|line| !line.trim().is_empty()).count() <= 1
        }
        _ => false,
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

/// What to do next, from what the screen and the pane's output since the command show. `since` is
/// the time in this stage and `quiet` the time since the last key.
pub(super) fn next(cli: SupervisorCli, stage: Stage, screen: &str, output: &str, since: Duration, quiet: Duration) -> Move {
    let lower = screen.to_lowercase();
    let panel = panel_visible(cli, screen);
    let waiting = || if since > STEP_DEADLINE { Move::Fail } else { Move::Wait };
    match (cli, stage) {
        (Grok, Stage::Opening) if panel => Move::Press(b"r", Stage::Working),
        (Agy, Stage::Opening) => match agy_rows(screen) {
            Some((selected, cas)) if selected == cas => Move::Press(ENTER, Stage::Confirming),
            Some((selected, cas)) => Move::Press(if cas > selected { DOWN } else { UP }, Stage::Opening),
            _ => waiting(),
        },
        (Agy, Stage::Confirming) if lower.contains("[restart]") => Move::Press(ENTER, Stage::Working),
        (Grok | Agy, Stage::Working) if since < SETTLE => Move::Wait,
        (Grok, Stage::Working) if panel => Move::Press(ESC, Stage::Closing),
        (Agy, Stage::Working) if panel && (lower.contains("restarted server: cas") || output.to_lowercase().contains("restarted server: cas")) => Move::Press(ESC, Stage::Closing),
        (Agy, Stage::Working) => if since > RESTART_DEADLINE { Move::Fail } else { Move::Wait },
        (_, Stage::Closing) if !panel => Move::Done,
        (_, Stage::Closing) if since > STEP_DEADLINE => Move::Fail,
        (_, Stage::Closing) if quiet >= CLOSE_RETRY => Move::Again(ESC),
        (_, Stage::Closing) => Move::Wait,
        _ => waiting(),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;
    macro_rules! capture { ($file:literal) => { include_str!(concat!("../fixtures/native-models/", $file, ".txt")) }; }
    const NOW: Duration = Duration::ZERO;

    // app-test #[test]
    pub fn grok_refreshes_from_its_panel_and_agy_restarts_the_cas_row_from_its_own() {
        let grok = capture!("grok-085139-mcps-open");
        assert_eq!(next(Grok, Stage::Opening, grok, "", NOW, NOW), Move::Press(b"r", Stage::Working));
        assert_eq!(next(Grok, Stage::Opening, "│ ❯ │", "", NOW, NOW), Move::Wait, "no panel, no key");
        assert_eq!(next(Grok, Stage::Opening, "│ ❯ │", "", STEP_DEADLINE + KEY_PACE, NOW), Move::Fail);
        assert_eq!(next(Grok, Stage::Working, grok, "", KEY_PACE, NOW), Move::Wait);
        assert_eq!(next(Grok, Stage::Working, grok, "", SETTLE, NOW), Move::Press(ESC, Stage::Closing));
        assert_eq!(next(Grok, Stage::Working, "│ ❯ │", "", SETTLE, NOW), Move::Wait, "no panel, no Esc into the prompt");
        assert_eq!(next(Grok, Stage::Closing, "│ ❯ │", "", KEY_PACE, NOW), Move::Done);
        assert_eq!(next(Grok, Stage::Closing, grok, "", KEY_PACE, NOW), Move::Wait, "Grok draws its prompt under the panel, so the panel itself must be gone");
        assert_eq!(next(Grok, Stage::Closing, grok, "", KEY_PACE, CLOSE_RETRY), Move::Again(ESC));
        assert_eq!(next(Grok, Stage::Closing, grok, "", STEP_DEADLINE + KEY_PACE, CLOSE_RETRY), Move::Fail, "a panel that will not close is not asked forever");

        let (open, actions, restarted) = (capture!("agy-085216-mcp-open"), capture!("agy-085218-mcp-actions2"), capture!("agy-085224-mcp-restart"));
        assert_eq!(next(Agy, Stage::Opening, open, "", NOW, NOW), Move::Press(ENTER, Stage::Confirming));
        assert_eq!(next(Agy, Stage::Confirming, actions, "", NOW, NOW), Move::Press(ENTER, Stage::Working));
        assert_eq!(next(Agy, Stage::Confirming, open, "", NOW, NOW), Move::Wait, "the actions row is not up yet");
        assert_eq!(next(Agy, Stage::Working, restarted, "", KEY_PACE, NOW), Move::Wait);
        assert_eq!(next(Agy, Stage::Working, restarted, "", SETTLE, NOW), Move::Press(ESC, Stage::Closing));
        assert_eq!(next(Agy, Stage::Working, open, "", SETTLE, NOW), Move::Wait, "no restart line yet");
        assert_eq!(next(Agy, Stage::Working, open, "", STEP_DEADLINE + KEY_PACE, NOW), Move::Wait, "a cold Cassy start takes longer than a step");
        assert_eq!(next(Agy, Stage::Working, open, "", RESTART_DEADLINE + KEY_PACE, NOW), Move::Fail);
        assert_eq!(next(Agy, Stage::Working, open, "⎿  Restarted server: cas", SETTLE, NOW), Move::Press(ESC, Stage::Closing));
        assert_eq!(next(Agy, Stage::Closing, "> /mcp\n  ⎿  Restarted server: cas", "", KEY_PACE, NOW), Move::Done);
        let others = "──\n>\n──\nMCP Servers\nPlugins (~/.gemini/config/plugins)\n>  ✓ playwright\n   ✗ cas  error: gone\n   ✓ violet\nKeyboard: ↑/↓ Navigate";
        assert_eq!(next(Agy, Stage::Opening, others, "", NOW, NOW), Move::Press(DOWN, Stage::Opening), "step toward the cas row, never restart another");
        let below = others.replace(">  ✓ playwright", "   ✓ playwright").replace("   ✓ violet", ">  ✓ violet");
        assert_eq!(next(Agy, Stage::Opening, &below, "", NOW, NOW), Move::Press(UP, Stage::Opening));
        let missing = "──\n>\n──\nMCP Servers\n>  ✓ playwright\n   ✓ violet\nKeyboard: ↑/↓ Navigate";
        assert_eq!(next(Agy, Stage::Opening, missing, "", STEP_DEADLINE + KEY_PACE, NOW), Move::Fail, "no cas row to select, so the supervisor restarts instead");
    }

    fn walk(stage: Stage, opened: bool) -> (Menu, Instant) {
        let spawned = Instant::now();
        let mut menu = Menu::restored();
        menu.stage = stage; menu.opened = opened; menu.end = None; menu.pane = Some(("sup".into(), spawned)); menu.seq = 7;
        (menu, spawned)
    }
    fn seen<'a>(screen: &'a str, seq: u64, inject_pending: bool, restarting: bool, pane: (&'a str, Instant)) -> Seen<'a> {
        Seen { cli: Grok, pane, seq, inject_pending, restarting, screen }
    }

    // app-test #[test]
    pub fn a_walk_that_lost_the_pane_names_why_and_a_walk_that_did_not_does_not() {
        let grok = capture!("grok-085139-mcps-open");
        let (menu, spawned) = walk(Stage::Working, true);
        assert_eq!(menu.lost(&seen(grok, 7, false, false, ("sup", spawned))), None);
        assert!(menu.lost(&seen(grok, 8, false, false, ("sup", spawned))).is_some_and(|why| why.contains("typed")), "operator input");
        assert!(menu.lost(&seen(grok, 7, true, false, ("sup", spawned))).is_some_and(|why| why.contains("another message")), "another inject");
        let busy = format!("{grok}\n✢ Working… (esc to interrupt)");
        assert!(menu.lost(&seen(&busy, 7, false, false, ("sup", spawned))).is_some_and(|why| why.contains("turn")), "a turn started");
        assert!(menu.lost(&seen("│ ❯ │", 7, false, false, ("sup", spawned))).is_some_and(|why| why.contains("closed")), "the operator closed the panel");
        assert!(menu.lost(&seen(grok, 7, false, false, ("other", spawned))).is_some_and(|why| why.contains("replaced")), "another pane id");
        assert!(menu.lost(&seen(grok, 7, false, false, ("sup", spawned + Duration::from_secs(1)))).is_some_and(|why| why.contains("replaced")), "same id, a new pane");
        assert!(menu.lost(&seen(grok, 7, false, true, ("sup", spawned))).is_some_and(|why| why.contains("restarting")), "a restart began");

        let (mut closing, spawned) = walk(Stage::Closing, true);
        assert_eq!(closing.lost(&seen("│ ❯ │", 7, false, false, ("sup", spawned))), None, "closing expects the panel to go");
        let (opening, spawned_opening) = walk(Stage::Opening, false);
        assert_eq!(opening.lost(&seen("│ ❯ │", 7, false, false, ("sup", spawned_opening))), None, "the panel is not up yet");
        closing.stage = Stage::Verifying;
        assert_eq!(closing.lost(&seen(&busy, 9, true, false, ("sup", spawned))), None, "a verifying walk has no panel to protect");
        assert!(closing.lost(&seen("", 7, false, true, ("sup", spawned))).is_some(), "but it still ends with the pane");
    }
}
