//! `footprint_watchdog` through the `cas` application: the CLI process wires
//! PTY launches into the footprint counter (`crate::init_process_accounting`).

use crate::footprint_budget::THREAD_COUNTS;
use std::time::Duration;

#[test]
fn every_counted_launch_records_one_spawn_not_construction_or_failure() {
    use crate::bounded_process::{AsyncCommand, Command, Deadline, run_command};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();

    fn echo() -> Command {
        #[cfg(unix)]
        let mut command = Command::new("sh");
        #[cfg(unix)]
        command.args(["-c", "printf 42"]);
        #[cfg(not(unix))]
        let mut command = Command::new("cmd");
        #[cfg(not(unix))]
        command.args(["/C", "echo 42"]);
        command
    }

    let count = || THREAD_COUNTS.with(|counts| counts.get().0);
    let before = count();
    let mut command = echo();
    assert_eq!(count(), before, "construction must not count");
    assert!(command.status().unwrap().success());
    assert_eq!(count(), before + 1);
    assert_eq!(
        String::from_utf8(command.output().unwrap().stdout)
            .unwrap()
            .trim()
            .parse::<u64>()
            .unwrap(),
        42
    );
    assert_eq!(count(), before + 2);
    assert!(command.spawn().unwrap().wait().unwrap().success());
    assert_eq!(count(), before + 3);

    let output = run_command(
        &mut echo(),
        Deadline::after(Duration::from_secs(30)),
        Duration::from_secs(30),
    )
    .unwrap();
    assert!(output.status.success());
    assert_eq!(
        count(),
        before + 4,
        "bounded launches must not double count"
    );

    let dir = tempfile::tempdir().unwrap();
    let capture = dir.path().join("stdout");
    command.stdout(std::fs::File::create(&capture).unwrap());
    assert!(
        command.output().unwrap().stdout.is_empty(),
        "std output must honor explicit stdout"
    );
    assert_eq!(
        std::fs::read_to_string(capture)
            .unwrap()
            .trim()
            .parse::<u64>()
            .unwrap(),
        42
    );
    assert_eq!(count(), before + 5);
    assert!(
        Command::new(dir.path().join("missing-program"))
            .spawn()
            .is_err()
    );
    assert_eq!(count(), before + 5, "failed launches must not count");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        assert!(
            AsyncCommand::new(dir.path().join("missing-program"))
                .spawn()
                .is_err()
        );
        let mut command = AsyncCommand::from(echo());
        assert_eq!(count(), before + 5, "conversion must not count");
        let status = command.status();
        assert_eq!(count(), before + 6, "Tokio status spawns before polling");
        assert!(status.await.unwrap().success());
        command.stdout(std::process::Stdio::null());
        let output = command.output();
        assert_eq!(count(), before + 7, "Tokio output spawns before polling");
        assert_eq!(
            String::from_utf8(output.await.unwrap().stdout)
                .unwrap()
                .trim()
                .parse::<u64>()
                .unwrap(),
            42,
            "Tokio output replaces explicit stdout"
        );
        assert!(command.spawn().unwrap().wait().await.unwrap().success());
    });
    assert_eq!(count(), before + 8, "N actual launches must increment by N");

    #[cfg(unix)]
    runtime.block_on(async {
        crate::init_process_accounting();
        let before_pty = count();
        let mut pty = cas_pty::Pty::spawn(
            "spawn-accounting",
            cas_pty::PtyConfig {
                command: "/bin/sh".into(),
                args: vec!["-c".into(), "exit 0".into()],
                ..cas_pty::PtyConfig::default()
            },
        ).unwrap();
        let after_pty = count();
        pty.kill_tree(true).await;
        assert_eq!(after_pty, before_pty + 1, "PTY launch must count once");
    });
}
