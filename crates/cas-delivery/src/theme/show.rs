//! Supervisor-fired firework shows.
//!
//! A supervisor sends a show with `theme action=celebrate`: a list of shells,
//! each a burst with its own shape, place, size, angle, colours and timing.
//! [`validate`] checks it against `hub-web/firework-show.json`, the same table
//! Commander reads to draw it, and fills every default, so what is stored and
//! announced is complete and the page never guesses. [`ShowStore`] keeps the
//! newest shows with their authors beside the theme state; the hub watches it
//! and announces each new one as `show_fired` (see `hub::watch_theme`).

mod saved;

pub(crate) use saved::{delete_saved, list_saved, play_saved, rename_saved, save};

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, Duration, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::store::Author;
use super::{Refusal, RefusalCode};

static TABLE: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../hub-web/firework-show.json")).expect("hub-web/firework-show.json is valid JSON")
});

/// The table the page reads too: limits, shape defaults, colour roles, presets.
pub fn table() -> &'static Value {
    &TABLE
}

/// `(min, max)` of the limit called `name`.
fn range(name: &str) -> (f64, f64) {
    let limit = &table()["limits"][name];
    match (limit["min"].as_f64(), limit["max"].as_f64()) {
        (Some(min), Some(max)) => (min, max),
        _ => panic!("hub-web/firework-show.json has no limits.{name} with a min and a max"),
    }
}

fn names(section: &str) -> Vec<String> {
    table()[section].as_object().map(|entries| entries.keys().cloned().collect::<Vec<String>>()).unwrap_or_default()
}

fn bad(at: &str, why: impl std::fmt::Display) -> Refusal {
    Refusal::new(RefusalCode::OutOfBounds, format!("{at}: {why}"))
}

fn unwritable(error: impl std::fmt::Display) -> Refusal {
    Refusal::new(RefusalCode::HubStateUnwritable, format!("the show could not be saved: {error}"))
}

/// A whole number is stored as one, so a table value and its normalised copy are equal.
fn num(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 1e12 { json!(value as i64) } else { json!(value) }
}

fn number(at: &str, value: &Value, limit: &str, whole: bool) -> Result<f64, Refusal> {
    let (min, max) = range(limit);
    let Some(found) = value.as_f64() else {
        return Err(bad(at, format!("must be a number from {min} to {max}")));
    };
    if found < min || found > max {
        return Err(bad(at, format!("{found} is outside {min} to {max}")));
    }
    if whole && found.fract() != 0.0 {
        return Err(bad(at, format!("{found} must be a whole number")));
    }
    Ok(found)
}

/// A field that is present and not null.
fn present<'a>(shell: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    shell.get(name).filter(|value| !value.is_null())
}

fn colours_of(at: &str, raw: &Value) -> Result<Vec<Value>, Refusal> {
    let (min, max) = range("colours");
    let Some(list) = raw.as_array() else {
        return Err(bad(at, "must be a list of colours"));
    };
    if (list.len() as f64) < min || (list.len() as f64) > max {
        return Err(bad(at, format!("{} colours is outside {min} to {max}", list.len())));
    }
    list.iter()
        .enumerate()
        .map(|(index, item)| -> Result<Value, Refusal> {
            let here = format!("{at}[{index}]");
            let Some(text) = item.as_str() else {
                return Err(bad(&here, "must be text"));
            };
            if table()["roles"].get(text).is_some() {
                return Ok(json!(text));
            }
            let hex = text.len() == 7 && text.starts_with('#') && text[1..].bytes().all(|byte| byte.is_ascii_hexdigit());
            if hex {
                Ok(json!(text.to_ascii_lowercase()))
            } else {
                Err(bad(&here, format!("`{text}` is not a colour: use {} or #RRGGBB", names("roles").join(", "))))
            }
        })
        .collect()
}

