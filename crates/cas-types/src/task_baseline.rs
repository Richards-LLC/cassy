//! The row a [`Task`] was read from, so saving it changes only what its holder
//! changed (cas-d209).

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value};

use crate::{Task, TaskDeliverables, TaskStatus};

/// Filled in by the store when it reads or saves the row, and absent on a task
/// built by hand or decoded from Cloud. A clone keeps its own, so saving one
/// copy never makes another look current.
#[derive(Default)]
pub struct TaskBaseline(Mutex<Option<Baseline>>);

/// The holder's copy, and the row in the store as far as that holder knows it.
/// They differ after a save in which the store also changed the row, for
/// example when leaving a park retires the delivery anchor.
#[derive(Clone)]
struct Baseline {
    held: Arc<Held>,
    /// `None` when it equals `held`, as after a read.
    known: Option<Arc<Map<String, Value>>>,
}

struct Held {
    /// Without notes, and after a read without deliverables.
    task: Task,
    /// The deliverables column as read. A list of every task keeps this text
    /// instead of copying the decoded value, which costs far more.
    deliverables: Option<String>,
}

impl Baseline {
    fn held(&self) -> Map<String, Value> {
        let mut held = fields(&self.held.task);
        if let Some(text) = &self.held.deliverables {
            let deliverables: TaskDeliverables = serde_json::from_str(text).unwrap_or_default();
            held.insert("deliverables".into(), serde_json::to_value(deliverables).expect("deliverables serialize to JSON"));
        }
        held
    }

    fn known(&self) -> Map<String, Value> {
        self.known.as_ref().map_or_else(|| self.held(), |known| known.as_ref().clone())
    }
}

impl TaskBaseline {
    /// Record that the holder read `row`, passed before its notes, which the
    /// store merges by block, and its deliverables, still the stored text.
    pub fn read(&self, row: &Task, deliverables: String) {
        self.set(Baseline {
            held: Arc::new(Held { task: row.clone(), deliverables: Some(deliverables) }),
            known: None,
        });
    }

    /// Record that the holder saved its copy `held` over the row `before`, and
    /// the store now has `after`. What others had changed in `before` stays
    /// unknown to the holder, so changing it later is still a conflict.
    pub fn saved(&self, held: &Task, before: Option<&Task>, after: &Task) {
        let mut known = fields(after);
        known.remove("notes");
        if let (Some(last), Some(before)) = (self.get().filter(|last| last.held.task.id == held.id), before) {
            let (last, mine, before) = (last.known(), fields(held), fields(before));
            keep_unseen(&mut known, &last, &mine, &before);
            if let (Value::Object(known), Value::Object(last), Value::Object(mine), Value::Object(before)) = (
                &mut known["deliverables"], &last["deliverables"], &mine["deliverables"],
                &before["deliverables"],
            ) {
                keep_unseen(known, last, mine, before);
            }
        }
        let mut task = held.clone();
        task.notes = String::new();
        task.baseline = Self::default();
        self.set(Baseline {
            held: Arc::new(Held { task, deliverables: None }),
            known: Some(Arc::new(known)),
        });
    }

