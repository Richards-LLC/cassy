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
    LibraryDraft, LibrarySpec, LibraryTheme, MAX_LIBRARY_SCENE_BYTES, MAX_LIBRARY_SPEC_BYTES,
    ThemeFile, ThemeFiles, ThemeLibrary, Thumbnail, compact,
};
use super::show::{self, ShowStore};
use super::store::{AppliedTheme, Author, Intent, RevertTo, ThemeChoice, ThemeState, ThemeStore, mood_interval};
use super::{
    ContrastReport, PerScheme, Refusal, RefusalCode, Role, RoleOverrides, Scheme, Seeds, Solved, SolvedTheme,
    ThemeSpec, colourways, contrast, default_colourway, css, solve, surface,
};
use crate::host::Application;

/// Application services used by themes and Fixy, provided by the CLI through
/// [`crate::host::Application`].
pub trait ThemeFixyHost {
    fn find_saved_secret(&self, cas_dir: &Path, project: &Path, name: &str) -> anyhow::Result<Option<PathBuf>>;
    fn save_secret(&self, cas_dir: &Path, project: &Path, name: &str, value: &str) -> anyhow::Result<PathBuf>;
    fn default_hub_root(&self) -> anyhow::Result<PathBuf>;
    fn hub_running(&self, root: &Path) -> bool;
    fn paired_browsers(&self, root: &Path, now: DateTime<Utc>) -> Option<usize>;
    fn machine_id(&self, root: &Path) -> anyhow::Result<String>;
    fn commander_capture_asset(&self, name: &str) -> Option<(&'static [u8], &'static str)>;
    fn scene_wrapper(&self) -> String;
    fn scene_wrapper_csp(&self, frame_ancestor: &str) -> String;
    fn scene_csp(&self, frame_ancestor: &str) -> String;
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
pub struct LibraryRename {
    pub theme: LibraryTheme,
    pub state: Option<ThemeState>,
    pub warning: Option<String>,
}

#[derive(Serialize)]
pub struct LibraryDelete {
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
        Ok(Self::new(&Application.default_hub_root().map_err(unwritable)?))
    }

    pub fn for_project(cas_root: &Path) -> Result<Self, Refusal> {
        Ok(Self::for_user()?.in_project(cas_root))
    }

    pub fn in_project(mut self, cas_root: &Path) -> Self {
        self.store = self.store.in_project(cas_root);
        self
    }

    pub fn save_history(&self, ids: &[String], team: &str) -> Result<Vec<String>, Refusal> {
        self.store.save_history(ids, team)
    }

    fn previews(&self) -> PathBuf {
        self.store.dir().join("previews")
    }

    /// This hub's gallery pictures: `<key>-<scheme>`, beside the folder a capture is made in.
    fn thumbnails(&self) -> PathBuf {
        self.store.dir().join("thumbnails")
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
        let assets = super::assets::read(&mut spec, self.store.project.as_deref())?;
        let mut solved = solve(&spec)?;
        let image = spec
            .background_image
            .take()
            .map(|paths| paths.try_map(|path| ThemeFile::read_image(Path::new(path))))
            .transpose()?;
        solved.theme.background = image.as_ref().map(ThemeFile::backgrounds);
        self.preview_solved(spec, solved, image, assets, now, shoot)
    }

    pub fn preview_library(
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
        let (images, assets) = theme.download(library)?;
        self.preview_solved(theme.spec, solved, images, assets, now, shoot)
    }

    /// [`Self::preview_library_with`], for `cas`'s theme tests, which run
    /// through the application's hub services.
    #[cfg(any(test, feature = "test-support"))]
    pub fn preview_library_with_for_test(
        &self,
        library: &ThemeLibrary,
        theme: LibrarySpec,
        now: DateTime<Utc>,
        shoot: impl FnOnce(&Path, &ThemeChoice) -> Result<Shots, CapturesUnavailable>,
    ) -> Result<Preview, Refusal> {
        self.preview_library_with(library, theme, now, shoot)
    }

