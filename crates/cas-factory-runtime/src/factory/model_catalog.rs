use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use cas_mux::SupervisorCli;
pub use cas_delivery::factory_wire::model_catalog::{ModelList, ModelOption, ModelSpeed};
use chrono::Utc;
use serde_json::Value;

pub trait ModelSource: Send + Sync {
    fn agy_models_text(&self) -> Option<String>;
}

static SOURCE: crate::host_slot::Slot<dyn ModelSource> = OnceLock::new();

pub fn install<H: ModelSource + 'static>(source: &'static H) {
    crate::host_slot::install(&SOURCE, source as &'static dyn ModelSource, std::any::TypeId::of::<H>());
}

fn model_source() -> &'static dyn ModelSource {
    crate::host_slot::get(&SOURCE).expect("Cassy model source is not installed")
}

const EFFORT_ORDER: [&str; 7] = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
const AGY_REFRESH: Duration = Duration::from_secs(600);
const AGY_RETRY: Duration = Duration::from_secs(60);
const REGISTRY_SOURCE: &str = "Cassy lane registry";

struct Entry {
    list: Option<ModelList>,
    tried: Instant,
    ok: bool,
}

type Key = (SupervisorCli, PathBuf);

fn cache() -> &'static Mutex<HashMap<Key, Entry>> {
    static CACHE: OnceLock<Mutex<HashMap<Key, Entry>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

pub fn pick_is_session_only(cli: SupervisorCli) -> bool {
    cli == SupervisorCli::Codex
}

/// Both the picker and command admission run on blocking workers. Keep served
/// IDs out of the account cache so a direct session never inherits them.
pub fn session_model_list(
    cli: SupervisorCli,
    account_dir: Option<&Path>,
    gateway_root: Option<&Path>,
    max_age: Duration,
) -> Option<ModelList> {
    let mut list = model_list(cli, account_dir)?;
    if cli == SupervisorCli::Claude && let Some(root) = gateway_root {
        let served = cas_mux::gateway::claude_supervisor_models(root, max_age).unwrap_or_default();
        let efforts = ordered(list.models.iter().flat_map(|model| model.efforts.iter().cloned()));
        let mut found = false;
        for id in served {
            if !id.starts_with("claude-") || id.trim() != id || !cas_factory::is_claude_model_slug(&id) {
                continue;
            }
            found = true;
            if !list.models.iter().any(|model| model.id == id) {
                list.models.push(ModelOption {
                    label: claude_label(&id), id, group: String::new(),
                    efforts: efforts.clone(), speeds: Vec::new(),
                });
            }
        }
        if found {
            // A gateway account need not have a local Claude profile.
            list.stale &= list.source != REGISTRY_SOURCE;
            list.source = "the home gateway and local Claude options";
        } else {
            list.stale = true;
        }
    }
    Some(list)
}

pub fn model_list(cli: SupervisorCli, account_dir: Option<&Path>) -> Option<ModelList> {
    let home = dirs::home_dir()?;
    let dir = account_dir.map(Path::to_path_buf).unwrap_or_else(|| {
        home.join(match cli {
            SupervisorCli::Codex => ".codex",
            SupervisorCli::Grok => ".grok",
            SupervisorCli::Agy => ".gemini",
            _ => ".claude",
        })
    });
    let key = (cli, dir);
    if cli == SupervisorCli::Agy
        && let Some(held) = held(&key)
    {
        return Some(held);
    }
    let read = match cli {
        SupervisorCli::Claude => claude_models(&home, &key.1).map(|models| (models, "Cassy lane registry and the account's saved options")),
        SupervisorCli::Codex => read_json(&key.1.join("models_cache.json")).map(|json| (codex_models(&json), "Codex models cache")),
        SupervisorCli::Grok => read_json(&key.1.join("models_cache.json")).map(|json| (grok_models(&json), "Grok models cache")),
        SupervisorCli::Agy => model_source().agy_models_text().map(|text| (agy_models(&text), "agy models")),
        SupervisorCli::OpenCode => return None,
    }
    .filter(|(models, _)| !models.is_empty());
    let ok = read.is_some();
    let mut cache = cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let previous = cache.remove(&key).and_then(|entry| entry.list);
    let list = match read {
        Some((models, source)) => Some(ModelList { models, source, read_at: Utc::now(), stale: false }),
        None => previous.map(|list| ModelList { stale: true, ..list }),
    };
    cache.insert(key, Entry { list: list.clone(), tried: Instant::now(), ok });
    list.or_else(|| baseline(cli))
}