    fn set(&self, baseline: Baseline) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(baseline);
    }

    fn get(&self) -> Option<Baseline> {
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
    /// `None` when there is nothing to take. `Err` says which fields stop the
    /// save: both sides changed them, or this copy was never read from the
    /// store, so nothing tells its changes from old values. `current` means the
    /// caller already proved that `stored` is the row it read.
    pub fn rebased_on(&self, stored: &Task, current: bool) -> Result<Option<Task>, String> {
        // The store owns the clock and merges earlier targets itself.
        let mut skip = vec!["id", "scope", "created_at", "updated_at", "deliverables"];
        let Some(read) = self.baseline.get().filter(|read| read.held.task.id == self.id) else {
            if current {
                return Ok(None);
            }
            let (mine, stored) = (fields(self), fields(stored));
            let mut differ = differing(&mine, &stored, &skip);
            if let (Value::Object(mine), Value::Object(stored)) =
                (&mine["deliverables"], &stored["deliverables"])
            {
                differ.extend(differing(mine, stored, &["prior_work_targets"]).iter()
                    .map(|field| format!("deliverables.{field}")));
            }
            return if differ.is_empty() {
                Ok(None)
            } else {
                Err(format!("this copy was not read from the store and differs in {}", differ.join(", ")))
            };
        };
        // The store merges the notes of a copy it handed out.
        skip.push("notes");
        let (mut mine, held, known, stored) =
            (fields(self), read.held(), read.known(), fields(stored));
        let mut conflicts = Vec::new();
        // Work starts for the assignee the caller saw. After a reassignment the
        // two changes would otherwise merge into one worker's lease on
        // another worker's task.
        if self.status == TaskStatus::InProgress && mine["status"] != held["status"]
            && stored.get("assignee") != known.get("assignee")
            && stored.get("assignee") != mine.get("assignee")
        {
            conflicts.push("assignee".to_string());
            skip.push("assignee");
        }
        if mine["status"] != held["status"] && stored["status"] == known["status"] {
            // These describe the status, so they follow whoever changed it.
            skip.extend(["closed_at", "close_reason", "terminal_outcome"]);
        }
        let mut taken = take_untouched(&mut mine, [&held, &known, &stored], &skip, "", &mut conflicts);
        if let (Value::Object(mine), Value::Object(held), Value::Object(known), Value::Object(stored)) = (
            &mut mine["deliverables"], &held["deliverables"], &known["deliverables"],
            &stored["deliverables"],
        ) {
            taken |= take_untouched(
                mine, [held, known, stored], &["prior_work_targets"], "deliverables.", &mut conflicts,
            );
        }
        if !conflicts.is_empty() {
            return Err(format!("{} changed since it was read", conflicts.join(", ")));
        }
        Ok(taken.then(|| {
            serde_json::from_value(Value::Object(mine)).expect("fields of two tasks form a task")
        }))
    }
}

/// Deliverables are always present and complete here. Serializing the task
/// drops them when `TaskDeliverables::is_empty` holds, and that ignores some
/// fields, for example a known no-delivery close intent.
fn fields(task: &Task) -> Map<String, Value> {
    let value = |row: serde_json::Result<Value>| row.expect("a task serializes to JSON");
    let Value::Object(mut fields) = value(serde_json::to_value(task)) else {
        unreachable!("a task serializes to an object")
    };
    fields.insert("deliverables".into(), value(serde_json::to_value(&task.deliverables)));
    fields
}

/// Leave in `known` the last value the holder knew of every field that others
/// had changed `before` its save and that it did not set to the same value.
fn keep_unseen(
    known: &mut Map<String, Value>,
    last: &Map<String, Value>,
    mine: &Map<String, Value>,
    before: &Map<String, Value>,
) {
    for field in differing(before, last, &["deliverables", "notes", "updated_at"]) {
        if mine.get(&field) != before.get(&field) {
            match last.get(&field) {
                Some(value) => known.insert(field, value.clone()),
                None => known.remove(&field),
            };
        }
    }
}

fn differing(a: &Map<String, Value>, b: &Map<String, Value>, skip: &[&str]) -> Vec<String> {
    a.keys()
        .chain(b.keys().filter(|field| !a.contains_key(*field)))
        .filter(|field| !skip.contains(&field.as_str()) && a.get(*field) != b.get(*field))
        .cloned()
        .collect()
}

/// Give `mine` every value that differs in `stored` and that its holder left
/// as it was in `held`. A field the holder changed is a conflict only when
/// `stored` is not the value that holder knows, `known`.
fn take_untouched(
    mine: &mut Map<String, Value>,
    [held, known, stored]: [&Map<String, Value>; 3],
    skip: &[&str],
    prefix: &str,
    conflicts: &mut Vec<String>,
) -> bool {
    let mut taken = false;
    for field in differing(stored, mine, skip) {
        let theirs = stored.get(&field);
        if mine.get(&field) != held.get(&field) {
            if theirs != known.get(&field) {
                conflicts.push(format!("{prefix}{field}"));
            }
            continue;
        }
        taken = true;
        match theirs {
            Some(value) => mine.insert(field, value.clone()),
            None => mine.remove(&field),
        };
    }
    taken
}
