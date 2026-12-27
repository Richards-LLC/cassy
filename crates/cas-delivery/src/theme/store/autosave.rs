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
    ops::{LibraryDelete, LibraryRename, Themes},
};
use uuid::Uuid;

const STAGING_PREFIX: &str = "cas-aut-";

pub fn is_staging_name(name: &str) -> bool {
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

#[derive(Serialize, Deserialize)]
pub(super) struct SavedLink {
    theme_id: String,
    destination: Destination,
    library_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct SaveJob {
    id: Uuid,
    theme_id: String,
    theme: SolvedTheme,
    project: Option<PathBuf>,
    destination: Option<Destination>,
    staging_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    existing_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prior_id: Option<String>,
}

impl ThemeStore {
    pub(super) fn queue_save(&self, state: &mut StoredState, entry: &mut AppliedTheme) {
        // Older state kept the Cloud ID only on the applied entry. Capture it
        // before reapply replaces history, and verify it in the target library.
        let prior_id = state
            .theme
            .history
            .iter()
            .find(|old| {
                old.id == entry.id && matches!(old.library_save, Some(SaveStatus::Saved { .. }))
            })
            .and_then(|old| old.library_id.clone());
        self.enqueue(&mut state.pending_saves, entry, prior_id, || {
            SaveJob::config(self, self.project.as_deref())
                .ok()
                .and_then(|(_, target)| target)
        });
    }

    fn enqueue(
        &self,
        pending: &mut Vec<SaveJob>,
        entry: &mut AppliedTheme,
        prior_id: Option<String>,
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
            existing_id: None,
            prior_id,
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
    pub fn save_history(&self, ids: &[String], team: &str) -> Result<Vec<String>, Refusal> {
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
                    self.enqueue(&mut state.pending_saves, entry, None, || {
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
            .flat_map(PerScheme::values)
            .map(|image| image.id.clone())
            .collect())
    }

    /// Cloud library edits and autosaves share this lock. Local applies take
    /// only the state lock and can queue jobs while Cloud requests are in flight.
    fn autosave_lock(&self) -> Result<std::fs::File, Refusal> {
        std::fs::create_dir_all(&self.dir).map_err(unwritable)?;
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("autosave.lock"))
            .map_err(unwritable)
    }

    pub(in crate::theme) fn rename_library(
        &self,
        library: &ThemeLibrary,
        name: &str,
        new_name: &str,
    ) -> Result<LibraryRename, Refusal> {
        let name = library_name(name)?;
        let new_name = library_name(new_name)?;
        let lock = self.autosave_lock()?;
        lock.lock_exclusive().map_err(unwritable)?;

        let before = self.read_stored().map_err(unwritable)?;
        let jobs = before.pending_saves;
        let candidates = jobs.iter().filter_map(|job| {
            job.destination_for(self, library, name)
                .map(|destination| (job, destination))
        });
        let mut candidates = candidates.peekable();
        if candidates.peek().is_some()
            && let Some(source) = library.inspect_save(name)?
            && let Ok(content) = serde_json::from_value::<LibrarySpec>(source.content)
            && let Ok(previous) = content.solve()
        {
            for (job, destination) in candidates {
                if same_look(&job.theme, &previous.theme)
                    && job.linked_id(&destination, &before.recent_saves)
                        .is_none_or(|id| id == source.metadata.id.as_str())
                {
                    job.clone().bind_existing(
                        self,
                        library,
                        destination,
                        &source.metadata.id,
                    )?;
                }
            }
        }

        let mut entry = library.rename(name, new_name)?;
        entry.content.spec.name = name.to_owned();
        let previous = entry.content.solve().ok().map(|solved| solved.theme);
        let result = self.update_stored(true, |state| {
            let mut settled = Vec::new();
            state.pending_saves.retain(|job| {
                let bound = job.existing_id.as_ref() == Some(&entry.metadata.id);
                // Jobs added after the checkpoint cannot have staged an upload
                // while we hold the autosave lock.
                if let Some(destination) = job.destination_for(self, library, name)
                    && (bound || (!jobs.iter().any(|old| old.id == job.id)
                        && previous.as_ref().is_some_and(|old| same_look(&job.theme, old))
                        && job.linked_id(&destination, &state.recent_saves)
                            .is_none_or(|id| id == entry.metadata.id.as_str())))
                {
                    settled.push((job.id, job.theme_id.clone(), destination));
                    return false;
                }
                true
            });

            let mut changed = !settled.is_empty();
            for (_, theme_id, destination) in &settled {
                self.remember_save(state, theme_id, destination, &entry.metadata.id);
            }
            for applied in state.theme.history.iter_mut().chain(&mut state.theme.current) {
                let ThemeChoice::Custom(theme) = &mut applied.choice else { continue };
                let saved = matches!(applied.library_save, Some(SaveStatus::Pending { job })
                    if settled.iter().any(|(id, ..)| *id == job));
                let matches = match (&applied.library_id, &applied.library_save) {
                    (Some(id), _) => id == &entry.metadata.id,
                    (None, Some(SaveStatus::Pending { .. })) => saved,
                    (None, _) => theme.name.trim() == name
                        && previous.as_ref().is_some_and(|old| same_look(theme, old)),
                };
                if matches && (theme.name != entry.metadata.name || saved) {
                    theme.name.clone_from(&entry.metadata.name);
                    applied.library_id = Some(entry.metadata.id.clone());
                    if saved || matches!(applied.library_save, Some(SaveStatus::Saved { .. })) {
                        applied.library_save = Some(SaveStatus::Saved { name: theme.name.clone() });
                    }
                    changed = true;
                }
            }
            Ok(changed)
        });
        let (state, warning) = match result {
            Ok((state, changed)) => (changed.then_some(state), None),
            Err(error) => (
                None,
                Some(format!(
                    "The team theme was renamed, but this machine could not update its theme history. {}",
                    error.message
                )),
            ),
        };
        Ok(LibraryRename {
            theme: entry.metadata,
            state,
            warning,
        })
    }

    pub(in crate::theme) fn delete_library(
        &self,
        library: &ThemeLibrary,
        name: &str,
    ) -> Result<LibraryDelete, Refusal> {
        let name = library_name(name)?;
        let lock = self.autosave_lock()?;
        lock.lock_exclusive().map_err(unwritable)?;

        let source = library.inspect_save(name)?;
        let Some(source) = source else {
            library.delete(name)?;
            return Ok(LibraryDelete {
                deleted: true,
                state: None,
                warning: None,
            });
        };
        let id = &source.metadata.id;
        let look = serde_json::from_value::<LibrarySpec>(source.content)
            .ok()
            .and_then(|spec| spec.solve().ok())
            .map(|solved| solved.theme);
        let before = self.read_stored().map_err(unwritable)?;
        let matches_source = |job: &SaveJob, destination: &Destination, links: &[SavedLink]| {
            if let Some(bound) = &job.existing_id {
                return bound == id;
            }
            if job.staging_id.as_ref() == Some(id) {
                return true;
            }
            look.as_ref().is_some_and(|look| same_look(&job.theme, look))
                && job.linked_id(destination, links).map_or_else(
                    || job.names(job.theme.name.trim()).iter().any(|candidate| candidate == name),
                    |linked| linked == id.as_str(),
                )
        };
        for job in &before.pending_saves {
            if let Some(destination) = job.target_in(self, library)
                && matches_source(job, &destination, &before.recent_saves)
            {
                job.clone().bind_existing(self, library, destination, id)?;
            }
        }

        library.delete(name)?;
        let result = self.update_stored(true, |state| {
            let mut cancelled = Vec::new();
            state.pending_saves.retain(|job| {
                let matches = job.target_in(self, library).is_some_and(|destination| {
                    let matches = matches_source(job, &destination, &state.recent_saves);
                    // If cleanup found that an older job had already published
                    // a different row, let it finish by its own ID.
                    matches && (job.staging_id.is_none()
                        || job.staging_id.as_ref() == Some(id)
                        || job.existing_id.as_ref() == Some(id))
                });
                if matches {
                    cancelled.push(job.id);
                }
                !matches
            });
            let links = state.recent_saves.len();
            state.recent_saves.retain(|link| {
                &link.library_id != id
                    || !library.matches_destination(&link.destination.endpoint, &link.destination.team)
            });
            let mut changed = !cancelled.is_empty() || state.recent_saves.len() != links;
            for entry in state.theme.history.iter_mut().chain(&mut state.theme.current) {
                if entry.library_id.as_ref() == Some(id)
                    || matches!(entry.library_save, Some(SaveStatus::Pending { job }) if cancelled.contains(&job))
                {
                    entry.library_id = None;
                    entry.library_save = None;
                    changed = true;
                }
            }
            Ok(changed)
        });
        let (state, warning) = match result {
            Ok((state, changed)) => (changed.then_some(state), None),
            Err(error) => (None, Some(format!(
                "The team theme was deleted, but this machine could not update its theme history. {}",
                error.message
            ))),
        };
        Ok(LibraryDelete {
            deleted: true,
            state,
            warning,
        })
    }

    pub fn retry_library_saves(&self) -> Result<(), Refusal> {
        if self
            .read_stored()
            .map_err(unwritable)?
            .pending_saves
            .is_empty()
        {
            return Ok(());
        }
        let lock = self.autosave_lock()?;
        if let Err(error) = lock.try_lock_exclusive() {
            return if error.kind() == std::io::ErrorKind::WouldBlock {
                Ok(())
            } else {
                Err(unwritable(error))
            };
        }

        for mut job in self.read_stored().map_err(unwritable)?.pending_saves {
            let result = job.save(self);
            let (status, library_id, linked) = match result {
                Ok((entry, linked)) => (SaveStatus::Saved { name: entry.name }, Some(entry.id), linked),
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
                    false,
                ),
            };

            self.update_stored(true, |state| {
                state.pending_saves.retain(|queued| queued.id != job.id);
                if let (Some(id), Some(destination)) = (&library_id, &job.destination) {
                    self.remember_save(state, &job.theme_id, destination, id);
                }
                for entry in state
                    .theme
                    .history
                    .iter_mut()
                    .chain(&mut state.theme.current)
                {
                    if entry.library_id.is_none()
                        && entry.library_save == Some(SaveStatus::Pending { job: job.id })
                    {
                        entry.library_save = Some(status.clone());
                        entry.library_id = library_id.clone();
                        if linked
                            && let (SaveStatus::Saved { name }, ThemeChoice::Custom(theme)) =
                                (&status, &mut entry.choice)
                        {
                            theme.name.clone_from(name);
                        }
                    }
                    if let (Some(id), SaveStatus::Saved { name }, ThemeChoice::Custom(theme)) =
                        (&job.existing_id, &status, &mut entry.choice)
                        && entry.library_id.as_ref() == Some(id)
                    {
                        theme.name.clone_from(name);
                        if matches!(entry.library_save, Some(SaveStatus::Saved { .. })) {
                            entry.library_save = Some(status.clone());
                        }
                    }
                }
                Ok(true)
            })?;
        }
        Ok(())
    }

    fn remember_save(
        &self,
        state: &mut StoredState,
        theme_id: &str,
        destination: &Destination,
        id: &str,
    ) {
        let previews = self.dir.join("previews");
        let cached = |id: &str| previews.join(id).join("report.json").is_file();
        state.recent_saves.retain(|link| {
            cached(&link.theme_id)
                && (link.theme_id != theme_id || link.destination != *destination)
        });
        if cached(theme_id) {
            state.recent_saves.push(SavedLink {
                theme_id: theme_id.to_owned(),
                destination: destination.clone(),
                library_id: id.to_owned(),
            });
        }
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

fn same_look(local: &SolvedTheme, previous: &SolvedTheme) -> bool {
    let mut previous = previous.clone();
    previous.name.clone_from(&local.name);
    previous.solver = local.solver;
    previous == *local
}

impl SaveJob {
    fn destination_for(
        &self,
        store: &ThemeStore,
        library: &ThemeLibrary,
        name: &str,
    ) -> Option<Destination> {
        if self.theme.name.trim() != name {
            return None;
        }
        self.target_in(store, library)
    }

    fn target_in(&self, store: &ThemeStore, library: &ThemeLibrary) -> Option<Destination> {
        self.destination
            .clone()
            .or_else(|| Self::config(store, self.project.as_deref()).ok()?.1)
            .filter(|target| library.matches_destination(&target.endpoint, &target.team))
    }

    fn bind_existing(
        mut self,
        store: &ThemeStore,
        library: &ThemeLibrary,
        destination: Destination,
        id: &str,
    ) -> Result<(), Refusal> {
        let stage = self.stage_name();
        if let Some(bound) = &self.existing_id {
            if bound == id {
                self.remove_stage(library, &stage)?;
            }
            return Ok(());
        }
        match library.inspect_save(&stage)? {
            Some(row) => {
                let owned = self.staging_id.as_ref().map_or_else(
                    || {
                        serde_json::from_value::<LibrarySpec>(row.content)
                            .ok()
                            .and_then(|content| content.solve().ok())
                            .is_some_and(|solved| same_look(&self.theme, &solved.theme))
                    },
                    |staged_id| staged_id == &row.metadata.id,
                );
                if !owned {
                    return Ok(());
                }
                self.staging_id = Some(row.metadata.id);
            }
            None if self
                .staging_id
                .as_deref()
                .is_some_and(|staged_id| staged_id != id) =>
            {
                // The job had already published a different row.
                return Ok(());
            }
            None => {}
        }
        // Resume by ID if the Cloud edit commits but its response is lost.
        self.destination = Some(destination);
        self.existing_id = Some(id.to_owned());
        store.checkpoint_save(&self)?;
        // A timed-out publish can still reach Cloud. Retire the stage before
        // the old public name becomes available again.
        self.remove_stage(library, &stage)
    }

    fn stage_name(&self) -> String {
        format!("{STAGING_PREFIX}{}", self.id.simple())
    }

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

    fn library(&mut self, store: &ThemeStore) -> Result<ThemeLibrary, Refusal> {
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
        ThemeLibrary::from_config(config, Some(destination.team))
    }

    fn linked_id<'a>(
        &'a self,
        destination: &Destination,
        links: &'a [SavedLink],
    ) -> Option<&'a str> {
        links.iter()
            .find(|link| link.theme_id == self.theme_id && link.destination == *destination)
            .map(|link| link.library_id.as_str())
            .or(self.prior_id.as_deref())
    }

    fn save(&mut self, store: &ThemeStore) -> Result<(LibraryTheme, bool), Refusal> {
        if let Some(id) = self.existing_id.clone() {
            let library = self.library(store)?;
            self.remove_stage(&library, &self.stage_name())?;
            return Self::published_row(&library, &id).map(|entry| (entry, true));
        }
        let hub = store.dir.parent().expect("theme directory has a hub root");
        let mut spec = Themes::new(hub).spec_for_save(&self.theme_id, self.theme.clone())?;
        spec.name = library_name(&spec.name)?.to_owned();
        let (spec, image) = portable_spec(spec)?;
        if image.as_ref().map(|image| PerScheme::Both(image.background())) != self.theme.background {
            return Err(Refusal::new(
                RefusalCode::ImageRefused,
                "The saved photo is missing or no longer matches this theme.",
            ));
        }

        let library = self.library(store)?;
        let stage = self.stage_name();
        if self.staging_id.is_none() {
            let state = store.read_stored().map_err(unwritable)?;
            let destination = self.destination.as_ref().expect("library resolved a destination");
            if let Some(id) = self.linked_id(destination, &state.recent_saves)
                && let Some(entry) = library.list_for_save()?.into_iter().find(|entry| entry.id == id)
                && let Some(candidate) = library.inspect_save(&entry.name)?
                && candidate.metadata.id == id
                && self.matches(&candidate, image.as_ref())
            {
                return Ok((candidate.metadata, true));
            }
        }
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
        result.map(|entry| (entry, false))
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
                return Self::published_row(library, id);
            }
            (None, None) => {}
        }
        let mut available = Vec::new();
        for name in self.names(&spec.name) {
            match library.inspect_save(&name)? {
                Some(entry) if self.matches(&entry, image) => {
                    self.remove_stage(library, stage)?;
                    return Ok(entry.metadata);
                }
                Some(_) => {}
                None => available.push(name),
            }
        }

        for name in available {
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

    fn published_row(library: &ThemeLibrary, id: &str) -> Result<LibraryTheme, Refusal> {
        library
            .list_for_save()?
            .into_iter()
            .find(|entry| entry.id == id)
            .ok_or_else(|| {
                Refusal::new(
                    RefusalCode::LibraryNotFound,
                    "The library removed this theme during the save.",
                )
            })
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
        content
            .solve()
            .is_ok_and(|solved| same_look(&self.theme, &solved.theme))
    }

    fn remove_stage(&self, library: &ThemeLibrary, stage: &str) -> Result<(), Refusal> {
        let Some(id) = &self.staging_id else {
            return Ok(());
        };
        if library
            .inspect_save(stage)?
            .is_some_and(|entry| &entry.metadata.id == id)
        {
            match library.delete_save_stage(stage) {
                Err(error) if error.code == RefusalCode::LibraryNotFound => {}
                result => {
                    result?;
                }
            }
        }
        Ok(())
    }
}
