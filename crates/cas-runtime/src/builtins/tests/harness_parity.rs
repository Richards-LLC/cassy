use super::*;

#[test]
fn rust_enables_fallow_for_project_sync() {
    let fallow = "skills/fallow/SKILL.md";
    for (harness, dir) in [
        (SupervisorCli::Claude, ".claude"),
        (SupervisorCli::Codex, ".codex"),
        (SupervisorCli::Grok, ".grok"),
        (SupervisorCli::Agy, ".agents"),
    ] {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let skill = root.join(dir).join(fallow);
        sync_all_builtins_for_project(harness, root).unwrap();
        assert!(!skill.exists(), "{harness:?}");

        std::fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        sync_all_builtins_for_project(harness, root).unwrap();
        let skill = std::fs::read_to_string(skill).unwrap();
        assert!(skill.contains("cargo-fallow"), "{harness:?}");
    }
}

// ----------------------------------------------------------------------
// cas-cc8c: cross-harness required-capability parity (semantic).
//
// These normalize ONLY intentional differences — the twin-spelling per
// harness in REQUIRED_FACTORY_CAPABILITIES, and the tool-prefix that each
// harness legitimately uses — and FAIL on a genuine gap: a required
// capability/agent missing from a harness's own catalog, a referenced
// twin whose SKILL.md is absent, or a catalog leaking the wrong harness's
// MCP tool prefix.
// ----------------------------------------------------------------------

/// Every required capability resolves to a present `SKILL.md` in each
/// harness's OWN catalog (not by inheriting another harness's home). This is
/// the load-bearing cas-cc8c assertion: adding cas-search/brainstorm/ideate
/// to Grok is what makes this pass for `SupervisorCli::Grok`.
#[test]
fn test_required_capabilities_resolved_by_every_harness() {
    for harness in [
        SupervisorCli::Claude,
        SupervisorCli::Codex,
        SupervisorCli::Grok,
        SupervisorCli::OpenCode,
    ] {
        let catalog = skill_catalog_for_harness(harness);
        for cap in REQUIRED_FACTORY_CAPABILITIES {
            let Some(dir) = required_dir_for(cap, harness) else {
                continue; // intentional exemption (guarded by the note test)
            };
            let skill_md = format!("{dir}/SKILL.md");
            assert!(
                catalog.iter().any(|b| b.path == skill_md),
                "{harness:?} catalog is missing required capability '{}' \
                     (expected twin at {skill_md}) — a factory {harness:?} session \
                     must resolve it from its own catalog, not by inheriting \
                     another harness's home directory",
                cap.id
            );
        }
    }
}

/// cas-20f2: every GENERAL-parity skill also resolves to a present `SKILL.md`
/// in each harness's own catalog — the operator-requested full parity. Grok
/// owns twins for session-learn, codemap, project-overview, fallow,
/// and cas-codex-exec rather than inheriting `~/.claude`.
#[test]
fn test_general_parity_capabilities_resolved_by_every_harness() {
    for harness in [
        SupervisorCli::Claude,
        SupervisorCli::Codex,
        SupervisorCli::Grok,
        SupervisorCli::OpenCode,
    ] {
        let catalog = skill_catalog_for_harness(harness);
        for cap in GENERAL_PARITY_CAPABILITIES {
            let Some(dir) = required_dir_for(cap, harness) else {
                continue; // documented runtime-prerequisite exemption
            };
            let skill_md = format!("{dir}/SKILL.md");
            assert!(
                catalog.iter().any(|b| b.path == skill_md),
                "{harness:?} catalog is missing general-parity skill '{}' \
                     (expected twin at {skill_md}) — full parity requires it to \
                     resolve from {harness:?}'s own catalog, not from ~/.claude",
                cap.id
            );
        }
    }
}

/// A capability may be exempt for a harness (`None`) only when it documents
/// why. Prevents silently dropping a required capability by nulling a field.
#[test]
fn test_required_capability_exemptions_are_documented() {
    for cap in REQUIRED_FACTORY_CAPABILITIES
        .iter()
        .chain(GENERAL_PARITY_CAPABILITIES.iter())
    {
        let has_none = cap.claude.is_none() || cap.codex.is_none() || cap.grok.is_none();
        if has_none {
            assert!(
                !cap.note.trim().is_empty(),
                "required capability '{}' exempts a harness (None) without a \
                     documented reason in `note`",
                cap.id
            );
        }
    }
}

/// Every required twin actually referenced by the manifest points at a real,
/// non-empty, `managed_by: cas` skill file — so "install missing" installs a
/// working skill and the overwrite gate will keep it fresh.
#[test]
fn test_required_capability_twins_are_managed_and_nonempty() {
    for harness in [
        SupervisorCli::Claude,
        SupervisorCli::Codex,
        SupervisorCli::Grok,
        SupervisorCli::OpenCode,
    ] {
        let catalog = skill_catalog_for_harness(harness);
        for cap in REQUIRED_FACTORY_CAPABILITIES {
            let Some(dir) = required_dir_for(cap, harness) else {
                continue;
            };
            let skill_md = format!("{dir}/SKILL.md");
            let file = catalog
                .iter()
                .find(|b| b.path == skill_md)
                .unwrap_or_else(|| panic!("{harness:?} missing {skill_md}"));
            assert!(
                file.content.len() > 40,
                "{harness:?} {skill_md} looks empty/stub"
            );
            assert!(
                is_managed_by_cas(file.content),
                "{harness:?} {skill_md} must carry `managed_by: cas` so sync can \
                     install/overwrite it"
            );
        }
    }
}

