use crate::hybrid_search::filter_grammar::parse_filter_query;
use crate::hybrid_search::frontmatter::extract_frontmatter_fields;
use crate::mcp::tools::core::imports::*;
use crate::mcp::tools::service::mutation_receipt;
use chrono::Utc;
use serde::Serialize;

const SEARCH_RECEIPT_BYTES: usize = 1_000;

#[derive(Debug, Serialize)]
struct SearchEnvelopeV1 {
    version: u8,
    schema: &'static str,
    ranking_policy: &'static str,
    query_id: String,
    query_family: String,
    hits: Vec<SearchHitV1>,
}

#[derive(Debug, Serialize)]
struct SearchHitV1 {
    rank: usize,
    id: String,
    document_type: String,
    preview: String,
    provenance: SearchProvenanceV1,
}

#[derive(Debug, Serialize)]
struct SearchProvenanceV1 {
    source: SearchSourceV1,
    scope: String,
    scores: SearchScoresV1,
    rationale: Vec<&'static str>,
    freshness: SearchFreshnessV1,
    conflict: bool,
    signals: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    source_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
struct SearchSourceV1 {
    index: &'static str,
    origin: Option<String>,
}

#[derive(Debug, Serialize)]
struct SearchScoresV1 {
    final_score: f64,
    bm25_score: f64,
    boosted_score: f64,
}

#[derive(Debug, Default, Serialize)]
struct SearchFreshnessV1 {
    created_at: Option<String>,
    updated_at: Option<String>,
    valid_until: Option<String>,
    review_after: Option<String>,
    stale: bool,
}

#[derive(Debug, Default)]
struct HitMetadata {
    origin: Option<String>,
    scope: String,
    freshness: SearchFreshnessV1,
    conflict: bool,
    signals: Vec<String>,
    revision: Option<String>,
    source_ids: Vec<String>,
}

fn query_family(query: &str, document_filter: Option<&str>) -> String {
    let trimmed = query.trim();
    let parsed = crate::hybrid_search::filter_grammar::parse_filter_query(trimmed);
    if document_filter
        .map(|value| value.starts_with("code") || value == "symbol" || value == "file")
        .unwrap_or(false)
    {
        "code".to_string()
    } else if !crate::hybrid_search::extract_id_patterns(&parsed.residual)
        .0
        .is_empty()
    {
        "id_lookup".to_string()
    } else if trimmed.split_whitespace().any(|token| token.contains(':')) {
        "filtered".to_string()
    } else if trimmed.ends_with('?')
        || trimmed
            .split_whitespace()
            .next()
            .map(|word| {
                matches!(
                    word.to_ascii_lowercase().as_str(),
                    "what" | "why" | "when" | "where" | "who" | "how"
                )
            })
            .unwrap_or(false)
    {
        "question".to_string()
    } else {
        "keyword".to_string()
    }
}

impl CasCore {
    // ========================================================================
    // Search Tools (1) - Use doc_type param for filtering
    // ========================================================================

    /// Unified search
    pub async fn cas_search(
        &self,
        Parameters(req): Parameters<SearchRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.cas_search_with_provenance(Parameters(req), None, None, None, None)
            .await
    }

    /// Consolidated-search extension point for opt-in versioned provenance.
    ///
    /// Kept separate from `SearchRequest` so the legacy public request type
    /// and direct `cas_search` clients remain source- and shape-compatible.
    pub(crate) async fn cas_search_with_provenance(
        &self,
        Parameters(req): Parameters<SearchRequest>,
        provenance_version: Option<usize>,
        session_id: Option<String>,
        max_tokens: Option<usize>,
        as_of: Option<chrono::DateTime<Utc>>,
    ) -> Result<CallToolResult, McpError> {
        use crate::types::ScopeFilter;

        if let Some(version) = provenance_version
            && version != 1
        {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!("unsupported provenance_version {version}; expected 1"),
            ));
        }
        let include_provenance = provenance_version.is_some();
        let query_family = query_family(&req.query, req.doc_type.as_deref());

