use std::collections::{HashMap, VecDeque};
use std::fmt::Write as FmtWrite;

use cas_factory_protocol::{
    STYLE_BOLD, STYLE_FAINT, STYLE_INVERSE, STYLE_INVISIBLE, STYLE_ITALIC, STYLE_STRIKETHROUGH,
    STYLE_UNDERLINE, TerminalSnapshot,
};

use crate::factory::daemon::FactoryDaemon;
use crate::factory::protocol::COMMANDER_REPLAY_BYTES_PER_PANE;

/// Max bytes to keep per active pane for replay on attach (64 KiB).
///
/// This is enough for the visible viewport plus a bounded recent tail while
/// keeping a reconnect small enough for Commander on a phone. Older output is
/// still available through the task/pane logs instead of being paid on every
/// attach.
const PANE_BUFFER_CAPACITY: usize = COMMANDER_REPLAY_BYTES_PER_PANE;

/// Ring buffer of raw PTY bytes for a single pane.
///
/// When a web viewer attaches, we replay this buffer so xterm.js
/// processes the same byte stream and ends up in the identical
/// terminal state (alternate screen, colors, cursor, etc.).
#[derive(Debug, Default)]
pub struct PaneBuffer {
    data: VecDeque<u8>,
    /// Raw stream bytes ever appended; a position in the PTY output.
    appended: u64,
    /// Stream position before which the buffer holds a rebuilt snapshot.
    rebuilt_at: u64,
}

impl PaneBuffer {
    /// The current stream position, for [`Self::plain_text_since`].
    pub(in crate::factory::daemon) fn position(&self) -> u64 {
        self.appended
    }

    /// Plain text the pane emitted after `position`. `None` when that output
    /// was trimmed or replaced by a snapshot, so it cannot be told apart.
    pub(in crate::factory::daemon) fn plain_text_since(&self, position: u64) -> Option<String> {
        let len = usize::try_from(self.appended.checked_sub(position)?).ok()?;
        if position < self.rebuilt_at || len > self.data.len() { return None; }
        Some(strip_ansi(&self.data.iter().skip(self.data.len() - len).copied().collect::<Vec<_>>()))
    }

    pub(in crate::factory::daemon) fn append(&mut self, bytes: &[u8]) {
        self.appended += bytes.len() as u64;
        self.data.extend(bytes);
        // Trim from the front if over capacity
        if self.data.len() > PANE_BUFFER_CAPACITY {
            let excess = self.data.len() - PANE_BUFFER_CAPACITY;
            self.data.drain(..excess);
        }
    }

    pub(in crate::factory::daemon) fn as_bytes(&self) -> Vec<u8> {
        let (front, back) = self.data.as_slices();
        let mut v = Vec::with_capacity(front.len() + back.len());
        v.extend_from_slice(front);
        v.extend_from_slice(back);
        v
    }

    pub(in crate::factory::daemon) fn replace_with(&mut self, bytes: Vec<u8>) {
        self.rebuilt_at = self.appended;
        self.data.clear();
        self.data.extend(bytes);
        if self.data.len() > PANE_BUFFER_CAPACITY {
            let excess = self.data.len() - PANE_BUFFER_CAPACITY;
            self.data.drain(..excess);
        }
    }

    /// Return the buffer contents as plain text with all ANSI escape sequences stripped.
    ///
    /// Handles CSI sequences (ESC[...X), OSC sequences (ESC]...ST/BEL),
    /// and two-byte ESC+char sequences.
    #[allow(dead_code)]
    pub fn as_plain_text(&self) -> String {
        let bytes = self.as_bytes();
        strip_ansi(&bytes)
    }
}

/// Strip ANSI escape sequences from raw PTY bytes, returning plain UTF-8 text.
///
/// Handles:
/// - CSI sequences: ESC [ ... (final byte 0x40–0x7E)
/// - OSC sequences: ESC ] ... (terminated by BEL or ST)
/// - Two-byte ESC sequences: ESC + single byte
/// - Bare CR (\r) is consumed (line content replaces itself)
fn strip_ansi(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            0x1b => {
                i += 1;
                if i >= bytes.len() {
                    break;
                }
                match bytes[i] {
                    b'[' => {
                        // CSI sequence: consume until final byte (0x40–0x7E)
                        i += 1;
                        while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                            i += 1;
                        }
                        if i < bytes.len() {
                            i += 1; // consume final byte
                        }
                    }
                    b']' => {
                        // OSC sequence: consume until BEL (0x07) or ST (ESC \)
                        i += 1;
                        while i < bytes.len() {
                            if bytes[i] == 0x07 {
                                i += 1;
                                break;
                            }
                            if bytes[i] == 0x1b
                                && i + 1 < bytes.len()
                                && bytes[i + 1] == b'\\'
                            {
                                i += 2;
                                break;
                            }
                            i += 1;
                        }
                    }
                    _ => {
                        // Two-byte escape (e.g. ESC M, ESC 7, ESC 8)
                        i += 1;
                    }
                }
            }
            b'\r' => {
                // Carriage return — skip (newlines are \n)
                i += 1;
            }
            _ => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Interval between pane-tail snapshot writes.
