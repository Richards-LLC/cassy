//! Reads an oversized Codex `error` record from its file in bounded memory.
use std::io::{BufRead, Read, Seek, SeekFrom};

use super::BUDGET_NEEDLES;
use crate::factory_auth_health::MODEL_REFUSAL_NEEDLES;

const ERROR_SCAN_BLOCK: u64 = 64 * 1024;
const ERROR_SCAN_OVERLAP: usize = 128;
const ERROR_HEAD_MAX: usize = 64;
const ERROR_WALK_DEPTH: usize = 4;

type Phrases = Vec<&'static str>;

/// What an oversized `error` record says, pulled through one 64 KiB block at a
/// time so memory stays bounded however long a field is: the phrases of the
/// message the shared classifier selects (`innermost_error_message`: `error`
/// before `message`, provider JSON held in a string unwrapped), plus those of
/// [`BUDGET_NEEDLES`] met in `error`, `message` or `codex_error_info`, joined
/// as a stand-in `message`; and the `codex_error_info` string.
pub(super) fn error_evidence(file: &mut std::fs::File, start: u64, end: u64) -> Option<(String, Option<String>)> {
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut src = FileBytes(std::io::BufReader::with_capacity(
        ERROR_SCAN_BLOCK as usize,
        file.by_ref().take(end - start),
    ));
    let mut budget = Phrases::new();
    let (mut error, mut message, mut info) = (None, None, None);
    members(&mut src, &mut budget, |key, src, budget| {
        if key != "payload" {
            return pass_over(src);
        }
        members(src, budget, |key, src, budget| {
            match key {
                "error" => error = walk(src, 1, budget)?,
                "message" => message = walk(src, 1, budget)?,
                "codex_error_info" => {
                    if peek_token(src)? == b'"' {
                        src.pull();
                        info = Decoded::new(src).finish(budget).head;
                    } else {
                        walk(src, 1, budget)?;
                    }
                }
                _ => return pass_over(src),
            }
            Some(())
        })
    })?;
    let mut phrases = error.or(message).unwrap_or_default();
    for phrase in budget {
        if !phrases.contains(&phrase) {
            phrases.push(phrase);
        }
    }
    Some((phrases.join(" "), info))
}

/// The needle phrases `innermost_error_message` would pick from the JSON value
/// `src` is at (`None`: it picks nothing); each of [`BUDGET_NEEDLES`] met
/// anywhere in it goes to `budget`. The outer `None` is malformed JSON.
fn walk(src: &mut dyn JsonBytes, depth: usize, budget: &mut Phrases) -> Option<Option<Phrases>> {
    match peek_token(src)? {
        b'"' if depth <= ERROR_WALK_DEPTH => {
            src.pull();
            let mut text = Decoded::new(src);
            let nested = if peek_token(&mut text) == Some(b'{') {
                walk(&mut text, depth + 1, budget)
                    .filter(|_| peek_token(&mut text).is_none())
                    .flatten()
            } else {
                None
            };
            let text = text.finish(budget);
            Some(nested.or_else(|| (!text.blank).then_some(text.found)))
        }
        b'{' if depth <= ERROR_WALK_DEPTH => {
            let (mut error, mut message) = (None, None);
            members(src, budget, |key, src, budget| {
                let child = walk(src, depth + 1, budget)?;
                match key {
                    "error" => error = child,
                    "message" => message = child,
                    _ => {}
                }
                Some(())
            })?;
            Some(error.or(message))
        }
        _ => pass_over(src).map(|()| None),
    }
}

/// Calls `each` with the key and value position of every member of the JSON
/// object `src` is at; `each` consumes the value. A key past `ERROR_HEAD_MAX`
/// is passed as empty.
fn members(
    src: &mut dyn JsonBytes,
    budget: &mut Phrases,
    mut each: impl FnMut(&str, &mut dyn JsonBytes, &mut Phrases) -> Option<()>,
) -> Option<()> {
    expect(src, b'{')?;
    if peek_token(src)? == b'}' {
        src.pull();
        return Some(());
    }
    loop {
        expect(src, b'"')?;
        let key = Decoded::new(src).finish(budget).head.unwrap_or_default();
        expect(src, b':')?;
        each(&key, src, budget)?;
        match peek_token(src)? {
            b',' => {
                src.pull();
            }
            b'}' => {
                src.pull();
                return Some(());
            }
            _ => return None,
        }
    }
}

fn expect(src: &mut dyn JsonBytes, byte: u8) -> Option<()> {
    if peek_token(src)? != byte {
        return None;
    }
    src.pull();
    Some(())
}

fn peek_token(src: &mut dyn JsonBytes) -> Option<u8> {
    while let Some(byte) = src.peek() {
        if !matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
            return Some(byte);
        }
        src.pull();
    }
    None
}

