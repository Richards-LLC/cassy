use crate::cloud::CloudConfig;
use crate::mcp::tools::core::imports::*;
use crate::mcp::tools::types::{
    BlockReason, DimensionBreakdown, MemoryMergeReceipt, MemoryRememberResponse, RecommendedAction,
};

use cas_core::memory::handoff;
use cas_core::memory::{
    CandidateFacets, NewMemoryFacets, OverlapDecision, OverlapMatch, OverlapRecommendation,
    check_overlap, extract_facets_from_body,
};
use cas_store::Store;
use cas_types::Entry;
#[cfg(test)]
use chrono::Timelike;
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Utc};
use regex::Regex;

/// Record a memory access and optionally restore a cold/archive entry to the
/// active working tier. Returns whether tier promotion occurred.
pub(super) fn record_memory_access(entry: &mut Entry, promote_on_access: bool) -> bool {
    let should_promote = promote_on_access
        && matches!(
            entry.memory_tier,
            cas_types::MemoryTier::Cold | cas_types::MemoryTier::Archive
        );
    entry.reinforce();
    if should_promote {
        entry.promote_tier();
    }
    should_promote
}

fn validate_stakeholder_constraint(entry: &Entry) -> Result<(), McpError> {
    let tags: Vec<_> = entry
        .tags
        .iter()
        .map(|tag| tag.trim().to_ascii_lowercase())
        .collect();
    let attributed = tags.iter().any(|tag| tag.starts_with("stakeholder:"));
    let constraint = tags.iter().any(|tag| tag == "constraint");
    let explicit_constraint = tags
        .iter()
        .any(|tag| tag.starts_with("stakeholder-constraint:"));
    if (attributed && constraint || explicit_constraint)
        && !entry.is_superseded()
        && !entry.valid_until.is_some_and(|until| until > Utc::now())
    {
        return Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(
                "Stakeholder constraint memories require an explicit future valid_until (RFC3339); superseded constraints remain historical",
            ),
            data: None,
        });
    }
    Ok(())
}

/// Best-effort extraction of an English `until <date>` deadline from memory
/// prose. Explicit `valid_until` input always wins; this only gives otherwise
/// prose-only expiry a machine-readable representation.
fn derive_valid_until(content: &str) -> Option<DateTime<Utc>> {
    let deadline = Regex::new(
        r"(?ix)\buntil\s+(?P<deadline>(?:\d{4}-\d{1,2}-\d{1,2}|(?:jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|jun(?:e)?|jul(?:y)?|aug(?:ust)?|sep(?:t(?:ember)?)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)\s+\d{1,2})(?:,?\s+\d{4})?(?:\s+(?:at\s+)?\d{1,2}(?::\d{2})?(?:\s*(?:a\.?m\.?|p\.?m\.?))?)?)",
    )
    .ok()?
    .captures(content)?
    .name("deadline")?
    .as_str()
    .trim()
    .to_string();

    let normalized = deadline
        .replace(',', "")
        .replace(" at ", " ")
        .replace("a.m.", "AM")
        .replace("p.m.", "PM")
        .replace("a.m", "AM")
        .replace("p.m", "PM");
    let has_year = normalized
        .split_whitespace()
        .any(|part| part.len() == 4 && part.as_bytes().iter().all(u8::is_ascii_digit));
    let with_year = if has_year {
        normalized
    } else if normalized.contains('-') {
        // ISO dates carry their year by definition; this is defensive for a
        // malformed partial match rather than a supported no-year ISO form.
        normalized
    } else {
        let mut parts = normalized.split_whitespace();
        let month = parts.next()?;
        let day = parts.next()?;
        let remainder = parts.collect::<Vec<_>>().join(" ");
        format!("{month} {day} {} {remainder}", Utc::now().year())
            .trim()
            .to_string()
    };

    for format in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%d %H",
        "%b %e %Y %H:%M",
        "%B %e %Y %H:%M",
        "%b %e %Y %H",
        "%B %e %Y %H",
        "%b %e %Y %I:%M %p",
        "%B %e %Y %I:%M %p",
    ] {
        if let Ok(value) = NaiveDateTime::parse_from_str(&with_year, format) {
            return Some(DateTime::from_naive_utc_and_offset(value, Utc));
        }
    }

    for format in ["%Y-%m-%d", "%b %e %Y", "%B %e %Y"] {
        if let Ok(date) = NaiveDate::parse_from_str(&with_year, format) {
            // A date-only deadline stays active through that calendar day.
            return date
                .and_hms_opt(23, 59, 59)
                .map(|value| DateTime::from_naive_utc_and_offset(value, Utc));
        }
    }
    None
}

impl From<&OverlapMatch> for DimensionBreakdown {
    fn from(m: &OverlapMatch) -> Self {
        DimensionBreakdown {
            problem_statement: m.scores.problem_statement,
            root_cause: m.scores.root_cause,
            solution_approach: m.scores.solution_approach,
            referenced_files: m.scores.referenced_files,
            tags: m.scores.tags,
            penalty: m.scores.penalty,
            net: m.scores.net(),
        }
    }
}

impl From<OverlapRecommendation> for RecommendedAction {
    fn from(r: OverlapRecommendation) -> Self {
        match r {
            OverlapRecommendation::UpdateExisting => RecommendedAction::UpdateExisting,
            OverlapRecommendation::SurfaceForUserDecision => {
                RecommendedAction::SurfaceForUserDecision
            }
        }
    }
}

/// Build a [`CallToolResult`] that carries a [`MemoryRememberResponse`] as
/// `structured_content` plus a human-readable text block. When
/// `is_error=true`, `CallToolResult::is_error` is set so agents parsing the
/// response know the tool call did not create a memory.
pub(crate) fn build_remember_result(
    response: &MemoryRememberResponse,
    text: String,
    is_error: bool,
) -> CallToolResult {
    let value = serde_json::to_value(response).unwrap_or(serde_json::Value::Null);
    let mut result = if is_error {
        CallToolResult::error(vec![ContentBlock::text(text)])
    } else {
        CallToolResult::success(vec![ContentBlock::text(text)])
    };
    result.structured_content = Some(value);
    result
}

/// Outcome of [`CasCore::run_overlap_check`] translated into the three
/// actions cas_remember needs to take. `None` means "no candidates /
/// nothing to do", equivalent to `LowOverlap`.
enum OverlapOutcome {
    Block {
        best: OverlapMatch,
        all_high_scoring: Vec<OverlapMatch>,
        recommendation: OverlapRecommendation,
    },
    CrossRef {
        links: Vec<OverlapMatch>,
        refresh: bool,
    },
}

/// Minimal frontmatter view used by the overlap check — mirrors the 4
/// fields that influence scoring (module, track, root_cause) plus the
/// legacy `name`/`description` if the caller embedded them.
#[derive(Default, serde::Deserialize)]
struct OverlapFrontmatter {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    module: Option<String>,
    #[serde(default)]
    track: Option<String>,
    #[serde(default)]
    root_cause: Option<String>,
}

