//! cas-c24e: calls are counted by caller and class, and one rate-limit
//! response holds every later call off GitHub until the backoff expires.
use super::*;
use crate::bounded_process::{Deadline, run_command};
use crate::test_env_guard::TestEnvGuard;

fn gh(stub: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(stub);
    command.args(args);
    run_command(&mut command, Deadline::after(Duration::from_secs(5)), Duration::from_secs(5)).unwrap()
}

#[cfg(unix)]
#[test]
fn a_rate_limit_backs_off_every_gh_call_and_calls_are_counted_by_caller_cas_c24e() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    let dir = tempfile::tempdir().unwrap();
    let stub = dir.path().join("gh");
    let calls = dir.path().join("calls");
    crate::test_paths::warm_stub(
        &stub,
        &format!(
            "#!/bin/sh\necho \"$1\" >> '{}'\ncase \"$2\" in graphql) echo 'GraphQL: API rate limit already exceeded for user ID 1.' >&2; exit 1 ;; view) echo 'body: our rate limit docs'; echo 'not found' >&2; exit 1 ;; esac\necho '{{}}'\n",
            calls.display()
        ),
    );
    let sent = || std::fs::read_to_string(&calls).unwrap_or_default().lines().count();

    assert!(gh(&stub, &["api", "-X", "GET", "repos/o/r/commits/0123456789abcdef/check-runs", "-F", "per_page=100"]).status.success());
    assert!(!gh(&stub, &["issue", "view", "7"]).status.success());
    assert!(backoff_remaining().is_none(), "only GitHub's refusal on stderr backs off, never a body");
    let query = "query=query($owner:String!){repository(owner:$owner){pullRequests(first:100){nodes{number}}}}";
    assert!(!gh(&stub, &["api", "graphql", "-f", query]).status.success());
    assert!(backoff_remaining().is_some_and(|left| left > Duration::from_secs(60)));

    let held = gh(&stub, &["pr", "list", "--head", "factory/x"]);
    assert!(local_refusal(&held).is_some());

    assert_eq!(sent(), 4, "a call during backoff never reaches GitHub, only the reset read");
    assert!(gh(&stub, &["api", "rate_limit"]).status.success(), "the free rate-limit read still runs");

    set_backoff(Duration::ZERO);
    assert!(gh(&stub, &["pr", "list", "--head", "factory/x"]).status.success());
    assert_eq!(sent(), 6);

    let usage = usage(Duration::from_secs(3600), 10);
    assert_eq!((usage.total, usage.graphql, usage.refused), (6, 3, 1));
    // cas-2c0b8: the by-agent line counts the agents it leaves out.
    let agents = (0..10).map(|n| (format!("agent-{n}"), 10 - n)).collect();
    let busy = Usage { total: 55, graphql: 0, refused: 0, not_modified: 0, top: Vec::new(), agents };
    assert_eq!(by_agent(&busy), "by agent: agent-0 10, agent-1 9, agent-2 8, agent-3 7, agent-4 6, agent-5 5, agent-6 4, agent-7 3, +2 more");
    let classes: Vec<&str> = usage.top.iter().map(|(_, class, _)| class.as_str()).collect();
    for class in ["api repos/:repo/commits/:id/check-runs", "api graphql repository.pullRequests", "pr list", "api rate_limit"] {
        assert!(classes.contains(&class), "{class} in {classes:?}");
    }
    assert!(
        usage.top.iter().all(|(caller, class, _)| caller.starts_with("gh_budget_tests.rs:")
            || (class == "api rate_limit" && caller.starts_with("gh_budget.rs:"))),
        "{:?}",
        usage.top
    );
}