fn held(key: &Key) -> Option<ModelList> {
    let cache = cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = cache.get(key)?;
    if entry.tried.elapsed() >= if entry.ok { AGY_REFRESH } else { AGY_RETRY } {
        return None;
    }
    entry.list.clone().or_else(|| baseline(key.0))
}

fn baseline(cli: SupervisorCli) -> Option<ModelList> {
    let registry = cas_factory::registry().ok()?;
    let mut rows: Vec<(String, Vec<String>)> = Vec::new();
    let default = cas_factory::default_worker_model_for_cli(cli).to_owned();
    for recipe in registry.recipes.values().filter(|recipe| recipe.harness == cli && recipe.status == cas_factory::RecipeStatus::Active) {
        let efforts = recipe.allowed_efforts.iter().map(|effort| effort.as_str().to_owned());
        match rows.iter_mut().find(|(id, _)| *id == recipe.model) {
            Some((_, known)) => known.extend(efforts),
            None => rows.push((recipe.model.clone(), efforts.collect())),
        }
    }
    if rows.is_empty() {
        rows.push((default, vec![cas_factory::default_worker_effort_for_cli(cli).as_str().to_owned()]));
    }
    let models = if cli == SupervisorCli::Agy {
        agy_rows(rows.iter().map(|(id, _)| (id.clone(), id.clone())))
    } else {
        rows.into_iter().map(|(id, efforts)| ModelOption {
            label: if cli == SupervisorCli::Claude { claude_label(&id) } else { id.clone() },
            id,
            group: String::new(),
            efforts: ordered(efforts),
            speeds: Vec::new(),
        }).collect()
    };
    Some(ModelList { models, source: REGISTRY_SOURCE, read_at: Utc::now(), stale: true })
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn ordered(efforts: impl IntoIterator<Item = String>) -> Vec<String> {
    let rank = |effort: &String| EFFORT_ORDER.iter().position(|known| known == effort).unwrap_or(EFFORT_ORDER.len());
    let mut efforts: Vec<String> = efforts.into_iter().collect();
    efforts.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.cmp(b)));
    efforts.dedup();
    efforts
}

fn text(value: &Value, pointer: &str) -> Option<String> {
    value.pointer(pointer)?.as_str().map(str::to_owned).filter(|text| !text.trim().is_empty())
}

fn claude_label(id: &str) -> String {
    let mut parts = id.trim_start_matches("claude-").split('-');
    let mut family = parts.next().unwrap_or_default().chars();
    let name: String = family.next().map(|first| first.to_uppercase().chain(family).collect()).unwrap_or_default();
    let version: Vec<&str> = parts.collect();
    if version.is_empty() { name } else { format!("{name} {}", version.join(".")) }
}

/// The registry's models plus the account's saved options; `None` when the
/// account's `.claude.json` cannot be read, so the caller keeps the last list.
fn claude_models(home: &Path, dir: &Path) -> Option<Vec<ModelOption>> {
    let saved = (dir == home.join(".claude"))
        .then(|| read_json(&home.join(".claude.json")))
        .flatten()
        .or_else(|| read_json(&dir.join(".claude.json")))?;
    let mut models = baseline(SupervisorCli::Claude).map(|list| list.models).unwrap_or_default();
    let efforts = models.iter().flat_map(|model| model.efforts.clone()).collect::<Vec<_>>();
    for option in saved["additionalModelOptionsCache"].as_array().into_iter().flatten() {
        let (Some(id), Some(label)) = (text(option, "/value"), text(option, "/label")) else { continue };
        if id.to_lowercase().contains("haiku") || models.iter().any(|model| model.id == id) {
            continue;
        }
        models.push(ModelOption { id, label, group: String::new(), efforts: ordered(efforts.clone()), speeds: Vec::new() });
    }
    Some(models)
}

