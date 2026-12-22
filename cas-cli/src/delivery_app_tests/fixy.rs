//! Fixy behaviour against a local fake Fixy server; no live calls. The key
//! is saved through the application's secret store, so these run in `cas`.
use std::path::Path;
use std::sync::{Arc, Mutex};

use cas_runtime::config::Config;
use cas_store::TaskStore;
use cas_types::{Task, TaskStatus};
use chrono::Utc;
use serde_json::{Value, json};

use crate::fixy::*;
pub(super) use cas_delivery::test_fixtures::fixy::*;

#[test]
fn connect_saves_only_a_key_fixy_accepts_and_every_project_reuses_it() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let fake = Fake::start(|_| (200, me()));
    let root = tempfile::tempdir().unwrap();
    let alpha = project(root.path(), "alpha", &fake);
    let config = Config::load(&alpha).unwrap();
    let saved = root.path().join("creds/alpha").join(KEY_NAME);

    let refused = connect(&alpha, &config, || Ok("bad-key".into())).unwrap_err();
    assert!(matches!(refused.downcast_ref::<FixyError>(), Some(FixyError::Unauthorized)), "{refused:#}");
    assert!(!saved.exists());

    let connection = connect(&alpha, &config, || Ok("good-key\n".into())).unwrap();
    assert!(connection.saved);
    assert_eq!(connection.key_path, saved);
    assert_eq!(connection.me.display_name, "Daniel");
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "good-key");
    use std::os::unix::fs::PermissionsExt as _;
    assert_eq!(std::fs::metadata(&saved).unwrap().permissions().mode() & 0o777, 0o600);

    let beta = project(root.path(), "beta", &fake);
    let connection = connect(&beta, &Config::load(&beta).unwrap(), || panic!("the saved key serves every project")).unwrap();
    assert!(!connection.saved);
    assert_eq!(connection.key_path, saved);
    assert_eq!(fake.requests("GET /me"), 3);
}

