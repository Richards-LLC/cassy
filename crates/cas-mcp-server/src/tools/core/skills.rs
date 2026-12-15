use crate::mcp::tools::core::imports::*;

impl CasCore {
    // ========================================================================
    // Skill Tools (10)
    // ========================================================================

    /// List enabled skills
    pub async fn cas_skill_list(&self) -> Result<CallToolResult, McpError> {
        let skill_store = self.open_skill_store()?;

        let skills = skill_store.list_enabled().map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to list: {e}")),
            data: None,
        })?;

        if skills.is_empty() {
            return Ok(Self::success("No enabled skills"));
        }

        let mut output = format!("Enabled skills ({}):\n\n", skills.len());
        for skill in skills {
            let summary = if skill.summary.is_empty() {
                skill.description.chars().take(50).collect::<String>()
            } else {
                skill.summary.clone()
            };
            output.push_str(&format!(
                "- [{}] {:?} {} - {}\n",
                skill.id, skill.skill_type, skill.name, summary
            ));
        }

        Ok(Self::success(output))
    }

    /// Show skill details
    /// Checks database first, then falls back to .claude/skills/ files
    /// "Skill not found: X. Did you mean: y?" (GH #810). Candidates are every
    /// name an agent could legitimately have meant: stored skills (name and
    /// id), the project's `.claude/skills` directories, and the builtin
    /// catalog.
    fn unknown_skill_message(&self, query: &str, skill_store: &dyn cas_store::SkillStore) -> String {
        let mut candidates: Vec<String> = Vec::new();
        if let Ok(skills) = skill_store.list(None) {
            for skill in skills {
                candidates.push(skill.name);
                candidates.push(skill.id);
            }
        }
        let project_root = self.cas_root.parent().unwrap_or(&self.cas_root);
        if let Ok(entries) = std::fs::read_dir(project_root.join(".claude").join("skills")) {
            for entry in entries.flatten() {
                if entry.path().join("SKILL.md").is_file()
                    && let Some(name) = entry.file_name().to_str()
                {
                    candidates.push(name.to_owned());
                }
            }
        }
        candidates.extend(
            crate::builtins::BUILTIN_SKILLS
                .iter()
                .filter_map(|file| file.path.strip_prefix("skills/"))
                .filter_map(|rest| rest.split('/').next())
                .map(str::to_owned),
        );
        crate::sync::skill_suggest::unknown_skill_message(
            query,
            candidates.iter().map(String::as_str),
        )
    }

    pub async fn cas_skill_show(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        use crate::sync::skills::read_skill_from_file;

        let skill_store = self.open_skill_store()?;

        // GH #1702: the caller's own checkout comes first. This MCP process
        // runs in its caller's cwd, so a worker worktree's edited SKILL.md is
        // served over the database copy and the main checkout's file.
        let caller_file = match caller_checkout(&self.cas_root) {
            Some(checkout) => read_skill_from_file(&checkout, &req.id).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Error reading skill: {e}")),
                data: None,
            })?,
            None => None,
        };

        // Then the database, then the main checkout's file
        let (skill, served_from_project_file) = match caller_file {
            Some(s) => (s, true),
            None => match skill_store.get(&req.id) {
                Ok(s) => (s, false),
                Err(_) => {
                    // Try to find in .claude/skills/ by name
                    let project_root = self.cas_root.parent().unwrap_or(&self.cas_root);
                    match read_skill_from_file(project_root, &req.id) {
                        Ok(Some(s)) => (s, true),
                        Ok(None) => {
                            let harness = catalog_harness();
                            if let Some(file) = crate::builtins::builtin_skill_file(harness, &req.id) {
                                return Ok(Self::success(render_builtin_skill(harness, &req.id, file)));
                            }
                            return Err(McpError {
                                code: ErrorCode::INVALID_PARAMS,
                                message: Cow::from(self.unknown_skill_message(&req.id, skill_store.as_ref())),
                                data: None,
                            });
                        }
                        Err(e) => {
                            return Err(McpError {
                                code: ErrorCode::INTERNAL_ERROR,
                                message: Cow::from(format!("Error reading skill: {e}")),
                                data: None,
                            });
                        }
                    }
                }
            },
        };

        let source = if served_from_project_file {
            "file (.claude/skills/)"
        } else {
            "database"
        };
        let output = format!(
            "Skill: {} ({})\n{}\n\nSource: {}\nType: {:?}\nStatus: {:?}\nUsage count: {}\nTags: {}\nSource entries: {}\nPreconditions: {}\nPostconditions: {}\nValidation script: {}\nCreated: {}\n\nDescription:\n{}\n\nInvocation:\n{}",
            skill.name,
            skill.id,
            "=".repeat(skill.name.len() + skill.id.len() + 4),
            source,
            skill.skill_type,
            skill.status,
            skill.usage_count,
            if skill.tags.is_empty() {
                "none".to_string()
            } else {
                skill.tags.join(", ")
            },
            if skill.source_ids.is_empty() {
                "none".to_string()
            } else {
                skill.source_ids.join(", ")
            },
            if skill.preconditions.is_empty() {
                "none".to_string()
            } else {
                skill.preconditions.join(", ")
            },
            if skill.postconditions.is_empty() {
                "none".to_string()
            } else {
                skill.postconditions.join(", ")
            },
            if skill.validation_script.is_empty() {
                "not configured".to_string()
            } else {
                skill.validation_script.clone()
            },
            skill.created_at.format("%Y-%m-%d %H:%M"),
            skill.description,
            skill.invocation
        );

        Ok(Self::success(output))
    }

    /// Create a new skill
    pub async fn cas_skill_create(
        &self,
        Parameters(req): Parameters<SkillCreateRequest>,
    ) -> Result<CallToolResult, McpError> {
        let skill_store = self.open_skill_store()?;

        let id = skill_store.generate_id().map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to generate ID: {e}")),
            data: None,
        })?;

        let skill_type = match req.skill_type.to_lowercase().as_str() {
            "mcp" => SkillType::Mcp,
            "plugin" => SkillType::Plugin,
            "internal" => SkillType::Internal,
            _ => SkillType::Command,
        };

        let tags: Vec<String> = req
            .tags
            .map(|t| {
                t.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let preconditions: Vec<String> = req
            .preconditions
            .map(|p| {
                p.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let postconditions: Vec<String> = req
            .postconditions
            .map(|p| {
                p.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let allowed_tools: Vec<String> = req
            .allowed_tools
            .map(|t| {
                t.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let disallowed_tools: Vec<String> = req
            .disallowed_tools
            .map(|t| {
                t.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let status = if req.draft {
            SkillStatus::Draft
        } else {
            SkillStatus::Enabled
        };

        let skill = Skill {
            id: id.clone(),
            scope: Scope::default(),
            name: req.name.clone(),
            description: req.description,
            skill_type,
            invocation: req.invocation,
            parameters_schema: String::new(),
            example: req.example.unwrap_or_default(),
            preconditions,
            postconditions,
            validation_script: req.validation_script.unwrap_or_default(),
            status,
            tags,
            summary: req.summary.unwrap_or_default(),
            invokable: req.invokable,
            argument_hint: req.argument_hint.unwrap_or_default(),
            context_mode: req.context_mode,
            agent_type: req.agent_type,
            allowed_tools,
            disallowed_tools,
            hooks: None,
            disable_model_invocation: req.disable_model_invocation,
            usage_count: 0,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            last_used: None,
            team_id: None,
            source_ids: req
                .source_ids
                .map(|ids| {
                    ids.split(',')
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            share: None,
        };

        let validation = crate::skill_validation::validate_skill_with_policy(
            &skill,
            self.load_config().skill_validation().require_sandbox,
        )
        .map_err(|error| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Skill validation rejected create: {error}")),
            data: None,
        })?;

        skill_store.add(&skill).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to create skill: {e}")),
            data: None,
        })?;

        // Sync to Claude Code
        let _ = self.sync_skills();

        let warning = validation
            .warning
            .map(|warning| format!("\n{warning}"))
            .unwrap_or_default();
        Ok(Self::success(format!("Created skill: {id}{warning}")))
    }

    /// Enable a skill
    pub async fn cas_skill_enable(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let skill_store = self.open_skill_store()?;

        let mut skill = skill_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Skill not found: {e}")),
            data: None,
        })?;

        skill.status = SkillStatus::Enabled;
        skill.updated_at = chrono::Utc::now();

        skill_store.update(&skill).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to update: {e}")),
            data: None,
        })?;

        // Sync to Claude Code
        let _ = self.sync_skills();

        Ok(Self::success(format!(
            "Enabled skill: {} - synced to Claude Code",
            req.id
        )))
    }

    /// Disable a skill
    pub async fn cas_skill_disable(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let skill_store = self.open_skill_store()?;

        let mut skill = skill_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Skill not found: {e}")),
            data: None,
        })?;

        skill.status = SkillStatus::Disabled;
        skill.updated_at = chrono::Utc::now();

        skill_store.update(&skill).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to update: {e}")),
            data: None,
        })?;

        // Sync to Claude Code (removes disabled skills)
        let _ = self.sync_skills();

        Ok(Self::success(format!("Disabled skill: {}", req.id)))
    }

    /// Record skill usage
    pub async fn cas_skill_use(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let start_time = std::time::Instant::now();

        let skill_store = self.open_skill_store()?;

        let mut skill = skill_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(match e {
                cas_store::StoreError::NotFound(_) => {
                    self.unknown_skill_message(&req.id, skill_store.as_ref())
                }
                other => format!("Skill not found: {other}"),
            }),
            data: None,
        })?;

        skill.usage_count += 1;
        skill.updated_at = chrono::Utc::now();

        skill_store.update(&skill).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to update: {e}")),
            data: None,
        })?;

        // Trace skill invocation
        if let Some(tracer) = crate::tracing::DevTracer::get() {
            let trace = crate::tracing::SkillInvocationTrace {
                skill_id: skill.id.clone(),
                skill_name: skill.name.clone(),
                context: format!("usage_count: {}", skill.usage_count),
                result_summary: Some("success".to_string()),
            };
            let _ = tracer.record_skill_invocation(
                &trace,
                start_time.elapsed().as_millis() as u64,
                true,
                None,
            );
        }

        Ok(Self::success(format!(
            "Recorded usage for skill {} (count: {})",
            req.id, skill.usage_count
        )))
    }

    /// Sync skills to Claude Code
    pub async fn cas_skill_sync(&self) -> Result<CallToolResult, McpError> {
        let synced = self.sync_skills()?;
        Ok(Self::success(format!(
            "Synced {synced} skills to Claude Code"
        )))
    }

    // ========================================================================
    // Additional Skill Tools
    // ========================================================================

    /// Update a skill
    pub async fn cas_skill_update(
        &self,
        Parameters(req): Parameters<SkillUpdateRequest>,
    ) -> Result<CallToolResult, McpError> {
        use crate::sync::skills::{SkillSyncer, read_skill_from_file};

        let skill_store = self.open_skill_store()?;
        let project_root = self.cas_root.parent().unwrap_or(&self.cas_root);

        // Try database first, then fall back to file-based skills (same as cas_skill_show)
        let (mut skill, is_file_skill) = match skill_store.get(&req.id) {
            Ok(s) => (s, false),
            Err(_) => {
                // Try to find in .claude/skills/ by name
                match read_skill_from_file(project_root, &req.id) {
                    Ok(Some(s)) => (s, true),
                    Ok(None) => {
                        return Err(McpError {
                            code: ErrorCode::INVALID_PARAMS,
                            message: Cow::from(format!("Skill not found: {}", req.id)),
                            data: None,
                        });
                    }
                    Err(e) => {
                        return Err(McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!("Error reading skill: {e}")),
                            data: None,
                        });
                    }
                }
            }
        };

        let mut changes = Vec::new();

        if let Some(name) = req.name {
            skill.name = name;
            changes.push("name");
        }

        if let Some(description) = req.description {
            skill.description = description;
            changes.push("description");
        }

        if let Some(invocation) = req.invocation {
            skill.invocation = invocation;
            changes.push("invocation");
        }

        if let Some(tags) = req.tags {
            skill.tags = tags
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            changes.push("tags");
        }

        if let Some(preconditions) = req.preconditions {
            skill.preconditions = preconditions
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            changes.push("preconditions");
        }

        if let Some(postconditions) = req.postconditions {
            skill.postconditions = postconditions
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            changes.push("postconditions");
        }

        if let Some(validation_script) = req.validation_script {
            skill.validation_script = validation_script;
            changes.push("validation_script");
        }

        if let Some(summary) = req.summary {
            skill.summary = summary;
            changes.push("summary");
        }

        if let Some(disable) = req.disable_model_invocation {
            skill.disable_model_invocation = disable;
            changes.push("disable_model_invocation");
        }

        if changes.is_empty() {
            return Ok(Self::success("No changes specified"));
        }

        skill.updated_at = chrono::Utc::now();

        let validation = crate::skill_validation::validate_skill_with_policy(
            &skill,
            self.load_config().skill_validation().require_sandbox,
        )
        .map_err(|error| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Skill validation rejected update: {error}")),
            data: None,
        })?;

        if is_file_skill {
            // File-based skill: write back to file
            let syncer = SkillSyncer::with_defaults(project_root);

            let synced = syncer.sync_skill(&skill).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to write skill file: {e}")),
                data: None,
            })?;

            if skill.status == SkillStatus::Enabled && !synced {
                return Err(McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!(
                        "Failed to sync enabled skill '{}' (conflict with builtin)",
                        skill.name
                    )),
                    data: None,
                });
            }
        } else {
            // Database skill: update in store
            skill_store
                .update_with_metadata(
                    &skill,
                    req.changed_by.as_deref(),
                    req.change_note.as_deref(),
                )
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to update: {e}")),
                    data: None,
                })?;

            // Re-sync if enabled
            if skill.status == SkillStatus::Enabled {
                let _ = self.sync_skills();
            }
        }

        let warning = validation
            .warning
            .map(|warning| format!("\n{warning}"))
            .unwrap_or_default();
        Ok(Self::success(format!(
            "Updated skill {}: {}{}",
            req.id,
            changes.join(", "),
            warning
        )))
    }

    /// List prior skill states, newest first.
    pub async fn cas_skill_history(
        &self,
        Parameters(req): Parameters<VersionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let skill_store = self.open_skill_store()?;
        let versions = skill_store.list_versions(&req.id).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to list skill history: {e}")),
            data: None,
        })?;
        if versions.is_empty() {
            return Ok(Self::success(format!("No history for skill {}", req.id)));
        }

        let mut output = format!(
            "Skill history for {} ({} versions):\n\n",
            req.id,
            versions.len()
        );
        for version in versions {
            let preview: String = version.description.chars().take(120).collect();
            output.push_str(&format!(
                "- v{} [{}: {}] {} by {} at {}\n  {}\n",
                version.version,
                version.status,
                version.operation,
                version.change_note,
                version.changed_by.as_deref().unwrap_or("unknown actor"),
                version.changed_at.format("%Y-%m-%d %H:%M:%S UTC"),
                preview,
            ));
        }
        Ok(Self::success(output))
    }

    /// Restore a prior skill state, or un-retire to the newest prior state.
    pub async fn cas_skill_restore(
        &self,
        Parameters(req): Parameters<VersionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let skill_store = self.open_skill_store()?;
        let version = req.version.or(req.version_id);
        skill_store
            .restore_version(
                &req.id,
                version,
                req.changed_by.as_deref(),
                req.change_note.as_deref(),
            )
            .map_err(|e| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!("Failed to restore skill: {e}")),
                data: None,
            })?;
        let restored = skill_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to read restored skill: {e}")),
            data: None,
        })?;
        let _ = self.sync_skills();
        Ok(Self::success(format!(
            "Restored skill {}{} (status: {})",
            req.id,
            version
                .map(|v| format!(" to version {v}"))
                .unwrap_or_default(),
            restored.status
        )))
    }

    /// Delete a skill
    pub async fn cas_skill_delete(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let skill_store = self.open_skill_store()?;

        skill_store.delete(&req.id).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to delete: {e}")),
            data: None,
        })?;

        // Re-sync to remove from Claude Code
        let _ = self.sync_skills();

        Ok(Self::success(format!(
            "Retired skill: {} (history retained)",
            req.id
        )))
    }

    /// List all skills (including disabled)
    /// Merges skills from database and .claude/skills/ directory
    pub async fn cas_skill_list_all(
        &self,
        Parameters(req): Parameters<LimitRequest>,
    ) -> Result<CallToolResult, McpError> {
        use crate::sync::skills::read_skills_from_files;
        use std::collections::HashSet;

        let skill_store = self.open_skill_store()?;

        // Get database skills
        let db_skills = skill_store.list(None).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to list: {e}")),
            data: None,
        })?;

        // Get file-based skills from .claude/skills/
        let project_root = self.cas_root.parent().unwrap_or(&self.cas_root);
        let file_skills = read_skills_from_files(project_root).unwrap_or_default();

        // Track database skill names to avoid duplicates
        let db_names: HashSet<String> = db_skills.iter().map(|s| s.name.to_lowercase()).collect();

        // Merge: database skills + file skills not in database
        let mut all_skills = db_skills;
        for file_skill in file_skills {
            let name_lower = file_skill.name.to_lowercase();
            // Skip if already in database (database takes precedence)
            if !db_names.contains(&name_lower) {
                all_skills.push(file_skill);
            }
        }

        let known: HashSet<String> = all_skills.iter().map(|s| s.name.to_lowercase()).collect();
        let shipped: Vec<_> = crate::builtins::builtin_skill_index(catalog_harness())
            .into_iter()
            .filter(|(name, _)| !known.contains(&name.to_lowercase()))
            .collect();

        if all_skills.is_empty() && shipped.is_empty() {
            return Ok(Self::success("No skills found"));
        }

        // Sort by name
        all_skills.sort_by(|a, b| a.name.cmp(&b.name));

        let limit = req.limit.unwrap_or(50);
        let mut output = format!(
            "All skills ({} total, showing {}):\n\n",
            all_skills.len(),
            all_skills.len().min(limit)
        );
        for skill in all_skills.iter().take(limit) {
            let source = if skill.id.starts_with("file-") {
                "file"
            } else {
                "db"
            };
            output.push_str(&format!(
                "- [{}] {:?} {:?} {} ({})\n",
                skill.id, skill.status, skill.skill_type, skill.name, source
            ));
        }

        if all_skills.len() > limit {
            output.push_str(&format!("\n... and {} more", all_skills.len() - limit));
        }

        if !shipped.is_empty() {
            output.push_str("\nShipped skills (action=show id=<name>):\n");
            for (name, description) in shipped {
                output.push_str(&format!("- {name}: {description}\n"));
            }
        }

        Ok(Self::success(output))
    }
}

