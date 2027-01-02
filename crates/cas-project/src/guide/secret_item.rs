//! Reveals, creates or rotates one 1Password field of the current project, for a person at their own terminal.
//! Values travel only between that terminal and `op`, in buffers that never reallocate and are cleared on drop.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, anyhow, bail, ensure};
use cas_runtime::config::operator_policy::{InvocationContext, operator_action_refusal};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use zeroize::Zeroizing;

use super::hitchhiker::{MACHINE_CREDENTIALS, installed};
use super::{Caller, Guide, GuideError, RunRefusal};
use crate::bounded_process::Command;

const VALUE_LIMIT: usize = 64 * 1024;
const ITEM_LIMIT: usize = 1024 * 1024;

type Secret = Zeroizing<Vec<u8>>;
type Object<'a> = BTreeMap<String, &'a RawValue>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretAction {
    Reveal,
    Create,
    Rotate,
}

/// One field in the current project's dev or prod vault. No other vault can be named.
#[derive(Debug, Clone, Copy)]
pub struct SecretTarget<'a> {
    pub prod: bool,
    pub item: &'a str,
    pub field: &'a str,
}

/// Every refusal comes before `op` starts. `terminal` is where the person types and reads, `/dev/tty` outside tests.
/// Returns the vault that was used.
pub fn secret_item(
    action: SecretAction,
    target: SecretTarget<'_>,
    guide: &Guide,
    caller: &Caller,
    context: &InvocationContext,
    terminal: &Path,
) -> Result<String> {
    if let Some(refusal) =
        operator_action_refusal("Revealing or changing a project secret", "run `cas guide secret` yourself from your own terminal", context)
    {
        bail!(refusal);
    }
    if let Some(name) = MACHINE_CREDENTIALS.iter().find(|name| context.env_names.contains(**name)) {
        bail!("refused: {name} is set, and a machine credential cannot reveal or change secrets; unset it and sign in to 1Password yourself");
    }
    let SecretTarget { prod, item, field } = target;
    ensure!(
        referable(item) && referable(field),
        "item and field names may hold only letters, digits, spaces, `.`, `_` and `-`, and must start with a letter, digit or `_`"
    );
    let root = caller.project_root.as_deref().ok_or(GuideError::UntrustedRoot { reason: "this folder is not in a Cassy project" })?;
    let entry = guide.preview(root)?;
    ensure!(entry.revision.is_some(), "this project has no saved Guide entry, so it has no vaults yet; run `cas guide onboard` first");
    let vault = if prod { entry.project.vaults.prod } else { entry.project.vaults.dev };
    let program = installed(guide, caller, "op").ok_or(RunRefusal::NoOp)?;
    let op = |args: &[&str]| {
        let mut command = Command::new(&program);
        command.args(args).stderr(Stdio::null());
        for name in MACHINE_CREDENTIALS {
            command.env_remove(name);
        }
        command
    };
    let mut tty = File::options()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(terminal)
        .context("your terminal could not be opened")?;

    if action == SecretAction::Reveal {
        let value = capture(op(&["read", "--no-newline", &format!("op://{vault}/{item}/{field}")]))?;
        show(&mut tty, std::str::from_utf8(&value).map_err(|_| anyhow!("the value is not text, so it was not shown"))?)?;
        return Ok(vault);
    }

    let listed = capture(op(&["item", "list", "--vault", &vault, "--format", "json"]))?;
    let listed: Vec<Listed> = serde_json::from_slice(&listed).map_err(|_| unreadable())?;
    let same: Vec<&Listed> = listed.iter().filter(|listed| listed.title == item).collect();
    let id = match (action, same.as_slice()) {
        (SecretAction::Create, []) => None,
        (SecretAction::Create, _) => bail!("{vault} already has an item named {item}; nothing was written"),
        (_, [one]) => Some(one.id.as_str()),
        (_, []) => bail!("{vault} has no item named {item}; nothing was written"),
        _ => bail!("{vault} has more than one item named {item}; rename one in 1Password first. Nothing was written"),
    };
    let value = ask(&mut tty, &format!("Value for {field} (hidden). Type or paste it, then press Ctrl-D. Ctrl-C cancels."))?;
    let verb = if id.is_some() { "Replace" } else { "Create" };
    confirm(&mut tty, &format!("{verb} {field} of item {item} in {vault}? Press y to confirm, any other key to cancel."))?;
    let value = std::str::from_utf8(&value)?;
    match id {
        None => {
            let new = New { title: item, category: "API_CREDENTIAL", fields: [NewField { id: field, label: field, r#type: "CONCEALED", value }] };
            send(op(&["item", "create", "--vault", &vault, "-"]), &json(&new)?)
        }
        Some(id) => {
            let current = capture(op(&["item", "get", id, "--vault", &vault, "--format", "json", "--reveal"]))?;
            send(op(&["item", "edit", id, "--vault", &vault]), &replaced(&current, field, value)?)
        }
    }?;
    Ok(vault)
}

#[derive(Deserialize)]
struct Listed {
    id: String,
    title: String,
}

#[derive(Serialize)]
struct New<'a> {
    title: &'a str,
    category: &'a str,
    fields: [NewField<'a>; 1],
}

#[derive(Serialize)]
struct NewField<'a> {
    id: &'a str,
    label: &'a str,
    r#type: &'a str,
    value: &'a str,
}

/// Whether an `op://` reference can name it, and `op` cannot read it as a flag.
fn referable(name: &str) -> bool {
    name.len() <= 128
        && name.trim() == name
        && name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || " ._-".contains(c))
}

fn unreadable() -> anyhow::Error {
    anyhow!("the 1Password CLI answered in a format Cassy cannot read; nothing was written")
}

/// `op item edit` replaces the whole item, so every other part is passed back byte for byte.
fn replaced(item: &[u8], field: &str, value: &str) -> Result<Secret> {
    #[derive(Deserialize)]
    struct Name {
        #[serde(default)]
        id: String,
        #[serde(default)]
        label: String,
    }
    fn parse<'a, T: Deserialize<'a>>(json: &'a [u8]) -> Result<T> {
        serde_json::from_slice(json).map_err(|_| unreadable())
    }
    let mut item: Object = parse(item)?;
    // op's JSON cannot carry a passkey or an attached file, so the edit would delete it.
    let category: String = parse(item.get("category").ok_or_else(unreadable)?.get().as_bytes())?;
    ensure!(
        category != "LOGIN" && !item.contains_key("files"),
        "1Password could drop this item's passkey or files; rotate it in the 1Password app. Nothing was written"
    );
    let mut fields: Vec<&RawValue> = parse(item.get("fields").ok_or_else(unreadable)?.get().as_bytes())?;
    let mut found = Vec::new();
    for (i, raw) in fields.iter().enumerate() {
        let name: Name = parse(raw.get().as_bytes())?;
        if name.id == field || name.label == field {
            found.push(i);
        }
    }
    let [index] = found[..] else { bail!("the item does not have exactly one field named {field}; nothing was written") };
    let mut changed: Object = parse(fields[index].get().as_bytes())?;
    let value = json(&value)?;
    changed.insert("value".into(), parse(&value)?);
    let changed = json(&changed)?;
    fields[index] = parse(&changed)?;
    let fields = json(&fields)?;
    item.insert("fields".into(), parse(&fields)?);
    json(&item)
}

/// Serializes into a buffer of fixed size, so no copy is left behind by growth.
fn json(value: &impl Serialize) -> Result<Secret> {
    let mut buffer = Zeroizing::new(vec![0; 2 * ITEM_LIMIT]);
    let mut rest = &mut buffer[..];
    serde_json::to_writer(&mut rest, value).map_err(|_| anyhow!("the item is too large; nothing was written"))?;
    let used = 2 * ITEM_LIMIT - rest.len();
    buffer.truncate(used);
    Ok(buffer)
}

fn capture(mut command: Command) -> Result<Secret> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).spawn().context("the 1Password CLI could not start")?;
    let mut buffer = Zeroizing::new(vec![0; ITEM_LIMIT]);
    let mut used = 0;
    let mut whole = false;
    if let Some(mut output) = child.stdout.take() {
        while used < ITEM_LIMIT && !whole {
            match output.read(&mut buffer[used..]) {
                Ok(0) => whole = true,
                Ok(n) => used += n,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    }
    let status = child.wait().context("the 1Password CLI could not be followed")?;
    ensure!(
        status.success() && whole,
        "1Password could not read that; check that you are signed in, have access to the vault and named an existing item and field. Nothing was written"
    );
    buffer.truncate(used);
    Ok(buffer)
}

/// `op` echoes the saved item, so its output goes to /dev/null and only its exit status is used.
fn send(mut command: Command, item: &[u8]) -> Result<()> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .context("the 1Password CLI could not start; nothing was written")?;
    // The CLI runs with the default SIGPIPE, which would end Cassy here, without an answer, if `op` stopped reading.
    // SAFETY: ignoring a signal installs no handler, and the earlier setting is put back below.
    let sigpipe = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let sent = child.stdin.take().is_some_and(|mut input| input.write_all(item).is_ok());
    let saved = child.wait().is_ok_and(|status| status.success());
    // SAFETY: `sigpipe` is the setting that signal returned above.
    unsafe { libc::signal(libc::SIGPIPE, sigpipe) };
    ensure!(sent && saved, "1Password did not confirm the write, so check the item in 1Password before trying again");
    Ok(())
}