fn codex_models(json: &Value) -> Vec<ModelOption> {
    json["models"].as_array().into_iter().flatten().filter(|model| model["visibility"] == "list").filter_map(|model| {
        let id = text(model, "/slug")?;
        let speeds = model["service_tiers"].as_array().into_iter().flatten().filter_map(|tier| {
            Some(ModelSpeed { id: text(tier, "/id")?, label: text(tier, "/name")? })
        }).collect::<Vec<_>>();
        Some(ModelOption {
            label: text(model, "/display_name").unwrap_or_else(|| id.clone()),
            id,
            group: String::new(),
            efforts: ordered(model["supported_reasoning_levels"].as_array().into_iter().flatten().filter_map(|level| text(level, "/effort"))),
            speeds: if speeds.is_empty() { speeds } else { [ModelSpeed { id: "standard".into(), label: "Standard".into() }].into_iter().chain(speeds).collect() },
        })
    }).collect()
}

fn grok_models(json: &Value) -> Vec<ModelOption> {
    json["models"].as_object().into_iter().flatten().filter_map(|(key, model)| {
        let info = &model["info"];
        if info["hidden"] == true {
            return None;
        }
        let id = text(info, "/id").unwrap_or_else(|| key.clone());
        Some(ModelOption {
            label: text(info, "/name").unwrap_or_else(|| id.clone()),
            id,
            group: String::new(),
            efforts: ordered(info["reasoning_efforts"].as_array().into_iter().flatten().filter_map(|effort| text(effort, "/id"))),
            speeds: Vec::new(),
        })
    }).collect()
}

fn agy_models(output: &str) -> Vec<ModelOption> {
    agy_rows(output.lines().filter_map(|line| {
        let (id, label) = line.split_once('\t')?;
        Some((id.trim().to_owned(), label.trim().to_owned()))
    }))
}

