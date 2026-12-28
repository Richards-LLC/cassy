//! Targeted-test receipts: where passing runs are recorded and which
//! earlier receipts still prove a delivered head.

use super::*;

pub fn receipt_path(cas_root: &Path, repo: &Path, head: &str) -> PathBuf {
    let key = hex::encode(Sha256::digest(repo.as_os_str().as_encoded_bytes()));
    cas_root
        .join("worker-checks")
        .join(key)
        .join(format!("{head}.json"))
}

/// `selection` (packages, `--lib` or `--tests`) keys each compile apart, so
/// a `--lib` check never stands for `--tests` or another crate (cas-23114);
/// `None` is the name of a receipt written before compile targets were kept.
pub fn check_receipt_path(cas_root: &Path, repo: &Path, head: &str, no_default_features: bool, workspace: Option<&Path>,
    selection: Option<(&[String], &str)>) -> PathBuf {
    let path = receipt_path(cas_root, repo, head);
    let features = if no_default_features { "-no-default-features" } else { "" };
    let target = workspace.map(|path| format!("-workspace-{}", hex::encode(Sha256::digest(path.as_os_str().as_encoded_bytes()))))
        .unwrap_or_default();
    let selection = selection.map(|selection| format!("-check-{}", hex::encode(Sha256::digest(
        serde_json::to_vec(&selection).expect("serialize check identity"))))).unwrap_or_default();
    path.with_file_name(format!("{head}{features}{target}{selection}.json"))
}

/// Close imports every valid compile configuration, without substituting it
/// for test proof. Missing legacy configuration means Cargo's default features.
pub fn passing_receipt(cas_root: &Path, repo: &Path, head: &str) -> Option<String> {
    let repo = repo.canonicalize().ok()?;
    let base = receipt_path(cas_root, &repo, head);
    let mut receipts: Vec<_> = std::fs::read_dir(base.parent()?).ok()?.flatten().filter_map(|entry| {
        let name = entry.file_name();
        let suffix = name.to_str()?.strip_prefix(head)?;
        if !suffix.ends_with(".json") || suffix.starts_with("-test-") || !entry.file_type().ok()?.is_file() {
            return None;
        }
        let receipt: CheckReceipt = serde_json::from_slice(&std::fs::read(entry.path()).ok()?).ok()?;
        let selection_ok = match &receipt.ran {
            Some(ran) => matches!(
                ran,
                Selection::Check { package, target, no_default_features, workspace }
                if receipt.packages.as_slice() == [package.as_str()]
                    && receipt.target.as_deref() == Some(target.as_arg())
                    && receipt.no_default_features == *no_default_features
                    && &receipt.workspace == workspace
            ) && entry.path() == selection_receipt_path(cas_root, &repo, head, ran),
            None => entry.path() == check_receipt_path(
                cas_root, &repo, head, receipt.no_default_features, receipt.workspace.as_deref(),
                receipt.target.as_deref().map(|target| (receipt.packages.as_slice(), target)),
            ),
        };
        (receipt.test.is_none() && receipt.repo == repo && receipt.head == head
            && receipt.workspace.as_deref().is_none_or(relative_cargo_path)
            && selection_ok
            && !receipt.packages.is_empty() && receipt.packages.iter().all(|package| valid_package(package)))
            .then(|| receipt.check_note())
    }).collect();
    receipts.sort();
    (!receipts.is_empty()).then(|| receipts.join("\n"))
}

pub fn test_receipt_path(cas_root: &Path, repo: &Path, head: &str, test: &TargetedTest) -> PathBuf {
    let key = hex::encode(Sha256::digest(
        serde_json::to_vec(&(&test.package, &test.harness, &test.filter))
            .expect("serialize test identity"),
    ));
    receipt_path(cas_root, repo, head).with_file_name(format!("{head}-test-{key}.json"))
}

pub fn scoped_test_receipt_path(cas_root: &Path, repo: &Path, head: &str, test: &TargetedTest, workspace: Option<&Path>) -> PathBuf {
    let Some(workspace) = workspace else { return test_receipt_path(cas_root, repo, head, test) };
    let key = hex::encode(Sha256::digest(
        serde_json::to_vec(&(&test.package, &test.harness, &test.filter, workspace))
            .expect("serialize workspace test identity"),
    ));
    receipt_path(cas_root, repo, head).with_file_name(format!("{head}-test-{key}.json"))
}

/// Canonical receipt path keyed strictly by `hash(selection)`.
pub fn selection_receipt_path(cas_root: &Path, repo: &Path, head: &str, selection: &Selection) -> PathBuf {
    match selection {
        Selection::Check { package, target, no_default_features, workspace } => check_receipt_path(
            cas_root,
            repo,
            head,
            *no_default_features,
            workspace.as_deref(),
            Some((std::slice::from_ref(package), target.as_arg())),
        ),
        Selection::Test { package, target, filter, workspace } => match (target, filter.as_deref()) {
            (TestTarget::Lib, Some(filter)) => scoped_test_receipt_path(
                cas_root,
                repo,
                head,
                &TargetedTest { package: package.clone(), harness: None, filter: filter.to_owned() },
                workspace.as_deref(),
            ),
            (TestTarget::Test(harness), Some(filter)) => scoped_test_receipt_path(
                cas_root,
                repo,
                head,
                &TargetedTest { package: package.clone(), harness: Some(harness.clone()), filter: filter.to_owned() },
                workspace.as_deref(),
            ),
            (TestTarget::AllTargets, None) => {
                let key = hex::encode(Sha256::digest(
                    serde_json::to_vec(&("all-targets", package, workspace))
                        .expect("serialize widened test identity"),
                ));
                receipt_path(cas_root, repo, head).with_file_name(format!("{head}-test-{key}.json"))
            }
            _ => {
                let key = hex::encode(Sha256::digest(
                    serde_json::to_vec(selection).expect("serialize selection identity"),
                ));
                receipt_path(cas_root, repo, head).with_file_name(format!("{head}-test-{key}.json"))
            }
        },
    }
}

// The checkout lane serializes writers. One atomic replacement hides the
// whole group from close, including carried, sibling and task-row copies.
// Keep the withdrawal across failures until those selections pass again.
fn selection_key(receipt: &Path) -> Option<&str> {
    receipt.file_name()?.to_str()?.split_once("-test-").map(|(_, key)| key)
}

#[derive(Default, Serialize, Deserialize)]
struct Withdrawals {
    keys: BTreeSet<String>,
    retries: BTreeMap<String, Selection>,
    // New executions can overlap a different, still outstanding retry.
    fresh: BTreeMap<String, BTreeSet<String>>,
}

fn withdrawals(path: &Path) -> Result<Withdrawals> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).or_else(|_| Ok(Withdrawals {
            keys: serde_json::from_slice(&bytes)?, ..Default::default()
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Withdrawals::default()),
        Err(e) => Err(e.into()),
    }
}

impl Withdrawals {
    fn visible(&self, ran: &Selection, digest: &str, lines: &str) -> bool {
        let Selection::Test { package, workspace, .. } = ran else { return false };
        self.retries.iter().all(|(key, retry)| {
            let Selection::Test { package: owner, workspace: root, target, filter } = retry else { return false };
            let name = owner.split('@').next().unwrap();
            if root != workspace || name != package.split('@').next().unwrap()
                || self.fresh.get(key).is_some_and(|runs| runs.contains(digest)) {
                return true;
            }
            let Some(filter) = filter else { return false };
            let binary = target.harness().map_or_else(|| name.to_owned(), |h| format!("{name}::{h}"));
            !pass_rows(lines).iter().any(|(id, test)| *id == binary && stability::rust::filter_matches(filter, test))
        })
    }
}

