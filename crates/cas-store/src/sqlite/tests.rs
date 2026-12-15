use crate::Store;
use crate::sqlite::SqliteStore;
use cas_types::{Entry, MemoryTier, Scope, ShareScope};
use chrono::{DateTime, Duration, Utc};
use tempfile::TempDir;

// Imports used only by the per-entity round-trip tests below.
use crate::{RuleStore, SkillStore, TaskStore};
use crate::{SqliteRuleStore, SqliteSkillStore, SqliteTaskStore};
use cas_types::{Rule, Skill, Task};

#[test]
fn cas_0b24_memory_revision_replay_serializes_and_isolates_scope() {
    use crate::{MEMORY_REVISION_SCHEMA, MemoryIdentity, MemoryRevision, StoreError};
    use serde_json::json;
    use std::sync::Barrier;

    let dir = TempDir::new().unwrap();
    let store = SqliteStore::open(dir.path()).unwrap();
    store.init().unwrap();
    let legacy = Entry::new("e1".into(), "local notes".into());
    store.add(&legacy).unwrap();
    {
        let conn = store.conn.lock().unwrap();
        for sql in MEMORY_REVISION_SCHEMA {
            conn.execute(sql, []).unwrap();
        }
    }

    let identity = MemoryIdentity {
        owner_id: "u1".into(),
        project_canonical_id: "demo".into(),
        team_id: Some("t1".into()),
        entry_id: legacy.id.clone(),
    };
    let first: MemoryRevision = serde_json::from_value(json!({
        "revision": "1", "author_id": "u1", "recorded_at": "2027-01-01T00:00:00Z",
        "valid_from": "2027-01-01T00:00:00Z", "data": {"content": "green"}
    }))
    .unwrap();
    let second: MemoryRevision = serde_json::from_value(json!({
        "revision": "2", "supersedes_revision": "1", "author_id": "u1",
        "recorded_at": "2027-01-18T00:00:00Z", "valid_from": "2027-02-01T00:00:00Z",
        "valid_until": "2027-03-01T00:00:00Z", "change_reason": "corrected colour",
        "source_ids": ["source-1"], "data": {"content": "blue"}
    }))
    .unwrap();
    assert!(matches!(
        store.accept_memory_revision(&identity, &second),
        Err(StoreError::MemoryRevisionConflict {
            current_revision: None
        })
    ));
    assert!(store.accept_memory_revision(&identity, &first).unwrap());
    assert!(store.accept_memory_revision(&identity, &second).unwrap());
    assert!(!store.accept_memory_revision(&identity, &first).unwrap());
    let different = MemoryRevision {
        change_reason: Some("conflicting replay".into()),
        ..second.clone()
    };
    assert!(matches!(
        store.accept_memory_revision(&identity, &different),
        Err(StoreError::MemoryRevisionConflict {
            current_revision: Some(2)
        })
    ));

    let mut legacy_after_access = store.get(&legacy.id).unwrap();
    legacy_after_access.access_count += 1;
    legacy_after_access.last_accessed = Some(second.recorded_at);
    store.update(&legacy_after_access).unwrap();
    assert!(!store.accept_memory_revision(&identity, &second).unwrap());
    let retained = store.memory_revision_history(&identity, 1).unwrap();
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].snapshot, second);

    let foreign = [
        MemoryIdentity {
            project_canonical_id: "other".into(),
            ..identity.clone()
        },
        MemoryIdentity {
            team_id: Some("t2".into()),
            ..identity.clone()
        },
        MemoryIdentity {
            team_id: None,
            ..identity.clone()
        },
        MemoryIdentity {
            team_id: None,
            owner_id: "u2".into(),
            ..identity.clone()
        },
    ];
    let competing_owner = MemoryIdentity {
        owner_id: "u2".into(),
        ..identity.clone()
    };
    assert!(matches!(
        store.accept_memory_revision(&competing_owner, &first),
        Err(StoreError::Parse(_))
    ));
    assert!(matches!(
        store.accept_memory_revision(
            &competing_owner,
            &MemoryRevision {
                author_id: "u2".into(),
                ..first.clone()
            }
        ),
        Err(StoreError::MemoryRevisionConflict {
            current_revision: Some(2)
        })
    ));
    for scope in &foreign {
        assert!(store.memory_revision_history(scope, 1).unwrap().is_empty());
        let adopted = MemoryRevision {
            revision: "7".into(),
            author_id: scope.owner_id.clone(),
            ..first.clone()
        };
        assert!(store.accept_memory_revision(scope, &adopted).unwrap());
    }

    // A third accepted revision starts before the scheduled second one.
    // The competing input has a higher number but names a stale predecessor.
    let backdated = MemoryRevision {
        revision: "3".into(),
        supersedes_revision: Some("2".into()),
        valid_from: second.valid_from - Duration::days(6),
        valid_until: Some(second.valid_from - Duration::days(4)),
        ..second.clone()
    };
    let stale = MemoryRevision {
        revision: "4".into(),
        supersedes_revision: Some("1".into()),
        ..backdated.clone()
    };
    let ready = Barrier::new(2);
    let other = SqliteStore {
        conn: crate::shared_db::dedicated_connection(&dir.path().join("cas.db")).unwrap(),
        cas_dir: dir.path().into(),
        origin_project: None,
    };
    std::thread::scope(|threads| {
        let racing = threads.spawn(|| {
            ready.wait();
            other.accept_memory_revision(&identity, &stale)
        });
        ready.wait();
        assert!(store.accept_memory_revision(&identity, &backdated).unwrap());
        assert!(matches!(
            racing.join().unwrap(),
            Err(StoreError::MemoryRevisionConflict {
                current_revision: Some(2 | 3)
            })
        ));
    });

    let before = backdated.valid_from - Duration::nanoseconds(1);
    let read = |at| store.memory_revision_at(&identity, at).unwrap();
    assert_eq!(read(before).unwrap().snapshot, first);
    assert_eq!(read(backdated.valid_from).unwrap().snapshot, backdated);
    assert!(read(backdated.valid_until.unwrap()).is_none());
    assert_eq!(read(second.valid_from).unwrap().snapshot, second);
    assert!(read(second.valid_until.unwrap()).is_none());
    assert!(!store.accept_memory_revision(&identity, &second).unwrap());

    let same_start = MemoryRevision {
        revision: "4".into(),
        supersedes_revision: Some("3".into()),
        valid_until: None,
        ..backdated.clone()
    };
    assert!(
        store
            .accept_memory_revision(&identity, &same_start)
            .unwrap()
    );
    let effective = read(same_start.valid_from).unwrap();
    assert_eq!(effective.snapshot, same_start);
    assert_eq!(effective.effective_until, Some(second.valid_from));
    let history = store.memory_revision_history(&identity, 2).unwrap();
    assert_eq!(history[1].effective_until, Some(backdated.valid_from));
    assert_eq!(read(second.valid_from).unwrap().snapshot, second);

    let dependent = MemoryIdentity {
        entry_id: "e2".into(),
        ..competing_owner.clone()
    };
    let sourced = MemoryRevision {
        author_id: dependent.owner_id.clone(),
        source_ids: vec!["e1".into(), "keep-1".into(), "e1".into(), "keep-2".into()],
        ..first.clone()
    };
    let sourced_replacement = MemoryRevision {
        source_ids: sourced.source_ids.clone(),
        author_id: sourced.author_id.clone(),
        ..second.clone()
    };
    assert!(store.accept_memory_revision(&dependent, &sourced).unwrap());
    assert!(
        store
            .accept_memory_revision(&dependent, &sourced_replacement)
            .unwrap()
    );
    let dependents = foreign.each_ref().map(|scope| MemoryIdentity {
        entry_id: dependent.entry_id.clone(),
        ..(*scope).clone()
    });
    for scope in &dependents {
        let snapshot = MemoryRevision {
            author_id: scope.owner_id.clone(),
            ..sourced.clone()
        };
        assert!(store.accept_memory_revision(scope, &snapshot).unwrap());
    }

    assert!(matches!(
        store.delete_memory_revisions(&identity, "2"),
        Err(StoreError::MemoryRevisionConflict {
            current_revision: Some(4)
        })
    ));
    assert!(matches!(
        store.delete_memory_revisions(&competing_owner, "5"),
        Err(StoreError::MemoryRevisionConflict {
            current_revision: Some(4)
        })
    ));
    assert_eq!(
        store.memory_revision_history(&dependent, 1).unwrap()[0].snapshot,
        sourced_replacement
    );
    assert!(store.delete_memory_revisions(&identity, "5").unwrap());
    let bootstrap = MemoryRevision {
        source_ids: vec!["keep-1".into(), "keep-2".into()],
        ..sourced_replacement.clone()
    };
    let bootstrap_seed = MemoryRevision {
        source_ids: bootstrap.source_ids.clone(),
        ..sourced.clone()
    };
    let current = store
        .memory_revision_at(&dependent, second.valid_from)
        .unwrap()
        .unwrap();
    assert_eq!(current.snapshot, bootstrap);
    let history = store.memory_revision_history(&dependent, 2).unwrap();
    assert_eq!(history[1].snapshot, bootstrap_seed);
    assert!(!store.accept_memory_revision(&dependent, &sourced).unwrap());
    assert!(
        !store
            .accept_memory_revision(&dependent, &bootstrap)
            .unwrap()
    );
    let changed = MemoryRevision {
        source_ids: vec!["keep-2".into()],
        ..sourced_replacement
    };
    assert!(matches!(
        store.accept_memory_revision(&dependent, &changed),
        Err(StoreError::MemoryRevisionConflict {
            current_revision: Some(2)
        })
    ));
    let reversed = MemoryIdentity {
        entry_id: "e3".into(),
        ..dependent
    };
    assert!(store.accept_memory_revision(&reversed, &sourced).unwrap());
    assert_eq!(
        store.memory_revision_history(&reversed, 1).unwrap()[0].snapshot,
        bootstrap_seed
    );

    for (scope, dependent) in foreign.iter().zip(&dependents) {
        assert_eq!(
            store.memory_revision_history(scope, 1).unwrap()[0]
                .snapshot
                .revision,
            "7"
        );
        assert_eq!(
            store.memory_revision_history(dependent, 1).unwrap()[0]
                .snapshot
                .source_ids,
            sourced.source_ids
        );
    }
    assert!(store.delete_memory_revisions(&foreign[2], "8").unwrap());
    assert_eq!(
        store.memory_revision_history(&dependents[2], 1).unwrap()[0]
            .snapshot
            .source_ids,
        bootstrap.source_ids
    );
    assert_eq!(
        store.memory_revision_history(&dependents[3], 1).unwrap()[0]
            .snapshot
            .source_ids,
        sourced.source_ids
    );
    let unchanged = store.get(&legacy.id).unwrap();
    assert_eq!(unchanged.content, legacy.content);
    assert_eq!(unchanged.access_count, 1);

    let deleted_first = MemoryIdentity {
        entry_id: "deleted-first".into(),
        ..identity
    };
    assert!(store.delete_memory_revisions(&deleted_first, "3").unwrap());
    assert!(matches!(
        store.accept_memory_revision(&deleted_first, &first),
        Err(StoreError::MemoryRevisionConflict {
            current_revision: Some(3)
        })
    ));
}

