//! Pane abstraction using ghostty_vt for terminal emulation
//!
//! A pane combines:
//! - A PTY process (optional - director pane is native)
//! - A ghostty_vt Terminal for state management
//! - Metadata (agent name, role, etc.)

#[cfg(unix)]
mod handoff;
#[cfg(unix)]
pub use handoff::{PaneHandoff, PtyHandoff};
mod snapshot;
mod style;
mod tests;

use crate::backend::{SupervisorLaunchConfig, WorkerLaunchConfig};
use crate::error::{Error, Result};
use crate::harness::SupervisorCli;
use crate::pane::style::{cell_style_to_ratatui, debug_log_enabled};
use crate::transport::{HarnessTransport, PtyTransport, TransportKind};
use crate::pty::{Pty, PtyConfig, PtyEvent, TeamsSpawnConfig};
pub use cas_factory_protocol::TerminalSnapshot;
use ghostty_vt::{CellStyle, Rgb, Terminal};
use ratatui::text::{Line, Span};
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

use cas_recording::{RecordingWriter, WriterConfig};

fn record_runtime_capabilities(cli: SupervisorCli, config: &PtyConfig) {
    if let Some(evidence) = cli.backend().runtime_capability_evidence(config) {
        tracing::info!(
            ?evidence,
            "Contextual Codex feature declarations; trust and native invocation are separate"
        );
    }
}

/// `Pane::mouse_modes` bit: X11 press/release reporting (`ESC [ ? 1000 h`).
const MOUSE_MODE_X11: u8 = 1 << 0;
/// `Pane::mouse_modes` bit: button-event (drag) reporting (`ESC [ ? 1002 h`).
const MOUSE_MODE_BUTTON: u8 = 1 << 1;
/// `Pane::mouse_modes` bit: any-event (motion) reporting (`ESC [ ? 1003 h`).
const MOUSE_MODE_ANY: u8 = 1 << 2;
/// `Pane::mouse_modes` bit: SGR extended coordinates (`ESC [ ? 1006 h`).
const MOUSE_MODE_SGR: u8 = 1 << 3;

/// How user input is classified for turn-submit side effects (cas-7f6f).
///
/// One explicit submit API across terminal, GUI, WebSocket, and relay surfaces.
/// Structured paste/drop never marks turn-in-flight even when CR/LF is embedded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserInputKind {
    /// Keyboard / keystroke stream. Lone CR/LF (or a multi-byte keystream
    /// chunk ending in CR/LF) marks a true prompt submit.
    KeyStream,
    /// One whole key the sender already knows, such as a command's Cancel or an
    /// Esc the attached terminal waited out: an Esc that ends it is the Esc key.
    Key,
    /// Bracketed paste, image drop, or other structured non-keyboard input.
    /// Never marks turn-in-flight.
    StructuredPaste,
}

/// Unique identifier for a pane
pub type PaneId = String;

/// The kind of pane
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PaneKind {
    /// Worker agent (Claude/Codex CLI)
    Worker,
    /// Supervisor agent (Claude/Codex CLI)
    Supervisor,
    /// Director (native TUI, no PTY)
    Director,
    /// Generic shell
    Shell,
}

impl PaneKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::Supervisor => "supervisor",
            Self::Director => "director",
            Self::Shell => "shell",
        }
    }
}

/// Backend for a pane — either a PTY (Claude/Codex interactive) or
/// none (director pane).
pub enum PaneBackend {
    /// No backend (director pane — rendered natively)
    None,
    /// PTY-based interactive terminal (Claude, Codex)
    Pty(Pty),
}

/// A dirty draft whose length the keystream cannot know (cas-062b).
const DRAFT_UNKNOWN: usize = usize::MAX;

/// How long an Esc that ends its input waits for the rest of a split key, reply or factory frame
/// before it is the Esc key. Every input route uses this one wait (cas-1837).
pub const LONE_ESC_WAIT: std::time::Duration = std::time::Duration::from_millis(25);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum ComposerEscapeState {
    #[default]
    Normal,
    Escape,
    /// An Esc that ended its chunk. It is the Esc key unless the next chunk arrives within
    /// [`LONE_ESC_WAIT`]; then it begins that chunk's sequence or meta key (cas-1837).
    SplitEscape,
    ControlSequence,
    /// Body of an OSC, DCS, SOS, PM or APC string (cas-71762).
    StringSequence,
    /// An Esc seen inside a string body; `\` ends it (ST).
    StringEscape,
}

/// The attached-client keystream parser: one state across chunks, resets and daemon handoffs, so
/// input split between packets counts as it would whole (cas-1837).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct ComposerParser {
    paste: crate::input_stream::BracketedPasteTracker,
    state: ComposerEscapeState,
    /// The draft before the open string, which a reply restores.
    before: usize,
    /// The open CSI's parameter and intermediate bytes.
    csi: Vec<u8>,
    /// The draft before the open bracketed paste and the bytes inside it so far. `None` inside a
    /// paste means the count was lost, so its end keeps the draft protected.
    paste_open: Option<(usize, usize)>,
    /// When the waiting Esc ended its chunk. A restored parser has none, so its Esc has waited.
    #[serde(skip)]
    escape_at: Option<std::time::Instant>,
}

/// What one complete CSI or SS3 sequence from an attached client does to the composer.
enum CsiEffect {
    /// A keyboard-protocol key, which acts as its legacy byte.
    Key(u8),
    /// A key that can move the cursor: arrows, Home, End, editing keys, mouse.
    Moves,
    /// A focus change or a reply to a terminal query, which types and moves nothing.
    Report,
}

fn csi_effect(params: &[u8], last: u8, harness: SupervisorCli) -> CsiEffect {
    if let Some(key) = keyboard_protocol_key(params, last) {
        return CsiEffect::Key(key);
    }
    if matches!(params.first(), Some(b'?' | b'>' | b'='))
        || matches!(last, b'R' | b'c' | b'n' | b't' | b'y')
        || (params.is_empty() && matches!(last, b'I' | b'O'))
        || sgr_wheel(params, last)
        || transcript_scroll(params, last, harness)
    {
        CsiEffect::Report
    } else {
        CsiEffect::Moves
    }
}

/// An SGR mouse wheel report (`CSI < 64;x;y M` up, `CSI < 65;x;y M` down, any modifier) scrolls
/// the transcript and leaves the composer as it was. Clicks and drags stay [`CsiEffect::Moves`].
fn sgr_wheel(params: &[u8], last: u8) -> bool {
    let Some(fields) = params.strip_prefix(b"<") else {
        return false;
    };
    let button = fields
        .split(|&byte| byte == b';')
        .next()
        .and_then(|field| std::str::from_utf8(field).ok()?.parse::<u8>().ok());
    matches!(last, b'M' | b'm') && button.is_some_and(|button| (64..128).contains(&button))
}

/// agy's key help binds Shift+Up and Shift+Down (`CSI 1;2 A`, `CSI 1;2 B`) to half-page transcript
/// scrolling, which leaves the composer as it was (cas-1837).
fn transcript_scroll(params: &[u8], last: u8, harness: SupervisorCli) -> bool {
    harness == SupervisorCli::Agy && params == b"1;2" && matches!(last, b'A' | b'B')
}

/// Longer CSI parameters than any key encoding are never decoded as a key.
const CSI_KEY_MAX: usize = 32;

/// The legacy byte of a kitty keyboard-protocol key (`CSI code;mods u`) or an xterm
/// modifyOtherKeys key (`CSI 27;mods;code ~`), when it has one. agy turns both on, so an attached
/// terminal sends Esc as `CSI 27 u`, Ctrl+U as `CSI 117;5 u` and keypad Enter as `CSI 57414 u`
/// (measured on agy 1.5.32, cas-1837).
fn keyboard_protocol_key(params: &[u8], last: u8) -> Option<u8> {
    if params.len() >= CSI_KEY_MAX {
        return None;
    }
    let text = std::str::from_utf8(params).ok()?;
    let mut fields = text.split(';').map(|field| field.split(':').next().unwrap_or_default());
    let (code, mods) = match last {
        b'u' => (fields.next()?, fields.next().unwrap_or("1")),
        b'~' => {
            if fields.next()? != "27" {
                return None;
            }
            let mods = fields.next()?;
            (fields.next()?, mods)
        }
        _ => return None,
    };
    let code: u32 = code.parse().ok()?;
    // Caps Lock and Num Lock change no key's meaning here.
    let mods = mods.parse::<u32>().ok()?.checked_sub(1)? & !0b1100_0000;
    match (code, mods) {
        (57414, 0) => Some(b'\r'),
        (0..=0x7f, 0) => u8::try_from(code).ok(),
        (0x61..=0x7a, 4) => u8::try_from(code & 0x1f).ok(),
        _ => None,
    }
}

impl ComposerParser {
    /// End a waiting Esc as the Esc key once it has waited `wait`. Returns whether it did.
    fn settle_escape(&mut self, wait: std::time::Duration) -> bool {
        let settled = self.state == ComposerEscapeState::SplitEscape
            && self.escape_at.is_none_or(|at| at.elapsed() >= wait);
        if settled {
            self.state = ComposerEscapeState::Normal;
        }
        settled
    }