#[allow(dead_code)]
const SNAPSHOT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Write ANSI-stripped plain text snapshots to disk for each pane.
///
/// Files are written atomically (write to .tmp, then rename) to
/// `~/.cas/sessions/{session_name}/pane-tail/{pane_id}.txt`.
#[allow(dead_code)]
pub(in crate::factory::daemon) fn write_pane_snapshots(
    session_name: &str,
    pane_buffers: &HashMap<String, PaneBuffer>,
    last_snapshot_at: &mut HashMap<String, std::time::Instant>,
) {
    let now = std::time::Instant::now();

    // Only proceed if at least one pane is due for a snapshot
    let any_due = pane_buffers.keys().any(|id| {
        last_snapshot_at
            .get(id)
            .map(|t| now.duration_since(*t) >= SNAPSHOT_INTERVAL)
            .unwrap_or(true)
    });
    if !any_due {
        return;
    }

    let tail_dir = dirs::home_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join(".cas")
        .join("sessions")
        .join(session_name)
        .join("pane-tail");

    // Create dir once (idempotent)
    if let Err(e) = std::fs::create_dir_all(&tail_dir) {
        tracing::warn!("Failed to create pane-tail dir: {e}");
        return;
    }

    for (pane_id, buffer) in pane_buffers {
        let due = last_snapshot_at
            .get(pane_id)
            .map(|t| now.duration_since(*t) >= SNAPSHOT_INTERVAL)
            .unwrap_or(true);
        if !due {
            continue;
        }

        let text = buffer.as_plain_text();
        let dest = tail_dir.join(format!("{pane_id}.txt"));
        let tmp = tail_dir.join(format!("{pane_id}.txt.tmp"));

        match std::fs::write(&tmp, text.as_bytes()) {
            Ok(()) => {
                if let Err(e) = std::fs::rename(&tmp, &dest) {
                    tracing::warn!("Failed to rename pane-tail snapshot for {pane_id}: {e}");
                }
            }
            Err(e) => {
                tracing::warn!("Failed to write pane-tail snapshot for {pane_id}: {e}");
            }
        }

        last_snapshot_at.insert(pane_id.clone(), now);
    }
}

/// Render a `TerminalSnapshot` as raw ANSI escape sequences.
///
/// After a PTY resize the virtual terminal reflows content to the new
/// dimensions. This function captures that reflowed viewport as ANSI bytes
/// suitable for replaying into a web terminal emulator (ghostty-web / xterm.js),
/// preserving colors, bold/italic, and cursor position.
pub(super) fn snapshot_to_ansi(snap: &TerminalSnapshot, in_alt_screen: bool) -> Vec<u8> {
    let cap = (snap.rows as usize) * (snap.cols as usize) * 4;
    let mut buf = Vec::with_capacity(cap);
    let mut tmp = String::new();

    // RIS resets modes, attributes, cursor state, and both screen buffers. An
    // arbitrary PTY tail can never make this guarantee because it may begin
    // inside an escape sequence or depend on modes set before the slice.
    buf.extend_from_slice(b"\x1bc");

    // The snapshot is taken from the currently visible buffer.  When that is
    // an alternate screen, enter it before replaying the rows: a live Ink UI
    // subsequently sends cursor-addressed incremental redraws and assumes
    // that its alternate buffer is still selected.
    if in_alt_screen {
        buf.extend_from_slice(b"\x1b[?1049h");
    }

    // Reset attributes, clear screen, cursor home.
    buf.extend_from_slice(b"\x1b[0m\x1b[2J\x1b[H");

    let mut prev_fg: (u8, u8, u8) = (0, 0, 0);
    let mut prev_bg: (u8, u8, u8) = (0, 0, 0);
    let mut prev_flags: u32 = 0;

    for row in 0..snap.rows {
        // Move cursor to start of row
        tmp.clear();
        let _ = write!(tmp, "\x1b[{};1H", row + 1);
        buf.extend_from_slice(tmp.as_bytes());

        for col in 0..snap.cols {
            let idx = (row as usize) * (snap.cols as usize) + (col as usize);
            let cell = &snap.cells[idx];

            // Emit SGR sequence when style changes
            if cell.fg != prev_fg || cell.bg != prev_bg || cell.flags != prev_flags {
                emit_sgr(&mut buf, cell.fg, cell.bg, cell.flags);
                prev_fg = cell.fg;
                prev_bg = cell.bg;
                prev_flags = cell.flags;
            }

            // Write character
            let ch = char::from_u32(cell.codepoint).unwrap_or(' ');
            let mut char_buf = [0u8; 4];
            buf.extend_from_slice(ch.encode_utf8(&mut char_buf).as_bytes());
        }
    }

    // Reset attributes, then position cursor
    buf.extend_from_slice(b"\x1b[0m");
    tmp.clear();
    let _ = write!(tmp, "\x1b[{};{}H", snap.cursor.y + 1, snap.cursor.x + 1);
    buf.extend_from_slice(tmp.as_bytes());

    buf
}