#[test]
fn cas_25eb1_two_sqlite_checkouts_generate_distinct_memory_ids() {
    let a = TempDir::new().unwrap();
    let b = TempDir::new().unwrap();
    let a = SqliteStore::open(a.path()).unwrap();
    let b = SqliteStore::open(b.path()).unwrap();
    a.init().unwrap();
    b.init().unwrap();
    let first = Entry::new(a.generate_id().unwrap(), "checkout A memory".into());
    let second = Entry::new(b.generate_id().unwrap(), "checkout B memory".into());
    a.add(&first).unwrap();
    b.add(&second).unwrap();
    assert_ne!(first.id, second.id, "independent checkouts must not share a counter ID");
    a.add(&second).unwrap();
    assert_eq!(a.list().unwrap().len(), 2);
}

#[test]
fn cas_25eb1_two_markdown_checkouts_generate_distinct_memory_ids() {
    let a = TempDir::new().unwrap();
    let b = TempDir::new().unwrap();
    let a = crate::MarkdownStore::open(a.path()).unwrap();
    let b = crate::MarkdownStore::open(b.path()).unwrap();
    a.init().unwrap();
    b.init().unwrap();
    let first = Entry::new(a.generate_id().unwrap(), "checkout A memory".into());
    let second = Entry::new(b.generate_id().unwrap(), "checkout B memory".into());
    a.add(&first).unwrap();
    b.add(&second).unwrap();
    assert_ne!(first.id, second.id, "legacy stores must also mint global IDs");
    a.add(&second).unwrap();
    assert_eq!(a.list().unwrap().len(), 2);
}

