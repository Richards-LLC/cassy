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
        !over && doctor.starts_with("every metric within budget"),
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
    // Linux and macOS spell CPU time differently.
    let before = parse_ps(
        "  1     0 00:00:09 /sbin/init\n\
         100     1 1-02:03:04 /home/me/.local/bin/cas factory daemon\n\
         200   100 0:01.50 /bin/sh -c python3 loop.py\n\
         300   200 00:00:01 python3 loop.py\n",
    );
    assert_eq!(before[&100].cpu_secs, 93_784.0);
    assert_eq!(before[&200].cpu_secs, 1.5);
    let mut state = State::default();
    assert!(state.orphans(&before).is_empty());

    let after = parse_ps(
        "  1     0 00:00:09 /sbin/init\n\
         300     1 00:00:02 python3 loop.py\n",
    );
    assert_eq!(
        state.orphans(&after),
        vec![(300, "python3".to_string(), 100)]
    );
}

#[cfg(unix)]
#[test]
fn a_sample_costs_one_spawn_one_github_read_and_one_write() {
    let table = process_table().expect("ps lists processes");
    assert!(
        table.contains_key(&std::process::id()),
        "ps output parses on this platform"
    );

    let dir = tempfile::tempdir().unwrap();
    let mut sampler = Sampler::new(dir.path().to_path_buf());
    let counts = || THREAD_COUNTS.with(std::cell::Cell::get);
    let reads = std::cell::Cell::new(0);
    let before = counts();
    for n in 0..3 {
        sampler.sample(1_800_000_000 + n * 60, || {
            reads.set(reads.get() + 1);
            Some(CoreBudget {
                limit: 5000,
                remaining: 4000,
                reset: 1_800_003_600,
            })
        });
    }
    let after = counts();
    assert_eq!(
        (after.0 - before.0, reads.get(), after.1 - before.1),
        (3, 3, 3)
    );
    assert!(dir.path().join("state.json").is_file());
}