    /// Feed one attached-client chunk to a `harness` composer holding `draft` characters. Returns the draft
    /// after it and whether an Enter outside a paste submitted it. A `whole` chunk ends no earlier
    /// than a key does, so an Esc that ends it is the Esc key.
    ///
    /// cas-062b: the draft is a character count while the cursor is known to
    /// sit at its end, so typing and then erasing it with Backspace leaves a
    /// clean composer. Anything that can move the cursor or insert unseen
    /// text (navigation within a draft, meta keys, editing controls, Tab,
    /// paste) makes the length unknown, which stays dirty until a submit or
    /// explicit clear, as before.
    fn feed(&mut self, mut draft: usize, data: &[u8], whole: bool, harness: SupervisorCli) -> (usize, bool) {
        use ComposerEscapeState as State;
        let mut submit = false;
        for &raw in data {
            let was_in_paste = self.paste.in_paste();
            if self.paste.feed_byte(raw) == crate::input_stream::StreamByteClass::Paste {
                self.state = State::Normal;
                if !was_in_paste {
                    self.paste_open = Some((draft, 0));
                    draft = DRAFT_UNKNOWN;
                } else if self.paste.in_paste() {
                    if let Some((_, pasted)) = self.paste_open.as_mut() {
                        *pasted += 1;
                    }
                } else if let Some((before, pasted)) = self.paste_open.take()
                    && pasted + 1 == crate::input_stream::PASTE_END.len()
                {
                    draft = before;
                }
                continue;
            }

            let byte = match self.state {
                State::Escape | State::SplitEscape => match raw {
                    b'[' | b'O' => {
                        self.state = State::ControlSequence;
                        self.csi.clear();
                        continue;
                    }
                    // cas-71762: a terminal's reply to a harness query (the
                    // XTVERSION probe, an OSC colour report) is a string, not
                    // typing. Without this it fell to the meta-key arm below
                    // and left an empty composer dirty until the next Enter.
                    b']' | b'P' | b'X' | b'^' | b'_' => {
                        self.state = State::StringSequence;
                        self.before = draft;
                        continue;
                    }
                    0x1b => {
                        draft = 0;
                        self.state = State::Escape;
                        continue;
                    }
                    // Esc and a key read together is a meta key (Alt+B moves
                    // the cursor a word left), not a clear.
                    0x20..=0x7f => {
                        draft = DRAFT_UNKNOWN;
                        self.state = State::Normal;
                        continue;
                    }
                    _ => {
                        // The preceding Esc was standalone. Apply its clear
                        // before classifying the current non-sequence byte.
                        draft = 0;
                        self.state = State::Normal;
                        raw
                    }
                },
                State::ControlSequence => {
                    if (0x20..=0x3f).contains(&raw) {
                        if self.csi.len() < CSI_KEY_MAX {
                            self.csi.push(raw);
                        }
                        continue;
                    }
                    self.state = State::Normal;
                    if !(0x40..=0x7e).contains(&raw) {
                        // A control or non-ASCII byte cannot continue the sequence: it ends it and acts.
                        raw
                    } else {
                        match csi_effect(&self.csi, raw, harness) {
                            // An encoded Esc is a whole standalone Esc: it clears.
                            CsiEffect::Key(0x1b) => {
                                draft = 0;
                                continue;
                            }
                            CsiEffect::Key(key) => key,
                            // Navigation never creates a draft (cas-0b64), but
                            // inside one it moves the cursor off the end.
                            CsiEffect::Moves => {
                                if draft != 0 {
                                    draft = DRAFT_UNKNOWN;
                                }
                                continue;
                            }
                            CsiEffect::Report => continue,
                        }
                    }
                }
                State::StringSequence | State::StringEscape => {
                    let after_esc = self.state == State::StringEscape;
                    if matches!(raw, b'\r' | b'\n' | 0x03 | 0x15) {
                        // Not a reply: Enter, Ctrl+C or Ctrl+U abandons the string and acts.
                        self.state = State::Normal;
                        raw
                    } else {
                        self.state = match raw {
                            0x07 => State::Normal,
                            b'\\' if after_esc => State::Normal,
                            0x1b => State::StringEscape,
                            _ => State::StringSequence,
                        };
                        if self.state == State::Normal {
                            draft = self.before;
                        }
                        continue;
                    }
                }
                State::Normal => raw,
            };

            match byte {
                b'\r' | b'\n' => {
                    draft = 0;
                    submit = true;
                }
                // Defer deciding whether Esc is standalone until the next
                // byte so a complete CSI/SS3 sequence does not clear or dirty
                // the composer.
                0x1b => self.state = State::Escape,
                // The two common line-clear/cancel controls.
                0x03 | 0x15 => draft = 0,
                // Backspace erases the character before the cursor, which is
                // the end of a known draft; an empty composer has none.
                0x08 | 0x7f => {
                    if draft != DRAFT_UNKNOWN {
                        draft = draft.saturating_sub(1);
                    }
                }
                // Printable ASCII and the lead byte of each UTF-8 character.
                0x20..=0x7e | 0xc0..=0xff => {
                    if draft != DRAFT_UNKNOWN {
                        draft += 1;
                    }
                }
                // UTF-8 continuation bytes belong to the counted lead byte.
                0x80..=0xbf => {}
                // Tab completion, yank, stash restore, undo and image paste
                // can insert text even into an empty composer.
                b'\t' | 0x13 | 0x16 | 0x19 | 0x1f => draft = DRAFT_UNKNOWN,
                // Other controls (Ctrl+A, Ctrl+W, ...) move or edit within a
                // draft but do not create one.
                _ => {
                    if draft != 0 {
                        draft = DRAFT_UNKNOWN;
                    }
                }
            }
        }

        match self.state {
            State::Escape if whole => {
                draft = 0;
                self.state = State::Normal;
            }
            // A chunk-final Esc may begin a sequence split across chunks, so the draft stays
            // protected until the next chunk or the wait shows it was the Esc key.
            State::Escape => {
                self.state = State::SplitEscape;
                self.escape_at = Some(std::time::Instant::now());
            }
            // An unterminated string is not a reply we can vouch for yet: protect
            // the composer until it ends, as before cas-71762.
            State::StringSequence | State::StringEscape => draft = DRAFT_UNKNOWN,
            _ => {}
        }
        (draft, submit)
    }
}

/// Physical completion of an injected payload AND its submit CR.
/// This says nothing about whether the harness started a turn.
#[derive(Debug, Clone, Default)]
pub struct PayloadWrite(std::sync::Arc<std::sync::Mutex<InjectWriteState>>);

#[derive(Debug, Default)]
struct InjectWriteState {
    payload: Option<std::result::Result<(), String>>,
    submit: Option<std::result::Result<(), String>>,
    submitted_at: Option<(std::time::Instant, std::time::SystemTime)>,
}

impl PayloadWrite {
    fn payload_finished(&self, result: std::result::Result<(), String>) {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).payload = Some(result);
    }

    fn submit_finished(&self, result: std::result::Result<(), String>) {
        let mut state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        state.submitted_at = result
            .is_ok()
            .then(|| (std::time::Instant::now(), std::time::SystemTime::now()));
        state.submit = Some(result);
    }

    /// When the submit CR reached the PTY, on the monotonic and wall clocks; `None` while it is
    /// pending or after it failed.
    pub fn submitted_at(&self) -> Option<(std::time::Instant, std::time::SystemTime)> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).submitted_at
    }

    /// Pending until both writes finish; either physical failure is reported.
    pub fn result(&self) -> Option<std::result::Result<(), String>> {
        let state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(Err(error)) = &state.payload {
            return Some(Err(format!("payload write failed: {error}")));
        }
        if let Some(Err(error)) = &state.submit {
            return Some(Err(format!("submit write failed: {error}")));
        }
        match (&state.payload, &state.submit) {
            (Some(Ok(())), Some(Ok(()))) => Some(Ok(())),
            _ => None,
        }
    }
}