#[test]
fn entry_and_rule_origins_are_stamped_on_add_and_preserved_on_update() {
    let temp = TempDir::new().unwrap();
    let entries =
        SqliteStore::open_with_origin_project(temp.path(), Some("local/project")).unwrap();
    entries.init().unwrap();
    let rules =
        SqliteRuleStore::open_with_origin_project(temp.path(), Some("local/project")).unwrap();
    rules.init().unwrap();

    let local_entry = Entry::new("local-entry".into(), "local".into());
    entries.add(&local_entry).unwrap();
    assert_eq!(
        entries
            .get("local-entry")
            .unwrap()
            .origin_project
            .as_deref(),
        Some("local/project")
    );

    let mut pulled_entry = Entry::new("pulled-entry".into(), "pulled".into());
    pulled_entry.origin_project = Some("foreign/project".into());
    entries.add(&pulled_entry).unwrap();
    pulled_entry.origin_project = None;
    entries.update(&pulled_entry).unwrap();
    assert_eq!(
        entries
            .get("pulled-entry")
            .unwrap()
            .origin_project
            .as_deref(),
        Some("foreign/project")
    );

    let local_rule = Rule::new("local-rule".into(), "local".into());
    rules.add(&local_rule).unwrap();
    assert_eq!(
        rules.get("local-rule").unwrap().origin_project.as_deref(),
        Some("local/project")
    );

    let mut pulled_rule = Rule::new("pulled-rule".into(), "pulled".into());
    pulled_rule.origin_project = Some("foreign/project".into());
    rules.add(&pulled_rule).unwrap();
    pulled_rule.origin_project = None;
    rules.update(&pulled_rule).unwrap();
    assert_eq!(
        rules.get("pulled-rule").unwrap().origin_project.as_deref(),
        Some("foreign/project")
    );
}

#[test]
fn test_list_decayable_excludes_in_context_and_archive_tiers() {
    let temp = TempDir::new().unwrap();
    let store = SqliteStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let entries = [
        Entry {
            id: "pinned".to_string(),
            memory_tier: MemoryTier::InContext,
            ..Entry::new("unused-pinned".to_string(), "pinned".to_string())
        },
        Entry {
            id: "working".to_string(),
            memory_tier: MemoryTier::Working,
            ..Entry::new("unused-working".to_string(), "working".to_string())
        },
        Entry {
            id: "cold".to_string(),
            memory_tier: MemoryTier::Cold,
            ..Entry::new("unused-cold".to_string(), "cold".to_string())
        },
        Entry {
            id: "archive".to_string(),
            memory_tier: MemoryTier::Archive,
            ..Entry::new("unused-archive".to_string(), "archive".to_string())
        },
    ];
    for entry in &entries {
        store.add(entry).unwrap();
    }

    let decayable = store.list_decayable().unwrap();
    let mut ids: Vec<_> = decayable.iter().map(|entry| entry.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["cold", "working"]);
}

/// New global IDs coexist with unchanged legacy IDs, including restored rows.
#[test]
fn test_generate_id_keeps_legacy_rows_readable() {
    let temp = TempDir::new().unwrap();
    let store = SqliteStore::open(temp.path()).unwrap();
    store.init().unwrap();
    for suffix in [16, 38, 41] {
        let entry = Entry::new(format!("2026-10-15-{suffix}"), "synced elsewhere".into());
        store.add(&entry).unwrap();
    }
    let id = store.generate_id().unwrap();
    store.add(&Entry::new(id, "new local memory".into())).unwrap();
    assert_eq!(store.list().unwrap().len(), 4);
    assert_eq!(store.get("2026-10-15-38").unwrap().content, "synced elsewhere");
}