#[test]
fn sync_pages_links_items_once_and_reports_unassigned_or_deleted_items() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let item = |id: &str, title: &str| {
        json!({"id": id, "projectId": "p1", "title": title, "description": format!("{title} details"),
               "status": "todo", "assignee": "u1", "dueDate": "2026-12-10T17:00:00.000Z",
               "updatedAt": "2026-12-01T00:00:00.000Z"})
    };
    let mut draft = item("a4", "Plan billing");
    // The API's casing of a custom status ID need not match the workspace's.
    draft["status"] = json!("S-DRAFT");
    let mut done = item("a5", "Shipped already");
    done["status"] = json!("S-DONE");
    let items = Arc::new(Mutex::new(vec![item("a1", "Fix login"), item("a2", "Add export"), item("a3", "Tidy footer"), draft, done]));
    items.lock().unwrap()[1]["description"] = json!("![view](data:image/webp;base64,UklGRg==) end");
    let fake = Fake::start({
        let items = items.clone();
        move |request| {
            let items = items.lock().unwrap();
            match (request.method.as_str(), request.path.as_str()) {
                ("GET", "/me") => (200, me()),
                ("GET", "/workspaces") => (200, json!([{"uid": "w1", "name": "Agency", "projects": [], "workspaceStatuses": [
                    {"id": "s-draft", "name": "Draft"}, {"id": "s-todo", "name": "To Do"}, {"id": "s-done", "name": "Done"}]}])),
                ("GET", "/workspaces/w1/items") => {
                    let after = request.query.get("updatedAfter").cloned().unwrap_or_default();
                    let matching: Vec<_> = items
                        .iter()
                        .filter(|item| item["assignee"] == request.query["assignee"] && item["projectId"] == request.query["projectId"])
                        .filter(|item| item["updatedAt"].as_str().unwrap() >= after.as_str())
                        .collect();
                    // Two per page whatever the limit, to exercise paging.
                    let offset: usize = request.query.get("offset").map_or(0, |offset| offset.parse().unwrap());
                    let next = (offset + 2 < matching.len()).then_some(offset + 2);
                    (200, json!({"data": matching.iter().skip(offset).take(2).collect::<Vec<_>>(),
                                 "total": matching.len(), "limit": 2, "offset": offset, "nextOffset": next}))
                }
                ("GET", path) => match items.iter().find(|item| path == format!("/workspaces/w1/items/{}", item["id"].as_str().unwrap())) {
                    Some(item) => (200, item.clone()),
                    None => (404, json!({"error": "not found"})),
                },
                _ => (400, Value::Null),
            }
        }
    });
    let root = tempfile::tempdir().unwrap();
    let artifacts = root.path().join("artifacts");
    std::fs::write(root.path().join("config.toml"),
        format!("[factory]\nartifacts_root={artifacts:?}\n[fixy]\nworkspace='w1'\nproject='p1'\n")).unwrap();
    let store = cas_store::SqliteTaskStore::open(root.path()).unwrap();
    store.init().unwrap();
    let client = FixyClient::new(&fake.url, "good-key").unwrap();
    let mapping = Mapping { workspace: "w1".into(), project: "p1".into() };
    let linked = |item: &str| {
        store.list(None).unwrap().into_iter().find(|task| task.external_ref.as_deref() == Some(format!("fixy:w1/{item}").as_str())).unwrap()
    };

    let ready = || store.list_ready().unwrap().into_iter().map(|task| task.id).collect::<Vec<_>>();

    let first = sync(&client, &store, root.path(), &mapping).unwrap();
    assert_eq!(first.created.len(), 4, "every assigned item but the Done one");
    assert_eq!(fake.requests("GET /workspaces/w1/items"), 3, "five items at two per page");
    assert!(ready().contains(&linked("a1").id) && !ready().contains(&linked("a4").id), "a Draft is held out of ready");
    // An open `blocks` edge makes a Blocked task ready elsewhere; the Draft hold still wins.
    store.add_dependency(&cas_types::Dependency::new(linked("a4").id, linked("a1").id, cas_types::DependencyType::Blocks)).unwrap();
    assert!(!ready().contains(&linked("a4").id), "a Draft with an open blocker is still held out of ready");
    let task = linked("a1");
    assert_eq!((task.title.as_str(), task.description.as_str()), ("Fix login", "Fix login details"));
    assert_eq!(task.labels, ["fixy", "fixy-status:todo", "fixy-due:2026-12-10"]);

    let image = linked("a2");
    let path = Path::new(image.description.strip_prefix("![view](").unwrap().strip_suffix(") end").unwrap());
    let scoped = cas_runtime::config::project_factory_artifacts_root(root.path(), &artifacts).join(&image.id);
    assert_eq!(path.parent(), Some(scoped.as_path()));
    assert_eq!(std::fs::read(path).unwrap(), b"RIFF");
    let config = Config::load(root.path()).unwrap();
    let rows = crate::cli::fixy_cmd::list_items(&client, &config, root.path(), None, &["assignee=u1".into()], true).unwrap();
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().all(|row| row.get("description").is_none() && row["projectId"] == "p1"));

    let again = sync(&client, &store, root.path(), &mapping).unwrap();
    assert!(again.created.is_empty() && again.updated.is_empty() && again.unassigned.is_empty() && again.deleted.is_empty());
    assert_eq!(store.list(None).unwrap().len(), 4);

    {
        let now = chrono::Utc::now().to_rfc3339();
        let mut items = items.lock().unwrap();
        items[0]["title"] = json!("Fix login on Safari");
        items[0]["status"] = json!("in_progress");
        items[0]["updatedAt"] = json!(now);
        items[1]["assignee"] = json!("u2");
        items[1]["updatedAt"] = json!(now);
        items[3]["status"] = json!("s-todo");
        items[3]["updatedAt"] = json!(now);
        items.remove(2);
    }
    let changed = sync(&client, &store, root.path(), &mapping).unwrap();
    assert_eq!(changed.updated, [linked("a1").id, linked("a4").id]);
    assert_eq!(changed.unassigned, [linked("a2").id]);
    assert_eq!(changed.deleted, [linked("a3").id]);
    assert_eq!(store.list(None).unwrap().len(), 4, "Fixy changes never delete tasks");
    assert!(ready().contains(&linked("a4").id), "To Do lifts the Draft hold");
    assert_eq!(linked("a1").title, "Fix login on Safari");
    assert!(linked("a1").labels.contains(&"fixy-status:in_progress".to_owned()));

    let other = Task { status: TaskStatus::Blocked, ..linked("a1") };
    store.update(&other).unwrap();
    {
        let mut items = items.lock().unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        items[0]["updatedAt"] = json!(now);
        items[2]["status"] = json!("s-draft");
        items[2]["updatedAt"] = json!(now);
    }
    sync(&client, &store, root.path(), &mapping).unwrap();
    assert!(!ready().contains(&linked("a4").id), "back to Draft: held again");
    assert_eq!(store.list(None).unwrap().len(), 4);
    assert_eq!(linked("a1").status, TaskStatus::Blocked, "a block sync did not set is never lifted");
}

