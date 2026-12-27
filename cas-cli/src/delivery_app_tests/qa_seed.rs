//! `qa_seed` through the `cas` application: `cas qa journeys --seed`,
//! `--merge`, `--check` and `--status` run the real CLI.
use crate::bounded_process::Command;
use crate::ops::qa_workflow_hooks::test_hooks::QaTestHooks;
use crate::qa_ledger::Application;
use crate::qa_registry;
use crate::test_env_guard::TestEnvGuard;
use std::{fs, path::Path};

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}
fn write(repo: &Path, path: &str, text: &str) {
    let path = repo.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}
fn journeys(flags: &[&str]) -> anyhow::Result<()> {
    let args = ["cas", "qa", "journeys"]
        .into_iter()
        .chain(flags.iter().copied());
    Application.run_cli(args)
}

#[test]
fn qa_seed_fixture_passes_check_and_owns_every_surface() {
    let mut env = TestEnvGuard::temp_home();
    let repo = env.home().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--initial-branch=main"]);
    write(
        &repo,
        "src/pages/signup.vue",
        "<template>Sign up</template>",
    );
    write(
        &repo,
        "web/app/account/page.tsx",
        "export default function Page() {}",
    );
    write(&repo, "src/routes/+page.svelte", "<h1>Home</h1>");
    write(
        &repo,
        "api/accounts.controller.ts",
        "@Controller('accounts')\nclass Accounts {\n@Get(':id') find() {}\n@Post() create() {}\n}\n@Controller()\nclass Root {\n@Get('root') root() {}\n}",
    );
    write(
        &repo,
        "server/routes.ts",
        "router.get('/health', handler);\napp.post('/login', handler);\nRouter::new().route(\"/ready\", get(ready));",
    );
    write(
        &repo,
        "src/components/Button.tsx",
        "export const Button = () => null;",
    );
    write(
        &repo,
        "PRODUCT_OVERVIEW.md",
        "# Product\n## User flows\n### Create account\nStart at `/signup` to create an account.\n### Invite teammate\nAvailable after onboarding.\n",
    );
    write(
        &repo,
        ".claude/CODEMAP.md",
        "# Map\n- `src/` — Account interface\n- `api/` - Account API\n",
    );
    write(&repo, "styles/public.css", "body {}");
    write(&repo, "styles/private.css", "body {}");
    write(
        &repo,
        ".cas/config.toml",
        "[qa]\nuser_facing_paths = ['**/*.vue', '**/*.svelte', '**/*.tsx', '**/*.css', '!styles/private.css']\n",
    );
    git(&repo, &["add", "."]);
    env.set_current_dir(&repo);
    env.set("CAS_ROOT", repo.join(".cas"));
    journeys(&["--status", "--json"]).unwrap();
    assert!(!crate::qa_seed::status(&repo, &Default::default()).unwrap().present);
    journeys(&["--seed"]).unwrap();
    journeys(&["--check"]).unwrap();
    journeys(&["--status", "--json"]).unwrap();
    let coverage = crate::qa_seed::status(&repo, &Default::default()).unwrap();
    assert!(coverage.present && coverage.valid);
    assert!(coverage.seeded > 0 && coverage.unowned_surfaces.is_empty());
    let registry = qa_registry::load(&repo.join(qa_registry::DEFAULT_PATH)).unwrap();
    assert!(registry.journeys.iter().all(|j| j.seeded));
    for url in [
        "/signup",
        "/account",
        "/",
        "/accounts/:id",
        "/accounts",
        "/health",
        "/login",
        "/ready",
        "/root",
    ] {
        assert!(
            registry
                .journeys
                .iter()
                .any(|j| j.entry.as_ref().is_some_and(|e| e.url == url)),
            "missing route {url}"
        );
    }
    assert!(
        registry.journeys.iter().any(|j| j.id == "create-account"
            && j.entry.as_ref().is_some_and(|e| e.url == "/signup"))
    );
    assert!(
        registry
            .journeys
            .iter()
            .any(|j| j.id == "invite-teammate" && j.status == "dark")
    );
    assert!(
        registry
            .owner_groups
            .values()
            .any(|g| g.description == "Account interface" && g.globs == ["src/**"])
    );
    for file in [
        "src/pages/signup.vue",
        "web/app/account/page.tsx",
        "src/routes/+page.svelte",
        "api/accounts.controller.ts",
        "server/routes.ts",
        "src/components/Button.tsx",
        "styles/public.css",
    ] {
        assert!(
            qa_registry::matches_path(registry.effective_surfaces(&Default::default()), file),
            "missing surface {file}"
        );
        assert!(
            registry
                .journeys
                .iter()
                .any(|j| qa_registry::matches_path(registry.owner_globs(j), file)),
            "unowned {file}"
        );
    }
    assert!(!qa_registry::matches_path(
        registry.effective_surfaces(&Default::default()),
        "styles/private.css"
    ));
    let bytes = fs::read(repo.join(qa_registry::DEFAULT_PATH)).unwrap();
    assert!(
        journeys(&["--seed"]).is_err(),
        "must refuse overwriting a registry"
    );
    assert_eq!(
        fs::read(repo.join(qa_registry::DEFAULT_PATH)).unwrap(),
        bytes
    );
}