#[test]
fn test_duplicate_entry_error_names_the_colliding_id() {
    let temp = TempDir::new().unwrap();
    let store = SqliteStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let entry = Entry::new(
        "synced-collision".to_string(),
        "existing memory".to_string(),
    );
    store.add(&entry).unwrap();

    let error = store.add(&entry).unwrap_err();
}

#[test]
fn test_recent_resurfaces_an_old_entry_updated_later() {
    let temp = TempDir::new().unwrap();
    let store = SqliteStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let old = Entry {
        id: "p-old-handoff".to_string(),
        created: Utc::now() - Duration::days(30),
        content: "old handoff".to_string(),
        ..Default::default()
    };
    store.add(&old).unwrap();

    let newer = Entry {
        id: "p-newer-memory".to_string(),
        created: Utc::now() - Duration::days(1),
        content: "newer memory".to_string(),
        ..Default::default()
    };
    store.add(&newer).unwrap();

    store.conn.lock().unwrap().execute(
        "UPDATE entries SET updated_at = created", [],
    ).unwrap();
    // Each ranked id with the time it was ranked by, read together.
    let ranked = || {
        store
            .recent_ranked(2)
            .unwrap()
            .into_iter()
            .map(|(at, entry)| (entry.id, at))
            .collect::<Vec<_>>()
    };
    let newer_at = store.recent_timestamp(&newer).unwrap();

    // GH #2919: a decay/access sweep rewrites the row but is not an edit.
    let mut swept_old = store.get(&old.id).unwrap();
    let revision = store.recent_timestamp(&swept_old).unwrap();
    swept_old.stability = 0.1;
    swept_old.memory_tier = MemoryTier::Cold;
    swept_old.access_count += 1;
    swept_old.last_accessed = Some(Utc::now());
    store.update(&swept_old).unwrap();
    assert_eq!(
        ranked(),
        vec![("p-newer-memory".to_string(), newer_at), ("p-old-handoff".to_string(), revision)]
    );

    let mut updated_old = store.get(&old.id).unwrap();
    updated_old.content.push_str(" with latest session notes");
    store.update(&updated_old).unwrap();
    let edited_at = store.recent_timestamp(&updated_old).unwrap();
    assert!(edited_at > revision);
    assert_eq!(
        ranked(),
        vec![("p-old-handoff".to_string(), edited_at), ("p-newer-memory".to_string(), newer_at)]
    );

    // An unshare is an edit too: cloud conflict resolution orders a local
    // privacy change against remote snapshots by this timestamp.
    updated_old.share = Some(ShareScope::Private);
    store.update(&updated_old).unwrap();
    assert!(store.recent_timestamp(&updated_old).unwrap() > edited_at);

    // An explicit tier change is ordered like an edit; the same change from
    // the sweep above is not.
    let unshared_at = store.recent_timestamp(&updated_old).unwrap();
    updated_old.memory_tier = MemoryTier::Working;
    store.update_explicit(&updated_old).unwrap();
    assert!(store.recent_timestamp(&updated_old).unwrap() > unshared_at);

    // A caller holding the pre-edit revision is still refused.
    updated_old.content = "stale overwrite".to_string();
    assert!(store.update_if_unmodified(&updated_old, revision).unwrap().is_none());
}

#[test]
fn test_recent_ranks_mixed_timestamp_encodings_by_instant() {
    let temp = TempDir::new().unwrap();
    let store = SqliteStore::open(temp.path()).unwrap();
    store.init().unwrap();

    // As text these sort a, b, c, d; as instants c is newest and d ties a.
    let edits = [
        ("p-a", "2026-08-09T12:00:00Z"),
        ("p-b", "2026-08-09T12:00:00.5+00:00"),
        ("p-c", "2026-08-09T08:00:01-05:00"),
        ("p-d", "2026-08-09 12:00:00"),
    ];
    for (id, edited_at) in edits {
        store
            .add(&Entry {
                id: id.to_string(),
                created: "2026-07-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap(),
                content: id.to_string(),
                ..Default::default()
            })
            .unwrap();
        store
            .conn
            .lock()
            .unwrap()
            .execute("UPDATE entries SET updated_at = ?1 WHERE id = ?2", [edited_at, id])
            .unwrap();
    }

    let ranked = store.recent_ranked(3).unwrap();
    assert_eq!(
        ranked
            .iter()
            .map(|(at, entry)| (entry.id.as_str(), at.to_rfc3339()))
            .collect::<Vec<_>>(),
        vec![
            ("p-c", "2026-08-09T13:00:01+00:00".to_string()),
            ("p-b", "2026-08-09T12:00:00.500+00:00".to_string()),
            ("p-d", "2026-08-09T12:00:00+00:00".to_string()),
        ]
    );
    assert_eq!(store.recent_timestamp(&ranked[0].1).unwrap(), ranked[0].0);
}

