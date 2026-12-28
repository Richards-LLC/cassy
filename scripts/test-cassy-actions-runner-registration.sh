#!/usr/bin/env bash
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/cassy-actions-runner-registration.sh
source "$script_dir/cassy-actions-runner-registration.sh"

assert_group_args() {
    local registration="$1"
    shift
    local -a expected=("$@") actual=()
    set_runner_group_args "$registration" cassy-public-trusted actual
    if (( ${#actual[@]} != ${#expected[@]} )); then
        printf 'FAIL %s registration expected %d runner-group args, got %d\n' \
            "$registration" "${#expected[@]}" "${#actual[@]}" >&2
        exit 1
    fi
    for index in "${!expected[@]}"; do
        if [[ "${actual[index]}" != "${expected[index]}" ]]; then
            printf 'FAIL %s registration runner-group arg %d: expected %q, got %q\n' \
                "$registration" "$index" "${expected[index]}" "${actual[index]}" >&2
            exit 1
        fi
    done
}

assert_group_args org --runnergroup cassy-public-trusted
assert_group_args repo
printf 'PASS repository runner registration omits the organization-only runner group\n'

fixture="$(mktemp -d "${TMPDIR:-/tmp}/test-cassy-actions-runner-registration.XXXXXX")"
trap 'rm -rf "$fixture"' EXIT
cat >"$fixture/id" <<'EOF'
#!/usr/bin/env bash
: >"$TEST_ID_CALLED"
printf '1234\n'
EOF
chmod +x "$fixture/id"
for slot in {1..8} 0 9 -1 invalid; do
    rm -f "$fixture/id-called"
    # Stop at the root check, before provisioning can touch the host.
    if PATH="$fixture:$PATH" TEST_ID_CALLED="$fixture/id-called" RUNNER_SLOT="$slot" \
        bash "$script_dir/install-cassy-actions-runner.sh" >"$fixture/output" 2>&1; then
        printf 'FAIL slot %s unexpectedly reached provisioning\n' "$slot" >&2
        exit 1
    fi
    case "$slot" in
        [1-8])
            test -f "$fixture/id-called" || { printf 'FAIL slot %s rejected before privilege check\n' "$slot" >&2; exit 1; } ;;
        *) test ! -f "$fixture/id-called" ;;
    esac
done
printf 'PASS installer validates slots 1-8 before privilege or host changes\n'

# Exercise the operator entry through fake privilege/network/host boundaries.
mkdir -p "$fixture/repo/ops" "$fixture/repo/scripts"
cp "$script_dir/../ops/install-light-lanes-5-8.sh" "$fixture/repo/ops/"
cat >"$fixture/id" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "${TEST_PRIVILEGED:-1234}"
STUB
cat >"$fixture/sudo" <<'STUB'
#!/usr/bin/env bash
printf 'sudo\n' >>"$TEST_ROOT/sudo-calls"
[[ "$1" == -- ]] && shift
TEST_PRIVILEGED=0 SUDO_USER=fixture exec "$@"
STUB
cat >"$fixture/runuser" <<'STUB'
#!/usr/bin/env bash
[[ "$1" == -u && "$2" == fixture && "$3" == -- ]]
shift 3
exec "$@"
STUB
cat >"$fixture/gh" <<'STUB'
#!/usr/bin/env bash
[[ -z "${GH_DEBUG:-}" ]]
case "$*" in
    'api -X POST repos/Richards-LLC/cassy/actions/runners/registration-token -q .token')
        printf 'fixture-token\n' ;;
    *'repos/Richards-LLC/cassy/actions/runners?per_page=100'*)
        for ((slot = ${TEST_FIRST_LANE:-3}; slot <= 8; slot++)); do printf 'soundwave-cas-lane-%s\tonline\tfalse\n' "$slot"; done ;;
    *) exit 2 ;;