fn parse_overlap_frontmatter(body: &str) -> OverlapFrontmatter {
    let trimmed = body.trim_start();
    if !trimmed.starts_with("---") {
        return OverlapFrontmatter::default();
    }
    let parts: Vec<&str> = trimmed.splitn(3, "---").collect();
    if parts.len() < 3 {
        return OverlapFrontmatter::default();
    }
    serde_yaml::from_str::<OverlapFrontmatter>(parts[1].trim()).unwrap_or_default()
}

/// Build [`NewMemoryFacets`] for the memory about to be stored. The title
/// override wins over frontmatter `name`; tags come from the request
/// (request tags are authoritative). Cross-reference tags from a previous
/// remember loop are filtered out so they don't inflate overlap scores.
fn build_new_facets(
    body: &str,
    req_title: Option<&str>,
    req_tags: &[String],
) -> (NewMemoryFacets, OverlapFrontmatter) {
    let fm = parse_overlap_frontmatter(body);
    let (body_tokens, file_refs) = extract_facets_from_body(body);
    let title = req_title
        .map(|s| s.to_string())
        .or_else(|| fm.name.clone())
        .unwrap_or_default()
        .to_lowercase();
    let description = fm.description.clone().unwrap_or_default().to_lowercase();
    let tags: std::collections::HashSet<String> = req_tags
        .iter()
        .filter(|t| !t.starts_with("related:"))
        .map(|t| t.to_lowercase())
        .collect();
    (
        NewMemoryFacets {
            title,
            description,
            module: fm.module.clone(),
            track: fm.track.clone(),
            root_cause: fm.root_cause.clone(),
            tags,
            file_refs,
            body_tokens,
        },
        fm,
    )
}

/// Build [`CandidateFacets`] for an existing entry. Structured fields come
/// from frontmatter if the entry's body carries it; tags come from
/// `entry.tags` (already split). `related_count` counts existing
/// `related:*` tags for the cap check.
/// Build a short BM25 query string from the new memory's facets. Prefers
/// reference symbols (most discriminating), then title tokens. Keeps the
/// query small so search stays fast — overlap budget is <500ms.
fn build_overlap_query(new: &NewMemoryFacets) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for r in new.file_refs.iter().take(5) {
        parts.push(r);
    }
    for t in new.title.split_whitespace().take(5) {
        if t.len() >= 3 {
            parts.push(t);
        }
    }
    parts.join(" ")
}

fn build_candidate_facets(entry: &Entry) -> CandidateFacets {
    let fm = parse_overlap_frontmatter(&entry.content);
    let (body_tokens, file_refs) = extract_facets_from_body(&entry.content);
    let tags: std::collections::HashSet<String> = entry
        .tags
        .iter()
        .filter(|t| !t.starts_with("related:"))
        .map(|t| t.to_lowercase())
        .collect();
    let related_count = entry
        .tags
        .iter()
        .filter(|t| t.starts_with("related:"))
        .count();
    let title = entry
        .title
        .clone()
        .or(fm.name)
        .unwrap_or_default()
        .to_lowercase();
    CandidateFacets {
        slug: entry.id.clone(),
        title,
        description: fm.description.unwrap_or_default().to_lowercase(),
        module: fm.module,
        track: fm.track,
        root_cause: fm.root_cause,
        tags,
        file_refs,
        body_tokens,
        related_count,
    }
}

/// Unknown chronology stays last in either direction; a sentinel is not a date.
fn compare_memory_dates(
    a: Option<chrono::DateTime<chrono::Utc>>,
    b: Option<chrono::DateTime<chrono::Utc>>,
    order: cas_types::SortOrder,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Some(a), Some(b)) => match order {
            cas_types::SortOrder::Asc => a.cmp(&b),
            cas_types::SortOrder::Desc => b.cmp(&a),
        },
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

impl CasCore {
    /// ID-targeted memory operations address both active and archived entries.
    /// Only a missing active entry warrants an archive lookup; preserve real
    /// storage errors instead of disguising them as a missing ID.
    pub(crate) fn resolve_memory_entry(store: &dyn Store, id: &str) -> Result<Entry, McpError> {
        use cas_store::StoreError;

        let result = match store.get(id) {
            Err(StoreError::EntryNotFound(_)) => store.get_archived(id),
            result => result,
        };
        result.map_err(|error| McpError {
            code: if matches!(&error, StoreError::EntryNotFound(_)) {
                ErrorCode::INVALID_PARAMS
            } else {
                ErrorCode::INTERNAL_ERROR
            },
            message: Cow::from(format!("Failed to resolve memory {id}: {error}")),
            data: None,
        })
    }

    /// Run the pre-insert overlap check for a new memory. Returns
    /// `Some(OverlapOutcome)` when the decision requires action, or `None`
    /// when no candidates were found / the decision was LowOverlap.
    ///
    /// Errors are reported through `Result` but callers treat them as
    /// best-effort — overlap detection must never fail a legitimate write.
    fn run_overlap_check(
        &self,
        store: &dyn Store,
        scope: Scope,
        content: &str,
        title: Option<&str>,
        tags: &[String],
    ) -> Result<Option<OverlapOutcome>, String> {
        let (new_facets, _fm) = build_new_facets(content, title, tags);

        // Fetch candidates via BM25 over the project's current memory set.
        // The same-module preference from R13 is applied at scoring time
        // via `build_candidate_facets` / `score_candidate` (mismatched
        // modules incur a -1 penalty that pushes them down). The MCP
        // server's cached search index only implements `search_for_dedup`
        // today; when a cas-cli-backed SearchIndex with
        // `search_candidates_by_module` is plumbed through, the hard
        // module filter can live here instead.
        use cas_core::SearchIndexTrait;
        let search = self
            .open_search_index()
            .map_err(|e| format!("open_search_index: {e:?}"))?;
        let query = build_overlap_query(&new_facets);
        let mut scoped_entries = store.list().map_err(|e| format!("store.list: {e}"))?;
        scoped_entries.retain(|entry| entry.scope == scope);
        let hits = search
            .search_for_dedup(&query, 5, &scoped_entries)
            .map_err(|e| format!("search_for_dedup: {e}"))?;
        let candidates: Vec<Entry> = hits
            .into_iter()
            .filter_map(|h| store.get(&h.id).ok())
            .filter(|entry| entry.scope == scope)
            .collect();

        if candidates.is_empty() {
            return Ok(None);
        }

        let cand_facets: Vec<CandidateFacets> =
            candidates.iter().map(build_candidate_facets).collect();

        // Interactive mode flag: MCP callers are agents (non-interactive)
        // unless a future request opts in. Headless default per R7.
        let interactive = false;

        match check_overlap(&new_facets, &cand_facets, interactive) {
            OverlapDecision::LowOverlap => Ok(None),
            OverlapDecision::ModerateOverlap {
                links,
                refresh_recommended,
            } => Ok(Some(OverlapOutcome::CrossRef {
                links,
                refresh: refresh_recommended,
            })),
            OverlapDecision::HighOverlap {
                best,
                all_high_scoring,
                recommendation,
            } => Ok(Some(OverlapOutcome::Block {
                best,
                all_high_scoring,
                recommendation,
            })),
        }
    }

