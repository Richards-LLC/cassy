# Soundwave release runner slots

`release-prebuild.yml` builds the Linux release archive on soundwave when a slot
picks up its probe within 90 seconds, and on `ubuntu-latest` otherwise. These
slots serve releases only. The Mac release runner is described in
[release-fast-publication.md](release-fast-publication.md#self-hosted-routing).

## Trust boundary

`Richards-LLC/cassy` is public, so a persistent runner must never execute a
fork's workflow. Four controls apply:

1. `linux-route` selects a slot only in the canonical, non-fork repository, for
   a push to `main` or a dispatch on `main`, `release/v*` or `release-merge/v*`.
2. The build job repeats that check on the machine, then runs
   `scripts/check-cassy-actions-runner-isolation.sh`.
3. The `cassy-public-trusted` organization runner group selects only
   `Richards-LLC/cassy`.
4. The organization's fork-PR approval policy is
   `all_external_contributors`: no fork workflow runs until a maintainer
   approves it. A fork can edit its own workflow to request these labels, so
   this is the outer boundary. Do not relax it, and treat a pull request that
   requests self-hosted labels as security-sensitive.

## Slots and isolation

Slots 1 through `HEAVY_SLOTS` (default 2, at most 8) carry the `cas-ci-32core`
label. They run as the non-login `cassy-actions` account.
`scripts/install-cassy-actions-runner.sh` renders each unit from
`ops/systemd/cassy-actions-runner-heavy.service.in`. Everything lives under
`/var/lib/cassy-actions`, never under `.cas` or the factory worktrees.

| Slot | Runner | Checkout | Cargo target | sccache | Port |
| --- | --- | --- | --- | --- | ---: |
| 1 | `soundwave-cas-ci` | `runner` | `cache/cargo-target` | `cache/sccache` | 4227 |
| N (2..`HEAVY_SLOTS`) | `soundwave-cas-ci-N` | `runner-N` | `cache/cargo-target-N` | `cache/sccache-N` | 4226+N |

The slots share one rustup home. `release-prebuild.yml` takes
`cassy-rustup.lock` there before it installs the pinned toolchain.

Each unit has no privileges or Docker access, runs at `nice=10` and best-effort
`ionice=7`, binds to the cache mount, caps Cargo at floor(32 / `HEAVY_SLOTS`)
jobs and reserves 2,048 cgroup tasks, because parallel rustc and linker trees
exhaust the distro's 512-task default. The launch wrapper starts the slot's
sccache server before the listener, outside Runner.Worker's process tracking,
then uses GitHub's `bin/runsvc.sh` so systemd termination closes the remote
session cleanly. `CARGO_CACHE_RUSTC_INFO=0` stops Cargo replaying a failed
compiler probe in later jobs.

## Shockwave cache mount and enforced periodic budgets

`/var/lib/cassy-actions/cache` must be the bind mount whose exact filesystem
root is `/home/.cassy-actions-cache`. `/home` is itself backed by the
`/mnt/shockwave` ext4 volume. Both runner units require `/home` and the cache
mount, then run `check-cache-mount.sh` before starting; the guard compares the
cache's exact `findmnt` `FSROOT` and device with Shockwave. A missing mount or a
different directory on the same device fails closed instead of silently
growing a new cache on the root filesystem. The durable host entry is:

```fstab
/home/.cassy-actions-cache /var/lib/cassy-actions/cache none bind,nofail,x-systemd.requires-mounts-for=/home 0 0
```

Each slot has a decimal 60,000,000,000-byte enforced periodic budget. This is
not a filesystem quota or an instantaneous hard ceiling: a running build can
grow past it, and the idle-time pruner restores the bound before a later job.
Cargo target data is
configured at no more than 50,000,000,000 bytes. `SCCACHE_CACHE_SIZE=8G` uses
sccache's binary suffix and therefore means 8,589,934,592 bytes; the configured
sum is 58,589,934,592 bytes. `CARGO_INCREMENTAL=0` is set in the runner units
and `release-prebuild.yml` so incremental sessions cannot regrow.

`cassy-actions-cache-prune.timer` runs daily. GitHub Runner's job-started hook
acquires a shared lock before checkout and a job-completed hook releases it;
the holder clears `RUNNER_TRACKING_ID` so per-job orphan cleanup cannot reap it.
It stays in the runner service cgroup, so stopping the unit still reaps it.
The pruner takes the same lock exclusively and nonblocking, then rechecks the
exact Shockwave mount and both service cgroups for `Runner.Worker`, not merely
`cargo` or `rustc`. This barrier prevents a job from starting across destructive
pruning and prevents pruning throughout a job that happens not to run a Rust
compiler. An active worker skips the scheduled run. Missing cgroups, unreadable
PID state, a bad mount, or a forced run while busy fail closed. When idle, the
pruner removes stale incremental sessions and `deps` files first, then whole
known-rebuildable Cargo profiles if
needed. Every deletion target is canonicalized, must remain on the cache device,
and is rejected if any path component is a symlink. The pruner accounts for the
slot's actual sccache bytes when enforcing the total; unknown over-budget target
data is retained and reported as a failure.

Every slot sets `TMPDIR=/var/tmp`. Under `PrivateTmp`, `/var/tmp` is a
per-service directory on the root disk, not the RAM-backed `/tmp`, so job temp
files (`tempfile` directories, linker scratch)
stay out of memory. Do not point `TMPDIR` under `/var/lib/cassy-actions`: that
home holds a `.cas` store, and tests that walk up from their temp directory
would find it. `job-completed.sh`, the units' job-completed hook, empties
`/var/tmp` after every job, including a cancelled or killed one, then runs the
cache-lock completion. It keeps the runner's own `dotnet-diagnostic-*`,
`clr-debug-pipe-*`, `CoreFxPipe_*` and `.dotnet` entries.

The current migration keeps runner credentials, listeners, workspaces, and
toolchains under `/var/lib/cassy-actions`; only the persistent cache is on
Shockwave. Any retained pre-cutover or staged cache copy remains rollback
evidence until an operator separately verifies a release build and authorizes
cleanup. This repository installs guards and policy but does not perform the
migration.

For an authoritative-layout rollback rehearsal, prove every
organization slot has `busy=false` and no `Runner.Worker`, then stop the slot
services. Release builds fall back to hosted Linux while they are stopped. Back up `/etc/fstab`, unmount the
cache bind, copy `/home/.cassy-actions-cache/` back into the root-backed
`/var/lib/cassy-actions/cache/` with `rsync -aHAX --numeric-ids`, and require an
empty checksum dry-run before removing the bind entry. Reload systemd and
restart the services only after ownership and byte counts match. Restore the
backed-up fstab and bind mount instead if any pre-start proof fails. This is an
operator procedure; the repository installer never performs a migration or
deletes either copy.

Audit without running the destructive pruner:

```bash
findmnt -T /mnt/shockwave
findmnt -T /home
findmnt -T /var/lib/cassy-actions/cache -o TARGET,SOURCE,FSTYPE,FSROOT,MAJ:MIN
sudo /usr/local/sbin/cassy-actions-cache-prune --check-idle
systemctl status cassy-actions-cache-prune.timer
```

## Provision and audit

Create the `cassy-public-trusted` group before registration, with selected
repository `Richards-LLC/cassy` and `allows_public_repositories=true`. Check the
approval policy before and after any change:

```bash
gh api orgs/Richards-LLC/actions/permissions/fork-pr-contributor-approval
```

To add slot 3, run from the trusted, merged checkout with a short-lived
organization registration token in `RUNNER_TOKEN`:

```bash
HEAVY_SLOTS=3 RUNNER_SLOT=3 SCCACHE_SOURCE="$(command -v sccache)" \
  sudo --preserve-env=RUNNER_TOKEN,RUNNER_SLOT,HEAVY_SLOTS,SCCACHE_SOURCE \
    scripts/install-cassy-actions-runner.sh
```

The installer validates every input before it stops or moves a listener. It
moves a directory registered under another name to `runner-N.retired-<UTC
stamp>`; delete that offline runner on GitHub afterwards. Re-run the command for
the other slots (no token needed) so every unit gets the new Cargo job cap. The
restart cancels a running job, so re-run only on an idle slot.

Audit without exposing tokens:

```bash
gh api orgs/Richards-LLC/actions/runners
systemctl show cassy-actions-runner.service cassy-actions-runner-2.service \
  -p User -p Group -p Nice -p CPUWeight -p IOWeight -p TasksCurrent -p TasksMax \
  -p ReadWritePaths
```

For maintenance, stop an idle slot with `sudo systemctl stop
cassy-actions-runner-N.service`. With every slot stopped, the route's probe times
out and the release builds on hosted Linux.
