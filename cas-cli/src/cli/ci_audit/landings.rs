//! Whether each change that reached the default branch had its required checks
//! green on its exact commit at the moment it landed.

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::collect::{HeadCheck, Landing, RequiredCheck, Snapshot};
use super::detect::{newest, ts};

#[derive(Serialize)]
pub struct Landings {
    /// Why no landing could be judged; null when they were.
    pub unreadable: Option<String>,
    /// Landings with every required check green when they landed.
    pub green: usize,
    /// Landings with a required check pending, red or never reported.
    pub flagged: Vec<Flagged>,
    pub unknown: Vec<Unknown>,
}

#[derive(Serialize)]
pub struct Flagged {
    /// The commit on the default branch.
    pub commit: String,
    pub pr: Option<u64>,
    pub landed_at: DateTime<Utc>,
    pub checks: Vec<NotGreen>,
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum AtLanding {
    /// No conclusion yet.
    Pending,
    /// Finished before the landing without success.
    Red,
    /// No result on the commit, then or since.
    Missing,
}

#[derive(Serialize)]
pub struct NotGreen {
    pub check: String,
    /// The commit this was judged on: the merged head, or the pushed commit itself.
    pub sha: String,
    pub at_landing: AtLanding,
    /// What that result finished as; a later rerun does not replace it.
    pub conclusion: Option<String>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
pub struct Unknown {
    pub commit: String,
    pub pr: Option<u64>,
    pub reason: &'static str,
}

pub fn judge(s: &Snapshot) -> Landings {
    let mut out = Landings { unreadable: None, green: 0, flagged: Vec::new(), unknown: Vec::new() };
    let hidden = s.required.as_ref().map(|r| r.unreadable.join(", ")).filter(|sources| !sources.is_empty());
    let (Some(landings), Some(required), None) = (&s.landings, &s.required, &hidden) else {
        out.unreadable = Some(hidden.map_or("landings not in this snapshot".into(), |h| format!("required checks not shown by {h}")));
        return out;
    };
    if required.checks.is_empty() {
        return out;
    }
    for l in landings {
        match at_landing(s, l, &required.checks) {
            Err(reason) => out.unknown.push(Unknown { commit: l.commit.clone(), pr: l.pr, reason }),
            Ok(None) => out.green += 1,
            Ok(Some(flagged)) => out.flagged.push(flagged),
        }
    }
    out
}

/// A direct push is also proven by the pushed commit's own checks: a merge can
/// run the full suite off the branch before it lands. Its head is judged first,
/// so CI that starts after the push never hides how the head's own check ended.
fn at_landing(s: &Snapshot, l: &Landing, required: &[RequiredCheck]) -> Result<Option<Flagged>, &'static str> {
    let landed_at = ts(l.landed_at.as_deref()).ok_or("landing time not recorded")?;
    let shas: Vec<&String> = l.head.iter().chain(l.pr.is_none().then_some(&l.commit)).collect();
    let mut checks = Vec::new();
    for r in required {
        let mut lacking = Vec::new();
        let mut unknown = None;
        let mut green = false;
        for &sha in &shas {
            match s.head_checks.get(sha) {
                None => unknown = Some("checks on the landed commit not readable"),
                Some(on_sha) if on_sha.iter().any(|c| c.conclusion.is_some() && ts(c.completed_at.as_deref()).is_none()) => {
                    unknown = Some("a check does not say when it finished");
                }
                Some(on_sha) => match not_green(r, sha, on_sha, landed_at) {
                    Some(found) => lacking.push(found),
                    None => green = true,
                },
            }
        }
        if green {
            continue;
        }
        if let Some(reason) = unknown {
            return Err(reason);
        }
        let reported = lacking.iter().position(|c| c.at_landing != AtLanding::Missing).unwrap_or(0);
        checks.push(lacking.swap_remove(reported));
    }
    Ok((!checks.is_empty()).then(|| Flagged { commit: l.commit.clone(), pr: l.pr, landed_at, checks }))
}

/// What `required` lacked on `sha` at `landed_at`, judged by the newest result that had started by then.
fn not_green(required: &RequiredCheck, sha: &str, on_head: &[HeadCheck], landed_at: DateTime<Utc>) -> Option<NotGreen> {
    let by_then = |at: &Option<String>| ts(at.as_deref()).is_some_and(|at| at <= landed_at);
    let current = newest(required, on_head.iter().filter(|c| by_then(&c.started_at)));
    let red = current.iter().find(|c| by_then(&c.completed_at) && c.conclusion.as_deref() != Some("success"));
    let pending = current.iter().find(|c| !by_then(&c.completed_at));
    if red.is_none() && pending.is_none() && !current.is_empty() {
        return None;
    }
    // A gate job appears only once the jobs it needs finish, and a commit
    // status ends as a new entry: then the first end after the landing counts.
    let first_end = || {
        let after = on_head.iter().filter(|c| required.accepts(c) && c.conclusion.is_some() && !by_then(&c.completed_at));
        after.min_by_key(|c| ts(c.completed_at.as_deref()))
    };
    let result = red
        .or(pending.filter(|c| c.conclusion.is_some()))
        .copied()
        .or_else(first_end)
        .or_else(|| on_head.iter().find(|c| required.accepts(c)));
    Some(NotGreen {
        check: result.map_or(&required.context, |c| &c.name).clone(),
        sha: sha.to_string(),
        at_landing: match (red, result) {
            (Some(_), _) => AtLanding::Red,
            (None, Some(_)) => AtLanding::Pending,
            (None, None) => AtLanding::Missing,
        },
        conclusion: result.and_then(|c| c.conclusion.clone()),
        completed_at: result.and_then(|c| ts(c.completed_at.as_deref())),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// PR 2990 and its head checks are GitHub's own record; the direct merge
    /// `m775e` has the cas-775e shape, whose gate job did not exist yet.
    pub(crate) fn landed() -> Snapshot {
        let text = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ci_audit/landings.json"));
        serde_json::from_str(text).expect("parse fixture")
    }

    #[test]
    fn a_landing_is_judged_by_its_required_checks_at_that_moment() {
        let mut s = landed();
        let l = judge(&s);
        let flagged: Vec<_> = l
            .flagged
            .iter()
            .flat_map(|f| f.checks.iter().map(|c| (f.pr, c.sha.as_str(), c.check.as_str(), c.at_landing, c.conclusion.as_deref())))
            .collect();
        use AtLanding::{Missing, Pending, Red};
        assert_eq!(flagged, [
            (Some(2990), "6ab80e0b1d99514c3023aa398680012dd42678c6", "Fast Validation", Pending, Some("failure")),
            (None, "lane", "Full lane / Fast Validation", Pending, Some("failure")),
            (Some(3), "h3", "Fast Validation", Pending, None),
            (None, "h4", "Fast Validation", Red, Some("failure")),
            (None, "h5", "Fast Validation", Missing, None),
        ]);
        assert_eq!(l.green, 4, "a pull request, a direct merge whose rerun failed later, and two proven on the pushed commit");
        let unknown: Vec<&str> = l.unknown.iter().map(|u| u.commit.as_str()).collect();
        assert_eq!(unknown, ["no-time", "no-checks"]);

        s.required.as_mut().unwrap().unreadable.push("classic protection".into());
        assert_eq!(judge(&s).unreadable.as_deref(), Some("required checks not shown by classic protection"));
        s = serde_json::from_str(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ci_audit/required-checks.json"))).unwrap();
        assert_eq!(judge(&s).unreadable.as_deref(), Some("landings not in this snapshot"), "an older snapshot");
    }
}