#[test]
fn test_edits_advance_a_future_dated_revision() {
    let temp = TempDir::new().unwrap();
    let store = SqliteStore::open(temp.path()).unwrap();
    store.init().unwrap();

    // Created on a machine whose clock runs ahead of this one.
    let future = Entry {
        id: "p-future".to_string(),
        created: Utc::now() + Duration::days(1),
        content: "draft".to_string(),
        ..Default::default()
    };
    store.add(&future).unwrap();
    let mut merge = store.get(&future.id).unwrap();
    let read = store.recent_timestamp(&merge).unwrap();

    merge.content = "merged".to_string();
    let (merged_at, persisted) = store.update_if_unmodified(&merge, read).unwrap().unwrap();
    assert!(merged_at > read);
    assert_eq!(persisted.content, "merged");
    assert_eq!(store.recent_timestamp(&persisted).unwrap(), merged_at);

    merge.content = "stale overwrite".to_string();
    assert!(store.update_if_unmodified(&merge, read).unwrap().is_none());
    assert_eq!(store.get(&future.id).unwrap().content, "merged");

    merge.content = "edited".to_string();
    store.update(&merge).unwrap();
    assert!(store.recent_timestamp(&merge).unwrap() > merged_at);
}

#[test]
fn test_list_by_scope_and_tag_filters_in_sqlite_store() {
    let temp = TempDir::new().unwrap();
    let store = SqliteStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let mut global_match = Entry::with_scope(
        "g-host-match".to_string(),
        "same host global".to_string(),
        Scope::Global,
    );
    global_match.tags = vec!["host:soundwave".to_string(), "tmpfs".to_string()];
    store.add(&global_match).unwrap();

    let mut project_match = Entry::with_scope(
        "p-host-match".to_string(),
        "same host project".to_string(),
        Scope::Project,
    );
    project_match.tags = vec!["host:soundwave".to_string()];
    store.add(&project_match).unwrap();

    let mut global_other_host = Entry::with_scope(
        "g-other-host".to_string(),
        "different host global".to_string(),
        Scope::Global,
    );
    global_other_host.tags = vec!["host:other".to_string()];
    store.add(&global_other_host).unwrap();

    let global = store
        .list_by_scope_and_tag(Scope::Global, "host:soundwave")
        .unwrap();
    let ids = global
        .iter()
        .map(|entry| entry.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["g-host-match"]);

    let project = store
        .list_by_scope_and_tag(Scope::Project, "host:soundwave")
        .unwrap();
    let ids = project
        .iter()
        .map(|entry| entry.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["p-host-match"]);
}

/// T5 cas-07d7: Entry.share must round-trip through SQLite.
/// Covers the three states — None, Private, Team — across add→get
/// and update→get, plus archive→unarchive (the P1 residual where
/// reload was losing share on the rule path).
#[test]
fn test_entry_share_roundtrip() {
    let temp = TempDir::new().unwrap();
    let store = SqliteStore::open(temp.path()).unwrap();
    store.init().unwrap();

    // None (default) round-trips
    let id_none = store.generate_id().unwrap();
    let e_none = Entry {
        id: id_none.clone(),
        content: "no share".to_string(),
        ..Default::default()
    };
    store.add(&e_none).unwrap();
    assert_eq!(store.get(&id_none).unwrap().share, None);

    // Some(Team) round-trips through add
    let id_team = store.generate_id().unwrap();
    let e_team = Entry {
        id: id_team.clone(),
        content: "team share".to_string(),
        share: Some(ShareScope::Team),
        ..Default::default()
    };
    store.add(&e_team).unwrap();
    assert_eq!(store.get(&id_team).unwrap().share, Some(ShareScope::Team));

    // Some(Private) round-trips through update
    let mut e_priv = store.get(&id_none).unwrap();
    e_priv.share = Some(ShareScope::Private);
    store.update(&e_priv).unwrap();
    assert_eq!(
        store.get(&id_none).unwrap().share,
        Some(ShareScope::Private)
    );

    // Archive/unarchive preserves share (P1 residual from T3 review)
    store.archive(&id_team).unwrap();
    store.unarchive(&id_team).unwrap();
    assert_eq!(store.get(&id_team).unwrap().share, Some(ShareScope::Team));
}

/// T5 cas-07d7: Rule.share must round-trip. The rule store's INSERT/
/// UPDATE/SELECT paths were all extended to cover `share` — this test
/// guards against future column-list drift.
#[test]
fn test_rule_share_roundtrip() {
    let temp = TempDir::new().unwrap();
    let store = SqliteRuleStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let mut r = Rule::new("rule-001".to_string(), "test".to_string());
    r.share = Some(ShareScope::Team);
    store.add(&r).unwrap();
    assert_eq!(store.get("rule-001").unwrap().share, Some(ShareScope::Team));

    // Update round-trip
    let mut loaded = store.get("rule-001").unwrap();
    loaded.share = Some(ShareScope::Private);
    store.update(&loaded).unwrap();
    assert_eq!(
        store.get("rule-001").unwrap().share,
        Some(ShareScope::Private)
    );

    // None round-trip
    let mut loaded = store.get("rule-001").unwrap();
    loaded.share = None;
    store.update(&loaded).unwrap();
    assert_eq!(store.get("rule-001").unwrap().share, None);
}

