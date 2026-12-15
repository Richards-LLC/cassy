//! What the `theme` MCP tool and `cas theme` do (docs/design/hub-web/agent-themes.md §3).
//!
//! Both are thin callers of [`Themes`]. Everything here blocks: an async caller
//! uses `spawn_blocking`. A change only writes [`ThemeStore`]; the hub's watcher
//! announces it to Commander.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::capture::{self, Capture, CapturesUnavailable, Shots};
use super::library::{
    LibrarySpec, LibraryTheme, MAX_LIBRARY_SCENE_BYTES, MAX_LIBRARY_SPEC_BYTES, ThemeImage, ThemeLibrary,
};
use super::show::{self, ShowStore};
use super::store::{AppliedTheme, Author, Intent, RevertTo, ThemeChoice, ThemeState, ThemeStore, mood_interval};
use super::{
    ContrastReport, Refusal, RefusalCode, Role, RoleOverrides, Seeds, Solved, SolvedTheme,
    ThemeSpec, colourways, contrast, default_colourway, solve, surface,
};

/// Application services used by themes and Fixy, bound at compile time by the CLI.
pub(crate) struct Host;

pub(crate) trait ThemeFixyHost {
    fn find_saved_secret(cas_dir: &Path, project: &Path, name: &str) -> anyhow::Result<Option<PathBuf>>;
    fn save_secret(cas_dir: &Path, project: &Path, name: &str, value: &str) -> anyhow::Result<PathBuf>;
    fn default_hub_root() -> anyhow::Result<PathBuf>;
    fn hub_running(root: &Path) -> bool;
    fn paired_browsers(root: &Path, now: DateTime<Utc>) -> Option<usize>;
    fn machine_id(root: &Path) -> anyhow::Result<String>;
    fn commander_capture_asset(name: &str) -> Option<(&'static [u8], &'static str)>;
    fn scene_wrapper() -> String;
    fn scene_wrapper_csp(frame_ancestor: &str) -> String;
    fn scene_csp(frame_ancestor: &str) -> String;
}

/// Keep integration tests on the real MCP and command paths.
#[cfg(test)]
pub(crate) trait ThemeFixyTestHost {
    type CasCore;
    type CasService;
    type IdRequest;
    type TaskCloseRequest;
    type FixyCommands;
    type HubRuntimePaths;

