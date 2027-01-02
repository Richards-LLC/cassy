//! Shared host-pressure admission for factory spawns and capped worker builds.
//!
//! Worker panes are cheap to queue but their Cargo processes are not. Keep the
//! guard here, beside the MCP spawn handler, so the decision is made before a
//! request reaches the daemon queue. The process scan is deliberately narrow:
//! only `cargo` processes whose cwd is inside this project's factory worktree
//! root count as worker builders.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::config::{BuildGuardConfig, FactoryConfig};
use crate::factory_target_cache::{FilesystemCapacity, TargetCachePolicy};

// The largest observed first-run target was 8.6 GiB (cas-94ed). Reserve growth
// per live/requested lane; the configurable target-cache watermark stays free.
const ESTIMATED_LANE_GROWTH_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// cas-f8a6: a scratch GC that reclaimed nothing is not repeated by every
/// spawn and capped check (each a separate process) until this cooldown
/// expires or free space moves materially. Capacity is always re-measured.
const ADMISSION_GC_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(300);
const ADMISSION_GC_STATE: &str = "build-guard-admission-gc.json";
const MATERIAL_CHANGE_MIN_BYTES: u64 = 1024 * 1024 * 1024;

/// A refused spawn names this many of the largest reclaimable directories,
/// found by a retention preview bounded to this scan time.
const REFUSAL_RECLAIMABLE_DIRS: usize = 3;
const REFUSAL_RECLAIMABLE_SCAN: std::time::Duration = std::time::Duration::from_secs(3);

/// The last admission GC for one Cassy root, keyed by its location under `cas_root`.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct AdmissionGcAttempt {
    at_unix_secs: u64,
    reclaimed_bytes: u64,
    total_bytes: u64,
    available_bytes: u64,
    /// The largest caches it kept, with the reason for each.
    #[serde(default)]
    holders: Vec<String>,
}

fn unix_secs(time: std::time::SystemTime) -> u64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The last attempt when it reclaimed nothing, is inside the cooldown, and
/// the disk has not changed materially since; any doubt runs the GC.
fn admission_gc_cooling_down(cas_root: &Path, disk: &FilesystemCapacity) -> Option<AdmissionGcAttempt> {
    let attempt = std::fs::read_to_string(cas_root.join(ADMISSION_GC_STATE))
        .ok()
        .and_then(|text| serde_json::from_str::<AdmissionGcAttempt>(&text).ok())?;
    let now = unix_secs(std::time::SystemTime::now());
    let material = MATERIAL_CHANGE_MIN_BYTES.max(disk.total_bytes / 100);
    let cooling = attempt.reclaimed_bytes == 0
        && attempt.at_unix_secs <= now
        && now - attempt.at_unix_secs < ADMISSION_GC_COOLDOWN.as_secs()
        && attempt.total_bytes == disk.total_bytes
        && attempt.available_bytes.abs_diff(disk.available_bytes) < material;
    cooling.then_some(attempt)
}

/// The largest caches a cleanup kept, each with its size, reason, owning
/// project and path.
fn largest_holders(reports: &[(PathBuf, crate::factory_target_cache::TargetCacheReport)]) -> Vec<String> {
    let mut kept: Vec<_> = reports.iter()
        .flat_map(|(root, report)| report.caches.iter().map(move |cache| (root, cache)))
        .filter(|(_, cache)| cache.bytes > 0
            && cache.disposition != crate::factory_target_cache::CacheDisposition::Reclaimed)
        .collect();
    kept.sort_by_key(|(_, cache)| std::cmp::Reverse(cache.bytes));
    kept.into_iter().take(REFUSAL_RECLAIMABLE_DIRS).map(|(root, cache)| format!(
        "{} {:.1}GiB ({}) in project {} at {}",
        cache.worktree.file_name().unwrap_or(cache.worktree.as_os_str()).to_string_lossy(),
        cache.bytes as f64 / 1024_f64.powi(3),
        cache.reason,
        root.parent().unwrap_or(root).display(),
        cache.path.display(),
    )).collect()
}

/// Best effort and atomic: a lost record only costs one extra scan.
fn record_admission_gc(cas_root: &Path, reclaimed_bytes: u64, holders: &[String], disk: &FilesystemCapacity) {
    let attempt = AdmissionGcAttempt {
        at_unix_secs: unix_secs(std::time::SystemTime::now()),
        reclaimed_bytes,
        total_bytes: disk.total_bytes,
        available_bytes: disk.available_bytes,
        holders: holders.to_vec(),
    };
    let Ok(text) = serde_json::to_string(&attempt) else {
        return;
    };
    let temporary = cas_root.join(format!(".{ADMISSION_GC_STATE}.{}.tmp", std::process::id()));
    if std::fs::write(&temporary, text).is_ok()
        && std::fs::rename(&temporary, cas_root.join(ADMISSION_GC_STATE)).is_err()
    {
        let _ = std::fs::remove_file(&temporary);
    }
}

/// Shared projected disk admission. GC reserves the configured builder cap so
/// it can restore headroom before the next capped build is refused.
pub fn disk_pressure(disk: &FilesystemCapacity, lanes: usize) -> bool {
    let growth = ESTIMATED_LANE_GROWTH_BYTES.saturating_mul(lanes as u64);
    let available = disk.available_bytes.saturating_sub(growth);
    let reserve =
        (u128::from(disk.total_bytes) * u128::from(100 - disk.high_watermark_percent)) / 100;
    disk.pressure || u128::from(available) <= reserve
}

/// Linux PSI stall percentages and reclaimable memory, with native macOS memory.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostPressure {
    cpu_some_avg10: Option<f64>,
    memory_some_avg10: Option<f64>,
    memory_some_avg60: Option<f64>,
    available_memory_bytes: Option<u64>,
    /// Measured CPU busy percent over a short window. Hosts without PSI
    /// (macOS) gate on this instead of the I/O-inflated load average.
    cpu_busy_percent: Option<f64>,
}

impl HostPressure {
    fn read(proc_root: &Path) -> Self {
        let psi = |resource: &str| -> Option<(Option<f64>, Option<f64>)> {
            let text = std::fs::read_to_string(proc_root.join("pressure").join(resource)).ok()?;
            let some = text
                .lines()
                .find(|line| line.split_whitespace().next() == Some("some"))?;
            let average = |prefix: &str| {
                some.split_whitespace().find_map(|field| {
                    field
                        .strip_prefix(prefix)?
                        .parse::<f64>()
                        .ok()
                        .filter(|value| value.is_finite() && (0.0..=100.0).contains(value))
                })
            };
            Some((average("avg10="), average("avg60=")))
        };
        let (memory_some_avg10, memory_some_avg60) = psi("memory").unwrap_or_default();
        let available_memory_bytes = std::fs::read_to_string(proc_root.join("meminfo"))
            .ok()
            .and_then(|text| {
                text.lines().find_map(|line| {
                    let mut fields = line.split_whitespace();
                    if fields.next()? != "MemAvailable:" {
                        return None;
                    }
                    let kib = fields.next()?.parse::<u64>().ok()?;
                    if fields.next()? != "kB" {
                        return None;
                    }
                    kib.checked_mul(1024)
                })
            });
        Self {
            cpu_some_avg10: psi("cpu").and_then(|(avg10, _)| avg10),
            memory_some_avg10,
            memory_some_avg60,
            available_memory_bytes,
            cpu_busy_percent: None,
        }
    }