    /// Create a new Cassy service with daemon support
    pub fn with_daemon(
        cas_root: std::path::PathBuf,
        activity: Option<std::sync::Arc<ActivityTracker>>,
        daemon: Option<std::sync::Arc<EmbeddedDaemon>>,
    ) -> Self {
        Self {
            cas_root,
            activity,
            daemon,
            agent_id: std::sync::OnceLock::new(),
            agent_identity_source: std::sync::OnceLock::new(),
            cli_harness: None,
            worker_mcp_activity: Default::default(),
            peer: std::sync::Arc::new(std::sync::RwLock::new(None)),
            cached_store: std::sync::OnceLock::new(),
            cached_rule_store: std::sync::OnceLock::new(),
            cached_task_store: std::sync::OnceLock::new(),
            cached_skill_store: std::sync::OnceLock::new(),
            cached_entity_store: std::sync::OnceLock::new(),
            cached_agent_store: std::sync::OnceLock::new(),
            cached_verification_store: std::sync::OnceLock::new(),
            cached_worktree_store: std::sync::OnceLock::new(),
            cached_knowledge_store: std::sync::OnceLock::new(),
            cached_search_index: std::sync::OnceLock::new(),
            cached_config: std::sync::OnceLock::new(),
        }
    }

    /// Get the project store path
    pub fn project_path(&self) -> &std::path::Path {
        &self.cas_root
    }

    /// Pre-set the agent ID (for testing where no daemon is running)
    ///
    /// In production, the agent_id is discovered lazily via daemon socket query.
    /// In tests, there's no daemon, so we pre-set the agent_id directly.
    pub fn set_agent_id_for_testing(&self, agent_id: String) {
        self.bind_agent_identity(
            agent_id,
            crate::mcp::server::AgentIdentitySource::ServerInternal,
        )
        .expect("test identity must bind exactly once");
    }

    // ========================================================================
    // Workflow Guidance (injected on task start/claim)
    // ========================================================================

    /// Generate workflow guidance to show when starting or claiming a task
    pub(super) fn workflow_guidance(&self) -> String {
        format!(
            "\n\n📋 Workflow Guidance:\n\
         • Search: `{tool_prefix}search` for exploratory queries, `grep`/`rg` through Bash for exact patterns\n\
         • Progress: `{tool_prefix}task action=notes` to track discoveries\n\
         • Learnings: `{tool_prefix}memory action=remember` for reusable knowledge",
            tool_prefix = self.guidance_prefix()
        )
    }

    // ========================================================================
    // Memory Tools (12)
    // ========================================================================

    /// Store a new memory
    // gate-audit[bypass]: selector Non-factory personal-memory data quality, excluded by supervisor decision 564718; does not guard factory work.
    pub async fn cas_remember(
        &self,
        Parameters(req): Parameters<RememberRequest>,
    ) -> Result<CallToolResult, McpError> {
        let scope: Scope = req.scope.parse().map_err(|_| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from("scope must be 'global' or 'project' for remember"),
            data: None,
        })?;

        // Interactive is deliberately the default. Autofix changes existing
        // durable state, so it must be explicitly requested.
        match req.mode.as_deref() {
            None | Some("interactive") | Some("autofix") => {}
            Some(other) => {
                return Err(McpError {
                    code: ErrorCode::INVALID_REQUEST,
                    message: Cow::from(format!(
                        "unknown mode '{other}'. Valid modes: 'interactive' (default) or 'autofix'."
                    )),
                    data: None,
                });
            }
        }

