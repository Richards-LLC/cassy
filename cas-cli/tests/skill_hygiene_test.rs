//! Contracts for the built-in skill hygiene wave (cas-6cba).

use std::fs;

use cas::builtins::sync_all_builtins_for_project;
use cas_mux::SupervisorCli;
use tempfile::TempDir;







#[test]
fn optional_stack_skills_follow_detection_and_explicit_enable() {
    for harness in [
        SupervisorCli::Claude,
        SupervisorCli::Codex,
        SupervisorCli::Grok,
        SupervisorCli::Agy,
    ] {
        let rust_project = TempDir::new().unwrap();
        fs::create_dir_all(rust_project.path().join(".cas")).unwrap();
        sync_all_builtins_for_project(harness, rust_project.path()).unwrap();
        let prefix = match harness {
            SupervisorCli::Claude => ".claude",
            SupervisorCli::Codex => ".codex",
            SupervisorCli::Grok => ".grok",
            SupervisorCli::Agy => ".agents",
            SupervisorCli::OpenCode => unreachable!(),
        };
        for skill in [
            "fallow",
            "cas-tdd",
            "cas-nuxt-playwright",
            "cas-frontend-engineering",
            "cas-technical-drawing",
        ] {
            assert!(
                !rust_project
                    .path()
                    .join(prefix)
                    .join("skills")
                    .join(skill)
                    .exists(),
                "{harness:?} default Rust project must omit {skill}"
            );
        }

        fs::write(
            rust_project.path().join("package.json"),
            r#"{"dependencies":{"nuxt":"^3.0.0"}}"#,
        )
        .unwrap();
        sync_all_builtins_for_project(harness, rust_project.path()).unwrap();
        assert!(
            rust_project
                .path()
                .join(prefix)
                .join("skills/fallow/SKILL.md")
                .is_file()
        );
        assert!(
            rust_project
                .path()
                .join(prefix)
                .join("skills/cas-frontend-engineering/SKILL.md")
                .is_file()
        );
        for omitted in ["cas-tdd", "cas-nuxt-playwright", "cas-technical-drawing"] {
            assert!(
                !rust_project
                    .path()
                    .join(prefix)
                    .join("skills")
                    .join(omitted)
                    .exists(),
                "{harness:?} frontend project must still omit {omitted}"
            );
        }

        let explicit_project = TempDir::new().unwrap();
        fs::create_dir_all(explicit_project.path().join(".cas")).unwrap();
        fs::write(
            explicit_project.path().join(".cas/config.toml"),
            "[skills]\noptional = [\"fallow\", \"cas-frontend-engineering\", \"cas-technical-drawing\"]\n",
        )
        .unwrap();
        sync_all_builtins_for_project(harness, explicit_project.path()).unwrap();
        for opted_in in ["fallow", "cas-frontend-engineering", "cas-technical-drawing"] {
            assert!(
                explicit_project
                    .path()
                    .join(prefix)
                    .join("skills")
                    .join(opted_in)
                    .join("SKILL.md")
                    .is_file(),
                "{harness:?} explicit opt-in must install {opted_in}"
            );
        }
        for retired in ["cas-tdd", "cas-nuxt-playwright"] {
            assert!(
                !explicit_project
                    .path()
                    .join(prefix)
                    .join("skills")
                    .join(retired)
                    .exists(),
                "{harness:?} retired {retired} must not install"
            );
        }
    }
}

/// cas-5e54: cas-playwright-debug is an optional stack skill selected by a
/// Playwright Test dependency, a playwright config file, or explicit opt-in.
#[test]
fn playwright_debug_is_selected_by_playwright_detection() {
    let installed = |root: &std::path::Path| {
        sync_all_builtins_for_project(SupervisorCli::Claude, root).unwrap();
        root.join(".claude/skills/cas-playwright-debug/SKILL.md")
            .is_file()
    };

    let plain = TempDir::new().unwrap();
    fs::create_dir_all(plain.path().join(".cas")).unwrap();
    fs::write(
        plain.path().join("package.json"),
        r#"{"dependencies":{"vite":"^9.99.0"}}"#,
    )
    .unwrap();
    assert!(!installed(plain.path()), "no Playwright, no skill");

    let dependency = TempDir::new().unwrap();
    fs::create_dir_all(dependency.path().join(".cas")).unwrap();
    fs::write(
        dependency.path().join("package.json"),
        r#"{"devDependencies":{"@playwright/test":"^1.63.0"}}"#,
    )
    .unwrap();
    assert!(installed(dependency.path()), "@playwright/test selects it");

    let config_only = TempDir::new().unwrap();
    fs::create_dir_all(config_only.path().join(".cas")).unwrap();
    fs::write(config_only.path().join("playwright.config.ts"), "").unwrap();
    assert!(
        installed(config_only.path()),
        "playwright.config.ts selects it"
    );

    let explicit = TempDir::new().unwrap();
    fs::create_dir_all(explicit.path().join(".cas")).unwrap();
    fs::write(
        explicit.path().join(".cas/config.toml"),
        "[skills]\noptional = [\"playwright-debug\"]\n",
    )
    .unwrap();
    assert!(installed(explicit.path()), "explicit opt-in selects it");
}
