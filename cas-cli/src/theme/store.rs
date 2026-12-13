//! The machine hub's theme state, `~/.cas/hub/theme/state.json`.
//!
//! Every change runs under an exclusive lock and lands with a temporary file
//! and a rename, so a failed write leaves the previous state in place. Each
//! change bumps `revision`, even when it re-applies identical content.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Refusal, RefusalCode, SolvedTheme, colourways, default_colourway};

mod report;
pub(super) mod autosave;
use autosave::{SaveJob, SaveStatus};

/// Applied themes kept for revert and re-apply, newest first.
pub const HISTORY_LIMIT: usize = 10;

/// At most one mood set per hub in this window, counted from the last one.
pub fn mood_interval() -> Duration {
    Duration::minutes(5)
}

/// A built-in colourway or a solved custom theme.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    Colourway(String),
    Custom(SolvedTheme),
}

impl ThemeChoice {
    /// Content hash: the same look always has the same id.
    pub fn id(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("a theme choice serializes");
        format!("{:x}", Sha256::digest(bytes))[..16].to_owned()
    }
}

/// Who applied a theme: an agent's name and role from its MCP session, or
/// `operator` for a choice made by hand in Commander.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Author {
    pub name: String,
    pub role: String,
}

impl Author {
    pub fn operator() -> Self {
        Self { name: "operator".into(), role: "operator".into() }
    }

    fn is_operator(&self) -> bool {
        self.role == "operator"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    /// Chosen by hand in Commander.
    Manual,
    /// An agent applying what the operator asked for in conversation.
    Requested,
    /// A supervisor theming Commander to its own mood.
    Mood,
}

/// Whether mood sets may replace the current theme.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Owner {
    /// The operator chose; mood sets get `operator_holds_theme`.
    Operator,
    #[default]
    Open,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedTheme {
    pub id: String,
    pub choice: ThemeChoice,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    library_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) library_save: Option<SaveStatus>,
    pub author: Author,
    pub intent: Intent,
    pub set_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeState {
    pub revision: u64,
    pub set_at: Option<DateTime<Utc>>,
    /// `None`: nothing set yet, so the default colourway applies.
    pub current: Option<AppliedTheme>,
    pub owner: Owner,
    pub mood_themes: bool,
    pub last_mood_set_at: Option<DateTime<Utc>>,
    /// Newest first; the first entry is `current`. De-duplicated by id.
    pub history: Vec<AppliedTheme>,
}

#[derive(Default, Serialize, Deserialize)]
struct StoredState {
    #[serde(flatten)]
    theme: ThemeState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_saves: Vec<SaveJob>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevertTo {
    #[default]
    Previous,
    Default,
}

#[derive(Debug, Clone)]
pub struct ThemeStore {
    dir: PathBuf,
    project: Option<PathBuf>,
}

fn unwritable(error: impl std::fmt::Display) -> Refusal {
    Refusal::new(RefusalCode::HubStateUnwritable, format!("theme state could not be saved: {error}"))
}

impl ThemeStore {
    /// The store beside the hub's pairing store: `<hub_root>/theme/`.
    pub fn new(hub_root: &Path) -> Self {
        Self { dir: hub_root.join("theme"), project: None }
    }

    pub(super) fn in_project(mut self, project: &Path) -> Self {
        self.project = Some(project.to_owned());
        self
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    pub fn read(&self) -> anyhow::Result<ThemeState> {
        Ok(self.read_stored()?.theme)
    }

    fn read_stored(&self) -> anyhow::Result<StoredState> {
        match std::fs::read(self.path()) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(StoredState::default()),
            Err(error) => Err(error.into()),
        }
    }

    /// The scene of the custom theme `id` in the history, which holds the current theme.
    pub fn scene(&self, id: &str) -> Option<String> {
        let state = self.read().ok()?;
        let entry = state.history.iter().find(|entry| entry.id == id)?;
        match &entry.choice {
            ThemeChoice::Custom(theme) => theme.scene.clone(),
            ThemeChoice::Colourway(_) => None,
        }
    }