/// Emit an SGR (Select Graphic Rendition) escape sequence into `buf`.
fn emit_sgr(buf: &mut Vec<u8>, fg: (u8, u8, u8), bg: (u8, u8, u8), flags: u32) {
    // Start with reset so each SGR is self-contained
    let mut params = String::from("\x1b[0");

    if flags & STYLE_BOLD != 0 {
        params.push_str(";1");
    }
    if flags & STYLE_FAINT != 0 {
        params.push_str(";2");
    }
    if flags & STYLE_ITALIC != 0 {
        params.push_str(";3");
    }
    if flags & STYLE_UNDERLINE != 0 {
        params.push_str(";4");
    }
    if flags & STYLE_INVERSE != 0 {
        params.push_str(";7");
    }
    if flags & STYLE_INVISIBLE != 0 {
        params.push_str(";8");
    }
    if flags & STYLE_STRIKETHROUGH != 0 {
        params.push_str(";9");
    }

    // 24-bit fg color (skip if default black)
    if fg != (0, 0, 0) {
        let _ = write!(params, ";38;2;{};{};{}", fg.0, fg.1, fg.2);
    }
    // 24-bit bg color (skip if default black)
    if bg != (0, 0, 0) {
        let _ = write!(params, ";48;2;{};{};{}", bg.0, bg.1, bg.2);
    }

    params.push('m');
    buf.extend_from_slice(params.as_bytes());
}

impl FactoryDaemon {
    /// Buffer raw PTY bytes for a pane. Called for EVERY PaneOutput event,
    /// regardless of whether anyone is watching. This ensures the buffer
    /// is warm when a viewer attaches.
    pub(super) fn buffer_pane_output(&mut self, pane_id: &str, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.pane_buffers
            .entry(pane_id.to_string())
            .or_default()
            .append(data);
    }