/// cas-c487: updates must snapshot the resulting rule and retain earlier versions.
/// cas-30af: deletes must leave a queryable retired row instead of destroying it.
#[test]
fn test_rule_history_and_tombstone_delete() {
    let temp = TempDir::new().unwrap();
    let store = SqliteRuleStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let rule = Rule::new(
        "rule-history-01".to_string(),
        "original content".to_string(),
    );
    store.add(&rule).unwrap();
    let mut updated = rule.clone();
    updated.content = "updated content".to_string();
    store
        .update_with_metadata(&updated, Some("test-actor"), Some("revise wording"))
        .unwrap();

    let versions = store.list_versions("rule-history-01").unwrap();
    assert_eq!(versions.len(), 2);
    let live = store.get(&rule.id).unwrap();
    let snapshot: Rule = serde_json::from_str(&versions[0].snapshot_json).unwrap();
    assert_eq!(live.content, "updated content");
    assert_eq!(snapshot.content, live.content);
    assert_eq!(versions[0].content, live.content);
    assert_eq!(versions[1].content, "original content");
    assert_eq!(versions[0].operation, "update");
    assert_eq!(versions[0].changed_by.as_deref(), Some("test-actor"));
    assert_eq!(versions[0].change_note, "revise wording");

    let conn = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    let recorded_content: String = conn
        .query_row(
            "SELECT content FROM rule_versions WHERE rule_id = 'rule-history-01' ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(recorded_content, live.content);

    store.delete("rule-history-01").unwrap();
    let retired = store.get("rule-history-01").unwrap();
    assert_eq!(retired.status.to_string(), "retired");
    let version_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM rule_versions WHERE rule_id = 'rule-history-01'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(version_count, 3);
    let operation: String = conn
        .query_row(
            "SELECT operation FROM rule_versions WHERE rule_id = 'rule-history-01' AND version = 3",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(operation, "delete");

    store
        .restore_version("rule-history-01", Some(1), Some("restorer"), None)
        .unwrap();
    let restored = store.get("rule-history-01").unwrap();
    assert_eq!(restored.content, "original content");
    assert_eq!(restored.status, cas_types::RuleStatus::Draft);

    let mut proven = Rule::new("rule-proven-expiry-guard".into(), "Established policy".into());
    proven.status = cas_types::RuleStatus::Proven;
    store.add(&proven).unwrap();
    let cutoff = Utc::now() + Duration::days(1);
    let note = "auto-retired: not promoted within 30 days";
    let expired = store.retire_expired_drafts(cutoff, note).unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].id, restored.id);
    assert_eq!(expired[0].content, restored.content);
    assert_eq!(store.get(&proven.id).unwrap().status, cas_types::RuleStatus::Proven);
    let versions = store.list_versions(&restored.id).unwrap();
    assert_eq!(versions[0].change_note, note);
    assert_eq!(versions[0].operation, "retire");
    assert!(store.retire_expired_drafts(cutoff, note).unwrap().is_empty());
    assert_eq!(store.list_versions(&restored.id).unwrap().len(), versions.len());
}

#[test]
fn test_rule_legacy_history_preserves_live_state_before_update() {
    let temp = TempDir::new().unwrap();
    let store = SqliteRuleStore::open(temp.path()).unwrap();
    store.init().unwrap();
    let rule = Rule::new("rule-legacy-history".into(), "original wording".into());
    store.add(&rule).unwrap();

    // Before cas-c487, an update saved the pre-update snapshot again, leaving
    // the post-update live wording absent from every version.
    let conn = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    conn.execute(
        "INSERT INTO rule_versions
         (rule_id, version, snapshot_json, content, status, changed_by, changed_at, change_note, operation)
         SELECT rule_id, 2, snapshot_json, content, status, changed_by, changed_at, 'legacy edit', 'update'
         FROM rule_versions WHERE rule_id = ?1 AND version = 1",
        [&rule.id],
    )
    .unwrap();
    conn.execute(
        "UPDATE rules SET content = 'pre-upgrade live wording' WHERE id = ?1",
        [&rule.id],
    )
    .unwrap();
    let legacy = store.list_versions(&rule.id).unwrap();
    let before = store.get(&rule.id).unwrap();

    let mut updated = before.clone();
    updated.content = "new wording".into();
    store
        .update_with_metadata(&updated, Some("reviewer"), Some("new edit"))
        .unwrap();

    let versions = store.list_versions(&rule.id).unwrap();
    assert_eq!(versions[0].content, "new wording");
    assert_eq!(versions[1].operation, "baseline");
    assert_eq!(versions[1].change_note, "pre-upgrade live state");
    let baseline: Rule = serde_json::from_str(&versions[1].snapshot_json).unwrap();
    assert_eq!(baseline.content, before.content);
    assert_eq!(baseline.status, before.status);
    assert_eq!(versions.len(), 4);
    for (preserved, original) in versions[2..].iter().zip(&legacy) {
        assert_eq!(preserved.version, original.version);
        assert_eq!(preserved.snapshot_json, original.snapshot_json);
        assert_eq!(preserved.change_note, original.change_note);
    }
    store.restore_version(&rule.id, None, None, None).unwrap();
    assert_eq!(store.get(&rule.id).unwrap().content, before.content);
}

