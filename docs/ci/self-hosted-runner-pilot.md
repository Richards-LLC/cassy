# Self-hosted Fast Validation pilot

> **Current route (cas-dab7, cas-4d76).** cas-f95b deleted the pilot workflow
> and the release lanes' self-hosted routing. Canonical pushes to `main` and
> `factory/candidate/**` can use a warm `cas-ci-32core` slot for the suite
> archive. Merge queue runs can use one when `CI_RUNNER_ROUTE=local`.
> If no slot is available, the build runs hosted. Otherwise the hosted job
> waits for the slot to finish and adopts its upload. It builds the archive
> if the slot misses the 90-second pickup deadline or finishes without a
> usable upload. On a rerun only the hosted job builds the archive. It skips
> heavy-slot adoption because GitHub lists artifacts across all attempts.

The uncached archive build in self-hosted run
[32255590235](https://github.com/Richards-LLC/cassy/actions/runs/32255590235)
took 207.41 seconds. The hosted steady-state baseline in run
[32146014087](https://github.com/Richards-LLC/cassy/actions/runs/32146014087)
was 338 seconds, so the 32-core box saved 130.59 seconds (38.6%) but did
not reach the pilot's two-minute target. This is an honest partial result;
the private sccache service remains outside the workflow and is not a hidden
prerequisite for the measurement.

## Merge-queue latency follow-up

The first routing change exposed a single-listener queue rather than a slow
individual lane. GitHub may assign the archive, preflight, and doctest jobs in
any order, but one `soundwave-cas-ci` listener can execute only one at a time.

| Queue run | Total | Archive | Preflight | Doctests | Limiting observation |
| --- | ---: | ---: | ---: | ---: | --- |
| [PR #568](https://github.com/Richards-LLC/cassy/actions/runs/32399555279) | 5m32s | 1m20s, `soundwave-cas-ci` | 3m28s, hosted | 2m36s, hosted | Hosted comparison; Linux lanes ran in parallel. |
| [PR #576](https://github.com/Richards-LLC/cassy/actions/runs/32413795966) | 7m07s | 1m28s | 2m26s | 2m12s | All three `soundwave-cas-ci` jobs serialized for 6m08s. |
| [PR #577](https://github.com/Richards-LLC/cassy/actions/runs/32414486769) | 6m03s | 1m30s | 1m20s | 1m09s | Linux rollup finished in 4m57s; macOS finished at 6m02s. |
| [PR #578](https://github.com/Richards-LLC/cassy/actions/runs/32415089032) | 11m19s | 1m25s | 1m18s | 0m51s | Archive was assigned third, delaying hosted shards; macOS independently took 11m04s. |

The hosted-cache option has one demonstrated sub-six-minute run (#568), but it
depends on two hosted compiler caches staying warm and adds main-push compiler
work after the exact tree was already validated. It also does nothing for the
observed macOS variance. The selected option is a second trusted listener with
the same labels. That directly bounds the Linux serialization: two of the
three compiling jobs start together, and the third waits for at most one warm
job instead of two. macOS remains an independent floor and is reported rather
than hidden in the acceptance receipts.

### Second-listener receipts

Two consecutive two-slot queue runs prove that the original one-listener Linux
serialization was removed, but neither meets the whole-queue six-minute
target. The new slot was cold for preflight on the first run and reused its
persistent target directory for the second run. macOS remained the critical
path in both receipts.

| Receipt | Total | Archive | Preflight | Doctests | Fast Validation | macOS Check |
| --- | ---: | --- | --- | --- | ---: | ---: |
| [PR #580](https://github.com/Richards-LLC/cassy/actions/runs/32419668295) | 7m54s | 1m38s, `soundwave-cas-ci` | 3m36s, `soundwave-cas-ci-2` (cold) | 1m21s, `soundwave-cas-ci` | 4m02s | 7m37s |
| [PR #581](https://github.com/Richards-LLC/cassy/actions/runs/32420585590) | 7m39s | 3m00s, `soundwave-cas-ci-2` | 1m31s, `soundwave-cas-ci` | 1m22s, `soundwave-cas-ci` | 6m12s | 7m22s |

The two self-hosted listeners accepted archive and preflight concurrently at
21:29:50Z. Doctests started on slot 1 one second after archive completed, so
no job used a shared Cargo target lock. The remaining measured floor was the
hosted macOS job, not the trusted Linux route. In the second receipt, archive
and doctests started concurrently at 21:40:46Z; preflight started on slot 1 one
second after doctests completed. All three self-hosted jobs completed 3m15s
after run creation, while the hosted shards extended the Linux rollup to 6m12s
and macOS set the 7m39s whole-run total.

## Trust boundary

`Richards-LLC/cassy` is public. GitHub warns that persistent self-hosted runners
should almost never execute public-repository pull request workflows because a
fork can persistently compromise the machine. This runner therefore has three
layered restrictions:

1. `ci.yml` selects a Linux slot only for a canonical-repository push to
   `main` or `factory/candidate/**`, a merge-queue entry while `CI_RUNNER_ROUTE` is
   `local`, or the one Fast Validation job of a same-repository `release/v*`
   pull request into `main` (`CI_RUNNER_ROUTE` not `hosted`). Every other
   pull-request, pull-request-target, workflow-run, and comment event always
   runs hosted.
2. The `cassy-public-trusted` organization runner group selects only repository
   `Richards-LLC/cassy`; it deliberately has `restricted_to_workflows=false`.
   GitHub matches that policy against the synthetic
   `refs/heads/gh-readonly-queue/...` ref for `merge_group`, not `main`, and
   selected-workflow wildcards are rejected. A `ci.yml@refs/heads/main`
   restriction therefore makes a self-hosted queue job unclaimable.
3. The `suite-archive-heavy` job repeats the canonical repository and non-fork
   conditions in a server-evaluated job `if` before runner assignment. These
   checked-in conditions are defense in depth, not an independent boundary
   against a fork's pull-request head: that head can modify its own workflow
   definition.
4. The organization Actions fork-PR contributor approval policy is
   `approval_policy=all_external_contributors`. Every fork workflow run from a
   user who is not an organization member requires a maintainer with write
   access to approve it before it executes. This is the required compensating
   boundary for `restricted_to_workflows=false`; it must not be relaxed to a
   first-time-contributor policy.

Fork pull requests do not execute any workflow until this approval is given.
Approval is a maintainer's explicit authorization to run the PR head, including
its workflow changes; an approver must treat changes that request self-hosted
labels as security-sensitive. The CI route selects the box only when
`github.event_name` is `merge_group` and the explicit control variable is
enabled; the route job does not check out source, and the archive job repeats
the selected-mode guard. The queue route's no-checkout selector,
`merge_group`-only archive guard, canonical-repository check, non-fork check,
queue-ref check, and explicit readiness variable remain required defense in
depth; do not weaken them independently. Ephemeral/JIT runners remain future
hardening, but the operator chose the enforceable approval gate now rather than
changing runner routing or retiring the merge-queue acceleration.

### Light lane slots

Slots above `HEAVY_SLOTS` (with the default of 2, `soundwave-cas-lane-3` through
`soundwave-cas-lane-8`) are light listeners. Worker checkpoints run on GitHub-hosted
Ubuntu in `.github/workflows/lane.yml`, so these slots stay off. They carry the
`cas-lane-light` label and never `cas-ci-32core`, so merge-queue and release
jobs cannot select them. Slots 3 and 4 were registered on 2026-10-19 with a repository
registration token (`RUNNER_REGISTRATION=repo`), because the available token
lacks `admin:org`. They are therefore repository runners outside the
`cassy-public-trusted` group, with the same effective scope (this repository
only). The organization fork-PR approval policy above remains the boundary for
a fork that edits a workflow to request the label. Move them into the group
with an org registration token when one is available. Their units cap CPU at
200% and run no sccache server.

The operator approved six light lanes on 2026-11-12. To add slots 5–8 on soundwave,
run from the trusted, merged checkout as the operator whose stored `gh` login can
register repository runners:

```bash
HEAVY_SLOTS=3 ./ops/install-light-lanes-5-8.sh
```

Set `HEAVY_SLOTS` to the host's heavy slot count (default 2): the script skips
heavy slots and expects only lanes above that count.

The script requests sudo once for the whole operation. It fetches a fresh repository
registration token for each slot using the operator's `gh` identity, provisions with
`RUNNER_REGISTRATION=repo`, and enables/starts each unit through the installer. Tokens
stay in captured variables/environment, never in printed output or sudo command arguments;
tracing and `GH_DEBUG` are disabled. The light registration command expands its token only
inside the service-account child, keeping it out of sudo's command log.

The same operation deploys the updated prune helper/unit. Its idle check covers all
slots 1–8; missing/unreadable job state still fails closed. Only heavy slots have
shared Rust caches: slots 1 and 2 always, and slots 3–8 once their `cargo-target-N`
exists, each under the same per-slot budget. The script waits up to two minutes
for every light listener above `HEAVY_SLOTS`, then prints their name, online status and busy flag from
`gh api repos/Richards-LLC/cassy/actions/runners`. A missing/offline light listener makes
it fail with the observed status rows. This is operator-run provisioning; committing the
units alone does not establish that the new services are online.

## Availability and isolation

The ruleset in `docs/branch-protection/main-ruleset.json` requires only the
`Fast Validation` rollup. Ordinary PRs run hosted. Merge queue runs use
hosted runners unless `CI_RUNNER_ROUTE=local`. Pushes to `main` and
`factory/candidate/**` can use heavy slots independently of that switch.

The heavy slot count is the organization's online `cas-ci-32core` runners,
read with the `CI_RUNNER_READ_TOKEN` secret (a fine-grained token with only
organization "Self-hosted runners: read"), because `GITHUB_TOKEN` cannot list
organization runners (cas-4939). `ci.yml` declares it as an optional
`workflow_call` secret, and `candidate.yml` and `full-validation.yml` pass it.
Without the secret, or when the list is unreadable, the repository variable
`CI_HEAVY_SLOTS` sets the count, then 1. An archive build routes to the slots
while other runs' heavy jobs and slot shards hold fewer than that count. With
more than one slot each run's heavy job gets its own concurrency group, so the
route's count is the admission, and the late skip and hosted takeover cover a
race. Each other active `main`, `factory/candidate/**` or opted-in merge-queue CI run
keeps the slots its heavy job and shards hold, and at least one for its
archive. So with one slot the shards (cas-2759) use it only while no such run
is active (cas-3daae), and
then only when a free slot proves itself at the archive
build's tail: `scripts/heavy-suite-archive.sh slots` dispatches a Linux probe run
(`mac-ci-runner-probe.yml`, `linux=true`), counts the distinct slots that
start a probe job within 15 seconds of its queueing, and cancels the rest. The shard matrix then shrinks to that
many shards (at most two), each on a `cas-ci-32core` slot; with no free slot the
six hosted shards run as before. Only canonical `main` and `factory/candidate/**` pushes,
and merge-queue entries while `CI_RUNNER_ROUTE=local`, probe.

Archive builds come first on the slots (cas-3daae). On 2026-12-11 nine `main`
archive jobs waited 42 to 214 seconds behind suite shards and lost the slot at
15 seconds. Seven built hosted in a median 856 seconds against 238 adopted, and
two were cancelled at 30 minutes. Two slot shards save about half a minute over
six hosted ones (median 349 seconds against 377) and one slot shard is slower
(502), so with another run active the shards stay hosted. The hosted archive job allows 45 minutes
when it waits for the heavy slot and 32 minutes when it builds directly.

A same-repository `release/v*` PR into `main` runs no other job: the classifier
and the pipeline behind it are skipped, so the rollup is its only job. It runs
`scripts/check-release-pr-admission.sh` on a heavy slot so it never waits behind
GitHub Free's 20 hosted jobs, and a PR that changes anything but release files
fails there. `CI_RUNNER_ROUTE=hosted` runs that one job hosted instead; set it
before stopping the listeners.

On the first attempt the slot skips pickups after the 90-second deadline.
The build step has eight minutes and the whole job eleven, so a finished archive
has time to be packaged and uploaded. The hosted job allows thirteen
minutes for the adoption step, enough for the 90-second pickup, the slot's eleven
minutes and a ten-second poll, and retries transient API errors. A fallback
build then has the same 32 minutes as direct hosted builds and reruns.

`scripts/heavy-suite-archive.sh` adopts only when one heavy job in this
attempt succeeded, its single upload step succeeded and the full archive
is unexpired. A missing or ambiguous producer leaves the build to the hosted
job. Only the hosted job can overwrite an upload. Full archives use
`fast-validation-suite-archive`. Selected merge queue runs upload
`fast-validation-suite-archive-selected` and their shards skip exact-tree
receipt reuse. Shards download the name exported by the build.

On `main`, release prebuilds watch `Cargo.lock`, `Cargo.toml`,
`.cargo/config.toml`, `rust-toolchain.toml`, `cas-cli/Cargo.toml`,
`scripts/release-cache-key.py`, `scripts/bootstrap-zig.sh` and
`.github/workflows/release-prebuild.yml`. The filter applies only to pushes.

Heavy listeners (slots 1 through `HEAVY_SLOTS`, default 2) run as the non-login
`cassy-actions` system account under `cassy-actions-runner.service` and
`cassy-actions-runner-N.service`. `scripts/install-cassy-actions-runner.sh` renders
every heavy unit from `ops/systemd/cassy-actions-runner-heavy.service.in`. Their
checkouts, Cargo target directories, Rust toolchain, and sccache live under
`/var/lib/cassy-actions`, never under `.cas` or the factory worktrees. The
listeners share the read-only toolchain but not mutable build state. Every
self-hosted workflow calls `scripts/setup-cassy-actions-rust.sh`: it takes a
shared `flock` around the exceptional `rustup toolchain install` and otherwise
only verifies the pre-provisioned stable toolchain, without changing the shared
rustup default. Release verification, Linux fallback builds, and Linux release
prebuilds use this same helper; hosted jobs retain their isolated Rust installer.
It checks the host rust-std registry entry, standard library files, and runnable
rustc/cargo before exporting the stable toolchain. An incomplete installation
fails with an explicit diagnostic: stop jobs and repair stable only when all
runner slots are idle. The helper never updates or repairs an existing shared
toolchain while another slot may be compiling against it.

This keeps concurrent lanes safe when stable changes upstream or the runner
image needs an initial install:

| Slot | Runner | Checkout | Cargo target | sccache | Port |
| --- | --- | --- | --- | --- | ---: |
| 1 | `soundwave-cas-ci` | `runner` | `cache/cargo-target` | `cache/sccache` | 4227 |
| 2 | `soundwave-cas-ci-2` | `runner-2` | `cache/cargo-target-2` | `cache/sccache-2` | 4228 |
| N (2..`HEAVY_SLOTS`) | `soundwave-cas-ci-N` | `runner-N` | `cache/cargo-target-N` | `cache/sccache-N` | 4226+N |

Every heavy unit has no privileges or Docker access and applies
systemd filesystem/device/kernel hardening, uses `nice=10` and best-effort
`ionice=7`, binds to the cache mount, caps Cargo at floor(32 / `HEAVY_SLOTS`)
jobs (10 with three heavy slots), and reserves 2,048 cgroup task slots. The
task reservation prevents sccache plus parallel rustc/linker process trees from
exhausting the distro's 512-task service default and returning `EAGAIN` while
spawning a compiler. Each slot's dedicated sccache port keeps it away from the
operator's default-port cache and from every other listener's server;
`scripts/check-cassy-actions-runner-isolation.sh` accepts only these tuples.

To add heavy slot 3, run as root from the trusted, merged checkout with an
organization registration token:

```bash
HEAVY_SLOTS=3 RUNNER_SLOT=3 SCCACHE_SOURCE="$(command -v sccache)" \
  sudo --preserve-env=RUNNER_TOKEN,RUNNER_SLOT,HEAVY_SLOTS,SCCACHE_SOURCE \
    scripts/install-cassy-actions-runner.sh
```

A slot directory registered under another name (light `soundwave-cas-lane-3`) is
stopped and moved to `runner-3.retired-<UTC stamp>`; delete that offline runner on
GitHub afterwards. Conversion requires `HEAVY_SLOTS` to be set explicitly, and
turning a heavy slot back into a light one also requires `ALLOW_HEAVY_DOWNGRADE=1`.
`HEAVY_SLOTS` is 2 through 8: slot 2 has no light unit. Every input and file is
validated before an existing listener is stopped or moved. Re-run
the same command for slots 1 and 2 (no token needed: an already-registered slot
is only re-rendered and restarted) so all heavy units share the new Cargo job cap.
The restart cancels a running job, so re-run only on an idle slot. The systemd launch wrapper starts sccache before the
GitHub listener, outside Runner.Worker's per-step process tracking; starting it
inside one workflow step causes the runner to reap it before Cargo's next step.
The launch wrapper then uses GitHub's `bin/runsvc.sh`, which translates systemd
termination into the listener signal that closes the remote session cleanly.
`SCCACHE_IDLE_TIMEOUT=0` is committed in the unit: the server must not
self-terminate after ten minutes of queue inactivity. The incident-only debug
drop-in is not a provisioned dependency; inspect the journal or reproduce with
the committed unit instead. The unit also sets `CARGO_CACHE_RUSTC_INFO=0`.
Cargo's otherwise persistent `CARGO_TARGET_DIR/.rustc_info.json` had retained
a failed `sccache rustc -vV` response and replayed it in later jobs without a
new request reaching the healthy server. Disabling only that version-probe
cache retains the shared target artifacts while making each job re-check the
live compiler/cache path.

### Shockwave cache mount and enforced periodic budgets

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
and CI workflows so incremental sessions cannot regrow.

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

Slots 1 and 2 set `TMPDIR=/var/tmp`. Under `PrivateTmp`, `/var/tmp` is a
per-service directory on the root disk, not the RAM-backed `/tmp`, so job temp
files (nextest archive extractions, `tempfile` directories, linker scratch)
stay out of memory. Do not point `TMPDIR` under `/var/lib/cassy-actions`: that
home holds a `.cas` store, and tests that walk up from their temp directory
would find it. `job-completed.sh`, the units' job-completed hook, empties
`/var/tmp` after every job, including a cancelled or killed one, then runs the
cache-lock completion. It keeps the runner's own `dotnet-diagnostic-*`,
`clr-debug-pipe-*`, `CoreFxPipe_*` and `.dotnet` entries.

The current migration keeps runner credentials, listeners, workspaces, and
toolchains under `/var/lib/cassy-actions`; only the persistent cache is on
Shockwave. Any retained pre-cutover or staged cache copy remains rollback
evidence until an operator separately verifies post-cutover CI and authorizes
cleanup. This repository installs guards and policy but does not perform the
migration.

For an authoritative-layout rollback rehearsal, keep all self-hosted routes
disabled, prove both organization runners have `busy=false` and no
`Runner.Worker`, then stop both services. Back up `/etc/fstab`, unmount the
cache bind, copy `/home/.cassy-actions-cache/` back into the root-backed
`/var/lib/cassy-actions/cache/` with `rsync -aHAX --numeric-ids`, and require an
empty checksum dry-run before removing the bind entry. Reload systemd and
restart both services only after ownership and byte counts match. Restore the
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

Create `cassy-public-trusted` before registration with selected repository
`Richards-LLC/cassy`, `allows_public_repositories=true`, and
`restricted_to_workflows=false`. This is intentional: GitHub cannot match a
selected workflow pinned to `main` against merge-queue refs and rejects a
queue-ref wildcard. The checked-in CI route is additional defense in depth.
The required compensating boundary is the organization-wide
`approval_policy=all_external_contributors` fork-PR approval control; the
checked-in route is defense in depth. Record the live setting before and after
any change:

```bash
gh api orgs/Richards-LLC/actions/permissions/fork-pr-contributor-approval
gh api repos/Richards-LLC/cassy/actions/permissions/fork-pr-contributor-approval
```

After updating an existing group, read it back before enabling the route:

```bash
gh api --method PATCH orgs/Richards-LLC/actions/runner-groups/GROUP_ID \\
  -f restricted_to_workflows=false
gh api orgs/Richards-LLC/actions/runner-groups/GROUP_ID \\
  --jq '{restricted_to_workflows, selected_workflows}'
```

Generate a short-lived organization registration token for each registration,
then run from a trusted checkout. `RUNNER_SLOT` defaults to `1`; provisioning
slot 2 is explicit so rerunning the installer cannot silently change the
existing listener:

```bash
RUNNER_TOKEN=... RUNNER_SLOT=2 SCCACHE_SOURCE="$(command -v sccache)" \
  sudo --preserve-env=RUNNER_TOKEN,RUNNER_SLOT,SCCACHE_SOURCE \
    scripts/install-cassy-actions-runner.sh
```

Verify both runner names report `online` before enabling the route:

```bash
gh api orgs/Richards-LLC/actions/runners
```

Enable required merge-queue archive routing only after that online check:

```bash
gh variable set CI_RUNNER_ROUTE --repo Richards-LLC/cassy --body local
```

Without `CI_RUNNER_READ_TOKEN`, set the fallback slot count to the number of
online heavy listeners, and back to 1 when a listener stops for long:

```bash
gh variable set CI_HEAVY_SLOTS --repo Richards-LLC/cassy --body 2
```

The published Linux release binary never builds on these slots: merge-queue
jobs share their toolchain, registry, target and compiler caches, so the
release build stays hosted.

Before planned maintenance or an offline-fallback drill, disable required
merge-queue routing first, then stop the listener:

```bash
gh variable set CI_RUNNER_ROUTE --repo Richards-LLC/cassy --body hosted
sudo systemctl stop cassy-actions-runner.service
sudo systemctl stop cassy-actions-runner-2.service
```

Audit without exposing tokens:

```bash
gh api orgs/Richards-LLC/actions/runner-groups
gh api orgs/Richards-LLC/actions/runner-groups/GROUP_ID/repositories
gh api orgs/Richards-LLC/actions/runner-groups/GROUP_ID/runners
systemctl show cassy-actions-runner.service cassy-actions-runner-2.service \
  -p User -p Group -p Nice -p CPUWeight -p IOWeight -p TasksCurrent -p TasksMax \
  -p ReadWritePaths
```

To demonstrate hosted fallback, stop the service and run a Rust change through
the factory landing candidate (`factory/candidate/<worker>/<sha>`). Record that
Fast Validation finishes with the hosted archive build. Restart the service
only after capturing the receipt.

## Mac CI slots (prowl)

GitHub Free runs at most 20 hosted jobs at once across the organization, and
one merge-queue run takes about 15 of them. cas-e870 adds four runner slots on
prowl, the operator's Apple Silicon Mac (18 cores, 48 GB). They carry the
`cas-mac-runner` label. CI no longer routes to them (cas-9a68): the Commander
journeys run on hosted runners, and the Rust suite stays on Linux.

| Slot | Runner | LaunchDaemon | Work directory | sccache port |
| --- | --- | --- | --- | ---: |
| 1–4 | `prowl-cas-mac-ci-N` | `dev.cassy.mac-ci-runner-N` | `/opt/cassy-ci/home/work-N` | 4300+N |

**Headroom.** prowl also runs its own Cassy supervisor and workers. Sampled
every 30 seconds for 35 minutes while they worked (4:34–5:08 PM ET,
2026-11-30): load 2.4 / 4.6 / 7.0 (min / median / max) on 18 cores, CPU idle
58 / 82 / 88%, 85% of memory free throughout, no swap. Four slots keep the
worst case under the core count. Every slot runs as a LaunchDaemon with
`ProcessType=Background`, `Nice=10` and `LowPriorityIO`, so prowl's agents get
the CPU first.

**Isolation.** Jobs run as the hidden service account `_cassyci` (uid and gid
480, its own group, outside `staff`, no login shell or password). The login
home is mode 750 for `staff`, so jobs cannot reach agent state, harness logins,
ssh keys or the keychain. The installer proves this by listing each private
path as `_cassyci` and failing if one is readable. `/opt/cassy-ci/bin` and
`/opt/cassy-ci/node` are root-owned. Node is pinned to the hosted Ubuntu
image's version, `bin/ldd` answers hosted Chromium probes with `otool -L`, and
`/Applications/Xcode_26.3.app` links to the installed Xcode 26.3, so the hosted
image's `DEVELOPER_DIR` works unchanged.

**Trust.** The slots are repository runners. As on soundwave, the organization
fork-PR approval policy is the outer boundary. Inside it, ci.yml routes
pull requests to `ubuntu-latest` before any runner is chosen. Each slot also
runs `/opt/cassy-ci/bin/job-started.sh` before every job. It accepts only
`push`, `merge_group`, `schedule` and `workflow_dispatch` from
`Richards-LLC/cassy` and fails any other job before checkout.

**Routing (retired).** `ci-diff` used to dispatch a probe and send the
journeys shards to the slots (cas-e870). Across 230 completed journey shard jobs
(2026-12-01 to 2026-12-11, `gh api .../actions/runs/<id>/jobs`) the slots failed
57 (24.8%; 40 of 113 main-push runs) on different tests each time, 21–28% on
each of the four slots, against 0 of 14 hosted. Hosted shards also ran faster
(median 5.2 min, slots 8.0 min). Nothing in ci.yml selects `cas-mac-runner`
now. The release runner's route (`release-prebuild.yml`, `cas-mac-release`)
is separate.

Background priority costs speed. On prowl a single-thread loop takes 1.4 s at
`nice 10` and 2.8–3.6 s under `taskpolicy -b`. The slots keep it, because
prowl's agents come first.

### Install

Fetch a registration token on soundwave, where `gh` is logged in. Then run the
installer once on prowl with sudo, which is the only password prompt. The token
travels in a 0600 file that the installer deletes after reading. It never
appears in output or in sudo's command log. Re-running the installer skips
steps that already finished. `--dry-run` needs no sudo: it prints every
privileged command and lints the generated plists under a temporary directory.

```bash
gh api -X POST repos/Richards-LLC/cassy/actions/runners/registration-token --jq .token |
  ssh prowl 'umask 077; cat > ~/.cassy-ci-token' &&
  ssh -t prowl 'sudo /bin/bash ~/cas-scratch/cas-e870/install-mac-ci-runners.sh --token-file ~/.cassy-ci-token --slots 4'
gh api repos/Richards-LLC/cassy/actions/runners --jq '.runners[] | [.name, .status] | @tsv'
```

### Maintenance

Nothing routes to the slots, and ci.yml no longer reads `CASSY_MAC_RUNNERS`.
Stop the daemons whenever no job is running on a `cas-mac-runner` slot.

```bash
ssh -t prowl 'for n in 1 2 3 4; do sudo launchctl bootout system/dev.cassy.mac-ci-runner-$n; done'
```

Logs are in `/opt/cassy-ci/home/logs/runner-N.log` on prowl.