#[cfg(unix)]
#[test]
fn a_held_call_never_extends_the_backoff_and_a_real_limit_names_its_cause_cas_86d6() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    // cas-852b replay: core spent at 4:01 PM ET Dec 8, GitHub resets it at 4:08.
    let (spent_at, reset) = (1_796_763_660_u64, 1_796_764_138_u64);
    env.set("CAS_TEST_GH_BUDGET_NOW", spent_at.to_string());
    let dir = tempfile::tempdir().unwrap();
    let stub = dir.path().join("gh");
    let calls = dir.path().join("calls");
    crate::test_paths::warm_stub(
        &stub,
        &format!(
            "#!/bin/sh\necho \"$1\" >> '{}'\ncase \"$1 $2\" in issue*) echo 'You have exceeded a secondary rate limit.' >&2; exit 1 ;; 'api rate_limit') echo '{{\"resources\":{{\"core\":{{\"limit\":5000,\"remaining\":0,\"reset\":{reset}}}}}}}'; exit 0 ;; api*) echo 'API rate limit exceeded for user ID 1.' >&2; exit 1 ;; esac\necho '{{}}'\n",
            calls.display()
        ),
    );
    let sent = || std::fs::read_to_string(&calls).unwrap_or_default().lines().count();

    assert!(!gh(&stub, &["issue", "list"]).status.success());
    let first = backoff_cause().expect("a GitHub limit response names its cause");
    assert_eq!((first.limit, first.class.as_str()), (Limit::Secondary, "issue list"));
    assert!(first.caller.starts_with("gh_budget_tests.rs:"), "{first:?}");
    let until = read_stamp();

    for _ in 0..3 {
        let refusal = local_refusal(&gh(&stub, &["pr", "list"])).expect("a held call names the backoff");
        assert!(refusal.contains(&first.caller) && refusal.contains(&first.class), "{refusal}");
    }
    assert_eq!(sent(), 1, "a held call never reaches GitHub");
    assert_eq!(read_stamp(), until, "a held call leaves the deadline alone");
    assert_eq!(backoff_cause().as_ref(), Some(&first));

    set_backoff(Duration::ZERO);
    let triggered = local_refusal(&gh(&stub, &["api", "repos/o/r/commits/0123456789abcdef/check-runs"]))
        .expect("the limit response itself names the reset");
    assert!(triggered.starts_with("GitHub API quota exhausted until 4:08 PM ET"), "{triggered}");
    assert!(names_rate_limit(&triggered));
    let second = backoff_cause().expect("a later limit response is named in its own right");
    assert_eq!((second.limit, second.class.as_str()), (Limit::Core, "api repos/:repo/commits/:id/check-runs"));
    assert_eq!(sent(), 3, "the limit's reset is read from the free rate_limit endpoint");
    assert_eq!(backoff_remaining(), Some(Duration::from_secs(reset - spent_at)), "a spent quota holds until GitHub's reset");
    assert!(gh(&stub, &["repo", "view", "o/r", "--json", "nameWithOwner"]).status.success(), "a spent core quota leaves GraphQL reads");
    assert_eq!(sent(), 4);

    set_backoff(Duration::from_secs(100));
    assert!(backoff_cause().is_none(), "a stamp written without a cause is not blamed on the last one");

    let reset = now_secs() + 3600;
    let rate_limit = format!(r#"{{"resources":{{"core":{{"limit":5000,"remaining":0,"reset":{reset}}}}}}}"#);
    remember(RATE_LIMIT_KEY, rate_limit.as_bytes());
    let refusal = local_refusal(&gh(&stub, &["pr", "list"])).expect("a held call names the backoff");
    assert!(refusal.contains(&eastern_time(reset)), "{refusal}");
}

#[cfg(unix)]
#[test]
fn background_throttling_leaves_priority_capacity_and_provider_backoff_holds_both() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    let now = 1_000_u64;
    env.set("CAS_TEST_GH_BUDGET_NOW", now.to_string());
    let dir = tempfile::tempdir().unwrap();
    let stub = dir.path().join("gh");
    let calls = dir.path().join("calls");
    let provider_budget = BACKGROUND_BURST + 2;
    crate::test_paths::warm_stub(
        &stub,
        &format!(
            r#"#!/bin/sh
echo "$1" >> '{calls}'
if [ "$(wc -l < '{calls}')" -gt {provider_budget} ]; then
    echo 'You have exceeded a secondary rate limit.' >&2
    exit 1
fi
echo '{{}}'
"#,
            calls = calls.display(),
        ),
    );
    let sent = || std::fs::read_to_string(&calls).unwrap_or_default().lines().count();
    let poll = || {
        let _background = background();
        gh(&stub, &["api", "repos/o/r/actions/runs"])
    };

    for _ in 0..BACKGROUND_BURST {
        assert!(poll().status.success());
    }
    assert_eq!(poll().status.code(), Some(TEMPFAIL_EXIT));
    assert_eq!(sent() as u64, BACKGROUND_BURST);
    assert!(backoff_remaining().is_none());
    assert!(gh(&stub, &["repo", "view"]).status.success());
    assert!(gh(&stub, &["issue", "list"]).status.success());
    assert_eq!(sent() as u64, provider_budget);

    env.set("CAS_TEST_GH_BUDGET_NOW", (now + BACKGROUND_CALL_INTERVAL_SECS).to_string());
    assert_eq!(poll().status.code(), Some(TEMPFAIL_EXIT));
    assert!(backoff_cause().is_some_and(|cause| cause.limit == Limit::Secondary));
    env.set("CAS_TEST_GH_BUDGET_NOW", (now + 2 * BACKGROUND_CALL_INTERVAL_SECS).to_string());
    assert_eq!(poll().status.code(), Some(TEMPFAIL_EXIT));
    assert_eq!(gh(&stub, &["repo", "view"]).status.code(), Some(TEMPFAIL_EXIT));
    assert_eq!(sent() as u64, provider_budget + 1);
    let usage = usage(Duration::from_secs(60), 10);
    assert_eq!((usage.total, usage.refused), (sent(), 3));
}