esac
STUB
cat >"$fixture/repo/scripts/install-cassy-actions-runner.sh" <<'STUB'
#!/usr/bin/env bash
[[ "$RUNNER_REGISTRATION" == repo && "$RUNNER_TOKEN" == fixture-token ]]
printf '%s\n' "$RUNNER_SLOT" >>"$TEST_ROOT/installed"
STUB
for command in install systemctl; do
    printf '#!/usr/bin/env bash\nexit 0\n' >"$fixture/$command"
done
chmod +x "$fixture/"{id,sudo,runuser,gh,install,systemctl} "$fixture/repo/scripts/install-cassy-actions-runner.sh"
PATH="$fixture:$PATH" TEST_ROOT="$fixture" GH_DEBUG=api \
    bash -x "$fixture/repo/ops/install-light-lanes-5-8.sh" >"$fixture/operator-output" 2>&1
test "$(wc -l <"$fixture/sudo-calls")" -eq 1
test "$(cat "$fixture/installed")" = $'5\n6\n7\n8'
test "$(awk '$2 == "online" {n++} END {print n+0}' "$fixture/operator-output")" -eq 6
! grep -Fq fixture-token "$fixture/operator-output"
printf 'PASS one elevation installs four repo runners, hides tokens under tracing, and reports six online\n'
# After slot 3 turns heavy and its lane-3 registration is deleted, five light
# lanes are the healthy set.
rm -f "$fixture/installed" "$fixture/sudo-calls"
PATH="$fixture:$PATH" TEST_ROOT="$fixture" TEST_FIRST_LANE=4 HEAVY_SLOTS=3 \
    bash "$fixture/repo/ops/install-light-lanes-5-8.sh" >"$fixture/operator-output" 2>&1
test "$(cat "$fixture/installed")" = $'5\n6\n7\n8'
test "$(awk '$2 == "online" {n++} END {print n+0}' "$fixture/operator-output")" -eq 5
printf 'PASS with HEAVY_SLOTS=3 the light-lane helper expects lanes 4-8 only\n'

# Run the real installer, substituting host/network boundaries only. Every
# runner directory lives under a temporary runner root; any move outside it fails.
root="$fixture/root"
mkdir -p "$root" "$fixture/repo/ops/systemd" "$fixture/units"
cp "$script_dir/install-cassy-actions-runner.sh" "$script_dir/cassy-actions-runner-registration.sh" "$fixture/repo/scripts/"
for slot in {3..8}; do
    cp "$script_dir/../ops/systemd/cassy-actions-runner-$slot.service" "$fixture/repo/ops/systemd/"
done
cat >"$fixture/config.sh" <<'STUB'
#!/usr/bin/env bash
while (($#)); do
    case "$1" in
        --name) name="$2"; shift 2 ;;
        --labels) labels="$2"; shift 2 ;;
        --url) url="$2"; shift 2 ;;
        --token) test "$2" = fixture-token; shift 2 ;;
        --runnergroup) group="$2"; shift 2 ;;
        *) shift ;;
    esac
