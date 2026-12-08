//! A run's job dependencies, read from the workflow file's `needs`.
//!
//! The Actions API names a run's jobs but not what they wait for. A job is
//! listed under its `name:` template (`${{ … }}` filled per matrix cell) or its
//! key; a job that calls a reusable workflow prefixes its callees' names with
//! `<caller name> / `. Dependencies are never guessed from timing.

use regex::Regex;
use serde_yaml::Value;

use super::collect::Job;

struct Entry {
    scope: usize,
    key: String,
    display_name_pattern: Regex,
    literal_specificity: usize,
    calls: bool,
    /// A reusable call's `needs` gate every job it expands to, so those join each callee job's.
    needs: Vec<(usize, String)>,
}

fn template(name: &str) -> String {
    let mut src = String::new();
    let mut rest = name;
    while let Some(open) = rest.find("${{") {
        src.push_str(&regex::escape(&rest[..open]));
        src.push_str(".*");
        rest = rest[open..].find("}}").map_or("", |close| &rest[open + close + 2..]);
    }
    src + &regex::escape(rest)
}

fn load(yaml: &str, prefix: &str, inherited: &[(usize, String)], fetch: &dyn Fn(&str) -> Option<String>, scopes: &mut usize, out: &mut Vec<Entry>) {
    let Ok(doc) = serde_yaml::from_str::<Value>(yaml) else { return };
    let Some(jobs) = doc.get("jobs").and_then(Value::as_mapping) else { return };
    let scope = *scopes;
    *scopes += 1;
    for (key, job) in jobs {
        let Some(key) = key.as_str() else { continue };
        let name = match job.get("name").and_then(Value::as_str) {
            Some(name) => template(name),
            None => format!("{}(?: \\(.*\\))?", regex::escape(key)),
        };
        let own = format!("{prefix}{name}");
        let uses = job.get("uses").and_then(Value::as_str);
        let src = if uses.is_some() { format!("{own} / .*") } else { own.clone() };
        let listed = match job.get("needs") {
            Some(Value::String(one)) => vec![one.as_str()],
            Some(Value::Sequence(many)) => many.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        let needs: Vec<(usize, String)> = listed.into_iter().map(|k| (scope, k.to_string())).chain(inherited.iter().cloned()).collect();
        let Ok(display_name_pattern) = Regex::new(&format!("^{src}$")) else { continue };
        out.push(Entry {
            scope,
            key: key.to_string(),
            display_name_pattern,
            literal_specificity: src.replace(".*", "").len(),
            calls: uses.is_some(),
            needs: needs.clone(),
        });
        if let Some(callee) = uses.and_then(|u| u.strip_prefix("./")).and_then(fetch) {
            load(&callee, &format!("{own} / "), &needs, fetch, scopes, out);
        }
    }
}

/// For each of `jobs`, the ids of the jobs it needs. `fetch` returns a
/// workflow file's text at the run's commit. A job whose name matches no
/// single workflow job (or a workflow that cannot be read) gets none.
pub fn resolve(path: &str, jobs: &[Job], fetch: &dyn Fn(&str) -> Option<String>) -> Vec<Vec<u64>> {
    let mut entries = Vec::new();
    if let Some(text) = fetch(path) {
        load(&text, "", &[], fetch, &mut 0, &mut entries);
    }
    let owner: Vec<Option<usize>> = jobs
        .iter()
        .map(|j| {
            let hits: Vec<(usize, usize)> =
                entries.iter().enumerate().filter(|(_, e)| !e.calls && e.display_name_pattern.is_match(&j.name)).map(|(i, e)| (e.literal_specificity, i)).collect();
            let best = hits.iter().map(|h| h.0).max()?;
            let mut top = hits.iter().filter(|h| h.0 == best);
            let first = top.next()?;
            top.next().is_none().then_some(first.1)
        })
        .collect();
    jobs.iter()
        .zip(&owner)
        .map(|(j, own)| {
            let Some(e) = own.map(|i| &entries[i]) else { return Vec::new() };
            let mut ids: Vec<u64> = Vec::new();
            for need in e.needs.iter().filter_map(|(scope, k)| entries.iter().position(|n| n.scope == *scope && n.key == *k)) {
                for (other, o) in jobs.iter().zip(&owner) {
                    let needed = if entries[need].calls { entries[need].display_name_pattern.is_match(&other.name) } else { *o == Some(need) };
                    if needed && other.id != j.id && !ids.contains(&other.id) {
                        ids.push(other.id);
                    }
                }
            }
            ids
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::ci_audit::detect::tests::cassy;

    const MERGE_QUEUE: &str = "
jobs:
  validation:
    name: Merge queue proof
    uses: ./.github/workflows/ci.yml
  fast-validation:
    name: Fast Validation
    needs: validation
";
    const CI: &str = "
jobs:
  ci-diff:
    name: Classify CI diff
  suite-build:
    name: Fast Validation — suite archive build
    needs: [ci-diff]
  suite-shards:
    name: Fast Validation — suite shard ${{ matrix.shard }}/3
    needs: [ci-diff, suite-build]
  fast-validation:
    name: \"${{ inputs.full-set && 'Full-set gate' || 'Fast Validation' }}\"
    needs: [ci-diff, suite-build, suite-shards]
";

    #[test]
    fn needs_follow_the_workflow_through_a_reusable_caller() {
        let run = cassy().runs.into_iter().find(|r| r.id == 46780817731).expect("recorded full validation");
        let fetch = |p: &str| match p {
            ".github/workflows/full-validation.yml" => Some(MERGE_QUEUE.to_string()),
            ".github/workflows/ci.yml" => Some(CI.to_string()),
            _ => None,
        };
        let got = resolve(".github/workflows/full-validation.yml", &run.jobs, &fetch);
        let needs = |id: u64| {
            let mut ids = got[run.jobs.iter().position(|j| j.id == id).expect("job")].clone();
            ids.sort_unstable();
            ids
        };
        let (classify, build, shards) = (143118247962, 143118636155, [143122739857, 143122739936, 143122739964]);
        assert_eq!(needs(classify), Vec::<u64>::new());
        for shard in shards {
            assert_eq!(needs(shard), [classify, build], "shard {shard} waits for the build only");
        }
        let gate = needs(143126209212);
        assert!(shards.iter().chain([&classify, &build]).all(|id| gate.contains(id)), "{gate:?}");
        assert!(needs(143126492945).contains(&143126209212), "the caller's jobs are what Fast Validation needs");
    }

    const RELEASE: &str = "
jobs:
  detect:
    name: Detect release version change
  lookup-linux:
    name: Look up Linux prebuilt artifact
    needs: detect
  build-linux:
    name: Build Linux release artifact (fallback)
    needs: lookup-linux
    uses: ./.github/workflows/release-prebuild.yml
";
    const PREBUILD: &str = "
jobs:
  detect:
    name: Detect release version change
  prebuild-linux:
    name: Prebuild Linux x86_64
    needs: detect
";

    #[test]
    fn a_call_hands_its_own_needs_to_every_job_it_expands_to() {
        let run = cassy().runs.into_iter().find(|r| r.id == 46925544920).expect("recorded release run");
        let fetch = |p: &str| match p {
            ".github/workflows/release.yml" => Some(RELEASE.to_string()),
            ".github/workflows/release-prebuild.yml" => Some(PREBUILD.to_string()),
            _ => None,
        };
        let got = resolve(".github/workflows/release.yml", &run.jobs, &fetch);
        let (lookup, skipped_detect, prebuild) = (143619304500, 143619463122, 143619461166);
        let mut needs = got[run.jobs.iter().position(|j| j.id == prebuild).expect("prebuild")].clone();
        needs.sort_unstable();
        assert_eq!(needs, [lookup, skipped_detect], "the skipped callee entry does not hide the caller's lookup");
    }
}