    fn available_memory(&self) -> String {
        self.available_memory_bytes.map_or_else(
            || "unknown".into(),
            |bytes| format!("{:.2}GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0)),
        )
    }

    fn notice(&self) -> String {
        format!(
            "cpu_psi_some_avg10={}%; cpu_busy={}%; memory_psi_some_avg10={}%; memory_psi_some_avg60={}%; available_memory={}",
            format_load(self.cpu_some_avg10),
            format_load(self.cpu_busy_percent),
            format_load(self.memory_some_avg10),
            format_load(self.memory_some_avg60),
            self.available_memory()
        )
    }
}

/// Snapshot used in the spawn receipt and refusal diagnostic.
#[derive(Debug, Clone, PartialEq)]
pub struct BuildGuardSnapshot {
    pub cpu_count: usize,
    pub load_1m: Option<f64>,
    pub live_cargo_workers: usize,
    pub requested_workers: usize,
    pub requested_builders: usize,
    pub expected_build: &'static str,
    pub(crate) builder_deferred: bool,
    pub max_concurrent_builders: usize,
    pub disabled: bool,
    pub pressure: HostPressure,
    pub limits: BuildGuardConfig,
    pub disk: Option<Result<FilesystemCapacity, String>>,
    /// The path whose filesystem `disk` measured.
    pub disk_path: Option<PathBuf>,
    /// Largest reclaimable directories (largest first), set only for a refusal.
    pub reclaimable: Vec<(PathBuf, u64)>,
    /// What the last cleanup kept, set only when it freed nothing.
    pub holders: Vec<String>,
}

impl BuildGuardSnapshot {
    /// A preassigned worker can implement while worker-check waits for a slot.
    /// Keep the projected builder for disk admission. A zero cap never frees.
    pub(crate) fn for_implementation(mut self) -> Self {
        self.builder_deferred = self.requested_builders == 1
            && self.max_concurrent_builders > 0
            && self.live_cargo_workers >= self.max_concurrent_builders;
        self
    }

    pub fn build_capacity(&self, observed_at: chrono::DateTime<chrono::Utc>) -> crate::factory_build_routing::BuildCapacity {
        crate::factory_build_routing::BuildCapacity {
            observed_at,
            platform: Some(std::env::consts::OS.into()),
            free_slots: if self.violations().is_empty() {
                self.max_concurrent_builders.saturating_sub(self.live_cargo_workers)
            } else { 0 },
            load_1m: self.load_1m, cpu_count: self.cpu_count,
            cpu_psi_avg10: self.pressure.cpu_some_avg10,
            memory_psi_avg10: self.pressure.memory_some_avg10,
            live_workers: None,
            max_workers: None,
            project_workers: None,
            idle_since: None,
            worker_slots: None,
            pulled_at: None,
        }
    }

    /// Measure the disk with `probe` and, when it refuses this admission, run
    /// the scratch GC here and then on the other projects sharing the disk.
    pub fn with_disk_probe(
        mut self,
        cas_root: &Path,
        config: &FactoryConfig,
        target_dir: Option<&Path>,
        probe: impl Fn(&Path, TargetCachePolicy) -> std::io::Result<FilesystemCapacity>,
    ) -> Self {
        let source = crate::factory_scratch::build_filesystem(cas_root, config);
        let existing = target_dir.and_then(crate::factory_scratch::existing_ancestor).unwrap_or(&source);
        self.disk_path = Some(existing.to_path_buf());
        let policy = TargetCachePolicy::from(config);
        let measure = || {
            probe(existing, policy).map_err(|error| {
                format!(
                    "disk capacity unavailable for {}: {error}",
                    existing.display()
                )
            })
        };
        self.disk = Some(measure());
        let lanes = self
            .live_cargo_workers
            .saturating_add(self.requested_builders);
        let pressured = match &self.disk {
            Some(Ok(disk)) if self.requested_builders > 0 && disk_pressure(disk, lanes) => {
                Some(disk.clone())
            }
            _ => None,
        };
        // Source GC only helps if it can free bytes on the measured device.
        let pressured = pressured.filter(|_| existing == source
            || crate::factory_scratch::ensure_same_filesystem(&source, existing).is_ok());
        if let Some(disk) = &pressured
            && let Some(attempt) = admission_gc_cooling_down(cas_root, disk)
        {
            self.holders = attempt.holders;
            eprintln!(
                "Build guard scratch GC skipped: the last attempt reclaimed nothing within {}s and free space is unchanged",
                ADMISSION_GC_COOLDOWN.as_secs()
            );
        } else if pressured.is_some() {
            // One attempt per admission, with the same provenance, quiet-window,
            // warm retention and nonblocking destructive locks as manual GC.
            let own = crate::factory_target_cache::reclaim_scratch_for_admission(
                cas_root,
                policy,
                |path, policy| {
                    // GC reloads persisted configuration. A changed or absent
                    // scratch setting must not redirect this admission's probe.
                    if path != source
                        || (path != existing && crate::factory_scratch::ensure_same_filesystem(path, existing).is_err())
                    {
                        return Err(std::io::Error::other(
                            "scratch filesystem changed during admission; cleanup deferred",
                        ));
                    }
                    probe(path, policy)
                },
            );
            let completed = own.is_ok();
            let mut reports = Vec::new();
            match own {
                Ok(report) => reports.push((cas_root.to_path_buf(), report)),
                Err(error) => eprintln!("Build guard scratch GC deferred: {error}"),
            }
            // The disk is shared: another project's retired slots can hold it
            // above this project's watermark while below their owner's.
            reports.extend(crate::factory_target_cache::reclaim_sibling_slots(
                cas_root, existing, policy, &probe,
                || measure().is_ok_and(|disk| !disk_pressure(&disk, lanes)),
            ));
            let reclaimed: u64 = reports.iter().map(|(_, report)| report.reclaimed_bytes).sum();
            eprintln!(
                "Build guard scratch GC: reclaimed {reclaimed} bytes from {} target(s) in {} project(s); warm, live and unverifiable targets retained",
                reports.iter().flat_map(|(_, report)| &report.caches)
                    .filter(|cache| cache.disposition
                        == crate::factory_target_cache::CacheDisposition::Reclaimed)
                    .count(),
                reports.len(),
            );
            self.holders = largest_holders(&reports);
            // Even a partial cleanup or competing GC may have freed capacity.
            // Never credit planned/logical bytes as actual filesystem headroom.
            self.disk = Some(measure());
            // A deferred GC is retried; only a completed attempt starts the cooldown.
            if let (true, Some(Ok(disk))) = (completed, &self.disk) {
                record_admission_gc(cas_root, reclaimed, &self.holders, disk);
            }
        }
        self
    }

    /// Name what could be freed when the disk is what refuses this admission.
    fn with_reclaimable(mut self, scan: impl FnOnce() -> Vec<(PathBuf, u64)>) -> Self {
        if self.violations().iter().any(|violation| violation.starts_with("disk ")) {
            self.reclaimable = scan();
            self.reclaimable.truncate(REFUSAL_RECLAIMABLE_DIRS);
        }
        self
    }

