//! Related prior-context recall for task create and start responses.
use super::*;

pub(super) const RELATED_RECALL_LIMIT: usize = 3;
pub(super) const RELATED_RECALL_CHAR_CAP: usize = 1_200;

/// cas-3e41 (GH #993): the recall query for a task: the content terms of its
/// title, labels and description, filtered by a shared stopword
/// floor so filler and harness words cannot carry a match. Labels come first
/// so a domain label such as `qa` is never cut by the term cap.
pub(crate) fn task_recall_query(title: &str, labels: &[String], description: &str) -> String {
    let mut terms: Vec<String> = Vec::new();
    for label in labels {
        let label = label.trim().to_ascii_lowercase();
        if !label.is_empty() && !terms.contains(&label) {
            terms.push(label);
        }
    }
    for term in recall_terms::content_terms(&format!("{title}\n{description}")) {
        if !terms.contains(&term) {
            terms.push(term);
        }
    }
    terms.join(" ")
}

/// Best-effort, response-only recall for write moments that establish work.
/// Uses the same unified BM25 index as `search`; failures deliberately add no
/// noise or friction to task creation/spawning.
impl CasCore {
    pub(crate) fn related_recall(&self, query: &str) -> Option<String> {
        self.related_recall_excluding(query, None)
    }

    /// [`Self::related_recall`] without one id, so a started epic never lists
    /// itself as its own prior context (cas-3e41).
    pub(crate) fn related_recall_excluding(
        &self,
        query: &str,
        exclude_id: Option<&str>,
    ) -> Option<String> {
        self.related_recall_context(query, exclude_id, true)
    }

    /// Durable start instructions retain matching context even if this session
    /// has already seen it. Only the response path claims session markers.
    pub(super) fn related_recall_context(&self, query: &str, exclude_id: Option<&str>, dedupe: bool) -> Option<String> {
        use crate::hybrid_search::{DocType, SearchOptions};

        let query = query.trim();
        if query.is_empty() {
            return None;
        }
        let opts = SearchOptions {
            query: query.chars().take(600).collect(),
            limit: RELATED_RECALL_LIMIT * 3,
            // cas-3e41: standing rules (golden test data, brand voice)
            // are domain context too, not only memories and past epics.
            doc_types: vec![DocType::Entry, DocType::Rule, DocType::Task],
            ..Default::default()
        };
        let search = self.open_search_index().ok()?;
        let store = self.open_store().ok();
        let rules = self.open_rule_store().ok();
        let tasks = self.open_task_store().ok();
        let mut lines = Vec::new();
        let query_terms = recall_terms::content_terms(query);
        let session = self.get_registered_agent_id_read_only().ok().and_then(|id| {
            self.open_agent_store().ok()?.get(&id).ok().map(|agent| agent.cc_session_id.unwrap_or(id))
        }).or_else(|| std::env::var("CAS_SESSION_ID").ok())
            .or_else(|| crate::agent_id::read_session_for_mcp(&self.cas_root).ok()).unwrap_or_default();
        let relevant = |text: &str| {
            let terms = recall_terms::content_terms(text);
            // BM25 ranks even incidental single-word matches. Require two
            // content terms (or the complete query when it has one term).
            query_terms.iter().filter(|term| terms.contains(term)).count() >= query_terms.len().min(2).max(1)
        };
        let relevant_entry = |entry: &cas_types::Entry| {
            !entry.archived
                && relevant(&format!("{} {}", entry.title.as_deref().unwrap_or_default(), entry.content))
        };
        let recall = crate::memory_recall::MemoryRecall::open(&self.cas_root, None)
            .and_then(|view| {
                let accepted = view.accepted(Some(&opts.query), opts.limit, |entry| {
                    exclude_id != Some(entry.id.as_str()) && relevant_entry(entry)
                })?;
                Ok((view, accepted))
            })
            .ok();
        let accepted = recall.as_ref().map(|(_, entries)| entries.as_slice()).unwrap_or_default();
        let accepted_by_id: std::collections::HashMap<_, _> = accepted
            .iter()
            .map(|memory| (memory.entry.id.as_str(), &memory.entry))
            .collect();
        let legacy_entry = |id: &str| {
            let (view, _) = recall.as_ref()?;
            store.as_ref()?.get(id).ok().filter(|entry| !entry.archived && view.legacy_eligible(entry))
        };
        let eligible = |doc_type, id: &str| {
            exclude_id != Some(id)
                && (doc_type != DocType::Entry
                    || (!accepted_by_id.contains_key(id) && legacy_entry(id).is_some()))
        };
        let results = search.search_unified_with_eligibility(&opts, Some(&eligible)).ok()?;
        let mut indexed = results.iter().map(|hit| (hit.doc_type, hit.id.as_str()));
        let mut hits = Vec::with_capacity(accepted.len() + results.len());
        for memory in accepted {
            hits.push((DocType::Entry, memory.entry.id.as_str()));
            hits.extend(indexed.by_ref().take(1));
        }
        hits.extend(indexed);

        for (doc_type, id) in hits {
            if lines.len() == RELATED_RECALL_LIMIT {
                break;
            }
            let line = match doc_type {
                DocType::Entry => accepted_by_id
                    .get(id)
                    .copied()
                    .map(Cow::Borrowed)
                    .or_else(|| legacy_entry(id).map(Cow::Owned))
                    .filter(|entry| relevant_entry(entry))
                    .map(|entry| {
                        let title = entry.title.as_deref().unwrap_or("untitled memory");
                        format!(
                            "- Memory [{}]: {} — {}",
                            entry.id,
                            title,
                            entry.preview(140)
                        )
                    }),
                DocType::Rule => rules.as_ref().and_then(|rules| {
                    rules.get(id).ok().and_then(|rule| {
                        (relevant(&rule.content) && !matches!(
                            rule.status,
                            cas_types::RuleStatus::Stale | cas_types::RuleStatus::Retired
                        ))
                        .then(|| {
                            let first = rule.content.lines().next().unwrap_or_default();
                            format!("- Rule [{}]: {}", rule.id, truncate_str(first, 160))
                        })
                    })
                }),
                DocType::Task => tasks.as_ref().and_then(|tasks| {
                    tasks.get(id).ok().and_then(|task| {
                        (task.task_type == crate::types::TaskType::Epic && relevant(&format!("{} {}", task.title, task.description))).then(|| {
                            let detail = task.description.lines().next().unwrap_or_default();
                            format!(
                                "- Past epic [{}]: {} — {}",
                                task.id,
                                task.title,
                                truncate_str(detail, 140)
                            )
                        })
                    })
                }),
                _ => None,
            };
            if let Some(line) = line
                && lines.iter().map(String::len).sum::<usize>() + line.len()
                    <= RELATED_RECALL_CHAR_CAP
                && (!dedupe || crate::hooks::operation_lessons::claim_session_item(&self.cas_root, &session, id))
            {
                lines.push(line);
            }
        }
        (!lines.is_empty()).then(|| format!("\n\nRelated prior context:\n{}", lines.join("\n")))
    }
}