// A docs-only commit can carry an older pass. It must also carry a
// failed retry between the tested commit and the new tip.
fn survived_retries(root: &Path, repo: &Path, tested: &str, head: &str, ran: &Selection,
    digest: &str, lines: &str) -> bool {
    if tested == head { return true; }
    let path = receipt_path(root, repo, head);
    let entries = match std::fs::read_dir(path.parent().expect("receipt directory")) {
        Ok(entries) => entries,
        Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
    };
    for entry in entries {
        let Ok(entry) = entry else { return false };
        let name = entry.file_name();
        let Some(at) = name.to_str().and_then(|name| name.strip_suffix(".withdrawn")) else { continue };
        if at == head || !receipt_head_is_ancestor(repo, tested, at) || !receipt_head_is_ancestor(repo, at, head) {
            continue;
        }
        let Ok(hidden) = withdrawals(&entry.path()) else { return false };
        if !visible(&hidden, &selection_receipt_path(root, repo, at, ran)) || !hidden.visible(ran, digest, lines) {
            return false;
        }
    }
    true
}

pub(super) fn update_withdrawals(cas_root: &Path, repo: &Path, head: &str, selections: &[Selection],
    published: Option<&[String]>) -> Result<()> {
    let path = receipt_path(cas_root, repo, head).with_extension("withdrawn");
    let mut hidden = withdrawals(&path)?;
    for selection in selections {
        let receipt = selection_receipt_path(cas_root, repo, head, selection);
        let key = selection_key(&receipt).context("test receipt name")?;
        hidden.fresh.remove(key);
        if published.is_none() {
            hidden.keys.insert(key.into());
            hidden.retries.insert(key.into(), selection.clone());
        } else {
            hidden.keys.remove(key);
            hidden.retries.remove(key);
        }
    }
    if let Some(digests) = published {
        for key in hidden.retries.keys() {
            hidden.fresh.entry(key.clone()).or_default().extend(digests.iter().cloned());
        }
    }
    if hidden.keys.is_empty() {
        if path.exists() { std::fs::remove_file(path)?; }
    } else {
        let dir = path.parent().context("receipt directory")?;
        std::fs::create_dir_all(dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut temp, &hidden)?;
        temp.persist(path)?;
    }
    Ok(())
}

/// Receipt files a run changed before it launched, in order, each with its
/// earlier bytes (`None`: the run created it).
pub type Withdrawn = Vec<(PathBuf, Option<Vec<u8>>)>;

/// Undo a withdrawal once a run has proved every test it withdrew.
pub(super) fn restore(withdrawn: Withdrawn) -> Result<()> {
    for (path, bytes) in withdrawn.into_iter().rev() {
        match bytes {
            Some(bytes) => std::fs::write(path, bytes)?,
            None => std::fs::remove_file(path)?,
        }
    }
    Ok(())
}

fn visible(hidden: &Withdrawals, receipt: &Path) -> bool {
    selection_key(receipt).is_some_and(|key| !hidden.keys.contains(key))
}

/// One close's evidence at an immutable delivery. Construction does no I/O;
/// package coverage and audit lines share the first read, including its Git
/// classification work. A new close gets a fresh view of receipt files.
pub struct PassingTests<'a> {
    pub(super) cas_root: &'a Path,
    pub(super) repo: &'a Path,
    pub(super) head: &'a str,
    pub(super) target: Option<&'a str>,
    pub(super) synced: &'a [cas_types::PortableTestReceipt],
    pub(super) records: std::sync::OnceLock<(Vec<(String, Option<String>, TestReceipt)>, Vec<Voided>)>,
}

/// An earlier receipt the carry refused at this head: its tested head, the
/// receipt, and the changed proof inputs that voided it (`None` when the
/// range to the head is unreadable, e.g. not an ancestor).
pub type Voided = (String, TestReceipt, Option<Vec<String>>);

impl<'a> PassingTests<'a> {
    pub fn new(cas_root: &'a Path, repo: &'a Path, head: &'a str) -> Self {
        Self {
            cas_root,
            repo,
            head,
            target: None,
            synced: &[],
            records: std::sync::OnceLock::new(),
        }
    }

    /// cas-289b: also count the receipts carried on the task row from the
    /// machine that ran them. Only a receipt for this exact head, with a
    /// named filter, a non-zero count and a recorded log hash is admitted;
    /// a local receipt for the same test wins.
    pub fn with_synced(mut self, synced: &'a [cas_types::PortableTestReceipt]) -> Self {
        self.synced = synced;
        self
    }

    /// This machine's passing receipts at the head, for the task row.
    pub fn portable(&self) -> Vec<cas_types::PortableTestReceipt> {
        self.records().iter().filter_map(|(tested_head, package, test)| {
            let (inventory, log_sha256, passing_run) = match package {
                Some(_) => checked_execution(self.cas_root, self.repo, tested_head, test)?,
                None if test.stability.as_ref().is_some_and(stability::valid)
                    || test.widened.as_ref().is_some_and(widened::valid) =>
                    (Inventory::new(), adapter_digest(&test.filter), String::new()),
                _ => return None,
            };
            Some(cas_types::PortableTestReceipt {
                head: self.head.to_string(), tested_head: tested_head.clone(),
                package: package.clone().unwrap_or_default(), harness: test.harness.clone(),
                workspace: test.workspace.clone(),
                batch_packages: test.batch_packages.clone(),
                filter: test.filter.clone(), count: test.count,
                inventory, log_sha256, passing_run,
                stability: test.stability.as_ref().and_then(|proof| serde_json::to_value(proof).ok()),
                widened: test.widened.as_ref().and_then(|proof| serde_json::to_value(proof).ok()),
            })
        }).collect()
    }

    /// cas-2bdf: judge ancestor receipts against the integration target, so a
    /// merge of that target into the delivery counts only its resolution.
    pub fn with_target(mut self, target: &'a str) -> Self {
        self.target = Some(target);
        self
    }

    pub fn records(&self) -> &[(String, Option<String>, TestReceipt)] {
        &self.classified().0
    }

    /// Earlier receipts this head could not carry, with the reason (GH #2288).
    pub(super) fn voided(&self) -> &[Voided] {
        &self.classified().1
    }

