//! `notifications` tests that need nothing from the `cas` application.

use crate::handlers::handlers_events::send_webhook_notification;
use crate::{HookInput, handle_notification};

#[test]
fn notification_webhook_sender_rejects_non_https() {
    if std::env::var_os("CAS_2E34_REFUSAL_CAPTURE").is_some() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let root = env.home().join(".cas");
        std::fs::write(root.join("config.toml"),
            "[notifications]\nenabled = true\non_idle_prompt = true\nwebhook_url = ' https://hooks.example.test/private-destination '\n"
        ).unwrap();
        handle_notification(&HookInput {
            hook_event_name: "idle_prompt".into(),
            ..Default::default()
        }, Some(&root)).unwrap();
        return;
    }
    let error = send_webhook_notification(
        "file:///dev/null",
        "notification text must not leave over HTTP",
    )
    .expect_err("non-HTTPS destinations must be rejected before sending")
    .to_string();

    let name = concat!(module_path!(), "::notification_webhook_sender_rejects_non_https");
    let name = name.strip_prefix("cas_hooks::").unwrap_or(name);
    let fakebin = tempfile::tempdir().unwrap();
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        for name in ["notify-send", "osascript"] {
            let program = fakebin.path().join(name);
            std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env("CAS_2E34_REFUSAL_CAPTURE", "1")
        .env("PATH", fakebin.path())
        .output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    crate::test_child::assert_passed(&stdout, name);
    let warning = String::from_utf8_lossy(&output.stderr);
    assert_eq!(warning.lines().filter(|line| line.contains("notifications.webhook_url")).count(), 1, "{warning:?}");

    assert!(warning.contains("notifications.webhook_url"), "{warning}");
    assert!(!warning.contains("private-destination"), "destination leaked: {warning}");
}
