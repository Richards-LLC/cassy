//! Compact numbered screen index, actions with diffs, and settled frames.

use super::lease::{Sdk, run};
use crate::bounded_process::Command;
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Dumps the active window without uiautomator's wait for an idle screen.
/// Source and build steps: `CasUiDump.java`.
const DUMP_HELPER: &[u8] = include_bytes!("cas-ui-dump.dex");
/// Bump with the helper, so a device never runs an older copy.
const DUMP_HELPER_PATH: &str = "/data/local/tmp/cas-ui-dump-1.dex";
const DUMP_PATH: &str = "/data/local/tmp/cas-ui.xml";

/// A screen that is still moving after this long is reported as streaming.
const SETTLE_LIMIT: Duration = Duration::from_secs(3);
/// How long a recipe step waits for its element to appear.
const FIND_LIMIT: Duration = Duration::from_secs(10);
const LABEL_CHARS: usize = 80;

#[derive(Debug, Clone, Subcommand)]
pub enum Action {
    /// Launch a package, a package/.Activity or a deep link
    Open { target: String },
    /// Tap an element by index number, label or id
    Tap { element: String },
    /// Tap a field, then type into it
    Type { element: String, text: String },
    /// Press a key, such as BACK, ENTER or HOME
    Key { name: String },
    /// Move the finger up, down, left or right
    Swipe { direction: Direction },
}

#[derive(Debug, Clone, Copy, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Direction { Up, Down, Left, Right }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Element {
    pub n: usize,
    kind: String,
    pub label: String,
    id: String,
    state: String,
    x: i32,
    y: i32,
}

impl Element {
    /// The element without its number, which is what a diff compares.
    fn describe(&self) -> String {
        let mut line = self.kind.clone();
        if !self.label.is_empty() {
            line.push_str(&format!(" {:?}", self.label));
        }
        if !self.id.is_empty() {
            line.push_str(&format!(" #{}", self.id));
        }
        line + &self.state
    }