    pub(super) fn classified(&self) -> &(Vec<(String, Option<String>, TestReceipt)>, Vec<Voided>) {
        self.records.get_or_init(|| {
            let (mut records, voided) = passing_test_records(self.cas_root, self.repo, self.head, self.target);
            if self.synced.is_empty() { return (records, voided); }
            let Ok(repo) = self.repo.canonicalize() else { return (records, voided) };
            let Ok(hidden) = withdrawals(&receipt_path(self.cas_root, &repo, self.head).with_extension("withdrawn"))
                else { return (records, voided) };
            for synced in self.synced {
                let selection = TargetedTest {
                    package: synced.package.clone(), harness: synced.harness.clone(), filter: synced.filter.clone(),
                };
                if !visible(&hidden, &scoped_test_receipt_path(self.cas_root, &repo, self.head, &selection, synced.workspace.as_deref())) {
                    continue;
                }
                let Ok(stability) = synced.stability.clone().map(serde_json::from_value::<stability::Proof>).transpose() else { continue };
                let Ok(widened) = synced.widened.clone().map(serde_json::from_value::<widened::Proof>).transpose() else { continue };
                let adapter = synced.package.is_empty();
                let whole = !adapter && widened.is_some();
                let synced_target = if whole { TestTarget::AllTargets } else {
                    synced.harness.clone().map_or(TestTarget::Lib, TestTarget::Test)
                };
                let ran = Selection::Test {
                    package: synced.package.clone(), target: synced_target.clone(),
                    filter: (!whole).then(|| synced.filter.clone()), workspace: synced.workspace.clone(),
                };
                let admissible = synced.head == self.head
                    && valid_git_oid(&synced.head)
                    && valid_git_oid(&synced.tested_head)
                    && portable_inputs_unchanged(self.repo, &synced.tested_head, &synced.head, self.target,
                        stability.as_ref(), widened.as_ref())
                    && if whole { synced.harness.is_none() && synced.filter.is_empty() } else { named_filter(&synced.filter) }
                    && synced.count > 0
                    && (adapter || package_selector(&synced.package).is_some())
                    && synced.workspace.as_deref().is_none_or(|path| !adapter && relative_cargo_path(path))
                    && stability.as_ref().is_none_or(stability::valid)
                    && widened.as_ref().is_none_or(widened::valid)
                    && synced.harness.as_deref().is_none_or(valid_package)
                    && if adapter {
                        (stability.is_some() || widened.is_some()) && synced.batch_packages.is_empty()
                            && synced.inventory.is_empty() && widened.as_ref().is_none_or(|proof| proof.runner != "nextest")
                            && synced.passing_run.is_empty() && synced.log_sha256 == adapter_digest(&synced.filter)
                    } else {
                        valid_scope(&ran, widened.as_ref())
                            && hidden.visible(&ran, &synced.log_sha256, &synced.passing_run)
                            && survived_retries(self.cas_root, &repo, &synced.tested_head, self.head, &ran, &synced.log_sha256, &synced.passing_run)
                            && execution_digest(&synced.tested_head, &ran, &synced.batch_packages, &synced.inventory, &synced.passing_run, widened.as_ref()) == synced.log_sha256
                            && validate_run((self.repo, &synced.tested_head), &ran, &synced.inventory, &synced.passing_run,
                                            synced.count, stability.as_ref()).is_ok()
                    };
                let local = records.iter().any(|(_, package, test)| {
                    package.as_deref() == (!adapter).then_some(synced.package.as_str())
                        && test.workspace == synced.workspace
                        && test.executed_target().as_ref() == Some(&synced_target)
                        && test.filter == synced.filter
                });
                if admissible && !local {
                    let ran = (!adapter).then_some(ran);
                    records.push((synced.tested_head.clone(), (!adapter).then(|| synced.package.clone()), TestReceipt {
                        batch_packages: synced.batch_packages.clone(),
                        filter: synced.filter.clone(),
                        harness: synced.harness.clone(),
                        count: synced.count,
                        workspace: synced.workspace.clone(),
                        ran,
                        requested: None,
                        stability,
                        widened,
                        selected_log: None,
                        host_path_opt_out: None,
                        supervisor_recorded: None,
                    }));
                }
            }
            (records, voided)
        })
    }

    /// cas-bc25, cas-6803: `(package, target, filter)` for non-widened passing
    /// Rust receipts at this tip. Widened whole-crate receipts are excluded so
    /// they never stand in for a filter class.
    pub fn filters(&self) -> Vec<(String, TestTarget, String)> {
        self.records().iter().filter_map(|(_, package, test)| {
            if test.widened.is_some() {
                return None;
            }
            let package = package.as_deref()?;
            let (name, version) = package_selector(package)?;
            if version.is_some()
                && package_manifest(&self.repo.join(test.workspace.as_deref().unwrap_or(Path::new(""))), package).is_err()
            {
                return None;
            }
            let target = test.executed_target()?;
            if matches!(target, TestTarget::AllTargets) {
                return None;
            }
            let filter = test.executed_filter()?;
            Some((name.to_string(), target, filter.to_string()))
        }).collect()
    }

    pub fn receipts(&self) -> Vec<String> {
        let mut receipts = self.records().iter()
            .map(|(receipt_head, package, test)| {
                let head = self.head;
                let summary = test.selection_summary(package.as_deref());
                let package = package.as_deref().unwrap_or("stability");
                let rebind = (receipt_head != head)
                    .then(|| format!(" rebound from {receipt_head} to {head}"))
                    .unwrap_or_default();
                format!(
                    "test: PASS {receipt_head} {package} {summary} {}{}{rebind}",
                    test.count, test.path_note()
                )
            }).collect::<Vec<_>>();
        receipts.sort();
        receipts.dedup();
        receipts
    }

