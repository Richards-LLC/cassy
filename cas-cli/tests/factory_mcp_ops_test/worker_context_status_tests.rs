use super::*;

/// GH #889: near-limit context is actionable only for an idle Codex worker;
/// the status row must name the one-shot in-place recycle action and honor the
/// configured occupancy threshold.
#[tokio::test]
async fn test_worker_status_recommends_recycle_for_idle_near_limit_codex() {
    let codex_home = tempfile::tempdir().expect("codex home");
    let clone = tempfile::tempdir().expect("worker clone");
    let clone_path = clone.path().to_string_lossy().to_string();
    let rollout = codex_home
        .path()
        .join("sessions/2026/09/17/rollout-near-limit.jsonl");
    std::fs::create_dir_all(rollout.parent().expect("rollout parent"))
        .expect("create rollout directory");
    std::fs::write(
        &rollout,
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "session_meta",
                "payload": {"session_id": "near-limit-session", "cwd": clone_path}
            }),
            serde_json::json!({
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "last_token_usage": {"input_tokens": 850_000},
                        "model_context_window": 1_000_000
                    }
                }
            })
        ),
    )
    .expect("write rollout");
    let env = FactoryTestEnv::new();
    std::fs::write(
        env.cas_root.join("config.toml"),
        "[factory]\ncontext_recycle_threshold_percent = 80\n",
    )
    .expect("write factory config");

    let mut worker = Agent::new("near-limit-session".to_string(), "near-limit-codex".to_string());
    worker.role = AgentRole::Worker;
    worker
        .metadata
        .insert("worker_cli".to_string(), "codex".to_string());
    worker.metadata.insert("clone_path".to_string(), clone_path);
    worker.metadata.insert(
        "worker_account_dir".to_string(),
        codex_home.path().to_string_lossy().to_string(),
    );
    env.agent_store().register(&worker).expect("register worker");

    let text = get_text(
        &env.service
            .factory_request(Parameters(factory_req("worker_status")))
            .await
            .expect("worker_status should succeed"),
    );
    let row = worker_status_block(&text, "near-limit-codex").expect("worker row");
    assert!(row.contains("context: near-limit"), "{row}");
    assert!(row.contains("RECYCLE RECOMMENDED"), "{row}");
    assert!(row.contains("action=recycle_worker target=near-limit-codex"), "{row}");
}