    /// Blocking bounded scan; call it only where a refusal is about to be shown.
    pub fn with_reclaimable_dirs(self, cas_root: &Path) -> Self {
        self.with_reclaimable(|| {
            crate::artifacts::retention::host::reclaimable_by_size(cas_root, REFUSAL_RECLAIMABLE_SCAN)
        })
    }

    fn with_host(mut self, proc_root: &Path, config: &FactoryConfig) -> Self {
        self.load_1m = std::fs::read_to_string(proc_root.join("loadavg"))
            .ok()
            .and_then(|text| text.split_whitespace().next()?.parse::<f64>().ok())
            .filter(|load| load.is_finite() && *load >= 0.0);
        self.limits = config.build_guard.effective();
        self.pressure = HostPressure::read(proc_root);
        #[cfg(target_os = "macos")]
        if proc_root == Path::new("/proc") {
            // Injected proc fixtures must not accidentally sample the host.
            self.load_1m = macos_load_1m();
            self.pressure.available_memory_bytes = macos_available_memory();
            self.pressure.cpu_busy_percent = macos_cpu_busy_percent();
        }
        self
    }

    /// Refuse host contention or a projected builder count above the cap.
    pub fn violations(&self) -> Vec<String> {
        self.admission_violations(false)
    }

    /// [`Self::violations`], optionally carrying the earlier CPU admission
    /// (cas-f616). A lane proof's second capped step carries its first
    /// step's admission: the load that step raised must not refuse its own
    /// continuation. Disk, memory pressure and the builder cap are never waived.
    pub fn admission_violations(&self, load_admitted: bool) -> Vec<String> {
        if self.disabled {
            return Vec::new();
        }
        let mut violations = Vec::new();
        if self.requested_builders > 0 {
            match &self.disk {
                Some(Ok(disk)) => {
                    let lanes = self
                        .live_cargo_workers
                        .saturating_add(self.requested_builders);
                    if disk_pressure(disk, lanes) {
                        violations.push(format!(
                            "disk {:.2}GiB available on the filesystem of {} ({}% of {:.0}GiB used); estimated {} lane(s) x 10GiB growth would reach the {}% high watermark; free target caches before retrying{}",
                            disk.available_bytes as f64 / 1024_f64.powi(3),
                            self.disk_path
                                .as_deref()
                                .map_or_else(|| String::from("an unrecorded path"), |path| path.display().to_string()),
                            disk.used_percent,
                            disk.total_bytes as f64 / 1024_f64.powi(3),
                            lanes,
                            disk.high_watermark_percent,
                            if self.holders.is_empty() {
                                String::new()
                            } else {
                                format!(". Cleanup did not free enough; largest kept caches: {}{}", self.holders.join(", "),
                                    if cfg!(target_os = "macos") {
                                        format!(". To reclaim an idle one, run in its project's terminal: {}",
                                            crate::factory_target_cache::TERMINAL_RECLAIM_COMMAND)
                                    } else { String::new() })
                            },
                        ));
                    }
                }
                Some(Err(error)) => violations.push(format!("disk probe failed: {error}")),
                None => {}
            }
        }
        if !load_admitted {
            if let Some(cpu) = self.pressure.cpu_some_avg10 {
                if cpu > self.limits.max_cpu_pressure_percent {
                    violations.push(format!(
                        "CPU PSI some avg10 {cpu:.2}% exceeds {:.2}%",
                        self.limits.max_cpu_pressure_percent
                    ));
                }
            } else if let Some(busy) = self.pressure.cpu_busy_percent {
                // cas-234d: macOS load counts threads blocked on I/O
                // (Spotlight, fseventsd), so measured CPU busy gates instead.
                if busy > self.limits.max_cpu_pressure_percent {
                    violations.push(format!(
                        "CPU busy {busy:.1}% exceeds {:.2}%",
                        self.limits.max_cpu_pressure_percent
                    ));
                }
            } else if let Some(load) = self.load_1m
                && load > self.cpu_count as f64 * self.limits.max_load_ratio
            {
                violations.push(format!(
                    "1-minute load {load:.2} exceeds {} CPUs x max_load_ratio={:.2}",
                    self.cpu_count, self.limits.max_load_ratio
                ));
            }
        }
        // Continuing a recently admitted proof never waives fresh memory safety.
        let memory_limit = self.limits.max_memory_pressure_percent;
        if self
            .pressure
            .memory_some_avg60
            .or(self.pressure.memory_some_avg10)
            .is_some_and(|memory| memory > memory_limit)
        {
            violations.push(format!(
                "memory PSI exceeds {memory_limit:.2}% (some avg10={}%, avg60={}%, available_memory={})",
                format_load(self.pressure.memory_some_avg10),
                format_load(self.pressure.memory_some_avg60),
                self.pressure.available_memory(),
            ));
        }
        if let Some(bytes) = self.pressure.available_memory_bytes
            && bytes < u64::from(self.limits.min_available_memory_gib) * 1024 * 1024 * 1024
        {
            violations.push(format!(
                "available memory {:.2}GiB is below {}GiB",
                bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                self.limits.min_available_memory_gib
            ));
        }
        if self.requested_builders > 0 && !self.builder_deferred {
            let projected = self
                .live_cargo_workers
                .saturating_add(self.requested_builders);
            if projected > self.max_concurrent_builders {
                violations.push(format!(
                    "{} live/requested Cargo builders would exceed max_concurrent_builders={}",
                    projected, self.max_concurrent_builders
                ));
            }
        }
        violations
    }