    pub fn packages(&self) -> Vec<String> {
        let mut packages = self.records().iter()
            .filter_map(|(_, package, test)| {
                let package = package.as_deref()?;
                let (name, version) = package_selector(package)?;
                // A dependency's other version must never cover this workspace
                // crate. The receipt/audit identity keeps the full selector.
                if version.is_some() && package_manifest(&self.repo.join(test.workspace.as_deref().unwrap_or(Path::new(""))), package).is_err() {
                    return None;
                }
                Some(name.to_string())
            }).collect::<Vec<_>>();
        packages.sort();
        packages.dedup();
        packages
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn passing_test_receipts(cas_root: &Path, repo: &Path, head: &str) -> Vec<String> {
    PassingTests::new(cas_root, repo, head).receipts()
}

/// cas-b38a: the packages with at least one passing targeted test at `head`
/// in this worktree, sorted and once each. The close gate counts a delivered
/// crate as tested when its package is listed here.
pub fn passing_test_packages(cas_root: &Path, repo: &Path, head: &str) -> Vec<String> {
    PassingTests::new(cas_root, repo, head).packages()
}

/// [`passing_test_packages`] for a delivery bound for `target` (cas-2bdf).
pub fn passing_test_packages_against(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    target: &str,
) -> Vec<String> {
    PassingTests::new(cas_root, repo, head).with_target(target).packages()
}

/// Exact test receipts plus ancestor receipts whose full commit range contains
/// no Rust, test or build inputs. The latter saves an identical rerun after a
/// documentation-only delivery commit while keeping proof tied to its tested
/// tree. Builtin Markdown and reference history use CI's contract/doc-hygiene
/// proof instead of invalidating Rust receipts. With a target, commits already
/// on it are not part of the range. Also returns the ancestor receipts it
/// refused and why.
pub fn passing_test_records(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    target: Option<&str>,
) -> (Vec<(String, Option<String>, TestReceipt)>, Vec<Voided>) {
    let Ok(repo) = repo.canonicalize() else {
        return Default::default();
    };
    let Ok(hidden) = withdrawals(&receipt_path(cas_root, &repo, head).with_extension("withdrawn"))
        else { return Default::default() };
    let mut exact = BTreeMap::new();
    let mut ancestors = Vec::new();
    for (checkout, entry) in worktree_receipt_entries(cas_root, &repo, head) {
        let Some((receipt_head, package, test)) =
            read_passing_test_record(cas_root, &checkout, &entry)
        else {
            continue;
        };
        // GH #2378: another checkout's pass counts only at this exact head.
        if checkout != repo && receipt_head != head {
            continue;
        }
        // A failed publication can leave files at the tested head. Never
        // carry them forward or import them from another worktree.
        if (checkout != repo || receipt_head != head)
            && !withdrawals(&receipt_path(cas_root, &checkout, &receipt_head).with_extension("withdrawn"))
                .is_ok_and(|set| visible(&set, &entry.path())) {
            continue;
        }
        if !visible(&hidden, &entry.path()) { continue; }
        if let Some(ran) = &test.ran
            && (checkout != repo || receipt_head != head)
            && let Ok(earlier) = withdrawals(&receipt_path(cas_root, &checkout, &receipt_head).with_extension("withdrawn"))
            && !earlier.retries.is_empty()
            && !checked_execution(cas_root, &checkout, &receipt_head, &test)
                .is_some_and(|(_, digest, lines)| earlier.visible(ran, &digest, &lines)) {
            continue;
        }
        if receipt_head == head {
            // The local checkout is visited first.
            exact.entry((package, test.executed_target(), test.filter.clone(), test.workspace.clone()))
                .or_insert((receipt_head, test));
        } else {
            ancestors.push((receipt_head, package, test));
        }
    }

    let mut ranges = BTreeMap::new();
    for (receipt_head, package, test) in &ancestors {
        let key = (package.clone(), test.executed_target(), test.filter.clone(), test.workspace.clone());
        if exact.contains_key(&key) {
            continue;
        }
        ranges.entry(receipt_head.clone()).or_insert_with(|| {
            receipt_range_changed_paths(&repo, receipt_head, head, target)
        });
    }

    let changed_paths = ranges
        .values()
        .filter_map(Option::as_ref)
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>();
    let proof_inputs = delivered_tree_proof_inputs(&repo, head, &changed_paths)
        .unwrap_or_else(|| changed_paths.clone());

    let mut voided = Vec::new();
    for (receipt_head, package, test) in ancestors {
        let key = (package.clone(), test.executed_target(), test.filter.clone(), test.workspace.clone());
        if exact.contains_key(&key) {
            continue;
        }
        let Some(changes) = ranges.get(&receipt_head).and_then(Option::as_ref) else {
            voided.push((receipt_head, test, None));
            continue;
        };
        let source_backed = changes.iter().any(|path| path.starts_with("hub-web/dist/"))
            && source_backed_hub_web(&repo, &receipt_head, test.stability.as_ref(), test.widened.as_ref());
        let inputs = changes.iter().filter(|path| invalidates_receipt(path, &proof_inputs, source_backed))
            .cloned().collect::<BTreeSet<_>>();
        if !inputs.is_empty() {
            voided.push((receipt_head, test, Some(inputs.into_iter().collect())));
            continue;
        }
        match exact.entry(key) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert((receipt_head, test));
            }
            std::collections::btree_map::Entry::Occupied(mut slot)
                if receipt_head_is_ancestor(&repo, &slot.get().0, &receipt_head) =>
            {
                slot.insert((receipt_head, test));
            }
            std::collections::btree_map::Entry::Occupied(_) => {}
        }
    }

    let records = exact
        .into_iter()
        .map(|((package, _, _, _), (receipt_head, test))| (receipt_head, package, test))
        // Validate only eligible logs, never every historical run in every checkout.
        .filter(|(tested, package, test)| if package.is_none() {
            test.batch_packages.is_empty()
        } else {
            checked_execution(cas_root, &repo, tested, test).is_some_and(|(_, digest, lines)|
                test.ran.as_ref().is_some_and(|ran| hidden.visible(ran, &digest, &lines)
                    && survived_retries(cas_root, &repo, tested, head, ran, &digest, &lines)))
        })
        .collect();
    (records, voided)
}

fn adapter_digest(filter: &str) -> String {
    hex::encode(Sha256::digest(format!("{filter}\n")))
}

pub(super) type Inventory = BTreeMap<String, (String, Vec<String>)>;

fn valid_scope(ran: &Selection, proof: Option<&widened::Proof>) -> bool {
    match (ran.test_target(), proof) {
        (Some(TestTarget::AllTargets), Some(proof)) => widened::valid(proof)
            && package_selector(ran.package()).is_some_and(|(name, _)|
                proof.scope == widened::Scope::Crate(name.to_owned())),
        (Some(TestTarget::Lib | TestTarget::Test(_)), None) => true,
        _ => false,
    }
}

pub(super) fn validate_run(tree: (&Path, &str), ran: &Selection, inventory: &Inventory,
    lines: &str, count: u64, proof: Option<&stability::Proof>) -> Result<()> {
    let name = package_selector(ran.package()).context("invalid package selector")?.0;
    if let Some(filter) = ran.filter() {
        passing_run_proves(tree, lines, ran.package(), ran.harness(), filter, count, proof)?;
    } else if passing_summary_count(lines)? != count
        || proof.is_some_and(|proof| !crate_run_proves(tree, lines, ran.package(), None, &proof.tests)) {
        bail!("incomplete crate pass for {name}");
    }
    let mut actual = pass_rows(lines);
    actual.sort_unstable();
    let mut expected = Vec::new();
    for (binary, (path, names)) in inventory {
        if path.is_empty() || binary.split("::").next() != Some(name) {
            bail!("invalid binary {binary} in {name} inventory");
        }
        expected.extend(names.iter().map(|test| (binary.as_str(), test.as_str())));
    }
    if actual.len() as u64 != count || actual != expected || actual.windows(2).any(|pair| pair[0] == pair[1]) {
        bail!("Selected log does not match the frozen inventory for {name}");
    }
    Ok(())
}

fn execution_digest(head: &str, ran: &Selection, roots: &[String], inventory: &Inventory, lines: &str, widened: Option<&widened::Proof>) -> String {
    hex::encode(Sha256::digest(serde_json::to_vec(&(head, ran, roots, inventory, lines, widened)).expect("test execution")))
}

// Only the capped runner publishes an inventory. Review and supervisor
// recording can verify an existing run but cannot turn a log into one.
fn execution_path(root: &Path, log: &Path, contents: &str) -> PathBuf {
    let mut key = Sha256::new();
    key.update(log.as_os_str().as_encoded_bytes());
    key.update([0]);
    key.update(contents);
    root.join("worker-checks/executions").join(hex::encode(key.finalize()))
}

pub(super) fn record_execution(root: &Path, head: &str, ran: &Selection, roots: &[String], inventory: &Inventory,
    log: &Path, contents: &str, widened: Option<&widened::Proof>) -> Result<String> {
    let path = execution_path(root, log, contents);
    let digest = execution_digest(head, ran, roots, inventory, &passing_run_lines(contents), widened);
    std::fs::create_dir_all(path.parent().context("execution directory")?)?;
    serde_json::to_writer(File::create_new(path)?, &(inventory, &digest))?;
    Ok(digest)
}

pub(super) fn verify_execution(root: &Path, tree: (&Path, &str), ran: &Selection, roots: &[String], path: &Path,
    count: u64, proof: Option<&stability::Proof>, widened: Option<&widened::Proof>) -> Result<(Inventory, String, String)> {
    let log = std::fs::read_to_string(path)?;
    let (inventory, digest): (Inventory, String) = serde_json::from_slice(
        &std::fs::read(execution_path(root, path, &log)).context("use the Selected test log of a capped worker-check run")?)?;
    let lines = passing_run_lines(&log);
    if execution_digest(tree.1, ran, roots, &inventory, &lines, widened) != digest {
        bail!("test log was recorded for another invocation");
    }
    validate_run(tree, ran, &inventory, &lines, count, proof)?;
    Ok((inventory, digest, lines))
}

