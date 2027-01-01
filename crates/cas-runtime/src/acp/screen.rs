//! The conversation above, the composer below it.
use std::io::Write;

use cas_mux::transport::AcpAdapter;
use serde_json::Value;

pub(super) struct Screen {
    adapter: &'static dyn AcpAdapter,
    out: Box<dyn Write + Send>,
    /// The composer rows on screen now.
    drawn: Vec<String>,
    /// Model text with no line end yet, and the message it belongs to.
    partial: String,
    message: Value,
}

impl Screen {
    pub fn new(adapter: &'static dyn AcpAdapter, out: Box<dyn Write + Send>) -> Self {
        Self { adapter, out, drawn: Vec::new(), partial: String::new(), message: Value::Null }
    }

    fn write(&mut self, text: &str) {
        let _ = self.out.write_all(text.as_bytes()).and_then(|()| self.out.flush());
    }

    /// The bytes that take the composer off the screen.
    fn erase(&mut self) -> String {
        match std::mem::take(&mut self.drawn).len() {
            0 => String::new(),
            1 => "\r\x1b[J".into(),
            rows => format!("\r\x1b[{}A\x1b[J", rows - 1),
        }
    }

    pub fn line(&mut self, text: &str) {
        self.end_stream();
        self.print(text);
    }

    fn print(&mut self, text: &str) {
        let erased = self.erase();
        self.write(&format!("{erased}{}\r\n", printable(text)));
    }

    /// Show whole lines of a message as they complete.
    pub fn stream(&mut self, text: &str, message: &Value) {
        if *message != self.message {
            self.end_stream();
            self.message = message.clone();
        }
        self.partial.push_str(text);
        while let Some((line, rest)) = self.partial.split_once('\n') {
            let (line, rest) = (line.to_owned(), rest.to_owned());
            self.partial = rest;
            self.print(&line);
        }
    }

    pub fn end_stream(&mut self) {
        let partial = std::mem::take(&mut self.partial);
        if !partial.trim().is_empty() {
            self.print(&partial);
        }
    }

    pub fn composer(&mut self, draft: String, busy: bool) {
        if !busy {
            self.end_stream();
        }
        let width = width();
        // One row each: a wrapped row could not be erased again.
        let rows: Vec<String> = self.adapter.composer(crate::harness_policy::is_supervisor_from_env(), &printable(draft.lines().last().unwrap_or_default()), busy, width)
            .into_iter().map(|row| row.chars().take(width).collect()).collect();
        if rows != self.drawn {
            let erased = self.erase();
            self.write(&format!("{erased}{}", rows.join("\r\n")));
            self.drawn = rows;
        }
    }

    pub fn clear(&mut self) {
        self.drawn.clear();
        self.partial.clear();
        self.write("\x1b[2J\x1b[H");
    }

    pub fn close(&mut self) {
        self.end_stream();
        let erased = self.erase();
        self.write(&erased);
    }
}

/// Text from the model or a tool must not drive the terminal.
fn printable(text: &str) -> String {
    text.chars().map(|c| if c == '\t' { ' ' } else { c }).filter(|c| !c.is_control()).collect()
}

fn width() -> usize {
    // SAFETY: the kernel fills the zeroed struct; a failure leaves it zero.
    let size = unsafe {
        let mut size = std::mem::zeroed::<libc::winsize>();
        libc::ioctl(1, libc::TIOCGWINSZ, &mut size);
        size
    };
    // Leave the last column free, so no terminal wraps a full row.
    if size.ws_col > 1 { usize::from(size.ws_col) - 1 } else { 79 }
}