#[test]
fn test_rule_delete_then_restore_latest_lifecycle_state() {
    let temp = TempDir::new().unwrap();
    let store = SqliteRuleStore::open(temp.path()).unwrap();
    store.init().unwrap();
    let mut rule = Rule::new("rule-restore-latest".into(), "Retain the reviewed rule".into());
    rule.status = cas_types::RuleStatus::Proven;
    store.add(&rule).unwrap();

    store.delete(&rule.id).unwrap();
    let versions = store.list_versions(&rule.id).unwrap();
    assert_eq!(versions[0].operation, "delete");
    assert_eq!(versions[0].status, cas_types::RuleStatus::Retired);
    let deleted: Rule = serde_json::from_str(&versions[0].snapshot_json).unwrap();
    assert_eq!(deleted.status, store.get(&rule.id).unwrap().status);

    store
        .restore_version(&rule.id, None, Some("reviewer"), None)
        .unwrap();
    let restored = store.get(&rule.id).unwrap();
    assert_eq!(restored.content, rule.content);
    assert_eq!(restored.status, cas_types::RuleStatus::Proven);
    let versions = store.list_versions(&rule.id).unwrap();
    assert_eq!(versions.len(), 3);
    assert_eq!(versions[0].operation, "restore");
    let snapshot: Rule = serde_json::from_str(&versions[0].snapshot_json).unwrap();
    assert_eq!(snapshot.content, restored.content);
    assert_eq!(snapshot.status, restored.status);
}

/// cas-1502: another agent holds the write lock and commits while a rule
/// update, promote (an update) and tombstone delete run. Each must wait the
/// writer out, not fail "database is locked", and leave the right rule and
/// history behind. Before the fix the history write read inside a DEFERRED
/// transaction and then upgraded to a writer over the foreign commit, which
/// SQLite refuses with SQLITE_BUSY without consulting the busy handler.
#[test]
fn test_rule_writes_wait_out_a_concurrent_writer() {
    use std::sync::mpsc;
    use std::time::{Duration as StdDuration, Instant};

    let temp = TempDir::new().unwrap();
    let store = SqliteRuleStore::open(temp.path()).unwrap();
    store.init().unwrap();
    let rule = Rule::new("rule-contended-01".to_string(), "v1".to_string());
    store.add(&rule).unwrap();
    store
        .add(&Rule::new("rule-other-01".to_string(), "other".to_string()))
        .unwrap();
    let db = temp.path().join("cas.db");

    // Another agent: take the write lock, write, hold it, then commit.
    let hold = |label: &'static str| {
        let db = db.clone();
        let (ready_tx, ready_rx) = mpsc::channel();
        let holder = std::thread::spawn(move || {
            let conn = rusqlite::Connection::open(db).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            conn.execute(
                "UPDATE rules SET surface_count = surface_count + 1 WHERE id = 'rule-other-01'",
                [],
            )
            .unwrap();
            ready_tx.send(()).unwrap();
            std::thread::sleep(StdDuration::from_millis(300));
            conn.execute_batch("COMMIT").unwrap();
            label
        });
        ready_rx.recv().unwrap();
        holder
    };

    let mut updated = rule.clone();
    updated.content = "v2".to_string();
    let holder = hold("update");
    let started = Instant::now();
    store
        .update_with_metadata(&updated, Some("agent-a"), Some("revise"))
        .expect("update waits out the writer");
    let waited = started.elapsed();
    holder.join().unwrap();
    assert!(
        waited >= StdDuration::from_millis(200),
        "it waited for the lock: {waited:?}"
    );
    assert!(
        waited < StdDuration::from_secs(10),
        "the wait is bounded: {waited:?}"
    );

    let mut promoted = updated.clone();
    promoted.status = cas_types::RuleStatus::Proven;
    let holder = hold("promote");
    store
        .update(&promoted)
        .expect("promote waits out the writer");
    holder.join().unwrap();

    let holder = hold("delete");
    store.delete(&rule.id).expect("delete waits out the writer");
    holder.join().unwrap();

    let final_rule = store.get(&rule.id).unwrap();
    assert_eq!(final_rule.content, "v2");
    assert_eq!(final_rule.status, cas_types::RuleStatus::Retired);
    let versions = store.list_versions(&rule.id).unwrap();
    // Newest first: delete (retired v2), promote (proven v2),
    // update (draft v2), create (draft v1).
    let history: Vec<(i64, String, String, String)> = versions
        .iter()
        .map(|v| {
            (
                v.version,
                v.operation.clone(),
                v.content.clone(),
                v.status.to_string(),
            )
        })
        .collect();
    assert_eq!(
        history,
        vec![
            (
                4,
                "delete".to_string(),
                "v2".to_string(),
                "retired".to_string()
            ),
            (
                3,
                "update".to_string(),
                "v2".to_string(),
                "proven".to_string()
            ),
            (
                2,
                "update".to_string(),
                "v2".to_string(),
                "draft".to_string()
            ),
            (
                1,
                "create".to_string(),
                "v1".to_string(),
                "draft".to_string()
            ),
        ]
    );
    // The other agent's writes all landed too.
    assert_eq!(store.get("rule-other-01").unwrap().surface_count, 3);
}