    pub fn refusal_message(&self) -> String {
        let violations = self.violations();
        if let Some(disk) = violations.iter().find(|reason| reason.starts_with("disk ")) {
            let reclaimable = if self.reclaimable.is_empty() {
                String::new()
            } else {
                format!(
                    "\nLargest reclaimable directories: {}.",
                    self.reclaimable
                        .iter()
                        .map(|(path, bytes)| format!(
                            "{} ({:.2}GiB)",
                            path.display(),
                            *bytes as f64 / 1024_f64.powi(3)
                        ))
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            };
            return format!(
                "Waiting for build admission: {disk}.{reclaimable}\nRetry the same spawn_workers request after restoring disk headroom."
            );
        }
        let retry = if violations
            .iter()
            .any(|violation| violation.contains("max_concurrent_builders="))
        {
            " Retry the same spawn_workers request after a Cargo worker releases a builder slot; pass force=true only for an intentional override."
        } else {
            " Pass force=true to override this soft guard."
        };
        format!(
            "Build concurrency guard: waiting for admission; refusing spawn of {} worker(s): {}. Current state: load_1m={}, cpu_count={}, live_cargo_workers={}, requested_builders={}, expected_build={}, max_concurrent_builders={}.{}",
            self.requested_workers,
            violations.join("; "),
            format_load(self.load_1m),
            self.cpu_count,
            self.live_cargo_workers,
            self.requested_builders,
            self.expected_build,
            self.max_concurrent_builders,
            retry,
        )
    }

    /// The disk reading taken with this snapshot, for notices that outlive
    /// the refusal that first measured it.
    pub fn disk_reading(&self) -> String {
        match &self.disk {
            Some(Ok(disk)) => format!("disk_available={:.2}GiB", disk.available_bytes as f64 / 1024_f64.powi(3)),
            Some(Err(error)) => format!("disk_probe_failed={error}"),
            None => "disk_available=unknown".to_string(),
        }
    }

    pub fn receipt_notice(&self, forced: bool) -> String {
        let violations = self.violations();
        let state = if self.disabled {
            "disabled by CAS_FACTORY_BUILD_GUARD=off".to_string()
        } else if violations.is_empty() && self.builder_deferred {
            "implementation can proceed while capped builds wait for a free slot".to_string()
        } else if violations.is_empty() {
            "within limits".to_string()
        } else if forced {
            format!("forced override ({})", violations.join("; "))
        } else {
            violations.join("; ")
        };
        let state = format!("{state}; {}", self.pressure.notice());
        format!(
            "\nBuild guard: {state}; load_1m={} / cpu_count={}; live_cargo_workers={}; requested_workers={}; requested_builders={}; expected_build={}; max_concurrent_builders={}",
            format_load(self.load_1m),
            self.cpu_count,
            self.live_cargo_workers,
            self.requested_workers,
            self.requested_builders,
            self.expected_build,
            self.max_concurrent_builders,
        )
    }
}

/// Evaluate a supplied snapshot. Keeping this pure makes the refusal/force
/// contract testable without mutating `/proc` or relying on host load.
#[cfg(any(test, feature = "test-support"))]
pub fn evaluate(
    cpu_count: usize,
    load_1m: Option<f64>,
    live_cargo_workers: usize,
    requested_workers: usize,
    max_concurrent_builders: usize,
) -> BuildGuardSnapshot {
    evaluate_for_task(
        cpu_count,
        load_1m,
        live_cargo_workers,
        requested_workers,
        max_concurrent_builders,
        None,
    )
}

/// A preassigned task can wait for a builder, but still reserves disk headroom
/// unless marked no-code or docs-only. Unassigned work and builds need a slot.
pub fn evaluate_for_task(
    cpu_count: usize,
    load_1m: Option<f64>,
    live_cargo_workers: usize,
    requested_workers: usize,
    max_concurrent_builders: usize,
    task: Option<&cas_types::Task>,
) -> BuildGuardSnapshot {
    let expected_build = task_build_expectation(task);
    let requested_builders = if matches!(expected_build, "no-code" | "docs-only") {
        0
    } else {
        requested_workers
    };
    let snapshot = BuildGuardSnapshot {
        cpu_count: cpu_count.max(1),
        load_1m,
        live_cargo_workers,
        requested_workers,
        requested_builders,
        expected_build,
        builder_deferred: false,
        max_concurrent_builders,
        disabled: false,
        pressure: HostPressure::default(),
        limits: BuildGuardConfig::default(),
        disk: None,
        disk_path: None,
        reclaimable: Vec::new(),
        holders: Vec::new(),
    };
    if task.is_some() {
        snapshot.for_implementation()
    } else {
        snapshot
    }
}

pub(crate) fn task_build_expectation(task: Option<&cas_types::Task>) -> &'static str {
    let Some(task) = task else {
        return "unknown (counted conservatively)";
    };
    if task.execution_note.as_deref() == Some("no-code") {
        return "no-code";
    }
    if task.labels.iter().any(|label| {
        matches!(
            label.trim().to_ascii_lowercase().replace('_', "-").as_str(),
            "docs-only" | "documentation-only"
        )
    }) {
        return "docs-only";
    }
    "yes"
}

/// Inspect the host and evaluate the requested spawn against the factory cap.
pub fn inspect(
    cas_root: &Path,
    config: &FactoryConfig,
    requested_workers: usize,
) -> BuildGuardSnapshot {
    inspect_for_task(cas_root, config, requested_workers, None)
}

/// Inspect host pressure while accounting for the pre-assigned task's build
/// expectation, when one is available.
pub fn inspect_for_task(
    cas_root: &Path,
    config: &FactoryConfig,
    requested_workers: usize,
    task: Option<&cas_types::Task>,
) -> BuildGuardSnapshot {
    inspect_task(cas_root, config, requested_workers, task, true, true, None)
}

/// Observe the same single-task spawn policy without reclaiming scratch.
pub(crate) fn observe_spawn(root: &Path, config: &FactoryConfig, task: &cas_types::Task) -> BuildGuardSnapshot {
    inspect_task(root, config, 1, Some(task), false, true, None)
}

/// Heartbeats observe admission without running destructive scratch reclaim.
pub fn inspect_capacity(cas_root: &Path, config: &FactoryConfig) -> BuildGuardSnapshot {
    inspect_task(cas_root, config, 1, None, false, true, None)
}

/// One capped build's admission. A worker's build never takes the operator's
/// CAS_FACTORY_BUILD_GUARD=off (cas-23114, cas-2965); spawns, routing and
/// supervisor or operator builds keep it.
pub fn inspect_build(cas_root: &Path, config: &FactoryConfig, worker: bool, target_dir: Option<&Path>) -> BuildGuardSnapshot {
    inspect_task(cas_root, config, 1, None, true, !worker, target_dir)
}

/// [`inspect_build`] for a second checkout of a run that already holds its
/// builder slot. That slot is the requested builder, so it is not also live.
pub fn inspect_held_build(cas_root: &Path, config: &FactoryConfig, worker: bool, target_dir: Option<&Path>) -> BuildGuardSnapshot {
    let mut snapshot = inspect_build(cas_root, config, worker, target_dir);
    snapshot.live_cargo_workers = live_cargo_workers_besides(cas_root, 1);
    snapshot
}

// gate-audit[build_guard_disabled_override]: bypass G-135 The operator disables soft capacity admission; successful spawn/build producer emits the tag after admission.
// gate-audit[honor_override]: selector Narrows the operator bypass: a worker's capped build passes false, so it never skips host-pressure admission (cas-23114).
// gate-audit[reclaim]: selector Controls capacity measurement cleanup, never authorizes an over-capacity build.
// gate-audit[accepted_by]: factory_spawn_workers_in_with_name_source
fn inspect_task(
    cas_root: &Path,
    config: &FactoryConfig,
    requested_workers: usize,
    task: Option<&cas_types::Task>,
    reclaim: bool,
    honor_override: bool,
    target_dir: Option<&Path>,
) -> BuildGuardSnapshot {
    let cpu_count = std::thread::available_parallelism()
        .map(|parallelism| parallelism.get())
        .unwrap_or(1);
    if honor_override && build_guard_disabled_override() {
        let mut snapshot = evaluate_for_task(
            cpu_count,
            None,
            0,
            requested_workers,
            config.max_concurrent_builders,
            task,
        );
        snapshot.disabled = true;
        return snapshot;
    }
    // Real admission-path tests supply a /proc fixture at the OS boundary.
    // Production has no request, environment or global override.
    #[cfg(any(test, feature = "test-support"))]
    let fixture = host_fixture::proc_root(cas_root);
    #[cfg(any(test, feature = "test-support"))]
    let proc_root = fixture.as_deref().unwrap_or(Path::new("/proc"));
    #[cfg(not(any(test, feature = "test-support")))]
    let proc_root = Path::new("/proc");
    let mut snapshot = evaluate_for_task(
        cpu_count,
        None,
        live_cargo_worker_count(cas_root),
        requested_workers,
        config.max_concurrent_builders,
        task,
    )
    .with_host(proc_root, config);
    if reclaim {
        snapshot.with_disk_probe(cas_root, config, target_dir, crate::factory_target_cache::capacity_status)
    } else {
        let filesystem = crate::factory_scratch::build_filesystem(cas_root, config);
        snapshot.disk_path = Some(filesystem.clone());
        snapshot.disk = Some(crate::factory_target_cache::capacity_status(
            &filesystem, TargetCachePolicy::from(config),
        ).map_err(|error| format!("disk capacity unavailable: {error}")));
        snapshot
    }
}

/// Thread-scoped host fixture for one store, cleared when the guard drops.
#[cfg(any(test, feature = "test-support"))]
pub mod host_fixture {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    thread_local! {
        static FIXTURE: RefCell<Option<(PathBuf, PathBuf)>> = const { RefCell::new(None) };
    }

