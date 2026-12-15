//! The scratch delivery fixture the QA evidence tests share: this crate's
//! own tests and `cas`'s application-bound QA evidence tests include it.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::bounded_process::Command;
use crate::qa_evidence::{BundleReceipt, EvidenceContext, EvidenceRefusal, validate_bundle};

/// A scratch repo with one delivery commit and a task artifacts dir.
pub(super) struct Fixture {
    pub(super) _tmp: tempfile::TempDir,
    pub(super) repo: PathBuf,
    pub(super) task_dir: PathBuf,
    pub(super) head: String,
}

pub(super) const TASK: &str = "cas-test";

pub(super) fn git_ok(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Commit with a committer date `secs_ago` seconds in the past.
pub(super) fn commit(repo: &Path, name: &str, secs_ago: i64) -> String {
    std::fs::write(repo.join(name), name).unwrap();
    git_ok(repo, &["add", name]);
    let date = format!("@{} +0000", chrono::Utc::now().timestamp() - secs_ago);
    let output = Command::new("git")
        .args(["commit", "-q", "-m", name])
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .unwrap();
    assert!(output.status.success());
    git_ok(repo, &["rev-parse", "HEAD"])
}

pub(super) fn trace_zip(path: &Path, events: &[&str]) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file("test.trace", options).unwrap();
    writer.write_all(events.join("\n").as_bytes()).unwrap();
    writer.finish().unwrap();
}

pub(super) const PASSING: [&str; 4] = [
    r#"{"type":"before","callId":"expect@1","method":"expect","title":"Expect \"toHaveText\""}"#,
    r#"{"type":"after","callId":"expect@1","endTime":2}"#,
    r#"{"type":"before","callId":"pw:api@2","method":"pw:api","title":"Click"}"#,
    r#"{"type":"after","callId":"pw:api@2","endTime":3}"#,
];

impl Fixture {
    pub(super) fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q"]);
        let head = commit(&repo, "app.ts", 120);
        let task_dir = tmp.path().join("artifacts").join(TASK);
        std::fs::create_dir_all(&task_dir).unwrap();
        Self {
            _tmp: tmp,
            repo,
            task_dir,
            head,
        }
    }

    pub(super) fn bundle_dir(&self) -> PathBuf {
        self.task_dir.join("qa")
    }

    /// Write a complete, valid bundle and return its manifest path.
    pub(super) fn write_bundle(&self, edit: impl FnOnce(&mut serde_json::Value)) -> PathBuf {
        let dir = self.bundle_dir();
        std::fs::create_dir_all(dir.join("visual-qa")).unwrap();
        trace_zip(&dir.join("trace.zip"), &PASSING);
        let files = [
            (
                "trace-actions.txt",
                "   1. 0:00.1  Expect \"toHaveText\"   2ms\n",
            ),
            ("receipt.webm", "webm"),
            ("final.aria.yml", "- heading \"x\""),
            ("final.aria.json", "{}"),
            ("M01.png", "png"),
            ("visual-qa/app-light-desktop.png", "png"),
            ("visual-qa/app-light-phone.png", "png"),
            ("visual-qa/app-dark-desktop.png", "png"),
            ("visual-qa/app-dark-phone.png", "png"),
            ("visual-qa/visual-qa.md", "# Visual QA — PASS\n"),
            ("visual-qa.stdout", "rendered 4\nPASS\n"),
            (
                "critique.md",
                "| Dimension | Score |\nScored by t on 2026-09-23\n",
            ),
            ("a11y-forced-colors.png", "png"),
            ("a11y-reduced-motion.png", "png"),
            ("a11y-contrast-more.png", "png"),
        ];
        for (name, body) in files {
            std::fs::write(dir.join(name), body).unwrap();
        }
        write_visual_qa_report(&dir, "PASS", chrono::Utc::now(), "http://127.0.0.1:4173/");
        let mut manifest = serde_json::json!({
            "schema": 1,
            "task_id": TASK,
            "producer": "cas-qa-craft",
            "head_sha": self.head,
            "build_url": "http://127.0.0.1:4173/",
            "playwright_version": "1.63.0",
            "created_at": chrono::Utc::now().to_rfc3339(),
            "visual_change": true,
            "visual_qa_status": "pass",
            "files": {
                "trace": "trace.zip",
                "trace_actions": "trace-actions.txt",
                "receipt": "receipt.webm",
                "aria_yaml": "final.aria.yml",
                "aria_json": "final.aria.json",
                "cells": ["M01.png"],
                "a11y": ["a11y-forced-colors.png", "a11y-reduced-motion.png", "a11y-contrast-more.png"],
                "polish_screenshots": [
                    "visual-qa/app-light-desktop.png", "visual-qa/app-light-phone.png",
                    "visual-qa/app-dark-desktop.png", "visual-qa/app-dark-phone.png"
                ],
                "visual_qa": "visual-qa/visual-qa.md",
                "visual_qa_json": "visual-qa/visual-qa.json",
                "visual_qa_stdout": "visual-qa.stdout",
                "critique": "critique.md"
            },
            "critique_score": {"distinctiveness": 4, "fit": 4, "hierarchy": 4, "craft": 4, "accessibility": 5}
        });
        edit(&mut manifest);
        let path = dir.join("bundle.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
        path
    }

    pub(super) fn notes(&self) -> String {
        format!(
            "[2026-09-23 17:00] 🧪 PLATFORM_PROOF qa-bundle: {}/qa/bundle.json",
            self.task_dir.display()
        )
    }

    pub(super) fn validate(&self, notes: &str) -> Result<BundleReceipt, EvidenceRefusal> {
        validate_bundle(&EvidenceContext {
            task_id: TASK,
            task_artifacts_dir: &self.task_dir,
            repo: &self.repo,
            delivered_head: &self.head,
            notes,
            deployed_origins: &[], capture_configured: false, rebind_scope: None,
        })
    }
}

/// The report `scripts/visual-qa.mjs --strict` writes for one run.
pub(super) fn write_visual_qa_report(
    bundle_dir: &Path,
    status: &str,
    generated: chrono::DateTime<chrono::Utc>,
    url: &str,
) {
    std::fs::write(
        bundle_dir.join("visual-qa/visual-qa.json"),
        serde_json::json!({
            "status": status,
            "strict": true,
            "generatedAt": generated.to_rfc3339(),
            "urls": [url],
            "findings": []
        })
        .to_string(),
    )
    .unwrap();
}
