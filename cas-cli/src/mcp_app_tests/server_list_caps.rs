//! MCP tests from `crates/cas-mcp-server/src/tools/service/server_ops_tests.rs` that need the `cas` application.

use crate::mcp::tools::service::server_ops::tests::record;
#[cfg(target_os = "linux")]
use crate::mcp::tools::service::server_ops::{ServerLiveness, render_server_line};
use rmcp::model::CallToolResult;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn cas_ced2_server_list_caps_running_and_excludes_unverified() {
    use crate::mcp::{CasCore, CasService};
    use rmcp::model::ContentBlock;

    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let service = CasService::new(CasCore::with_daemon(root.clone(), None, None), None);
    let pid = std::process::id();
    let starttime =
        crate::mcp::daemon::read_pid_starttime(pid).expect("current process fingerprint");
    for i in 0..25 {
        let mut server = record(&format!("live-{i}"), true);
        server.pid = pid;
        server.pgid = None;
        server.pid_starttime = Some(starttime);
        cas_sessions::server_registry::write_record(&root, &server).unwrap();
    }
    let mut unverified = record("unverified-server", true);
    unverified.pid = pid;
    unverified.pid_starttime = None;
    cas_sessions::server_registry::write_record(&root, &unverified).unwrap();
    let text = |result: CallToolResult| {
        result
            .content
            .into_iter()
            .filter_map(|c| match c {
                ContentBlock::Text(text) => Some(text.text),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let req = serde_json::from_value(serde_json::json!({"action": "server_list"})).unwrap();
    let listed = text(service.factory_server_list(req).await.unwrap());
    assert_eq!(
        listed.lines().filter(|line| line.starts_with("  ")).count(),
        20,
        "{listed}"
    );

    assert!(!listed.contains("unverified-server"), "{listed}");

    let req = serde_json::from_value(
        serde_json::json!({"action": "server_list", "status": "unverified"}),
    )
    .unwrap();
    let listed = text(service.factory_server_list(req).await.unwrap());
    assert!(listed.contains("unverified-server"), "{listed}");
    assert_eq!(
        listed.lines().filter(|line| line.starts_with("  ")).count(),
        1,
        "{listed}"
    );
}

/// cas-5a88: a real process at the record's pid with a live child, the host
/// state that made the listing test read "live descendants 1" on CI.
#[cfg(target_os = "linux")]
struct HostTreeAtPid(std::process::Child);

#[cfg(target_os = "linux")]
impl HostTreeAtPid {
    fn spawn() -> Self {
        let parent = crate::bounded_process::Command::new("sh")
            .args(["-c", "sleep 30 & wait"])
            .spawn()
            .expect("spawn sh");
        let mut probe = record("probe", true);
        probe.pid = parent.id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while cas_sessions::server_registry::live_descendant_count(&probe) == 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Self(parent)
    }
}

#[cfg(target_os = "linux")]
impl Drop for HostTreeAtPid {
    fn drop(&mut self) {
        let _ = crate::bounded_process::Command::new("pkill")
            .args(["-P", &self.0.id().to_string()])
            .status();
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// cas-5a88: the rendered descendant count is the caller's, never whatever
/// the host has at the record's pid.
#[cfg(target_os = "linux")]
#[test]
fn listing_ignores_the_host_process_tree_at_the_record_pid_cas_5a88() {
    let host = HostTreeAtPid::spawn();
    let mut adversarial = record("web", true);
    adversarial.pid = host.0.id();
    assert!(
        cas_sessions::server_registry::live_descendant_count(&adversarial) > 0,
        "fixture: the host has a live child at pid {}",
        adversarial.pid
    );
    let line = render_server_line(&adversarial, ServerLiveness::Live, &[5173], 0);
    let observed = render_server_line(&adversarial, ServerLiveness::Live, &[5173], 3);
    let gone = render_server_line(&adversarial, ServerLiveness::Gone, &[], 3);
    drop(host);

    assert_ne!(line, observed);
    assert_eq!(gone, render_server_line(&adversarial, ServerLiveness::Gone, &[], 0));
}