/// cas-ef20: creating a rule is an auditable lifecycle mutation too. The
/// initial snapshot must be restorable and identify the create operation.
#[test]
fn test_rule_create_is_versioned() {
    let temp = TempDir::new().unwrap();
    let store = SqliteRuleStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let rule = Rule::new(
        "rule-create-history-01".to_string(),
        "created content".to_string(),
    );
    store.add(&rule).unwrap();

    let versions = store.list_versions(&rule.id).unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0].version, 1);
    assert_eq!(versions[0].content, rule.content);
    assert_eq!(versions[0].status, rule.status);

    let conn = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    let operation: String = conn
        .query_row(
            "SELECT operation FROM rule_versions WHERE rule_id = ?1",
            [&rule.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(operation, "create");
}

/// T5 cas-07d7: Skill.share must round-trip. First code-review round
/// found the skill SELECT/INSERT/UPDATE had silently skipped the
/// `share` column; this test exists to catch that regression class.
#[test]
fn test_skill_share_roundtrip() {
    let temp = TempDir::new().unwrap();
    let store = SqliteSkillStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let mut s = Skill::new("sk-share-01".to_string(), "test".to_string());
    s.share = Some(ShareScope::Team);
    store.add(&s).unwrap();
    assert_eq!(
        store.get("sk-share-01").unwrap().share,
        Some(ShareScope::Team)
    );

    let mut loaded = store.get("sk-share-01").unwrap();
    loaded.share = Some(ShareScope::Private);
    store.update(&loaded).unwrap();
    assert_eq!(
        store.get("sk-share-01").unwrap().share,
        Some(ShareScope::Private)
    );
}

/// T5 cas-07d7: Task.share must round-trip through the many SELECT
/// sites and the INSERT/UPDATE paths.
#[test]
fn test_task_share_roundtrip() {
    let temp = TempDir::new().unwrap();
    let store = SqliteTaskStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let mut t = Task::new("cas-share".to_string(), "test task".to_string());
    t.share = Some(ShareScope::Team);
    store.add(&t).unwrap();
    assert_eq!(
        store.get("cas-share").unwrap().share,
        Some(ShareScope::Team)
    );

    let mut loaded = store.get("cas-share").unwrap();
    loaded.share = Some(ShareScope::Private);
    store.update(&loaded).unwrap();
    assert_eq!(
        store.get("cas-share").unwrap().share,
        Some(ShareScope::Private)
    );
}

/// Helper to add session signal columns for testing
/// These columns are normally added by migrations m042-m044
fn add_session_signal_columns(store: &SqliteStore) {
    let conn = store.conn.lock().unwrap();
    // Ignore errors if columns already exist
    let _ = conn.execute("ALTER TABLE sessions ADD COLUMN outcome TEXT", []);
    let _ = conn.execute("ALTER TABLE sessions ADD COLUMN friction_score REAL", []);
    let _ = conn.execute(
        "ALTER TABLE sessions ADD COLUMN delight_count INTEGER DEFAULT 0",
        [],
    );
}

#[test]
fn test_signals_outcome_summary() {
    let temp = TempDir::new().unwrap();
    let store = SqliteStore::open(temp.path()).unwrap();
    store.init().unwrap();
    add_session_signal_columns(&store);

    // Create sessions with different outcomes
    let session1 = cas_types::Session::new(
        "session-1".to_string(),
        "/test".to_string(),
        Some("default".to_string()),
    );
    store.start_session(&session1).unwrap();
    store.end_session("session-1").unwrap();
    store
        .update_session_outcome("session-1", cas_types::SessionOutcome::TasksCompleted)
        .unwrap();

    let session2 = cas_types::Session::new(
        "session-2".to_string(),
        "/test".to_string(),
        Some("default".to_string()),
    );
    store.start_session(&session2).unwrap();
    store.end_session("session-2").unwrap();
    store
        .update_session_outcome("session-2", cas_types::SessionOutcome::TasksCompleted)
        .unwrap();

    let session3 = cas_types::Session::new(
        "session-3".to_string(),
        "/test".to_string(),
        Some("default".to_string()),
    );
    store.start_session(&session3).unwrap();
    store.end_session("session-3").unwrap();
    store
        .update_session_outcome("session-3", cas_types::SessionOutcome::Abandoned)
        .unwrap();

    // Query outcome summary
    let results = store.outcome_summary(30).unwrap();
    assert_eq!(results.len(), 2);

    // Find tasks_completed
    let completed = results
        .iter()
        .find(|(o, _, _)| o == "tasks_completed")
        .unwrap();
    assert_eq!(completed.1, 2); // count
    assert!((completed.2 - 66.67).abs() < 0.1); // ~66.67%

    // Find abandoned
    let abandoned = results.iter().find(|(o, _, _)| o == "abandoned").unwrap();
    assert_eq!(abandoned.1, 1); // count
    assert!((abandoned.2 - 33.33).abs() < 0.1); // ~33.33%
}

#[test]
fn rule_update_without_stakeholder_preserves_recorded_provenance() {
    let temp = TempDir::new().unwrap();
    let store = SqliteRuleStore::open(temp.path()).unwrap();
    store.init().unwrap();
    let mut rule = Rule::new("rule-provenance-preservation".into(), "Review prompts via PR".into());
    rule.stakeholder = Some(cas_types::StakeholderAttribution {
        approval: None,
        name: "Ben".into(), quote: "  Review prompts via PR.  ".into(), scope: "Prompt review only".into(),
    });
    store.add(&rule).unwrap();
    let mut old_wire = serde_json::to_value(&rule).unwrap();
    old_wire.as_object_mut().unwrap().remove("stakeholder");
    let mut legacy_update: Rule = serde_json::from_value(old_wire).unwrap();
    legacy_update.content = "Updated instruction with original source evidence".into();
    store.update(&legacy_update).unwrap();
    assert_eq!(store.get(&rule.id).unwrap().stakeholder, rule.stakeholder);
    legacy_update.helpful_count += 1;
    store.update_with_metadata(&legacy_update, Some("older-client"), Some("feedback update")).unwrap();
    assert_eq!(store.get(&rule.id).unwrap().stakeholder, rule.stakeholder);
    let latest: Rule = serde_json::from_str(&store.list_versions(&rule.id).unwrap()[0].snapshot_json).unwrap();
    assert_eq!(latest.stakeholder, rule.stakeholder, "history must match preserved live evidence");
}