        if let Some(found) =
            crate::memory_secrets::find(req.title.as_deref(), Some(req.content.as_str()))
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(crate::memory_secrets::refusal(&found, "stored")),
                data: None,
            });
        }

        let store = self.open_store()?;

        let expected_updated_at = req
            .expected_updated_at
            .as_deref()
            .map(|value| {
                chrono::DateTime::parse_from_rfc3339(value)
                    .map(|timestamp| timestamp.with_timezone(&chrono::Utc))
                    .map_err(|_| McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from("expected_updated_at must be an RFC3339 timestamp"),
                        data: None,
                    })
            })
            .transpose()?;

        // `entry_type=handoff` (GH #992, cas-0339) stores a session handoff: a
        // context memory tagged `handoff` and `role:<role>`. Handoffs are never
        // merged into or blocked by an existing memory; saving one supersedes
        // the previous current handoff for its role instead (below).
        // An unknown type is rejected, never silently stored as a learning.
        let requested_type = req.entry_type.trim();
        let handoff_kind = requested_type.eq_ignore_ascii_case("handoff");
        let entry_type: EntryType = if handoff_kind {
            EntryType::Context
        } else {
            requested_type.parse().map_err(|_| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "unknown entry_type '{requested_type}'. Valid: {}. Nothing was stored.",
                    cas_mcp::actions::MEMORY_ENTRY_TYPES.join(", ")
                )),
                data: None,
            })?
        };
        let id = store.generate_id().map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to generate ID: {e}")),
            data: None,
        })?;

        let mut tags: Vec<String> = req
            .tags
            .map(|t| {
                t.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let handoff_role = (handoff_kind
            || tags
                .iter()
                .any(|tag| tag.trim().eq_ignore_ascii_case(handoff::HANDOFF_TAG)))
        .then(|| {
            let session_role = std::env::var("CAS_AGENT_ROLE").ok();
            handoff::tag_new_handoff(&mut tags, session_role.as_deref())
        });

        // Auto-detect branch for worktree scoping
        let branch = self.current_worktree_branch();

        // Parse temporal validity timestamps
        let valid_from = req.valid_from.and_then(|s| {
            chrono::DateTime::parse_from_rfc3339(&s)
                .map(|dt| dt.with_timezone(&chrono::Utc))
                .ok()
        });
        let explicit_valid_until = req.valid_until.and_then(|s| {
            chrono::DateTime::parse_from_rfc3339(&s)
                .map(|dt| dt.with_timezone(&chrono::Utc))
                .ok()
        });
        validate_stakeholder_constraint(&Entry {
            tags: tags.clone(),
            content: req.content.clone(),
            valid_until: explicit_valid_until,
            ..Default::default()
        })?;
        let valid_until = explicit_valid_until.or_else(|| derive_valid_until(&req.content));

        // ====================================================================
        // Pre-insert overlap detection (cas-4721)
        //
        // Runs by default on every remember call. `bypass_overlap=true` skips
        // it for bulk imports and tests. The check has three outcomes:
        //   - HighOverlap  → block the insert, return an error pointing at
        //                    the existing memory (caller updates in place).
        //   - ModerateOverlap → proceed, but bidirectionally add `related:*`
        //                    tags between the new memory and its matches.
        //   - LowOverlap   → proceed normally.
        // ====================================================================
        let bypass = req.bypass_overlap.unwrap_or(false) || handoff_role.is_some();
        let mut refresh_recommended = false;
        let mut linked_slugs: Vec<String> = Vec::new();
        if !bypass {
            match self.run_overlap_check(
                store.as_ref(),
                scope,
                &req.content,
                req.title.as_deref(),
                &tags,
            ) {
                Ok(Some(OverlapOutcome::Block {
                    best,
                    all_high_scoring,
                    recommendation,
                })) => {
                    if req.mode.as_deref() == Some("autofix") {
                        let mut existing = store.get(&best.slug).map_err(|e| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!("Failed to load overlap target: {e}")),
                            data: None,
                        })?;
                        let actual_updated_at =
                            store.recent_timestamp(&existing).map_err(|e| McpError {
                                code: ErrorCode::INTERNAL_ERROR,
                                message: Cow::from(format!(
                                    "Failed to read overlap target revision: {e}"
                                )),
                                data: None,
                            })?;
                        let expected = expected_updated_at.unwrap_or(actual_updated_at);
                        if expected != actual_updated_at {
                            let response = MemoryRememberResponse::Conflict {
                                slug: existing.id,
                                expected_updated_at: expected.to_rfc3339(),
                                actual_updated_at: actual_updated_at.to_rfc3339(),
                            };
                            return Ok(build_remember_result(
                                &response,
                                "Autofix merge conflict: the overlapping memory changed; reload it and retry.".to_string(),
                                true,
                            ));
                        }

                        // Preserve the existing identity and provenance while replacing the
                        // incoming memory fields in the one conditional store write.
                        existing.entry_type = entry_type.clone();
                        existing.tags = tags.clone();
                        existing.content = req.content.clone();
                        existing.title = req.title.clone();
                        existing.importance = req.importance;
                        existing.valid_from = valid_from.clone();
                        existing.valid_until = valid_until.clone();
                        existing.expire_if_superseded(Utc::now());
                        existing.pending_embedding = true;

                        if !store
                            .update_if_unmodified(&existing, expected)
                            .map_err(|e| McpError {
                                code: ErrorCode::INTERNAL_ERROR,
                                message: Cow::from(format!(
                                    "Failed to merge overlapping memory: {e}"
                                )),
                                data: None,
                            })?
                        {
                            let actual =
                                store.recent_timestamp(&existing).map_err(|e| McpError {
                                    code: ErrorCode::INTERNAL_ERROR,
                                    message: Cow::from(format!(
                                        "Failed to read merge-conflict revision: {e}"
                                    )),
                                    data: None,
                                })?;
                            let response = MemoryRememberResponse::Conflict {
                                slug: existing.id,
                                expected_updated_at: expected.to_rfc3339(),
                                actual_updated_at: actual.to_rfc3339(),
                            };
                            return Ok(build_remember_result(
                                &response,
                                "Autofix merge conflict: the overlapping memory changed; reload it and retry.".to_string(),
                                true,
                            ));
                        }

                        let updated_at =
                            store.recent_timestamp(&existing).map_err(|e| McpError {
                                code: ErrorCode::INTERNAL_ERROR,
                                message: Cow::from(format!(
                                    "Failed to read merged memory revision: {e}"
                                )),
                                data: None,
                            })?;
                        if let Ok(search) = self.open_search_index() {
                            let _ = search.index_entry(&existing);
                        }
                        let response = MemoryRememberResponse::Merged {
                            slug: existing.id.clone(),
                            receipt: MemoryMergeReceipt {
                                merged_into: existing.id.clone(),
                                expected_updated_at: expected.to_rfc3339(),
                                updated_at: updated_at.to_rfc3339(),
                            },
                        };
                        return Ok(build_remember_result(
                            &response,
                            format!("Merged into existing entry: {}", existing.id),
                            false,
                        ));
                    }
                    // Build the structured Blocked response (cas-e382).
                    // The tool call returns Ok(CallToolResult) with
                    // is_error=true so agents can parse `structured_content`
                    // and decide how to proceed. Legacy text-only clients
                    // still get a readable message in the content block.
                    let other_high_scoring: Vec<String> = all_high_scoring
                        .iter()
                        .skip(1)
                        .map(|m| m.slug.clone())
                        .collect();
                    let recommendation_action = RecommendedAction::from(recommendation);
                    let response = MemoryRememberResponse::Blocked {
                        reason: BlockReason::HighOverlap,
                        existing_slug: best.slug.clone(),
                        dimension_scores: DimensionBreakdown::from(&best),
                        recommended_action: recommendation_action,
                        other_high_scoring: other_high_scoring.clone(),
                    };
                    let mut msg = format!(
                        "Overlap detected: this memory duplicates an existing entry.\n\
                         Existing slug: {}\n\
                         Score: {}/5 (problem={}, root_cause={}, solution={}, files={}, tags={}, penalty={})\n\
                         Matched text: {}\n\
                         Recommendation: {}\n",
                        best.slug,
                        best.scores.net(),
                        best.scores.problem_statement,
                        best.scores.root_cause,
                        best.scores.solution_approach,
                        best.scores.referenced_files,
                        best.scores.tags,
                        best.scores.penalty,
                        if best.matched_terms.is_empty() {
                            "(no lexical terms; structured metadata matched)".to_string()
                        } else {
                            best.matched_terms.join(", ")
                        },
                        match recommendation_action {
                            RecommendedAction::UpdateExisting =>
                                "update the existing memory in place",
                            RecommendedAction::SurfaceForUserDecision =>
                                "confirm with user before creating",
                        },
                    );
                    if !other_high_scoring.is_empty() {
                        msg.push_str(&format!(
                            "Other high-scoring candidates ({}): {}\n",
                            other_high_scoring.len(),
                            other_high_scoring.join(", ")
                        ));
                        msg.push_str("Consider running a refresh on this module.\n");
                    }
                    msg.push_str(
                        "To override (bulk imports / tests only), set bypass_overlap=true.",
                    );
                    return Ok(build_remember_result(&response, msg, true));
                }
                Ok(Some(OverlapOutcome::CrossRef { links, refresh })) => {
                    refresh_recommended = refresh;
                    for link in &links {
                        if !link.cap_reached {
                            tags.push(format!("related:{}", link.slug));
                            linked_slugs.push(link.slug.clone());
                            // Bidirectional: append related:<new-id> to the
                            // existing entry's tags.
                            if let Ok(mut other) = store.get(&link.slug) {
                                let marker = format!("related:{id}");
                                if !other.tags.contains(&marker) {
                                    other.tags.push(marker);
                                    let _ = store.update(&other);
                                }
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    // Overlap detection is best-effort — never fail the write
                    // because the search index hiccuped. Log and proceed.
                    tracing::warn!("overlap detection failed: {e}; proceeding with insert");
                }
            }
        }

        // ====================================================================
        // Team auto-promote (cas-6d96)
        //
        // Resolution order:
        //   1. Explicit `team_id` in request → use as-is (caller wins).
        //   2. `personal=true` → stay personal (None), skip auto-promote.
        //   3. Neither set → consult project CloudConfig.active_team_id().
        //
        // Failure to load CloudConfig is non-fatal — behaves like "no team".
        // This keeps `cas remember` working offline / in unconfigured projects.
        // ====================================================================
        let effective_team_id: Option<String> = if req.team_id.is_some() {
            req.team_id.clone()
        } else if req.personal == Some(true) {
            None
        } else {
            CloudConfig::load_from_cas_dir(&self.cas_root)
                .ok()
                .and_then(|cfg| cfg.active_team_id())
        };

        let handoff_content = handoff_role.as_ref().map(|_| req.content.clone());
        let mut entry = Entry {
            origin_project: None,
            source_ids: Vec::new(),
            id: id.clone(),
            scope,
            entry_type,
            observation_type: None,
            tags,
            created: chrono::Utc::now(),
            content: req.content,
            raw_content: None,
            compressed: false,
            memory_tier: MemoryTier::Working,
            title: req.title,
            helpful_count: 0,
            harmful_count: 0,
            last_accessed: None,
            archived: false,
            // Preserve author session provenance for the entry audit trail.
            session_id: self.get_agent_id().ok(),
            source_tool: Some("mcp".to_string()),
            pending_extraction: false,
            pending_embedding: true,
            stability: 0.5,
            access_count: 0,
            importance: req.importance,
            valid_from,
            valid_until,
            review_after: None,
            last_reviewed: None,
            domain: None,
            belief_type: Default::default(),
            confidence: 1.0,
            branch,
            team_id: effective_team_id,
            share: None,
        };

        if handoff_role.is_some() {
            let author_id = self.get_agent_id()?;
            let author = self.open_agent_store()?.get(&author_id).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(e.to_string()),
                data: None,
            })?;
            handoff::HandoffLineage::for_agent(&author).stamp(&mut entry);
        }

        entry.expire_if_superseded(Utc::now());
        store.add(&entry).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to store entry: {e}")),
            data: None,
        })?;

        if let Ok(search) = self.open_search_index() {
            let _ = search.index_entry(&entry);
        }

        // A new handoff supersedes the previous current handoff for its role
        // in this project's machine lineage: the old one keeps its content as
        // history, is marked superseded and leaves the active tier (cas-0339).
        let mut superseded_ids: Vec<String> = Vec::new();
        if let Some(role) = handoff_role.as_deref()
            && let Ok(existing) = store.list()
        {
            let now = chrono::Utc::now();
            for previous in handoff::handoffs_superseded_by(&existing, &id, role) {
                let mut previous = previous.clone();
                handoff::mark_superseded(&mut previous, &id, now);
                match store.update(&previous) {
                    Ok(()) => {
                        if let Ok(search) = self.open_search_index() {
                            let _ = search.index_entry(&previous);
                        }
                        superseded_ids.push(previous.id);
                    }
                    Err(e) => {
                        tracing::warn!("could not supersede handoff {}: {e}", previous.id)
                    }
                }
            }
        }

        let mut msg = format!("Created entry: {id}");
        if let Some(role) = handoff_role.as_deref() {
            msg.push_str(&format!("\nCurrent {role} handoff for this project."));
            let verdicts = crate::quality_ledger::handoff_saved(
                &self.cas_root,
                &id,
                handoff_content.as_deref().unwrap_or_default(),
                self.get_agent_id().ok().as_deref(),
            );
            if verdicts > 0 {
                msg.push_str(&format!("\nRecorded {verdicts} feature_feedback verdict(s)."));
            }
            if !superseded_ids.is_empty() {
                msg.push_str(&format!(
                    "\nSuperseded (kept as history): {}",
                    superseded_ids.join(", ")
                ));
            }
        }
        if !linked_slugs.is_empty() {
            msg.push_str(&format!(
                "\nCross-referenced with: {}",
                linked_slugs.join(", ")
            ));
        }
        if refresh_recommended {
            msg.push_str(
                "\nNote: one or more candidates are at the cross-reference cap — \
                 consider running a memory refresh on this module.",
            );
        }
        let response = MemoryRememberResponse::Created {
            slug: id.clone(),
            related_memories: linked_slugs,
            refresh_recommended,
        };
        Ok(build_remember_result(&response, msg, false))
    }

    /// Get an entry by ID
    ///
    /// Also tracks access for session-aware context boosting:
    /// - Updates `last_accessed` timestamp
    /// - Increments `access_count`
    /// - Reinforces memory stability
    pub async fn cas_get(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_store()?;
        let internal = |error: crate::error::MemError| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(error.to_string()),
            data: None,
        };
        let recall = crate::memory_recall::MemoryRecall::open(&self.cas_root, None).map_err(internal)?;
        let accepted = recall.accepted(None, 1, |entry| entry.id == req.id).map_err(internal)?;
        let entry = if let Some(memory) = accepted.into_iter().next() {
            memory.entry
        } else {
            let mut entry = Self::resolve_memory_entry(store.as_ref(), &req.id)?;
            if !recall.legacy_visible(&entry) {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!("Failed to resolve memory {}: entry not found", req.id)),
                    data: None,
                });
            }
            // Access tracking belongs to the mutable legacy store. An archived
            // memory stays archived and must not be promoted by a read.
            let promote = !entry.archived && self.load_config().memory().decay.promote_on_access;
            record_memory_access(&mut entry, promote);
            let _ = store.update(&entry);
            entry
        };

        let output = format!(
            "ID: {}\nType: {:?}\nArchived: {}\nTags: {}\nSource entries: {}\nCreated: {}\nImportance: {:.2}\nStability: {:.2}\nFeedback: +{} -{}\n\n{}",
            entry.id,
            entry.entry_type,
            entry.archived,
            if entry.tags.is_empty() {
                "none".to_string()
            } else {
                entry.tags.join(", ")
            },
            if entry.source_ids.is_empty() {
                "none".to_string()
            } else {
                entry.source_ids.join(", ")
            },
            entry.format_created("%Y-%m-%d %H:%M"),
            entry.importance,
            entry.stability,
            entry.helpful_count,
            entry.harmful_count,
            entry.content
        );

        Ok(Self::success(output))
    }

    /// Mark entry as helpful
    pub async fn cas_helpful(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_store()?;

        let mut entry = Self::resolve_memory_entry(store.as_ref(), &req.id)?;

        entry.helpful_count += 1;
        entry.reinforce();
        entry.last_reviewed = Some(chrono::Utc::now());

        store.update(&entry).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to update: {e}")),
            data: None,
        })?;

        Ok(Self::success(format!(
            "Marked {} as helpful (score: {:.2})",
            req.id,
            entry.feedback_score()
        )))
    }

    /// Mark entry as harmful
    pub async fn cas_harmful(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_store()?;

        let mut entry = Self::resolve_memory_entry(store.as_ref(), &req.id)?;

        entry.harmful_count += 1;

        store.update(&entry).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to update: {e}")),
            data: None,
        })?;

        Ok(Self::success(format!(
            "Marked {} as harmful (score: {:.2})",
            req.id,
            entry.feedback_score()
        )))
    }

    /// Mark entry as reviewed (sets last_reviewed timestamp)
    pub async fn cas_mark_reviewed(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_store()?;

        let mut entry = Self::resolve_memory_entry(store.as_ref(), &req.id)?;

        entry.last_reviewed = Some(chrono::Utc::now());

        store.update(&entry).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to update: {e}")),
            data: None,
        })?;

        Ok(Self::success(format!("Marked {} as reviewed", req.id)))
    }

    /// List recent entries
    pub async fn cas_recent(
        &self,
        Parameters(req): Parameters<RecentRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_store()?;

        // Fetch more to account for visibility and branch filtering.
        let all_entries = store.recent(req.n * 3).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to get recent: {e}")),
            data: None,
        })?;
        let recall = crate::memory_recall::MemoryRecall::open(&self.cas_root, None).map_err(|e| {
            McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to get recent: {e}")),
                data: None,
            }
        })?;

        // Filter by branch context (worktree scoping)
        let current_branch = self.current_worktree_branch();
        let entries: Vec<_> = all_entries
            .into_iter()
            .filter(|entry| recall.legacy_visible(entry))
            .filter(|e| {
                match (&current_branch, &e.branch) {
                    // In a worktree: show entries from this branch or unscoped entries
                    (Some(cb), Some(eb)) => cb == eb,
                    (Some(_), None) => true, // Unscoped entries visible in all worktrees
                    // Not in a worktree: show all entries
                    (None, _) => true,
                }
            })
            .take(req.n)
            .collect();

        if entries.is_empty() {
            return Ok(Self::success("No entries found"));
        }

        let mut output = format!(
            "Recent entries ({}):\nordered_by: recent_at desc, id desc\n\n",
            entries.len()
        );
        for entry in entries {
            let recent_at = store.recent_timestamp(&entry).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to get recent timestamp: {e}")),
                data: None,
            })?;
            let branch_indicator = entry
                .branch
                .as_ref()
                .map(|b| format!(" [{b}]"))
                .unwrap_or_default();
            output.push_str(&format!(
                "- [{}] {}{} {}\n",
                entry.id,
                recent_at.format("%Y-%m-%d %H:%M"),
                branch_indicator,
                entry.preview(50)
            ));
        }

        Ok(Self::success(output))
    }

    /// Delete an entry
    pub async fn cas_delete(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_store()?;

        // Verify entry exists
        Self::resolve_memory_entry(store.as_ref(), &req.id)?;

        store.delete(&req.id).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to delete: {e}")),
            data: None,
        })?;

        Ok(Self::success(format!("Deleted entry: {}", req.id)))
    }

    /// List all entries
    pub async fn cas_list(
        &self,
        Parameters(req): Parameters<MemoryListRequest>,
    ) -> Result<CallToolResult, McpError> {
        use cas_types::{EntrySortOptions, MemoryTier, ScopeFilter};

        let store = self.open_store()?;

        let scope_filter: ScopeFilter = req.scope.parse().map_err(|_| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from("scope must be 'global', 'project', or 'all'"),
            data: None,
        })?;
        let tier_filter = req
            .tier
            .as_deref()
            .map(str::parse::<MemoryTier>)
            .transpose()
            .map_err(|_| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from("tier must be 'working', 'cold', or 'archive'"),
                data: None,
            })?;
        let tag_filters: Vec<String> = req
            .tags
            .as_deref()
            .map(|tags| {
                tags.split(',')
                    .map(str::trim)
                    .filter(|tag| !tag.is_empty())
                    .map(str::to_ascii_lowercase)
                    .collect()
            })
            .unwrap_or_default();

        let all_entries = crate::memory_recall::MemoryRecall::open(&self.cas_root, None)
            .and_then(|recall| recall.listed_entries(store.as_ref()))
            .map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to list: {e}")),
                data: None,
            })?;

        // Filter by branch context (worktree scoping)
        let current_branch = self.current_worktree_branch();
        let mut entries: Vec<_> = all_entries
            .into_iter()
            .filter(|e| {
                match (&current_branch, &e.branch) {
                    // In a worktree: show entries from this branch or unscoped entries
                    (Some(cb), Some(eb)) => cb == eb,
                    (Some(_), None) => true, // Unscoped entries visible in all worktrees
                    // Not in a worktree: show all entries
                    (None, _) => true,
                }
            })
            .collect();

        // Every filter narrows the same collection used below for both the
        // displayed rows and the header total. This prevents a capped list
        // from ever reporting an unfiltered count.
        if let Some(scope) = scope_filter.as_scope() {
            entries.retain(|entry| entry.scope == scope);
        }

        if !tag_filters.is_empty() {
            entries.retain(|entry| {
                tag_filters.iter().all(|requested| {
                    entry
                        .tags
                        .iter()
                        .any(|entry_tag| entry_tag.eq_ignore_ascii_case(requested))
                })
            });
        }

        if let Some(tier) = tier_filter {
            entries.retain(|entry| entry.memory_tier == tier);
        }

        // Filter by team_id if specified
        if let Some(ref team_id) = req.team_id {
            entries.retain(|e| e.team_id.as_ref() == Some(team_id));
        }

        // Apply sorting
        let sort_opts =
            EntrySortOptions::from_params(req.sort.as_deref(), req.sort_order.as_deref());

        use cas_types::{EntrySortField, SortOrder};
        match sort_opts.field {
            EntrySortField::Created => {
                entries.sort_by(|a, b| {
                    compare_memory_dates(a.known_creation(), b.known_creation(), sort_opts.order)
                });
            }
            EntrySortField::Updated => {
                // Use last_accessed as "updated" time, falling back to created
                entries.sort_by(|a, b| {
                    let a_time = a.last_accessed.or_else(|| a.known_creation());
                    let b_time = b.last_accessed.or_else(|| b.known_creation());
                    compare_memory_dates(a_time, b_time, sort_opts.order)
                });
            }
            EntrySortField::Importance => {
                entries.sort_by(|a, b| {
                    let cmp = a.importance.total_cmp(&b.importance);
                    match sort_opts.order {
                        SortOrder::Asc => cmp,
                        SortOrder::Desc => cmp.reverse(),
                    }
                });
            }
            EntrySortField::Title => {
                entries.sort_by(|a, b| {
                    let a_title = a.title.as_deref().unwrap_or("");
                    let b_title = b.title.as_deref().unwrap_or("");
                    match sort_opts.order {
                        SortOrder::Asc => a_title.cmp(b_title),
                        SortOrder::Desc => b_title.cmp(a_title),
                    }
                });
            }
        }

        if entries.is_empty() {
            return Ok(Self::success("No entries found"));
        }

        let limit = req.limit.unwrap_or(20);
        let mut output = format!(
            "Entries ({} total, showing {}):\n\n",
            entries.len(),
            entries.len().min(limit)
        );
        for entry in entries.iter().take(limit) {
            let branch_indicator = entry
                .branch
                .as_ref()
                .map(|b| format!(" [{b}]"))
                .unwrap_or_default();
            output.push_str(&format!(
                "- [{}] {:?} {}{} - {}\n",
                entry.id,
                entry.entry_type,
                entry.format_created("%Y-%m-%d"),
                branch_indicator,
                entry.preview(40)
            ));
        }

        if entries.len() > limit {
            output.push_str(&format!("\n... and {} more", entries.len() - limit));
        }

        Ok(Self::success(output))
    }

    /// Archive an entry
    pub async fn cas_archive(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_store()?;

        let entry = Self::resolve_memory_entry(store.as_ref(), &req.id)?;
        if !entry.archived {
            store.archive(&req.id).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to archive: {e}")),
                data: None,
            })?;
        }

        // Also clean up an already-archived entry: an older failed post-write
        // read could have left its live search document behind.
        if let Ok(search) = self.open_search_index() {
            let _ = search.delete(&req.id);
        }

        Ok(Self::success(if entry.archived {
            format!("Entry already archived: {}", req.id)
        } else {
            format!("Archived entry: {}", req.id)
        }))
    }

    /// Unarchive an entry
    pub async fn cas_unarchive(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_store()?;

        let mut entry = Self::resolve_memory_entry(store.as_ref(), &req.id)?;
        if !entry.archived {
            return Ok(Self::success(format!("Entry already active: {}", req.id)));
        }

        store.unarchive(&req.id).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to unarchive: {e}")),
            data: None,
        })?;
        entry.archived = false;

        // Re-add to search index
        if let Ok(search) = self.open_search_index() {
            let _ = search.index_entry(&entry);
        }

        // Note: Vector embedding will be regenerated by the daemon

        Ok(Self::success(format!("Restored entry: {}", req.id)))
    }

    /// Update an entry
    pub async fn cas_update(
        &self,
        Parameters(req): Parameters<EntryUpdateRequest>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(found) =
            crate::memory_secrets::find(req.title.as_deref(), req.content.as_deref())
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(crate::memory_secrets::refusal(&found, "changed")),
                data: None,
            });
        }

        let store = self.open_store()?;

        let mut entry = Self::resolve_memory_entry(store.as_ref(), &req.id)?;
        let was_handoff = handoff::is_handoff(&entry);
        let reserved = |tag: &str| tag.starts_with("handoff-machine:") || tag.starts_with("handoff-owner:");
        let lineage: Vec<_> = entry.tags.iter().filter(|tag| reserved(tag)).cloned().collect();

        let mut changes = Vec::new();

        if let Some(title) = req.title {
            entry.title = Some(title);
            changes.push("title");
        }

        if let Some(content) = req.content {
            entry.content = content;
            changes.push("content");
        }

        if let Some(tags) = req.tags {
            entry.tags = tags
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && !reserved(s))
                .collect();
            // Lineage is persisted provenance, not caller-editable tags. Keep
            // it even if the handoff tag is temporarily removed and restored.
            entry.tags.extend(lineage.iter().cloned());
            changes.push("tags");
        }

        if let Some(importance) = req.importance {
            entry.importance = importance.clamp(0.0, 1.0);
            changes.push("importance");
        }

        if let Some(timestamp) = req.valid_until {
            entry.valid_until = Some(
                chrono::DateTime::parse_from_rfc3339(&timestamp)
                    .map_err(|_| McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from("valid_until must be an RFC3339 timestamp"),
                        data: None,
                    })?
                    .with_timezone(&Utc),
            );
            changes.push("valid_until");
        }
        validate_stakeholder_constraint(&entry)?;

        if changes.is_empty() {
            return Ok(Self::success("No changes specified"));
        }

        if !was_handoff && handoff::is_handoff(&entry) && lineage.is_empty() {
            let author_id = self.get_agent_id()?;
            let author = self.open_agent_store()?.get(&author_id).map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(error.to_string()),
                data: None,
            })?;
            handoff::tag_new_handoff(&mut entry.tags, Some(&author.role.to_string()));
            handoff::HandoffLineage::for_agent(&author).stamp(&mut entry);
        }

        entry.expire_if_superseded(Utc::now());
        store.update(&entry).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to update: {e}")),
            data: None,
        })?;

        let mut result = Self::success(format!(
            "Updated {}: {}",
            req.id,
            changes.join(", ")
        ));
        result.structured_content = Some(serde_json::json!({"id": req.id, "changes": changes}));
        Ok(result)
    }
}