    pub struct HostFixture;

    impl HostFixture {
        pub fn new(cas_root: &Path, proc_root: &Path) -> Self {
            let root = cas_root.canonicalize().unwrap_or_else(|_| cas_root.to_path_buf());
            FIXTURE.with(|fixture| *fixture.borrow_mut() = Some((root, proc_root.to_path_buf())));
            Self
        }
    }

    impl Drop for HostFixture {
        fn drop(&mut self) {
            FIXTURE.with(|fixture| *fixture.borrow_mut() = None);
        }
    }

    pub(super) fn proc_root(cas_root: &Path) -> Option<PathBuf> {
        let root = cas_root.canonicalize().unwrap_or_else(|_| cas_root.to_path_buf());
        FIXTURE.with(|fixture| fixture.borrow().as_ref()
            .filter(|(fixture_root, _)| *fixture_root == root).map(|(_, proc)| proc.clone()))
    }
}

#[cfg(target_os = "macos")]
fn macos_load_1m() -> Option<f64> {
    let mut load = 0.0;
    // SAFETY: getloadavg may write exactly one double into this valid pointer.
    (unsafe { libc::getloadavg(&mut load, 1) } == 1)
        .then_some(load)
        .filter(|value| value.is_finite() && *value >= 0.0)
}

/// Busy percent between two cumulative `[user, system, idle, nice]` tick
/// samples, allowing the 32-bit Mach counters to wrap; `None` if no time elapsed.
#[cfg(any(target_os = "macos", test))]
fn cpu_busy_from_ticks(before: [u32; 4], after: [u32; 4]) -> Option<f64> {
    let delta = |index: usize| u64::from(after[index].wrapping_sub(before[index]));
    let (user, system, idle, nice) = (delta(0), delta(1), delta(2), delta(3));
    let total = user + system + idle + nice;
    (total > 0).then(|| (user + system + nice) as f64 * 100.0 / total as f64)
}

#[cfg(target_os = "macos")]
#[allow(deprecated)] // libc deprecates mach_task_self but requires its port here.
fn with_macos_host(
    probe: impl FnOnce(libc::mach_port_t) -> libc::kern_return_t,
) -> libc::kern_return_t {
    unsafe extern "C" {
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
    }
    // SAFETY: mach_host_self returns a send right owned by this call.
    let host = unsafe { libc::mach_host_self() };
    let status = probe(host);
    // SAFETY: release this call's send right after the statistics query.
    unsafe { mach_port_deallocate(libc::mach_task_self(), host) };
    status
}

#[cfg(target_os = "macos")]
fn macos_cpu_ticks() -> Option<[u32; 4]> {
    let mut info = std::mem::MaybeUninit::<libc::host_cpu_load_info>::zeroed();
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    // SAFETY: the zeroed buffer is sized for HOST_CPU_LOAD_INFO and count is
    // its integer count. The helper owns and releases the host send right.
    let status = with_macos_host(|host| unsafe {
        libc::host_statistics(
            host,
            libc::HOST_CPU_LOAD_INFO,
            info.as_mut_ptr().cast(),
            &mut count,
        )
    });
    if status != libc::KERN_SUCCESS {
        return None;
    }
    // SAFETY: a successful call populated the buffer.
    let ticks = unsafe { info.assume_init() }.cpu_ticks;
    let tick = |state: libc::c_int| ticks[state as usize];
    Some([
        tick(libc::CPU_STATE_USER),
        tick(libc::CPU_STATE_SYSTEM),
        tick(libc::CPU_STATE_IDLE),
        tick(libc::CPU_STATE_NICE),
    ])
}

#[cfg(target_os = "macos")]
fn macos_cpu_busy_percent() -> Option<f64> {
    let before = macos_cpu_ticks()?;
    std::thread::sleep(std::time::Duration::from_millis(250));
    cpu_busy_from_ticks(before, macos_cpu_ticks()?)
}

#[cfg(target_os = "macos")]
fn macos_available_memory() -> Option<u64> {
    let mut stats = std::mem::MaybeUninit::<libc::vm_statistics64>::zeroed();
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: the zeroed buffer is sized for HOST_VM_INFO64 and count is its
    // integer count. The helper owns and releases the host send right.
    let status = with_macos_host(|host| unsafe {
        libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            stats.as_mut_ptr().cast(),
            &mut count,
        )
    });
    if status != libc::KERN_SUCCESS || count < 3 {
        return None;
    }
    // SAFETY: the buffer was zeroed and a successful call populated the first
    // fields. Free pages already include speculative pages (vm_statistics.h).
    let stats = unsafe { stats.assume_init() };
    // SAFETY: sysconf has no pointer parameters or side effects on Rust memory.
    let page_size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    // Inactive pages are reclaimable. Do not add speculative or purgeable
    // pages again: those overlap free/active/inactive counts.
    (u64::from(stats.free_count) + u64::from(stats.inactive_count)).checked_mul(page_size)
}

// gate-audit[forward]: Returns the operator env switch; successful spawn or capped-build admission emits G-135. Hard OS builder slots remain mandatory.
fn build_guard_disabled_override() -> bool {
    std::env::var("CAS_FACTORY_BUILD_GUARD")
        .ok()
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("off"))
}

/// Render the effective worker build settings in the queued spawn receipt.
/// Numeric config/env overrides are preserved; `auto` follows the same floor
/// and fleet divisor as cas-pty's worker environment injection.
pub fn throttle_notice(
    config: &FactoryConfig,
    requested_workers: usize,
    guard: &BuildGuardSnapshot,
) -> String {
    let configured_jobs = std::env::var("CAS_FACTORY_CARGO_BUILD_JOBS")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| config.cargo_build_jobs.clone());
    let jobs = if configured_jobs.trim().parse::<usize>().is_ok() {
        configured_jobs.trim().to_string()
    } else {
        let divisor = 4usize.max(requested_workers.max(1));
        (2usize.max(guard.cpu_count / divisor)).to_string()
    };
    let nice_enabled = std::env::var("CAS_FACTORY_NICE_WORKER")
        .map(|value| value == "1")
        .unwrap_or(config.nice_cargo);
    let nice_level = std::env::var("CAS_FACTORY_NICE_LEVEL")
        .ok()
        .and_then(|value| value.trim().parse::<i32>().ok())
        .unwrap_or(10);
    let nice = if nice_enabled {
        format!("nice -n {nice_level}")
    } else {
        "disabled".to_string()
    };
    format!(
        "\nBuild throttle: CARGO_BUILD_JOBS={jobs} per worker; command priority={nice}; worker build cap={}.",
        config.max_concurrent_builders
    )
}