/// cas-8832: worker_status context display must agree with
/// `worker_lifecycle::checkpoint_decision` across configured thresholds (60%,
/// default 80%, 90%), rearmed/unarmed restarts, unknown windows, and leave
/// supervisor budget rules distinct.
#[tokio::test]
async fn test_worker_status_context_agrees_with_configured_checkpoint_and_rearm_cas_8832() {
    use cas::config::Config;
    use cas::supervisor_auto_clear::{ContextOccupancy, context_budget};
    use cas::worker_lifecycle::{CheckpointDecision, checkpoint_decision, reconcile_context};

    let codex_home = tempfile::tempdir().expect("codex home");
    let clone = tempfile::tempdir().expect("worker clone");
    let clone_path = clone.path().to_string_lossy().to_string();
    let rollout = codex_home
        .path()
        .join("sessions/2026/09/17/rollout-cas-8832.jsonl");
    std::fs::create_dir_all(rollout.parent().expect("rollout parent"))
        .expect("create rollout directory");

    let write_rollout = |session_id: &str, input_tokens: u64, window: Option<u64>| {
        let mut info = serde_json::json!({
            "last_token_usage": {"input_tokens": input_tokens}
        });
        if let Some(window) = window {
            info["model_context_window"] = serde_json::json!(window);
        }
        std::fs::write(
            &rollout,
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "type": "session_meta",
                    "payload": {"session_id": session_id, "cwd": clone_path}
                }),
                serde_json::json!({
                    "type": "event_msg",
                    "payload": {"type": "token_count", "info": info}
                })
            ),
        )
        .expect("write rollout");
    };

    let env = FactoryTestEnv::new();

    let make_worker = |id: &str| {
        let mut worker = Agent::new(id.to_string(), "ctx-codex".to_string());
        worker.role = AgentRole::Worker;
        worker.factory_session = Some("ctx-factory".to_string());
        worker.metadata.insert("worker_cli".to_string(), "codex".to_string());
        worker.metadata.insert("clone_path".to_string(), clone_path.clone());
        worker.metadata.insert(
            "worker_account_dir".to_string(),
            codex_home.path().to_string_lossy().to_string(),
        );
        worker
    };

    let worker_v1 = make_worker("ctx-session-1");
    env.agent_store().register(&worker_v1).expect("register worker");

    let status_row = || async {
        let text = get_text(
            &env.service
                .factory_request(Parameters(factory_req("worker_status")))
                .await
                .expect("worker_status should succeed"),
        );
        worker_status_block(&text, "ctx-codex")
            .expect("worker row")
            .to_string()
    };

    // Configured 60%, default 80%, and 90% cases on a 1M window.
    for (config_toml, percent, input, band, limit_k, recycle) in [
        ("", 80u8, 400_000u64, "ok", 800u64, false),
        ("", 80, 650_000, "approaching", 800, false),
        ("", 80, 850_000, "near-limit", 800, true),
        ("[factory]\ncontext_recycle_threshold_percent = 60\n", 60, 650_000, "near-limit", 600, true),
        ("[factory]\ncontext_recycle_threshold_percent = 90\n", 90, 850_000, "approaching", 900, false),
        ("[factory]\ncontext_recycle_threshold_percent = 90\n", 90, 900_000, "near-limit", 900, true),
    ] {
        std::fs::write(env.cas_root.join("config.toml"), config_toml).expect("write config");
        let loaded = Config::load(&env.cas_root).expect("load config");
        assert_eq!(loaded.factory().worker_context_checkpoint_percent(), percent);
        assert_eq!(loaded.factory().supervisor_context_budget_percent(), 80);

        write_rollout("ctx-session-1", input, Some(1_000_000));
        let decision = checkpoint_decision(
            &env.cas_root,
            &worker_v1,
            None,
            &ContextOccupancy { input_tokens: input, model_context_window: Some(1_000_000) },
            percent,
        );
        assert_eq!(
            matches!(decision, CheckpointDecision::Checkpoint { .. }),
            band == "near-limit",
            "percent={percent} input={input}"
        );
        let headroom = 1_000_000u64.saturating_sub(input).saturating_mul(100) / 1_000_000;
        let row = status_row().await;
        assert!(row.contains(&format!("context: {band} ")), "percent={percent} input={input}\n{row}");
        assert!(row.contains(&format!("~{}k / 1000k tk", input / 1_000)), "{row}");
        assert!(row.contains(&format!("~{headroom}% headroom")), "{row}");
        assert!(row.contains(&format!("~{limit_k}k tk")), "{row}");
        assert_eq!(row.contains("RECYCLE RECOMMENDED"), recycle, "percent={percent} input={input}\n{row}");
    }

    // Unknown window handling is preserved even above the unknown-window fallback.
    std::fs::write(
        env.cas_root.join("config.toml"),
        "[factory]\ncontext_recycle_threshold_percent = 60\n",
    )
    .expect("write 60% config");
    write_rollout("ctx-session-1", 250_000, None);
    let unknown_row = status_row().await;
    assert!(unknown_row.contains("~250k tk"), "{unknown_row}");
    assert!(!unknown_row.contains("context: "), "{unknown_row}");
    assert!(!unknown_row.contains("near-limit"), "{unknown_row}");
    assert!(!unknown_row.contains("RECYCLE RECOMMENDED"), "{unknown_row}");

    // Rearmed worker on an active task under 60% config: checkpoint worker_v1,
    // restart as worker_v2 (unarmed -> rearmed at baseline 500k -> limit 800k).
    let mut task = Task::new("cas-ctx1".to_string(), "Context rearm task".to_string());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("ctx-codex".to_string());
    env.task_store().add(&task).expect("add task");

    write_rollout("ctx-session-1", 650_000, Some(1_000_000));
    reconcile_context(&env.cas_root, &worker_v1, &task, Some(&rollout))
        .expect("checkpoint worker_v1");

    env.agent_store().unregister(&worker_v1.id).expect("unregister worker_v1");
    let worker_v2 = make_worker("ctx-session-2");
    env.agent_store().register(&worker_v2).expect("register worker_v2");

    write_rollout("ctx-session-2", 500_000, Some(1_000_000));
    assert_eq!(
        checkpoint_decision(
            &env.cas_root,
            &worker_v2,
            None,
            &ContextOccupancy { input_tokens: 500_000, model_context_window: Some(1_000_000) },
            60,
        ),
        CheckpointDecision::Unarmed
    );
    let unarmed_row = status_row().await;
    assert!(unarmed_row.contains("context: unarmed "), "{unarmed_row}");
    assert!(unarmed_row.contains("~500k / 1000k tk"), "{unarmed_row}");
    assert!(unarmed_row.contains("~50% headroom"), "{unarmed_row}");
    assert!(!unarmed_row.contains("near-limit"), "{unarmed_row}");

    reconcile_context(&env.cas_root, &worker_v2, &task, Some(&rollout))
        .expect("record worker_v2 restart baseline");

    // 650k is above the raw 60% (600k) limit but below the rearmed 800k threshold.
    write_rollout("ctx-session-2", 650_000, Some(1_000_000));
    assert_eq!(
        checkpoint_decision(
            &env.cas_root,
            &worker_v2,
            None,
            &ContextOccupancy { input_tokens: 650_000, model_context_window: Some(1_000_000) },
            60,
        ),
        CheckpointDecision::Hold { until: 800_000 }
    );
    let held_row = status_row().await;
    assert!(held_row.contains("context: approaching "), "{held_row}");
    assert!(held_row.contains("~650k / 1000k tk"), "{held_row}");
    assert!(held_row.contains("~35% headroom"), "{held_row}");
    assert!(held_row.contains("~800k tk"), "{held_row}");
    assert!(!held_row.contains("near-limit"), "{held_row}");

    // At 800k the rearmed checkpoint threshold is reached.
    write_rollout("ctx-session-2", 800_000, Some(1_000_000));
    assert_eq!(
        checkpoint_decision(
            &env.cas_root,
            &worker_v2,
            None,
            &ContextOccupancy { input_tokens: 800_000, model_context_window: Some(1_000_000) },
            60,
        ),
        CheckpointDecision::Checkpoint { threshold: 800_000 }
    );
    let due_row = status_row().await;
    assert!(due_row.contains("context: near-limit "), "{due_row}");
    assert!(due_row.contains("~800k / 1000k tk"), "{due_row}");
    assert!(due_row.contains("~20% headroom"), "{due_row}");
    assert!(due_row.contains("~800k tk"), "{due_row}");

    // Distinct supervisor budget rules remain unaffected by worker threshold.
    assert_eq!(context_budget(Some(600_000), 80, Some(1_000_000)), 600_000);
    assert_eq!(context_budget(None, 80, Some(200_000)), 160_000);
}