/// Consumes one JSON value without reading it.
fn pass_over(src: &mut dyn JsonBytes) -> Option<()> {
    let mut depth = 0usize;
    loop {
        match peek_token(src)? {
            b'"' => {
                src.pull();
                loop {
                    match src.pull()? {
                        b'"' => break,
                        b'\\' => {
                            src.pull()?;
                        }
                        _ => {}
                    }
                }
                if depth == 0 {
                    return Some(());
                }
            }
            b'{' | b'[' => {
                src.pull();
                depth += 1;
            }
            b'}' | b']' | b',' if depth == 0 => return Some(()),
            b'}' | b']' => {
                src.pull();
                depth -= 1;
                if depth == 0 {
                    return Some(());
                }
            }
            _ => {
                src.pull();
            }
        }
    }
}

/// A JSON value's bytes, pulled one at a time: the record in the file, or the
/// decoded text of a string inside it.
trait JsonBytes {
    fn peek(&mut self) -> Option<u8>;
    fn pull(&mut self) -> Option<u8>;
}

struct FileBytes<'a>(std::io::BufReader<std::io::Take<&'a mut std::fs::File>>);

impl JsonBytes for FileBytes<'_> {
    fn peek(&mut self) -> Option<u8> {
        self.0.fill_buf().ok()?.first().copied()
    }
    fn pull(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.0.consume(1);
        Some(byte)
    }
}

/// The unescaped text of the JSON string `src` is inside, up to its closing
/// quote. It keeps the needle phrases passed through, in one block plus an
/// overlap so none is cut in two, the first bytes, and whether all was blank.
struct Decoded<'a> {
    src: &'a mut dyn JsonBytes,
    queued: std::collections::VecDeque<u8>,
    ended: bool,
    window: Vec<u8>,
    found: Phrases,
    head: Vec<u8>,
    blank: bool,
}

struct Text {
    found: Phrases,
    head: Option<String>,
    blank: bool,
}

impl<'a> Decoded<'a> {
    fn new(src: &'a mut dyn JsonBytes) -> Self {
        Self {
            src,
            queued: Default::default(),
            ended: false,
            window: Vec::new(),
            found: Phrases::new(),
            head: Vec::new(),
            blank: true,
        }
    }

    /// Reads the rest of the string; its [`BUDGET_NEEDLES`] join `budget`.
    fn finish(mut self, budget: &mut Phrases) -> Text {
        while self.pull().is_some() {}
        self.sweep();
        for phrase in BUDGET_NEEDLES {
            if self.found.contains(&phrase) && !budget.contains(&phrase) {
                budget.push(phrase);
            }
        }
        Text {
            found: self.found,
            head: (self.head.len() <= ERROR_HEAD_MAX).then(|| String::from_utf8_lossy(&self.head).into_owned()),
            blank: self.blank,
        }
    }

    fn sweep(&mut self) {
        {
            let text = String::from_utf8_lossy(&self.window);
            for &phrase in MODEL_REFUSAL_NEEDLES.iter().chain(&BUDGET_NEEDLES) {
                if !self.found.contains(&phrase) && text.contains(phrase) {
                    self.found.push(phrase);
                }
            }
        }
        let keep = self.window.len().saturating_sub(ERROR_SCAN_OVERLAP);
        self.window.drain(..keep);
    }

    fn escape(&mut self) -> char {
        match self.src.pull() {
            Some(b'b') => '\u{8}',
            Some(b'f') => '\u{c}',
            Some(b'n') => '\n',
            Some(b'r') => '\r',
            Some(b't') => '\t',
            Some(b'u') => {
                let hex: String = (0..4).filter_map(|_| self.src.pull()).map(char::from).collect();
                u32::from_str_radix(&hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .unwrap_or('\u{fffd}')
            }
            Some(other) => char::from(other),
            None => '\u{fffd}',
        }
    }
}

impl JsonBytes for Decoded<'_> {
    fn peek(&mut self) -> Option<u8> {
        while self.queued.is_empty() && !self.ended {
            match self.src.pull() {
                Some(b'\\') => {
                    let decoded = self.escape();
                    self.queued.extend(decoded.encode_utf8(&mut [0; 4]).bytes());
                }
                Some(b'"') | None => self.ended = true,
                Some(byte) => self.queued.push_back(byte),
            }
        }
        self.queued.front().copied()
    }
    fn pull(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.queued.pop_front();
        self.blank &= byte.is_ascii_whitespace();
        if self.head.len() <= ERROR_HEAD_MAX {
            self.head.push(byte);
        }
        self.window.push(byte.to_ascii_lowercase());
        if self.window.len() >= ERROR_SCAN_BLOCK as usize {
            self.sweep();
        }
        Some(byte)
    }
}