fn pairs_of(at: &str, raw: &Value) -> Result<Vec<Value>, Refusal> {
    let (min, max) = range("custom");
    let Some(list) = raw.as_array() else {
        return Err(bad(at, "must be a list of [angle, speed] pairs"));
    };
    if (list.len() as f64) < min || (list.len() as f64) > max {
        return Err(bad(at, format!("{} pairs is outside {min} to {max}", list.len())));
    }
    list.iter()
        .enumerate()
        .map(|(index, pair)| -> Result<Value, Refusal> {
            let here = format!("{at}[{index}]");
            let items = pair
                .as_array()
                .filter(|items| items.len() == 2)
                .ok_or_else(|| bad(&here, "must be [angle, speed]"))?;
            let angle = number(&format!("{here}[0]"), &items[0], "custom_angle", false)?;
            let speed = number(&format!("{here}[1]"), &items[1], "custom_speed", false)?;
            Ok(json!([num(angle), num(speed)]))
        })
        .collect()
}

const SHELL_FIELDS: [&str; 13] =
    ["shape", "x", "y", "delay", "size", "sparks", "spread", "rotation", "colours", "gravity", "trail", "fade", "custom"];

/// One shell with every default filled, and the sparks it adds toward the total.
fn shell_of(at: &str, raw: &Value) -> Result<(Value, f64), Refusal> {
    let Some(shell) = raw.as_object() else {
        return Err(bad(at, "must be an object"));
    };
    for key in shell.keys() {
        if !SHELL_FIELDS.contains(&key.as_str()) {
            return Err(bad(&format!("{at}.{key}"), format!("unknown field; a shell has {}", SHELL_FIELDS.join(", "))));
        }
    }
    let shapes = names("shapes").join(", ");
    let shape = match shell.get("shape").and_then(Value::as_str) {
        Some(name) if table()["shapes"].get(name).is_some() => name,
        Some(_) => return Err(bad(&format!("{at}.shape"), format!("must be one of {shapes}"))),
        None => return Err(bad(&format!("{at}.shape"), format!("is required: one of {shapes}"))),
    };
    let defaults = &table()["shapes"][shape];

    // A number the shell may leave out: its own value, else the fallback.
    let get = |name: &str, limit: &str, fallback: Option<f64>, whole: bool| -> Result<f64, Refusal> {
        let here = format!("{at}.{name}");
        match present(shell, name) {
            Some(value) => number(&here, value, limit, whole),
            None => fallback.ok_or_else(|| bad(&here, "is required")),
        }
    };
    let limit_default = |name: &str| table()["limits"][name]["default"].as_f64();

    let x = get("x", "x", limit_default("x"), false)?;
    let y = get("y", "y", limit_default("y"), false)?;
    let delay = get("delay", "delay", limit_default("delay"), true)?;
    let size = get("size", "size", limit_default("size"), false)?;
    let spread = get("spread", "spread", limit_default("spread"), false)?;
    let rotation = get("rotation", "rotation", limit_default("rotation"), false)?;
    let gravity = get("gravity", "gravity", defaults["gravity"].as_f64(), false)?;
    let trail = get("trail", "trail", defaults["trail"].as_f64(), false)?;
    let fade = get("fade", "fade", defaults["fade"].as_f64(), true)?;

    let custom = if shape == "custom" {
        let Some(list) = present(shell, "custom") else {
            return Err(bad(&format!("{at}.custom"), "is required for shape custom: a list of [angle, speed] pairs"));
        };
        Some(pairs_of(&format!("{at}.custom"), list)?)
    } else if present(shell, "custom").is_some() {
        return Err(bad(&format!("{at}.custom"), "belongs to shape custom; use it only there"));
    } else {
        None
    };
    let sparks = match &custom {
        Some(list) => {
            if present(shell, "sparks").is_some() {
                return Err(bad(&format!("{at}.sparks"), "a custom shell has as many sparks as `custom` has pairs; leave it out"));
            }
            list.len() as f64
        }
        None => get("sparks", "sparks", defaults["sparks"].as_f64(), true)?,
    };
    let colours = match present(shell, "colours") {
        Some(value) => colours_of(&format!("{at}.colours"), value)?,
        None => defaults["colours"].as_array().cloned().unwrap_or_default(),
    };

    let mut shell = Map::new();
    shell.insert("shape".into(), json!(shape));
    for (name, value) in [
        ("x", x),
        ("y", y),
        ("delay", delay),
        ("size", size),
        ("sparks", sparks),
        ("spread", spread),
        ("rotation", rotation),
        ("gravity", gravity),
        ("trail", trail),
        ("fade", fade),
    ] {
        shell.insert(name.into(), num(value));
    }
    shell.insert("colours".into(), Value::Array(colours));
    if let Some(list) = custom {
        shell.insert("custom".into(), Value::Array(list));
    }
    Ok((Value::Object(shell), defaults["weight"].as_f64().unwrap_or(1.0) * sparks))
}