/// The harness whose spelling of the shipped catalog this caller should read.
fn catalog_harness() -> cas_mux::SupervisorCli {
    std::env::var("CAS_FACTORY_WORKER_CLI")
        .ok()
        .and_then(|cli| cli.parse().ok())
        .unwrap_or(cas_mux::SupervisorCli::Claude)
}

fn render_builtin_skill(
    harness: cas_mux::SupervisorCli,
    id: &str,
    file: &crate::builtins::BuiltinFile,
) -> String {
    let mut output = format!("Skill: {id}\nSource: shipped with Cassy\n\n{}", file.content);
    let resources = crate::builtins::builtin_skill_resources(harness, id);
    if !resources.is_empty() {
        output.push_str("\n\nResources (action=show id=<path>):\n");
        for resource in resources {
            output.push_str(&format!("- {resource}\n"));
        }
    }
    output
}

/// The git checkout this MCP process serves, when it is not the project's
/// main checkout: a worker's linked worktree.
fn caller_checkout(cas_root: &std::path::Path) -> Option<std::path::PathBuf> {
    let checkout = crate::worktree::GitOperations::detect_repo_root(&std::env::current_dir().ok()?).ok()?;
    let main = cas_root.parent().unwrap_or(cas_root);
    let same = |a: &std::path::Path, b: &std::path::Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    };
    (!same(&checkout, main)).then_some(checkout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn omitted_role_skill_can_be_discovered_and_loaded_cas_1a8cc() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = CasCore::with_daemon(root, None, None);
        let skill = "cas-technical-drawing";
        for harness in ["claude", "codex", "grok", "agy"] {
            env.set("CAS_FACTORY_WORKER_CLI", harness);
            let _cwd = env.enter_dir(temp.path());
            let request = LimitRequest {
                limit: None,
                scope: "all".into(),
                sort: None,
                sort_order: None,
                team_id: None,
            };
            let listed = core.cas_skill_list_all(Parameters(request)).await.unwrap();
            assert!(serde_json::to_string(&listed).unwrap().contains(skill), "{harness}");
            let shown = core.cas_skill_show(Parameters(IdRequest { id: skill.into() })).await.unwrap();
            let shown = serde_json::to_string(&shown).unwrap();
            assert!(shown.contains("Source: shipped with Cassy"), "{harness}: {shown}");
            assert!(shown.contains("Resources (action=show id=<path>)"), "{harness}: {shown}");
        }
    }

    /// GH #1702: a worker edited `.claude/skills/<name>/SKILL.md` in its
    /// worktree, and `skill action=show` returned the main checkout's body.
    #[tokio::test]
    async fn skill_show_serves_the_callers_worktree_skill_gh_1702() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        let git = |dir: &std::path::Path, args: &[&str]| assert!(crate::bounded_process::Command::new("git").current_dir(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid"]).args(args)
            .status().unwrap().success(), "{args:?}");
        let skill = |root: &std::path::Path, body: &str| {
            std::fs::create_dir_all(root.join(".claude/skills/guide")).unwrap();
            std::fs::write(root.join(".claude/skills/guide/SKILL.md"),
                format!("---\nname: guide\ndescription: fixture\n---\n\n{body}\n")).unwrap();
        };
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        skill(&main, "main checkout body");
        git(&main, &["add", "."]);
        git(&main, &["commit", "-qm", "skill"]);
        let cas_root = crate::store::init_cas_dir(&main).unwrap();
        let worktree = temp.path().join("worker");
        git(&main, &["worktree", "add", "-q", "-b", "factory/worker", worktree.to_str().unwrap()]);
        skill(&worktree, "worktree body");
        let core = CasCore::with_daemon(cas_root, None, None);
        let _cwd = env.enter_dir(&worktree);

        let shown = core.cas_skill_show(Parameters(IdRequest { id: "guide".into() })).await.unwrap();
        let text = serde_json::to_string(&shown).unwrap();
        assert!(text.contains("worktree body"), "{text}");
        assert!(!text.contains("main checkout body"), "{text}");
    }
}
