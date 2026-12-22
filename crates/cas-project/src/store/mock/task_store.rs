use std::collections::{HashMap, HashSet};
use std::sync::RwLock;

use crate::store::TaskStore;
use crate::store::mock::id_counter::IdCounter;
use crate::types::{Dependency, DependencyType, Task, TaskStatus, TaskType};
use cas_store::{Result, StoreError};
use chrono::{DateTime, Utc};
use serde_json::Value;

/// In-memory mock implementation of the TaskStore trait.
#[derive(Debug)]
pub struct MockTaskStore {
    tasks: RwLock<HashMap<String, Task>>,
    execution_states: RwLock<HashMap<String, Value>>,
    dependencies: RwLock<Vec<Dependency>>,
    id_counter: IdCounter,
    error_on_next: RwLock<Option<StoreError>>,
    fail_get: RwLock<Option<(usize, fn() -> StoreError)>>,
}

impl Default for MockTaskStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MockTaskStore {
    /// Create a new empty mock task store.
    pub fn new() -> Self {
        Self {
            tasks: RwLock::new(HashMap::new()),
            execution_states: RwLock::new(HashMap::new()),
            dependencies: RwLock::new(Vec::new()),
            id_counter: IdCounter::default(),
            error_on_next: RwLock::new(None),
            fail_get: RwLock::new(None),
        }
    }

    /// Create with pre-populated tasks.
    pub fn with_tasks(tasks: Vec<Task>) -> Self {
        let store = Self::new();
        {
            let mut map = store.tasks.write().unwrap();
            for task in tasks {
                map.insert(task.id.clone(), task);
            }
        }
        store
    }

    /// Inject an error.
    pub fn inject_error(&self, error: StoreError) {
        *self.error_on_next.write().unwrap() = Some(error);
    }

    /// Fail the `get` after the next `skip` ones, once.
    pub fn fail_get(&self, skip: usize, error: fn() -> StoreError) {
        *self.fail_get.write().unwrap() = Some((skip, error));
    }

    /// Forget [`Self::fail_get`], and say whether that `get` was reached.
    pub fn take_fail_get(&self) -> bool {
        self.fail_get.write().unwrap().take().is_none()
    }

    fn check_error(&self) -> Result<()> {
        let mut error = self.error_on_next.write().unwrap();
        if let Some(value) = error.take() {
            return Err(value);
        }
        Ok(())
    }

    /// Get count (for testing).
    pub fn len(&self) -> usize {
        self.tasks.read().unwrap().len()
    }

    /// Check if empty (for testing).
    pub fn is_empty(&self) -> bool {
        self.tasks.read().unwrap().is_empty()
    }
}

impl TaskStore for MockTaskStore {
    fn init(&self) -> Result<()> {
        self.check_error()
    }

    fn generate_id(&self) -> Result<String> {
        self.check_error()?;
        let counter = self.id_counter.next();
        Ok(format!("cas-{counter:04x}"))
    }

    fn add(&self, task: &Task) -> Result<()> {
        self.check_error()?;
        let mut tasks = self.tasks.write().unwrap();
        if tasks.contains_key(&task.id) {
            return Err(StoreError::EntryExists(task.id.clone()));
        }
        tasks.insert(task.id.clone(), task.clone());
        Ok(())
    }

    fn get(&self, id: &str) -> Result<Task> {
        self.check_error()?;
        let mut fail = self.fail_get.write().unwrap();
        match fail.take() {
            Some((0, error)) => return Err(error()),
            left => *fail = left.map(|(skip, error)| (skip - 1, error)),
        }
        drop(fail);
        let tasks = self.tasks.read().unwrap();
        tasks
            .get(id)
            .cloned()
            .ok_or_else(|| StoreError::NotFound(id.to_string()))
    }

    fn get_execution_state(&self, task_id: &str) -> Result<Option<Value>> {
        self.check_error()?;
        Ok(self.execution_states.read().unwrap().get(task_id).cloned())
    }