#[cfg(test)]
mod handoff_update_tests {
    use super::*;
    use crate::test_support::TestEnvGuard;
    use cas_types::AgentRole;

    #[tokio::test]
    async fn update_preserves_handoff_lineage_and_stamps_conversion_cas_6733() {
        let mut env = TestEnvGuard::temp_home();
        for role in [AgentRole::Supervisor, AgentRole::Worker, AgentRole::Director, AgentRole::Standard] {
            env.set("CAS_AGENT_ROLE", &role.to_string());
            let temp = tempfile::tempdir().unwrap();
            let root = crate::store::init_cas_dir(temp.path()).unwrap();
            let core = CasCore::with_daemon(root, None, None);
            let writer = format!("writer-{role}");
            core.register_agent(writer.clone(), "writer".into(), None).unwrap();
            let agents = core.open_agent_store().unwrap();
            let mut author = agents.get(&writer).unwrap();
            author.machine_id = Some("writer-host".into());
            agents.update(&author).unwrap();
            let owner = if role == AgentRole::Supervisor { "supervisor:writer".into() } else { format!("session:{writer}") };
            let store = core.open_store().unwrap();
            for (name, initial, updates) in [
                ("foreign", "handoff,role:supervisor,handoff-machine:peer-host,handoff-owner:peer-owner", vec![
                    (Some("handoff,topic,handoff-machine:writer-host,handoff-owner:forged"), Some("peer-host"), Some("peer-owner")),
                    (None, Some("peer-host"), Some("peer-owner")),
                    (Some("topic"), Some("peer-host"), Some("peer-owner")),
                    (Some("handoff,topic"), Some("peer-host"), Some("peer-owner")),
                ]),
                ("ordinary", "topic", vec![
                    (Some("topic,handoff-machine:forged,handoff-owner:forged"), None, None),
                    (Some("handoff,topic,handoff-machine:forged,handoff-owner:forged"), Some("writer-host"), Some(owner.as_str())),
                ]),
                ("legacy", "handoff,role:supervisor", vec![
                    (Some("handoff,topic,handoff-machine:forged,handoff-owner:forged"), None, None),
                ]),
            ] {
                let id = format!("lineage-{role}-{name}");
                store.add(&Entry {
                    id: id.clone(), content: "before".into(),
                    tags: initial.split(',').map(str::to_string).collect(),
                    ..Default::default()
                }).unwrap();
                for (step, (tags, machine, owner)) in updates.into_iter().enumerate() {
                    let content = format!("payload-{name}-{step}");
                    core.cas_update(Parameters(EntryUpdateRequest {
                        id: id.clone(), title: None, content: Some(content.clone()),
                        tags: tags.map(str::to_string), importance: None, valid_until: None,
                    })).await.unwrap();
                    let entry = store.get(&id).unwrap();
                    assert_eq!(entry.content, content);
                    assert!(entry.tags.iter().any(|tag| tag == "topic"));
                    for (prefix, expected) in [("handoff-machine:", machine), ("handoff-owner:", owner)] {
                        let stamps: Vec<_> = entry.tags.iter().filter_map(|tag| tag.strip_prefix(prefix)).collect();
                        assert_eq!(stamps, expected.into_iter().collect::<Vec<_>>(), "{role}/{name}/{step}");
                    }
                    if machine == Some("peer-host") {
                        assert!(handoff::current_handoff(std::slice::from_ref(&entry), "supervisor",
                            Some(&handoff::HandoffLineage::for_agent(&author))).is_none());
                    } else if machine == Some("writer-host") {
                        assert_eq!(handoff::handoff_role(&entry), role.to_string());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod secret_refusal_tests {
    use super::*;
    use crate::test_support::TestEnvGuard;

    fn token(separator: char) -> String {
        format!("sk{separator}live{separator}{}", "a1B2c3D4e5".repeat(4))
    }

    fn remember(content: &str, title: Option<&str>) -> RememberRequest {
        RememberRequest {
            scope: "project".into(),
            content: content.into(),
            entry_type: "learning".into(),
            tags: None,
            title: title.map(str::to_string),
            importance: 0.5,
            valid_from: None,
            valid_until: None,
            team_id: None,
            bypass_overlap: Some(true),
            mode: None,
            expected_updated_at: None,
            personal: None,
        }
    }

    fn fixture() -> (TestEnvGuard, tempfile::TempDir, CasCore) {
        let env = TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        (env, temp, CasCore::with_daemon(root, None, None))
    }

    fn assert_refusal(error: &McpError, field: &str, value: &str) {
        let message: &str = &error.message;
        assert!(message.contains(field), "{message}");
        assert!(message.contains("private/creds"), "{message}");
        assert!(message.contains("kind=secret"), "{message}");
        assert!(!message.contains(value), "the value must not be echoed: {message}");
    }

    #[tokio::test]
    async fn remember_refuses_a_secret_shaped_value_cas_7c32() {
        let (_env, _temp, core) = fixture();
        for separator in ['-', '_'] {
            let value = token(separator);
            let leaked_title = format!("key {value}");
            let in_content = core
                .cas_remember(Parameters(remember(&format!("key: {value}"), None)))
                .await
                .unwrap_err();
            assert_refusal(&in_content, "content", &value);
            let in_title = core
                .cas_remember(Parameters(remember("ordinary", Some(leaked_title.as_str()))))
                .await
                .unwrap_err();
            assert_refusal(&in_title, "title", &value);
        }
        assert!(core.open_store().unwrap().list().unwrap().is_empty());
    }

    #[tokio::test]
    async fn remember_keeps_an_ordinary_memory_with_a_redaction_placeholder_cas_7c32() {
        let (_env, _temp, core) = fixture();
        core.cas_remember(Parameters(remember(
            "Authorization: REDACTED\nCookie: [REDACTED]\nthe keys live in the secret store",
            None,
        )))
        .await
        .expect("a redaction placeholder is not a secret");
        assert_eq!(core.open_store().unwrap().list().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn update_refuses_a_secret_shaped_value_and_still_allows_the_redacted_fix_cas_7c32() {
        let (_env, _temp, core) = fixture();
        let store = core.open_store().unwrap();
        let value = token('-');
        store
            .add(&Entry { id: "old-1".into(), content: format!("key: {value}"), ..Default::default() })
            .unwrap();
        store
            .add(&Entry { id: "clean-1".into(), content: "before".into(), ..Default::default() })
            .unwrap();
        let update = |id: &str, title: Option<String>, content: Option<String>| EntryUpdateRequest {
            id: id.into(), title, content, tags: None, importance: None, valid_until: None,
        };

        let in_content = core
            .cas_update(Parameters(update("clean-1", None, Some(format!("key: {value}")))))
            .await
            .unwrap_err();
        assert_refusal(&in_content, "content", &value);
        let in_title = core
            .cas_update(Parameters(update("clean-1", Some(format!("key {value}")), None)))
            .await
            .unwrap_err();
        assert_refusal(&in_title, "title", &value);
        assert_eq!(store.get("clean-1").unwrap().content, "before");
        assert_eq!(store.get("clean-1").unwrap().title, None);

        core.cas_update(Parameters(update("old-1", None, Some("key: REDACTED".into()))))
            .await
            .expect("a redacted rewrite is allowed");
        assert_eq!(store.get("old-1").unwrap().content, "key: REDACTED");
    }
}

#[cfg(test)]
mod expiry_tests {
    use super::*;

    #[test]
    fn cas_4caa_derives_timestamp_from_until_date_and_time() {
        let deadline = derive_valid_until("No workers until Aug 8 10:07").expect("deadline");
        assert_eq!(deadline.month(), 8);
        assert_eq!(deadline.day(), 8);
        assert_eq!(deadline.hour(), 10);
        assert_eq!(deadline.minute(), 7);
    }

    #[test]
    fn cas_4caa_derives_date_only_deadline_at_end_of_day() {
        let deadline = derive_valid_until("Use this only until 2026-08-08.").expect("deadline");
        assert_eq!(deadline.to_rfc3339(), "2026-08-08T23:59:59+00:00");
    }
}