#[tokio::test]
async fn fixy_mcp_creates_and_links_a_ticket_and_refuses_an_edit_at_a_stale_version() {
    use crate::mcp::{CasCore, CasService};
    use rmcp::{ServiceExt, model::CallToolRequestParams};

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let board = Arc::new(Mutex::new(Board { status: "todo".into(), version: 1, ..Board::default() }));
    let fake = board_fake(&board);
    let root = env.home().join("work");
    let cas_dir = project(&root, "alpha", &fake);
    env.set("GIT_CEILING_DIRECTORIES", &root);
    env.set("CAS_ROOT", &cas_dir);
    let mut config = std::fs::read_to_string(cas_dir.join("config.toml")).unwrap();
    config.push_str("workspace = \"w1\"\nproject = \"p1\"\n");
    std::fs::write(cas_dir.join("config.toml"), config).unwrap();
    connect(&cas_dir, &Config::load(&cas_dir).unwrap(), || Ok("good-key".into())).unwrap();
    let store = crate::store::open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let task = Task::new(store.generate_id().unwrap(), "Add CSV export".into());
    store.add(&task).unwrap();

    let service = CasService::new(CasCore::with_daemon(cas_dir, None, None), #[cfg(feature = "mcp-proxy")] None);
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        service.serve(server_io).await.unwrap().waiting().await.unwrap();
    });
    let client = ().serve(client_io).await.unwrap();
    let call = async |arguments: Value| {
        client.call_tool(CallToolRequestParams::new("fixy").with_arguments(arguments.as_object().unwrap().clone()))
            .await.unwrap()
    };

    let created = call(json!({"action": "create", "task_id": task.id})).await;
    assert_eq!(created.is_error, Some(false));
    let created = created.structured_content.unwrap();
    assert_eq!(created["external_ref"], "fixy:w1/i1");
    assert_eq!(store.get(&task.id).unwrap().external_ref.as_deref(), Some("fixy:w1/i1"));
    assert_eq!(fake.requests("GET /workspaces/w1/items"), 0);
    {
        let board = board.lock().unwrap();
        assert_eq!(board.made[0]["projectId"], "p1");
        assert_eq!(board.made[0]["title"], "Add CSV export");
        assert_eq!(board.made[0]["assignee"], "u1");
    }

    let fields = json!({
        "title": "Fix the login form",
        "description": "Restore keyboard submission",
        "assignee": "u2",
        "dueDate": "2026-12-08",
        "priority": 2,
        "status": "in_progress",
    });
    let edited = call(json!({"action": "edit", "item": "a1", "fields": fields})).await;
    assert_eq!(edited.is_error, Some(false));
    let edited = edited.structured_content.unwrap();
    assert_eq!(edited, json!({"external_ref":"fixy:w1/a1","item":{"id":"a1","version":2}}));
    {
        let mut board = board.lock().unwrap();
        let item = board.item();
        for (field, value) in fields.as_object().unwrap() {
            assert_eq!(item[field], *value, "{field}");
        }
        board.fields.insert("title".into(), json!("Fix the signup form too"));
        board.version += 1;
    }

    let stale = call(json!({"action": "edit", "item": "a1", "fields": {"title": "Fix login only"}})).await;
    assert_eq!(stale.is_error, Some(true));
    assert_eq!(stale.structured_content.unwrap()["code"], "fixy_conflict");
    let item = board.lock().unwrap().item();
    assert_eq!(item["title"], "Fix the signup form too");
    assert_eq!(item["version"], 3);

    client.cancel().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn closing_through_the_core_close_path_writes_the_ticket_back() {
    use crate::mcp::CasCore;
    use crate::mcp::tools::{IdRequest, TaskCloseRequest};
    use cas_types::{Agent, AgentRole};
    use rmcp::handler::server::wrapper::Parameters;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let board = Arc::new(Mutex::new(Board { status: "todo".into(), version: 1, ..Board::default() }));
    let fake = board_fake(&board);
    let root = env.home().join("work");
    let cas_dir = project(&root, "alpha", &fake);
    env.set("GIT_CEILING_DIRECTORIES", &root);
    env.set("CAS_ROOT", &cas_dir);
    connect(&cas_dir, &Config::load(&cas_dir).unwrap(), || Ok("good-key".into())).unwrap();
    crate::store::open_store(&cas_dir).unwrap().init().unwrap();
    crate::store::open_task_store(&cas_dir).unwrap().init().unwrap();
    crate::store::open_rule_store(&cas_dir).unwrap().init().unwrap();
    crate::store::open_skill_store(&cas_dir).unwrap().init().unwrap();
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    agents.register(&Agent::new_with_role("fixy-test".into(), "test-agent".into(), AgentRole::Standard)).unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing("fixy-test".into());

    let create = json!({"title": "Fix login", "depth": "light", "risk": "none", "external_ref": "fixy:w1/a1"});
    core.cas_task_create(Parameters(serde_json::from_value(create).unwrap())).await.unwrap();
    let store = crate::store::open_task_store(&cas_dir).unwrap();
    let id = store.list(None).unwrap().into_iter().find(|task| task.external_ref.as_deref() == Some("fixy:w1/a1")).unwrap().id;
    core.cas_task_start(Parameters(IdRequest { id: id.clone() })).await.unwrap();
    core.cas_task_close(Parameters(TaskCloseRequest {
        no_delivery: None,
        stranded_branch_override: None,
        id: id.clone(),
        reason: Some("Shipped the login fix".into()),
        supervisor_override: None,
        search_manifest: None,
        commit_receipt: None,
    }))
    .await
    .unwrap();
    assert_eq!(store.get(&id).unwrap().status, TaskStatus::Closed);

    let written = || {
        let board = board.lock().unwrap();
        (board.status.clone(), board.notes.len())
    };
    for _ in 0..300 {
        if written() == ("done".to_owned(), 1) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(written(), ("done".to_owned(), 1));
    assert!(board.lock().unwrap().notes[0]["message"].as_str().unwrap().contains("Shipped the login fix"));
}

#[test]
fn a_worker_reaches_its_tickets_attachments_by_task_id_and_a_delete_asks_first() {
    #[derive(clap::Parser)]
    struct Fixy {
        #[command(subcommand)]
        command: crate::cli::fixy_cmd::FixyCommands,
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let board = Arc::new(Mutex::new(Board { status: "todo".into(), version: 1, ..Board::default() }));
    let fake = board_fake(&board);
    let root = env.home().join("work");
    let cas_dir = project(&root, "alpha", &fake);
    env.set("GIT_CEILING_DIRECTORIES", &root);
    connect(&cas_dir, &Config::load(&cas_dir).unwrap(), || Ok("good-key".into())).unwrap();
    let store = crate::store::open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let mut task = Task::new(store.generate_id().unwrap(), "Fix login".into());
    task.external_ref = Some("fixy:w1/a1".into());
    store.add(&task).unwrap();

    let files = tempfile::tempdir().unwrap();
    let file = |name: &str, text: &str| {
        let path = files.path().join(name);
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let (brief, sheet, saved) = (file("brief.txt", "first draft"), file("sheet.csv", "a,b\n1,2\n"), file("saved.csv", "local edits"));
    let cas = |args: &[&str], confirm: &dyn Fn(&str) -> anyhow::Result<bool>| {
        let parsed = <Fixy as clap::Parser>::try_parse_from(std::iter::once("fixy").chain(args.iter().copied())).unwrap();
        crate::cli::fixy_cmd::run(&parsed.command, &cas_dir, false, false, confirm)
    };
    let unasked = |_: &str| -> anyhow::Result<bool> { panic!("--yes deletes without asking") };
    let refuse = |_: &str| -> anyhow::Result<bool> { Ok(false) };
    let id = task.id.as_str();

    cas(&["attachment", "upload", id, brief.as_str()], &unasked).unwrap();
    // Fixy refuses a video with HTTP 400; the error names the type and the url-asset route.
    let clip = file("clip.mp4", "not really a video");
    let refused = format!("{:#}", cas(&["attachment", "upload", id, clip.as_str()], &unasked).unwrap_err());
    assert!(refused.contains("clip.mp4 (application/octet-stream)") && refused.contains("--set kind=url"), "{refused}");
    assert_eq!(board.lock().unwrap().attachments.len(), 1, "a refused file attaches nothing");
    cas(&["attachment", "replace", id, "r1", sheet.as_str()], &unasked).unwrap();
    cas(&["attachment", "rename", id, "r1", "data.csv"], &unasked).unwrap();
    let download = ["attachment", "download", id, "r1", "--output", saved.as_str()];
    let refused = cas(&download, &unasked).unwrap_err();
    assert_eq!(refused.downcast_ref::<std::io::Error>().map(std::io::Error::kind), Some(std::io::ErrorKind::AlreadyExists));
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "local edits");
    cas(&[download.as_slice(), &["--force"]].concat(), &unasked).unwrap();
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "a,b\n1,2\n");
    {
        let board = board.lock().unwrap();
        assert_eq!(board.attachments.len(), 1);
        assert_eq!(board.attachments[0]["fileName"], "data.csv");
        assert_eq!(board.attachments[0]["mimeType"], "text/csv");
        assert_eq!(board.version, 4);
        assert!(!board.key_leaked_to_storage);
    }

    cas(&["attachment", "delete", id, "r1"], &refuse).unwrap();
    assert_eq!((board.lock().unwrap().attachments.len(), fake.requests("DELETE /workspaces/w1/items/a1/attachments/r1")), (1, 0));
    cas(&["attachment", "delete", id, "r1", "--yes"], &unasked).unwrap();
    let board = board.lock().unwrap();
    assert!(board.attachments.is_empty());
    assert_eq!(board.version, 5);
}
