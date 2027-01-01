//! The pane's keystrokes, as prompts and cancels.

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Key {
    /// Text for the model, whatever it says.
    Prompt(String),
    /// A line that starts with a typed `!` or `/`. Pasted text is never one.
    Command(String),
    Cancel,
}

#[derive(Default)]
pub(super) struct Composer {
    draft: Vec<u8>,
    /// Input that may still be the start of a longer sequence.
    pending: Vec<u8>,
    pasting: bool,
    /// The draft's first visible character was typed, not pasted.
    typed: bool,
}

impl Composer {
    pub fn draft(&self) -> String {
        String::from_utf8_lossy(&self.draft).into_owned()
    }

    fn push(&mut self, byte: u8) {
        if self.draft.trim_ascii().is_empty() {
            self.typed = !self.pasting;
        }
        self.draft.push(byte);
    }

    fn submit(&mut self) -> Key {
        let text = String::from_utf8_lossy(&std::mem::take(&mut self.draft)).trim().to_owned();
        if self.typed && text.starts_with(['!', '/']) { Key::Command(text) } else { Key::Prompt(text) }
    }

    fn cancel(&mut self) -> Key {
        self.draft.clear();
        Key::Cancel
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Key> {
        self.pending.extend_from_slice(bytes);
        let mut keys = Vec::new();
        let input = std::mem::take(&mut self.pending);
        let mut at = 0;
        while let Some(&byte) = input.get(at) {
            let rest = &input[at..];
            if self.pasting {
                if rest.starts_with(PASTE_END) {
                    self.pasting = false;
                    at += PASTE_END.len();
                } else if PASTE_END.starts_with(rest) {
                    break;
                } else {
                    self.push(byte);
                    at += 1;
                }
                continue;
            }
            match byte {
                0x1b => match sequence_length(rest) {
                    Some(length) => {
                        self.pasting = rest.starts_with(PASTE_START);
                        at += length;
                        continue;
                    }
                    // Nothing follows yet; `rest` decides after a pause.
                    None => break,
                },
                b'\r' => keys.push(self.submit()),
                0x03 => keys.push(self.cancel()),
                // Ctrl+U
                0x15 => self.draft.clear(),
                0x7f | 0x08 => {
                    while self.draft.pop().is_some_and(|byte| byte & 0xc0 == 0x80) {}
                }
                b'\n' | b'\t' | 0x20.. => self.push(byte),
                _ => {}
            }
            at += 1;
        }
        self.pending = input[at..].to_vec();
        keys
    }

    /// No more input came: an Esc on its own is the Esc key.
    pub fn rest(&mut self) -> Vec<Key> {
        if self.pasting || self.pending.is_empty() {
            return Vec::new();
        }
        let lone = std::mem::take(&mut self.pending) == [0x1b];
        lone.then(|| self.cancel()).into_iter().collect()
    }
}

/// The length of the escape sequence `input` starts with, or `None` while it is incomplete.
fn sequence_length(input: &[u8]) -> Option<usize> {
    match input.get(1)? {
        b'[' => input[2..].iter().position(|byte| (0x40..=0x7e).contains(byte)).map(|end| end + 3),
        b'O' => (input.len() > 2).then_some(3),
        // Esc, then an unrelated key.
        0x1b => Some(1),
        _ => Some(2),
    }
}