/// A terminal without echo or line editing. Entering and leaving discard unread input, so the rest of a paste
/// never reaches a later prompt or the shell.
struct RawTerminal<'a> {
    tty: &'a mut File,
    saved: libc::termios,
    /// Written on the way out.
    farewell: &'static [u8],
}

impl<'a> RawTerminal<'a> {
    fn enter(tty: &'a mut File, farewell: &'static [u8]) -> Result<Self> {
        // SAFETY: termios is plain data, the descriptor is open and both pointers are valid for each call.
        let saved = unsafe {
            let mut saved: libc::termios = std::mem::zeroed();
            ensure!(libc::tcgetattr(tty.as_raw_fd(), &mut saved) == 0, "your terminal settings could not be read");
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            ensure!(libc::tcsetattr(tty.as_raw_fd(), libc::TCSAFLUSH, &raw) == 0, "your terminal could not hide input");
            saved
        };
        Ok(Self { tty, saved, farewell })
    }

    fn key(&mut self) -> Result<u8> {
        let mut key = Zeroizing::new([0]);
        self.tty.read_exact(&mut key[..]).context("your terminal closed; nothing was written")?;
        Ok(key[0])
    }
}

impl Drop for RawTerminal<'_> {
    fn drop(&mut self) {
        let _ = self.tty.write_all(self.farewell);
        // SAFETY: the descriptor is open and `saved` came from tcgetattr.
        unsafe { libc::tcsetattr(self.tty.as_raw_fd(), libc::TCSAFLUSH, &self.saved) };
    }
}