    /// Rebuild all pane ring buffers from current terminal snapshots.
    ///
    /// Called after a PTY resize so the buffers contain ANSI bytes
    /// rendered at the new dimensions (the virtual terminal reflows
    /// content on resize). Without this, the buffer would hold a mix
    /// of old-size and new-size bytes which looks garbled.
    pub(super) fn rebuild_pane_buffers_from_snapshots(&mut self) {
        let pane_ids: Vec<String> = self.pane_buffers.keys().cloned().collect();
        for pane_id in pane_ids {
            if let Some(pane) = self.app.mux.get(&pane_id) {
                if let Ok(snapshot) = pane.get_full_snapshot() {
                    let ansi = snapshot_to_ansi(&snapshot, pane.is_in_alt_screen());
                    if let Some(buffer) = self.pane_buffers.get_mut(&pane_id) {
                        buffer.replace_with(ansi);
                    }
                }
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;

    // app-test #[test]
    pub fn strip_ansi_plain_text_unchanged() {
        assert_eq!(strip_ansi(b"hello world"), "hello world");
    }

    // app-test #[test]
    pub fn strip_ansi_removes_sgr() {
        // ESC[1;31m = bold red, ESC[0m = reset
        assert_eq!(strip_ansi(b"\x1b[1;31mERROR\x1b[0m: bad"), "ERROR: bad");
    }

    // app-test #[test]
    pub fn strip_ansi_removes_csi_cursor() {
        // ESC[H = cursor home, ESC[2J = clear screen
        assert_eq!(strip_ansi(b"\x1b[H\x1b[2Jhello"), "hello");
    }

    // app-test #[test]
    pub fn strip_ansi_removes_osc_bel() {
        // OSC terminated by BEL: ESC]0;title BEL
        let mut input = Vec::new();
        input.extend_from_slice(b"\x1b]0;my title\x07");
        input.extend_from_slice(b"content");
        assert_eq!(strip_ansi(&input), "content");
    }

    // app-test #[test]
    pub fn strip_ansi_removes_osc_st() {
        // OSC terminated by ST (ESC \): ESC]0;title ESC\
        assert_eq!(strip_ansi(b"\x1b]0;title\x1b\\content"), "content");
    }

    // app-test #[test]
    pub fn strip_ansi_removes_two_byte_escapes() {
        // ESC M = reverse index, ESC 7 = save cursor
        assert_eq!(strip_ansi(b"\x1bM\x1b7hello"), "hello");
    }

    // app-test #[test]
    pub fn strip_ansi_removes_carriage_return() {
        assert_eq!(strip_ansi(b"hello\r\nworld"), "hello\nworld");
    }

    // app-test #[test]
    pub fn strip_ansi_complex_pty_output() {
        // Simulates real PTY output with mixed sequences
        let input = b"\x1b[0m\x1b[2J\x1b[H\x1b[1;32m$\x1b[0m cargo build\r\n   \x1b[1;33mCompiling\x1b[0m cas v0.1.0\r\n";
        let result = strip_ansi(input);
        assert_eq!(result, "$ cargo build\n   Compiling cas v0.1.0\n");
    }

    // app-test #[test]
    pub fn pane_buffer_as_plain_text() {
        let mut buf = PaneBuffer::default();
        buf.append(b"\x1b[1;31mhello\x1b[0m world");
        assert_eq!(buf.as_plain_text(), "hello world");
    }

    // app-test #[test]
    pub fn pane_buffer_keeps_only_the_bounded_recent_tail() {
        let mut buf = PaneBuffer::default();
        let bytes = vec![b'x'; PANE_BUFFER_CAPACITY + 97];
        buf.append(&bytes);

        assert_eq!(buf.as_bytes().len(), PANE_BUFFER_CAPACITY);
    }

    // app-test #[test]
    pub fn pathological_raw_tail_starts_mid_sgr_but_keyframe_is_authoritative() {
        let styled_cell = b"\x1b[38;2;215;119;87mX";
        let mut raw = Vec::with_capacity(styled_cell.len() * 30_000);
        for _ in 0..30_000 {
            raw.extend_from_slice(styled_cell);
        }
        let mut ring = PaneBuffer::default();
        ring.append(&raw);
        let tail = ring.as_bytes();
        let tail_start = raw.len() - tail.len();
        let preceding_escape = raw[..tail_start]
            .iter()
            .rposition(|byte| *byte == b'\x1b')
            .expect("fixture must have an SGR before the sliced boundary");

        assert_eq!(tail.len(), PANE_BUFFER_CAPACITY);
        assert_ne!(tail[0], b'\x1b');
        assert!(
            !raw[preceding_escape..tail_start].contains(&b'm'),
            "the bounded raw tail fixture must begin inside an SGR sequence"
        );
        assert!(!tail.windows(4).any(|window| window == b"\x1b[2J"));
        assert!(!tail.windows(3).any(|window| window == b"\x1b[H"));

        let snapshot = TerminalSnapshot {
            cells: vec![cas_factory_protocol::TerminalCell {
                codepoint: 'X' as u32,
                fg: (215, 119, 87),
                bg: (0, 0, 0),
                flags: 0,
                width: 1,
            }],
            cursor: cas_factory_protocol::CursorPosition { x: 0, y: 0 },
            cols: 1,
            rows: 1,
        };
        let keyframe = snapshot_to_ansi(&snapshot, false);

        assert!(keyframe.starts_with(b"\x1bc\x1b[0m\x1b[2J\x1b[H"));
        assert!(keyframe.len() < 128 * 1024);
    }

    // app-test #[test]
    pub fn snapshot_replay_reenters_alternate_screen_before_ink_redraws() {
        let snapshot = TerminalSnapshot {
            cells: vec![cas_factory_protocol::TerminalCell {
                codepoint: 'x' as u32,
                fg: (0, 0, 0),
                bg: (0, 0, 0),
                flags: 0,
                width: 1,
            }],
            cursor: cas_factory_protocol::CursorPosition { x: 0, y: 0 },
            cols: 1,
            rows: 1,
        };

        let replay = snapshot_to_ansi(&snapshot, true);
        assert!(replay.starts_with(b"\x1bc\x1b[?1049h\x1b[0m\x1b[2J\x1b[H"));
        assert!(replay.ends_with(b"\x1b[0m\x1b[1;1H"));
    }

    // app-test #[test]
    pub fn snapshot_keyframe_always_starts_at_an_escape_boundary_and_resets_modes() {
        let snapshot = TerminalSnapshot {
            cells: vec![cas_factory_protocol::TerminalCell {
                codepoint: 'x' as u32,
                fg: (0, 0, 0),
                bg: (0, 0, 0),
                flags: 0,
                width: 1,
            }],
            cursor: cas_factory_protocol::CursorPosition { x: 0, y: 0 },
            cols: 1,
            rows: 1,
        };

        let replay = snapshot_to_ansi(&snapshot, false);
        assert!(replay.starts_with(b"\x1bc\x1b[0m\x1b[2J\x1b[H"));
        assert!(replay.windows(3).any(|window| window == b"\x1b[H"));
        assert!(!replay.starts_with(b"["), "a keyframe cannot begin mid-CSI");
    }
}