/// A show as a supervisor sends it, or the name of a preset: the checked show
/// with every default filled in, or the first field out of bounds.
pub fn validate(raw: Value) -> Result<Value, Refusal> {
    let Some(show) = raw.as_object() else {
        return Err(bad("show", "must be an object with a `shells` list, or the name of a preset"));
    };
    for key in show.keys() {
        if key != "name" && key != "shells" {
            return Err(bad(&format!("show.{key}"), "unknown field; a show has `name` and `shells`"));
        }
    }
    let name = match show.get("name").filter(|value| !value.is_null()) {
        None => None,
        Some(Value::String(text)) => {
            let (min, max) = range("name");
            let length = text.chars().count() as f64;
            if length < min || length > max || text.chars().any(char::is_control) {
                return Err(bad("name", format!("must be {min} to {max} characters on one line")));
            }
            Some(text.clone())
        }
        Some(_) => return Err(bad("name", "must be text")),
    };
    let Some(list) = show.get("shells").and_then(Value::as_array) else {
        return Err(bad("shells", "is required: a list of shells"));
    };
    let (min, max) = range("shells");
    if (list.len() as f64) < min || (list.len() as f64) > max {
        return Err(bad("shells", format!("{} shells is outside {min} to {max}", list.len())));
    }
    let mut shells = Vec::with_capacity(list.len());
    let mut sparks = 0.0;
    for (index, shell) in list.iter().enumerate() {
        let (shell, weight) = shell_of(&format!("shells[{index}]"), shell)?;
        shells.push(shell);
        sparks += weight;
    }
    let (_, cap) = range("total_sparks");
    if sparks > cap {
        return Err(bad("shells", format!("{sparks} sparks in all is over the {cap} limit; use fewer shells or fewer sparks")));
    }
    let mut checked = Map::new();
    if let Some(name) = name {
        checked.insert("name".into(), json!(name));
    }
    checked.insert("shells".into(), Value::Array(shells));
    Ok(Value::Object(checked))
}

/// A preset's name, or JSON text, becomes the show it spells; anything else
/// is passed on as it is.
pub fn resolve(raw: Value) -> Result<Value, Refusal> {
    match raw {
        Value::String(text) => {
            if let Some(preset) = table()["presets"].get(text.trim()) {
                return Ok(preset.clone());
            }
            serde_json::from_str(&text).map_err(|_| bad("show", format!("`{text}` is neither a preset ({}) nor JSON", names("presets").join(", "))))
        }
        other => Ok(other),
    }
}

/// Milliseconds from the start of a checked show to its last spark going out.
pub fn duration_ms(show: &Value) -> u64 {
    let launch = table()["timing"]["launch_ms"].as_u64().unwrap_or(0);
    show["shells"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|shell| shell["delay"].as_u64().unwrap_or(0) + launch + shell["fade"].as_u64().unwrap_or(0))
        .max()
        .unwrap_or(0)
}

