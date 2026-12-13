//! Durable library saves for custom applies. The hub drains this queue separately
//! from theme changes so a slow or signed-out Cloud never delays the local look.

use super::*;
use crate::cloud::{CloudConfig, peers};
use crate::theme::{
    ThemeSpec,
    library::{
        LibrarySpec, LibraryTheme, SaveCandidate, ThemeImage, ThemeLibrary, library_name,
        portable_spec, require_scene_size, user_team,
    },
    ops::Themes,
};
use uuid::Uuid;

const STAGING_PREFIX: &str = "cas-aut-";

pub(in crate::theme) fn is_staging_name(name: &str) -> bool {
    name.strip_prefix(STAGING_PREFIX)
        .is_some_and(|id| id.len() == 32 && Uuid::parse_str(id).is_ok())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(in crate::theme) enum SaveStatus {
    Pending { job: Uuid },
    Saved { name: String },
    Refused { code: RefusalCode, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Destination {
    endpoint: String,
    team: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct SaveJob {
    id: Uuid,
    theme_id: String,
    theme: SolvedTheme,
    project: Option<PathBuf>,
    destination: Option<Destination>,
    staging_id: Option<String>,
}

impl ThemeStore {
    pub(super) fn queue_save(&self, state: &mut StoredState, entry: &mut AppliedTheme) {
        self.enqueue(&mut state.pending_saves, entry, || {
            SaveJob::config(self, self.project.as_deref())
                .ok()
                .and_then(|(_, target)| target)
        });
    }

    fn enqueue(
        &self,
        pending: &mut Vec<SaveJob>,
        entry: &mut AppliedTheme,
        destination: impl FnOnce() -> Option<Destination>,
    ) {
        let ThemeChoice::Custom(theme) = &entry.choice else {
            return;
        };
        if entry.library_id.is_some() {
            return;
        }

        let job = SaveJob {
            id: Uuid::new_v4(),
            theme_id: entry.id.clone(),
            theme: theme.clone(),
            project: self.project.clone(),
            destination: destination(),
            staging_id: None,
        };
        let id = if let Some(queued) = pending.iter().find(|queued| {
            queued.theme == job.theme
                && queued.project == job.project
                && queued.destination == job.destination
        }) {
            queued.id
        } else {
            let id = job.id;
            pending.push(job);
            id
        };
        entry.library_save = Some(SaveStatus::Pending { job: id });
    }

    /// Queues reviewed history for the selected user team without applying it.
    pub(crate) fn save_history(&self, ids: &[String], team: &str) -> Result<Vec<String>, Refusal> {
        let (_, destination) = SaveJob::config(self, None)?;
        let destination = destination
            .filter(|target| target.team == team)
            .ok_or_else(|| {
                Refusal::new(
                    RefusalCode::OutOfBounds,
                    "The approved team must match the selected Cloud team.",
                )
            })?;
        let mut queued = Vec::new();
        self.update_stored(true, |state| {
            for id in ids {
                let entry = state
                    .theme
                    .history
                    .iter_mut()
                    .find(|entry| {
                        &entry.id == id && matches!(&entry.choice, ThemeChoice::Custom(_))
                    })
                    .ok_or_else(|| {
                        Refusal::new(
                            RefusalCode::OutOfBounds,
                            format!("No custom theme {id} in history."),
                        )
                    })?;
                if entry.library_id.is_none() && !queued.contains(id) {
                    self.enqueue(&mut state.pending_saves, entry, || {
                        Some(destination.clone())
                    });
                    if let Some(current) = state
                        .theme
                        .current
                        .as_mut()
                        .filter(|current| current.id == entry.id)
                    {
                        current.library_save = entry.library_save.clone();
                    }
                    queued.push(id.clone());
                }
            }
            Ok(!queued.is_empty())
        })?;
        Ok(queued)
    }

    pub(in crate::theme) fn held_images(&self) -> anyhow::Result<Vec<String>> {
        let state = self.read_stored()?;
        Ok(state
            .theme
            .history
            .iter()
            .chain(&state.theme.current)
            .filter_map(|entry| match &entry.choice {
                ThemeChoice::Custom(theme) => theme.background.as_ref(),
                ThemeChoice::Colourway(_) => None,
            })
            .chain(
                state
                    .pending_saves
                    .iter()
                    .filter_map(|job| job.theme.background.as_ref()),
            )
            .map(|image| image.id.clone())
            .collect())
    }

    /// A separate lock covers Cloud operations and their local checkpoints. Apply
    /// only takes the state lock, so it is free to add jobs during a request.
    pub(crate) fn retry_library_saves(&self) -> Result<(), Refusal> {
        if self
            .read_stored()
            .map_err(unwritable)?
            .pending_saves
            .is_empty()
        {
            return Ok(());
        }
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("autosave.lock"))
            .map_err(unwritable)?;
        if let Err(error) = lock.try_lock_exclusive() {
            return if error.kind() == std::io::ErrorKind::WouldBlock {
                Ok(())
            } else {
                Err(unwritable(error))
            };
        }

        for mut job in self.read_stored().map_err(unwritable)?.pending_saves {
            let result = job.save(self);
            let (status, library_id) = match result {
                Ok(entry) => (SaveStatus::Saved { name: entry.name }, Some(entry.id)),
                Err(error)
                    if matches!(
                        error.code,
                        RefusalCode::LibraryUnavailable | RefusalCode::HubStateUnwritable
                    ) =>
                {
                    continue;
                }
                Err(error) => (
                    SaveStatus::Refused {
                        code: error.code,
                        message: error.message,
                    },
                    None,
                ),
            };

            self.update_stored(true, |state| {
                state.pending_saves.retain(|queued| queued.id != job.id);
                for entry in state
                    .theme
                    .history
                    .iter_mut()
                    .chain(&mut state.theme.current)
                {
                    if entry.library_save == Some(SaveStatus::Pending { job: job.id }) {
                        entry.library_save = Some(status.clone());
                        entry.library_id = library_id.clone();
                    }
                }
                Ok(true)
            })?;
        }
        Ok(())
    }

    fn checkpoint_save(&self, job: &SaveJob) -> Result<(), Refusal> {
        self.update_stored(false, |state| {
            if let Some(queued) = state
                .pending_saves
                .iter_mut()
                .find(|queued| queued.id == job.id)
            {
                *queued = job.clone();
                return Ok(true);
            }
            Ok(false)
        })?;
        Ok(())
    }
}

fn retry(message: &str) -> Refusal {
    Refusal::new(RefusalCode::LibraryUnavailable, message)
}

impl SaveJob {
    fn config(
        store: &ThemeStore,
        project: Option<&Path>,
    ) -> Result<(CloudConfig, Option<Destination>), Refusal> {
        let hub = store.dir.parent().expect("theme directory has a hub root");
        let unavailable = |_| retry("Could not read the Cloud configuration for the theme save.");
        let user = report::config_path(hub)
            .as_deref()
            .map(CloudConfig::load_from)
            .transpose()
            .map_err(unavailable)?
            .unwrap_or_default();
        let (config, team) = if let Some(project) = project {
            let mut config = CloudConfig::load_from_cas_dir(project).map_err(unavailable)?;
            config.inherit_credentials_from(&user);
            let team = config.active_team_id_with_user_config(Some(&user));
            (config, team)
        } else {
            let team = user_team(&user);
            (user, team)
        };
        let target = team.map(|team| Destination {
            endpoint: config.endpoint.clone(),
            team,
        });
        Ok((config, target))
    }

    fn save(&mut self, store: &ThemeStore) -> Result<LibraryTheme, Refusal> {
        let hub = store.dir.parent().expect("theme directory has a hub root");
        let mut spec = Themes::new(hub).spec_for_save(&self.theme_id, self.theme.clone())?;
        spec.name = library_name(&spec.name)?.to_owned();
        let (spec, image) = portable_spec(spec)?;
        if image.as_ref().map(ThemeImage::background) != self.theme.background {
            return Err(Refusal::new(
                RefusalCode::ImageRefused,
                "The saved photo is missing or no longer matches this theme.",
            ));
        }

        let (config, destination) = Self::config(store, self.project.as_deref())?;
        let destination =
            destination.ok_or_else(|| retry("Choose a Cloud team to save this theme."))?;
        if let Some(expected) = &self.destination {
            if *expected != destination {
                return Err(retry("Select the original Cloud team to resume this save."));
            }
        } else {
            self.destination = Some(destination.clone());
            store.checkpoint_save(self)?;
        }
        let library = ThemeLibrary::from_config(config, Some(destination.team))?;
        let stage = format!("{STAGING_PREFIX}{}", self.id.simple());
        let result = self.publish(store, &library, &stage, &spec, image.as_ref());
        // Refusals after staging may leave a row if Cloud now denies cleanup.
        if let Err(refusal) = &result
            && refusal.code != RefusalCode::LibraryUnavailable
            && refusal.code != RefusalCode::HubStateUnwritable
            && self.staging_id.is_some()
            && let Err(error) = self.remove_stage(&library, &stage)
        {
            tracing::warn!(%stage, %error, "could not remove the theme autosave staging entry");
        }
        result
    }

    fn publish(
        &mut self,
        store: &ThemeStore,
        library: &ThemeLibrary,
        stage: &str,
        spec: &ThemeSpec,
        image: Option<&ThemeImage>,
    ) -> Result<LibraryTheme, Refusal> {
        match (self.staging_id.as_deref(), library.inspect_save(stage)?) {
            (Some(id), Some(entry)) if entry.metadata.id == id && self.matches(&entry, image) => {}
            (None, Some(entry)) if self.matches(&entry, image) => {
                self.staging_id = Some(entry.metadata.id);
                store.checkpoint_save(self)?;
            }
            (_, Some(_)) => {
                return Err(Refusal::new(
                    RefusalCode::LibraryNameTaken,
                    "The theme upload entry changed before the save finished.",
                ));
            }
            // Reconcile a lost PATCH response by stable id, even after a
            // further rename. If the row was deleted, respect that deletion.
            (Some(id), None) => {
                return library
                    .list()?
                    .into_iter()
                    .find(|entry| entry.id == id)
                    .ok_or_else(|| {
                        Refusal::new(
                            RefusalCode::LibraryNotFound,
                            "The library removed this theme during the save.",
                        )
                    });
            }
            (None, None) => {}
        }
        for name in self.names(&spec.name) {
            match library.inspect_save(&name)? {
                Some(entry) if self.matches(&entry, image) => {
                    self.remove_stage(library, stage)?;
                    return Ok(entry.metadata);
                }
                Some(_) => continue,
                None => {}
            }

            if name != spec.name {
                let mut renamed = spec.clone();
                renamed.name.clone_from(&name);
                require_scene_size(&renamed)?;
            }

            if self.staging_id.is_none() {
                // PUT is an upsert. Only use the randomly allocated staging
                // name, whose previous write we reconciled above.
                let machine = self
                    .project
                    .as_deref()
                    .map_or_else(peers::machine_label, peers::machine_label_for);
                let entry = library.put_spec(stage, spec, image, None, &machine, true)?;
                self.staging_id = Some(entry.id);
                store.checkpoint_save(self)?;
            }

            match library.publish_save(stage, &name) {
                Ok(entry) => return Ok(entry),
                Err(error) if error.code == RefusalCode::LibraryNameTaken => {
                    match library.inspect_save(&name)? {
                        Some(entry) if self.matches(&entry, image) => {
                            self.remove_stage(library, stage)?;
                            return Ok(entry.metadata);
                        }
                        Some(_) => continue,
                        None => return Err(retry("The library name changed during the save.")),
                    }
                }
                Err(error) if error.code == RefusalCode::LibraryNotFound => {
                    return Err(retry("The theme upload entry moved during the save."));
                }
                Err(error) => return Err(error),
            }
        }
        Err(Refusal::new(
            RefusalCode::LibraryNameTaken,
            "Other themes already use the available names for this theme.",
        ))
    }

    fn names(&self, desired: &str) -> [String; 3] {
        let suffixed = |length| {
            let suffix = self.theme_id.get(..length).unwrap_or(&self.theme_id);
            let prefix: String = desired.chars().take(40 - length - 3).collect();
            format!("{} ({suffix})", prefix.trim_end())
        };
        [desired.to_owned(), suffixed(8), suffixed(16)]
    }

    fn matches(&self, entry: &SaveCandidate, image: Option<&ThemeImage>) -> bool {
        let Ok(content) = serde_json::from_value::<LibrarySpec>(entry.content.clone()) else {
            return false;
        };
        if content.spec.background_image.is_some() {
            return false;
        }
        match (&content.background_image, image) {
            (Some(attachment), Some(image)) if attachment.verify(image).is_ok() => {}
            (None, None) => {}
            _ => return false,
        }
        content.solve().is_ok_and(|mut solved| {
            solved.theme.name.clone_from(&self.theme.name);
            solved.theme.solver = self.theme.solver;
            solved.theme == self.theme
        })
    }

    fn remove_stage(&self, library: &ThemeLibrary, stage: &str) -> Result<(), Refusal> {
        let Some(id) = &self.staging_id else {
            return Ok(());
        };
        if library
            .inspect_save(stage)?
            .is_some_and(|entry| &entry.metadata.id == id)
        {
            match library.delete(stage) {
                Err(error) if error.code == RefusalCode::LibraryNotFound => {}
                result => {
                    result?;
                }
            }
        }
        Ok(())
    }
}