    fn preview_solved(
        &self,
        spec: ThemeSpec,
        solved: Solved,
        images: Option<PerScheme<ThemeFile>>,
        assets: super::assets::Bundle,
        now: DateTime<Utc>,
        shoot: impl FnOnce(&Path, &ThemeChoice) -> Result<Shots, CapturesUnavailable>,
    ) -> Result<Preview, Refusal> {
        let previews = self.previews();
        self.photograph(solved, images, assets, |solved| Self::capture_preview(&previews, spec, solved, now, shoot))
    }

    /// Keeps the theme's files on this hub for `shoot` to serve. One theme is
    /// photographed at a time per hub, whether for a preview or a thumbnail.
    fn photograph<T>(
        &self,
        mut solved: Solved,
        images: Option<PerScheme<ThemeFile>>,
        assets: super::assets::Bundle,
        shoot: impl FnOnce(Solved) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        for image in images.iter().flat_map(PerScheme::values) {
            image.check_decodes()?;
        }
        let previews = self.previews();
        std::fs::create_dir_all(&previews).map_err(unwritable)?;
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(previews.join(".lock")).map_err(unwritable)?;
        lock.lock_exclusive().map_err(unwritable)?;

        // Any write can fail after an earlier file was installed. Reconcile
        // with the remaining reports and stored choices before unlocking.
        let result = super::assets::keep(self.store.dir(), assets).and_then(|kept| {
            solved.theme.scene_assets = kept;
            for image in images.iter().flat_map(PerScheme::values) {
                self.keep_image(image)?;
            }
            shoot(solved)
        });
        capture::prune(&previews);
        self.prune_files();
        result
    }

    /// The gallery picture of the team theme `name` in `scheme`: this hub's
    /// copy, else the one saved with the entry, else a desktop capture made
    /// here. `None` when `key` names an older version of the entry, or no
    /// browser can photograph it.
    pub fn library_thumbnail(&self, library: &ThemeLibrary, name: &str, key: &str, scheme: Scheme) -> Result<Option<Thumbnail>, Refusal> {
        self.library_thumbnail_with(library, name, key, scheme, capture::capture_desktop)
    }

    /// [`Self::library_thumbnail`] with the capture step given, so a test needs no browser.
    pub fn library_thumbnail_with(
        &self,
        library: &ThemeLibrary,
        name: &str,
        key: &str,
        scheme: Scheme,
        shoot: impl FnOnce(&Path, &ThemeChoice) -> Result<Shots, CapturesUnavailable>,
    ) -> Result<Option<Thumbnail>, Refusal> {
        if key.len() != 16 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let dir = self.thumbnails();
        let file = |scheme: Scheme| dir.join(format!("{key}-{}", if scheme == Scheme::Light { "light" } else { "dark" }));
        let kept = |scheme| {
            let bytes = std::fs::read(file(scheme)).ok()?;
            let media_type = css::still_image(&bytes).ok()?;
            Some((bytes, media_type.to_owned()))
        };
        // A reader must never see half a picture, so each one is moved into place whole.
        let keep = |scheme, bytes: &[u8]| {
            std::fs::create_dir_all(&dir).map_err(unwritable)?;
            let temporary = tempfile::NamedTempFile::new_in(&dir).map_err(unwritable)?;
            std::fs::write(temporary.path(), bytes).map_err(unwritable)?;
            temporary.persist(file(scheme)).map(drop).map_err(unwritable)
        };
        if let Some(picture) = kept(scheme) {
            return Ok(Some(picture));
        }
        let entry = library.get(name)?;
        if entry.metadata.thumbnail_key() != key {
            return Ok(None);
        }
        if let Some(saved) = entry.content.saved_thumbnail(library, scheme) {
            keep(scheme, &saved.0)?;
            return Ok(Some(saved));
        }
        let solved = entry.content.solve()?;
        let (images, assets) = entry.content.download(library)?;
        self.photograph(solved, images, assets, |solved| {
            // The other scheme's request may have photographed both while this one waited.
            if let Some(picture) = kept(scheme) {
                return Ok(Some(picture));
            }
            let choice = ThemeChoice::Custom(solved.theme);
            let Ok(shots) = shoot(&dir, &choice) else { return Ok(None) };
            let mut wanted = None;
            for capture in shots.captures.iter().filter(|capture| capture.viewport == capture::Viewport::Desktop) {
                let Some(picture) = std::fs::read(&capture.path).ok().and_then(|still| compact(&still)) else { continue };
                keep(capture.scheme, &picture.bytes)?;
                if capture.scheme == scheme {
                    wanted = Some((picture.bytes, "image/jpeg".to_owned()));
                }
            }
            let _ = std::fs::remove_dir_all(dir.join(choice.id()));
            Ok(wanted)
        })
    }

