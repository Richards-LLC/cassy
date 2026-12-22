//! The row a [`Task`] was read from, so saving it changes only what its holder
//! changed (cas-d209).

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value};

use crate::Task;

/// Filled in by the store when it reads or saves the row, and absent on a task
/// built by hand or decoded from Cloud. A clone keeps its own, so saving one
/// copy never makes another look current.
#[derive(Default)]
pub struct TaskBaseline(Mutex<Option<Arc<Task>>>);

impl TaskBaseline {
    /// Record `row` as what this copy's holder last read or saved. Notes are
    /// left out: the store merges those by block.
    pub fn remember(&self, row: &Task) {
        let mut row = row.clone();
        row.notes = String::new();
        row.baseline = Self::default();
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(row));
    }

    fn get(&self) -> Option<Arc<Task>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Clone for TaskBaseline {
    fn clone(&self) -> Self {
        Self(Mutex::new(self.get()))
    }
}

impl fmt::Debug for TaskBaseline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TaskBaseline")
    }
}

impl Task {
    /// This task with every field its holder left alone taken from `stored`.
    /// `None` when there is nothing to take. `Err` names the fields both sides
    /// changed to different values.
    pub fn rebased_on(&self, stored: &Task) -> Result<Option<Task>, Vec<String>> {
        let Some(read) = self.baseline.get().filter(|read| read.id == self.id) else {
            return Ok(None);
        };
        let (mut mine, read, stored) = (fields(self), fields(&read), fields(stored));
        // The store owns the clock and merges notes and earlier targets itself.
        let mut skip = vec!["id", "scope", "created_at", "updated_at", "notes", "deliverables"];
        if mine["status"] != read["status"] && stored["status"] == read["status"] {
            // These describe the status, so they follow whoever changed it.
            skip.extend(["closed_at", "close_reason", "terminal_outcome"]);
        }
        let mut conflicts = Vec::new();
        let mut taken = take_untouched(&mut mine, &read, &stored, &skip, "", &mut conflicts);
        if let (Value::Object(mine), Value::Object(read), Value::Object(stored)) =
            (&mut mine["deliverables"], &read["deliverables"], &stored["deliverables"])
        {
            taken |= take_untouched(
                mine, read, stored, &["prior_work_targets"], "deliverables.", &mut conflicts,
            );
        }
        if !conflicts.is_empty() {
            return Err(conflicts);
        }
        Ok(taken.then(|| {
            serde_json::from_value(Value::Object(mine)).expect("fields of two tasks form a task")
        }))
    }
}

/// Deliverables are always present and complete here. Serializing the task
/// drops them when `TaskDeliverables::is_empty` holds, and that ignores some
/// fields, for example a saved no-delivery close intent.
fn fields(task: &Task) -> Map<String, Value> {
    let value = |row: serde_json::Result<Value>| row.expect("a task serializes to JSON");
    let Value::Object(mut fields) = value(serde_json::to_value(task)) else {
        unreachable!("a task serializes to an object")
    };
    fields.insert("deliverables".into(), value(serde_json::to_value(&task.deliverables)));
    fields
}

fn take_untouched(
    mine: &mut Map<String, Value>,
    read: &Map<String, Value>,
    stored: &Map<String, Value>,
    skip: &[&str],
    prefix: &str,
    conflicts: &mut Vec<String>,
) -> bool {
    let mut taken = false;
    let changed_elsewhere: Vec<&String> = stored
        .keys()
        .chain(read.keys().filter(|field| !stored.contains_key(*field)))
        .filter(|field| !skip.contains(&field.as_str()) && stored.get(*field) != read.get(*field))
        .collect();
    for field in changed_elsewhere {
        if mine.get(field) == stored.get(field) {
            continue;
        }
        if mine.get(field) != read.get(field) {
            conflicts.push(format!("{prefix}{field}"));
            continue;
        }
        taken = true;
        match stored.get(field) {
            Some(value) => mine.insert(field.clone(), value.clone()),
            None => mine.remove(field),
        };
    }
    taken
}