    fn patch_execution_state(&self, task_id: &str, patch: &Value) -> Result<Value> {
        self.check_error()?;
        if !self.tasks.read().unwrap().contains_key(task_id) {
            return Err(StoreError::NotFound(task_id.to_string()));
        }
        let current = self
            .execution_states
            .read()
            .unwrap()
            .get(task_id)
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()));
        let next = cas_types::merge_task_execution_state_patch(&current, patch)
            .map_err(StoreError::Parse)?;
        let mut states = self.execution_states.write().unwrap();
        if next.as_object().is_some_and(|object| object.is_empty()) {
            states.remove(task_id);
        } else {
            states.insert(task_id.to_string(), next.clone());
        }
        Ok(next)
    }

    fn update(&self, task: &Task) -> Result<DateTime<Utc>> {
        self.check_error()?;
        let mut tasks = self.tasks.write().unwrap();
        if !tasks.contains_key(&task.id) {
            return Err(StoreError::NotFound(task.id.clone()));
        }
        // cas-ec74: mirror SqliteTaskStore exactly — `updated_at` is store-owned,
        // so re-stamp from our own clock instead of honouring the caller. The
        // mock used to persist `task.updated_at` verbatim, which meant no test
        // written against it could ever observe (or catch) the production
        // producer/consumer timestamp mismatch.
        let now = Utc::now();
        let mut stored = task.clone();
        stored.updated_at = now;
        tasks.insert(task.id.clone(), stored);
        Ok(now)
    }

    fn update_if_current(&self, task: &Task, expected: &Task) -> Result<DateTime<Utc>> {
        self.check_error()?;
        let mut tasks = self.tasks.write().unwrap();
        let current = tasks.get(&task.id)
            .ok_or_else(|| StoreError::NotFound(task.id.clone()))?;
        if task.id != expected.id || current.updated_at != expected.updated_at
            || current.status != expected.status
        {
            return Err(StoreError::Other("task changed since close snapshot; park refused".into()));
        }
        let now = Utc::now();
        let mut stored = task.clone();
        stored.updated_at = now;
        tasks.insert(task.id.clone(), stored);
        Ok(now)
    }

    fn update_from_sync(&self, task: &Task, expected: &Task) -> Result<Option<DateTime<Utc>>> {
        self.check_error()?;
        let mut tasks = self.tasks.write().unwrap();
        let current = tasks
            .get(&task.id)
            .ok_or_else(|| StoreError::NotFound(task.id.clone()))?;
        if current.updated_at != expected.updated_at {
            return Ok(None);
        }
        let now = Utc::now();
        let mut stored = task.clone();
        stored.updated_at = now;
        tasks.insert(task.id.clone(), stored);
        Ok(Some(now))
    }

    fn record_merge_admission(
        &self,
        task_id: &str,
        merge_commit: &str,
        admission: cas_types::MergeCiAdmission,
    ) -> Result<bool> {
        self.check_error()?;
        let mut tasks = self.tasks.write().unwrap();
        let task = tasks
            .get_mut(task_id)
            .ok_or_else(|| StoreError::NotFound(task_id.to_string()))?;
        if task.status != TaskStatus::AwaitingMerge || task.deliverables.merge_conflicted {
            return Ok(false);
        }
        task.deliverables.green_merge_commit = Some(merge_commit.to_string());
        task.deliverables.merge_ci_admission = Some(admission);
        task.updated_at = Utc::now();
        Ok(true)
    }

    fn append_note(&self, task_id: &str, formatted_note: &str) -> Result<DateTime<Utc>> {
        self.check_error()?;
        let mut tasks = self.tasks.write().unwrap();
        let task = tasks
            .get_mut(task_id)
            .ok_or_else(|| StoreError::NotFound(task_id.to_string()))?;
        if task.notes.is_empty() {
            task.notes = formatted_note.to_string();
        } else {
            task.notes.push_str("\n\n");
            task.notes.push_str(formatted_note);
        }
        let now = Utc::now();
        task.updated_at = now;
        Ok(now)
    }

    fn delete(&self, id: &str) -> Result<()> {
        self.check_error()?;
        let mut tasks = self.tasks.write().unwrap();
        tasks
            .remove(id)
            .ok_or_else(|| StoreError::NotFound(id.to_string()))?;
        let mut deps = self.dependencies.write().unwrap();
        deps.retain(|dependency| dependency.from_id != id && dependency.to_id != id);
        self.execution_states.write().unwrap().remove(id);
        Ok(())
    }

    fn list(&self, status: Option<TaskStatus>) -> Result<Vec<Task>> {
        self.check_error()?;
        let tasks = self.tasks.read().unwrap();
        let mut list: Vec<Task> = tasks
            .values()
            .filter(|task| status.is_none() || Some(task.status) == status)
            .cloned()
            .collect();
        list.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
        Ok(list)
    }

    fn list_ready(&self) -> Result<Vec<Task>> {
        self.check_error()?;
        let tasks = self.tasks.read().unwrap();
        let deps = self.dependencies.read().unwrap();

        let blocked_ids: HashSet<_> = deps
            .iter()
            .filter(|dependency| dependency.dep_type == DependencyType::Blocks)
            .filter(|dependency| {
                tasks
                    .get(&dependency.to_id)
                    .map(|task| !task.is_terminal())
                    .unwrap_or(false)
            })
            .map(|dependency| dependency.from_id.clone())
            .collect();

        let mut list: Vec<Task> = tasks
            .values()
            .filter(|task| {
                (task.status == TaskStatus::Open || task.status == TaskStatus::InProgress)
                    && !blocked_ids.contains(&task.id)
            })
            .cloned()
            .collect();

        list.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
        Ok(list)
    }

    fn list_blocked(&self) -> Result<Vec<(Task, Vec<Task>)>> {
        self.check_error()?;
        let tasks = self.tasks.read().unwrap();
        let deps = self.dependencies.read().unwrap();

        let mut result = Vec::new();
        for task in tasks.values() {
            if task.is_terminal() {
                continue;
            }

            let blockers: Vec<Task> = deps
                .iter()
                .filter(|dependency| {
                    dependency.from_id == task.id && dependency.dep_type == DependencyType::Blocks
                })
                .filter_map(|dependency| {
                    tasks
                        .get(&dependency.to_id)
                        .filter(|candidate| !candidate.is_terminal())
                        .cloned()
                })
                .collect();

            if !blockers.is_empty() {
                result.push((task.clone(), blockers));
            }
        }

        result.sort_by(|a, b| a.0.priority.cmp(&b.0.priority));
        Ok(result)
    }

    fn list_pending_verification(&self) -> Result<Vec<Task>> {
        self.check_error()?;
        let tasks = self.tasks.read().unwrap();
        Ok(tasks
            .values()
            .filter(|t| t.pending_verification)
            .cloned()
            .collect())
    }

    fn list_pending_worktree_merge(&self) -> Result<Vec<Task>> {
        self.check_error()?;
        let tasks = self.tasks.read().unwrap();
        Ok(tasks
            .values()
            .filter(|t| t.pending_worktree_merge)
            .cloned()
            .collect())
    }

    fn close(&self) -> Result<()> {
        self.check_error()
    }

    fn add_dependency(&self, dep: &Dependency) -> Result<()> {
        self.check_error()?;

        let tasks = self.tasks.read().unwrap();
        if !tasks.contains_key(&dep.from_id) {
            return Err(StoreError::NotFound(dep.from_id.clone()));
        }
        if !tasks.contains_key(&dep.to_id) {
            return Err(StoreError::NotFound(dep.to_id.clone()));
        }
        drop(tasks);

        if self.would_create_cycle(&dep.from_id, &dep.to_id)? {
            return Err(StoreError::CyclicDependency(
                dep.from_id.clone(),
                dep.to_id.clone(),
            ));
        }

        let mut deps = self.dependencies.write().unwrap();
        deps.push(dep.clone());
        Ok(())
    }

    fn remove_dependency(&self, from_id: &str, to_id: &str) -> Result<()> {
        self.check_error()?;
        let mut deps = self.dependencies.write().unwrap();
        let len_before = deps.len();
        deps.retain(|dependency| !(dependency.from_id == from_id && dependency.to_id == to_id));
        if deps.len() == len_before {
            return Err(StoreError::NotFound(format!("{from_id} -> {to_id}")));
        }
        Ok(())
    }

    fn remove_dependency_of_type(
        &self,
        from_id: &str,
        to_id: &str,
        dep_type: DependencyType,
    ) -> Result<bool> {
        self.check_error()?;
        let mut deps = self.dependencies.write().unwrap();
        let len_before = deps.len();
        deps.retain(|dependency| {
            !(dependency.from_id == from_id
                && dependency.to_id == to_id
                && dependency.dep_type == dep_type)
        });
        Ok(deps.len() < len_before)
    }

    fn get_dependencies(&self, task_id: &str) -> Result<Vec<Dependency>> {
        self.check_error()?;
        let deps = self.dependencies.read().unwrap();
        Ok(deps
            .iter()
            .filter(|dependency| dependency.from_id == task_id)
            .cloned()
            .collect())
    }

    fn get_dependents(&self, task_id: &str) -> Result<Vec<Dependency>> {
        self.check_error()?;
        let deps = self.dependencies.read().unwrap();
        Ok(deps
            .iter()
            .filter(|dependency| dependency.to_id == task_id)
            .cloned()
            .collect())
    }

    fn get_blockers(&self, task_id: &str) -> Result<Vec<Task>> {
        self.check_error()?;
        let tasks = self.tasks.read().unwrap();
        let deps = self.dependencies.read().unwrap();

        Ok(deps
            .iter()
            .filter(|dependency| {
                dependency.from_id == task_id && dependency.dep_type == DependencyType::Blocks
            })
            .filter_map(|dependency| tasks.get(&dependency.to_id).cloned())
            .collect())
    }

    fn would_create_cycle(&self, from_id: &str, to_id: &str) -> Result<bool> {
        self.check_error()?;

        let deps = self.dependencies.read().unwrap();

        let mut visited = HashSet::new();
        let mut stack = vec![to_id.to_string()];

        while let Some(current) = stack.pop() {
            if current == from_id {
                return Ok(true);
            }
            if visited.insert(current.clone()) {
                for dependency in deps.iter() {
                    if dependency.from_id == current
                        && dependency.dep_type == DependencyType::Blocks
                    {
                        stack.push(dependency.to_id.clone());
                    }
                }
            }
        }

        Ok(false)
    }

    fn list_dependencies(&self, dep_type: Option<DependencyType>) -> Result<Vec<Dependency>> {
        self.check_error()?;
        let deps = self.dependencies.read().unwrap();
        Ok(deps
            .iter()
            .filter(|dependency| dep_type.is_none() || Some(dependency.dep_type) == dep_type)
            .cloned()
            .collect())
    }

    fn get_subtasks(&self, parent_id: &str) -> Result<Vec<Task>> {
        self.check_error()?;
        let tasks = self.tasks.read().unwrap();
        let deps = self.dependencies.read().unwrap();

        let subtask_ids: Vec<String> = deps
            .iter()
            .filter(|dependency| {
                dependency.to_id == parent_id && dependency.dep_type == DependencyType::ParentChild
            })
            .map(|dependency| dependency.from_id.clone())
            .collect();

        Ok(tasks
            .values()
            .filter(|task| subtask_ids.contains(&task.id))
            .cloned()
            .collect())
    }

    fn get_sibling_notes(
        &self,
        epic_id: &str,
        exclude_task_id: &str,
    ) -> Result<Vec<(String, String, String)>> {
        self.check_error()?;
        let tasks = self.tasks.read().unwrap();
        let deps = self.dependencies.read().unwrap();

        let subtask_ids: Vec<String> = deps
            .iter()
            .filter(|dependency| {
                dependency.to_id == epic_id && dependency.dep_type == DependencyType::ParentChild
            })
            .map(|dependency| dependency.from_id.clone())
            .collect();

        Ok(tasks
            .values()
            .filter(|task| {
                subtask_ids.contains(&task.id)
                    && task.id != exclude_task_id
                    && !task.notes.is_empty()
            })
            .map(|task| (task.id.clone(), task.title.clone(), task.notes.clone()))
            .collect())
    }

    fn get_parent_epic(&self, task_id: &str) -> Result<Option<Task>> {
        self.check_error()?;
        let tasks = self.tasks.read().unwrap();
        let deps = self.dependencies.read().unwrap();

        for dependency in deps.iter() {
            if dependency.from_id == task_id && dependency.dep_type == DependencyType::ParentChild {
                if let Some(parent) = tasks.get(&dependency.to_id) {
                    if parent.task_type == TaskType::Epic {
                        return Ok(Some(parent.clone()));
                    }
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod cas_ec74_store_owned_updated_at_parity {
    use super::*;
    use cas_store::SqliteTaskStore;

    /// cas-ec74: the mock and the real store must agree that `updated_at` is
    /// store-owned.
    ///
    /// `MockTaskStore::update` used to persist `task.updated_at` verbatim while
    /// `SqliteTaskStore::update` re-stamped it from its own clock. That
    /// divergence is why a four-day lifecycle-relay outage (cas-0147) was
    /// invisible to the suite: every test written against the mock observed
    /// caller-supplied semantics that production never provided. This test
    /// runs the SAME assertions against both impls so the divergence cannot
    /// silently return.
    #[test]
    fn mock_and_sqlite_agree_that_updated_at_is_store_owned() {
        let temp = tempfile::TempDir::new().unwrap();
        let sqlite = SqliteTaskStore::open(temp.path()).unwrap();
        sqlite.init().unwrap();
        let mock = MockTaskStore::new();

        let stores: Vec<(&str, &dyn TaskStore)> = vec![("mock", &mock), ("sqlite", &sqlite)];

        for (label, store) in stores {
            let id = store.generate_id().unwrap();
            let mut task = Task::new(id.clone(), format!("parity {label}"));
            store.add(&task).unwrap();

            let sentinel = chrono::Utc::now() - chrono::Duration::days(365);
            task.updated_at = sentinel;
            task.status = TaskStatus::InProgress;

            let returned = store.update(&task).unwrap();
            let persisted = store.get(&id).unwrap().updated_at;

            assert_ne!(
                persisted, sentinel,
                "{label}: updated_at must be store-owned, not caller-supplied"
            );
            assert_eq!(
                persisted, returned,
                "{label}: update() must return exactly the stamp it persisted"
            );
        }
    }
}