/// What `theme read` says about writing a show.
pub fn vocabulary() -> Value {
    json!({
        "what": "theme action=celebrate show={...} fires a firework show in every Commander open on this machine's hub, at once: a list of shells, each one burst. The preset names and the example below are shows too.",
        "library": "Use list_shows to see named team shows, and play_show with name to fire one. Use save_show with name, optional description, and either show or a show_seq from recent shows. Use rename_show with name and new_name, and delete_show with name. The built-in release show is always available and immutable.",
        "limits": table()["limits"],
        "timing": table()["timing"],
        "shapes": table()["shapes"],
        "colour_roles": names("roles"),
        "coordinates": "x and y are fractions of the window from its top left. Angles are degrees clockwise from straight up. delay is when the rocket leaves, and it bursts launch_ms later. size 1 is a burst whose radius is a third of the window's short side, kept between 100 and 190 pixels. spread squeezes a shape into an arc of that many degrees centred on rotation; at 360, rotation turns the whole shape. gravity 0 floats, 1 droops gently, 2.5 is heavy. trail is the streak behind each spark. fade is how long a spark glows, in milliseconds. Colours are theme roles or #RRGGBB; a colour that would not read on the page is moved in lightness only.",
        "rails": "One show every rate_limit_secs. Reduced motion and hidden tabs play nothing, a show takes no clicks, and a show that cannot keep its frame budget ends early.",
        "presets": names("presets"),
        "example": table()["examples"]["heart_then_willows"],
    })
}

/// One show as fired, and who fired it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShowRecord {
    /// 1 for the first show this machine ever fired, then one more each time.
    pub seq: u64,
    pub author: Author,
    pub fired_at: DateTime<Utc>,
    /// The checked show, defaults filled.
    pub show: Value,
}

impl ShowRecord {
    /// The line `theme read` keeps for a show.
    pub fn summary(&self) -> Value {
        json!({
            "seq": self.seq,
            "name": self.show["name"],
            "author": self.author,
            "fired_at": self.fired_at,
            "shells": self.show["shells"].as_array().map_or(0, Vec::len),
        })
    }
}

/// Every show's record this machine keeps, newest first.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ShowLog {
    pub seq: u64,
    pub fired: Vec<ShowRecord>,
}

/// The hub's show log, `~/.cas/hub/theme/shows.json`, beside the theme state.
#[derive(Debug, Clone)]
pub struct ShowStore {
    dir: PathBuf,
}

impl ShowStore {
    /// The log in the theme directory `dir`.
    pub fn new(dir: &Path) -> Self {
        Self { dir: dir.to_owned() }
    }

    fn path(&self) -> PathBuf {
        self.dir.join("shows.json")
    }