    fn line(&self) -> String {
        format!("{} {}", self.n, self.describe())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Screen {
    package: String,
    width: u32,
    height: u32,
    settled: bool,
    elements: Vec<Element>,
}

impl Screen {
    pub fn heading(&self) -> String {
        format!("{} {}x{} {}", self.package, self.width, self.height, if self.settled { "settled" } else { "streaming" })
    }

    pub fn render(&self) -> String {
        std::iter::once(self.heading()).chain(self.elements.iter().map(Element::line)).collect::<Vec<_>>().join("\n")
    }

    /// No frame has been read into this screen yet.
    pub fn is_unread(&self) -> bool {
        self.width == 0
    }

    pub fn is_settled(&self) -> bool {
        self.settled
    }

    /// Exact label or id first, then a case-insensitive label fragment.
    pub fn find(&self, wanted: &str) -> Option<&Element> {
        let lower = wanted.to_lowercase();
        self.elements.iter().find(|e| e.label == wanted || (!e.id.is_empty() && e.id == wanted))
            .or_else(|| self.elements.iter().find(|e| e.label.to_lowercase().contains(&lower)))
    }

    /// Keep the numbers of elements that survived, then describe the rest.
    /// Matching the id alone recognises a field or counter whose text changed.
    fn renumber_from(&mut self, before: &Screen) -> Vec<String> {
        let mut left: Vec<Option<&Element>> = before.elements.iter().map(Some).collect();
        let mut kept: Vec<Option<&Element>> = vec![None; self.elements.len()];
        type Same = fn(&Element, &Element) -> bool;
        let passes: [Same; 2] = [
            |a, b| a.kind == b.kind && a.id == b.id && a.label == b.label,
            |a, b| a.kind == b.kind && a.id == b.id && !a.id.is_empty(),
        ];
        for same in passes {
            for (at, element) in self.elements.iter().enumerate().filter(|(at, _)| kept[*at].is_none()).collect::<Vec<_>>() {
                kept[at] = left.iter_mut().find(|old| old.is_some_and(|old| same(old, element))).and_then(Option::take);
            }
        }
        let mut next = before.elements.iter().map(|e| e.n).max().unwrap_or(0);
        let mut diff = Vec::new();
        for (element, old) in self.elements.iter_mut().zip(kept) {
            match old {
                Some(old) => {
                    element.n = old.n;
                    if old.describe() != element.describe() {
                        diff.push(format!("~ {}", element.line()));
                    }
                }
                None => {
                    next += 1;
                    element.n = next;
                    diff.push(format!("+ {}", element.line()));
                }
            }
        }
        let gone: Vec<&Element> = left.into_iter().flatten().collect();
        if gone.len() == before.elements.len() && !gone.is_empty() {
            diff.push("- everything else".into());
        } else {
            diff.extend(gone.into_iter().map(|old| format!("- {}", old.line())));
        }
        if diff.is_empty() {
            diff.push("no change".into());
        }
        diff
    }
}

/// One raw RGBA frame.
pub struct Frame {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl Frame {
    /// `screencap` without -p: width, height, format, then (Android 9+) a
    /// colour space, all little-endian u32, then the pixels.
    fn parse(raw: &[u8]) -> Result<Self> {
        let word = |at: usize| raw.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let (Some(width), Some(height), Some(format)) = (word(0), word(4), word(8)) else {
            bail!("screencap returned no frame");
        };
        ensure!(matches!(format, 1 | 2), "unsupported screencap pixel format {format}");
        let size = width as usize * height as usize * 4;
        ensure!(size > 0 && [12, 16].contains(&raw.len().wrapping_sub(size)), "truncated screencap frame");
        Ok(Self { width, height, pixels: raw[raw.len() - size..].to_vec() })
    }

    /// Under 0.5% of pixels differ, so a clock or a caret does not count as motion.
    fn is_still(&self, other: &Self) -> bool {
        if (self.width, self.height) != (other.width, other.height) {
            return false;
        }
        let moved = self.pixels.chunks_exact(4).zip(other.pixels.chunks_exact(4)).filter(|(a, b)| a != b).count();
        moved * 200 < self.pixels.len() / 4
    }

    pub fn is_black(&self) -> bool {
        self.pixels.chunks_exact(4).all(|pixel| pixel[..3] == [0, 0, 0])
    }

    pub fn note(&self, settled: bool) -> String {
        let motion = if settled { "settled" } else { "still moving" };
        if self.is_black() { format!("{motion}, all black: the window may set FLAG_SECURE") } else { motion.into() }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let file = std::fs::File::create(path).with_context(|| format!("create {}", path.display()))?;
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&self.pixels)?;
        Ok(writer.finish()?)
    }
}

pub struct Device {
    adb: PathBuf,
    pub serial: String,
    /// The index the caller last saw, which gives its numbers their meaning.
    state: PathBuf,
}

impl Device {
    pub fn new(sdk: &Sdk, root: &Path, serial: &str) -> Self {
        let port = serial.strip_prefix("emulator-").unwrap_or(serial);
        Self {
            adb: sdk.adb.clone(),
            serial: format!("emulator-{port}"),
            state: super::lease::screen_state(root, port),
        }
    }

    /// adb drops the device for about a second after some snapshot restores. An
    /// offline device ran nothing, so the command is safe to send again.
    fn adb(&self, args: &[&str], limit: Duration) -> Result<Vec<u8>> {
        let send = |args: &[&str], limit| run(Command::new(&self.adb).args(["-s", &self.serial]).args(args), limit);
        send(args, limit).or_else(|error| {
            let message = error.to_string();
            if !message.contains("device offline") && !message.contains("' not found") {
                return Err(error);
            }
            send(&["wait-for-device"], Duration::from_secs(30))?;
            send(args, limit)
        })
    }

    pub fn shell(&self, script: &str) -> Result<String> {
        let out = self.adb(&["shell", script], Duration::from_secs(20))?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// A dropped connection also ends `exec-out` early with status 0.
    fn frame(&self) -> Result<Frame> {
        let capture = || Frame::parse(&self.adb(&["exec-out", "screencap"], Duration::from_secs(10))?);
        capture().or_else(|_| capture())
    }

    /// Capture back to back until two comparisons in a row show no motion.
    /// The captures pace themselves, so nothing here sleeps.
    pub fn settle(&self) -> Result<(Frame, bool)> {
        let start = Instant::now();
        let mut frame = self.frame()?;
        let mut still = 0;
        while still < 2 {
            if start.elapsed() > SETTLE_LIMIT {
                return Ok((frame, false));
            }
            let next = self.frame()?;
            still = if next.is_still(&frame) { still + 1 } else { 0 };
            frame = next;
        }
        Ok((frame, true))
    }

    /// The helper never waits for idle, so a streaming screen reads as fast as
    /// a still one. It is not started before it is installed: app_process would
    /// abort and leave its own trace in the crash log. Stock uiautomator, which can wait forever, is only for a
    /// device that cannot run the helper, and is bounded.
    fn dump(&self, frame: &Frame) -> Result<String> {
        let helper = format!(
            "rm -f {DUMP_PATH}; [ -f {DUMP_HELPER_PATH} ] && CLASSPATH=/system/framework/uiautomator.jar:{DUMP_HELPER_PATH} app_process /system/bin CasUiDump {DUMP_PATH} {} {} >/dev/null 2>&1; cat {DUMP_PATH}",
            frame.width, frame.height);
        let is_dump = |xml: &String| xml.contains("<hierarchy");
        if let Some(xml) = self.shell(&helper).ok().filter(is_dump) {
            return Ok(xml);
        }
        let local = tempfile::NamedTempFile::new()?;
        std::fs::write(local.path(), DUMP_HELPER)?;
        self.adb(&["push", &local.path().to_string_lossy(), DUMP_HELPER_PATH], Duration::from_secs(20))?;
        if let Some(xml) = self.shell(&helper).ok().filter(is_dump) {
            return Ok(xml);
        }
        self.shell(&format!("rm -f {DUMP_PATH}; uiautomator dump {DUMP_PATH} >/dev/null; cat {DUMP_PATH}")).ok()
            .filter(is_dump).context("the screen could not be read: the dump helper failed and uiautomator found no idle state")
    }

    /// Read the screen as it is now, numbered from 1.
    fn read(&self) -> Result<(Screen, Frame)> {
        let (frame, settled) = self.settle()?;
        Ok((self.read_at(&frame, settled)?, frame))
    }

    fn read_at(&self, frame: &Frame, settled: bool) -> Result<Screen> {
        let mut screen = parse_hierarchy(&self.dump(frame)?)?;
        (screen.width, screen.height, screen.settled) = (frame.width, frame.height, settled);
        Ok(screen)
    }

    fn remember(&self, screen: &Screen) -> Result<()> {
        std::fs::write(&self.state, serde_json::to_vec(screen)?).with_context(|| format!("write {}", self.state.display()))
    }

    fn last_seen(&self) -> Option<Screen> {
        serde_json::from_slice(&std::fs::read(&self.state).ok()?).ok()
    }

    pub fn index(&self) -> Result<Screen> {
        let (screen, _) = self.read()?;
        self.remember(&screen)?;
        Ok(screen)
    }

    /// Act on the index the caller saw and report what changed since.
    pub fn act(&self, action: &Action) -> Result<(Screen, Vec<String>)> {
        let before = match self.last_seen() {
            Some(screen) => screen,
            None => self.index()?,
        };
        let find = |wanted: &str| {
            wanted.parse().ok().and_then(|n: usize| before.elements.iter().find(|e| e.n == n))
                .or_else(|| before.find(wanted))
                .with_context(|| format!("no element {wanted:?} on\n{}", before.render()))
        };
        self.perform(action, &before, find)?;
        let (screen, diff, _) = self.observe(&before)?;
        Ok((screen, diff))
    }

    /// Read the screen again, keeping the numbers `before` gave its elements.
    pub fn observe(&self, before: &Screen) -> Result<(Screen, Vec<String>, Frame)> {
        let (mut screen, frame) = self.read()?;
        let diff = screen.renumber_from(before);
        self.remember(&screen)?;
        Ok((screen, diff, frame))
    }

    /// Reread the screen until `wanted` is on it. One that had to appear may
    /// still be moving, so its position is read again once the frame settles.
    pub fn wait_for(&self, wanted: &str) -> Result<Screen> {
        let start = Instant::now();
        let glance = || self.read_at(&self.frame()?, false);
        let mut screen = glance()?;
        if screen.find(wanted).is_some() {
            return Ok(screen);
        }
        while start.elapsed() < FIND_LIMIT {
            screen = glance()?;
            if screen.find(wanted).is_some() {
                screen = self.read()?.0;
                if screen.find(wanted).is_some() {
                    return Ok(screen);
                }
            }
        }
        bail!("{wanted:?} did not appear on\n{}", self.read()?.0.render())
    }

    pub fn perform<'a>(&self, action: &Action, screen: &Screen, find: impl Fn(&str) -> Result<&'a Element>) -> Result<()> {
        let quote = |text: &str| shell_words::quote(text).into_owned();
        match action {
            Action::Open { target } => {
                let out = if target.contains("://") {
                    self.shell(&format!("am start -W -a android.intent.action.VIEW -d {}", quote(target)))?
                } else if target.contains('/') {
                    self.shell(&format!("am start -W -n {}", quote(target)))?
                } else {
                    self.shell(&format!("monkey -p {} -c android.intent.category.LAUNCHER 1", quote(target)))?
                };
                // Both tools can report a failure with exit status 0.
                ensure!(!out.contains("Error") && !out.contains("No activities found"), "could not open {target}: {}", out.trim());
            }
            Action::Tap { element } => self.tap(find(element)?)?,
            Action::Type { element, text } => {
                // `input text` has no Unicode path and reads %s as a space.
                ensure!(text.chars().all(|c| c == ' ' || c.is_ascii_graphic()) && !text.contains("%s"),
                    "type accepts printable ASCII without %s");
                self.tap(find(element)?)?;
                // The command error would repeat the text, which may be a credential.
                self.shell(&format!("input text {}", quote(&text.replace(' ', "%s"))))
                    .map_err(|_| anyhow::anyhow!("could not type into {element:?}"))?;
            }
            Action::Key { name } => {
                ensure!(name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'), "invalid key {name:?}");
                self.shell(&format!("input keyevent {}", name.to_uppercase()))?;
            }
            Action::Swipe { direction } => {
                let (w, h) = (screen.width, screen.height);
                let (near_w, far_w, near_h, far_h) = (w / 4, w * 3 / 4, h * 3 / 10, h * 7 / 10);
                let (x1, y1, x2, y2) = match direction {
                    Direction::Up => (w / 2, far_h, w / 2, near_h),
                    Direction::Down => (w / 2, near_h, w / 2, far_h),
                    Direction::Left => (far_w, h / 2, near_w, h / 2),
                    Direction::Right => (near_w, h / 2, far_w, h / 2),
                };
                self.shell(&format!("input swipe {x1} {y1} {x2} {y2} 300"))?;
            }
        }
        Ok(())
    }

    fn tap(&self, element: &Element) -> Result<()> {
        self.shell(&format!("input tap {} {}", element.x, element.y)).map(drop)
    }
}

#[derive(Default)]
struct Node {
    parent: Option<usize>,
    package: String,
    class: String,
    id: String,
    /// Text, else description, else hint.
    label: String,
    state: String,
    centre: Option<(i32, i32)>,
    actionable: bool,
    scrollable: bool,
}

/// Keep what a person can read or operate. A control takes the text inside it
/// as its label, unless it contains other controls.
fn parse_hierarchy(xml: &str) -> Result<Screen> {
    use quick_xml::events::Event;
    let xml = &xml[xml.find("<hierarchy").context("no UI hierarchy")?..];
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut nodes: Vec<Node> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    loop {
        match reader.read_event().context("parse UI hierarchy")? {
            Event::Start(tag) if tag.name().as_ref() == b"node" => {
                nodes.push(parse_node(&tag, open.last().copied())?);
                open.push(nodes.len() - 1);
            }
            Event::Empty(tag) if tag.name().as_ref() == b"node" => nodes.push(parse_node(&tag, open.last().copied())?),
            Event::End(tag) if tag.name().as_ref() == b"node" => { open.pop(); }
            Event::Eof => break,
            _ => {}
        }
    }
    let control_above = |at: usize| {
        std::iter::successors(nodes[at].parent, |up| nodes[*up].parent).find(|up| nodes[*up].actionable)
    };
    let mut has_controls = vec![false; nodes.len()];
    for at in (0..nodes.len()).filter(|at| nodes[*at].actionable || nodes[*at].scrollable) {
        for up in std::iter::successors(nodes[at].parent, |up| nodes[*up].parent) {
            has_controls[up] = true;
        }
    }
    let mut labels: Vec<Vec<&str>> = vec![Vec::new(); nodes.len()];
    let mut listed = vec![false; nodes.len()];
    for (at, node) in nodes.iter().enumerate() {
        let owner = control_above(at).filter(|up| !has_controls[*up] && !node.actionable && !node.scrollable);
        if let Some(up) = owner {
            if nodes[up].label.is_empty() && !node.label.is_empty() {
                labels[up].push(&node.label);
            }
            continue;
        }
        if !node.label.is_empty() {
            labels[at].push(&node.label);
        }
        listed[at] = node.centre.is_some() && (node.actionable || node.scrollable || !node.label.is_empty());
    }
    let mut screen = Screen { package: nodes.first().map(|n| n.package.clone()).unwrap_or_default(), ..Screen::default() };
    for (at, node) in nodes.iter().enumerate().filter(|(at, _)| listed[*at]) {
        let label = crate::ui::widgets::truncate(&labels[at].join(" "), LABEL_CHARS);
        // An unnamed wrapper around other controls says nothing.
        if label.is_empty() && node.id.is_empty() && has_controls[at] && !node.scrollable {
            continue;
        }
        let (x, y) = node.centre.unwrap_or_default();
        screen.elements.push(Element {
            n: screen.elements.len() + 1, kind: kind(node).into(), label, id: node.id.clone(), state: node.state.clone(), x, y,
        });
    }
    Ok(screen)
}

fn kind(node: &Node) -> &'static str {
    let class = node.class.rsplit('.').next().unwrap_or_default();
    match class {
        _ if class.contains("EditText") => "field",
        _ if class.contains("Switch") || class.contains("Toggle") => "switch",
        _ if class.contains("CheckBox") => "checkbox",
        _ if class.contains("RadioButton") => "radio",
        _ if node.actionable => "button",
        _ if node.scrollable => "scroll",
        _ if class.contains("Image") => "image",
        _ => "text",
    }
}

fn parse_node(tag: &quick_xml::events::BytesStart, parent: Option<usize>) -> Result<Node> {
    let mut node = Node { parent, ..Node::default() };
    let (mut text, mut description, mut hint) = (String::new(), String::new(), String::new());
    let (mut password, mut enabled) = (false, true);
    for attribute in tag.attributes().with_checks(false) {
        let attribute = attribute.context("parse UI node")?;
        let value = attribute.unescape_value().context("parse UI node")?;
        let on = value == "true";
        match attribute.key.as_ref() {
            b"package" => node.package = value.into_owned(),
            b"class" => node.class = value.into_owned(),
            b"resource-id" => node.id = value.rsplit('/').next().unwrap_or_default().to_owned(),
            b"text" => text = value.split_whitespace().collect::<Vec<_>>().join(" "),
            b"content-desc" => description = value.split_whitespace().collect::<Vec<_>>().join(" "),
            b"hint" => hint = value.into_owned(),
            b"clickable" | b"long-clickable" | b"checkable" => node.actionable |= on,
            b"scrollable" => node.scrollable = on,
            b"password" => password = on,
            b"enabled" => enabled = on,
            b"checked" if on => node.state.push_str(" checked"),
            b"selected" if on => node.state.push_str(" selected"),
            b"focused" if on => node.state.push_str(" focused"),
            b"bounds" => node.centre = centre(&value),
            _ => {}
        }
    }
    if !enabled {
        node.state.push_str(" disabled");
    }
    if password {
        // Never copy a secret into the index, the state file or a bundle.
        text = if text.is_empty() { String::new() } else { "(password)".into() };
    }
    node.label = [text, description, hint].into_iter().find(|label| !label.is_empty()).unwrap_or_default();
    Ok(node)
}

/// `[left,top][right,bottom]`; an element with no area cannot be tapped.
fn centre(bounds: &str) -> Option<(i32, i32)> {
    let edges: Vec<i32> = bounds.split(['[', ']', ',']).filter_map(|edge| edge.parse().ok()).collect();
    let [left, top, right, bottom] = edges[..] else { return None };
    (right > left && bottom > top).then_some(((left + right) / 2, (top + bottom) / 2))
}