fn ask(tty: &mut File, prompt: &str) -> Result<Secret> {
    let mut terminal = RawTerminal::enter(tty, b"\r\n")?;
    terminal.tty.write_all(prompt.as_bytes())?;
    let mut value = Zeroizing::new(Vec::with_capacity(VALUE_LIMIT));
    loop {
        match terminal.key()? {
            0x03 => bail!("cancelled; nothing was written"),
            0x04 => break,
            0x08 | 0x7f => while value.pop().is_some_and(|byte: u8| byte & 0xc0 == 0x80) {},
            _ if value.len() == VALUE_LIMIT => bail!("the value is longer than 64 KiB; nothing was written"),
            b'\r' => value.push(b'\n'),
            byte => value.push(byte),
        }
    }
    while value.last() == Some(&b'\n') {
        value.pop();
    }
    let text = std::str::from_utf8(&value).map_err(|_| anyhow!("the value is not text; nothing was written"))?;
    ensure!(!text.is_empty(), "the value is empty; nothing was written");
    ensure!(!text.contains(|c: char| c.is_control() && c != '\n' && c != '\t'), "the value holds a control key; nothing was written");
    Ok(value)
}

fn confirm(tty: &mut File, question: &str) -> Result<()> {
    let mut terminal = RawTerminal::enter(tty, b"\r\n")?;
    terminal.tty.write_all(question.as_bytes())?;
    ensure!(matches!(terminal.key()?, b'y' | b'Y'), "cancelled; nothing was written");
    Ok(())
}

/// Shows the value on the alternate screen, which scrollback does not keep, one page at a time.
fn show(tty: &mut File, value: &str) -> Result<()> {
    // SAFETY: winsize is plain data and the descriptor is open. A failed call leaves the zeros.
    let size = unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        libc::ioctl(tty.as_raw_fd(), libc::TIOCGWINSZ, &mut size);
        size
    };
    let (columns, rows) = if size.ws_col < 8 || size.ws_row < 4 { (80, 24) } else { (size.ws_col as usize, size.ws_row as usize) };
    let mut terminal = RawTerminal::enter(tty, b"\x1b[2J\x1b[H\x1b[?1049l")?;
    terminal.tty.write_all(b"\x1b[?1049h\x1b[2J\x1b[H")?;
    let (mut row, mut column) = (1, 0);
    for (i, c) in value.char_indices() {
        // Control characters are spelled out, so a value cannot drive the terminal.
        let width = if c.is_control() { c.escape_default().count() } else if c.is_ascii() { 1 } else { 2 };
        if c == '\n' || column + width > columns {
            (row, column) = (row + 1, 0);
        }
        if row > rows - 2 {
            terminal.tty.write_all(b"\r\n\r\nPress any key for the next page.")?;
            terminal.key()?;
            terminal.tty.write_all(b"\x1b[2J\x1b[H")?;
            row = 1;
        } else if c == '\n' {
            terminal.tty.write_all(b"\r\n")?;
        }
        if c == '\n' {
            continue;
        }
        if c.is_control() {
            write!(terminal.tty, "{}", c.escape_default())?;
        } else {
            terminal.tty.write_all(&value.as_bytes()[i..i + c.len_utf8()])?;
        }
        column += width;
    }
    terminal.tty.write_all(b"\r\n\r\nPress any key to clear.")?;
    terminal.key()?;
    Ok(())
}