fn checked_execution(root: &Path, repo: &Path, head: &str, test: &TestReceipt) -> Option<(Inventory, String, String)> {
    verify_execution(root, (repo, head), test.ran.as_ref()?, &test.batch_packages,
        test.selected_log.as_deref()?, test.count, test.stability.as_ref(), test.widened.as_ref()).ok()
}

pub(super) fn worktree_receipt_entries(cas_root: &Path, repo: &Path, head: &str) -> impl Iterator<Item = (PathBuf, std::fs::DirEntry)> {
    std::iter::once(repo.to_path_buf()).chain(sibling_worktrees(repo)).flat_map(move |checkout| {
        let mut entries = receipt_path(cas_root, &checkout, head).parent().and_then(|path| std::fs::read_dir(path).ok())
            .into_iter().flatten().flatten().collect::<Vec<_>>();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        entries.into_iter().map(move |entry| (checkout.clone(), entry))
    })
}

/// GH #2378: the other checkouts of this repository. A receipt binds a clean
/// commit, so a pass in any of them proves the same tree at that head; a
/// supervisor closing for a stopped worker runs in that worker's worktree.
/// Read from Git's administrative files, so a close spawns no extra process.
pub(super) fn sibling_worktrees(repo: &Path) -> Vec<PathBuf> {
    let dot_git = repo.join(".git");
    let common = if dot_git.is_dir() { dot_git } else {
        let Some(admin) = std::fs::read_to_string(&dot_git).ok()
            .and_then(|link| link.trim().strip_prefix("gitdir:").map(|path| repo.join(path.trim())))
        else { return Vec::new() };
        match std::fs::read_to_string(admin.join("commondir")) {
            Ok(common) => admin.join(common.trim()),
            Err(_) => return Vec::new(),
        }
    };
    let linked = std::fs::read_dir(common.join("worktrees")).into_iter().flatten().flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("gitdir")).ok())
        .filter_map(|gitdir| Path::new(gitdir.trim()).parent().map(Path::to_path_buf));
    common.parent().map(Path::to_path_buf).into_iter().chain(linked)
        .filter_map(|path| path.canonicalize().ok())
        .filter(|path| path != repo && path.join(".git").exists())
        .collect()
}

pub(super) fn read_passing_test_record(
    cas_root: &Path,
    repo: &Path,
    entry: &std::fs::DirEntry,
) -> Option<(String, Option<String>, TestReceipt)> {
    if !entry.file_type().ok()?.is_file() {
        return None;
    }
    let record = serde_json::from_slice::<CheckReceipt>(&std::fs::read(entry.path()).ok()?).ok()?;
    let test = record.test?;
    if record.repo != repo
        || record.no_default_features
        || record.workspace.is_some()
        || !test.workspace.as_deref().is_none_or(relative_cargo_path)
        || test.count == 0
        || test
            .harness
            .as_ref()
            .is_some_and(|harness| !valid_package(harness))
    {
        return None;
    }
    if let Some(ran) = &test.ran {
        let Selection::Test { package: ran_package, target, filter, workspace } = ran else {
            return None;
        };
        if record.packages.as_slice() != [ran_package.as_str()]
            || package_selector(ran_package).is_none()
            || &test.workspace != workspace
            || test.requested.as_ref().is_some_and(|req| !matches!(req, Selection::Test { .. }))
        {
            return None;
        }
        let shape_ok = match (target, filter.as_deref()) {
            (TestTarget::AllTargets, None) => {
                test.filter.is_empty()
                    && test.harness.is_none()
                    && valid_scope(ran, test.widened.as_ref())
            }
            (TestTarget::Lib, Some(filter)) => {
                test.harness.is_none()
                    && test.filter == filter
                    && named_filter(filter)
                    && test.widened.is_none()
            }
            (TestTarget::Test(harness), Some(filter)) => {
                test.harness.as_deref() == Some(harness.as_str())
                    && valid_package(harness)
                    && test.filter == filter
                    && named_filter(filter)
                    && test.widened.is_none()
            }
            _ => false,
        };
        let package = ran_package.clone();
        return (shape_ok && entry.path() == selection_receipt_path(cas_root, repo, &record.head, ran))
            .then_some((record.head, Some(package), test));
    }
    if !named_filter(&test.filter) || test.widened.as_ref().is_some_and(|p| !widened::valid(p) || p.runner == "nextest") {
        return None;
    }
    // Adapter-only stability receipts share ancestry/input validation, but
    // cannot count as a passing Rust crate test.
    let package = match record.packages.as_slice() {
        [] if test.workspace.is_none() && (test.stability.as_ref().is_some_and(stability::valid) || test.widened.is_some()) => None,
        [package] if package_selector(package).is_some() => Some(package.clone()),
        _ => return None,
    };
    let targeted_test = TargetedTest {
        package: package.clone().or_else(|| test.stability.as_ref().map(|proof| proof.runner.clone()))
            .or_else(|| test.widened.as_ref().map(|proof| proof.runner.clone()))?,
        harness: test.harness.clone(),
        filter: test.filter.clone(),
    };
    (entry.path() == scoped_test_receipt_path(cas_root, repo, &record.head, &targeted_test, test.workspace.as_deref()))
        .then_some((record.head, package, test))
}

/// Recheck worker claims against this clone's immutable Git inputs, rather
/// than trusting ancestry alone or the producer's absolute checkout path.
pub(super) fn portable_inputs_unchanged(repo: &Path, tested: &str, head: &str, target: Option<&str>,
    stability: Option<&stability::Proof>, widened: Option<&widened::Proof>) -> bool {
    if tested == head { return true; }
    let Some(changes) = receipt_range_changed_paths(repo, tested, head, target) else { return false };
    let changes = changes.into_iter().collect::<BTreeSet<_>>();
    let inputs = delivered_tree_proof_inputs(repo, head, &changes).unwrap_or_else(|| changes.clone());
    let source_backed = changes.iter().any(|path| path.starts_with("hub-web/dist/"))
        && source_backed_hub_web(repo, tested, stability, widened);
    changes.iter().all(|path| !invalidates_receipt(path, &inputs, source_backed))
}

pub(super) fn invalidates_receipt(path: &str, inputs: &BTreeSet<String>, source_backed: bool) -> bool {
    let builtin_doc = path.starts_with("cas-cli/src/builtins/")
        && (path.ends_with(".md") || path == "cas-cli/src/builtins/reference-history.json");
    if source_backed && path.starts_with("hub-web/") {
        return !path.starts_with("hub-web/dist/") && !path.ends_with(".md");
    }
    !builtin_doc && inputs.contains(path)
}