    pub fn read(&self) -> anyhow::Result<ShowLog> {
        match std::fs::read(self.path()) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(ShowLog::default()),
            Err(error) => Err(error.into()),
        }
    }

    /// Records `show` as fired by `author` at `now`, unless one was fired
    /// within the last `rate_limit_secs`. The hub announces the new record.
    pub fn fire(&self, show: Value, author: Author, now: DateTime<Utc>) -> Result<ShowRecord, Refusal> {
        std::fs::create_dir_all(&self.dir).map_err(unwritable)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("shows.lock"))
            .map_err(unwritable)?;
        lock.lock_exclusive().map_err(unwritable)?;
        let mut log = self.read().map_err(unwritable)?;
        let interval = Duration::seconds(table()["timing"]["rate_limit_secs"].as_i64().unwrap_or(10));
        if let Some(retry_at) = log.fired.first().map(|last| last.fired_at + interval)
            && now < retry_at
        {
            return Err(Refusal {
                retry_at: Some(retry_at),
                ..Refusal::new(RefusalCode::ShowRateLimited, format!("one show every {} seconds", interval.num_seconds()))
            });
        }
        log.seq += 1;
        let record = ShowRecord { seq: log.seq, author, fired_at: now, show };
        log.fired.insert(0, record.clone());
        log.fired.truncate(table()["timing"]["history"].as_u64().unwrap_or(10) as usize);
        let temporary = tempfile::NamedTempFile::new_in(&self.dir).map_err(unwritable)?;
        serde_json::to_writer_pretty(temporary.as_file(), &log).map_err(unwritable)?;
        temporary.as_file().sync_all().map_err(unwritable)?;
        temporary.persist(self.path()).map_err(unwritable)?;
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 7, 19, minute, 0).unwrap()
    }

    fn supervisor() -> Author {
        Author { name: "agile-hawk-33".into(), role: "supervisor".into() }
    }

    /// The table's presets are already what the validator would store, and its
    /// examples are shows it accepts, so the page can draw a preset as written.
    #[test]
    fn the_tables_presets_and_examples_pass_the_validator() {
        for preset in table()["presets"].as_object().unwrap().values() {
            assert_eq!(&validate(preset.clone()).unwrap(), preset);
        }
        for example in table()["examples"].as_object().unwrap().values() {
            validate(example.clone()).unwrap();
        }
        assert_eq!(resolve(json!("release")).unwrap(), table()["presets"]["release"]);
    }

    /// A shell that names only its shape gets that shape's own look.
    #[test]
    fn a_shell_that_names_only_its_shape_gets_the_shapes_defaults() {
        let show = validate(json!({"shells": [{"shape": "heart"}, {"shape": "custom", "custom": [[0, 0.5], [120, 0.9], [-120, 0.9]]}]})).unwrap();
        let heart = &show["shells"][0];
        assert_eq!((heart["sparks"].as_u64(), heart["x"].as_f64(), heart["colours"][0].as_str()), (Some(72), Some(0.5), Some("#f14b78")));
        assert_eq!(show["shells"][1]["sparks"], 3);
        assert_eq!(duration_ms(&show), 700 + 1700);
    }

    /// Every bound is the table's, and the refusal says which field broke it.
    #[test]
    fn an_out_of_bounds_show_is_refused_naming_the_field() {
        let many = |count: usize, shell: Value| {
            let shells: Vec<Value> = vec![shell; count];
            json!({ "shells": shells })
        };
        for (show, field) in [
            (json!({"shells": [{"shape": "heart"}, {"shape": "peony", "size": 9}]}), "shells[1].size"),
            (json!({"shells": [{"shape": "tulip"}]}), "shells[0].shape"),
            (json!({"shells": [{"shape": "ring", "delay": 8001}]}), "shells[0].delay"),
            (json!({"shells": [{"shape": "ring", "colours": ["action", "red"]}]}), "shells[0].colours[1]"),
            (json!({"shells": [{"shape": "ring", "sparks": 12.5}]}), "shells[0].sparks"),
            (json!({"shells": [{"shape": "ring", "colour": ["action"]}]}), "shells[0].colour"),
            (json!({"shells": [{"shape": "custom", "custom": [[0, 0.5], [90, 2.0], [180, 0.5]]}]}), "shells[0].custom[1][1]"),
            (json!({"shells": [{"shape": "ring", "custom": [[0, 1], [1, 1], [2, 1]]}]}), "shells[0].custom"),
            (json!({"shells": [], "name": "empty"}), "shells"),
            (many(13, json!({"shape": "ring"})), "shells"),
            (many(12, json!({"shape": "peony", "sparks": 100})), "shells"),
            (json!({"shells": [{"shape": "ring"}], "title": "x"}), "show.title"),
        ] {
            let refusal = validate(show).unwrap_err();
            assert_eq!(refusal.code, RefusalCode::OutOfBounds);
            assert!(refusal.message.starts_with(&format!("{field}:")), "{field}: {}", refusal.message);
        }
    }

    /// One show runs at a time per machine, and each is kept with its author.
    #[test]
    fn shows_are_kept_with_their_author_and_fired_one_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let store = ShowStore::new(dir.path());
        let show = validate(json!({"shells": [{"shape": "ring"}]})).unwrap();

        assert_eq!(store.fire(show.clone(), supervisor(), at(0)).unwrap().seq, 1);
        let early = Utc.with_ymd_and_hms(2026, 12, 7, 19, 0, 9).unwrap();
        let limited = store.fire(show.clone(), supervisor(), early).unwrap_err();
        assert_eq!(limited.code, RefusalCode::ShowRateLimited);
        assert_eq!(limited.retry_at, Some(Utc.with_ymd_and_hms(2026, 12, 7, 19, 0, 10).unwrap()));

        let other = Author { name: "wise-tiger-58".into(), role: "standard".into() };
        for minute in 1..=11 {
            store.fire(show.clone(), other.clone(), at(minute)).unwrap();
        }
        let log = store.read().unwrap();
        assert_eq!(log.seq, 12);
        assert_eq!(log.fired.len(), 10);
        assert_eq!((log.fired[0].seq, log.fired[0].author.name.as_str()), (12, "wise-tiger-58"));
    }
}
