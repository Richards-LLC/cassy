# Fast release publication

How a version change becomes a published, installed release with no agent in
between, and why the pieces are shaped the way they are.

Tracked by GH #449 (fast release publication), GH #603 (the prebuild race),
cas-3b7c0, cas-28eb and cas-f95b (the release path rebuilt around the merge
queue).

## The measured problem

Until cas-f95b a release took 3 to 5 hours from code-done to installed
(3.53.0: 289 minutes). It passed an epic PR, then a local 13-stage train, a
41-row local gate, a separate release PR with its own merge-queue cycle, a
local tag push and an agent-driven host update. The release binary was built
up to four times and three agent hand-offs sat on the green path. The design
target is 30 minutes from the epic PR opening to `main` and 20 minutes from
`main` to installed.

Three facts decide the design:

1. The merge queue already proves the exact tree that lands on `main`. Any
   later check of that tree re-checks it.
2. macOS ARM64 is the slowest build (609-1,108 s measured with LTO off, 30.7
   min cold). It has to overlap other work, not follow it, and runs warm on
   the self-hosted Mac when that runner is online.
3. Every hand-off to an agent cost minutes to tens of minutes.

So the version bump rides in the release PR, the Linux build runs once on the
PR tip while its checks run, and landing on `main` publishes.

## The architecture

```text
scripts/release.sh on the epic branch
  bump crates + Cargo.lock, CHANGELOG [Unreleased] -> [x.y.z], draft,
  commit, push, open the PR, enable auto-merge, watch (re-bump on a race)
        |
        v
release PR branch (pushed by release.sh)
  ci.yml                 the PR's required checks
  release-prebuild.yml   dispatched by release.sh with platform=linux on the tip
                         build        Linux x86_64 release-fast   (hosted;
                                      ISA audit, records the executable's SHA-256)
        |  the merge commit has the tip's tree and lands as main
        v
push to main touching cas-cli/Cargo.toml
        |  release-prebuild.yml's push run seeds caches; when the push moves the
        |  cas-cli version it compiles and uploads the macOS archive instead
        |  (macos-route probes the Mac release runner, build-macos runs there,
        |  else hosted)
        v
release.yml
  detect        version changed against the previous main? tag absent?
  lookup        each platform's archive, by commit or tree id (waits <= 30 min):
                Linux from the dispatched run, macOS from the push run above
  build         calls release-prebuild.yml for each platform with nothing to adopt
  audit-linux   audited-digest check + operator launch smoke on the packaged archive
  audit-macos   codesign verify + operator launch smoke on the packaged archive
  release       annotated tag, GitHub release, install-path proof dispatch
        |
        v
host timer (scripts/install-on-publish.sh, every 60 s)
  cas update --yes --version x.y.z, then the release timer in the notes
```

### Why the version rides in the epic PR

The branch ruleset requires the merge queue, so a version bump cannot reach
`main` on its own without a second PR and a second queue cycle. Committing it
to the epic branch before the PR opens lands it with the code, in the same
queue run, and that run then builds the tree that ships. The cost is that a
merge must be declared a release when its PR opens; every factory epic already
is one.

Two epics racing for the same version: `scripts/release.sh` watches its PR.
When `main` moves to a new version (or the PR conflicts), it merges `main`,
resolves the release files itself (version lines, `Cargo.lock`, CHANGELOG and
a same-path draft), takes the next version, pushes and re-enables auto-merge.
A conflict in any other file stops it with exit 4, and an ejected PR stops it
with exit 3: those need a repair, not a re-bump.

### Why the Linux build runs on the PR tip

The release PR's tip commit and the merge commit that lands it have the same
tree, so a build of the tip is a build of the published bytes. `release.sh`
dispatches `release-prebuild.yml` with `platform=linux` on the pushed tip, once
per tip, and the build overlaps the PR's checks instead of following the merge.
It is not a required check: a failed build never blocks a merge, and the
release workflow then builds the same bytes itself.

A tip that `main` moves past before the merge lands a different tree: the merge
commit is the tip merged into the newer main (v4.85.0, v4.88.0). Re-cutting on
the newer main would wait for its Fast Validation, which outlasts the Linux
build, so just before a direct merge `release.sh` builds the merge's own tree
instead. It commits the tree `git merge-tree` computes for the newer main and
the tip (the tree GitHub then merges to), pushes it as
`release-merge/v<version>` and dispatches the Linux prebuild on it; the commit
depends only on those two parents, so a rerun finds its dispatch. The release
run adopts that build by tree, and deletes the branch after publishing. Main
not moving, the common path, adds nothing: one fetch, no dispatch. A main that
moves again after the last check still falls back to the build after the merge.

Until cas-6682 the builds ran on `merge_group` entries, but the live ruleset
has no merge-queue rule, so no Linux prebuild existed at publish and every
release rebuilt Linux after the merge, about 20 minutes. The `merge_group`
trigger and its `pending-release` gate are gone. `scripts/detect-pending-release.sh`
still gates `release.yml`: a tree is a release when every release crate agrees,
the changelog has the heading and no `v<version>` tag exists; a changed
version that cannot publish (reused or lowered) fails the workflow loudly.

### Why macOS runner capacity cannot eject a green queue entry

Was: `macOS Check` was required on each queue tree. PR #1475 lost three queue
attempts when GitHub never acquired a hosted macos-26 runner (zero steps), with
"The job was not acquired by Runner of type hosted even after multiple attempts".
Now: the November 4 operator decision removes that stage; `Fast Validation`
is the sole required context and CI skips `macOS Check` on `merge_group`.
Main cache maintenance, protected-PR notices, tag, scheduled and dispatched
macOS checks keep their existing non-queue routes.