pub(super) fn source_backed_hub_web(repo: &Path, head: &str, stability: Option<&stability::Proof>, widened: Option<&widened::Proof>) -> bool {
    let source_spec = |path: &str| path.starts_with("hub-web/") && git(repo, &["show", &format!("{head}:{path}")])
        .and_then(|source| javascript::reads_committed_hub_bundle(path, &source))
        .is_ok_and(|reads_bundle| !reads_bundle);
    stability.is_some_and(|proof| proof.runner == "vitest" && !proof.tests.is_empty()
        && proof.tests.iter().chain(&proof.inactive).map(|test| test.path.as_str()).collect::<BTreeSet<_>>()
            .into_iter().all(source_spec))
        || widened.is_some_and(|proof| match proof.runner.as_str() {
            "vitest" => matches!(&proof.scope, widened::Scope::File(path) if source_spec(path)),
            "playwright" => !proof.configs.is_empty() && proof.configs.iter().all(|(spec, config)| {
                matches!(config.as_str(), "hub-web/playwright.config.ts" | "hub-web/playwright.responsive.config.ts") && source_spec(spec)
            }),
            _ => false,
        })
}

pub(super) fn receipt_range_changed_paths(
    repo: &Path,
    receipt_head: &str,
    delivered_head: &str,
    target: Option<&str>,
) -> Option<Vec<String>> {
    if !valid_git_oid(receipt_head)
        || !valid_git_oid(delivered_head)
        || !receipt_head_is_ancestor(repo, receipt_head, delivered_head)
    {
        return None;
    }
    let range = format!("{receipt_head}..{delivered_head}");
    let integrated = target.map(|target| integrated_target_refs(repo, target)).unwrap_or_default();
    if integrated.is_empty() {
        return range_log_paths(repo, &["-m", &range]);
    }
    // cas-2bdf: walk the delivery's own first-parent chain. Once merged, the
    // delivery is reachable from the target, so reachability cannot separate
    // it from target work. A merge whose other parents sit on the target's
    // own first-parent history brought in target work, proven by its gate, so
    // only that merge's conflicted and resolution paths are new; any other
    // merge counts in full. Append-only and generated paths do not void.
    let target_line = target_first_parent_line(repo, &integrated)?;
    let chain = git_output(repo, &["rev-list", "--first-parent", "--parents", &range])?;
    let mut paths = Vec::new();
    for line in chain.lines() {
        let mut ids = line.split_whitespace();
        let (Some(commit), Some(first)) = (ids.next(), ids.next()) else { return None };
        let others = ids.collect::<Vec<_>>();
        if others.is_empty() {
            paths.extend(git_paths(repo, &["diff-tree", "-r", "--name-only", "--no-renames", "--no-commit-id", "-z", commit])?);
        } else if others.iter().all(|parent| target_line.contains(*parent)) {
            let mut merged = git_paths(repo, &["diff-tree", "--cc", "-r", "--name-only", "--no-renames", "--no-commit-id", "-z", commit])?;
            for parent in others {
                merged.extend(merge_conflict_paths(repo, first, parent)?);
            }
            paths.extend(merged.into_iter().filter(|path| !append_only_or_generated(path)));
        } else {
            paths.extend(git_paths(repo, &["diff", "--name-only", "--no-renames", "-z", first, commit])?);
        }
    }
    Some(paths)
}

/// Append-only shared files (the changelog and its fragments) and generated
/// bundles. Concurrent deliveries all touch them, so neither a conflict-only
/// repair (cas-2bdf) nor a sibling merge after dispatch (cas-a32c) is a change
/// to reviewed code.
pub fn append_only_or_generated(path: &str) -> bool {
    matches!(path, "CHANGELOG.md" | ".claude/CODEMAP.md" | "cas-cli/src/builtins/reference-history.json")
        || path.starts_with("changelog.d/") || path.starts_with("hub-web/dist/")
}

/// Commits on the target refs' own first-parent history.
pub(super) fn target_first_parent_line(repo: &Path, refs: &[String]) -> Option<BTreeSet<String>> {
    let mut args = vec!["rev-list", "--first-parent"];
    args.extend(refs.iter().map(String::as_str));
    Some(git_output(repo, &args)?.lines().map(str::to_owned).collect())
}

/// Paths `git merge` would report as conflicted for these parents, whatever
/// side the recorded resolution later took.
pub(super) fn merge_conflict_paths(repo: &Path, first: &str, other: &str) -> Option<Vec<String>> {
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["merge-tree", "--write-tree", "--name-only", first, other])
        .current_dir(repo)
        .output()
        .ok()?;
    match output.status.code() {
        Some(0) => Some(Vec::new()),
        Some(1) => {
            let text = String::from_utf8(output.stdout).ok()?;
            Some(text.lines().skip(1).take_while(|line| !line.is_empty()).map(str::to_owned).collect())
        }
        _ => None,
    }
}

pub(super) fn git_output(repo: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .current_dir(repo)
        .output()
        .ok()?;
    output.status.success().then(|| String::from_utf8(output.stdout).ok()).flatten()
}

pub(super) fn git_paths(repo: &Path, args: &[&str]) -> Option<Vec<String>> {
    git_output(repo, args).map(|text| {
        text.split('\0').filter(|path| !path.is_empty()).map(str::to_owned).collect()
    })
}

/// The published target and, when it is an ancestor of that, the local ref.
/// cas-6d79: any agent in the shared repository can move the local branch,
/// so only `origin/<target>` vouches for target work. Without it, nothing is
/// treated as integrated and the whole range counts.
pub(super) fn integrated_target_refs(repo: &Path, target: &str) -> Vec<String> {
    let origin = format!("refs/remotes/origin/{target}");
    let local = format!("refs/heads/{target}");
    let resolves = |reference: &str| {
        git_output(repo, &["rev-parse", "--verify", "--quiet", &format!("{reference}^{{commit}}")]).is_some()
    };
    if !resolves(&origin) {
        return Vec::new();
    }
    let mut refs = vec![origin.clone()];
    if resolves(&local) && git_output(repo, &["merge-base", "--is-ancestor", &local, &origin]).is_some() {
        refs.push(local);
    }
    refs
}

pub(super) fn range_log_paths(repo: &Path, selection: &[&str]) -> Option<Vec<String>> {
    let Ok(changes) = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["log", "--format=", "--name-only", "--no-renames", "-z"])
        .args(selection)
        .current_dir(repo)
        .output()
    else {
        return None;
    };
    if !changes.status.success() {
        return None;
    }
    changes
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| std::str::from_utf8(path).map(str::to_owned).ok())
        .collect()
}

pub(super) fn receipt_head_is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    valid_git_oid(ancestor)
        && valid_git_oid(descendant)
        && Command::new("git")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args(["merge-base", "--is-ancestor", ancestor, descendant])
            .current_dir(repo)
            .status()
            .is_ok_and(|status| status.success())
}

