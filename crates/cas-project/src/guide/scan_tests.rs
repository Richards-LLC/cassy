use super::*;
use std::fs;

const SECRET: &str = "sk_live_abcdefghij0123456789";

fn put(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, text).unwrap();
}

fn commit(root: &Path) {
    for args in [&["add", "-A"][..], &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "x"]] {
        assert!(Command::new("git").arg("-C").arg(root).args(args).status().unwrap().success());
    }
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for args in [&["init", "-q"][..], &["remote", "add", "origin", "git@github.com:Acme/shop.git"]] {
        assert!(Command::new("git").arg("-C").arg(root).args(args).status().unwrap().success());
    }
    put(root, ".github/workflows/release.yml", "name: Release\non:\n  push:\n    branches: [main]\njobs:\n  ios:\n    steps:\n      - run: |\n          # vercel deploy\n          eas submit --platform ios\n");
    put(root, "vercel.json", "{}");
    put(root, "apps/mobile/app.json", "{\n \"expo\": {\n  \"ios\": {\n   \"bundleIdentifier\": \"com.acme.shop\"\n  }\n }\n}");
    put(root, "android/app/build.gradle", "android {\n  applicationId \"com.acme.shop\"\n}\n");
    put(root, "vendor/dep/project.pbxproj", "PRODUCT_BUNDLE_IDENTIFIER = com.vendor.dep;\n");
    put(root, ".env.op", &format!("API_KEY={SECRET}\nDATABASE_URL=op://ps-shop-dev/db/url\n"));
    put(root, ".env.production", &format!("OTHER={SECRET}\n"));
    put(root, "src/main.ts", "connect(process.env.DATABASE_URL, process.env.API_KEY, process.env.NODE_ENV)\n");
    put(root, "docs/ship.md", "Run release.yml by hand.\n");
    put(root, "docs/rollback.md", "Promote the previous build.\n");
    put(root, "README.md", "Deploys use apps/web/vercel.json and frontend-release.yml.\n");
    put(root, "apps/web/README.md", "Web app.\n");
    commit(root);
    assert!(Command::new("git").arg("-C").arg(root).args(["branch", "feature/x"]).status().unwrap().success());
    dir
}

#[test]
fn landed_changes_surface_as_drift_on_the_next_read() {
    let dir = fixture();
    let root = dir.path();
    let links = [
        Link { title: "Ship", target: "https://github.com/acme/shop/blob/feature/x/docs/ship.md#steps" },
        Link { title: "Rollback", target: "docs/rollback.md" },
        Link { title: "Root readme", target: "README.md" },
        Link { title: "Web readme", target: "https://github.com/Acme/shop/blob/main/apps/web/README.md" },
        Link { title: "Elsewhere", target: "https://example.com/runbook" },
    ];

    let saved = scan(root).unwrap();
    assert_eq!(saved.repo.as_deref(), Some("Acme/shop"));
    assert_eq!(saved.workflows[0].triggers, ["push"]);
    let targets: Vec<_> = saved.targets.iter().map(|t| (t.kind, t.provider.as_deref(), t.status)).collect();
    assert_eq!(
        targets,
        [
            (TargetKind::Web, Some("vercel"), TargetStatus::Detected),
            (TargetKind::MobileIos, Some("eas"), TargetStatus::Detected),
            (TargetKind::MobileAndroid, None, TargetStatus::Uncertain),
        ]
    );
    let ids: Vec<_> = saved.identifiers.iter().map(|id| (id.label.as_str(), id.value.as_str())).collect();
    assert_eq!(ids, [("android_package", "com.acme.shop"), ("ios_bundle_id", "com.acme.shop")]);
    assert_eq!(drift(root, Some(&saved.files), &saved, &links), []);

    put(root, ".github/workflows/release.yml", &format!("name: {SECRET}\non: workflow_dispatch\njobs: {{}}\n"));
    put(root, "src/mail.ts", "send(process.env.MAIL_TOKEN)\n");
    put(root, "vercel.json", "{\"version\": 2}");
    fs::remove_file(root.join("docs/rollback.md")).unwrap();
    fs::remove_file(root.join("apps/web/README.md")).unwrap();
    commit(root);

    let now = scan(root).unwrap();
    let findings = drift(root, Some(&saved.files), &now, &links);
    let seen: Vec<_> = findings.iter().map(|f| (f.kind, f.subject.as_str(), f.evidence.as_deref())).collect();
    assert_eq!(
        seen,
        [
            (FindingKind::WorkflowChanged, ".github/workflows/release.yml", Some(".github/workflows/release.yml")),
            (FindingKind::DeployConfigChanged, "vercel.json", Some("vercel.json")),
            (FindingKind::EnvNameMissing, "MAIL_TOKEN", Some("src/mail.ts")),
            (FindingKind::LinkStale, "Ship", Some("docs/ship.md")),
            (FindingKind::LinkBroken, "Rollback", None),
            (FindingKind::LinkBroken, "Web readme", None),
        ]
    );
    let output = serde_json::to_string(&(&saved, &now, &findings)).unwrap();
    assert!(!output.contains(SECRET));
    assert!(!output.contains(root.to_str().unwrap()));
}

#[cfg(unix)]
#[test]
fn paths_out_of_the_checkout_are_not_read() {
    let dir = fixture();
    let outside = tempfile::tempdir().unwrap();
    put(outside.path(), "app.json", "\"bundleIdentifier\": \"com.outside.app\"");
    std::os::unix::fs::symlink(outside.path().join("app.json"), dir.path().join("app.json")).unwrap();
    commit(dir.path());

    let scan = scan(dir.path()).unwrap();
    assert!(!serde_json::to_string(&scan.identifiers).unwrap().contains("outside"));
    assert!(!scan.files.contains_key("app.json"));
    let escape = [Link { title: "Up", target: "../app.json" }];
    assert_eq!(drift(dir.path(), None, &scan, &escape)[0].kind, FindingKind::LinkBroken);
}
