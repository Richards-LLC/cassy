use super::*;

pub(super) fn wp10_css_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

pub(super) fn wp10_entries(group: &serde_json::Value) -> Vec<(&String, &serde_json::Value)> {
    group
        .as_object()
        .expect("token group is an object")
        .iter()
        .filter(|(name, _)| !name.starts_with('$'))
        .collect()
}

pub(super) fn wp10_expected_colors(
    color: &serde_json::Value,
    mode: &str,
) -> BTreeMap<String, String> {
    let mut vars = BTreeMap::new();
    for (role, token) in wp10_entries(&color[mode]) {
        vars.insert(format!("--{role}"), wp10_css_value(&token["$value"]));
    }
    for group in ["series", "magnitude", "polarity"] {
        let values = color[group][mode]["$value"].as_array().expect("color ramp");
        for (index, value) in values.iter().enumerate() {
            vars.insert(format!("--{group}-{}", index + 1), wp10_css_value(value));
        }
    }
    vars.insert(
        "--series-neutral".to_string(),
        wp10_css_value(&color["series-neutral"][mode]["$value"]),
    );
    vars
}

pub(super) fn wp10_css_vars(block: &str) -> BTreeMap<String, String> {
    block
        .lines()
        .filter_map(|line| {
            let (name, value) = line.trim().split_once(": ")?;
            name.starts_with("--")
                .then(|| (name.to_string(), value.trim_end_matches(';').to_string()))
        })
        .collect()
}