    fn run_fixy(
        command: &Self::FixyCommands,
        cas_root: &Path,
        json: bool,
        confirm: &dyn Fn(&str) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()>;
}

/// A preview is good for this long, then `set` wants a fresh one.
pub fn preview_ttl() -> Duration {
    Duration::minutes(30)
}

/// Roles whose sessions may change the theme: supervisors, interactive
/// sessions, and the operator at a terminal. Factory workers may not.
fn may_change(role: &str) -> bool {
    matches!(role, "supervisor" | "standard" | "operator")
}

fn unwritable(error: impl std::fmt::Display) -> Refusal {
    Refusal::new(RefusalCode::HubStateUnwritable, format!("theme state could not be saved: {error}"))
}

fn out_of_bounds(message: impl Into<String>) -> Refusal {
    Refusal::new(RefusalCode::OutOfBounds, message)
}

/// What `preview` leaves next to the captures, and what `set` trusts.
#[derive(Debug, Serialize, Deserialize)]
struct SavedPreview {
    preview_id: String,
    previewed_at: DateTime<Utc>,
    theme: SolvedTheme,
    report: ContrastReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spec: Option<ThemeSpec>,
    /// Whether the agent was shown captures, or only the contrast report.
    captured: bool,
}

/// A solved theme, its contrast report and its captures (or why there are none).
#[derive(Debug)]
pub struct Preview {
    pub preview_id: String,
    pub theme: SolvedTheme,
    pub report: ContrastReport,
    pub report_path: PathBuf,
    pub captures: Result<Vec<Capture>, CapturesUnavailable>,
}

impl Preview {
    /// The compact answer: the solved theme, what moved, the tightest pairs
    /// and where the captures and the full report are. The theme's CSS is
    /// the caller's own text, so only its length is said back.
    pub fn summary(&self) -> Value {
        let mut pairs: Vec<_> = self.report.pairs.iter().collect();
        pairs.sort_by(|a, b| (a.ratio - a.floor).total_cmp(&(b.ratio - b.floor)));
        let tightest: Vec<_> = pairs.into_iter().take(8).collect();
        let mut theme = json!(self.theme);
        if let Some(css) = &self.theme.css {
            theme["css"] = json!(format!("{} characters, as sent", css.chars().count()));
        }
        if let Some(scene) = &self.theme.scene {
            theme["scene"] = json!(format!("{} bytes, as sent", scene.len()));
        }
        let mut summary = json!({
            "preview_id": self.preview_id,
            "valid_for_minutes": preview_ttl().num_minutes(),
            "theme": theme,
            "contrast": {
                "pairs_checked": self.report.pairs.len(),
                "pairs_failed": self.report.pairs.iter().filter(|pair| !pair.pass).count(),
                "adjusted": self.report.adjusted,
                "tightest": tightest,
                "report_path": self.report_path,
            },
        });
        match &self.captures {
            Ok(captures) => summary["captures"] = json!(captures),
            Err(unavailable) => summary["captures_unavailable"] = json!(unavailable),
        }
        summary
    }
}

/// What `set` was asked to apply. Exactly one source is allowed.
#[derive(Debug, Default)]
pub struct SetRequest {
    /// A raw spec was supplied: refused, because the agent has to look first.
    pub spec: bool,
    pub preview_id: Option<String>,
    pub history_id: Option<String>,
    pub colourway: Option<String>,
    /// `requested` or `mood`.
    pub intent: Option<String>,
}

pub struct Themes {
    store: ThemeStore,
    hub_root: PathBuf,
}

#[derive(Serialize)]
pub(crate) struct LibraryRename {
    pub theme: LibraryTheme,
    pub state: Option<ThemeState>,
    pub warning: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct LibraryDelete {
    pub deleted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<ThemeState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

impl Themes {
    pub fn new(hub_root: &Path) -> Self {
        Self { store: ThemeStore::new(hub_root), hub_root: hub_root.to_owned() }
    }

    /// This user's machine hub: `~/.cas/hub`.
    pub fn for_user() -> Result<Self, Refusal> {
        Ok(Self::new(&Host::default_hub_root().map_err(unwritable)?))
    }

    pub(crate) fn for_project(cas_root: &Path) -> Result<Self, Refusal> {
        let mut themes = Self::for_user()?;
        themes.store = themes.store.in_project(cas_root);
        Ok(themes)
    }

    pub(crate) fn save_history(&self, ids: &[String], team: &str) -> Result<Vec<String>, Refusal> {
        self.store.save_history(ids, team)
    }

    fn previews(&self) -> PathBuf {
        self.store.dir().join("previews")
    }

    /// The current theme, who set it, the history, the built-in colourways
    /// and the vocabulary a spec is written in.
    pub fn read(&self, now: DateTime<Utc>) -> Result<Value, Refusal> {
        let state = self.store.read().map_err(unwritable)?;
        let history: Vec<_> = state
            .history
            .iter()
            .map(describe_entry)
            .collect();
        let shows: Vec<Value> = ShowStore::new(self.store.dir()).read().map_err(unwritable)?.fired.iter().map(show::ShowRecord::summary).collect();
        let next_mood_set_at = state.last_mood_set_at.map(|last| last + mood_interval()).filter(|next| *next > now);
        let current = match &state.current {
            Some(applied) => json!(applied),
            None => json!({"id": default_choice().id(), "choice": default_choice(), "default": true}),
        };
        Ok(json!({
            "current": current,
            "revision": state.revision,
            "set_at": state.set_at,
            "owner": state.owner,
            "mood_themes": state.mood_themes,
            "next_mood_set_at": next_mood_set_at,
            "history": history,
            "shows": shows,
            "colourways": colourways(),
            "default_colourway": default_colourway(),
            "vocabulary": vocabulary(),
        }))
    }

    /// Solves `spec`, photographs it, and records the preview that `set` will
    /// accept for the next 30 minutes. A theme whose own CSS or image leaves
    /// text unreadable on the captured page is refused, naming the lines.
    /// Previews run one at a time per hub.
    pub fn preview(&self, spec: Value, now: DateTime<Utc>) -> Result<Preview, Refusal> {
        self.preview_with(spec, now, capture::capture)
    }

    pub fn preview_with(
        &self,
        spec: Value,
        now: DateTime<Utc>,
        shoot: impl FnOnce(&Path, &ThemeChoice) -> Result<Shots, CapturesUnavailable>,
    ) -> Result<Preview, Refusal> {
        let mut spec: ThemeSpec = serde_json::from_value(spec)
            .map_err(|error| out_of_bounds(format!("the theme spec is not valid: {error}")))?;
        let mut solved = solve(&spec)?;
        let image = spec
            .background_image
            .take()
            .map(|path| ThemeImage::read(Path::new(&path)))
            .transpose()?;
        solved.theme.background = image.as_ref().map(ThemeImage::background);
        self.preview_solved(spec, solved, image, now, shoot)
    }

    pub(crate) fn preview_library(
        &self,
        library: &ThemeLibrary,
        theme: LibrarySpec,
        now: DateTime<Utc>,
    ) -> Result<Preview, Refusal> {
        self.preview_library_with(library, theme, now, capture::capture)
    }

    pub(super) fn preview_library_with(
        &self,
        library: &ThemeLibrary,
        theme: LibrarySpec,
        now: DateTime<Utc>,
        shoot: impl FnOnce(&Path, &ThemeChoice) -> Result<Shots, CapturesUnavailable>,
    ) -> Result<Preview, Refusal> {
        let solved = theme.solve()?;
        let image = theme
            .background_image
            .as_ref()
            .map(|image| library.download_image(image))
            .transpose()?;
        self.preview_solved(theme.spec, solved, image, now, shoot)
    }

    fn preview_solved(
        &self,
        spec: ThemeSpec,
        solved: Solved,
        image: Option<ThemeImage>,
        now: DateTime<Utc>,
        shoot: impl FnOnce(&Path, &ThemeChoice) -> Result<Shots, CapturesUnavailable>,
    ) -> Result<Preview, Refusal> {
        let previews = self.previews();
        std::fs::create_dir_all(&previews).map_err(unwritable)?;
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(previews.join(".lock")).map_err(unwritable)?;
        lock.lock_exclusive().map_err(unwritable)?;

        if let Some(image) = image {
            self.keep_image(image)?;
        }
        let choice = ThemeChoice::Custom(solved.theme.clone());
        let preview_id = choice.id();

        let shots = shoot(&previews, &choice);
        // A failed capture removes its folder; the report goes in after it,
        // so the folder is also the newest one when old previews are pruned.
        let folder = previews.join(&preview_id);
        if let Ok(Shots { unreadable, .. }) = &shots
            && !unreadable.is_empty()
        {
            let _ = std::fs::remove_file(folder.join("report.json"));
            return Err(Refusal {
                pairs: unreadable.clone(),
                ..Refusal::new(
                    RefusalCode::RenderUnreadable,
                    format!("the theme's css, image, scene or skin leaves text unreadable on the page; the captures are in {}", folder.display()),
                )
            });
        }
        let captures = shots.map(|shots| shots.captures);
        std::fs::create_dir_all(&folder).map_err(unwritable)?;
        let saved = SavedPreview {
            preview_id: preview_id.clone(),
            previewed_at: now,
            theme: solved.theme.clone(),
            report: solved.report.clone(),
            spec: Some(spec),
            captured: captures.is_ok(),
        };
        let temporary = tempfile::NamedTempFile::new_in(&folder).map_err(unwritable)?;
        serde_json::to_writer_pretty(temporary.as_file(), &saved).map_err(unwritable)?;
        temporary.as_file().sync_all().map_err(unwritable)?;
        let report_path = folder.join("report.json");
        temporary.persist(&report_path).map_err(unwritable)?;
        capture::prune(&previews);
        self.prune_images();

        Ok(Preview { preview_id, theme: solved.theme, report: solved.report, report_path, captures })
    }

    pub(crate) fn library_spec(&self, preview_id: Option<&str>) -> Result<ThemeSpec, Refusal> {
        let (theme, spec) = if let Some(id) = preview_id {
            let saved = self.read_preview(id)?;
            (saved.theme, saved.spec)
        } else {
            let current = self.store.read().map_err(unwritable)?.current;
            let Some(AppliedTheme { id, choice: ThemeChoice::Custom(theme), .. }) = current else {
                return Err(out_of_bounds("preview a custom theme and save its preview_id, or apply a custom theme before saving the current theme"));
            };
            let spec = self.read_preview(&id).ok().and_then(|saved| saved.spec);
            (theme, spec)
        };
        self.spec_from_theme(theme, spec)
    }

    pub(super) fn spec_for_save(&self, id: &str, theme: SolvedTheme) -> Result<ThemeSpec, Refusal> {
        self.spec_from_theme(theme, self.read_preview(id).ok().and_then(|saved| saved.spec))
    }

    fn spec_from_theme(&self, theme: SolvedTheme, spec: Option<ThemeSpec>) -> Result<ThemeSpec, Refusal> {
        let background_image = theme
            .background
            .as_ref()
            .map(|background| {
                if background.id.len() != 16
                    || !background.id.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    return Err(Refusal::new(
                        RefusalCode::ImageRefused,
                        "invalid saved background image id",
                    ));
                }
                capture::image_path(&self.previews(), &background.id)
                    .into_os_string()
                    .into_string()
                    .map_err(|_| {
                        Refusal::new(
                            RefusalCode::ImageRefused,
                            "the saved background location is not UTF-8",
                        )
                    })
            })
            .transpose()?;
        if let Some(mut spec) = spec {
            spec.name = theme.name;
            spec.background_image = background_image;
            return Ok(spec);
        }
        // Older themes and pruned previews have only their solved palette.
        // Use every role as an override so the target previews that palette.
        let seed = |role| theme.light.get(&role).cloned().ok_or_else(|| out_of_bounds("the saved theme has an incomplete palette"));
        Ok(ThemeSpec {
            name: theme.name,
            seeds: Seeds { canvas: seed(Role::Canvas)?, accent: seed(Role::Action)? },
            roles: RoleOverrides { light: theme.light, dark: theme.dark },
            radius: theme.radius,
            shadow: theme.shadow,
            motion: theme.motion,
            css: theme.css,
            background_image,
            surface: theme.surface,
            parts: theme.parts,
            scene: theme.scene,
        })
    }

    pub(crate) fn set_from_library(
        &self,
        author: Author,
        theme: LibrarySpec,
        library_id: Option<String>,
        preview_id: String,
        intent: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<Value, Refusal> {
        let choice = ThemeChoice::Custom(theme.solve()?.theme);
        if choice.id() != preview_id {
            return Err(Refusal::new(RefusalCode::PreviewRequired, "preview this library theme locally and look at its captures before applying it"));
        }
        if let (Some(expected), ThemeChoice::Custom(solved)) = (&theme.background_image, &choice)
            && let Some(background) = &solved.background
        {
            let image = ThemeImage::read(&capture::image_path(&self.previews(), &background.id))?;
            expected.verify(&image)?;
        }
        self.set_with_library(author, SetRequest { preview_id: Some(preview_id), intent, ..SetRequest::default() }, library_id, now)
    }

    pub(crate) fn rename_library(&self, library: &ThemeLibrary, name: &str, new_name: &str) -> Result<LibraryRename, Refusal> {
        self.store.rename_library(library, name, new_name)
    }

    pub(crate) fn delete_library(&self, library: &ThemeLibrary, name: &str) -> Result<LibraryDelete, Refusal> {
        self.store.delete_library(library, name)
    }

    /// Applies a preview the caller has seen, a history entry or a colourway.
    pub fn set(&self, author: Author, request: SetRequest, now: DateTime<Utc>) -> Result<Value, Refusal> {
        self.set_with_library(author, request, None, now)
    }

    fn set_with_library(&self, author: Author, request: SetRequest, library_id: Option<String>, now: DateTime<Utc>) -> Result<Value, Refusal> {
        require_role(&author)?;
        if request.spec {
            return Err(Refusal::new(RefusalCode::PreviewRequired, "preview the spec first, look at the captures, then set from its preview_id"));
        }
        let intent = match request.intent.as_deref() {
            Some("requested") => Intent::Requested,
            Some("mood") => Intent::Mood,
            _ => return Err(out_of_bounds("intent is `requested` (the operator asked for it) or `mood` (your own)")),
        };
        let mut captured = None;
        let state = match (request.preview_id, request.history_id, request.colourway) {
            (Some(id), None, None) => {
                let (choice, saw_captures) = self.load_preview(&id, now)?;
                captured = Some(saw_captures);
                self.store.set_with_library(choice, library_id, author, intent, now)?
            }
            (None, Some(id), None) => self.store.set_from_history(&id, author, intent, now)?,
            (None, None, Some(key)) => self.store.set(ThemeChoice::Colourway(key), author, intent, now)?,
            _ => return Err(out_of_bounds("give exactly one of preview_id, history_id or colourway")),
        };
        let mut applied = describe(&state);
        applied["revision"] = json!(state.revision);
        applied["hub_running"] = json!(self.hub_running());
        // Reach, as observed: the store of this machine's one hub is written,
        // and these browsers are paired to it. A page being open, or having
        // repainted, is not known here, so neither is claimed.
        applied["applied"] = json!({
            "hubs_written": 1,
            "browsers_paired": Host::paired_browsers(&self.hub_root, now),
        });
        if let Some(captured) = captured {
            applied["seen_captures"] = json!(captured);
        }
        applied["revert"] = json!("theme action=revert (back one step) or `cas theme revert` in a terminal");
        Ok(applied)
    }

    /// Fires a firework show in every Commander open on this machine's hub:
    /// `raw` is a show, JSON text of one, or the name of a preset. The hub
    /// announces the saved record, and each open page plays it as it arrives.
    pub fn celebrate(&self, author: Author, raw: Value, now: DateTime<Utc>) -> Result<Value, Refusal> {
        require_role(&author)?;
        let show = show::validate(show::resolve(raw)?)?;
        let duration_ms = show::duration_ms(&show);
        let record = ShowStore::new(self.store.dir()).fire(show, author, now)?;
        let hub_running = self.hub_running();
        let mut fired = record.summary();
        fired["duration_ms"] = json!(duration_ms);
        fired["hub_running"] = json!(hub_running);
        if !hub_running {
            fired["note"] = json!("no Commander hub is running on this machine, so nothing played; a show is not kept for later");
        }
        Ok(fired)
    }

    pub(super) fn recent_show(&self, seq: u64) -> Result<Value, Refusal> {
        ShowStore::new(self.store.dir())
            .read()
            .map_err(unwritable)?
            .fired.into_iter()
            .find(|record| record.seq == seq)
            .map(|record| record.show)
            .ok_or_else(|| out_of_bounds(format!("no recent show with seq {seq} on this machine; read lists recent shows")))
    }

    /// Goes back one step, or to the default colourway.
    pub fn revert(&self, author: Author, to: Option<&str>, now: DateTime<Utc>) -> Result<Value, Refusal> {
        require_role(&author)?;
        let to = match to {
            None | Some("previous") => RevertTo::Previous,
            Some("default") => RevertTo::Default,
            Some(_) => return Err(out_of_bounds("`to` is `previous` or `default`")),
        };
        let state = self.store.revert(to, author, now)?;
        let mut applied = describe(&state);
        applied["revision"] = json!(state.revision);
        applied["hub_running"] = json!(self.hub_running());
        Ok(applied)
    }

    fn read_preview(&self, id: &str) -> Result<SavedPreview, Refusal> {
        if id.len() != 16 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(out_of_bounds("preview_id is the 16-character id a preview returned"));
        }
        let missing = || Refusal::new(RefusalCode::PreviewRequired, format!("there is no preview `{id}` on this machine; preview the spec first"));
        let bytes = std::fs::read(self.previews().join(id).join("report.json")).map_err(|_| missing())?;
        let saved: SavedPreview = serde_json::from_slice(&bytes).map_err(|_| missing())?;
        if saved.preview_id != id || ThemeChoice::Custom(saved.theme.clone()).id() != id {
            return Err(missing());
        }
        Ok(saved)
    }

    /// The saved preview, if this machine made it in the last 30 minutes.
    fn load_preview(&self, id: &str, now: DateTime<Utc>) -> Result<(ThemeChoice, bool), Refusal> {
        let saved = self.read_preview(id)?;
        if now - saved.previewed_at > preview_ttl() {
            return Err(Refusal::new(RefusalCode::PreviewExpired, format!("preview `{id}` is older than {} minutes; preview it again", preview_ttl().num_minutes())));
        }
        if !saved.captured && saved.theme.paints_freely() {
            return Err(Refusal::new(
                RefusalCode::PreviewRequired,
                format!("preview `{id}` has css or an image and was never captured, so nothing checked that its text reads; make captures available, then preview it again"),
            ));
        }
        Ok((ThemeChoice::Custom(saved.theme), saved.captured))
    }

    fn keep_image(&self, image: ThemeImage) -> Result<(), Refusal> {
        let kept = capture::image_path(&self.previews(), &image.background().id);
        if !ThemeImage::read(&kept).is_ok_and(|existing| existing.bytes == image.bytes) {
            std::fs::create_dir_all(kept.parent().expect("an image has a folder")).map_err(unwritable)?;
            let temporary = tempfile::NamedTempFile::new_in(kept.parent().expect("an image has a folder")).map_err(unwritable)?;
            std::fs::write(temporary.path(), &image.bytes).map_err(unwritable)?;
            temporary.persist(&kept).map_err(unwritable)?;
        }
        Ok(())
    }

    fn prune_images(&self) {
        let Ok(images) = std::fs::read_dir(capture::image_path(&self.previews(), "")) else { return };
        let Ok(mut shown) = self.store.held_images() else { return };
        let mut show = |theme: &SolvedTheme| shown.extend(theme.background.iter().map(|background| background.id.clone()));
        for preview in std::fs::read_dir(self.previews()).into_iter().flatten().flatten() {
            if let Some(saved) = std::fs::read(preview.path().join("report.json")).ok().and_then(|bytes| serde_json::from_slice::<SavedPreview>(&bytes).ok()) {
                show(&saved.theme);
            }
        }
        for image in images.flatten() {
            if !shown.iter().any(|id| image.file_name().to_str() == Some(id.as_str())) {
                let _ = std::fs::remove_file(image.path());
            }
        }
    }

    fn hub_running(&self) -> bool {
        Host::hub_running(&self.hub_root)
    }
}

pub(crate) fn require_role(author: &Author) -> Result<(), Refusal> {
    if may_change(&author.role) {
        Ok(())
    } else {
        Err(Refusal::new(RefusalCode::RoleRefused, "only a supervisor or an interactive session changes Commander's theme; ask the supervisor"))
    }
}

fn default_choice() -> ThemeChoice {
    ThemeChoice::Colourway(default_colourway().to_owned())
}

fn name_of(choice: &ThemeChoice) -> &str {
    match choice {
        ThemeChoice::Colourway(key) => key,
        ThemeChoice::Custom(theme) => &theme.name,
    }
}

/// What is current after a change: id, name, author and intent.
fn describe(state: &ThemeState) -> Value {
    match &state.current {
        Some(applied) => describe_entry(applied),
        None => json!({"id": default_choice().id(), "name": default_colourway(), "default": true}),
    }
}

fn describe_entry(applied: &AppliedTheme) -> Value {
    let mut value = json!({"id": applied.id, "name": name_of(&applied.choice), "author": applied.author, "intent": applied.intent, "set_at": applied.set_at});
    if let Some(save) = &applied.library_save {
        value["library_save"] = json!(save);
    }
    value
}

const ROSE_WAVES: &str = r#".conversation-shell::before, .conversation-shell::after {
  content: ""; position: fixed; z-index: -1; left: 0; bottom: 0;
  width: 200%; height: 44%; pointer-events: none;
  background: var(--bg-active);
  mask: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 1200 200' preserveAspectRatio='none'%3E%3Cpath d='M0 80C200 0 400 0 600 80S1000 160 1200 80V200H0Z'/%3E%3C/svg%3E") repeat-x bottom / 50% 100%;
  opacity: 0.55;
  animation: rose-drift 60s linear infinite;
}
.conversation-shell::after { height: 30%; opacity: 0.4; animation-duration: 90s; animation-direction: reverse; }
@keyframes rose-drift { to { transform: translateX(-50%); } }
"#;

/// The first scene: a steel-blue claw clip tumbling across a windy sky with a
/// small person chasing it, all CSS transform animation. It is the example a
/// preview can start from, and the file Commander's scene rails are written
/// against (hub-web/src/scene-layer.ts).
const BLUSTERY_DAY_SCENE: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../hub-web/scenes/claw-clip.html"));

/// The second scene: a person with a red umbrella walking into slanted rain and
/// hopping puddles, drawn on a canvas, so it is the example that reports honest
/// `work` in its pong.
const RAIN_WALK_SCENE: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../hub-web/scenes/rain-walk.html"));

/// Panels a scene can show through: the theme's own css makes them translucent,
/// since Commander paints nothing over a scene that the theme did not open.
const SCENE_PANELS: &str = ".conversation-context, .conversation-context > *, .conversation-heading, .conversation-composer {
  background: color-mix(in oklab, var(--bg-panel) 60%, transparent) !important;
}
";

