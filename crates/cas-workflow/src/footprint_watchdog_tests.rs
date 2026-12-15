use super::*;

fn hub_git_storm() -> Reading {
    Reading {
        metric: "process spawns",
        process: "`cas hub serve` (pid 4242)".into(),
        rate: "3600 processes/min".into(),
        budget: format!("{SPAWNS_PER_MIN} processes/min"),
    }
}

#[test]
fn an_over_budget_metric_alerts_once_after_ten_minutes_and_recovery_clears_it() {
    let mut state = State::default();
    let start = 1_800_000_000;
    let minute = |n: u64| start + n * 60;
    let mut alerts = Vec::new();
    for n in 0..=15 {
        for (metric, episode) in state.observe(minute(n), vec![hub_git_storm()]) {
            alerts.push((n, metric, episode));
        }
        if n == 9 {
            assert!(
                !doctor_text(&state, minute(n)).0,
                "nine minutes over budget is not yet an alert"
            );
        }
    }
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    let (at, metric, episode) = &alerts[0];
    assert_eq!(
        (*at, metric.as_str(), episode.since),
        (10, "process spawns", start)
    );
    let text = alert_text(metric, episode);
    assert!(
        text.contains("`cas hub serve` (pid 4242)") && text.contains("3600 processes/min"),
        "{text}"
    );
    let (over, doctor) = doctor_text(&state, minute(15));
    assert!(over && doctor.contains("pid 4242"), "{doctor}");

    assert!(state.observe(minute(16), Vec::new()).is_empty());
    let (over, doctor) = doctor_text(&state, minute(16));
    assert!(
        !over && doctor.starts_with("every sampled metric within budget"),
        "{doctor}"
    );

    // A relapse within the hour shows in doctor but does not page again.
    for n in 17..=40 {
        assert!(
            state.observe(minute(n), vec![hub_git_storm()]).is_empty(),
            "minute {n}"
        );
    }
    assert!(doctor_text(&state, minute(40)).0);
}

#[test]
fn a_process_whose_cassy_parent_exits_is_an_orphan() {
    let process = |ppid, cpu_secs, name: &str, label: &str| Process {
        ppid,
        cpu_secs,
        name: name.to_string(),
        label: label.to_string(),
    };
    let cas = process(1, 93_784.0, "cas", "/Application Support/cas hub serve");
    assert!(is_cassy(&cas));
    assert_eq!(
        label(100, &cas),
        "`/Application Support/cas hub serve` (pid 100)"
    );
    assert!(!is_cassy(&process(1, 0.0, "sh", "cas hub serve")));
    let before = HashMap::from([
        (1, process(0, 9.0, "init", "init")),
        (100, cas),
        (200, process(100, 1.5, "sh", "sh")),
        (300, process(200, 1.0, "python3", "python3")),
    ]);
    #[cfg(target_os = "linux")]
    {
        let parsed = parse_proc_stat(
            "200 (worker (loop)) S 100 0 0 0 0 0 0 0 0 0 100 50 0 0 0 0 0 0 1234",
            100.0,
        )
        .unwrap();
        assert_eq!(
            (
                parsed.ppid,
                parsed.cpu_secs,
                parsed.name.as_str(),
                parsed.label.as_str(),
            ),
            (100, 1.5, "worker (loop)", "worker (loop)")
        );
    }
    let mut state = State::default();
    assert!(state.orphans(&before).is_empty());

    let after = HashMap::from([
        (1, process(0, 9.0, "init", "init")),
        (300, process(1, 2.0, "python3", "python3")),
    ]);
    assert_eq!(
        state.orphans(&after),
        vec![(300, "python3".to_string(), 100)]
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_sample_costs_no_spawns_or_github_calls_and_one_write() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    let dir = tempfile::tempdir().unwrap();
    let gh = dir.path().join("gh");
    crate::test_paths::warm_stub(&gh, "#!/bin/sh\nprintf called > \"$0.called\"\nexit 1\n");
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    let table = process_table().expect("native process inventory is available");
    let me = &table[&std::process::id()];
    assert!(me.ppid > 0 && me.cpu_secs >= 0.0 && !me.name.is_empty() && !me.label.is_empty());

    let mut sampler = Sampler::new(dir.path().to_path_buf());
    let counts = || THREAD_COUNTS.with(std::cell::Cell::get);
    let before = counts();
    let start = 1_800_000_000;
    env.set("CAS_TEST_GH_BUDGET_NOW", start.to_string());
    sampler.sample(start);
    assert!(
        doctor_text(&sampler.state, start)
            .1
            .contains("GitHub core API unknown")
    );

    crate::gh_budget::remember(
        "rate_limit",
        br#"{"resources":{"core":{"limit":5000,"remaining":0,"reset":1800003600}}}"#,
    );
    let cache = std::fs::read_dir(dirs::home_dir().unwrap().join(".cas/gh-cache"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::File::options()
        .write(true)
        .open(&cache)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(601)))
        .unwrap();
    let mut alerts = Vec::new();
    for minute in 0..=11 {
        let now = start + minute * 60;
        env.set("CAS_TEST_GH_BUDGET_NOW", now.to_string());
        for (metric, episode) in sampler.sample(now) {
            if metric == "GitHub core API" {
                alerts.push((minute, episode));
            }
        }
        assert!(sampler.state.github_core_known);
        assert!(sampler.state.episodes.contains_key("GitHub core API"));
    }
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!((alerts[0].0, alerts[0].1.since), (10, start));

    crate::gh_budget::invalidate("rate_limit");
    sampler.sample(start + 12 * 60);
    assert!(!sampler.state.github_core_known);
    assert!(sampler.state.episodes["GitHub core API"].alerted);
    assert!(
        doctor_text(&sampler.state, start + 12 * 60)
            .1
            .contains("GitHub core API unknown")
    );
    crate::gh_budget::remember(
        "rate_limit",
        br#"{"resources":{"core":{"limit":5000,"remaining":0,"reset":1800003600}}}"#,
    );
    env.set("CAS_TEST_GH_BUDGET_NOW", (start + 3600).to_string());
    assert!(sampler.sample(start + 3600).iter().all(|(metric, _)| metric != "GitHub core API"));
    assert!(!sampler.state.github_core_known);
    assert!(sampler.state.episodes["GitHub core API"].alerted);

    crate::gh_budget::remember(
        "rate_limit",
        br#"{"resources":{"core":{"limit":5000,"remaining":5000,"reset":1800007200}}}"#,
    );
    sampler.sample(start + 3660);
    assert!(sampler.state.github_core_known);
    assert!(!sampler.state.episodes.contains_key("GitHub core API"));
    let after = counts();
    assert_eq!((after.0 - before.0, after.1 - before.1), (0, 16));
    assert_eq!(
        crate::gh_budget::usage(Duration::from_secs(3600), 0).total,
        0
    );
    assert!(
        !dir.path().join("gh.called").exists(),
        "sampling must never fetch a missing budget"
    );
    assert!(dir.path().join("state.json").is_file());
}