    /// Applies `choice`. A manual or requested choice makes the operator the
    /// owner; a mood choice must pass the mood gate and leaves the owner alone.
    pub fn set(&self, choice: ThemeChoice, author: Author, intent: Intent, now: DateTime<Utc>) -> Result<ThemeState, Refusal> {
        self.set_with_library(choice, None, author, intent, now)
    }

    pub(super) fn set_with_library(&self, choice: ThemeChoice, library_id: Option<String>, author: Author, intent: Intent, now: DateTime<Utc>) -> Result<ThemeState, Refusal> {
        self.update_choice(|state| self.set_entry(state, AppliedTheme {
            id: choice.id(), choice, library_id, library_save: None, author, intent, set_at: now,
        }))
    }

    /// Re-applies a history entry as a new choice by `author`.
    pub fn set_from_history(&self, id: &str, author: Author, intent: Intent, now: DateTime<Utc>) -> Result<ThemeState, Refusal> {
        self.update_choice(|state| {
            let Some(entry) = state.theme.history.iter().find(|entry| entry.id == id).cloned() else {
                return Err(Refusal::new(RefusalCode::OutOfBounds, format!("no theme `{id}` in history")));
            };
            self.set_entry(state, AppliedTheme { id: entry.choice.id(), author, intent, set_at: now, ..entry })
        })
    }

    fn set_entry(&self, state: &mut StoredState, entry: AppliedTheme) -> Result<(), Refusal> {
        if let ThemeChoice::Colourway(key) = &entry.choice && !colourways().contains(key) {
            return Err(Refusal::new(RefusalCode::OutOfBounds, format!("`{key}` is not a built-in colourway")));
        }
        if entry.intent == Intent::Mood {
            mood_gate(&state.theme, entry.set_at)?;
            state.theme.last_mood_set_at = Some(entry.set_at);
        } else {
            state.theme.owner = Owner::Operator;
        }
        self.apply(state, entry);
        Ok(())
    }

    /// Goes back one step (the entry keeps its author and intent), or to the
    /// default colourway. Either is a new revision, so a second revert redoes.
    /// The operator's revert is a choice like any other and makes them the
    /// owner; an agent's revert leaves the owner alone.
    pub fn revert(&self, to: RevertTo, author: Author, now: DateTime<Utc>) -> Result<ThemeState, Refusal> {
        self.update_choice(|state| {
            if author.is_operator() {
                state.theme.owner = Owner::Operator;
            }
            let entry = match (to, state.theme.history.get(1)) {
                (RevertTo::Previous, Some(previous)) => AppliedTheme { set_at: now, ..previous.clone() },
                _ => {
                    let choice = ThemeChoice::Colourway(default_colourway().to_owned());
                    AppliedTheme { id: choice.id(), choice, library_id: None, library_save: None, author, intent: Intent::Manual, set_at: now }
                }
            };
            self.apply(state, entry);
            Ok(())
        })
    }

    /// Turns mood themes on or off; Commander's toggle.
    pub fn set_mood_themes(&self, enabled: bool) -> Result<ThemeState, Refusal> {
        self.update(|state| {
            state.mood_themes = enabled;
            Ok(())
        })
    }

    /// "Hand back to supervisors": mood sets may replace the theme again.
    pub fn hand_back(&self) -> Result<ThemeState, Refusal> {
        self.update(|state| {
            state.owner = Owner::Open;
            Ok(())
        })
    }