pub(super) fn valid_git_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn is_test_or_build_input_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if lower == ".env"
        || lower.ends_with(".capture.txt")
        || lower == "hub-web/dist"
        || lower.starts_with("hub-web/dist/")
    {
        return true;
    }
    let parts = lower.split('/').collect::<Vec<_>>();
    let name = parts.last().copied().unwrap_or_default();
    if parts.iter().any(|part| {
        matches!(
            *part,
            "test" | "tests" | "__tests__" | "spec" | "specs" | "fixture" | "fixtures"
                | "testdata" | "snapshots" | "benches" | "build" | "scripts" | "ci"
                | ".cargo" | ".github" | "xtask"
        )
    }) {
        return true;
    }
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    if name.starts_with("test_")
        || name.starts_with("test-")
        || [".test.", "_test.", "-test.", ".spec.", "_spec.", "-spec."]
            .iter()
            .any(|marker| name.contains(marker))
        || matches!(stem, "test" | "spec")
        || matches!(
            name,
            "cargo.toml"
                | "cargo.lock"
                | "build.rs"
                | "makefile"
                | "gnumakefile"
                | "justfile"
                | "taskfile"
                | "cmakelists.txt"
                | "build.ninja"
                | "dockerfile"
                | "rust-toolchain"
                | "rust-toolchain.toml"
                | ".rust-toolchain"
                | "nextest.toml"
                | "clippy.toml"
                | "rustfmt.toml"
                | ".rustfmt.toml"
        )
    {
        return true;
    }
    let extension = name.rsplit_once('.').map(|(_, extension)| extension).unwrap_or_default();
    matches!(
        extension,
        "rs" | "c" | "cc" | "cpp" | "h" | "hpp" | "go" | "py" | "pyi" | "js"
            | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "sh" | "bash" | "java" | "kt"
            | "kts" | "cs" | "php" | "swift" | "lua" | "sql" | "pl" | "r" | "ex"
            | "exs" | "scala" | "clj" | "vue" | "svelte" | "toml" | "lock" | "json"
            | "json5" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "properties" | "xml"
            | "proto" | "graphql" | "nix"
    )
}

/// GH #2288: the per-task changelog, product-overview and bug-family fragments
/// the close gate asks for. Release tooling owns their checks, so one counts
/// as a Rust proof input only when a Rust source names it, never by extension.
pub(super) fn close_doc_fragment(path: &str) -> bool {
    ["changelog.d/", "docs/product-overview.d/", "docs/qa/bug-families/"].iter()
        .any(|dir| path.strip_prefix(dir).is_some_and(|name| !name.contains('/')))
        && [".md", ".yaml", ".yml"].iter().any(|extension| path.ends_with(extension))
}

/// Read the delivered tree once per close and batch its Rust sources once.
pub(super) fn delivered_tree_proof_inputs(repo: &Path, head: &str, changed: &BTreeSet<String>) -> Option<BTreeSet<String>> {
    if changed.is_empty() { return Some(BTreeSet::new()); }
    let tree = delivered_tree(repo, head)?;
    let mut inputs = BTreeSet::new();
    // cas-3080/cas-d9c72: the bug-family fragment a close asks for is QA
    // registry data, not a runner input. Its `.yaml` extension alone must not
    // void tested-input proof; a Rust source naming it still does.
    let registry = crate::qa_registry::DEFAULT_PATH;
    let bug_family = |path: &str| path != registry && crate::qa_registry::is_registry_input(registry, path);
    let external = changed.iter().filter(|path| {
        if !close_doc_fragment(path)
            && ((!bug_family(path) && is_test_or_build_input_path(path)) || tree.is_workspace_crate_path(path))
        {
            inputs.insert((*path).clone()); false
        } else { true }
    }).cloned().collect::<Vec<_>>();
    if external.is_empty() { return Some(inputs); }
    for (source_path, source) in tree.rust_sources(repo)? {
        let manifest = tree.manifest_dir_for_source(source_path);
        for path in &external {
            if source_references_path(source, source_path, manifest.as_deref(), path) {
                inputs.insert(path.clone());
            }
        }
    }
    Some(inputs)
}

pub(super) struct DeliveredTree {
    pub(super) manifests: BTreeSet<String>,
    pub(super) sources: Vec<(String, String)>,
    pub(super) source_bodies: std::sync::OnceLock<Option<Vec<(String, String)>>>,
}

/// Share the immutable delivered-tree scan among proof reads for the same tip.
pub(super) fn delivered_tree(repo: &Path, head: &str) -> Option<std::sync::Arc<DeliveredTree>> {
    type CachedTree = (String, std::sync::Arc<DeliveredTree>);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CachedTree>>> = std::sync::OnceLock::new();
    let mut cache = CACHE.get_or_init(|| std::sync::Mutex::new(None)).lock().ok()?;
    if let Some((cached_head, tree)) = cache.as_ref()
        && cached_head == head
    {
        return Some(std::sync::Arc::clone(tree));
    }
    let tree = std::sync::Arc::new(DeliveredTree::load(repo, head)?);
    *cache = Some((head.to_owned(), std::sync::Arc::clone(&tree)));
    Some(tree)
}

impl DeliveredTree {
    pub(super) fn load(repo: &Path, head: &str) -> Option<Self> {
        let tree = Command::new("git").env("GIT_OPTIONAL_LOCKS", "0")
            .args(["ls-tree", "-r", "-z", "--full-tree", head]).current_dir(repo).output().ok()?;
        if !tree.status.success() { return None; }
        let (mut manifests, mut sources) = (BTreeSet::new(), Vec::new());
        for row in tree.stdout.split(|b| *b == 0).filter(|row| !row.is_empty()) {
            let tab = row.iter().position(|b| *b == b'\t')?;
            let mut fields = row[..tab].split(|b| b.is_ascii_whitespace());
            fields.next()?;
            if fields.next()? != b"blob" { continue; }
            let oid = std::str::from_utf8(fields.next()?).ok()?.to_owned();
            let path = std::str::from_utf8(&row[tab + 1..]).ok()?.to_owned();
            if path == "Cargo.toml" { manifests.insert(String::new()); }
            if let Some(dir) = path.strip_suffix("/Cargo.toml") { manifests.insert(dir.to_owned()); }
            if path.ends_with(".rs") { sources.push((path, oid)); }
        }
        Some(Self { manifests, sources, source_bodies: std::sync::OnceLock::new() })
    }

    pub(super) fn is_workspace_crate_path(&self, path: &str) -> bool {
        let mut dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        while !dir.is_empty() {
            if self.manifests.contains(dir) { return true; }
            dir = dir.rsplit_once('/').map_or("", |(parent, _)| parent);
        }
        false
    }

    pub(super) fn manifest_dir_for_source(&self, path: &str) -> Option<String> {
        let mut dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        loop {
            if self.manifests.contains(dir) { return Some(dir.to_owned()); }
            match dir.rsplit_once('/') {
                Some((parent, _)) => dir = parent,
                None => return self.manifests.contains("").then(String::new),
            }
        }
    }

    pub(super) fn rust_sources(&self, repo: &Path) -> Option<&[(String, String)]> {
        self.source_bodies.get_or_init(|| {
            if self.sources.is_empty() { return Some(Vec::new()); }
            let mut child = Command::new("git").env("GIT_OPTIONAL_LOCKS", "0")
                .args(["cat-file", "--batch"]).current_dir(repo)
                .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().ok()?;
            use std::io::{Read, Write};
            let mut input = child.stdin.take()?;
            let oids = self.sources.iter().map(|(_, oid)| oid.clone()).collect::<Vec<_>>();
            let writer = std::thread::spawn(move || {
                for oid in oids { writeln!(input, "{oid}")?; }
                Ok::<_, std::io::Error>(())
            });
            let mut stdout = child.stdout.take()?;
            let mut output = Vec::new();
            let read_result = stdout.read_to_end(&mut output);
            drop(stdout);
            let status = child.wait().ok()?;
            let write_result = writer.join().ok()?;
            if !status.success() || read_result.is_err() || write_result.is_err() { return None; }
            let mut cursor = 0;
            let bodies = self.sources.iter().map(|(path, oid)| {
                let end = cursor + output.get(cursor..)?.iter().position(|b| *b == b'\n')?;
                let mut fields = output[cursor..end].split(|b| b.is_ascii_whitespace());
                if fields.next()? != oid.as_bytes() || fields.next()? != b"blob" { return None; }
                let size = std::str::from_utf8(fields.next()?).ok()?.parse::<usize>().ok()?;
                cursor = end + 1;
                let body_end = cursor.checked_add(size)?;
                let body = std::str::from_utf8(output.get(cursor..body_end)?).ok()?.to_owned();
                if output.get(body_end) != Some(&b'\n') { return None; }
                cursor = body_end + 1;
                Some((path.clone(), body))
            }).collect::<Option<Vec<_>>>()?;
            (cursor == output.len()).then_some(bodies)
        }).as_deref()
    }
}