#[test]
fn qa_seed_merge_adds_route_without_rewriting_curated_entry() {
    let mut env = TestEnvGuard::temp_home();
    let repo = env.home().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--initial-branch=main"]);
    write(&repo, "pages/signup.vue", "<template>Signup</template>");
    let curated = "version: 1\nupdated: '2026-10-20'\nsurfaces: ['pages/**']\njourneys:\n  # Keep this hand-curated entry, including its formatting.\n  - id: curated-signup\n    status: live\n    name: 'Create an account'\n    entry: {url: /signup, trigger: Join}\n    owners: ['pages/signup.vue', 'components/**']\n    steps: [Join, Confirm]\n    invariants: [ACCOUNT]\n    traffic: {share_pct: 70, basis: new accounts}\ninvariants:\n  ACCOUNT: {statement: Account exists, check: Read account}\n";
    write(
        &repo,
        "components/Shared.tsx",
        "export const Shared = () => null;",
    );
    write(&repo, qa_registry::DEFAULT_PATH, curated);
    git(&repo, &["add", "."]);
    env.set_current_dir(&repo);
    write(&repo, "pages/settings.vue", "<template>Settings</template>");
    git(&repo, &["add", "."]);
    journeys(&["--seed", "--merge"]).unwrap();
    journeys(&["--check"]).unwrap();
    let merged = fs::read_to_string(repo.join(qa_registry::DEFAULT_PATH)).unwrap();
    let registry = qa_registry::parse(&merged).unwrap();
    assert_eq!(registry.journeys.len(), 2);
    let original_entry = curated
        .split("journeys:\n")
        .nth(1)
        .unwrap()
        .split("\ninvariants:\n")
        .next()
        .unwrap();
    assert!(
        merged.contains(original_entry),
        "curated entry bytes changed"
    );
    assert_eq!(registry.journeys[0].id, "curated-signup");
    assert_eq!(
        registry.journeys[0].traffic.as_ref().unwrap().share_pct,
        Some(70.0)
    );
    assert!(
        registry
            .journeys
            .iter()
            .any(|j| j.seeded && j.entry.as_ref().is_some_and(|e| e.url == "/settings"))
    );
    journeys(&["--seed", "--merge"]).unwrap();
    assert_eq!(
        fs::read_to_string(repo.join(qa_registry::DEFAULT_PATH)).unwrap(),
        merged,
        "merge must be idempotent"
    );
}

#[test]
fn qa_journeys_lane_check_passes_an_unowned_surface_and_fails_a_broken_registry() {
    let mut env = TestEnvGuard::temp_home();
    let repo = env.home().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--initial-branch=main"]);
    let commit = |path: &str, text: &str| {
        write(&repo, path, text);
        git(&repo, &["add", path]);
        git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.test",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "fixture",
            ],
        );
        git(&repo, &["rev-parse", "HEAD"])
    };
    let registry = "version: 1\nupdated: '2026-10-21'\nenforce: enforce\nsurfaces: ['src/pages/**']\ninvariants:\n  INV: {statement: Arrived, check: Read state}\njourneys:\n  - id: signup\n    status: live\n    seeded: true\n    entry: {url: /signup, trigger: Open}\n    owners: ['src/pages/signup.ts']\n";
    commit("src/pages/signup.ts", "signup");
    let base = commit(qa_registry::DEFAULT_PATH, registry);
    env.set_current_dir(&repo);

    let unowned = commit("src/pages/email.ts", "new entry");
    let upkeep =
        crate::qa_upkeep::for_diff(&repo, &Default::default(), &base, &unowned).unwrap();
    assert!(
        upkeep.findings.iter().any(|f| f.detail.contains("src/pages/email.ts")),
        "{upkeep:?}"
    );
    journeys(&["--check", "--base", &base]).unwrap();

    commit(
        qa_registry::DEFAULT_PATH,
        &registry.replace(
            "invariants:",
            "bug_families:\n  ghost: {title: Ghost, journeys: [missing]}\ninvariants:",
        ),
    );
    assert!(journeys(&["--check", "--base", &base]).is_err());
}