    pub(super) fn rename_library_theme(
        &self,
        library_id: &str,
        previous: Option<&SolvedTheme>,
        name: &str,
    ) -> Result<Option<ThemeState>, Refusal> {
        self.update_if(|state| {
            let rename = |entry: &mut AppliedTheme| {
                let ThemeChoice::Custom(theme) = &mut entry.choice else { return false };
                // Older applied themes have no library ID. Match their entire
                // look, including the photo, so an unrelated look can share a name.
                let matches = entry.library_id.as_deref().map_or_else(
                    || previous.is_some_and(|old| old == &*theme),
                    |id| id == library_id,
                );
                if !matches || theme.name == name {
                    return false;
                }
                theme.name = name.to_owned();
                entry.library_id = Some(library_id.to_owned());
                if let Some(SaveStatus::Saved { name: saved_name }) = &mut entry.library_save {
                    *saved_name = name.to_owned();
                }
                true
            };
            let mut changed = state.current.as_mut().is_some_and(rename);
            for entry in &mut state.history {
                changed |= rename(entry);
            }
            Ok(changed)
        }).map(|(state, changed)| changed.then_some(state))
    }

    fn apply(&self, state: &mut StoredState, mut entry: AppliedTheme) {
        self.queue_save(state, &mut entry);
        apply(&mut state.theme, entry);
    }

    fn update_choice(&self, change: impl FnOnce(&mut StoredState) -> Result<(), Refusal>) -> Result<ThemeState, Refusal> {
        let (state, _) = self.update_stored(true, |state| {
            change(state)?;
            Ok(true)
        })?;
        if let (Some(hub_root), Some(current)) = (self.dir.parent(), &state.current) {
            report::dispatch(hub_root, current);
        }
        Ok(state)
    }

    fn update(&self, change: impl FnOnce(&mut ThemeState) -> Result<(), Refusal>) -> Result<ThemeState, Refusal> {
        self.update_if(|state| {
            change(state)?;
            Ok(true)
        }).map(|(state, _)| state)
    }

    fn update_if(&self, change: impl FnOnce(&mut ThemeState) -> Result<bool, Refusal>) -> Result<(ThemeState, bool), Refusal> {
        self.update_stored(true, |state| change(&mut state.theme))
    }

    fn update_stored(&self, announce: bool, change: impl FnOnce(&mut StoredState) -> Result<bool, Refusal>) -> Result<(ThemeState, bool), Refusal> {
        std::fs::create_dir_all(&self.dir).map_err(unwritable)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("state.lock"))
            .map_err(unwritable)?;
        lock.lock_exclusive().map_err(unwritable)?;
        let mut state = self.read_stored().map_err(unwritable)?;
        if !change(&mut state)? {
            return Ok((state.theme, false));
        }
        if announce {
            state.theme.revision += 1;
        }
        let temporary = tempfile::NamedTempFile::new_in(&self.dir).map_err(unwritable)?;
        serde_json::to_writer_pretty(temporary.as_file(), &state).map_err(unwritable)?;
        temporary.as_file().sync_all().map_err(unwritable)?;
        temporary.persist(self.path()).map_err(unwritable)?;
        Ok((state.theme, true))
    }
}

fn mood_gate(state: &ThemeState, now: DateTime<Utc>) -> Result<(), Refusal> {
    if !state.mood_themes {
        return Err(Refusal::new(RefusalCode::MoodThemesOff, "mood themes are off; the operator turns them on in Appearance"));
    }
    if state.owner == Owner::Operator {
        return Err(Refusal::new(
            RefusalCode::OperatorHoldsTheme,
            "the operator chose this theme; mood sets wait until they hand it back to supervisors",
        ));
    }
    if let Some(retry_at) = state.last_mood_set_at.map(|last| last + mood_interval())
        && now < retry_at
    {
        return Err(Refusal {
            retry_at: Some(retry_at),
            ..Refusal::new(RefusalCode::MoodRateLimited, "one mood theme every five minutes")
        });
    }
    Ok(())
}

fn apply(state: &mut ThemeState, entry: AppliedTheme) {
    state.history.retain(|old| old.id != entry.id && old.choice != entry.choice);
    state.history.insert(0, entry.clone());
    state.history.truncate(HISTORY_LIMIT);
    state.set_at = Some(entry.set_at);
    state.current = Some(entry);
}