fn agy_rows(rows: impl Iterator<Item = (String, String)>) -> Vec<ModelOption> {
    let mut models: Vec<ModelOption> = Vec::new();
    for (id, label) in rows.filter(|(id, _)| !id.is_empty()) {
        let effort = EFFORT_ORDER.iter().find(|effort| id.ends_with(&format!("-{effort}")));
        let (base, label) = match effort {
            Some(effort) => {
                let base = id[..id.len() - effort.len() - 1].to_owned();
                let family = label.rsplit_once(" (").map_or_else(|| base.clone(), |(family, _)| family.to_owned());
                (base, family)
            }
            None => (id.clone(), label),
        };
        let effort = effort.map(|effort| (*effort).to_owned());
        match models.iter_mut().find(|model| model.id == base) {
            Some(model) => model.efforts = ordered(model.efforts.drain(..).chain(effort)),
            None => models.push(ModelOption {
                group: label.split_once(' ').map(|(vendor, _)| vendor.to_owned()).unwrap_or_default(),
                id: base,
                label,
                efforts: effort.into_iter().collect(),
                speeds: Vec::new(),
            }),
        }
    }
    models
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;

    fn ids(list: &ModelList) -> Vec<(&str, &[String])> {
        list.models.iter().map(|model| (model.id.as_str(), model.efforts.as_slice())).collect()
    }

    // app-test #[test]
    pub fn each_harness_reads_its_own_source_and_a_failed_read_keeps_the_last_list() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let home = env.home().to_path_buf();
        let codex = home.join(".codex");
        let grok = home.join(".grok");
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::create_dir_all(&grok).unwrap();
        std::fs::write(codex.join("models_cache.json"), serde_json::json!({"models":[
            {"slug":"gpt-6.2-sol","display_name":"GPT-6.2-Sol","visibility":"list","supported_reasoning_levels":[{"effort":"high"},{"effort":"low"},{"effort":"xhigh"}],"service_tiers":[{"id":"priority","name":"Fast"}]},
            {"slug":"gpt-reserve","display_name":"Hidden","visibility":"hide","supported_reasoning_levels":[]},
        ]}).to_string()).unwrap();
        std::fs::write(grok.join("models_cache.json"), serde_json::json!({"models":{
            "grok-4.5":{"info":{"id":"grok-4.5","name":"Grok 4.5","hidden":false,"reasoning_efforts":[{"id":"high"},{"id":"low"}]}},
            "grok-old":{"info":{"id":"grok-old","name":"Old","hidden":true}},
        }}).to_string()).unwrap();
        std::fs::write(home.join(".claude.json"), serde_json::json!({"additionalModelOptionsCache":[
            {"value":"claude-fable-5-2[1m]","label":"Fable"},{"value":"claude-haiku-5-5","label":"Haiku"},
        ]}).to_string()).unwrap();

        let owned = |efforts: &[&str]| efforts.iter().map(|effort| (*effort).to_owned()).collect::<Vec<_>>();
        let codex_list = model_list(SupervisorCli::Codex, None).unwrap();
        assert_eq!(ids(&codex_list), [("gpt-6.2-sol", owned(&["low", "high", "xhigh"]).as_slice())]);
        assert_eq!(codex_list.models[0].speeds.iter().map(|speed| speed.id.as_str()).collect::<Vec<_>>(), ["standard", "priority"]);
        assert!(!codex_list.stale);
        let grok_list = model_list(SupervisorCli::Grok, None).unwrap();
        assert_eq!(ids(&grok_list), [("grok-4.5", owned(&["low", "high"]).as_slice())]);
        let claude_list = model_list(SupervisorCli::Claude, None).unwrap();
        let claude_ids: Vec<_> = claude_list.models.iter().map(|model| model.id.as_str()).collect();
        assert!(claude_ids.contains(&"claude-fable-5-2") && claude_ids.contains(&"claude-fable-5-2[1m]"), "{claude_ids:?}");
        assert!(!claude_ids.iter().any(|id| id.contains("haiku")));
        let claude = |id: &str| claude_list.models.iter().find(|model| model.id == id).unwrap();
        assert_eq!(claude("claude-opus-5-5").label, "Opus 5.5");
        assert_eq!(claude("claude-opus-5-6").label, "Opus 5.6");
        assert_eq!(claude("claude-opus-5-6").efforts, ["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(claude("claude-sonnet-5-6").label, "Sonnet 5.6");

        std::fs::write(codex.join("models_cache.json"), "{not json").unwrap();
        let kept = model_list(SupervisorCli::Codex, None).unwrap();
        assert!(kept.stale && kept.models == codex_list.models && kept.read_at == codex_list.read_at);
        std::fs::write(home.join(".claude.json"), "{not json").unwrap();
        let kept = model_list(SupervisorCli::Claude, None).unwrap();
        assert!(kept.stale && kept.models == claude_list.models && kept.read_at == claude_list.read_at, "an unreadable account file keeps its saved options");
        std::fs::remove_file(grok.join("models_cache.json")).unwrap();
        std::fs::remove_file(codex.join("models_cache.json")).unwrap();
        let never_read = model_list(SupervisorCli::Codex, Some(&home.join(".codex-spare"))).unwrap();
        assert!(never_read.stale && !never_read.models.is_empty() && never_read.source == REGISTRY_SOURCE);
    }

    // app-test #[test]
    pub fn agy_rows_collapse_effort_suffixes_into_one_model_per_family() {
        let models = agy_models("Fetching available models...\ngemini-4-neon-high\tGemini 4 Neon (High)\ngemini-4-neon-low\tGemini 4 Neon (Low)\ngemini-pro-orchestrator-argon\tOrchestrator (Argon)\nclaude-opus-5-5-xhigh\tClaude Opus 5.5 (XHigh)\n");
        let rows: Vec<_> = models.iter().map(|model| (model.id.as_str(), model.label.as_str(), model.group.as_str(), model.efforts.join(","))).collect();
        assert_eq!(rows, [
            ("gemini-4-neon", "Gemini 4 Neon", "Gemini", "low,high".to_owned()),
            ("gemini-pro-orchestrator-argon", "Orchestrator (Argon)", "Orchestrator", String::new()),
            ("claude-opus-5-5", "Claude Opus 5.5", "Claude", "xhigh".to_owned()),
        ]);
    }
}