/// Required agent roles have equivalent coverage in each native format.
#[test]
fn test_required_agents_present_in_every_harness() {
    for harness in [
        SupervisorCli::Claude,
        SupervisorCli::Codex,
        SupervisorCli::Grok,
        SupervisorCli::OpenCode,
    ] {
        let catalog = agent_catalog_for_harness(harness);
        for agent in required_factory_agents_for(harness) {
            assert!(
                catalog.iter().any(|b| &b.path == agent),
                "{harness:?} agent catalog is missing required role {agent}"
            );
        }
    }
}

/// No catalog leaks a harness prefix into its tool-call guidance
/// (cas-cc8c AC-5, audit D1). Every catalog, Claude's included, names
/// tools by bare name; the only prefixed spellings are the naming line
/// and generated agent `tools:` allowlists.
#[test]
fn test_tailored_catalogs_never_leak_foreign_tool_prefix() {
    for harness in [
        SupervisorCli::Claude,
        SupervisorCli::Codex,
        SupervisorCli::Grok,
        SupervisorCli::OpenCode,
    ] {
        for b in skill_catalog_for_harness(harness)
            .iter()
            .chain(agent_catalog_for_harness(harness).iter())
        {
            let offenders = unsanctioned_prefixed_tool_lines(b.content);
            assert!(
                offenders.is_empty(),
                "{harness:?} {} spells a harness prefix outside the naming rule: {offenders:?}",
                b.path
            );
        }
    }
    for b in opencode_builtin_agents() {
        for line in b.content.lines().filter(|l| l.starts_with("tools:")) {
            assert!(
                !line.contains("mcp__") && line.contains("cas_task"),
                "OpenCode {} tools: allowlist must use cas_",
                b.path
            );
        }
    }
}

#[test]
fn test_opencode_projection_has_required_catalog_and_cas_tool_names() {
    let skills = skill_catalog_for_harness(SupervisorCli::OpenCode);
    let agents = agent_catalog_for_harness(SupervisorCli::OpenCode);
    assert_eq!(skills.len(), BUILTIN_SKILLS.len());
    assert_eq!(agents.len(), BUILTIN_AGENTS.len());
    // Skill text is prefix-neutral, so OpenCode ships it unchanged; only the
    // agent `tools:` allowlist is respelled to `cas_<tool>`.
    let tracking = BUILTIN_SKILLS
        .iter()
        .find(|b| b.path == "skills/cas-task-tracking/SKILL.md")
        .unwrap();
    assert!(skills.iter().any(|b| {
        b.path == "skills/cas-task-tracking/SKILL.md" && b.content == tracking.content
    }));
    assert!(agents.iter().any(|b| {
        b.path == "agents/task-verifier.md" && b.content.contains("tools: Read, Grep, Glob, Bash, cas_task")
    }));
    assert!(required_dir_for(
        &REQUIRED_FACTORY_CAPABILITIES[0],
        SupervisorCli::OpenCode
    )
    .is_some());
}

/// Demo / AC-2 end-to-end: a fresh sync of EACH harness into an empty temp
/// tree installs every required-capability twin on disk — proving each
/// harness resolves the required factory checklist from its OWN directory,
/// with no other harness's home present. This is the executable form of the
/// task's demo ("initialize each harness and print the same required factory
/// capability checklist as PASS for Claude, Codex, and Grok").
#[test]
fn test_fresh_sync_installs_required_capabilities_for_every_harness() {
    use tempfile::tempdir;

    // OpenCode's catalog is projected into its generated primary-agent
    // config; it intentionally has no user-level skill tree to sync.
    for harness in [
        SupervisorCli::Claude,
        SupervisorCli::Codex,
        SupervisorCli::Grok,
    ] {
        let temp = tempdir().unwrap();
        let dir = temp.path().join("harness-home");
        std::fs::create_dir_all(&dir).unwrap();

        sync_all_builtins_for_harness(harness, &dir).unwrap();

        // Every required-factory AND general-parity capability must land on
        // disk from this harness's own catalog — no ~/.claude present.
        for cap in REQUIRED_FACTORY_CAPABILITIES
            .iter()
            .chain(GENERAL_PARITY_CAPABILITIES.iter())
        {
            let Some(rel) = required_dir_for(cap, harness) else {
                continue;
            };
            let on_disk = dir.join(rel).join("SKILL.md");
            assert!(
                on_disk.exists(),
                "{harness:?} fresh sync did not install capability \
                     '{}' at {} — the checklist would FAIL for {harness:?}",
                cap.id,
                on_disk.display()
            );
        }
        for agent in required_factory_agents_for(harness) {
            assert!(
                dir.join(agent).exists(),
                "{harness:?} fresh sync did not install required agent {agent}"
            );
        }
    }
}