/// A small paper-seal sprite for `example_with_skin`: a still SVG as a `data:` address.
const SKIN_SEAL: &str = "data:image/svg+xml,%3Csvg%20xmlns=%27http://www.w3.org/2000/svg%27%20viewBox=%270%200%2024%2024%27%3E%3Ccircle%20cx=%2712%27%20cy=%2712%27%20r=%2710.5%27%20fill=%27none%27%20stroke=%27%232F6F73%27%20stroke-width=%271.5%27%20stroke-dasharray=%272%202%27/%3E%3Ccircle%20cx=%2712%27%20cy=%2712%27%20r=%277%27%20fill=%27%232F6F73%27%20fill-opacity=%27.18%27/%3E%3Cpath%20d=%27M12%206.5l1.6%203.4%203.7.5-2.7%202.6.7%203.7L12%2014.9%208.7%2016.7l.7-3.7L6.7%2010.4l3.7-.5z%27%20fill=%27%232F6F73%27/%3E%3C/svg%3E";

/// Where each role paints, the bounds a spec must keep, and the pairs the
/// solver guarantees, so a spec can be written without guessing.
fn vocabulary() -> Value {
    let role = |role: Role| match role {
        Role::Canvas => "the page (--bg-root)",
        Role::Mark => "hovered rows (--bg-hover)",
        Role::Surface => "panels, cards, dialogs, bubbles and the composer (--bg-panel)",
        Role::Sunken => "wells, fields and search (--bg-raised); the dark one is also the terminal colour",
        Role::Line => "hairline rules",
        Role::Edge => "control outlines, card edges and glyphs that need 3:1",
        Role::Ink => "primary text",
        Role::Ink2 => "secondary text, timestamps and meta",
        Role::Off => "offline and disabled dots, 3:1 only, never text",
        Role::Action => "the accent: focus ring, selected controls, fills that carry on-action text; action text (selected tabs, badges, links) is held at 4.5:1 on every field",
        Role::OnAction => "text on action fills: badges, avatars and the send button",
        Role::Link => "links and the verdict mark",
        Role::Select => "the open conversation row and the accent wash",
        Role::You => "the operator's bubble and the send button fill",
        Role::OnYou => "text on the you fill",
    };
    let roles: Vec<_> = Role::ALL.iter().map(|&r| json!({"role": r.name(), "paints": role(r)})).collect();

    // The shipped pair list, grouped as it is written in design-tokens.json.
    let mut pairs: Vec<(String, f64, Vec<String>)> = Vec::new();
    for pair in &contrast::shipped().light.pairs {
        let (fg, bg) = (pair.fg.name(), pair.bg.name().to_owned());
        if pairs.last().is_some_and(|(last, floor, _)| last == fg && *floor == pair.floor) {
            pairs.last_mut().expect("checked above").2.push(bg);
        } else {
            pairs.push((fg.to_owned(), pair.floor, vec![bg]));
        }
    }
    let pairs: Vec<_> = pairs.into_iter().map(|(fg, floor, on)| json!({"fg": fg, "on": on, "min_ratio": floor})).collect();

    json!({
        "roles": roles,
        "show": show::vocabulary(),
        "bounds": {
            "name": "1 to 40 characters, no newlines",
            "seeds": "canvas and accent, both #RRGGBB and required; an accent with chroma 0.05 or more may not have an OKLCH hue from 45 to 100 degrees, because amber means needs-you",
            "roles": "optional overrides per scheme (light, dark) of the roles above; each is re-solved for contrast and every move is reported",
            "radius": "whole px: container, control and tag, held to the radius.* ranges in `surface`; a surface radius knob replaces the field",
            "surface": "optional {knob: value} for the surface beyond colour: shape, type, density, depth, motion and icons; see `surface` for every knob, its range and default",
            "parts": "optional {part: {knob: value}}: the same knobs on one named part, such as a badge, the buttons or the composer; see `surface` for the part names. A part may also carry `skin`: its own colours, fill, sprites and motion; see `surface` and example_with_skin",
            "shadow": ["none", "soft", "standard", "firm"],
            "motion": {"pace": ["still", "brisk", "standard"], "easing": ["standard", "gentle", "snappy", "springy", "linear"], "effects": ["crossfade"]},
            "css": "optional, up to 100,000 characters, applied after Commander's own styles. It cannot load a file: no @import, image-set() or src(), no backslash escape outside a string, and url() only for #id or a data: image (a still PNG, JPEG, WebP or SVG)",
            "scene": format!("optional, one self-contained HTML document of up to 100,000 bytes locally: inline script, CSS, SVG and canvas, with images and fonts only as data: URLs. To save to the team library, keep the scene at or below {} KiB including inline assets and the whole JSON spec at or below {} KiB. See `scene`", MAX_LIBRARY_SCENE_BYTES / 1024, MAX_LIBRARY_SPEC_BYTES / 1024),
            "background_image": "optional absolute path on this machine of a still PNG, JPEG or WebP of up to 16 MB; it needs css, which shows it as var(--theme-background-image)",
        },
        "surface": surface::vocabulary(),
        "css": {
            "page": "The page is solid canvas. Draw a backdrop on .conversation-shell, or on its ::before and ::after as fixed layers with z-index: -1 and pointer-events: none. The tokens are custom properties on html: --bg-root, --bg-panel, --bg-raised, --bg-hover, --bg-active, --ink, --ink-mid, --color-action, --color-verdict. Scope a rule to one scheme with html[data-scheme=\"light\"] or html[data-scheme=\"dark\"].",
            "selectors": [
                {"selector": ".conversation-shell", "styles": "the whole app, behind every panel"},
                {"selector": ".conversation-sidebar", "styles": "the conversation list column"},
                {"selector": ".conversation-heading", "styles": "the conversation's header panel"},
                {"selector": ".conversation-context", "styles": "the context rail"},
                {"selector": ".thread", "styles": "the message column"},
                {"selector": ".conversation-composer", "styles": "the composer panel"},
            ],
            "rails": "Commander keeps these whatever the css says: no animation or transition under reduced motion or when the theme's pace is still; animations pause while the tab is hidden; on a phone, keyframes that animate anything but transform and opacity are dropped; the open needs-you card and the status colours keep their own colours.",
            "checked": "preview photographs the page with and without the css and measures every line of text; text the css leaves below its floor refuses the preview with render_unreadable, naming the lines. A theme with css or an image can only be set from a preview that was captured.",
        },
        "scene": {
            "what": "A live picture behind the panels: people, things, weather. Commander frames the document at the size of the window, behind the page, where it takes no click or key and is hidden from screen readers. It shows only where the theme's css made a panel translucent, so write that css too.",
            "sandbox": "Scripts only: no network from the stored scene, no cookies or storage, no access to Commander, no popups or top navigation. Only data: images and fonts load. A static trusted hub wrapper blocks navigation outside the exact scene ticket route before relaying the port. The inner scene remains opaque with scripts only. Navigation violations and silence remove the scene.",
            "messages": "Accept {scene: \"hello\", version: 1} only from parent with exactly one transferred MessagePort, then remove the window message listener. All further messages use that port: {scene: \"state\", still, lite, paused, dark}, {scene: \"ping\"} every second, and {scene: \"signal\", version: 1, type: \"time-of-day\", bucket} (morning, afternoon, evening or night), {scene: \"signal\", version: 1, type: \"merge-landed\"}, and {scene: \"signal\", version: 1, type: \"needs-you\", count} (nonnegative integer). Answer a ping with port.postMessage({scene: \"pong\", frames, work}): integral frames drawn and finite nonnegative milliseconds spent drawing since your last pong. Window replies are ignored.",
            "rails": "still (the operator prefers reduced motion, or the theme's pace is still): draw one still frame and run nothing. lite (a phone): draw less. paused (the tab is hidden): stop. dark: the dark scheme is showing. Start as a still frame until the first state arrives. A scene that stops answering, or spends over a quarter of its time drawing for three beats in a row, is taken away and the header says \"scene paused\"; CSS transform and opacity animation costs no script.",
            "checked": "The captures include the scene's still frame, and every line of text is measured with the scene present and again without it; text the scene leaves below its floor refuses the preview with render_unreadable. A theme with a scene can only be set from a preview that was captured.",
        },
        "contrast": {
            "pairs": pairs,
            "also": "needs-ink and danger must read on their tints over canvas, mark, surface and sunken; adjacent field tones differ by at least 0.02 lightness",
            "fixed": "status colours, type, spacing and layout are not part of a theme",
        },
        "example": {
            "name": "Forest night",
            "seeds": {"canvas": "#14201A", "accent": "#5FBF8A"},
            "roles": {"dark": {"link": "#7FD3A4"}},
            "radius": {"container": 14, "control": 8, "tag": 4},
            "shadow": "soft",
            "motion": {"pace": "standard", "easing": "gentle", "effects": ["crossfade"]},
        },
        "example_with_surface": {
            "name": "Print shop",
            "seeds": {"canvas": "#F4F5F7", "accent": "#3B5BDB"},
            "surface": {"border.width": 3, "radius.container": 0, "radius.control": 0, "radius.tag": 0, "radius.pill": 0, "shadow.raised": "hard", "shadow.control": "hard", "type.ui": "typewriter", "type.weight.regular": 500},
            "parts": {"badge.unread": {"radius.tag": 4}, "composer": {"density": 1.2}},
        },
        "example_with_skin": {
            "name": "Paper stage",
            "seeds": {"canvas": "#F3EEE4", "accent": "#2F6F73"},
            "parts": {
                "project-card": {"skin": {
                    "fill": {"gradient": {"kind": "linear", "angle": 160, "stops": [{"at": 0, "color": ["#FFFFFF80", "#00000040"]}, {"at": 100, "color": ["#FFFFFF00", "#00000000"]}]}},
                    "sprites": {"seal": SKIN_SEAL},
                    "motion": {
                        "enter": {"keyframes": [{"at": 0, "opacity": 0, "y": 10}, {"at": 100, "opacity": 1, "y": 0}], "duration": 300, "easing": "gentle"},
                        "hover": {"keyframes": [{"at": 0, "y": 0}, {"at": 100, "y": -3}], "duration": 160, "easing": "snappy"},
                    },
                }},
                "button": {"skin": {
                    "colors": {"action": ["#2A5F63", "#8FCBCF"], "on-action": ["#FFFFFF", "#06201F"]},
                    "motion": {"press": {"keyframes": [{"at": 0, "scale": 1}, {"at": 100, "scale": 0.96}], "duration": 80, "easing": "snappy"}},
                }},
                "toast": {"skin": {"motion": {"success": {"keyframes": [{"at": 0, "scale": 0.92}, {"at": 60, "scale": 1.03}, {"at": 100, "scale": 1}], "duration": 360, "easing": "springy"}}}},
            },
        },
        "example_with_css": {
            "name": "Rose waves",
            "seeds": {"canvas": "#F6E8EC", "accent": "#C2416B"},
            "radius": {"container": 18, "control": 10, "tag": 6},
            "shadow": "soft",
            "motion": {"pace": "standard", "easing": "gentle", "effects": ["crossfade"]},
            "css": ROSE_WAVES,
        },
        "example_with_scene": {
            "name": "Blustery day",
            "seeds": {"canvas": "#E4EBF1", "accent": "#2F6A9A"},
            "radius": {"container": 14, "control": 8, "tag": 4},
            "shadow": "soft",
            "motion": {"pace": "standard", "easing": "gentle", "effects": ["crossfade"]},
            "css": SCENE_PANELS,
            "scene": BLUSTERY_DAY_SCENE,
        },
        "example_with_weather": {
            "name": "Rainy walk",
            "seeds": {"canvas": "#DDE6EC", "accent": "#2E7D8C"},
            "radius": {"container": 14, "control": 8, "tag": 4},
            "shadow": "soft",
            "motion": {"pace": "standard", "easing": "gentle", "effects": ["crossfade"]},
            "css": SCENE_PANELS,
            "scene": RAIN_WALK_SCENE,
        },
    })
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::theme::{PairCheck, PairKind, Scheme};

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 6, 17, minute, 0).unwrap()
    }

    fn agent(role: &str) -> Author {
        Author { name: "agile-hawk-33".into(), role: role.into() }
    }

    /// What a finished capture run hands back: the four captures capture.rs plans, one per viewport and scheme.
    fn shots(unreadable: Vec<PairCheck>) -> Shots {
        let captures = capture::Viewport::ALL
            .into_iter()
            .flat_map(|viewport| Scheme::ALL.map(|scheme| Capture { viewport, scheme, path: PathBuf::from(format!("{viewport:?}-{scheme:?}.png")) }))
            .collect();
        Shots { captures, unreadable }
    }

    fn forest() -> Value {
        json!({
            "name": "Harbour",
            "seeds": {"canvas": "#F4F5F7", "accent": "#3B5BDB"},
            "surface": {"type.scale": 1.2, "border.style": "dashed", "type.mono": "Fira Code, monospace"},
            "parts": {"badge.unread": {"radius.tag": 4}},
        })
    }

    fn requested(preview_id: &str) -> SetRequest {
        SetRequest { preview_id: Some(preview_id.into()), intent: Some("requested".into()), ..SetRequest::default() }
    }

    fn code(result: Result<Value, Refusal>) -> RefusalCode {
        result.unwrap_err().code
    }

    /// A hub's `auth.json` holding one browser it still accepts, one it
    /// revoked and one idle for over 30 days.
    fn pair_browsers(hub_root: &Path) {
        let browser = |id: &str, last_used: &str, revoked_at: Option<&str>| {
            json!({
                "device_id": id, "credential_id": id, "device_label": "Chrome", "operator_label": "Daniel",
                "controller_origin": "https://hub.example", "scopes": ["machine-read"],
                "issued_at": "2026-10-01T12:00:00Z", "last_used_at": last_used, "expires_at": "2027-01-01T12:00:00Z",
                "revoked_at": revoked_at, "credential_hash": id, "public_key_thumbprint": id,
                "public_key": {"kty": "EC", "crv": "P-256", "x": id, "y": id},
            })
        };
        let devices = [
            browser("live", "2026-12-05T12:00:00Z", None),
            browser("revoked", "2026-12-05T12:00:00Z", Some("2026-12-06T12:00:00Z")),
            browser("idle", "2026-10-02T12:00:00Z", None),
        ];
        std::fs::write(hub_root.join("auth.json"), json!({"devices": devices}).to_string()).unwrap();
    }

    /// Without a browser the preview still returns its report and says why it
    /// could not look; a supervisor may set from it once, inside 30 minutes.
    #[test]
    fn set_only_from_a_preview_inside_thirty_minutes() {
        let temp = tempfile::tempdir().unwrap();
        let themes = Themes::new(temp.path());
        pair_browsers(temp.path());
        let no_browser = |_: &Path, _: &ThemeChoice| Err(CapturesUnavailable { why: "no browser".into(), fix: "install one".into() });
        let waves = || {
            let mut spec = forest();
            spec["css"] = json!(ROSE_WAVES);
            spec
        };
        let looked = |unreadable: Vec<PairCheck>| move |_: &Path, _: &ThemeChoice| Ok::<_, CapturesUnavailable>(shots(unreadable));

        assert_eq!(code(themes.set(agent("supervisor"), SetRequest { spec: true, ..requested("") }, at(0))), RefusalCode::PreviewRequired);
        assert_eq!(code(themes.set(agent("supervisor"), requested("0123456789abcdef"), at(0))), RefusalCode::PreviewRequired);

        let preview = themes.preview_with(forest(), at(0), no_browser).unwrap();
        assert_eq!(preview.summary()["theme"]["surface"], forest()["surface"]);
        assert!(preview.captures.is_err());
        assert_eq!(preview.report.pairs.iter().filter(|pair| !pair.pass).count(), 0);

        assert_eq!(code(themes.set(agent("worker"), requested(&preview.preview_id), at(1))), RefusalCode::RoleRefused);
        assert_eq!(code(themes.set(agent("supervisor"), requested(&preview.preview_id), at(31))), RefusalCode::PreviewExpired);

        let set = themes.set(agent("supervisor"), requested(&preview.preview_id), at(30)).unwrap();
        assert_eq!(set["id"], preview.preview_id);
        assert_eq!(set["author"]["name"], "agile-hawk-33");
        assert_eq!(set["intent"], "requested");
        assert_eq!(set["seen_captures"], false);
        assert_eq!(set["applied"]["hubs_written"], 1);
        assert_eq!(set["applied"]["browsers_paired"], 1);

        let read = themes.read(at(30)).unwrap();
        assert_eq!(read["current"]["id"], preview.preview_id);
        assert_eq!(read["owner"], "operator");
        assert_eq!(read["history"][0]["name"], "Harbour");
        assert_eq!(read["current"]["choice"]["custom"]["surface"], forest()["surface"]);
        assert_eq!(read["current"]["choice"]["custom"]["parts"], forest()["parts"]);

        let unseen = themes.preview_with(waves(), at(32), no_browser).unwrap();
        assert_eq!(code(themes.set(agent("supervisor"), requested(&unseen.preview_id), at(33))), RefusalCode::PreviewRequired);
        let line = PairCheck { kind: PairKind::Contrast, fg: "p Gate run failed".into(), bg: "the page (phone, dark)".into(), scheme: Scheme::Dark, ratio: 1.67, floor: 4.5, pass: false };
        let unreadable = themes.preview_with(waves(), at(34), looked(vec![line.clone()])).unwrap_err();
        assert_eq!((unreadable.code, unreadable.pairs), (RefusalCode::RenderUnreadable, vec![line]));
        assert_eq!(code(themes.set(agent("supervisor"), requested(&unseen.preview_id), at(35))), RefusalCode::PreviewRequired);
        let seen = themes.preview_with(waves(), at(36), looked(Vec::new())).unwrap();
        assert_eq!(seen.preview_id, unseen.preview_id);
        assert_eq!(seen.captures.as_ref().map(Vec::len), Ok(4));
        assert_eq!(code(themes.set(agent("worker"), requested(&seen.preview_id), at(37))), RefusalCode::RoleRefused);
        let set = themes.set(agent("supervisor"), requested(&seen.preview_id), at(37)).unwrap();
        assert_eq!(set["seen_captures"], true);
        assert_eq!(themes.read(at(37)).unwrap()["current"]["choice"]["custom"]["css"], ROSE_WAVES);
    }

    /// Every example the vocabulary hands an agent is a spec the solver accepts,
    /// and the surface text lists what the table holds.
    #[test]
    fn vocabulary_examples_solve() {
        let vocabulary = vocabulary();
        for example in ["example", "example_with_css", "example_with_surface", "example_with_skin"] {
            let spec: ThemeSpec = serde_json::from_value(vocabulary[example].clone()).unwrap();
            solve(&spec).unwrap_or_else(|refusal| panic!("{example}: {refusal}"));
        }
        let surface = vocabulary["surface"].as_str().unwrap();
        assert!(surface.contains("radius.pill") && surface.contains("badge.unread") && surface.contains("typewriter"), "{surface}");
    }

    /// Both scenes the vocabulary offers are specs that preview as written, and
    /// like css each is set only from a preview that was photographed.
    #[test]
    fn the_example_scenes_preview_as_written_and_are_never_set_unseen() {
        let no_browser = |_: &Path, _: &ThemeChoice| Err(CapturesUnavailable { why: "no browser".into(), fix: "install one".into() });
        let looked = |_: &Path, _: &ThemeChoice| Ok::<_, CapturesUnavailable>(shots(Vec::new()));

        for (key, scene) in [("example_with_scene", BLUSTERY_DAY_SCENE), ("example_with_weather", RAIN_WALK_SCENE)] {
            let temp = tempfile::tempdir().unwrap();
            let themes = Themes::new(temp.path());
            let example = vocabulary()[key].clone();

            let unseen = themes.preview_with(example.clone(), at(0), no_browser).unwrap();
            assert_eq!(unseen.summary()["theme"]["scene"], format!("{} bytes, as sent", scene.len()), "{key}");
            assert_eq!(code(themes.set(agent("supervisor"), requested(&unseen.preview_id), at(1))), RefusalCode::PreviewRequired, "{key}");

            let seen = themes.preview_with(example, at(2), looked).unwrap();
            assert_eq!(seen.preview_id, unseen.preview_id, "{key}");
            let set = themes.set(agent("supervisor"), requested(&seen.preview_id), at(3)).unwrap();
            assert_eq!(set["seen_captures"], true, "{key}");
            assert_eq!(themes.read(at(3)).unwrap()["current"]["choice"]["custom"]["scene"], scene, "{key}");
        }
    }

    #[test]
    fn library_apply_requires_a_matching_preview_on_this_machine() {
        let source_dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let source = Themes::new(source_dir.path());
        let target = Themes::new(target_dir.path());
        let without_browser = |_: &Path, _: &ThemeChoice| Err(CapturesUnavailable { why: "no browser".into(), fix: "install one".into() });
        let preview = source.preview_with(forest(), at(0), without_browser).unwrap();
        let spec = source.library_spec(Some(&preview.preview_id)).unwrap();
        assert_eq!(spec, serde_json::from_value::<ThemeSpec>(forest()).unwrap());

        let apply = |spec: ThemeSpec, id: &str| {
            target.set_from_library(
                agent("supervisor"),
                LibrarySpec {
                    spec,
                    background_image: None,
                },
                None,
                id.into(),
                Some("requested".into()),
                at(1),
            )
        };
        assert_eq!(code(apply(spec.clone(), &preview.preview_id)), RefusalCode::PreviewRequired);

        let local = target.preview_with(json!(spec), at(0), without_browser).unwrap();
        let mut changed = spec.clone();
        changed.css = Some(ROSE_WAVES.into());
        assert_eq!(code(apply(changed.clone(), &local.preview_id)), RefusalCode::PreviewRequired);
        let unseen = target.preview_with(json!(changed), at(0), without_browser).unwrap();
        assert_eq!(code(apply(changed, &unseen.preview_id)), RefusalCode::PreviewRequired);
        assert_eq!(target.read(at(1)).unwrap()["revision"], 0);
        assert_eq!(apply(spec.clone(), &local.preview_id).unwrap()["id"], local.preview_id);
        assert_eq!(target.library_spec(None).unwrap(), spec);

        std::fs::remove_file(local.report_path).unwrap();
        let restored = solve(&target.library_spec(None).unwrap()).unwrap();
        assert_eq!(restored.theme, local.theme);
    }

    #[test]
    fn a_still_background_image_is_kept_by_the_hub() {
        let temp = tempfile::tempdir().unwrap();
        let themes = Themes::new(&temp.path().join("hub"));
        let looked = |_: &Path, _: &ThemeChoice| Ok::<_, CapturesUnavailable>(shots(Vec::new()));
        let image = temp.path().join("dusk.jpg");
        let with = |bytes: &[u8], shown: bool| {
            std::fs::write(&image, bytes).unwrap();
            let mut spec = forest();
            spec["background_image"] = json!(image);
            if shown {
                spec["css"] = json!(".conversation-shell { background: var(--theme-background-image) center / cover no-repeat; }");
            }
            themes.preview_with(spec, at(0), looked)
        };

        let preview = with(b"\xff\xd8\xff\xe0 dusk", true).unwrap();
        let background = preview.theme.background.expect("the image is part of the theme");
        assert_eq!(background.media_type, "image/jpeg");
        assert_eq!(std::fs::read(temp.path().join("hub/theme/images").join(&background.id)).unwrap(), b"\xff\xd8\xff\xe0 dusk");

        assert_eq!(with(b"GIF89a", true).unwrap_err().code, RefusalCode::ImageRefused);
        assert_eq!(with(b"\xff\xd8\xff\xe0 dusk", false).unwrap_err().code, RefusalCode::OutOfBounds);
    }

    /// A worker cannot revert either; the operator at a terminal can, and a
    /// revert returns to the theme before.
    #[test]
    fn revert_goes_back_one_step_for_everyone_but_workers() {
        let temp = tempfile::tempdir().unwrap();
        let themes = Themes::new(temp.path());
        let by = |key: &str| SetRequest { colourway: Some(key.into()), intent: Some("requested".into()), ..SetRequest::default() };
        themes.set(agent("standard"), by("petrol"), at(0)).unwrap();
        themes.set(agent("standard"), by("moss"), at(1)).unwrap();

        assert_eq!(code(themes.revert(agent("worker"), None, at(2))), RefusalCode::RoleRefused);
        let back = themes.revert(Author::operator(), None, at(2)).unwrap();
        assert_eq!(back["name"], "petrol");
        let home = themes.revert(Author::operator(), Some("default"), at(3)).unwrap();
        assert_eq!(home["name"], default_colourway());
        assert_eq!(code(themes.revert(agent("supervisor"), Some("sideways"), at(4))), RefusalCode::OutOfBounds);
    }
}