pub(super) fn source_references_path(source: &str, source_path: &str, manifest: Option<&str>, target: &str) -> bool {
    let dir = source_path.rsplit_once('/').map_or("", |(dir, _)| dir);
    if let Some(name) = target.rsplit('/').next()
        && source.contains(name)
        && (source.contains(target)
            || relative_repo_path(dir, target).is_some_and(|relative| source.contains(&relative)))
    {
        return true;
    }
    [Some(dir), manifest].into_iter().flatten().any(|base| {
        let Some(relative) = relative_repo_path(base, target) else { return false; };
        if normalize_repo_path(base, &relative).as_deref() != Some(target) { return false; }
        match relative.rsplit_once('/') {
            Some((parent, name)) => source.contains(&relative)
                || (source.contains(&format!("{parent}/")) && source.contains(name)),
            None => source.contains(&relative),
        }
    })
}

pub(super) fn relative_repo_path(base: &str, target: &str) -> Option<String> {
    let from = normalize_repo_path("", base)?;
    let to = normalize_repo_path("", target)?;
    let from = from.split('/').filter(|part| !part.is_empty()).collect::<Vec<_>>();
    let to = to.split('/').filter(|part| !part.is_empty()).collect::<Vec<_>>();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    Some(std::iter::repeat("..").take(from.len() - common)
        .chain(to[common..].iter().copied()).collect::<Vec<_>>().join("/"))
}

pub(super) fn normalize_repo_path(base: &str, path: &str) -> Option<String> {
    if path.starts_with('/') || path.contains('\0') { return None; }
    let mut parts = Vec::new();
    for part in base.split('/').chain(path.split('/')) {
        match part { "" | "." => {}, ".." => { parts.pop()?; }, name => parts.push(name) }
    }
    Some(parts.join("/"))
}

/// [`record_passing_test_for_tests`] with the selected-test log a capped
/// run leaves beside its receipt.
#[cfg(any(test, feature = "test-support"))]
pub fn record_passing_test_with_log_for_tests(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    package: &str,
    filter: &str,
) {
    record_passing_test_for_tests(cas_root, repo, head, package, filter);
}

/// Write the receipt a passing targeted run leaves, for tests of the gates
/// that read it (cas-b38a).
#[cfg(any(test, feature = "test-support"))]
pub fn record_passing_test_for_tests(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    package: &str,
    filter: &str,
) {
    record_rust_pass_for_tests(cas_root, repo, head, package, filter, None);
}

#[cfg(any(test, feature = "test-support"))]
pub fn record_passing_harness_test_for_tests(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    package: &str,
    harness: Option<&str>,
    filter: &str,
) {
    record_rust_target_pass_for_tests(cas_root, repo, head, package, harness, Some(filter), None);
}

#[cfg(any(test, feature = "test-support"))]
pub fn record_rust_pass_for_tests(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    package: &str,
    filter: &str,
    stability: Option<stability::Proof>,
) {
    record_rust_target_pass_for_tests(cas_root, repo, head, package, None, Some(filter), stability);
}

#[cfg(any(test, feature = "test-support"))]
pub fn record_widened_crate_pass_for_tests(cas_root: &Path, repo: &Path, head: &str, package: &str) {
    record_rust_target_pass_for_tests(cas_root, repo, head, package, None, None, None);
}

#[cfg(any(test, feature = "test-support"))]
fn record_rust_target_pass_for_tests(
    cas_root: &Path,
    repo: &Path,
    head: &str,
    package: &str,
    harness: Option<&str>,
    filter: Option<&str>,
    stability: Option<stability::Proof>,
) {
    let repo = repo.canonicalize().expect("canonical repo");
    let widened = filter.is_none().then(|| widened::Proof {
        runner: "nextest".into(),
        scope: widened::Scope::Crate(package.into()),
        reason: "widened:unclassified-rust-input".into(),
        configs: Default::default(),
    });
    let ran = Selection::Test {
        package: package.to_string(),
        target: match (filter, harness) {
            (None, _) => TestTarget::AllTargets,
            (_, Some(name)) => TestTarget::Test(name.to_owned()),
            _ => TestTarget::Lib,
        },
        filter: filter.map(str::to_owned),
        workspace: None,
    };
    let path = selection_receipt_path(cas_root, &repo, head, &ran);
    std::fs::create_dir_all(path.parent().expect("receipt directory"))
        .expect("create receipt directory");
    let log = path.with_extension("log");
    let binary = package.split('@').next().unwrap();
    let binary = harness.map_or_else(|| binary.to_string(), |name| format!("{binary}::{name}"));
    let mut names = filter.unwrap_or("fixture_case").split('|').map(|term| term.trim().trim_start_matches("test(").trim_start_matches('=').trim_end_matches(')'))
        .collect::<Vec<_>>();
    names.sort_unstable();
    let count = names.len() as u64;
    let mut contents = format!("    Starting {count} tests across 1 binary\n");
    for name in &names {
        contents.push_str(&format!("        PASS [   0.010s] {binary} {name}\n"));
    }
    contents.push_str(&format!("     Summary [   0.010s] {count} tests run: {count} passed, 0 skipped\n"));
    std::fs::write(&log, &contents).unwrap();
    let inventory = Inventory::from([(binary.clone(), (binary, names.into_iter().map(str::to_owned).collect()))]);
    let _ = std::fs::remove_file(execution_path(cas_root, &log, &contents));
    record_execution(cas_root, head, &ran, &[], &inventory, &log, &contents, widened.as_ref()).unwrap();
    let record = CheckReceipt {
        no_default_features: false,
        target: None,
        ran: None,
        head: head.to_string(),
        repo,
        packages: vec![package.to_string()],
        workspace: None,
        test: Some(TestReceipt {
            batch_packages: Vec::new(),
            filter: filter.unwrap_or_default().to_owned(),
            harness: harness.map(str::to_owned),
            count,
            workspace: None,
            ran: Some(ran),
            requested: None,
            stability,
            widened,
            selected_log: Some(log),
            host_path_opt_out: None,
            supervisor_recorded: None,
        }),
    };
    std::fs::write(
        path,
        serde_json::to_vec(&record).expect("serialize receipt"),
    )
    .expect("write receipt");
}

#[cfg(any(test, feature = "test-support"))]
pub fn register_fixture_execution(root: &Path, head: &str, ran: &Selection, path: &Path) {
    let contents = std::fs::read_to_string(path).unwrap();
    let mut inventory = Inventory::new();
    for (binary, name) in pass_rows(&contents) {
        inventory.entry(binary.into()).or_insert_with(|| (binary.into(), vec![])).1.push(name.into());
    }
    record_execution(root, head, ran, &[], &inventory, path, &contents, None).unwrap();
}