fn format_load(load: Option<f64>) -> String {
    load.map_or_else(|| "unknown".to_string(), |value| format!("{value:.2}"))
}

/// Count distinct worker cwd roots with a live `cargo` process. A worker can
/// have more than one cargo child during a nested command, so counting pids
/// would overstate builder concurrency. Read failures are ignored: an
/// unverifiable process must not turn a soft guard into a deadlock.
#[cfg(target_os = "linux")]
fn proc_cargo_worker_count(cas_root: &Path) -> usize {
    let worktrees = crate::config::worktree_root_for_cas_root(cas_root);
    let worktrees = worktrees.canonicalize().unwrap_or(worktrees);
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return 0;
    };
    let mut roots = HashSet::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()
            .map(|value| value.trim().to_string());
        if comm.as_deref() != Some("cargo") {
            continue;
        }
        let Ok(cwd) = std::fs::read_link(format!("/proc/{pid}/cwd")) else {
            continue;
        };
        if !cwd.starts_with(&worktrees) {
            continue;
        }
        roots.insert(cwd);
    }
    roots.len()
}

#[cfg(not(target_os = "linux"))]
fn proc_cargo_worker_count(_cas_root: &Path) -> usize {
    0
}

pub(crate) fn live_cargo_worker_count(cas_root: &Path) -> usize {
    live_cargo_workers_besides(cas_root, 0)
}

