//! cas-0cd56: agent-shell `gh` reads cost one listing until the runs change,
//! and a write or an unknown command is never answered from the cache.
use super::*;
use crate::test_env_guard::TestEnvGuard;

fn words(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_string).collect()
}

#[test]
fn only_gh_reads_are_cached_and_a_write_or_unknown_flag_runs_the_real_gh_cas_0cd56() {
    for read in [
        "api repos/o/r/commits/abc/check-runs",
        "api -X GET search/issues -f q=ci --jq .items",
        "run list --branch main --limit 5 --json status",
        "run list --workflow ci.yml",
        "run view 123 --json status,conclusion",
        "run view 123 --exit-status",
        "run watch 123 --exit-status",
    ] {
        assert!(plan(&words(read)).is_some(), "{read}");
    }
    for other in [
        "pr merge 5 --squash",
        "pr view 5",
        "run rerun 1",
        "api -X POST repos/o/r/issues -f title=x",
        "api repos/o/r/issues -f title=x",
        "api graphql -f query=x",
        "api --paginate repos/o/r/issues",
        "api repos/o/r/issues -H Accept:x",
        "run list --workflow CI",
        "run view 123 --log",
        "run view 123 --exit-status=1",
        "run view",
        "run watch",
    ] {
        assert_eq!(plan(&words(other)), None, "{other}");
    }
    assert_eq!(
        plan(&words("run list -R o/r --branch main")),
        Some(Plan::Run { probe: words("api -X GET repos/o/r/actions/runs -f per_page=20 -f branch=main"), repo: Some("o/r".into()), exit_status: false })
    );
    assert_eq!(
        plan(&words("run list -R o/r --workflow ci.yml")),
        Some(Plan::Run { probe: words("api -X GET repos/o/r/actions/workflows/ci.yml/runs -f per_page=20"), repo: Some("o/r".into()), exit_status: false })
    );
}

/// The Dec 8 incident: `until gh run list …; sleep 30` for ten minutes.
#[cfg(unix)]
#[test]
fn a_thirty_second_run_list_loop_costs_one_listing_until_the_runs_change_cas_0cd56() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    env.set("CAS_AGENT_NAME", "tender-test");
    let dir = env.home().join("gh");
    std::fs::create_dir_all(&dir).unwrap();
    let publish = |tag: &str, listing: &str| {
        std::fs::write(dir.join("tag"), tag).unwrap();
        std::fs::write(dir.join("runs.json"), r#"{"workflow_runs":[]}"#).unwrap();
        std::fs::write(dir.join("listing"), listing).unwrap();
    };
    std::fs::write(dir.join("code"), "0").unwrap();
    publish(r#"W/"r1""#, "in_progress\tCI\n");
    let gh = dir.join("gh");
    crate::test_paths::warm_stub(
        &gh,
        &r#"#!/bin/sh
echo "$*" >> 'DIR/calls.log'
tag=$(cat 'DIR/tag')
case "$1" in
api)
  case "$*" in *"If-None-Match: $tag"*) printf 'HTTP/2.0 304 Not Modified\nEtag: %s\n\n' "$tag"; echo 'gh: HTTP 304' >&2; exit 1 ;; esac
  printf 'HTTP/2.0 200 OK\nEtag: %s\n\n' "$tag"; cat 'DIR/runs.json' ;;
run) cat 'DIR/listing'; exit "$(cat 'DIR/code')" ;;
esac
"#
        .replace("DIR", &dir.display().to_string()),
    );
    let calls = || std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default().lines().count();
    let args = words("run list -R o/r --branch main");
    let read = plan(&args).unwrap();
    let key = key(&args, &read).unwrap();
    let poll = || answer(&gh, &args, &read, &key).unwrap();

    for _ in 0..20 {
        assert_eq!(poll(), b"in_progress\tCI\n");
    }
    assert_eq!(calls(), 21, "one probe and one listing, then nineteen probes");
    let spent = crate::gh_budget::usage(Duration::from_secs(3600), 10);
    assert_eq!((spent.total, spent.not_modified), (2, 19), "the 304s cost no quota");
    assert_eq!(spent.agents, [("tender-test".to_string(), 2)], "and the agent is charged for what it spent");

    publish(r#"W/"r2""#, "completed\tCI\n");
    assert_eq!(poll(), b"completed\tCI\n", "a changed run list is read again");
    assert_eq!(calls(), 23);

    // A failed run read with `--exit-status`: gh prints it and exits 1, and the stored answer keeps both.
    std::fs::write(dir.join("code"), "1").unwrap();
    let view = words("run view 7 -R o/r --exit-status");
    let viewed = plan(&view).unwrap();
    let view_key = super::key(&view, &viewed).unwrap();
    for _ in 0..2 {
        let body = answer(&gh, &view, &viewed, &view_key).unwrap();
        assert_eq!(reply(&viewed, &body), (&b"completed\tCI\n"[..], 1));
    }
    assert_eq!(calls(), 26, "one probe and one view, then one probe: the failed run is cached");
}

#[cfg(unix)]
#[test]
fn the_installed_shim_hands_gh_to_cas_and_runs_the_real_gh_without_it_cas_0cd56() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, real, cas) = (dir.path().join("bin"), dir.path().join("real"), dir.path().join("cas"));
    std::fs::create_dir(&real).unwrap();
    crate::test_paths::warm_stub(&real.join("gh"), "#!/bin/sh\necho \"real $*\"\n");
    crate::test_paths::warm_stub(&cas, "#!/bin/sh\necho \"cas $*\"\n");
    cas_pty::gh_shim::install_in(&bin, &cas).unwrap();
    let shim = || {
        let output = Command::new("sh")
            .arg(bin.join("gh"))
            .args(["run", "list"])
            .env("PATH", format!("{}:{}:/usr/bin:/bin", bin.display(), real.display()))
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };

    assert_eq!(shim(), "cas --internal-gh-shim run list\n");
    std::fs::remove_file(&cas).unwrap();
    assert_eq!(shim(), "real run list\n", "a gh never waits on a cas that is gone");
}
