# Factory Cargo target-cache capacity

Cassy keeps each factory worktree's Cargo `target/` directory isolated. It does
not set a shared `CARGO_TARGET_DIR`: concurrent branches can build different
features, build scripts, generated sources, and dependency graphs, so sharing
that mutable output tree is not treated as safe without a separate correctness
proof.

Factory startup checks filesystem capacity before spawning workers. At the
configured high watermark it blocks new worker builds and tells the operator to
start supervisor-only (`--workers 0`) for inspection. The same status is exposed
by `cas factory gc report` (`factory action=gc_report`) as a bounded readable
summary. Use `cas factory gc report --full` (MCP `full=true`) for the complete
inventory and stable `TARGET_CACHE_STATUS_JSON=...` record, or `--json` (MCP
`json=true`) for one document with typed `machine_status` records.

A live worker's `target/debug` is limited to 50 GiB between builds. When a
`cas factory worker-check` run ends past that, it clears incremental state and
test executables; if the folder is still past the limit it clears `debug`, and
the next run starts from the shared baseline when one is published, otherwise
from a cold build. A folder whose Cargo is still running is left for the next
run. A process that a finished test left behind does not stop the clear; the
space of a file it still has open is freed when it exits.

The defaults are:

```toml
[factory]
target_cache_high_watermark_percent = 85
target_cache_low_watermark_percent = 75
target_cache_min_idle_secs = 7200
target_cache_retention_count = 1
```

Review cleanup tiers with `cas factory gc cleanup --help` before running
cleanup. Use `factory action=gc_cleanup force=true dry_run=true` to preview
Cargo cache deletion. The cache preview names every exact cache path, logical
bytes, classification, reason, and selected reclaim total. Cargo cache deletion
requires both `force=true` and the explicit `dry_run=false`; omitting `dry_run`
keeps this cache tier in preview. Baseline stale metadata cleanup still runs,
including dead process-group records, stale agents and old skill markers;
`dry_run=true` does not make the whole operation read-only.

Cleanup is oldest-first and stops selecting caches once their projected bytes
would reach the low watermark. With `factory.scratch_root` set, it probes the
same scratch filesystem as build admission and includes the configured builder
cap's 10 GiB per lane reserve when deciding pressure. The report names that
filesystem and reserve. Each device has its own selection and retention budget. It excludes registered live worktrees, any
worktree observed in the OS process table (cwd, command line, or open target
file), recent writes, and the configured newest-cache retention count. It
rechecks liveness, recency, and containment immediately before each mutation.

Watermarks are per project, but the disk is shared. When a project's own cleanup
leaves its build admission refused, Cassy also reclaims retired slots of the other
registered projects on that filesystem, using the lower of the two projects'
watermarks. Each owner's idle window, locks, process and task checks still apply,
and its review scratch is left alone.
If the disk still refuses, G-135 names the largest kept caches with their size,
reason, owning project and path.

On macOS, `cas factory gc deep-reclaim --target <absolute-path>` reclaims a named
target. Run it in a terminal, in the project that owns the target. Repeat
`--target` to reclaim several after one confirmation. Automatic cleanup keeps every
slot while macOS denies access to any open file of a process you own, because that
file could be in a slot. Use this command then.

Eligible paths are exact, non-symlink `target/` children of the repository root
or a known factory worktree, plus the configured project's exact
`<scratch_root>/<project-key>/targets/<worker>` paths. Scratch cleanup holds
lane, Cargo and durable lifetime locks, validates the owner generation/inodes,
and quarantines beside the target on the same filesystem. The warmest configured
N eligible scratch targets remain retained. Missing-checkout scratch targets and
unmanaged scratch directories are review-only. Known roots include the default and configured
worktree base directories, durable worktree-store paths, and registered worker
clone paths, so external scratch layouts are covered without scanning arbitrary
host directories. Cassy never traverses symlinks and never deletes source, `.git`,
or Cassy databases. Before recursive removal it atomically renames the cache to a
sibling `.cas-target-gc-*` quarantine; an interrupted removal is reported and
safely resumed by a later GC pass.

Unknown-owner caches remain review-only during ordinary GC. After manual review,
name one exact absolute inventory path with
`factory action=gc_cleanup reclaim_unknown_target=/absolute/checkout/target force=true dry_run=false`.
Supported unknown caches are a missing-gitdir checkout's `target/` and the exact
retired `.cas/merge-sweeps/assembly-target`; a parent or pattern never authorizes
reclaim. Omitting either destructive flag previews and prints the refusal reason.
Pass `full=true` for complete refusal reasons and machine-status lines; the
default response bounds its inventory samples. `json=true` returns the same
complete data in `machine_status` and `full_report`.

The same exact-path option also accepts a known retired worker target, including
its configured scratch target. Its historical `reclaim_unknown_target` name is
retained for compatibility. Every supported exact target receives its own
eight-second scan budget; unrelated caches, previews and pending review output
are not inventoried. Legacy assembly and missing-gitdir targets are derived and
validated directly, including missing-gitdir targets under the worker directory;
their ownership remains unknown. Unsupported paths have no inventory and never
fall back to a global scan.
An incomplete global report therefore cannot prevent inspecting that one path.
Explicit consent may release its warm-cache reservation only with positive
terminal-task and dead-owner evidence, a durable generation marker, a fresh
inode-bound inspection, and the existing native/build/Cargo/lifetime guards.
An indeterminate or incomplete named scan, a changed inode, recent writes or
overlapping durable evidence refuses reclamation. Named destructive revalidation
also has an eight-second scan budget; it never widens into general GC.
Embedded logs, receipts and other non-Cargo top-level entries also retain the
target; preserve them through the existing target-retirement protocol first.

This named operation invokes only the existing target-cache admission and
quarantine pipeline. It deletes no checkout source or artifact evidence, reaps
no process, and cannot combine artifact deletion or prompt expiry. Explicit
consent never changes an unknown cache's ownership. Native process and handle
checks must establish idle; opaque evidence refuses. A positive configured quiet
window, same-user files, unchanged identities, and held build/Cargo/lifetime
locks remain mandatory. Recent writes, symlinks, live users, managed scratch
owners, or overlapping evidence roots preserve the cache with a reason.
