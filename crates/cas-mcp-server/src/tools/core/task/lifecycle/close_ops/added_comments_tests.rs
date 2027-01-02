use super::*;

const MOVED: &str = "// narration that was already here\nfn old() {}\n";

fn commit(repo: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        std::fs::write(repo.join(path), text).unwrap();
    }
    git(repo, &["add", "-A"]).unwrap();
    git(
        repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "c",
        ],
    )
    .unwrap();
}

#[test]
fn only_comments_the_delivery_adds_are_listed() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]).unwrap();
    commit(
        repo,
        &[
            ("old.rs", MOVED),
            ("notes.sh", "#!/bin/sh\ncat <<'EOF'\n# Changelog\nEOF\n"),
        ],
    );
    git(repo, &["checkout", "-q", "-b", "work"]).unwrap();
    std::fs::remove_file(repo.join("old.rs")).unwrap();
    commit(
        repo,
        &[
            ("new.rs", MOVED),
            (
                "notes.sh",
                "#!/bin/sh\ncat <<'EOF'\n# Changelog\n\n## [Unreleased]\nEOF\n# print the notes\necho done\n",
            ),
            (
                "raw.rs",
                "const SOURCE: &str = r#\"\n// fixture text\n\"#;\n",
            ),
            (
                "tool.py",
                "#!/usr/bin/env python3\n\"\"\"\n# Usage\n\"\"\"\n# bump the counter\nprint(1)\n",
            ),
            (
                "web.test.ts",
                "// @vitest-environment jsdom\n\n/* first\n * second */\nexport const a = `\n// text\n`;\n",
            ),
        ],
    );

    let note = at_park(repo, "main", Some("work")).unwrap();

    let listed: Vec<&str> = note
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .collect();
    assert_eq!(
        listed,
        ["notes.sh:7", "tool.py:5", "web.test.ts:3-4"],
        "{note}"
    );
}