#[cfg(unix)]
#[test]
fn an_anonymous_graphql_refusal_holds_nothing_and_authenticated_rest_still_runs_cas_5f03() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    // Prowl replay, Dec 15: `gh` held no credential, so GitHub answered the
    // GraphQL issue sync with its anonymous refusal while core showed 57/60.
    let now = 1_797_355_000_u64;
    env.set("CAS_TEST_GH_BUDGET_NOW", now.to_string());
    let dir = tempfile::tempdir().unwrap();
    let (stub, calls, auth) = (dir.path().join("gh"), dir.path().join("calls"), dir.path().join("AUTH"));
    let script = r#"#!/bin/sh
echo "$1 $2" >> '@CALLS@'
case "$1 $2" in
'api rate_limit')
    if [ -e '@AUTH@' ]; then
        echo '{"resources":{"core":{"limit":5000,"remaining":4990,"reset":@RESET@},"graphql":{"limit":5000,"remaining":0,"reset":@RESET@}}}'
    else
        echo '{"resources":{"core":{"limit":60,"remaining":57,"reset":@RESET@},"graphql":{"limit":0,"remaining":0,"reset":@RESET@}}}'
    fi
    exit 0 ;;
'api graphql') echo 'gh: API rate limit exceeded for 203.0.113.7. (HTTP 403)' >&2; exit 1 ;;
esac
echo '{"total_count":0,"check_runs":[]}'
"#;
    let script = script
        .replace("@CALLS@", &calls.display().to_string())
        .replace("@AUTH@", &auth.display().to_string())
        .replace("@RESET@", &(now + 1800).to_string());
    crate::test_paths::warm_stub(&stub, &script);
    let sent = || std::fs::read_to_string(&calls).unwrap_or_default().lines().count();
    let issues = "query=query{repository(owner:\"o\",name:\"r\"){issues(first:100){nodes{number}}}}";
    let check_runs = ["api", "repos/o/r/commits/0123456789abcdef/check-runs"];

    let refused = gh(&stub, &["api", "graphql", "-f", issues]);
    assert!(!refused.status.success());
    assert!(local_refusal(&refused).is_none(), "GitHub refused it, Cassy did not");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("GH_TOKEN") && !stderr.contains("203.0.113.7"), "{stderr}");
    assert!(!names_rate_limit(&stderr), "a missing credential is not a quota: {stderr}");
    assert_eq!((backoff_remaining(), backoff_cause()), (None, None), "an anonymous allowance arms no machine-wide hold");
    assert!(remembered_core_budget().is_none(), "the anonymous 57/60 is never named as the user's quota");
    assert!(gh(&stub, &check_runs).status.success());
    assert_eq!(sent(), 3, "REST CI still reaches GitHub");

    std::fs::write(&auth, "").unwrap();
    assert!(local_refusal(&gh(&stub, &["api", "graphql", "-f", issues])).is_some());
    let cause = backoff_cause().expect("an authenticated limit holds its own quota");
    assert_eq!((cause.limit, cause.class.as_str()), (Limit::GraphQl, "api graphql repository.issues"));
    assert!(gh(&stub, &check_runs).status.success(), "a spent GraphQL quota leaves REST CI");
    assert_eq!(sent(), 6);
}