`Release Prebuild/build-macos` compiles the shipped macOS artifact in the
release workflow's fallback call. It also experienced non-acquisition in runs
41855101589 and 41860322470, but it is neither required by the ruleset nor a
dependency of `Fast Validation`. Its failure can delay publication; it cannot
eject an otherwise green queue entry. The publication audits remain required
before either platform is published.

### Why adoption is fail-safe and publication is fail-closed

`scripts/find-release-prebuild.sh` matches a Release Prebuild run whose head
commit is the commit being published or has exactly its tree. Linux and macOS
look up their archives independently. A completed successful run is eligible;
for a single platform, a running workflow is also eligible once the Jobs API
proves one unambiguous platform job successfully reached its artifact upload.
The requested archive must be present and unexpired. The sibling build and
later cache housekeeping do not delay that platform's adoption. The default
`all` lookup still requires a successful completed run with both archives.

The queue may land before its non-required builds finish, so the release
workflow waits up to 30 minutes for a matching run in progress. Degraded
inputs (no usable run, failed upload, expired artifacts or an API outage)
report `found=false` with a warning, and only that platform falls back to
`release-prebuild.yml`. The prebuild is an accelerator; it can never be the
reason a release cannot ship.

The dependency-cache key retains the runner image (`ImageOS` and
`ImageVersion`), along with the target, toolchain and build configuration. A
runner-image change deliberately misses the cache rather than restoring
incompatible dependencies; cache identity never authorizes archive adoption.

Publication is the opposite. The `release` job runs only when both audit jobs
passed on the archives about to be uploaded, each from exactly one supply path.
`scripts/release-publish.sh` refuses an existing release object, refuses a tag
that peels to another commit, and requires both platform archives.

### Why the audits run on the packaged assets

The ISA audit (3.47.0 shipped AVX-512 instructions) and the operator launch
smoke (3.51.0 could not be launched) earn their place only on the bytes that
ship. The Linux prebuild ISA-audits the packaged executable once and uploads its
SHA-256 beside the archive. `audit-linux` checks the downloaded archive's
executable against that digest (`sha256sum --check --strict`) and runs the
launch smoke on `ubuntu-latest`, so a digest mismatch blocks publication
without a second audit. macOS runs on `macos-26`, where `codesign --verify`
checks the signature of the exact executable being published before its launch
smoke. macOS is compile-checked and launch-tested; the suite runs on Linux.

The Linux release build runs on a soundwave slot when one picks up the probe
within 90 seconds, and on hosted Linux otherwise
([soundwave release runner slots](self-hosted-runner-pilot.md)).

### Why install on publish is a timer

A webhook cannot reach the supervisor host, and a watcher inside the `cas`
daemon would be Rust that only a release could ship, stop with the daemon, and
replace the binary it runs. A systemd user timer survives reboots, costs one
authenticated API call a minute, and its journal is the install log. Set it up
once per host:

```bash
scripts/install-on-publish.sh --install
journalctl --user -u cassy-install-on-publish
```

## One timer

`release.yml` ends the release notes with the PR number, its opening time and
the publish time. The first host to install completes the line with the
install time: **PR opened to installed**, the one latency figure per release.
It replaces the tag-to-published latency receipt, the stage budgets and the
request/cut metrics, which measured narrower spans.

## Self-hosted routing

Hosted macOS compiles every dependency cold (Build step 30.7 min on
run 43486486286), so trusted macOS prebuilds run on the operator's Apple
Silicon Mac (cas-195e). Its runner keeps a persistent `CARGO_TARGET_DIR`, so a
release recompiles only what changed. The Linux route is described in
[soundwave release runner slots](self-hosted-runner-pilot.md). Everything else,
including the publishing job (the only one holding a `contents: write` token),
stays hosted.

- Trusted means a direct push to `main` or a dispatch on `main`.
  `macos-route` decides this before assignment, and the build job checks it
  again on the machine.
- GitHub never reassigns a job queued on an offline self-hosted runner. So
  `macos-route` dispatches a no-op probe run (`platform=mac-runner-probe`) and
  routes to the Mac only if its runner starts the probe within 90 s. If the
  Mac is offline or busy, or the API fails, the probe is cancelled and the
  build runs on `macos-26`. The fallback build that `release.yml` calls always
  runs hosted.
- The runner is a launchd user agent with labels `self-hosted`, `macOS`,
  `ARM64` and `cas-mac-release`. It runs one job at a time, under a private
  `HOME`, with its own rustup, cargo registry and target under
  `~/.cassy-mac-release`. It never runs as root.

```bash
scripts/install-mac-release-runner.sh              # install or repair
scripts/install-mac-release-runner.sh --uninstall  # deregister and remove
launchctl kickstart -k gui/$(id -u)/dev.cassy.mac-release-runner  # restart
```

Delete `~/.cassy-mac-release/cargo-target` to reset the incremental state.

## Dry runs and recovery

```bash
gh workflow run release-prebuild.yml --ref <branch>   # build that tree
gh workflow run release.yml --ref <branch>            # dry_run=true by default
```

The dry run adopts the dispatched build, runs both audits, publishes a
`dryrun-v<version>-<run>` prerelease with the assets, and deletes it. GitHub's
latest-release endpoint, which `cas update` and the installer read, never
returns a prerelease.

If the release workflow fails after the version lands on `main`, fix the cause
on `main` and run `gh workflow run release.yml -f dry_run=false`. It never
replaces an existing release; see
[Recovering a failed or partial release](../RELEASE_SLACK_RUBRIC.md#recovering-a-failed-or-partial-release).

After publication, `scripts/release-published-receipt.sh vX.Y.Z` derives the
announcement digests from the published bytes, and the advisory
[Install path proof](install-path-proof.md) checks a clean install on macOS ARM
and Linux.