done
printf '\xef\xbb\xbf{"agentName": "%s", "gitHubUrl": "%s"}\n' "$name" "$url" >.runner
printf '%s %s %s %s %s\n' "$RUNNER_SLOT" "$name" "$labels" "$url" "${group:-none}" >>"$TEST_ROOT/configured"
STUB
chmod +x "$fixture/config.sh"
cat >"$fixture/host-boundaries" <<'STUB'
outside_fixture() {
    printf 'FAIL installer touched %s outside the fixture\n' "$1" >&2
    return 1
}
id() { [[ "$1" != -u ]] || printf '0\n'; }
install() {
    printf '%s\n' "$*" >>"$TEST_ROOT/install-calls"
    local dest="${!#}" arg
    if [[ "$1" == -d ]]; then
        for arg in "$@"; do
            [[ "$arg" == /* ]] || continue
            [[ "$arg" == "$TEST_ROOT"/* ]] || { outside_fixture "$arg"; return 1; }
            mkdir -p "$arg"
        done
    elif [[ "$dest" == /etc/systemd/system/* ]]; then
        # Capture each unit exactly as it would land in /etc/systemd/system.
        cp "${@: -2:1}" "$TEST_ROOT/units/${dest##*/}"
    elif [[ "$dest" == /usr/local/bin/sccache ]]; then
        cp "${@: -2:1}" "$TEST_ROOT/sccache"
    fi
}
mv() {
    local arg
    for arg in "${@: -2}"; do [[ "$arg" == "$TEST_ROOT"/* ]] || { outside_fixture "$arg"; return 1; }; done
    # GNU -T (never move into an existing directory) is absent on Darwin.
    [[ ! -e "${!#}" ]] || { printf 'FAIL retirement target exists: %s\n' "${!#}" >&2; return 1; }
    command mv -- "${@: -2:1}" "${!#}"
}
curl() { :; }
sha256sum() { cat >/dev/null; }
# The runner archive provides config.sh in the extraction directory.
tar() { cp "$TEST_ROOT/config.sh" "${!#}/"; }
chown() { :; }
sudo() {
    for arg in "$@"; do
        [[ "$arg" != fixture-token ]] || { echo "FAIL credential would enter sudo argument log" >&2; return 1; }
    done
    [[ "$1" == -u && "$2" == cassy-actions ]]; shift 2
    [[ "$1" != --preserve-env=RUNNER_TOKEN ]] || shift
    if [[ "$1" == env ]]; then
        shift
        while [[ "$1" == *=* ]]; do shift; done
        # Only the registration child runs; rustup provisioning is host-only.
        [[ "$1" == bash ]] || return 0
    fi
    "$@"
}
ln() { :; }
chmod() { :; }
mountpoint() { :; }
systemctl() { printf '%s\n' "$*" >>"$TEST_ROOT/unit-calls"; }
dirname() {
    # Exercise repository discovery under the deployed CI checkout prefix.
    if [[ "$1" == "$TEST_ROOT/repo/scripts/install-cassy-actions-runner.sh" ]]; then
        printf '/var/lib/cassy-actions/runner-3/_work/cassy/cassy/scripts\n'
    else
        command dirname "$@"
    fi
}
cd() {
    case "$1" in
        /var/lib/cassy-actions/runner-3/_work/cassy/cassy/scripts/..) builtin cd "$TEST_ROOT/repo" ;;
        *) builtin cd "$@" ;;
    esac
}
STUB
run_installer() {
    env BASH_ENV="$fixture/host-boundaries" TEST_ROOT="$fixture" RUNNER_TOKEN=fixture-token \
        CASSY_ACTIONS_ALLOW_TEST_ROOT=1 CASSY_ACTIONS_RUNNER_ROOT="$root" "$@" \
        bash "$fixture/repo/scripts/install-cassy-actions-runner.sh"
}
for slot in {3..8}; do
    if ! run_installer RUNNER_SLOT="$slot" HEAVY_SLOTS=2 RUNNER_REGISTRATION=repo >"$fixture/light-output" 2>&1; then
        cat "$fixture/light-output" >&2
        exit 1
    fi
    grep -Fxq "enable --now cassy-actions-runner-$slot.service" "$fixture/unit-calls"
    if grep -Fq fixture-token "$fixture/light-output"; then
        printf 'FAIL slot %s printed its registration token\n' "$slot" >&2
        exit 1
    fi
done
test "$(cut -d' ' -f1 "$fixture/configured")" = $'3\n4\n5\n6\n7\n8'
test "$(cut -d' ' -f3- "$fixture/configured" | sort -u)" = \
    'cas-lane-light,trusted-branches https://github.com/Richards-LLC/cassy none'
printf 'PASS real installer configures and starts slots 3-8 with light-only labels and repository registration\n'

# Replay Soundwave's slot 3 bring-up over those light registrations: with
# HEAVY_SLOTS=3, slot 3 retires its lane-3 directory and registers as heavy
# (own target, sccache, port, 32/3 jobs, org group); slot 4 is already
# registered as lane-4, so it re-renders without registering again.
for source in prune-cassy-actions-cache.sh cassy-actions-cache-job-lock.sh \
    cassy-actions-process-identity.sh cassy-actions-job-completed.sh; do
    cp "$script_dir/$source" "$fixture/repo/scripts/"
done
printf '#!/usr/bin/env bash\nexit 0\n' >"$fixture/repo/scripts/check-cassy-actions-cache-mount.sh"
chmod +x "$fixture/repo/scripts/check-cassy-actions-cache-mount.sh"
for source in cassy-actions-runner-heavy.service.in run-cassy-actions-runner-heavy.sh \
    cassy-actions-cache-prune.service cassy-actions-cache-prune.timer; do
    cp "$script_dir/../ops/systemd/$source" "$fixture/repo/ops/systemd/"
done
rm -f "$fixture/configured" "$fixture/unit-calls"
cat >"$fixture/sccache-source" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$TEST_ROOT/startup-calls"
STUB
chmod +x "$fixture/sccache-source"
for slot in 3 4; do
    if ! run_installer RUNNER_SLOT="$slot" HEAVY_SLOTS=3 SCCACHE_SOURCE="$fixture/sccache-source" >"$fixture/heavy-output" 2>&1; then
        cat "$fixture/heavy-output" >&2
        exit 1
    fi
    if grep -Fq fixture-token "$fixture/heavy-output"; then
        printf 'FAIL slot %s printed its registration token\n' "$slot" >&2
        exit 1
    fi
done
test "$(cat "$fixture/configured")" = \
    '3 soundwave-cas-ci-3 cas-ci-32core,trusted-branches https://github.com/Richards-LLC cassy-public-trusted'
retired=("$root"/runner-3.retired-*)
grep -Fq '"agentName": "soundwave-cas-lane-3"' "${retired[0]}/.runner"
heavy_unit="$fixture/units/cassy-actions-runner-3.service"
for line in "WorkingDirectory=$root/runner-3" \
    "ExecStart=/usr/bin/ionice -c 2 -n 7 /var/lib/cassy-actions/run-service-heavy.sh $root/runner-3" \
    'BindsTo=var-lib-cassy\x2dactions-cache.mount' \
    "Environment=CARGO_TARGET_DIR=$root/cache/cargo-target-3" \
    "Environment=SCCACHE_DIR=$root/cache/sccache-3" \
    Environment=SCCACHE_SERVER_PORT=4229 Environment=CARGO_BUILD_JOBS=10 \
    Environment=RUSTC_WRAPPER=/usr/local/bin/sccache \
    Environment=CASSY_ACTIONS_RUNNER_SLOT=3 Environment=CASSY_ACTIONS_HEAVY_SLOTS=3 \
    Environment=ACTIONS_RUNNER_HOOK_JOB_STARTED=/var/lib/cassy-actions/cache-job-started.sh; do
    grep -Fxq -- "$line" "$heavy_unit" || { printf 'FAIL heavy slot 3 unit lacks %s\n' "$line" >&2; exit 1; }
done
if grep -q '@[A-Z_]*@' "$heavy_unit"; then
    printf 'FAIL heavy slot 3 unit kept a template placeholder\n' >&2
    exit 1
fi
cmp -s "$fixture/units/cassy-actions-runner-4.service" "$script_dir/../ops/systemd/cassy-actions-runner-4.service"
grep -Fxq 'restart cassy-actions-runner-3.service' "$fixture/unit-calls"
grep -Fxq 'enable --now cassy-actions-runner-4.service' "$fixture/unit-calls"
printf 'PASS HEAVY_SLOTS=3 converts light slot 3 to heavy, keeps slot 4 light and confines moves to the fixture\n'

# Provision the executable outside the Cargo cache. Exercise the real startup
# wrapper with that installed file and intercept only the listener launch.
grep -Fxq -- "-C -o root -g root -m 0755 $fixture/sccache-source /usr/local/bin/sccache" "$fixture/install-calls"
if grep -Fq -- " $root/.cargo/bin/sccache" "$fixture/install-calls"; then
    printf 'FAIL heavy installer still writes sccache into Cargo home\n' >&2
    exit 1
fi
cat >"$fixture/listener-boundary" <<'STUB'
exec() { printf '%s\n' "$*" >>"$TEST_ROOT/startup-calls"; }
STUB
BASH_ENV="$fixture/listener-boundary" TEST_ROOT="$fixture" RUSTC_WRAPPER="$fixture/sccache" \
    bash "$script_dir/../ops/systemd/run-cassy-actions-runner-heavy.sh" /var/lib/cassy-actions/runner-3
test "$(cat "$fixture/startup-calls")" = $'--start-server\n--show-stats\n/var/lib/cassy-actions/runner-3/bin/runsvc.sh'
printf 'PASS heavy startup uses the provisioned sccache outside Cargo home before launching the listener\n'

# A heavy slot refuses repository registration and a non-file sccache before
# it stops or moves anything.
for case in "RUNNER_REGISTRATION=repo|must use RUNNER_REGISTRATION=org" \
    "SCCACHE_SOURCE=$fixture|sccache is required"; do
    rm -f "$fixture/unit-calls"
    if run_installer RUNNER_SLOT=3 HEAVY_SLOTS=3 SCCACHE_SOURCE="$fixture/id" "${case%%|*}" \
        >"$fixture/preflight-output" 2>&1; then
        printf 'FAIL heavy slot 3 accepted %s\n' "${case%%|*}" >&2
        exit 1
    fi
    grep -Fq "${case#*|}" "$fixture/preflight-output"
    test -d "$root/runner-3" && test ! -e "$fixture/unit-calls"
done
printf 'PASS heavy preflight refuses repo registration and a directory as sccache before any stop or move\n'

# A heavy slot already registered under its name but to the repository is
# refused, not silently re-rendered outside the org runner group.
cp "$root/runner-3/.runner" "$fixture/org-runner"
printf '{"agentName": "soundwave-cas-ci-3", "gitHubUrl": "https://github.com/Richards-LLC/cassy"}\n' >"$root/runner-3/.runner"
rm -f "$fixture/unit-calls"
if run_installer RUNNER_SLOT=3 HEAVY_SLOTS=3 SCCACHE_SOURCE="$fixture/id" >"$fixture/repo-scoped-output" 2>&1; then
    printf 'FAIL heavy slot 3 re-rendered a repository-scoped registration\n' >&2
    exit 1
fi
grep -Fq 'not https://github.com/Richards-LLC; retire it' "$fixture/repo-scoped-output"
test -d "$root/runner-3" && test ! -e "$fixture/unit-calls"
cp "$fixture/org-runner" "$root/runner-3/.runner"
# The same slot registered to the org re-renders without registering again.
configured_before="$(cat "$fixture/configured")"
if ! run_installer RUNNER_SLOT=3 HEAVY_SLOTS=3 SCCACHE_SOURCE="$fixture/id" >"$fixture/repo-scoped-output" 2>&1; then
    cat "$fixture/repo-scoped-output" >&2
    exit 1
fi
test "$(cat "$fixture/configured")" = "$configured_before"
grep -Fxq 'restart cassy-actions-runner-3.service' "$fixture/unit-calls"
printf 'PASS heavy slot refuses to re-render a repository-scoped registration and re-renders an org one\n'

# Lowering the heavy count never stops or moves a heavy listener implicitly.
rm -f "$fixture/unit-calls"
if run_installer RUNNER_SLOT=3 HEAVY_SLOTS=2 >"$fixture/downgrade-output" 2>&1; then
    printf 'FAIL HEAVY_SLOTS=2 downgraded heavy slot 3 without ALLOW_HEAVY_DOWNGRADE\n' >&2
    exit 1
fi
test -d "$root/runner-3" && test ! -e "$fixture/unit-calls"
grep -Fq 'set ALLOW_HEAVY_DOWNGRADE=1' "$fixture/downgrade-output"
printf 'PASS a lower HEAVY_SLOTS refuses to retire a heavy slot without ALLOW_HEAVY_DOWNGRADE\n'