/// A pane in the multiplexer
pub struct Pane {
    /// Unique identifier (usually agent name)
    id: PaneId,
    /// What kind of pane
    kind: PaneKind,
    /// The ghostty_vt terminal (handles escape sequences, cursor, colors)
    pub(crate) terminal: Terminal,
    /// Process backend
    backend: PaneBackend,
    /// Whether this pane has focus
    focused: bool,
    /// Title for display
    title: String,
    /// Color for the pane border (hex)
    color: Option<String>,
    /// Whether the process has exited
    exited: bool,
    /// Exit code if exited
    exit_code: Option<i32>,
    /// Signal name if exited due to a signal
    exit_signal: Option<String>,
    /// Terminal dimensions
    pub(crate) rows: u16,
    pub(crate) cols: u16,
    /// Optional recording writer for session capture
    recorder: Option<Arc<Mutex<RecordingWriter>>>,
    handoff_recording_path: Option<PathBuf>,
    /// Whether the user has scrolled up from the bottom
    user_scrolled: bool,
    /// Number of new output lines received while user was scrolled up
    new_lines_below: u32,
    /// Reusable scratch buffer for drain_output (avoids 65KB alloc per poll)
    drain_buf: Vec<u8>,
    /// Total bytes of output received from the process (for readiness detection)
    total_bytes_received: u64,
    /// When this pane was created (for startup grace period)
    created_at: std::time::Instant,
    /// Latched by [`Self::role_loaded`]; the marker may scroll away or be covered.
    role_seen: std::sync::atomic::AtomicBool,
    /// Grok-authoritative in-flight turn flag (cas-7f6f).
    ///
    /// Set at control points that start a turn (true prompt submit / inject via
    /// [`UserInputKind::KeyStream`]); cleared on cancel (`break_turn` /
    /// `interrupt`) or authoritative harness completion
    /// ([`Self::mark_turn_completed`] from Grok `events.jsonl` `turn_ended`).
    ///
    /// Claude and Codex expose no normal-completion event to the mux. For those
    /// harnesses this remains set after a normally completed turn, so it only
    /// means "a submit occurred since the last explicit clear" and MUST NOT be
    /// used as a busy/idle signal. Production reads are scoped to Grok.
    /// Not set by output redraws, paste/drop, or generic SGR clicks.
    /// Not cleared by PTY quiet timers (long tool waits stay in-flight).
    turn_in_flight: std::sync::atomic::AtomicBool,
    /// Harness session id (`CAS_SESSION_ID` / Grok `--session-id`).
    /// Used to locate `~/.grok/sessions/*/<id>/events.jsonl` for turn completion.
    harness_session_id: std::sync::Mutex<Option<String>>,
    /// Byte offset into the harness events file when the current turn started.
    /// Only events after this offset can complete the turn.
    turn_events_byte_offset: std::sync::Mutex<Option<u64>>,
    /// Test/override path for harness events (skips session-id lookup).
    harness_events_path_override: std::sync::Mutex<Option<PathBuf>>,
    /// Whether the inner process is currently in alt-screen mode.
    ///
    /// Tracked by watching for DEC private mode set/reset sequences in `feed()`:
    /// - Enter: ESC [ ? 1049 h  /  ESC [ ? 1047 h  /  ESC [ ? 47 h
    /// - Exit:  ESC [ ? 1049 l  /  ESC [ ? 1047 l  /  ESC [ ? 47 l
    ///
    /// Used by the factory UI to decide whether wheel events should be
    /// forwarded to the inner process (alt-screen, no scrollback) or handled
    /// by `Pane::scroll` (normal screen, scrollback available).
    in_alt_screen: bool,
    /// DEC mouse-reporting modes the inner process has enabled, as
    /// [`MOUSE_MODE_X11`] / [`MOUSE_MODE_BUTTON`] / [`MOUSE_MODE_ANY`] /
    /// [`MOUSE_MODE_SGR`] bits, tracked by the same `feed()` scan as
    /// `in_alt_screen` (cas-4cd6).
    ///
    /// Claude Code's fullscreen TUI enables `?1000h ?1002h ?1003h ?1006h` and
    /// draws clickable controls (the diff sidebar's ✕). The factory forwards
    /// clicks into a focused pane only when the child asked for SGR mouse
    /// reports, so plain shells and non-mouse TUIs never receive raw SGR bytes.
    mouse_modes: u8,
    /// Whether this pane has ever received an OSC 8 hyperlink sequence.
    has_hyperlinks: bool,
    /// Partial DEC private mode sequence carried over from the previous `feed()` chunk.
    ///
    /// PTY output arrives in arbitrary-sized chunks; a DEC escape sequence such as
    /// `ESC [ ? 1049 h` can be split across two consecutive reads.  Keeping up to
    /// `PARTIAL_ESC_CAP` (16) bytes of a trailing partial sequence and prepending
    /// them to the next chunk means `update_alt_screen` always sees whole sequences.
    partial_esc: Vec<u8>,
    /// Partial OSC 8 introducer carried over from the previous `feed()` chunk.
    partial_osc8: Vec<u8>,
    /// Interactive harness for this pane (Claude / Codex / Grok).
    ///
    /// Drives harness-aware turn cancel via [`Pane::break_turn`] (cas-7f6f).
    /// Shell and director panes default to [`SupervisorCli::Claude`] (Esc is a
    /// harmless no-op on bare shells).
    harness: SupervisorCli,
    /// How prompts and cancels reach that harness.
    transport: &'static dyn HarnessTransport,
    /// The keystream parser, with the streaming bracketed-paste tracker for submit
    /// detection (cas-4b99): split `\x1b[200~` / `\x1b[201~` packets never let
    /// embedded CR/LF inside a paste mark turn-in-flight. StructuredPaste does not
    /// advance it.
    composer: std::sync::Mutex<ComposerParser>,
    /// How long a keystream Esc waits before it is the Esc key: [`LONE_ESC_WAIT`].
    escape_wait: std::time::Duration,
    /// Whether an attached operator has unsubmitted input in this pane's
    /// composer (cas-1a4d).
    ///
    /// Sticky after printable input/paste until a true submit or an explicit
    /// clear/cancel. Panes that never receive attached-client input remain
    /// clean, preserving immediate worker-to-worker injection.
    composer_dirty: std::sync::atomic::AtomicBool,
    /// A daemon walk is driving one of the harness's own panels with keys, so
    /// nothing else may be typed into this pane until it ends.
    panel_hold: std::sync::atomic::AtomicBool,
    /// A client that could type here sent part of a key or factory frame, so its input is still on
    /// the way. The daemon releases it when the rest arrives or, at its limit, retires the client.
    input_hold: std::sync::atomic::AtomicBool,
    /// Counts input delivered for an attached client; the daemon's own panel keys
    /// never move it, so a walk can tell that someone else typed.
    input_seq: std::sync::atomic::AtomicU64,
    /// Characters in a dirty draft typed with the cursor at its end, or
    /// [`DRAFT_UNKNOWN`] (cas-062b).
    draft_chars: std::sync::atomic::AtomicUsize,
    /// A CAS-injected payload has been written and its delayed submit CR has
    /// not completed yet. A second injection during this window would merge
    /// both payloads into one harness turn (cas-eacc).
    inject_submit_pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Pane {
    /// Create a new pane with a specific backend.
    fn new_with_backend(
        id: impl Into<String>,
        title: impl Into<String>,
        kind: PaneKind,
        backend: PaneBackend,
        rows: u16,
        cols: u16,
        harness: SupervisorCli,
    ) -> Result<Self> {
        let id = id.into();
        let mut terminal = Terminal::new(rows, cols).map_err(|e| Error::terminal(e.to_string()))?;
        terminal.set_default_colors(Rgb { r: 0, g: 0, b: 0 }, Rgb { r: 0, g: 0, b: 0 });
        Ok(Self {
            title: title.into(),
            id,
            kind,
            terminal,
            backend,
            focused: false,
            color: None,
            exited: false,
            exit_code: None,
            exit_signal: None,
            rows,
            cols,
            recorder: None,
            handoff_recording_path: None,
            user_scrolled: false,
            new_lines_below: 0,
            drain_buf: Vec::with_capacity(65536),
            total_bytes_received: 0,
            created_at: std::time::Instant::now(),
            role_seen: std::sync::atomic::AtomicBool::new(false),
            turn_in_flight: std::sync::atomic::AtomicBool::new(false),
            harness_session_id: std::sync::Mutex::new(None),
            turn_events_byte_offset: std::sync::Mutex::new(None),
            harness_events_path_override: std::sync::Mutex::new(None),
            in_alt_screen: false,
            mouse_modes: 0,
            has_hyperlinks: false,
            partial_esc: Vec::new(),
            partial_osc8: Vec::new(),
            harness,
            transport: &PtyTransport,
            escape_wait: LONE_ESC_WAIT,
            composer: std::sync::Mutex::new(ComposerParser::default()),
            composer_dirty: std::sync::atomic::AtomicBool::new(false),
            panel_hold: std::sync::atomic::AtomicBool::new(false),
            input_hold: std::sync::atomic::AtomicBool::new(false),
            input_seq: std::sync::atomic::AtomicU64::new(0),
            draft_chars: std::sync::atomic::AtomicUsize::new(0),
            inject_submit_pending: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    /// Create a new pane with a PTY
    pub fn with_pty(
        id: impl Into<String>,
        kind: PaneKind,
        pty: Pty,
        rows: u16,
        cols: u16,
        harness: SupervisorCli,
    ) -> Result<Self> {
        let id_str: String = id.into();
        Self::new_with_backend(
            id_str.clone(),
            id_str,
            kind,
            PaneBackend::Pty(pty),
            rows,
            cols,
            harness,
        )
    }

    /// Create a director pane (no PTY)
    pub fn director(id: impl Into<String>, rows: u16, cols: u16) -> Result<Self> {
        let id_str: String = id.into();
        Self::new_with_backend(
            id_str,
            "Director",
            PaneKind::Director,
            PaneBackend::None,
            rows,
            cols,
            SupervisorCli::Claude,
        )
    }

    /// Create a shell pane running the user's default shell (or a specific command).
    pub fn shell(
        name: &str,
        cwd: PathBuf,
        shell_command: Option<&str>,
        rows: u16,
        cols: u16,
    ) -> Result<Self> {
        let shell = shell_command
            .map(|s| s.to_string())
            .unwrap_or_else(|| std::env::var("SHELL").unwrap_or_else(|_| "bash".to_string()));

        let config = PtyConfig {
            command: shell,
            args: vec![],
            cwd: Some(cwd),
            env: vec![],
            env_remove: vec![],
            rows,
            cols,
        };
        let pty = Pty::spawn(name, config)?;
        // Shell has no agent harness; Claude cancel-key (Esc) is a no-op on shells.
        Self::with_pty(
            name,
            PaneKind::Shell,
            pty,
            rows,
            cols,
            SupervisorCli::Claude,
        )
    }

    /// Build the `PtyConfig` that `worker()` would spawn, without actually
    /// spawning a process. Used by `Mux::factory_pane_configs` and tests.
    #[allow(clippy::too_many_arguments)]
    pub fn build_worker_config(
        name: &str,
        cwd: PathBuf,
        cas_root: Option<&PathBuf>,
        supervisor_name: &str,
        supervisor_cli: SupervisorCli,
        cli: SupervisorCli,
        model: Option<&str>,
        effort: Option<&str>,
        config_dir: Option<&str>,
        config_dir_source: Option<&str>,
        secure_storage_dir: Option<Option<&str>>,
        teams: Option<&TeamsSpawnConfig>,
        // `active_workers`: workers already running plus the one being
        // spawned, used to derate this worker's `CARGO_BUILD_JOBS`
        // (cas-4614, GH #107). `None` leaves the constructors' conservative
        // default in place.
        active_workers: Option<usize>,
    ) -> PtyConfig {
        cli.backend().build_worker_config(WorkerLaunchConfig {
            name,
            cwd,
            cas_root,
            supervisor_name,
            supervisor_cli,
            model,
            effort,
            config_dir,
            config_dir_source,
            secure_storage_dir,
            teams,
            active_workers,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn worker(
        name: &str,
        cwd: PathBuf,
        cas_root: Option<&PathBuf>,
        supervisor_name: &str,
        supervisor_cli: SupervisorCli,
        cli: SupervisorCli,
        model: Option<&str>,
        effort: Option<&str>,
        config_dir: Option<&str>,
        config_dir_source: Option<&str>,
        secure_storage_dir: Option<Option<&str>>,
        rows: u16,
        cols: u16,
        teams: Option<&TeamsSpawnConfig>,
        factory_session: Option<&str>,
        active_workers: Option<usize>,
    ) -> Result<Self> {
        Self::worker_with_startup_prompt(
            name,
            cwd,
            cas_root,
            supervisor_name,
            supervisor_cli,
            cli,
            model,
            effort,
            config_dir,
            config_dir_source,
            secure_storage_dir,
            rows,
            cols,
            teams,
            factory_session,
            None,
            active_workers,
            None,
            |_| Ok(()),
        )
    }

    /// Spawn a worker whose first turn is the assignment CAS prepared.
    #[allow(clippy::too_many_arguments)]
    pub fn worker_with_startup_prompt(
        name: &str,
        cwd: PathBuf,
        cas_root: Option<&PathBuf>,
        supervisor_name: &str,
        supervisor_cli: SupervisorCli,
        cli: SupervisorCli,
        model: Option<&str>,
        effort: Option<&str>,
        config_dir: Option<&str>,
        config_dir_source: Option<&str>,
        secure_storage_dir: Option<Option<&str>>,
        rows: u16,
        cols: u16,
        teams: Option<&TeamsSpawnConfig>,
        factory_session: Option<&str>,
        lane: Option<&str>,
        active_workers: Option<usize>,
        startup_prompt: Option<&str>,
        before_spawn: impl FnOnce(Option<&str>) -> std::io::Result<()>,
    ) -> Result<Self> {
        let transport = crate::transport::configured(cas_root.map(PathBuf::as_path), cli)?;
        transport.prepare_workdir(cli, &cwd, config_dir)?;
        cli.backend().prepare_worker_catalog(&cwd);
        let mut config = Self::build_worker_config(
            name,
            cwd,
            cas_root,
            supervisor_name,
            supervisor_cli,
            cli,
            model,
            effort,
            config_dir,
            config_dir_source,
            secure_storage_dir,
            teams,
            active_workers,
        );
        crate::gateway::ensure_served(&config, cli.backend().name())?;
        cli.backend().settle_launch(&mut config)?;
        if let Some(prompt) = startup_prompt {
            config.set_worker_startup_prompt(cli.backend().name(), prompt);
        }
        transport.prepare(cli, &mut config)?;
        push_factory_session_env(&mut config, cli, factory_session);
        push_factory_lane_env(&mut config, lane);
        record_runtime_capabilities(cli, &config);
        let session_id = cas_session_id_from_config(&config);
        before_spawn(session_id.as_deref())?;
        let pty = Pty::spawn(name, config)?;
        let pane = Self::with_pty(name, PaneKind::Worker, pty, rows, cols, cli)?
            .with_transport(transport);
        if let Some(sid) = session_id {
            pane.set_harness_session_id(sid);
        }
        Ok(pane)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_supervisor_config_with_gateway_requirement(
        name: &str,
        cwd: PathBuf,
        cas_root: Option<&PathBuf>,
        cli: SupervisorCli,
        worker_cli: SupervisorCli,
        worker_names: &[String],
        model: Option<&str>,
        effort: Option<&str>,
        teams: Option<&TeamsSpawnConfig>,
        require_gateway: bool,
    ) -> PtyConfig {
        let mut config = cli.backend().build_supervisor_config(SupervisorLaunchConfig {
            name,
            cwd,
            cas_root,
            worker_cli,
            worker_names,
            model,
            effort,
            teams,
        });
        crate::gateway::apply_supervisor(&mut config, cas_root, name, require_gateway);
        config
    }

    /// Build the `PtyConfig` that `supervisor()` would spawn, without actually
    /// spawning a process. Used by `Mux::factory_pane_configs` and tests.
    #[allow(clippy::too_many_arguments)]
    pub fn build_supervisor_config(
        name: &str,
        cwd: PathBuf,
        cas_root: Option<&PathBuf>,
        cli: SupervisorCli,
        worker_cli: SupervisorCli,
        worker_names: &[String],
        model: Option<&str>,
        effort: Option<&str>,
        teams: Option<&TeamsSpawnConfig>,
    ) -> PtyConfig {
        Self::build_supervisor_config_with_gateway_requirement(
            name,
            cwd,
            cas_root,
            cli,
            worker_cli,
            worker_names,
            model,
            effort,
            teams,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn supervisor_with_gateway_requirement(
        name: &str,
        cwd: PathBuf,
        cas_root: Option<&PathBuf>,
        rows: u16,
        cols: u16,
        cli: SupervisorCli,
        worker_cli: SupervisorCli,
        worker_names: &[String],
        model: Option<&str>,
        effort: Option<&str>,
        teams: Option<&TeamsSpawnConfig>,
        factory_session: Option<&str>,
        require_gateway: bool,
        resume_opencode: Option<&str>,
    ) -> Result<(Self, bool)> {
        let transport = crate::transport::configured(cas_root.map(PathBuf::as_path), cli)?;
        transport.prepare_workdir(cli, &cwd, None)?;
        let mut config = Self::build_supervisor_config_with_gateway_requirement(
            name,
            cwd,
            cas_root,
            cli,
            worker_cli,
            worker_names,
            model,
            effort,
            teams,
            require_gateway,
        );
        if let Some(id) = resume_opencode {
            config.resume_opencode_session(id);
        }
        crate::gateway::ensure_served(&config, cli.backend().name())?;
        cli.backend().settle_launch(&mut config)?;
        let gateway_routed = crate::gateway::is_gateway_routed(&config);
        transport.prepare(cli, &mut config)?;
        push_factory_session_env(&mut config, cli, factory_session);
        record_runtime_capabilities(cli, &config);
        let session_id = cas_session_id_from_config(&config);
        let pty = Pty::spawn(name, config)?;
        let pane = Self::with_pty(name, PaneKind::Supervisor, pty, rows, cols, cli)?
            .with_transport(transport);
        if let Some(sid) = session_id {
            pane.set_harness_session_id(sid);
        }
        Ok((pane, gateway_routed))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn supervisor(
        name: &str,
        cwd: PathBuf,
        cas_root: Option<&PathBuf>,
        rows: u16,
        cols: u16,
        cli: SupervisorCli,
        worker_cli: SupervisorCli,
        worker_names: &[String],
        model: Option<&str>,
        effort: Option<&str>,
        teams: Option<&TeamsSpawnConfig>,
        factory_session: Option<&str>,
    ) -> Result<Self> {
        Self::supervisor_with_gateway_requirement(
            name,
            cwd,
            cas_root,
            rows,
            cols,
            cli,
            worker_cli,
            worker_names,
            model,
            effort,
            teams,
            factory_session,
            false,
            None,
        )
        .map(|(pane, _)| pane)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    pub fn kind(&self) -> &PaneKind {
        &self.kind
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
    }

    pub fn color(&self) -> Option<&str> {
        self.color.as_deref()
    }

    pub fn set_color(&mut self, color: impl Into<String>) {
        self.color = Some(color.into());
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }

    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }

    pub fn has_exited(&self) -> bool {
        self.exited
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }

    pub fn exit_signal(&self) -> Option<&str> {
        self.exit_signal.as_deref()
    }

    pub fn size(&self) -> (u16, u16) {
        (self.rows, self.cols)
    }

    /// The kernel window size of this pane's PTY as `(rows, cols)`, or `None`
    /// for a PTY-less pane or when the query fails. Unlike [`Pane::size`],
    /// which is bookkeeping, this is what the child process sees (cas-06a2).
    pub fn pty_winsize(&self) -> Option<(u16, u16)> {
        match &self.backend {
            PaneBackend::Pty(pty) => pty.winsize().ok(),
            PaneBackend::None => None,
        }
    }

    pub fn cursor_position(&self) -> (u16, u16) {
        self.terminal.cursor_position()
    }

    pub fn cursor_state(&self) -> ghostty_vt::CursorState {
        self.terminal.cursor_state()
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        if debug_log_enabled() {
            tracing::debug!(
                "Pane {}: resize from {}x{} to {}x{}",
                self.id,
                self.rows,
                self.cols,
                rows,
                cols
            );
        }
        self.terminal.resize(rows, cols).map_err(|e| {
            tracing::warn!("Pane {}: terminal.resize failed: {}", self.id, e);
            Error::terminal(e.to_string())
        })?;
        self.rows = rows;
        self.cols = cols;
        match &self.backend {
            PaneBackend::Pty(pty) => pty.resize(rows, cols)?,
            PaneBackend::None => {}
        }
        Ok(())
    }

    /// Maximum bytes kept in the partial-escape carry buffer.
    const PARTIAL_ESC_CAP: usize = 16;

    /// Scan `data` for DEC private mode sequences that toggle the alternate
    /// screen buffer and return the updated `in_alt_screen` state.
    ///
    /// Handles:
    /// - ESC [ ? 1049 h/l  (save-cursor + enter/leave alt-screen — most common)
    /// - ESC [ ? 1047 h/l  (use alternate screen buffer)
    /// - ESC [ ? 47 h/l    (older xterm alternate screen)
    ///
    /// This is a fast forward scan; only the *last* matching sequence in the
    /// data wins, which is correct: if a pane enters and exits alt-screen in
    /// the same chunk, the final state is what matters.
    ///
    /// NOTE: `data` may already have a partial sequence prepended by `feed()`
    /// (via `partial_esc`), so this function is kept pure (no `&self`) and the
    /// caller manages the carry buffer.
    fn update_alt_screen(data: &[u8], current: bool) -> bool {
        Self::update_dec_modes(data, current, 0).0
    }

    /// Scan `data` for DEC private mode set/reset sequences and return the
    /// updated `(in_alt_screen, mouse_modes)` pair.
    ///
    /// Alt-screen keeps its historical first-parameter-only semantics (see
    /// [`Self::update_alt_screen`]). Mouse-reporting modes (1000 / 1002 /
    /// 1003 / 1006) are applied for **every** `;`-separated parameter, so both
    /// `ESC[?1000h ESC[?1006h` and `ESC[?1000;1006h` register (cas-4cd6).
    fn update_dec_modes(data: &[u8], current_alt: bool, current_mouse: u8) -> (bool, u8) {
        let mut state = current_alt;
        let mut mouse = current_mouse;
        let mut i = 0;
        while i < data.len() {
            // Fast-path: skip directly to the next ESC byte using SIMD memchr.
            // Typical PTY output (Claude Code, factory worker streams) is dense
            // ASCII with ~1 ESC per 50-200 bytes — this turns the steady-state
            // cost of the scanner from O(n) byte-by-byte into O(n/16) SIMD.
            //
            // Semantics-preserving: every byte that is not 0x1b would otherwise
            // hit the `data[i] != 0x1b => i += 1; continue;` branch, so jumping
            // straight to the next ESC is observationally identical.
            match memchr::memchr(0x1b, &data[i..]) {
                Some(off) => i += off,
                None => break,
            }
            // i now points at an ESC byte. Re-run the existing structural checks.
            if i + 1 >= data.len() || data[i + 1] != b'[' {
                i += 1;
                continue;
            }
            if i + 2 >= data.len() || data[i + 2] != b'?' {
                i += 1;
                continue;
            }
            // Scan past digits for the (first) parameter value.
            let param_start = i + 3;
            let mut j = param_start;
            while j < data.len() && data[j].is_ascii_digit() {
                j += 1;
            }
            if j >= data.len() || j == param_start {
                // Either truncated (j >= data.len()) or no digits — skip.
                i += 1;
                continue;
            }
            // Snapshot the first parameter before we (optionally) walk past
            // ECMA-48 §5.4.2 sub-parameters / additional CSI parameters.
            let param_end = j;
            // ECMA-48 §5.4.2: parameters may carry sub-parameters separated
            // by `:`, and multiple parameters may be joined by `;`. xterm
            // emitters routinely produce e.g. `\x1b[?1049;1h`. We don't
            // interpret the trailing parameters, but we must walk past any
            // run of `[0-9;:]` so the final byte check sees `h`/`l` rather
            // than the separator. (cas-e0b9 fix.)
            if j < data.len() && (data[j] == b';' || data[j] == b':') {
                while j < data.len()
                    && (data[j].is_ascii_digit() || data[j] == b';' || data[j] == b':')
                {
                    j += 1;
                }
                if j >= data.len() {
                    // Sequence is truncated mid-parameter — leave it for the
                    // next chunk via the carry buffer. Skip to next ESC.
                    i += 1;
                    continue;
                }
            }
            let final_byte = data[j];
            // Only care about h (set) or l (reset).
            if final_byte != b'h' && final_byte != b'l' {
                i += 1;
                continue;
            }
            // Parse the first parameter (ASCII digits only, bounded length —
            // safe). Sub-parameters/additional parameters are ignored: per
            // xterm semantics, the leading mode value is what controls the
            // alt-screen toggle.
            let param: u32 = data[param_start..param_end].iter().fold(0u32, |acc, &b| {
                acc.wrapping_mul(10).wrapping_add((b - b'0') as u32)
            });
            match (param, final_byte) {
                (47 | 1047 | 1049, b'h') => state = true,
                (47 | 1047 | 1049, b'l') => state = false,
                _ => {}
            }
            // Mouse-reporting modes: every `;`-separated parameter counts;
            // `:` sub-parameters belong to the preceding parameter and are
            // skipped.
            for chunk in data[param_start..j].split(|&b| b == b';') {
                let lead = chunk.split(|&b| b == b':').next().unwrap_or(&[]);
                if lead.is_empty() || lead.len() > 5 {
                    continue;
                }
                let value: u32 = lead
                    .iter()
                    .fold(0u32, |acc, &b| acc * 10 + (b - b'0') as u32);
                let bit = match value {
                    1000 => MOUSE_MODE_X11,
                    1002 => MOUSE_MODE_BUTTON,
                    1003 => MOUSE_MODE_ANY,
                    1006 => MOUSE_MODE_SGR,
                    _ => continue,
                };
                if final_byte == b'h' {
                    mouse |= bit;
                } else {
                    mouse &= !bit;
                }
            }
            i = j + 1;
        }
        (state, mouse)
    }

    /// Bench-only re-export of `update_alt_screen`.
    ///
    /// Bench harnesses live outside the lib crate and only see `pub` items, so
    /// this thin wrapper exposes the otherwise-private scanner without
    /// widening the public surface. Not intended for production callers.
    #[doc(hidden)]
    pub fn update_alt_screen_for_bench(data: &[u8], current: bool) -> bool {
        Self::update_alt_screen(data, current)
    }

    /// Return the trailing bytes of `data` that look like the start of a DEC
    /// private mode sequence (i.e., `ESC`, `ESC [`, `ESC [ ?`, or
    /// `ESC [ ? {digits…}`), capped at `PARTIAL_ESC_CAP` bytes.
    ///
    /// This is called after `update_alt_screen` so that if `data` ends mid-
    /// sequence the carry buffer is populated and the next `feed()` call sees
    /// the whole sequence.
    fn trailing_dec_partial(data: &[u8]) -> Vec<u8> {
        let cap = Self::PARTIAL_ESC_CAP;
        // Walk backwards from the end looking for a lone ESC that could start
        // an incomplete DEC sequence.  We only care about the last up-to-cap bytes.
        let search_start = data.len().saturating_sub(cap);
        let slice = &data[search_start..];

        // Find the last ESC (0x1b) in the slice.
        let esc_pos = match slice.iter().rposition(|&b| b == 0x1b) {
            Some(p) => p,
            None => return Vec::new(),
        };

        let tail = &slice[esc_pos..];

        // Check whether the tail matches the prefix of a DEC private mode sequence.
        // Pattern: ESC [ ? {digits…}   — any strict prefix is "partial".
        // `;` and `:` are also accepted in the parameter body to keep ECMA-48
        // sub-parameter sequences (e.g. `ESC [ ? 1049 ; 1 h`) intact when the
        // chunk boundary lands inside the parameters. (cas-e0b9 fix.)
        let is_partial = match tail {
            // Bare ESC at end
            [0x1b] => true,
            // ESC [
            [0x1b, b'['] => true,
            // ESC [ ?
            [0x1b, b'[', b'?'] => true,
            // ESC [ ? {digits / sub-param separators…} — no terminator yet
            [0x1b, b'[', b'?', rest @ ..]
                if !rest.is_empty()
                    && rest
                        .iter()
                        .all(|b| b.is_ascii_digit() || *b == b';' || *b == b':') =>
            {
                true
            }
            _ => false,
        };

        if is_partial {
            tail.to_vec()
        } else {
            Vec::new()
        }
    }

    /// Whether the inner process is currently in alt-screen (alternate buffer) mode.
    ///
    /// When `true`, the pane's ghostty_vt scrollback is empty — scrolling the
    /// viewport is a no-op. Wheel events should be forwarded to the inner process
    /// as arrow-key input so it can scroll its own transcript.
    pub fn is_in_alt_screen(&self) -> bool {
        self.in_alt_screen
    }

    /// Whether the inner process asked for SGR-encoded mouse click reports:
    /// a press-reporting mode (`?1000`, `?1002` or `?1003`) plus SGR
    /// encoding (`?1006`) are both set (cas-4cd6).
    ///
    /// When `true`, forwarding `ESC [ < 0 ; col ; row M/m` into the pane is
    /// what the child expects; Claude Code's fullscreen diff sidebar ✕ is
    /// closed this way. When `false` the child would see SGR bytes as typed
    /// input, so the factory must not forward clicks.
    pub fn wants_sgr_mouse_clicks(&self) -> bool {
        self.mouse_modes & (MOUSE_MODE_X11 | MOUSE_MODE_BUTTON | MOUSE_MODE_ANY) != 0
            && self.mouse_modes & MOUSE_MODE_SGR != 0
    }

    pub fn has_hyperlinks(&self) -> bool {
        self.has_hyperlinks
    }

    fn contains_osc8_introducer(data: &[u8]) -> bool {
        data.windows(4).any(|window| window == b"\x1b]8;")
    }

    fn update_hyperlink_presence(&mut self, data: &[u8]) {
        if self.has_hyperlinks {
            return;
        }

        // Scan the carried tail together with the new chunk, and carry the
        // tail of the COMBINED buffer — carrying from `data` alone loses
        // introducer bytes when a link is split across 3+ tiny feeds.
        let mut scan_buf = std::mem::take(&mut self.partial_osc8);
        scan_buf.extend_from_slice(data);
        self.has_hyperlinks = Self::contains_osc8_introducer(&scan_buf);

        if !self.has_hyperlinks {
            let keep = scan_buf.len().min(3);
            scan_buf.drain(..scan_buf.len() - keep);
            self.partial_osc8 = scan_buf;
        }
    }

    pub fn feed(&mut self, data: &[u8]) -> Result<()> {
        self.update_hyperlink_presence(data);

        // Track alt-screen mode transitions before handing data to the terminal.
        // If the previous chunk ended with an incomplete DEC sequence, prepend
        // those carry bytes so split sequences are always seen whole.
        if self.partial_esc.is_empty() {
            (self.in_alt_screen, self.mouse_modes) =
                Self::update_dec_modes(data, self.in_alt_screen, self.mouse_modes);
            self.partial_esc = Self::trailing_dec_partial(data);
        } else {
            let mut scan_buf = std::mem::take(&mut self.partial_esc);
            scan_buf.extend_from_slice(data);
            (self.in_alt_screen, self.mouse_modes) =
                Self::update_dec_modes(&scan_buf, self.in_alt_screen, self.mouse_modes);
            self.partial_esc = Self::trailing_dec_partial(data);
        }

        if self.user_scrolled {
            // Save scroll position before feeding new data
            let before = self.terminal.scrollback_info();
            let old_total = before.total_scrollback;
            let old_offset = before.viewport_offset;

            self.terminal
                .feed(data)
                .map_err(|e| Error::terminal(e.to_string()))?;

            let after = self.terminal.scrollback_info();
            let new_lines = after.total_scrollback.saturating_sub(old_total);
            if new_lines > 0 {
                self.new_lines_below = self.new_lines_below.saturating_add(new_lines);
            }

            // Preserve viewport: the user should see the same content as before feed.
            // Target offset = old_offset + new_lines (same absolute position, measured
            // from the new bottom which is now further away by new_lines).
            // The terminal may or may not auto-scroll after feed — check the actual
            // offset and only adjust the delta needed.
            let target_offset = old_offset.saturating_add(new_lines);
            let current_offset = after.viewport_offset;
            if current_offset != target_offset {
                // Positive delta = scroll down (toward bottom), negative = scroll up
                let delta = current_offset as i32 - target_offset as i32;
                let _ = self.terminal.scroll(delta);
            }

            Ok(())
        } else {
            self.terminal
                .feed(data)
                .map_err(|e| Error::terminal(e.to_string()))
        }
    }

    /// Strip literal cursor-position report echoes such as `^[[1;1R`.
    ///
    /// Some agent CLIs emit this as plain text when probing terminal support,
    /// which creates visual noise in pane output.
    fn strip_literal_cursor_reports(data: &[u8]) -> Cow<'_, [u8]> {
        let mut out: Option<Vec<u8>> = None;
        let mut i = 0usize;
        let mut last_emit = 0usize;

        while i < data.len() {
            if let Some(len) = Self::literal_cursor_report_len(&data[i..]) {
                let out_buf = out.get_or_insert_with(|| Vec::with_capacity(data.len()));
                out_buf.extend_from_slice(&data[last_emit..i]);
                i += len;
                last_emit = i;
                continue;
            }
            i += 1;
        }

        if let Some(mut out_buf) = out {
            out_buf.extend_from_slice(&data[last_emit..]);
            Cow::Owned(out_buf)
        } else {
            Cow::Borrowed(data)
        }
    }

    fn literal_cursor_report_len(data: &[u8]) -> Option<usize> {
        // Matches: ^[[<row>;<col>R
        if data.len() < 7 || data[0] != b'^' || data[1] != b'[' || data[2] != b'[' {
            return None;
        }

        let mut idx = 3;
        let row_start = idx;
        while idx < data.len() && data[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == row_start || idx >= data.len() || data[idx] != b';' {
            return None;
        }

        idx += 1;
        let col_start = idx;
        while idx < data.len() && data[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == col_start || idx >= data.len() || data[idx] != b'R' {
            return None;
        }

        Some(idx + 1)
    }

    pub fn dump_viewport(&self) -> Result<String> {
        self.terminal
            .dump_viewport()
            .map_err(|e| Error::terminal(e.to_string()))
    }

    pub fn dump_row(&self, row: u16) -> Result<String> {
        self.terminal
            .dump_viewport_row(row)
            .map_err(|e| Error::terminal(e.to_string()))
    }

    /// Read the live screen without moving a viewer scrolled into history.
    pub fn dump_live_row(&self, row: u16) -> Result<String> {
        let info = self.terminal.scrollback_info();
        let start = info.total_scrollback.saturating_sub(u32::from(info.viewport_rows));
        self.terminal
            .dump_screen_row(start + u32::from(row))
            .map_err(|e| Error::terminal(e.to_string()))
    }

    /// Style runs of the same live-screen row as `dump_live_row`, whatever the viewport shows.
    pub fn live_row_style_runs(&self, row: u16) -> Result<Vec<ghostty_vt::StyleRun>> {
        let info = self.terminal.scrollback_info();
        let start = info.total_scrollback.saturating_sub(u32::from(info.viewport_rows));
        self.terminal
            .screen_row_style_runs(start + u32::from(row))
            .map_err(|e| Error::terminal(e.to_string()))
    }

    pub fn row_styles(&self, row: u16) -> Result<Vec<CellStyle>> {
        self.terminal
            .row_cell_styles(row)
            .map_err(|e| Error::terminal(e.to_string()))
    }

    pub fn row_as_line(&self, row: u16) -> Result<Line<'static>> {
        let text = self.dump_row(row)?;
        // Use style runs (pre-grouped by the VT) instead of per-cell styles
        // to avoid a separate O(cols) traversal + per-cell comparison.
        let runs = self
            .terminal
            .row_style_runs(row)
            .map_err(|e| Error::terminal(e.to_string()))?;

        if runs.is_empty() {
            return Ok(Line::from(vec![Span::raw(text)]));
        }

        let chars: Vec<char> = text.chars().collect();
        let mut spans = Vec::with_capacity(runs.len());

        for run in &runs {
            let start = run.start_col as usize;
            let end = (run.end_col as usize).min(chars.len());
            if start >= chars.len() {
                break;
            }
            let span_text: String = chars[start..end].iter().collect();
            let style = cell_style_to_ratatui(&run.style);
            spans.push(Span::styled(span_text, style));
        }

        if spans.is_empty() && !text.is_empty() {
            spans.push(Span::raw(text));
        }

        Ok(Line::from(spans))
    }

    pub fn row_hyperlinks(&self, row: u16) -> Vec<Option<String>> {
        if !self.has_hyperlinks {
            return Vec::new();
        }

        (0..self.cols)
            .map(|col| self.terminal.hyperlink_at(col + 1, row + 1))
            .collect()
    }

    pub fn viewport_as_lines(&self) -> Result<Vec<Line<'static>>> {
        let mut lines = Vec::with_capacity(self.rows as usize);
        for row in 0..self.rows {
            lines.push(self.row_as_line(row)?);
        }
        Ok(lines)
    }

    /// Record that the inner process has exited.
    ///
    /// Called internally from `poll()` and `drain_output()` when the PTY emits
    /// `PtyEvent::Exited` (or `PtyEvent::Error`, treated as an abnormal exit).
    /// Exposed publicly so external tests can simulate process termination on
    /// a non-PTY backend (e.g., `Pane::director`).
    ///
    /// Resets `in_alt_screen` to `false`. A TUI that exits abnormally (kill,
    /// panic) never gets a chance to emit `\x1b[?1049l`, so without this
    /// reset the flag would leak across the process boundary — leaving the
    /// next process (or simply a redraw of the pane) with mis-routed wheel
    /// events. (cas-e0b9 fix.)
    pub fn mark_exited(&mut self, code: Option<i32>) {
        self.mark_exited_with_signal(code, None);
    }

    /// Record process termination with the optional signal supplied by the
    /// PTY child wait status.
    pub fn mark_exited_with_signal(&mut self, code: Option<i32>, signal: Option<String>) {
        self.exited = true;
        self.exit_code = code;
        self.exit_signal = signal;
        self.in_alt_screen = false;
        // Mouse modes belonged to the dead process too (cas-4cd6).
        self.mouse_modes = 0;
        // Drop any partial-sequence carry too: it belonged to the now-dead
        // process and cannot be completed by the next one.
        self.partial_esc.clear();
    }

    /// Register interest in the PTY's next event without draining this pane.
    pub fn poll_pty_ready(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        match &mut self.backend {
            PaneBackend::Pty(pty) => pty.poll_event_ready(cx),
            PaneBackend::None => std::task::Poll::Pending,
        }
    }

    pub fn poll(&mut self) -> Option<PtyEvent> {
        let event = match &mut self.backend {
            PaneBackend::Pty(pty) => pty.try_recv(),
            PaneBackend::None => None,
        }?;
        let exit_signal = if matches!(&event, PtyEvent::Exited(_)) {
            match &mut self.backend {
                PaneBackend::Pty(pty) => pty.take_exit_signal(),
                PaneBackend::None => None,
            }
        } else {
            None
        };

        match &event {
            PtyEvent::Output(data) => {
                let feed_data = Self::strip_literal_cursor_reports(data);
                if let Err(e) = self.feed(feed_data.as_ref()) {
                    tracing::warn!("Failed to feed data to terminal: {}", e);
                }
            }
            PtyEvent::Exited(code) => {
                self.mark_exited_with_signal(*code, exit_signal);
            }
            PtyEvent::Error(_) => {
                // Abnormal exit: mark exited but preserve any previously
                // recorded exit_code (matches pre-cas-e0b9 behavior).
                self.exited = true;
            }
        }
        Some(event)
    }

    pub fn drain_output(&mut self) -> (Vec<u8>, Vec<PtyEvent>) {
        let mut other_events = Vec::new();
        self.drain_buf.clear();

        let try_recv = |backend: &mut PaneBackend| -> Option<PtyEvent> {
            match backend {
                PaneBackend::Pty(pty) => pty.try_recv(),
                PaneBackend::None => None,
            }
        };

        while let Some(event) = try_recv(&mut self.backend) {
            match event {
                PtyEvent::Output(data) => {
                    self.drain_buf.extend_from_slice(&data);
                }
                PtyEvent::Exited(code) => {
                    let signal = match &mut self.backend {
                        PaneBackend::Pty(pty) => pty.take_exit_signal(),
                        PaneBackend::None => None,
                    };
                    self.mark_exited_with_signal(code, signal);
                    other_events.push(PtyEvent::Exited(code));
                }
                PtyEvent::Error(e) => {
                    // Abnormal exit: mark exited but preserve any previously
                    // recorded exit_code (matches pre-cas-e0b9 behavior).
                    self.exited = true;
                    other_events.push(PtyEvent::Error(e));
                }
            }
        }

        // Take the buffer out to avoid borrow conflict with self.feed()
        let coalesced = std::mem::take(&mut self.drain_buf);

        if !coalesced.is_empty() {
            self.total_bytes_received += coalesced.len() as u64;
            let feed_data = Self::strip_literal_cursor_reports(&coalesced);
            if let Err(e) = self.feed(feed_data.as_ref()) {
                tracing::warn!(
                    "Failed to feed {} bytes to terminal: {}",
                    feed_data.len(),
                    e
                );
            }
        }

        // Authoritative harness completion (Grok events.jsonl turn_ended).
        // Never use PTY quiet timers — long MCP/tool waits stay in-flight.
        if self.is_turn_in_flight() {
            self.refresh_harness_turn_state();
        }

        // Return the coalesced data directly — no clone needed since take()
        // already moved ownership out. drain_buf capacity is donated to the
        // caller but re-grows cheaply on the next cycle.
        (coalesced, other_events)
    }

    /// Total bytes accepted by the PTY input queue and physically written.
    /// Includes harness/control writes; panes without a PTY report zero.
    pub fn input_byte_counts(&self) -> (u64, u64) {
        match &self.backend {
            PaneBackend::Pty(pty) => {
                let input = pty.input();
                (input.bytes_received(), input.bytes_written())
            }
            PaneBackend::None => (0, 0),
        }
    }

    pub async fn write(&self, data: &[u8]) -> Result<()> {
        match &self.backend {
            PaneBackend::Pty(pty) => {
                pty.write(data).await?;
                Ok(())
            }
            PaneBackend::None => Err(Error::pty("Pane has no backend")),
        }
    }

    pub async fn send_line(&self, line: &str) -> Result<()> {
        match &self.backend {
            PaneBackend::Pty(pty) => {
                pty.send_line(line).await?;
                Ok(())
            }
            PaneBackend::None => Err(Error::pty("Pane has no backend")),
        }
    }

    /// Total bytes of PTY output observed for this pane since creation.
    ///
    /// Monotonically increasing; only advances when [`Pane::drain_output`]
    /// runs (i.e. when the daemon polls the mux). Used by the urgent
    /// interrupt-and-redirect path to detect output quiescence — a pane that
    /// has stopped emitting bytes after an interrupt has (best-effort) returned
    /// to its prompt and is safe to inject into.
    pub fn bytes_received(&self) -> u64 {
        self.total_bytes_received
    }

    /// Whether the pane's tracked turn is still in-flight (cas-7f6f).
    ///
    /// This is authoritative across normal completion only for Grok, whose
    /// `events.jsonl` supplies `turn_ended`. For Claude and Codex, `true`
    /// persists after normal completion until an explicit cancel/clear, and
    /// therefore MUST NOT be interpreted as "the harness is currently busy."
    pub fn is_turn_in_flight(&self) -> bool {
        self.turn_in_flight
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Set the harness session id (from `CAS_SESSION_ID` at spawn).
    pub fn set_harness_session_id(&self, session_id: impl Into<String>) {
        if let Ok(mut guard) = self.harness_session_id.lock() {
            *guard = Some(session_id.into());
        }
    }

    /// Harness session id, if known.
    pub fn harness_session_id(&self) -> Option<String> {
        self.harness_session_id.lock().ok().and_then(|g| g.clone())
    }

    /// Override the harness events path (tests only).
    // gate-audit[harness_events_path_override]: selector Test-only event input path, not factory work admission.
    pub fn set_harness_events_path_for_test(&self, path: impl Into<PathBuf>) {
        if let Ok(mut guard) = self.harness_events_path_override.lock() {
            *guard = Some(path.into());
        }
    }

    /// Mark that a turn has started (true prompt submit or inject).
    ///
    /// Snapshots the harness events file length so only later `turn_ended`
    /// events can complete this turn. Only Grok currently supplies that
    /// normal-completion signal; Claude/Codex remain set until explicit clear.
    pub fn mark_turn_in_flight(&self) {
        self.turn_in_flight
            .store(true, std::sync::atomic::Ordering::Release);
        let offset = self.harness_events_len().unwrap_or(0);
        if let Ok(mut guard) = self.turn_events_byte_offset.lock() {
            *guard = Some(offset);
        }
    }

    /// Explicitly clear the tracked turn (cancel or caller-known completion).
    ///
    /// Do not infer Claude/Codex completion from PTY quiet; long tool calls can
    /// be silent. No automatic normal-completion path exists for those harnesses.
    pub fn clear_turn_in_flight(&self) {
        self.turn_in_flight
            .store(false, std::sync::atomic::Ordering::Release);
        if let Ok(mut guard) = self.turn_events_byte_offset.lock() {
            *guard = None;
        }
    }

    /// Record normal completion reported by an authoritative external signal.
    ///
    /// The built-in caller is Grok `events.jsonl`. Claude/Codex currently have
    /// no such caller or signal.
    pub fn mark_turn_completed(&self) {
        self.clear_turn_in_flight();
    }

    /// Refresh in-flight state from the harness's authoritative turn signal.
    ///
    /// For Grok: reads `events.jsonl` after the offset captured at submit and
    /// clears on any `turn_ended` (outcomes completed|error|cancelled).
    /// Claude/Codex are deliberately unchanged: their tracked boolean is not a
    /// normal-completion/busy signal.
    /// Quiet PTY output alone never clears — long MCP/tool waits stay active.
    // gate-audit[harness_events_path_override]: selector Test-only event input path; changes observed telemetry, not policy.
    pub fn refresh_harness_turn_state(&self) {
        if !self.is_turn_in_flight() {
            return;
        }
        // Only Grok has an on-disk turn_ended signal we consume here.
        // Claude/Codex clear only on cancel or a caller-provided authoritative
        // completion; no such normal-completion caller currently exists.
        if !self.harness.backend().has_turn_event_stream()
            && self
                .harness_events_path_override
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .is_none()
        {
            return;
        }
        let Some(path) = self.resolve_harness_events_path() else {
            return;
        };
        let start = self
            .turn_events_byte_offset
            .lock()
            .ok()
            .and_then(|g| *g)
            .unwrap_or(0);
        let Ok(data) = std::fs::read(&path) else {
            return;
        };
        if (data.len() as u64) <= start {
            return;
        }
        let suffix = &data[start as usize..];
        if harness_events_suffix_has_turn_ended(suffix) {
            self.mark_turn_completed();
        }
    }

    // gate-audit[harness_events_path_override]: selector Test-only event input path; fallback discovers production telemetry.
    fn resolve_harness_events_path(&self) -> Option<PathBuf> {
        if let Ok(guard) = self.harness_events_path_override.lock() {
            if let Some(ref p) = *guard {
                return Some(p.clone());
            }
        }
        let sid = self.harness_session_id()?;
        find_grok_events_jsonl(&sid)
    }

    fn harness_events_len(&self) -> Option<u64> {
        let path = self.resolve_harness_events_path()?;
        std::fs::metadata(path).ok().map(|m| m.len())
    }

    /// Whether this pane is ready to accept prompt injection.
    /// Claude Code flushes the PTY input buffer during startup, so text
    /// written before readline initialization is silently lost. We require
    /// both output (Claude has booted) AND a 5-second grace period. A harness
    /// that shows when its role has loaded must have shown it, once.
    pub fn ready_for_injection(&self) -> bool {
        self.total_bytes_received > 0
            && self.created_at.elapsed() >= std::time::Duration::from_secs(5)
            && !self.inject_submit_pending()
            && self.role_loaded()
    }

    fn role_loaded(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(marker) = self.harness.backend().ready_marker(&self.kind) else { return true };
        // A pane too narrow to show it must not hold its messages for ever.
        if self.created_at.elapsed() >= std::time::Duration::from_secs(60)
            || (0..self.rows).any(|row| self.dump_live_row(row).is_ok_and(|line| line.contains(marker)))
        {
            self.role_seen.store(true, Relaxed);
        }
        self.role_seen.load(Relaxed)
    }

    /// Type `prompt` into the pane's harness and submit it as a fresh turn.
    ///
    /// The payload is framed per harness (cas-5fff): Codex requires explicit
    /// bracketed-paste delimiters, without which its paste-burst detector
    /// consumes the trailing CR as the paste terminator and leaves the whole
    /// message sitting in the composer as an unsubmitted draft — see
    /// [`crate::harness::HarnessCapabilities::requires_bracketed_paste_injection`]
    /// for the measurements. Claude also uses explicit paste (cas-0df9).
    ///
    /// This is the single choke point for BOTH injection paths — normal
    /// (`Mux::inject`) and urgent (`Mux::interrupt_and_inject`, which calls
    /// this after `break_turn`) — so the framing contract cannot drift between
    /// them. That is also why the cas-5fff defect degraded urgent delivery
    /// into "usually, retry if not" rather than leaving it healthy: both paths
    /// were sampling the same swallow, with payload size as the variable.
    pub async fn inject_prompt(&self, prompt: &str) -> Result<()> {
        self.inject_prompt_tracked(prompt).map(drop)
    }

    /// [`Self::inject_prompt`], returning a receipt that reports when the
    /// payload's bytes were written to the PTY, or failed (cas-786a6 review
    /// L1: a queued write is not yet a written one).
    pub fn inject_prompt_tracked(&self, prompt: &str) -> Result<PayloadWrite> {
        self.inject_prompt_with_tool_check(prompt, None)
    }

    pub(crate) fn inject_prompt_with_tool_check(
        &self, prompt: &str, operator_tool_check: Option<Box<dyn FnOnce() -> bool + Send>>,
    ) -> Result<PayloadWrite> {
        self.inject_framed(self.transport.prompt_bytes(self.harness, prompt.trim()), operator_tool_check)
    }

    /// Submit one of the harness's own slash commands.
    pub fn inject_command_tracked(&self, line: &str) -> Result<PayloadWrite> {
        self.inject_framed(self.transport.command_bytes(self.harness, line.trim()), None)
    }

    /// Submit the operator's own `!` line in the harness's shell mode.
    pub fn inject_shell_tracked(&self, command: &str) -> Result<PayloadWrite> {
        self.inject_framed(self.transport.shell_bytes(self.harness, command.trim()), None)
    }

    fn inject_framed(&self, framed: Vec<u8>, operator_tool_check: Option<Box<dyn FnOnce() -> bool + Send>>) -> Result<PayloadWrite> {
        match &self.backend {
            PaneBackend::Pty(pty) => {
                let receipt = PayloadWrite::default();
                let written = receipt.clone();
                pty.input().write_then(
                    &framed,
                    Box::new(move |result| {
                        written.payload_finished(result.map_err(|error| error.to_string()))
                    }),
                )?;
                // Send carriage return after a settle delay in a background task
                // so we don't block the daemon event loop for 150-500ms. The CR
                // goes through the pane's input queue (factory loop v2 C4a), so
                // it is written after the payload, never before it.
                let input = pty.input();
                let settle_ms = if pty.is_codex() { 500 } else { 150 };
                // cas-ae6d (GH #100): the submit CR is what turns injected text
                // into an actual turn. It is written from a detached task, so
                // its failure cannot be returned to the caller — which already
                // recorded the inject as Delivered and marked the pane
                // turn-in-flight. Swallowing the error silently leaves the
                // payload sitting in the harness composer as an unsubmitted
                // draft while every observer believes the agent was woken (the
                // "assignment delivered, worker still idle" shape). It stays
                // detached (blocking the daemon loop 500ms per inject is worse),
                // but the failure is now visible on the same
                // `cas::coordination` lane the delivery telemetry uses.
                let pane_id = self.id.clone();
                self.inject_submit_pending
                    .store(true, std::sync::atomic::Ordering::Release);
                let submit_pending = std::sync::Arc::clone(&self.inject_submit_pending);
                // cas-786a6 review round 2, L1: a gate held for this pane
                // (its provenance envelope still being written) holds the CR,
                // boundedly, in this detached task.
                let gate = crate::submit_gate::take(&self.id);
                let submitted = receipt.clone();
                let tool_submit = self.harness.backend().submit_during_tool();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(settle_ms)).await;
                    if let Some(gate) = gate
                        && !gate.opened(crate::submit_gate::SUBMIT_GATE_MAX_WAIT).await
                    {
                        tracing::warn!(
                            target: "cas::coordination",
                            stage = "inject_submit_gate_timeout",
                            target_agent = %pane_id,
                            "submit CR sent without its provenance envelope confirmed written"
                        );
                    }
                    let failed_pane = pane_id.clone();
                    let report = move |error: String| {
                        tracing::warn!(
                            target: "cas::coordination",
                            stage = "inject_submit_failed",
                            target_agent = %failed_pane,
                            error = %error,
                            "injected payload was written but its submit CR failed — the text is \
                             sitting unsubmitted in the pane composer and no turn started; later \
                             injections remain deferred until this pane is replaced"
                        );
                    };
                    let on_failure = report.clone();
                    let completed = submitted.clone();
                    // cas-786a6 review H1: a control write, taken past the
                    // buffer cap, so a full buffer never strands the payload
                    // unsubmitted.
                    // A tool can finish during paste settling or the provenance gate. Check
                    // at submit, off the daemon loop. Unknown evidence keeps the normal CR.
                    let submit = if let Some(check) = operator_tool_check
                        && tokio::task::spawn_blocking(check).await.unwrap_or(false)
                    { tool_submit } else { b"\r" };
                    let queued = input.write_control_then(
                        submit,
                        Some(Box::new(move |result| match result {
                            Ok(()) => {
                                submit_pending.store(false, std::sync::atomic::Ordering::Release);
                                completed.submit_finished(Ok(()));
                            }
                            Err(error) => {
                                completed.submit_finished(Err(error.to_string()));
                                on_failure(error.to_string());
                            }
                        })),
                    );
                    if let Err(error) = queued {
                        submitted.submit_finished(Err(error.to_string()));
                        report(error.to_string());
                    }
                });
                self.reset_composer();
                // Inject submits a prompt → turn is in flight (cas-7f6f).
                self.mark_turn_in_flight();
                Ok(receipt)
            }
            PaneBackend::None => Err(Error::pty("Pane has no backend")),
        }
    }

    /// When this pane was created: its identity across a same-name respawn.
    pub fn spawned_at(&self) -> std::time::Instant {
        self.created_at
    }

    /// Test support: wait until the pane's queued input is written.
    #[doc(hidden)]
    pub fn input_drained_for_test(&self) {
        if let PaneBackend::Pty(pty) = &self.backend {
            pty.input().wait_drained(std::time::Duration::from_secs(5));
        }
    }

    /// Test support: age the pane past its injection grace period without
    /// sleeping (cas-786a6 review L4).
    #[doc(hidden)]
    pub fn backdate_spawn_for_test(&mut self, by: std::time::Duration) {
        if let Some(at) = self.created_at.checked_sub(by) {
            self.created_at = at;
        }
    }

    /// Whether `data` is a true keyboard prompt submit (lone CR/LF), not a
    /// multi-byte paste/drop payload that happens to embed newlines.
    pub fn is_true_prompt_submit(data: &[u8]) -> bool {
        matches!(data, b"\r" | b"\n" | b"\r\n")
    }

    /// Whether a [`UserInputKind::KeyStream`] chunk should mark turn-in-flight.
    ///
    /// Uses a **fresh** bracketed-paste tracker over the whole chunk (cas-4b99):
    /// embedded CR/LF inside `\x1b[200~`…`\x1b[201~` do not mark submit; CR/LF
    /// outside paste delimiters do. For streaming / split packets prefer
    /// [`Self::deliver_user_input`], which keeps pane-local tracker state.
    ///
    /// Structured paste/drop should still use [`UserInputKind::StructuredPaste`]
    /// — that path never marks submit and does not advance the stream tracker.
    pub fn key_stream_is_submit(data: &[u8]) -> bool {
        crate::input_stream::key_stream_marks_submit(data)
    }

    /// Deliver user input with explicit submit semantics (cas-7f6f / cas-4b99).
    ///
    /// - [`UserInputKind::KeyStream`]: advances the pane's bracketed-paste
    ///   tracker and marks turn-in-flight only on CR/LF outside paste.
    /// - [`UserInputKind::StructuredPaste`]: never marks (paste/drop); does not
    ///   advance the KeyStream paste tracker (payload is already framed).
    pub async fn deliver_user_input(&self, data: &[u8], kind: UserInputKind) -> Result<()> {
        self.input_seq
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let marks_submit = match kind {
            UserInputKind::KeyStream => self.observe_key_stream_composer_input(data, false),
            UserInputKind::Key => self.observe_key_stream_composer_input(data, true),
            UserInputKind::StructuredPaste => {
                // A paste after a waiting Esc shows that Esc was the Esc key.
                self.settle_escape(std::time::Duration::ZERO);
                let pasted = data
                    .strip_prefix(crate::input_stream::PASTE_START)
                    .and_then(|rest| rest.strip_suffix(crate::input_stream::PASTE_END))
                    .unwrap_or(data);
                if !pasted.is_empty() {
                    self.mark_composer_dirty();
                }
                false
            }
        };
        if marks_submit {
            self.mark_turn_in_flight();
        }
        self.write(data).await
    }

    /// Whether an attached operator currently has an unsubmitted draft or input
    /// still arriving, or a panel walk holds the pane: either way nothing else
    /// may be typed into it.
    pub fn is_composer_dirty(&self) -> bool {
        self.settle_escape(self.escape_wait);
        self.has_draft()
            || self.panel_hold.load(std::sync::atomic::Ordering::Acquire)
            || self.input_hold.load(std::sync::atomic::Ordering::Acquire)
    }

    fn has_draft(&self) -> bool {
        self.composer_dirty
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Hold or release the pane for a daemon walk through one of the harness's panels.
    pub fn hold_for_panel_walk(&self, held: bool) {
        self.panel_hold
            .store(held, std::sync::atomic::Ordering::Release);
    }

    /// Hold or release the pane while a key or frame bound for it is only partly read (cas-1837).
    pub fn hold_for_client_input(&self, held: bool) {
        self.input_hold
            .store(held, std::sync::atomic::Ordering::Release);
    }

    /// How much attached-client input this pane has been delivered.
    pub fn input_seq(&self) -> u64 {
        self.input_seq.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Write one key to a panel the daemon is walking. It is neither a draft nor
    /// a submitted turn, and it is not attached-client input. The key is its own
    /// submit: the receipt's `submitted_at` is when it reached the PTY.
    pub async fn deliver_panel_key(&self, data: &[u8]) -> Result<PayloadWrite> {
        match &self.backend {
            PaneBackend::Pty(pty) => {
                let receipt = PayloadWrite::default();
                receipt.payload_finished(Ok(()));
                let written = receipt.clone();
                pty.input().write_then(
                    data,
                    Box::new(move |result| {
                        written.submit_finished(result.map_err(|error| error.to_string()))
                    }),
                )?;
                Ok(receipt)
            }
            PaneBackend::None => Err(Error::pty("Pane has no backend")),
        }
    }

    /// Whether a previous CAS injection is still awaiting its delayed submit.
    pub(crate) fn inject_submit_pending(&self) -> bool {
        self.inject_submit_pending
            .load(std::sync::atomic::Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) async fn replace_pty_writer_for_test(
        &self,
        writer: Box<dyn std::io::Write + Send>,
    ) -> Result<()> {
        match &self.backend {
            PaneBackend::Pty(pty) => {
                *pty.writer_handle().lock().await = writer;
                Ok(())
            }
            PaneBackend::None => Err(Error::pty("Pane has no backend")),
        }
    }

    fn mark_composer_dirty(&self) {
        self.draft_chars
            .store(DRAFT_UNKNOWN, std::sync::atomic::Ordering::Release);
        self.composer_dirty
            .store(true, std::sync::atomic::Ordering::Release);
    }

    fn clear_composer_dirty(&self) {
        self.composer_dirty
            .store(false, std::sync::atomic::Ordering::Release);
        self.draft_chars.store(0, std::sync::atomic::Ordering::Release);
    }

    /// End a keystream Esc that has waited `wait` as the Esc key, which empties the composer.
    fn settle_escape(&self, wait: std::time::Duration) {
        let mut parser = match self.composer.lock() {
            Ok(parser) => parser,
            Err(poisoned) => poisoned.into_inner(),
        };
        if parser.settle_escape(wait) {
            self.clear_composer_dirty();
        }
    }

    /// An inject, a turn cancel or an interrupt empties the composer and ends
    /// any sequence or paste the keystream left open, so the next key typed counts.
    fn reset_composer(&self) {
        let mut parser = match self.composer.lock() {
            Ok(parser) => parser,
            Err(poisoned) => poisoned.into_inner(),
        };
        *parser = ComposerParser::default();
        self.clear_composer_dirty();
    }

    /// Track the final composer state after one attached-client keystream
    /// chunk. The same streaming paste tracker that recognizes true submits
    /// also keeps embedded paste newlines from looking like Enter.
    fn observe_key_stream_composer_input(&self, data: &[u8], whole: bool) -> bool {
        let mut parser = match self.composer.lock() {
            Ok(parser) => parser,
            Err(poisoned) => poisoned.into_inner(),
        };
        if parser.settle_escape(self.escape_wait) {
            self.clear_composer_dirty();
        }
        let draft = if self.has_draft() {
            self.draft_chars.load(std::sync::atomic::Ordering::Acquire)
        } else {
            0
        };
        let (draft, marks_submit) = parser.feed(draft, data, whole, self.harness);
        if draft == 0 {
            self.clear_composer_dirty();
        } else {
            self.draft_chars
                .store(draft, std::sync::atomic::Ordering::Release);
            self.composer_dirty
                .store(true, std::sync::atomic::Ordering::Release);
        }
        marks_submit
    }

    /// Observe a raw write from an attached client: a whole key, a mouse or
    /// scroll report, or an Esc key. It counts exactly as the same bytes typed
    /// do, so a focus report keeps a draft's length and an encoded yank makes
    /// one, but a lone Esc is already the Esc key (cas-1837).
    pub(crate) fn observe_raw_client_input(&self, data: &[u8]) {
        self.input_seq
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if self.observe_key_stream_composer_input(data, true) {
            self.mark_turn_in_flight();
        }
    }

    /// Break the current turn with a harness-aware cancel payload (cas-7f6f).
    ///
    /// - **Claude / Codex**: Esc (`0x1b`) — Claude Code's cancel-turn key
    ///   (Ctrl+C is the double-press quit signal).
    /// - **Grok**: Ctrl+C (`0x03`) — since 0.2.93 Esc is a mid-turn no-op;
    ///   cancel is Ctrl+C (see [`SupervisorCli::turn_cancel_bytes`]).
    /// - **agy**: Esc (`0x1b`) — measured live on 1.5.26: it ends the running
    ///   step, and the next injected message is read within seconds instead of
    ///   waiting for the turn to finish. A second Ctrl+C exits agy.
    /// - **OpenCode**: Esc twice, with keys around them that keep its composer
    ///   clean (see its `turn_cancel_follow_up`); Ctrl+C quits 2.x.
    ///
    /// Used by the urgent interrupt-and-redirect path and by factory Escape
    /// routing so UI cancel and programmatic cancel share one tested path.
    /// Clears [`Self::is_turn_in_flight`] after issuing cancel (Grok re-cancel
    /// while cancelling uses raw Esc, which is correct for that state).
    pub async fn break_turn(&self) -> Result<()> {
        match &self.backend {
            PaneBackend::Pty(pty) => {
                for (sent, keys) in self.transport.cancel_keys(self.harness).into_iter().enumerate() {
                    if sent > 0 {
                        tokio::time::sleep(crate::backend::TURN_CANCEL_GAP).await;
                    }
                    pty.write(keys).await?;
                }
                self.clear_turn_in_flight();
                self.reset_composer();
                Ok(())
            }
            PaneBackend::None => Err(Error::pty("Pane has no backend")),
        }
    }

    pub async fn interrupt(&self) -> Result<()> {
        match &self.backend {
            PaneBackend::Pty(pty) => {
                pty.interrupt().await?;
                // Ctrl+C is also a cancel path for Grok mid-turn.
                self.clear_turn_in_flight();
                self.reset_composer();
                Ok(())
            }
            PaneBackend::None => Err(Error::pty("Pane has no backend")),
        }
    }

    /// Interactive harness for this pane (Claude / Codex / Grok).
    pub fn harness(&self) -> SupervisorCli {
        self.harness
    }

    /// What an ACP pane host started belongs to its pane, also once the host has exited.
    fn set_transport(&mut self, transport: &'static dyn HarnessTransport) {
        self.transport = transport;
        if transport.kind() == TransportKind::Acp && let PaneBackend::Pty(pty) = &mut self.backend {
            pty.end_group_with_child();
        }
    }

    /// Select the input protocol of the harness when attaching its PTY.
    pub fn with_transport(mut self, transport: &'static dyn HarnessTransport) -> Self {
        self.set_transport(transport);
        self
    }

    pub fn transport_kind(&self) -> TransportKind {
        self.transport.kind()
    }

    /// Whether a prompt can reach the active turn without cancelling it.
    pub fn steers_prompts_during_turn(&self) -> bool {
        self.transport.kind() == TransportKind::Acp
            && crate::transport::adapter(self.harness).is_some_and(|a| a.prompts_during_turn())
    }

    /// Override the harness (tests and late-bound config only).
    pub fn set_harness(&mut self, harness: SupervisorCli) {
        self.harness = harness;
    }

    pub fn scroll(&mut self, delta: i32) -> Result<()> {
        let info_before = self.terminal.scrollback_info();
        if debug_log_enabled() {
            tracing::debug!(
                "Pane {}: scroll delta={}, before: offset={}, total={}",
                self.id,
                delta,
                info_before.viewport_offset,
                info_before.total_scrollback
            );
        }
        let result = self
            .terminal
            .scroll(delta)
            .map_err(|e| Error::terminal(e.to_string()));
        let info_after = self.terminal.scrollback_info();

        // Track whether user has scrolled away from bottom
        if info_after.viewport_offset > 0 {
            self.user_scrolled = true;
        } else {
            self.user_scrolled = false;
            self.new_lines_below = 0;
        }

        if debug_log_enabled() {
            tracing::debug!(
                "Pane {}: scroll complete, after: offset={}, total={}",
                self.id,
                info_after.viewport_offset,
                info_after.total_scrollback
            );
        }
        result
    }

    pub fn scroll_to_top(&mut self) -> Result<()> {
        self.terminal
            .scroll_to_top()
            .map_err(|e| Error::terminal(e.to_string()))
    }

    pub fn scroll_to_bottom(&mut self) -> Result<()> {
        self.user_scrolled = false;
        self.new_lines_below = 0;
        self.terminal
            .scroll_to_bottom()
            .map_err(|e| Error::terminal(e.to_string()))
    }

    /// Whether the user has scrolled up from the bottom
    pub fn is_user_scrolled(&self) -> bool {
        self.user_scrolled
    }

    /// Number of new output lines received while user was scrolled up
    pub fn new_lines_below(&self) -> u32 {
        self.new_lines_below
    }

    pub fn kill(&mut self) {
        match &mut self.backend {
            PaneBackend::Pty(pty) => pty.kill(),
            PaneBackend::None => {}
        }
    }

    /// Process group owned by this pane's PTY child.
    pub fn process_group_id(&self) -> Option<u32> {
        match &self.backend {
            PaneBackend::Pty(pty) => pty.process_group_id(),
            PaneBackend::None => None,
        }
    }

    /// Kill the pane's process tree (cas-8c5a).
    ///
    /// Delegates to `Pty::kill_tree(force)`, including its async grace window.
    pub async fn kill_tree(&mut self, force: bool) {
        match &mut self.backend {
            PaneBackend::Pty(pty) => pty.kill_tree(force).await,
            PaneBackend::None => {}
        }
    }

    /// Immediate teardown used when the whole factory process is exiting.
    pub fn kill_tree_force(&mut self) {
        match &mut self.backend {
            PaneBackend::Pty(pty) => pty.kill_tree_force(),
            PaneBackend::None => {}
        }
    }

    pub async fn start_recording(
        &mut self,
        session_id: impl Into<String>,
        config: WriterConfig,
    ) -> Result<()> {
        if self.recorder.is_some() {
            return Err(Error::recording("Recording already in progress"));
        }

        let writer = RecordingWriter::new(
            self.cols,
            self.rows,
            self.id.clone(),
            session_id.into(),
            self.kind.as_str(),
            config,
        )
        .await
        .map_err(|e| Error::recording(e.to_string()))?;

        self.recorder = Some(Arc::new(Mutex::new(writer)));

        self.generate_keyframe().await?;

        tracing::info!("Started recording for pane {}", self.id);
        Ok(())
    }

    pub async fn stop_recording(&mut self) -> Result<Option<PathBuf>> {
        if let Some(recorder) = self.recorder.take() {
            let writer = match Arc::try_unwrap(recorder) {
                Ok(mutex) => mutex.into_inner(),
                Err(_) => return Err(Error::recording("Recording still in use")),
            };
            let path = writer.file_path().clone();
            writer
                .close()
                .await
                .map_err(|e| Error::recording(e.to_string()))?;
            tracing::info!(
                "Stopped recording for pane {}, saved to {:?}",
                self.id,
                path
            );
            Ok(Some(path))
        } else {
            Ok(None)
        }
    }

    async fn generate_keyframe(&mut self) -> Result<()> {
        if let Some(ref recorder) = self.recorder {
            let mut lines = Vec::new();
            for row in 0..self.rows {
                let text = self
                    .terminal
                    .dump_screen_row(row as u32)
                    .unwrap_or_default();
                lines.push(text);
            }
            let content = lines.join("\n").into_bytes();

            let mut writer = recorder.lock().await;
            writer
                .write_keyframe(content)
                .await
                .map_err(|e| Error::recording(e.to_string()))?;
        }
        Ok(())
    }

    pub async fn record_output(&mut self, data: &[u8]) -> Result<()> {
        if let Some(ref recorder) = self.recorder {
            let writer = recorder.lock().await;
            writer
                .write_output(data)
                .await
                .map_err(|e| Error::recording(e.to_string()))?;
        }
        Ok(())
    }

    pub fn is_recording(&self) -> bool {
        self.recorder.is_some()
    }
}

fn cas_session_id_from_config(config: &PtyConfig) -> Option<String> {
    config
        .env
        .iter()
        .find(|(k, _)| k == "CAS_SESSION_ID")
        .map(|(_, v)| v.clone())
}

/// Grok sessions root: `$GROK_HOME/sessions` or `~/.grok/sessions`.
fn grok_sessions_dir() -> Option<PathBuf> {
    if let Ok(home) = std::env::var("GROK_HOME") {
        return Some(PathBuf::from(home).join("sessions"));
    }
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".grok").join("sessions"))
}

/// Locate `~/.grok/sessions/*/<session_id>/events.jsonl`.
fn find_grok_events_jsonl(session_id: &str) -> Option<PathBuf> {
    let sessions = grok_sessions_dir()?;
    let entries = std::fs::read_dir(sessions).ok()?;
    for entry in entries.flatten() {
        let candidate = entry.path().join(session_id).join("events.jsonl");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Whether a suffix of `events.jsonl` contains a `turn_ended` event.
fn harness_events_suffix_has_turn_ended(suffix: &[u8]) -> bool {
    for line in suffix.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("type").and_then(|t| t.as_str()) == Some("turn_ended") {
            return true;
        }
    }
    false
}

pub(crate) fn push_factory_session_env(
    config: &mut PtyConfig,
    cli: SupervisorCli,
    factory_session: Option<&str>,
) {
    if let Some(session) = factory_session {
        cli.backend().push_factory_session(config, session);
    }
}

/// The lane a worker spawned from, for its registration to record and its
/// turn spend to carry (cas-d3d9). Codex forwards it to its MCP child at spawn.
pub(crate) fn push_factory_lane_env(config: &mut PtyConfig, lane: Option<&str>) {
    if let Some(lane) = lane.map(str::trim).filter(|lane| !lane.is_empty()) {
        config
            .env
            .push(("CAS_FACTORY_WORKER_LANE".to_string(), lane.to_string()));
    }
}

#[cfg(test)]
mod hyperlink_gate_tests {
    use super::Pane;

    #[test]
    fn link_free_panes_skip_row_hyperlink_scan() {
        let mut pane = Pane::director("plain", 2, 10).unwrap();
        pane.feed(b"plain text").unwrap();

        assert!(!pane.has_hyperlinks());
        assert!(pane.row_hyperlinks(0).is_empty());
    }

    #[test]
    fn split_osc8_introducer_enables_row_hyperlink_scan() {
        let mut pane = Pane::director("linked", 1, 20).unwrap();
        pane.feed(b"\x1b]").unwrap();
        assert!(!pane.has_hyperlinks());

        pane.feed(b"8;;https://split.example\x1b\\x\x1b]8;;\x1b\\")
            .unwrap();

        assert!(pane.has_hyperlinks());
        let row_links = pane.row_hyperlinks(0);
        assert_eq!(
            row_links.first().and_then(Option::as_deref),
            Some("https://split.example")
        );
    }
}