    /// Forgets the gallery pictures of entries that left the library or changed.
    pub fn keep_thumbnails(&self, keys: &[String]) {
        for entry in std::fs::read_dir(self.thumbnails()).into_iter().flatten().flatten() {
            let name = entry.file_name();
            // Only a finished picture is named `<key>-<scheme>`; one being written is left alone.
            let stale = name.to_str().and_then(|name| name.split_once('-')).is_some_and(|(key, _)| !keys.iter().any(|kept| kept == key));
            if stale {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    fn capture_preview(
        previews: &Path,
        spec: ThemeSpec,
        solved: Solved,
        now: DateTime<Utc>,
        shoot: impl FnOnce(&Path, &ThemeChoice) -> Result<Shots, CapturesUnavailable>,
    ) -> Result<Preview, Refusal> {
        let choice = ThemeChoice::Custom(solved.theme.clone());
        let preview_id = choice.id();

        let shots = shoot(previews, &choice);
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

        Ok(Preview { preview_id, theme: solved.theme, report: solved.report, report_path, captures })
    }

    pub fn library_spec(&self, preview_id: Option<&str>) -> Result<LibraryDraft, Refusal> {
        let (id, theme, spec) = if let Some(id) = preview_id {
            let saved = self.read_preview(id)?;
            (id.to_owned(), saved.theme, saved.spec)
        } else {
            let current = self.store.read().map_err(unwritable)?.current;
            let Some(AppliedTheme { id, choice: ThemeChoice::Custom(theme), .. }) = current else {
                return Err(out_of_bounds("preview a custom theme and save its preview_id, or apply a custom theme before saving the current theme"));
            };
            let spec = self.read_preview(&id).ok().and_then(|saved| saved.spec);
            (id, theme, spec)
        };
        self.spec_for(&id, theme, spec)
    }

    pub(super) fn spec_for_save(&self, id: &str, theme: SolvedTheme) -> Result<LibraryDraft, Refusal> {
        self.spec_for(id, theme, self.read_preview(id).ok().and_then(|saved| saved.spec))
    }

    /// The draft of the theme previewed as `id`, with that preview's captures as its gallery pictures.
    fn spec_for(&self, id: &str, theme: SolvedTheme, spec: Option<ThemeSpec>) -> Result<LibraryDraft, Refusal> {
        Ok(self.spec_from_theme(theme, spec)?.with_preview(&self.previews().join(id)))
    }

    fn spec_from_theme(&self, theme: SolvedTheme, spec: Option<ThemeSpec>) -> Result<LibraryDraft, Refusal> {
        // Read the verified hub copies. Original inputs may already have gone away.
        let files = ThemeFiles::cached(self.store.dir(), &theme)?;
        if let Some(mut spec) = spec {
            spec.name = theme.name;
            spec.scene = theme.scene;
            spec.scene_file = None;
            spec.scene_assets.clear();
            spec.background_image = None;
            return Ok(LibraryDraft { spec, files });
        }
        // Older themes and pruned previews have only their solved palette.
        // Use every role as an override so the target previews that palette.
        let seed = |role| theme.light.get(&role).cloned().ok_or_else(|| out_of_bounds("the saved theme has an incomplete palette"));
        let spec = ThemeSpec {
            name: theme.name,
            seeds: Seeds { canvas: seed(Role::Canvas)?, accent: seed(Role::Action)? },
            roles: RoleOverrides { light: theme.light, dark: theme.dark },
            radius: theme.radius,
            shadow: theme.shadow,
            motion: theme.motion,
            css: theme.css,
            background_image: None,
            surface: theme.surface,
            parts: theme.parts,
            scene: theme.scene,
            scene_file: None,
            scene_assets: Default::default(),
        };
        Ok(LibraryDraft { spec, files })
    }

    pub fn set_from_library(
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
        if let ThemeChoice::Custom(solved) = &choice {
            ThemeFiles::cached(self.store.dir(), solved)?.verify(&theme)?;
        }
        self.set_with_library(author, SetRequest { preview_id: Some(preview_id), intent, ..SetRequest::default() }, library_id, now)
    }

    pub fn rename_library(&self, library: &ThemeLibrary, name: &str, new_name: &str) -> Result<LibraryRename, Refusal> {
        self.store.rename_library(library, name, new_name)
    }

    pub fn delete_library(&self, library: &ThemeLibrary, name: &str) -> Result<LibraryDelete, Refusal> {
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
            "browsers_paired": Application.paired_browsers(&self.hub_root, now),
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

    fn keep_image(&self, image: &ThemeFile) -> Result<(), Refusal> {
        let kept = capture::image_path(&self.previews(), &image.background().id);
        if !ThemeFile::read_image(&kept).is_ok_and(|existing| existing.bytes == image.bytes) {
            std::fs::create_dir_all(kept.parent().expect("an image has a folder")).map_err(unwritable)?;
            let temporary = tempfile::NamedTempFile::new_in(kept.parent().expect("an image has a folder")).map_err(unwritable)?;
            std::fs::write(temporary.path(), &image.bytes).map_err(unwritable)?;
            temporary.persist(&kept).map_err(unwritable)?;
        }
        Ok(())
    }

    fn prune_files(&self) {
        let Ok(held) = self.store.held_themes() else { return };
        let Ok(entries) = std::fs::read_dir(self.previews()) else { return };
        let previews = entries.flatten().filter_map(|entry| {
            let bytes = std::fs::read(entry.path().join("report.json")).ok()?;
            Some(serde_json::from_slice::<SavedPreview>(&bytes).ok()?.theme)
        });
        let mut images = std::collections::BTreeSet::new();
        let mut assets = std::collections::BTreeSet::new();
        for theme in held.chain(previews) {
            images.extend(theme.background.iter().flat_map(PerScheme::values).map(|image| image.id.clone()));
            assets.extend(theme.scene_assets.into_values().map(|asset| asset.id));
        }
        for (folder, kept) in [("images", images), ("assets", assets)] {
            let path = self.store.dir().join(folder);
            if !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
                if let Some(id) = entry.file_name().to_str()
                    && id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()) && !kept.contains(id)
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }

    fn hub_running(&self) -> bool {
        Application.hub_running(&self.hub_root)
    }
}

pub fn require_role(author: &Author) -> Result<(), Refusal> {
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

pub const ROSE_WAVES: &str = r#".conversation-shell::before, .conversation-shell::after {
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
pub const BLUSTERY_DAY_SCENE: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../hub-web/scenes/claw-clip.html"));

/// The second scene: a person with a red umbrella walking into slanted rain and
/// hopping puddles, drawn on a canvas, so it is the example that reports honest
/// `work` in its pong.
pub const RAIN_WALK_SCENE: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../hub-web/scenes/rain-walk.html"));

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
pub fn vocabulary() -> Value {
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
            "scene": format!("optional, one offline HTML document of up to 100,000 bytes locally. To save to the team library, keep the UTF-8 HTML including inline assets within {} KiB and the rest of the JSON spec within {} KiB. Cassy transfers the HTML separately when needed. See `scene`", MAX_LIBRARY_SCENE_BYTES / 1024, MAX_LIBRARY_SPEC_BYTES / 1024),
            "scene_file": "An absolute path to a UTF-8 .html or .htm file within the project's write roots. Use instead of scene with the same size limit.",
            "scene_assets": "For scene or scene_file, map up to 32 flat names (1–64 ASCII letters, digits, dots, underscores or dashes, no ..) to absolute paths in the project's write roots. Still PNG, JPEG, WebP, AVIF, KTX2, GLB, JSON, binary geometry (.bin) and WOFF2 files can total 16 MiB including headers. Start each .bin with hex 89 47 45 4F followed by the nonzero payload length as a little-endian u32 and exactly that many geometry bytes. The team library saves verified files by content and keeps local paths private. Before your first script runs, window.sceneAssets[name] holds {mediaType, bytes} with bytes as a Uint8Array. For .bin the array contains only the payload.",
            "background_image": "optional absolute path on this machine of a still PNG, JPEG or WebP of up to 16 MB, or {light: path, dark: path} for a different still in each scheme; it needs css, which shows the right one as var(--theme-background-image)",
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
            "messages": "Accept {scene: \"hello\", version: 1} only from parent with exactly one transferred MessagePort, then remove the window message listener. All further messages use that port: {scene: \"state\", still, lite, paused, dark, ambient}, {scene: \"ping\"} every second, and {scene: \"signal\", version: 1, type: \"time-of-day\", bucket} (morning, afternoon, evening or night), {scene: \"signal\", version: 1, type: \"merge-landed\"}, and {scene: \"signal\", version: 1, type: \"needs-you\", count} (nonnegative integer). Answer a ping with port.postMessage({scene: \"pong\", frames, work}): integral frames drawn and finite nonnegative milliseconds spent drawing since your last pong. Window replies are ignored.",
            "rails": "still (the operator prefers reduced motion, or the theme's pace is still): draw one still frame and run nothing. lite (a phone): draw less. paused (the tab is hidden): stop. dark: the dark scheme is showing. ambient is true in Tank Mode when Commander hides the panels. The same motion and frame budgets apply. Start as a still frame until the first state arrives. A scene that stops answering, or spends over a quarter of its time drawing for three beats in a row, is taken away and the header says \"scene paused\"; CSS transform and opacity animation costs no script.",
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
    use crate::theme::{PairCheck, Scheme};

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 6, 17, minute, 0).unwrap()
    }

    /// What a finished capture run hands back: the four captures capture.rs plans, one per viewport and scheme.
    fn shots(unreadable: Vec<PairCheck>) -> Shots {
        let captures = capture::Viewport::ALL
            .into_iter()
            .flat_map(|viewport| Scheme::ALL.map(|scheme| Capture { viewport, scheme, path: PathBuf::from(format!("{viewport:?}-{scheme:?}.png")), graphics: Default::default() }))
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

    #[cfg(unix)]
    fn geometry_file(payload: &[u8]) -> Vec<u8> {
        [b"\x89GEO".as_slice(), &(payload.len() as u32).to_le_bytes(), payload].concat()
    }

    #[cfg(unix)]
    #[test]
    fn scene_preview_refuses_unsafe_files_before_capture() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = env.home().join("project");
        let root = project.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let themes = Themes::new(&env.home().join("hub")).in_project(&root);
        let html = project.join("scene.html");
        let bin = project.join("mesh.bin");
        let file = |path: &Path| json!({"scene_file": path});
        let asset = |name: &str, path: &Path| json!({"scene": "<canvas>", "scene_assets": { (name): path }});
        let input = |patch: &Value| {
            let mut spec = forest();
            spec.as_object_mut().unwrap().extend(patch.as_object().unwrap().clone());
            spec
        };
        let refuse = |patch: Value| {
            let error = themes.preview_with(input(&patch), at(0), |_, _| panic!("captured refused {patch}")).unwrap_err();
            assert_eq!(error.code, RefusalCode::OutOfBounds, "{patch}");
            assert!(!error.message.contains(&*project.to_string_lossy()));
        };
        for bytes in [vec![0xff], vec![b'x'; crate::theme::MAX_SCENE_BYTES + 1]] {
            std::fs::write(&html, bytes).unwrap();
            refuse(file(&html));
        }
        std::fs::write(&html, "<canvas>").unwrap();
        let triangle = geometry_file(&[32, 32, 96, 32, 32, 96]);
        std::fs::write(&bin, &triangle).unwrap();
        refuse(json!({"scene": "inline", "scene_file": html}));
        refuse(json!({"scene_assets": {"mesh": bin}}));
        refuse(file(&project.join("../project/scene.html")));
        let outside = env.home().join("outside.bin");
        std::fs::write(&outside, &triangle).unwrap();
        let alias = project.join("alias.bin");
        std::os::unix::fs::symlink(&outside, &alias).unwrap();
        refuse(asset("mesh", &alias));
        for name in ["", ".", "a..b", "a/b", "../x", "bad\\path", "a\"", &"x".repeat(65)] {
            refuse(asset(name, &bin));
        }
        let many: serde_json::Map<_, _> = (0..33).map(|i| (i.to_string(), json!(bin))).collect();
        refuse(json!({"scene": "<canvas>", "scene_assets": many}));
        let big = project.join("big.bin");
        let both = json!({"scene": "<canvas>", "scene_assets": {"a": bin, "b": big}});
        let remaining = 16 * 1024 * 1024 - triangle.len() - 8;
        std::fs::write(&big, geometry_file(&vec![0; remaining])).unwrap();
        let exact = themes.preview_with(input(&both), at(0), |_, _| Ok(shots(vec![]))).unwrap();
        let mut transferred = 0;
        crate::theme::assets::verified(themes.store.dir(), &exact.theme, |name, mime, bytes| {
            assert_eq!(mime, "application/octet-stream");
            assert_eq!(bytes.len(), exact.theme.scene_assets[name].bytes);
            if name == "a" {
                assert_eq!(bytes, triangle);
            }
            transferred += bytes.len();
        }).unwrap();
        assert_eq!(transferred, 16 * 1024 * 1024);
        std::fs::write(&big, geometry_file(&vec![0; remaining + 1])).unwrap();
        refuse(both);
        for (name, bytes) in [
            ("bad.png", b"<script>".as_slice()),
            ("short.jpg", b"\xff\xd8\xff\xe0"),
            ("short.webp", b"RIFF\x0e\0\0\0WEBPVP8L\x02\0\0\0ab"),
            ("motion.png", b"\x89PNG\r\n\x1a\n\0\0\0\0acTL\0\0\0\0\0\0\0\0IDAT"),
            ("motion.webp", b"RIFF\x14\0\0\0WEBPANIM\x04\0\0\0abcdVP8L\0\0\0\0"),
            ("motion.avif", b"\0\0\0\x14ftypavif\0\0\0\0avis"),
            ("movie.avif", b"\0\0\0\x10ftypavif\0\0\0\0\0\0\0\x08moov"),
            ("motion.bin", b"GIF89a\0"),
            ("raw.bin", &triangle[8..]),
            ("script.bin", b";alert(1)"),
            ("page.bin", b"<html><body>reef</body></html>"),
            ("style.bin", b"body { color: red }"),
            ("magic.bin", b"\x89GE0\x01\0\0\0x"),
            ("header.bin", b"\x89GEO\x01\0\0"),
            ("empty.bin", b"\x89GEO\0\0\0\0"),
            ("short.bin", b"\x89GEO\x02\0\0\0x"),
            ("trailing.bin", b"\x89GEO\x01\0\0\0xy"),
            ("script.svg", b"<svg><script>alert(1)</script></svg>"),
            ("style.css", b"p{color:red}"),
            ("script.js", b"alert(1)"),
            ("bad.json", b"{broken}"),
            ("fish.glb", b"glTF"),
        ] {
            let path = project.join(name);
            std::fs::write(&path, bytes).unwrap();
            refuse(asset(name, &path));
        }
        for text in ["\u{feff}<!doctype html><title>reef</title>", "alert(1)", "a{color:red}"] {
            for encode in [u16::to_le_bytes, u16::to_be_bytes] {
                let encoded = project.join("utf16.bin");
                std::fs::write(&encoded, text.encode_utf16().flat_map(encode).collect::<Vec<_>>()).unwrap();
                refuse(asset("mesh", &encoded));
            }
        }

        let mut files = json!({});
        for (name, format) in [("sun.jpg", image::ImageFormat::Jpeg), ("sea.webp", image::ImageFormat::WebP)] {
            let path = project.join(name);
            image::RgbImage::new(1, 1).save_with_format(&path, format).unwrap();
            files[name] = json!(path);
        }
        for (name, bytes) in [
            ("triangle.bin", triangle.as_slice()),
            ("arbitrary.bin", &geometry_file(b";alert(1)")),
            ("sky.avif", b"\0\0\0\x14ftypmif1\0\0\0\0avif"),
            ("reef.ktx2", b"\xabKTX 20\xbb\r\n\x1a\n"),
            ("fin.glb", b"glTF\x02\0\0\0\x18\0\0\0\x04\0\0\0JSON{}  "),
            ("rig.json", br#"{"bones":[]}"#),
            ("type.woff2", b"wOF2"),
        ] {
            let path = project.join(name);
            std::fs::write(&path, bytes).unwrap();
            files[name] = json!(path);
        }
        let spec = input(&json!({"scene": "<canvas>", "scene_assets": files}));
        let preview = themes.preview_with(spec, at(0), |_, _| Ok(shots(vec![]))).unwrap();
        assert_eq!(preview.theme.scene_assets.len(), 9);
        assert_eq!(preview.theme.scene_assets["fin.glb"].media_type, "model/gltf-binary");

        // The same valid paths are never meaningful in a library entry.
        for patch in [file(&html), asset("mesh", &bin)] {
            let spec = serde_json::from_value(input(&patch)).unwrap();
            let remote = LibrarySpec { spec, background_image: None, scene_assets: Default::default(), scene_source: None, thumbnails: None };
            assert!(remote.solve().is_err());
            assert!(LibraryDraft::from(remote.spec).prepare(None).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn failed_previews_release_only_unreferenced_files() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = env.home().join("project");
        let root = project.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let themes = Themes::new(&env.home().join("hub")).in_project(&root);
        let path = project.join("mesh.bin");
        let mut spec = forest();
        spec["scene"] = json!("<canvas>");
        spec["scene_assets"] = json!({"mesh": path});
        let mesh = geometry_file(&[0, 1]);
        std::fs::write(&path, &mesh).unwrap();
        let seen = themes.preview_with(spec.clone(), at(0), |_, _| Ok(shots(vec![]))).unwrap();
        let folder = themes.store.dir().join("assets");
        let shared = folder.join(&seen.theme.scene_assets["mesh"].id);
        let other = project.join("other.bin");
        spec["scene_assets"]["extra"] = json!(other);
        for i in [2, 3] {
            std::fs::write(&other, geometry_file(&[0, i])).unwrap();
            let failure = themes.preview_with(spec.clone(), at(i.into()), |previews, choice| {
                if i == 2 {
                    let mut pair = seen.report.pairs[0].clone();
                    pair.pass = false;
                    return Ok(shots(vec![pair]));
                }
                // A report write can also fail after all assets were copied.
                std::fs::write(previews.join(choice.id()), b"occupied").unwrap();
                Ok(shots(vec![]))
            }).unwrap_err();
            assert_eq!(failure.code, if i == 2 { RefusalCode::RenderUnreadable } else { RefusalCode::HubStateUnwritable });
            assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
            assert_eq!(std::fs::read(&shared).unwrap(), mesh);
        }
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

        let mut dusk = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut dusk).encode(&[8, 24, 48], 1, 1, image::ExtendedColorType::Rgb8).unwrap();
        let preview = with(&dusk, true).unwrap();
        let Some(PerScheme::Both(background)) = preview.theme.background else { panic!("the image is part of the theme") };
        assert_eq!(background.media_type, "image/jpeg");
        assert_eq!(std::fs::read(temp.path().join("hub/theme/images").join(&background.id)).unwrap(), dusk);

        for unusable in [b"GIF89a".as_slice(), b"\xff\xd8\xff\xe0"] {
            assert_eq!(with(unusable, true).unwrap_err().code, RefusalCode::ImageRefused);
        }
        assert_eq!(with(&dusk, false).unwrap_err().code, RefusalCode::OutOfBounds);
    }
}