        let doc_types = req
            .doc_type
            .as_ref()
            .and_then(|t| match t.to_lowercase().as_str() {
                "entry" | "entries" | "memory" | "memories" => Some(vec![DocType::Entry]),
                "task" | "tasks" => Some(vec![DocType::Task]),
                "rule" | "rules" => Some(vec![DocType::Rule]),
                "skill" | "skills" => Some(vec![DocType::Skill]),
                "spec" | "specs" | "specification" | "specifications" => Some(vec![DocType::Spec]),
                "artifact" | "artifacts" => Some(vec![DocType::Artifact]),
                "code" | "code_symbol" | "symbol" | "symbols" => Some(vec![DocType::CodeSymbol]),
                "code_file" | "file" | "files" => Some(vec![DocType::CodeFile]),
                _ => None,
            })
            .unwrap_or_default();

        let search = {
            let _phase = mutation_receipt::phase("search_index_open");
            self.open_search_index()?
        };
        let task_store = if doc_types.is_empty() || doc_types.contains(&DocType::Task) {
            let (store, tasks) = {
                let _phase = mutation_receipt::phase("search_task_load");
                let store = self.open_task_store()?;
                let tasks = store.list(None).map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to refresh task search index: {error}")),
                    data: None,
                })?;
                (store, tasks)
            };
            {
                let _phase = mutation_receipt::phase("search_task_refresh");
                search.refresh_tasks(&tasks).map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to refresh task search index: {error}")),
                    data: None,
                })?;
            }
            Some(store)
        } else {
            None
        };

        // Parse scope filter
        let scope_filter: ScopeFilter = match req.scope.to_lowercase().as_str() {
            "global" => ScopeFilter::Global,
            "project" => ScopeFilter::Project,
            _ => ScopeFilter::All,
        };

        // Parse tags filter (comma-separated, case-insensitive matching)
        let tags_filter: Vec<String> = req
            .tags
            .as_ref()
            .map(|t| {
                t.split(',')
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        // Helper to check if item tags match the filter (all filter tags must be present)
        let matches_tags = |item_tags: &[String]| -> bool {
            if tags_filter.is_empty() {
                return true;
            }
            let item_tags_lower: Vec<String> = item_tags.iter().map(|t| t.to_lowercase()).collect();
            tags_filter
                .iter()
                .all(|filter_tag| item_tags_lower.iter().any(|t| t.contains(filter_tag)))
        };

        let recall = crate::memory_recall::MemoryRecall::open(&self.cas_root, as_of)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
        let store = self.open_store().ok();
        let entry_matches = |e: &Entry| {
            (scope_filter == ScopeFilter::All
                || (scope_filter == ScopeFilter::Global && e.scope == Scope::Global)
                || (scope_filter == ScopeFilter::Project && e.scope == Scope::Project))
                && matches_tags(&e.tags)
        };
        let recall_entry = |id: &str| {
            store
                .as_ref()?
                .get(id)
                .ok()
                .filter(|entry| recall.legacy_eligible(entry) && entry_matches(entry))
        };
        let eligible = |doc_type, id: &str| match doc_type {
            DocType::Entry => recall_entry(id).is_some(),
            _ => as_of.is_none(),
        };
        let opts = SearchOptions {
            query: req.query.clone(),
            limit: req.limit.saturating_mul(2),
            doc_types,
            ..Default::default()
        };

        let accepted = if opts.doc_types.is_empty() || opts.doc_types.contains(&DocType::Entry) {
            let parsed = parse_filter_query(&req.query);
            let has_filters = !parsed.filters.is_empty();
            let text =
                (!parsed.residual.is_empty() || !has_filters).then_some(parsed.residual.as_str());
            recall
                .accepted(text, req.limit, |entry| {
                    entry_matches(entry)
                        && (!has_filters
                            || extract_frontmatter_fields(&entry.content)
                                .matches_filters(&parsed.filters))
                })
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
        } else {
            Vec::new()
        };
        let mut results = {
            let _phase = mutation_receipt::phase("search_lookup");
            search
                .search_unified_with_eligibility(&opts, Some(&eligible))
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Search failed: {e}")),
                    data: None,
                })?
        };

        let accepted_by_id = accepted
            .iter()
            .map(|memory| (memory.entry.id.as_str(), memory))
            .collect::<std::collections::HashMap<_, _>>();
        if !accepted.is_empty() {
            // Both indexes use BM25 with independent corpora. Interleave ranks
            // rather than comparing raw scores from their different scales.
            let legacy = std::mem::take(&mut results);
            let mut legacy = legacy
                .into_iter()
                .filter(|result| !accepted_by_id.contains_key(result.id.as_str()));
            for memory in &accepted {
                results.push(crate::hybrid_search::SearchResult {
                    id: memory.entry.id.clone(),
                    doc_type: DocType::Entry,
                    score: memory.score,
                    bm25_score: memory.score,
                    boosted_score: memory.score,
                });
                results.extend(legacy.by_ref().take(1));
            }
            results.extend(legacy);
        }

        if results.is_empty() && !include_provenance {
            return Ok(Self::success("No results found"));
        }

        let rule_store = self.open_rule_store().ok();
        let skill_store = self.open_skill_store().ok();
        let code_store = crate::store::open_code_store(&self.cas_root).ok();

        let mut legacy_text = format!("Search results for \"{}\":\n\n", req.query);
        let mut handles = String::new();
        let mut previews = String::new();
        let mut count = 0;
        let mut provenance_hits = Vec::new();

        // Track seen qualified_names for code symbol deduplication
        let mut seen_qualified_names = std::collections::HashSet::new();

        for result in results.iter() {
            if count >= req.limit {
                break;
            }

            // Get preview and check scope/tags filters
            let (preview, matches_filters, metadata) = match result.doc_type {
                DocType::Entry => {
                    let accepted = accepted_by_id.get(result.id.as_str()).copied();
                    let Some(e) = accepted
                        .map(|memory| memory.entry.clone())
                        .or_else(|| recall_entry(&result.id))
                    else {
                        continue;
                    };
                    let stale = e.review_after.is_some_and(|value| value <= recall.at);
                    let conflict = e.harmful_count > e.helpful_count && e.harmful_count > 0;
                    let mut signals = Vec::new();
                    if stale {
                        signals.push("review_due".to_string());
                    }
                    if conflict {
                        signals.push("negative_feedback_conflict".to_string());
                    }
                    if recall.historical {
                        signals.push("historical".to_string());
                    } else if accepted.is_none()
                        && let Some(store) = &store
                    {
                        let promote_on_access = self.load_config().memory().decay.promote_on_access;
                        let _ = store.record_recall_access(&e.id, promote_on_access);
                    }
                    (
                        format!("[Entry] {}", e.preview(60)),
                        true,
                        HitMetadata {
                            origin: e.source_tool.clone(),
                            scope: e.scope.to_string(),
                            freshness: SearchFreshnessV1 {
                                created_at: e.known_creation().map(|created| created.to_rfc3339()),
                                updated_at: accepted.map(|memory| memory.recorded_at.to_rfc3339()),
                                valid_until: e.valid_until.map(|value| value.to_rfc3339()),
                                review_after: e.review_after.map(|value| value.to_rfc3339()),
                                stale,
                            },
                            conflict,
                            signals,
                            revision: accepted.map(|memory| memory.revision.clone()),
                            source_ids: e
                                .source_ids
                                .iter()
                                .filter(|id| {
                                    id.len() <= 128 && !id.chars().any(char::is_whitespace)
                                })
                                .take(3)
                                .cloned()
                                .collect(),
                        },
                    )
                }
                DocType::Task => {
                    // Tasks are always project-scoped, have labels not tags
                    let scope_ok = scope_filter != ScopeFilter::Global;
                    // Skip tasks if tags filter specified (tasks use labels, not tags)
                    let tags_ok = tags_filter.is_empty();
                    if let Some(ref s) = task_store {
                        if let Ok(t) = s.get(&result.id) {
                            let type_label = if t.task_type == TaskType::Epic {
                                "Epic"
                            } else {
                                "Task"
                            };
                            let conflict = t.status == TaskStatus::Blocked;
                            (
                                format!(
                                    "[{}] P{} {:?} {}",
                                    type_label, t.priority.0, t.status, t.title
                                ),
                                scope_ok && tags_ok,
                                HitMetadata {
                                    origin: None,
                                    scope: t.scope.to_string(),
                                    freshness: SearchFreshnessV1 {
                                        created_at: Some(t.created_at.to_rfc3339()),
                                        updated_at: Some(t.updated_at.to_rfc3339()),
                                        ..Default::default()
                                    },
                                    conflict,
                                    signals: if conflict {
                                        vec!["blocked".to_string()]
                                    } else {
                                        Vec::new()
                                    },
                                    ..Default::default()
                                },
                            )
                        } else {
                            (
                                format!("[Task] {}", result.id),
                                false,
                                HitMetadata {
                                    scope: "project".to_string(),
                                    ..Default::default()
                                },
                            )
                        }
                    } else {
                        (
                            format!("[Task] {}", result.id),
                            false,
                            HitMetadata {
                                scope: "project".to_string(),
                                ..Default::default()
                            },
                        )
                    }
                }
                DocType::Rule => {
                    if let Some(ref s) = rule_store {
                        if let Ok(r) = s.get(&result.id) {
                            let scope_ok = scope_filter == ScopeFilter::All
                                || (scope_filter == ScopeFilter::Global
                                    && r.scope == Scope::Global)
                                || (scope_filter == ScopeFilter::Project
                                    && r.scope == Scope::Project);
                            let tags_ok = matches_tags(&r.tags);
                            let now = Utc::now();
                            let status_stale = matches!(
                                r.status,
                                cas_types::RuleStatus::Stale | cas_types::RuleStatus::Retired
                            );
                            let review_due =
                                r.review_after.map(|value| value <= now).unwrap_or(false);
                            let conflict = r.harmful_count > r.helpful_count && r.harmful_count > 0;
                            let mut signals = Vec::new();
                            if status_stale {
                                signals.push(format!("status_{}", r.status));
                            }
                            if review_due {
                                signals.push("review_due".to_string());
                            }
                            if conflict {
                                signals.push("negative_feedback_conflict".to_string());
                            }
                            (
                                format!("[Rule] {:?} {}", r.status, r.preview(50)),
                                scope_ok && tags_ok,
                                HitMetadata {
                                    origin: if r.source_ids.is_empty() {
                                        None
                                    } else {
                                        Some("derived_memory".to_string())
                                    },
                                    scope: r.scope.to_string(),
                                    freshness: SearchFreshnessV1 {
                                        created_at: Some(r.created.to_rfc3339()),
                                        review_after: r
                                            .review_after
                                            .map(|value| value.to_rfc3339()),
                                        stale: status_stale || review_due,
                                        ..Default::default()
                                    },
                                    conflict,
                                    signals,
                                    ..Default::default()
                                },
                            )
                        } else {
                            (
                                format!("[Rule] {}", result.id),
                                tags_filter.is_empty(),
                                HitMetadata {
                                    scope: "unknown".to_string(),
                                    ..Default::default()
                                },
                            )
                        }
                    } else {
                        (
                            format!("[Rule] {}", result.id),
                            tags_filter.is_empty(),
                            HitMetadata {
                                scope: "unknown".to_string(),
                                ..Default::default()
                            },
                        )
                    }
                }
                DocType::Skill => {
                    if let Some(ref s) = skill_store {
                        if let Ok(skill) = s.get(&result.id) {
                            let scope_ok = scope_filter == ScopeFilter::All
                                || (scope_filter == ScopeFilter::Global
                                    && skill.scope == Scope::Global)
                                || (scope_filter == ScopeFilter::Project
                                    && skill.scope == Scope::Project);
                            let tags_ok = matches_tags(&skill.tags);
                            let disabled = skill.status == cas_types::SkillStatus::Disabled;
                            (
                                format!("[Skill] {:?} {}", skill.status, skill.name),
                                scope_ok && tags_ok,
                                HitMetadata {
                                    origin: None,
                                    scope: skill.scope.to_string(),
                                    freshness: SearchFreshnessV1 {
                                        created_at: Some(skill.created_at.to_rfc3339()),
                                        updated_at: Some(skill.updated_at.to_rfc3339()),
                                        stale: disabled,
                                        ..Default::default()
                                    },
                                    conflict: false,
                                    signals: if disabled {
                                        vec!["disabled".to_string()]
                                    } else {
                                        Vec::new()
                                    },
                                    ..Default::default()
                                },
                            )
                        } else {
                            (
                                format!("[Skill] {}", result.id),
                                tags_filter.is_empty(),
                                HitMetadata {
                                    scope: "unknown".to_string(),
                                    ..Default::default()
                                },
                            )
                        }
                    } else {
                        (
                            format!("[Skill] {}", result.id),
                            tags_filter.is_empty(),
                            HitMetadata {
                                scope: "unknown".to_string(),
                                ..Default::default()
                            },
                        )
                    }
                }
                DocType::CodeSymbol => {
                    // Code symbols are project-scoped, no tags
                    let scope_ok = scope_filter != ScopeFilter::Global;
                    let tags_ok = tags_filter.is_empty();
                    if let Some(ref code_store) = code_store {
                        if let Ok(sym) = code_store.get_symbol(&result.id) {
                            // Deduplicate by qualified_name (same symbol indexed from different paths)
                            if !seen_qualified_names.insert(sym.qualified_name.clone()) {
                                continue; // Skip duplicate
                            }
                            (
                                format!(
                                    "[Code] {:?} {} in {}",
                                    sym.kind, sym.qualified_name, sym.file_path
                                ),
                                scope_ok && tags_ok,
                                HitMetadata {
                                    origin: Some("code_index".to_string()),
                                    scope: "project".to_string(),
                                    ..Default::default()
                                },
                            )
                        } else {
                            (
                                format!("[Code] {}", result.id),
                                scope_ok && tags_ok,
                                HitMetadata {
                                    origin: Some("code_index".to_string()),
                                    scope: "project".to_string(),
                                    ..Default::default()
                                },
                            )
                        }
                    } else {
                        (
                            format!("[Code] {}", result.id),
                            scope_ok && tags_ok,
                            HitMetadata {
                                origin: Some("code_index".to_string()),
                                scope: "project".to_string(),
                                ..Default::default()
                            },
                        )
                    }
                }
                DocType::CodeFile => {
                    // Code files are project-scoped, no tags
                    let scope_ok = scope_filter != ScopeFilter::Global;
                    let tags_ok = tags_filter.is_empty();
                    (
                        format!("[File] {}", result.id),
                        scope_ok && tags_ok,
                        HitMetadata {
                            origin: Some("code_index".to_string()),
                            scope: "project".to_string(),
                            ..Default::default()
                        },
                    )
                }
                DocType::Spec => {
                    // Specs are project-scoped
                    let scope_ok = scope_filter != ScopeFilter::Global;
                    let tags_ok = tags_filter.is_empty();
                    (
                        format!("[Spec] {}", result.id),
                        scope_ok && tags_ok,
                        HitMetadata {
                            scope: "project".to_string(),
                            ..Default::default()
                        },
                    )
                }
                DocType::Artifact => {
                    let scope_ok = scope_filter != ScopeFilter::Global;
                    let tags_ok = tags_filter.is_empty();
                    let preview = cas_core::search::parse_artifact_document_id(&result.id)
                        .map(|(task_id, path)| format!("[Artifact] Task {task_id}: {path}"))
                        .unwrap_or_else(|| format!("[Artifact] {}", result.id));
                    (
                        preview,
                        scope_ok && tags_ok,
                        HitMetadata {
                            origin: Some("factory_artifact".to_string()),
                            scope: "project".to_string(),
                            ..Default::default()
                        },
                    )
                }
                DocType::KnowledgePage => (
                    format!("[Knowledge] {}", result.id),
                    scope_filter != ScopeFilter::Global && tags_filter.is_empty(),
                    HitMetadata {
                        origin: Some("knowledge_index".to_string()),
                        scope: "project".to_string(),
                        ..Default::default()
                    },
                ),
                DocType::HistoryCommit | DocType::HistoryDoc => (
                    format!("[History] {}", result.id),
                    scope_filter != ScopeFilter::Global && tags_filter.is_empty(),
                    HitMetadata {
                        origin: Some("history_index".to_string()),
                        scope: "project".to_string(),
                        ..Default::default()
                    },
                ),
            };

            if matches_filters {
                count += 1;
                if include_provenance {
                    provenance_hits.push(SearchHitV1 {
                        rank: count - 1,
                        id: result.id.clone(),
                        document_type: result.doc_type.as_str().to_string(),
                        preview,
                        provenance: SearchProvenanceV1 {
                            source: SearchSourceV1 {
                                index: if metadata.revision.is_some() {
                                    "sqlite_memory_recall"
                                } else {
                                    "tantivy_unified_v1"
                                },
                                origin: metadata.origin,
                            },
                            scope: metadata.scope,
                            scores: SearchScoresV1 {
                                final_score: result.score,
                                bm25_score: result.bm25_score,
                                boosted_score: result.boosted_score,
                            },
                            rationale: vec![
                                "current_default_ranking",
                                "bm25_component",
                                "provenance_observational_only",
                            ],
                            freshness: metadata.freshness,
                            conflict: metadata.conflict,
                            signals: metadata.signals,
                            revision: metadata.revision,
                            source_ids: metadata.source_ids,
                        },
                    });
                } else {
                    if legacy_text.len() <= SEARCH_RECEIPT_BYTES {
                        legacy_text.push_str(&format!(
                            "{}. {} (score: {:.2})\n   ID: {}\n\n",
                            count, preview, result.score, result.id
                        ));
                    }
                    handles.push_str(&format!(
                        "{}. ID: {} [{}] (score: {:.2})\n",
                        count, result.id, result.doc_type.as_str(), result.score
                    ));
                    previews.push_str(&format!("{count}. {preview}\n"));
                }
            }
        }

        if count == 0 && !include_provenance {
            return Ok(Self::success("No results found"));
        }

        if include_provenance {
            use cas_store::{
                DEFAULT_RETRIEVAL_POLICY, RetrievalHitIdentity, RetrievalStore,
                SqliteRetrievalStore,
            };

            let query_id = format!("qry-{}", uuid::Uuid::new_v4().simple());
            let feedback_session_id = session_id.or_else(|| std::env::var("CAS_SESSION_ID").ok());
            let identities = provenance_hits
                .iter()
                .map(|hit| RetrievalHitIdentity {
                    result_id: hit.id.clone(),
                    document_type: hit.document_type.clone(),
                    rank: hit.rank,
                })
                .collect::<Vec<_>>();
            let retrieval_store = SqliteRetrievalStore::open(&self.cas_root).map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("failed to open retrieval feedback store: {error}"),
                )
            })?;
            retrieval_store
                .record_query(
                    &query_id,
                    &req.query,
                    &query_family,
                    DEFAULT_RETRIEVAL_POLICY,
                    feedback_session_id.as_deref(),
                    &identities,
                )
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("failed to persist retrieval identity: {error}"),
                    )
                })?;
            let envelope = SearchEnvelopeV1 {
                version: 1,
                schema: "cas.retrieval.provenance.v1",
                ranking_policy: DEFAULT_RETRIEVAL_POLICY,
                query_id,
                query_family,
                hits: provenance_hits,
            };
            return Ok(Self::success(serde_json::to_string(&envelope).map_err(
                |error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()),
            )?));
        }

        let total = format!("Found {count} results");
        // Keep the versionless format when all results already fit.
        let text = if legacy_text.len() + total.len() <= SEARCH_RECEIPT_BYTES {
            legacy_text.push_str(&total);
            legacy_text
        } else {
            format!("{total}\n\n{handles}\n{previews}")
        };
        Ok(Self::bounded_search_context(Self::success(text), max_tokens))
    }

    /// Text reads carry the expansion handle before the preview. Structured
    /// provenance opts in to its full schema at the search entry point.
    pub(crate) fn bounded_search_context(
        mut result: CallToolResult,
        max_tokens: Option<usize>,
    ) -> CallToolResult {
        if result.is_error == Some(true) {
            return result;
        }
        let budget = max_tokens.map_or(SEARCH_RECEIPT_BYTES, |tokens| {
            tokens.max(64).saturating_mul(4)
        });
        for content in &mut result.content {
            if let rmcp::model::ContentBlock::Text(text) = content
                && text.text.len() > budget
            {
                let hint = format!(
                    "Repeat this request with max_tokens={} for full text.\n\n",
                    text.text.len().div_ceil(4)
                );
                let mut end = budget - hint.len() - '…'.len_utf8();
                while !text.text.is_char_boundary(end) {
                    end -= 1;
                }
                text.text.truncate(end);
                text.text.insert_str(0, &hint);
                text.text.push('…');
            }
        }
        result
    }
}