/// Live builders other than the `held` slots the caller itself occupies.
fn live_cargo_workers_besides(cas_root: &Path, held: usize) -> usize {
    use fs2::FileExt;
    // OS slot locks are the portable source of live capped builders. Empty
    // lock files survive a run; only an occupied lock reserves target growth.
    let occupied = std::fs::read_dir(cas_root.join(cas_types::factory_scratch::WORKER_CHECK_SLOTS_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            cas_types::factory_scratch::parse_slot_lock_index(&name).is_some()
        })
        .filter(|entry| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(entry.path())
                .is_ok_and(|file| match file.try_lock_exclusive() {
                    Ok(()) => false, // Closing this descriptor releases the probe lock.
                    Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
                })
        })
        .count();
    occupied.saturating_sub(held).max(proc_cargo_worker_count(cas_root))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// cas-f8a6: a fruitless admission GC is not repeated on every request.
    #[cfg(target_os = "linux")]
    #[test]
    fn fruitless_admission_gc_cools_down_but_still_measures_cas_f8a6() {
        use std::cell::Cell;
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let cas = env.home().join("repo/.cas");
        let scratch = env.home().join("scratch");
        std::fs::create_dir_all(cas.join("worktrees")).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(
            cas.join("config.toml"),
            format!(
                "[factory]\nscratch_root = {:?}\n",
                scratch.display().to_string()
            ),
        )
        .unwrap();
        let stray = cas_types::factory_scratch::project_scratch_dir(&scratch, &cas).join("targets/stray");
        std::fs::create_dir_all(&stray).unwrap();
        std::fs::write(stray.join("output"), "kept").unwrap();
        let config = crate::config::Config::load(&cas).unwrap().factory();
        let gib = 1024_u64.pow(3);
        let available = Cell::new(10 * gib);
        let probes = Cell::new(0);
        let admit = || {
            let before = probes.get();
            let snapshot =
                evaluate(32, Some(0.0), 0, 1, 1).with_disk_probe(&cas, &config, None, |path, policy| {
                    probes.set(probes.get() + 1);
                    crate::factory_target_cache::capacity_status_with(path, policy, |_| {
                        Ok(crate::fs_space::FsSpace {
                            total_bytes: 100 * gib,
                            available_bytes: available.get(),
                            free_bytes: available.get(),
                        })
                    })
                });
            (probes.get() - before, snapshot)
        };
        let (first, fruitless) = admit();
        assert!(
            first > 1,
            "pressured admission runs the scratch GC: {first} probe(s)"
        );
        let (second, snapshot) = admit();
        assert_eq!(
            second, 1,
            "nothing was reclaimable: no rescan inside the cooldown"
        );
        let kept = "stray 0.0GiB (scratch target has no verifiable checkout owner";
        for snapshot in [&fruitless, &snapshot] {
            assert!(snapshot.violations().join("; ").contains(kept), "{:?}", snapshot.violations());
        }

        available.set(4 * gib);
        let (changed, _) = admit();
        assert!(
            changed > 1,
            "a material change in free bytes ends the cooldown"
        );
        let state = cas.join(ADMISSION_GC_STATE);
        let mut attempt: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
        attempt["at_unix_secs"] =
            (attempt["at_unix_secs"].as_u64().unwrap() - ADMISSION_GC_COOLDOWN.as_secs() - 1)
                .into();
        std::fs::write(&state, attempt.to_string()).unwrap();
        let (expired, _) = admit();
        assert!(expired > 1, "an expired cooldown runs the scratch GC again");
    }

    #[test]
    fn cas_94ed_disk_admission_projects_target_growth_on_scratch_volume() {
        use fs2::FileExt;
        let root = tempfile::tempdir().unwrap();
        let slots = root.path().join("worker-check-slots");
        std::fs::create_dir(&slots).unwrap();
        let slot = std::fs::File::create(slots.join("slot-0.lock")).unwrap();
        slot.lock_exclusive().unwrap();
        let live = live_cargo_worker_count(root.path());
        assert_eq!(live, 1, "portable occupied slots must reserve disk growth");
        let config = FactoryConfig {
            scratch_root: Some(root.path().join("future/targets").display().to_string()),
            ..FactoryConfig::default()
        };
        let gib = 1024_u64.pow(3);
        for (available_gib, refused) in [(40, false), (30, true), (10, true)] {
            let snapshot = evaluate(32, Some(1.0), live, 1, 4).with_disk_probe(
                Path::new("/wrong-repository-volume"),
                &config,
                None,
                |path, policy| {
                    assert_eq!(path, root.path(), "probe the actual scratch volume");
                    crate::factory_target_cache::capacity_status_with(path, policy, |_| {
                        Ok(crate::fs_space::FsSpace {
                            total_bytes: 100 * gib,
                            available_bytes: available_gib * gib,
                            free_bytes: available_gib * gib,
                        })
                    })
                },
            );
            for continuation in [false, true] {
                let violations = snapshot.admission_violations(continuation);
                assert_eq!(
                    violations.iter().any(|v| v.starts_with("disk ")),
                    refused,
                    "{available_gib}GiB: {violations:?}"
                );
            }
            let spawn = BuildGuardSnapshot {
                max_concurrent_builders: 1,
                ..snapshot.clone()
            }
            .for_implementation();
            assert_eq!(spawn.violations().is_empty(), !refused);
            let no_build = BuildGuardSnapshot {
                requested_builders: 0,
                ..snapshot
            };
            assert!(
                no_build.violations().is_empty(),
                "no-code work consumes no target growth"
            );
        }
        drop(slot);
        assert_eq!(
            live_cargo_worker_count(root.path()),
            0,
            "stale slot files are not live builders"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cas_94ed_macos_native_host_probes_are_available() {
        assert!(macos_cpu_ticks().is_some());
        let snapshot = evaluate(32, None, 0, 1, 4)
            .with_host(Path::new("/proc"), &FactoryConfig::default());
        assert!(
            snapshot
                .load_1m
                .is_some_and(|load| load.is_finite() && load >= 0.0),
            "{snapshot:?}"
        );
        assert!(
            snapshot
                .pressure
                .available_memory_bytes
                .is_some_and(|bytes| bytes > 0),
            "{snapshot:?}"
        );
        assert!(
            snapshot
                .pressure
                .cpu_busy_percent
                .is_some_and(|busy| busy.is_finite() && (0.0..=100.0).contains(&busy)),
            "{snapshot:?}"
        );
    }

    fn fake_proc(load: f64, cpu: &str, memory: &str, available_kib: u64) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("pressure")).unwrap();
        std::fs::write(root.path().join("loadavg"), format!("{load} 0 0 1/1 1\n")).unwrap();
        std::fs::write(root.path().join("pressure/cpu"), cpu).unwrap();
        std::fs::write(root.path().join("pressure/memory"), memory).unwrap();
        std::fs::write(
            root.path().join("meminfo"),
            format!("MemAvailable: {available_kib} kB\n"),
        )
        .unwrap();
        root
    }

    #[test]
    fn cas_2d63_admission_uses_proc_pressure_and_preserves_builder_cap() {
        for (label, load, cpu, memory, available, allowed) in [
            (
                "quiet PSI, noisy load",
                64.0,
                "some avg10=2.5 avg60=1 total=42",
                "some avg10=0.1",
                8 * 1024 * 1024,
                true,
            ),
            (
                "CPU contention",
                2.0,
                "some avg10=95.0",
                "some avg10=0.1",
                8 * 1024 * 1024,
                false,
            ),
            (
                "large transient memory spike",
                2.0,
                "some avg10=2.5",
                "some avg10=12.32 avg60=5.36",
                29_370_614,
                true,
            ),
            (
                "quiet moment under sustained memory pressure",
                2.0,
                "some avg10=2.5",
                "some avg10=2.93 avg60=12.0",
                38 * 1024 * 1024,
                false,
            ),
            (
                "avg10 fallback without avg60",
                2.0,
                "some avg10=2.5",
                "some avg10=12.32",
                38 * 1024 * 1024,
                false,
            ),
            (
                "low available memory",
                2.0,
                "some avg10=2.5",
                "some avg10=12.32 avg60=5.36",
                1024 * 1024,
                false,
            ),
            ("PSI unavailable", 64.0, "", "", 8 * 1024 * 1024, false),
            (
                "invalid PSI",
                64.0,
                "some avg10=NaN",
                "some avg10=0.1",
                8 * 1024 * 1024,
                false,
            ),
        ] {
            let proc = fake_proc(load, cpu, memory, available);
            let snapshot = evaluate(32, None, 0, 1, 4)
                .with_host(proc.path(), &FactoryConfig::default());
            assert_eq!(
                snapshot.violations().is_empty(),
                allowed,
                "{label}: {:?}",
                snapshot.violations()
            );
            let capacity = snapshot.build_capacity(chrono::Utc::now());
            assert_eq!(capacity.free_slots, if allowed { 4 } else { 0 }, "{label}");
            assert_eq!(capacity.cpu_psi_avg10, snapshot.pressure.cpu_some_avg10);
            assert_eq!(capacity.memory_psi_avg10, snapshot.pressure.memory_some_avg10);
            if allowed {
                let crowded = BuildGuardSnapshot {
                    live_cargo_workers: 4,
                    ..snapshot
                };
                assert!(
                    crowded
                        .admission_violations(true)
                        .iter()
                        .any(|v| v.contains("max_concurrent_builders"))
                );
            } else if matches!(
                label,
                "quiet moment under sustained memory pressure"
                    | "avg10 fallback without avg60"
                    | "low available memory"
            ) {
                assert!(
                    !snapshot.admission_violations(true).is_empty(),
                    "continuation must recheck memory: {label}"
                );
            }
        }
    }

    #[test]
    fn cas_2d63_load_fallback_honors_registered_configuration() {
        let proc = fake_proc(48.0, "", "", 8 * 1024 * 1024);
        let mut config = crate::config::Config::default();
        config
            .set("factory.build_guard.max_load_ratio", "2")
            .unwrap();
        let relaxed = evaluate(32, None, 0, 1, 4).with_host(proc.path(), &config.factory());
        assert!(
            relaxed.violations().is_empty(),
            "{:?}",
            relaxed.violations()
        );
        config
            .set("factory.build_guard.max_load_ratio", "1")
            .unwrap();
        let normal = evaluate(32, None, 0, 1, 4).with_host(proc.path(), &config.factory());
        assert!(!normal.violations().is_empty());
        let pressed = fake_proc(64.0, "some avg10=95", "some avg10=12", 1024 * 1024);
        for (key, value) in [
            ("factory.build_guard.max_cpu_pressure_percent", "100"),
            ("factory.build_guard.max_memory_pressure_percent", "20"),
            ("factory.build_guard.min_available_memory_gib", "0"),
        ] {
            config.set(key, value).unwrap();
        }
        assert!(
            evaluate(32, None, 0, 1, 4)
                .with_host(pressed.path(), &config.factory())
                .violations()
                .is_empty()
        );
        let invalid: crate::config::Config = toml::from_str("[factory.build_guard]\nmax_load_ratio = nan\nmax_cpu_pressure_percent = inf\nmax_memory_pressure_percent = nan\nmin_available_memory_gib = 70000\n").unwrap();
        assert!(
            !evaluate(32, None, 0, 1, 4)
                .with_host(proc.path(), &invalid.factory())
                .violations()
                .is_empty(),
            "hand-edited NaN cannot disable load fallback"
        );
        assert_eq!(
            evaluate(32, None, 0, 1, 4)
                .with_host(pressed.path(), &invalid.factory())
                .violations()
                .len(),
            3,
            "invalid hand-edited thresholds use safe defaults"
        );
    }

    #[test]
    fn load_above_cpu_refuses_without_force() {
        let snapshot = evaluate(8, Some(8.01), 0, 1, 4);
        assert_eq!(snapshot.violations().len(), 1);

        assert!(snapshot.refusal_message().contains("force=true"));
    }

    #[test]
    fn projected_builders_trigger_cap_and_force_is_receipted() {
        let snapshot = evaluate(32, Some(2.0), 4, 1, 4);
        assert!(
            snapshot
                .violations()
                .iter()
                .any(|violation| violation.contains("max_concurrent_builders=4"))
        );
    }

    #[test]
    fn no_code_preassigned_spawn_at_builder_cap_needs_no_force() {
        let mut task = cas_types::Task::new("cas-no-code".into(), "Triage an issue".into());
        task.execution_note = Some("no-code".into());
        let snapshot = evaluate_for_task(32, Some(2.0), 3, 1, 3, Some(&task));

        assert!(
            snapshot.violations().is_empty(),
            "{:?}",
            snapshot.violations()
        );
        assert_eq!(snapshot.requested_builders, 0);
        assert!(
            snapshot
                .receipt_notice(false)
                .contains("expected_build=no-code")
        );
    }

    #[test]
    fn docs_only_preassigned_spawn_at_builder_cap_needs_no_force() {
        let mut task = cas_types::Task::new("cas-docs-only".into(), "Document a workflow".into());
        task.labels = vec!["docs-only".into()];
        let snapshot = evaluate_for_task(32, Some(2.0), 3, 1, 3, Some(&task));

        assert!(
            snapshot.violations().is_empty(),
            "{:?}",
            snapshot.violations()
        );
        assert_eq!(snapshot.requested_builders, 0);
        assert!(
            snapshot
                .receipt_notice(false)
                .contains("expected_build=docs-only")
        );
    }

    #[test]
    fn rust_preassigned_spawn_defers_only_the_build_at_capacity() {
        let mut task = cas_types::Task::new("cas-rust".into(), "Fix a Rust bug".into());
        task.execution_note = Some("test-first".into());
        let snapshot = evaluate_for_task(32, Some(2.0), 3, 1, 3, Some(&task));
        assert!(snapshot.violations().is_empty());
        assert_eq!(snapshot.requested_builders, 1);
        assert_eq!(snapshot.build_capacity(chrono::Utc::now()).free_slots, 0);
        assert!(snapshot.receipt_notice(false).contains("capped builds wait"));

        let busy = evaluate_for_task(32, Some(33.0), 3, 1, 3, Some(&task));
        assert!(busy.violations().iter().any(|v| v.contains("load")));
        let closed = evaluate_for_task(32, Some(2.0), 0, 1, 0, Some(&task));
        assert!(!closed.violations().is_empty());
    }

    #[test]
    fn cas_546d_macos_cpu_ticks_wrap_at_u32_max() {
        let max_tick = 0xffff_ffff;
        assert_eq!(
            cpu_busy_from_ticks(
                [max_tick - 9, max_tick - 9, max_tick - 9, max_tick],
                [30, 28, 11, 0],
            ),
            Some(79.0),
        );
        // Four full-width deltas must not overflow the accumulated total.
        assert_eq!(cpu_busy_from_ticks([0; 4], [max_tick; 4]), Some(75.0));
    }

    #[test]
    fn cas_234d_macos_gates_on_measured_cpu_busy_not_io_inflated_load() {
        // Prowl, Nov 14: load 113 on 18 cores, 1 rustc, 21% idle. Ticks are
        // [user, system, idle, nice] deltas between two samples.
        let busy = |ticks| cpu_busy_from_ticks([0; 4], ticks);
        assert_eq!(busy([40, 38, 21, 1]), Some(79.0));
        assert_eq!(busy([0; 4]), None);
        let admit = |busy: f64| {
            let mut snapshot = evaluate(18, Some(113.2), 0, 1, 4);
            snapshot.pressure.cpu_busy_percent = Some(busy);
            snapshot.violations()
        };
        assert!(admit(30.0).is_empty(), "idle CPU admits despite load 113");
        let refused = admit(97.5);
        assert!(refused.iter().any(|v| v.contains("97.5%")), "{refused:?}");
        let mut unmeasured = evaluate(18, Some(113.2), 0, 1, 4);
        unmeasured.pressure.cpu_busy_percent = None;
        assert!(!unmeasured.violations().is_empty(), "without a measurement load still gates");
        // A stale cause never stands in for the live disk reading.
        let mut snapshot = evaluate(18, Some(1.0), 0, 1, 4);
        snapshot.disk = Some(Ok(FilesystemCapacity {
            total_bytes: 926 * 1024 * 1024 * 1024,
            available_bytes: 151 * 1024 * 1024 * 1024,
            used_percent: 84,
            high_watermark_percent: 89,
            low_watermark_percent: 80,
            pressure: false,
        }));
        assert_eq!(snapshot.disk_reading(), "disk_available=151.00GiB");
    }

    /// cas-c709: prowl refused gabber and cloud spawns at the watermark without
    /// saying which volume was measured or what could be freed.
    #[test]
    fn cas_c709_disk_refusal_names_volume_watermark_and_three_largest_reclaimable_dirs() {
        let gib = 1024_u64.pow(3);
        let mut snapshot = evaluate(18, Some(1.0), 0, 1, 4);
        snapshot.disk_path = Some(PathBuf::from("/data/cas-root"));
        snapshot.disk = Some(Ok(FilesystemCapacity {
            total_bytes: 926 * gib,
            available_bytes: 80 * gib,
            used_percent: 91,
            high_watermark_percent: 89,
            low_watermark_percent: 80,
            pressure: false,
        }));
        let largest_first = (0..5)
            .map(|index| (PathBuf::from(format!("/data/reclaim-{index}")), (50 - index) * gib))
            .collect::<Vec<_>>();
        let refused = snapshot.clone().with_reclaimable(|| largest_first);
        let message = refused.refusal_message();
        assert!(message.contains("/data/cas-root") && message.contains("89%"), "{message}");
        assert_eq!(refused.reclaimable.len(), 3);
        for (index, expected) in [(0, true), (1, true), (2, true), (3, false)] {
            assert_eq!(message.contains(&format!("/data/reclaim-{index}")), expected, "{message}");
        }
        assert!(message.contains("50.00GiB"), "{message}");

        // Negative control: without a disk refusal nothing is scanned or named.
        let admitted = evaluate(18, Some(1.0), 0, 1, 4)
            .with_reclaimable(|| unreachable!("no scan when the disk is not the refusal"));
        assert!(admitted.reclaimable.is_empty());
    }

    #[test]
    fn healthy_snapshot_has_no_guard_violation() {
        let snapshot = evaluate(32, Some(1.0), 2, 1, 4);
        assert!(snapshot.violations().is_empty());
        assert_eq!(snapshot.build_capacity(chrono::Utc::now()).free_slots, 2);
    }

    #[test]
    fn disabled_override_neutralizes_live_probe_for_test_fixtures() {
        let loaded_snapshot = evaluate(1, Some(2.0), 0, 1, 4);
        assert!(
            !loaded_snapshot.violations().is_empty(),
            "the injected loaded snapshot must exercise the refusal path"
        );

        let _env =
            crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
        let snapshot = inspect(
            Path::new("/nonexistent-cas-root"),
            &FactoryConfig::default(),
            1,
        );
        assert!(snapshot.disabled);
        assert!(snapshot.violations().is_empty());
        assert!(snapshot.receipt_notice(false).contains("disabled"));
    }

    #[test]
    fn throttle_notice_records_jobs_and_nice() {
        // A factory worker's shell sets both for its own builds.
        let _env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_CARGO_BUILD_JOBS", None), ("CAS_FACTORY_NICE_WORKER", None)]);
        let config = FactoryConfig::default();
        let snapshot = evaluate(32, Some(1.0), 0, 4, 4);
        let notice = throttle_notice(&config, 4, &snapshot);
        assert!(notice.contains("CARGO_BUILD_JOBS=8"), "{notice}");
        assert!(notice.contains("nice -n 10"), "{notice}");
    }
}
