#!/usr/bin/env bash
# Linux-only runner provisioning: the pinned Linux archive and GNU coreutils are required.
# Install the pinned GitHub runner and register it in the pre-created,
# selected-repository/selected-workflow group. Run from a trusted checkout:
#   HEAVY_SLOTS=3 RUNNER_SLOT=3 SCCACHE_SOURCE="$(command -v sccache)" \
#     sudo --preserve-env=RUNNER_TOKEN,RUNNER_SLOT,HEAVY_SLOTS,SCCACHE_SOURCE \
#       scripts/install-cassy-actions-runner.sh
# Slots 1 through HEAVY_SLOTS (default 2) are heavy cas-ci-32core slots, each
# with its own Cargo target, sccache server and port, rendered from
# ops/systemd/cassy-actions-runner-heavy.service.in with floor(32 / HEAVY_SLOTS)
# Cargo jobs. The remaining slots up to 8 are light lane slots: label
# cas-lane-light only, no Rust/sccache, CPU-capped static units.
# RUNNER_REGISTRATION=repo uses a repository token and omits the organization
# runner group. A slot already registered under its expected name is not
# re-registered: the unit is re-rendered and restarted without a token.
set -euo pipefail

# Every failed script exit emits its registered check codes, including early
# argument errors and failures propagated from child commands.
gate_exit() {
    local status="$1"; shift
    if (( status != 0 )); then printf '\n%s\n' "$@" >&2; fi
}
trap 'gate_exit "$?" "[W-66]"' EXIT


runner_user=cassy-actions
runner_root=/var/lib/cassy-actions
# The registration fixture confines every runner directory it reads, moves or
# renders under a temporary root.
if [[ -n "${CASSY_ACTIONS_RUNNER_ROOT:-}" ]]; then
    [[ "${CASSY_ACTIONS_ALLOW_TEST_ROOT:-}" == 1 ]] ||
        { echo 'an alternate runner root is allowed only in a test fixture' >&2; exit 1; }
    runner_root="$CASSY_ACTIONS_RUNNER_ROOT"
fi
runner_slot="${RUNNER_SLOT:-1}"
runner_version=2.336.0
runner_archive="actions-runner-linux-x64-${runner_version}.tar.gz"
runner_url_archive="https://github.com/actions/runner/releases/download/v${runner_version}/${runner_archive}"
runner_sha256=04cf0be1aff4c3ec3554466c39124ca250e3effd8873bb7e8d68535aa9505d5d
runner_group=cassy-public-trusted
runner_labels=cas-ci-32core,trusted-branches
registration="${RUNNER_REGISTRATION:-org}"
light=false
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/cassy-actions-runner-registration.sh
source "$repo_root/scripts/cassy-actions-runner-registration.sh"
pruner_source="$repo_root/scripts/prune-cassy-actions-cache.sh"
pruner_dest=/usr/local/sbin/cassy-actions-cache-prune
mount_guard_source="$repo_root/scripts/check-cassy-actions-cache-mount.sh"
mount_guard_dest="$runner_root/check-cache-mount.sh"
job_lock_source="$repo_root/scripts/cassy-actions-cache-job-lock.sh"
job_lock_dest="$runner_root/cache-job-lock.sh"
process_identity_source="$repo_root/scripts/cassy-actions-process-identity.sh"
process_identity_dest="$runner_root/cassy-actions-process-identity.sh"
job_started_dest="$runner_root/cache-job-started.sh"
job_completed_dest="$runner_root/cache-job-completed.sh"
job_cleanup_source="$repo_root/scripts/cassy-actions-job-completed.sh"
job_cleanup_dest="$runner_root/job-completed.sh"
job_lock_state="$runner_root/job-locks"
prune_service_source="$repo_root/ops/systemd/cassy-actions-cache-prune.service"
prune_timer_source="$repo_root/ops/systemd/cassy-actions-cache-prune.timer"

heavy_slots="${HEAVY_SLOTS:-2}"
# Slot 2 has no light unit and the pruner always budgets slots 1 and 2.
if [[ ! "$heavy_slots" =~ ^[2-8]$ ]]; then
    echo "HEAVY_SLOTS must be 2 through 8; got $heavy_slots" >&2
    exit 1
fi
if [[ ! "$runner_slot" =~ ^[1-8]$ ]]; then
    echo "RUNNER_SLOT must be 1 through 8; got $runner_slot" >&2
    exit 1
fi
if (( runner_slot <= heavy_slots )); then
    # Slot 1 keeps its original unsuffixed names; slot N >= 2 uses -N and
    # sccache port 4226+N. scripts/check-cassy-actions-runner-isolation.sh
    # accepts exactly these tuples.
    suffix="-$runner_slot"
    [[ "$runner_slot" != 1 ]] || suffix=''
    runner_name="soundwave-cas-ci$suffix"
    runner_dir="$runner_root/runner$suffix"
    cargo_target_dir="$runner_root/cache/cargo-target$suffix"
    sccache_dir="$runner_root/cache/sccache$suffix"
    sccache_port=$((4226 + runner_slot))
    cargo_build_jobs=$((32 / heavy_slots))
    service_name="cassy-actions-runner$suffix.service"
    unit_source="$repo_root/ops/systemd/cassy-actions-runner-heavy.service.in"
    wrapper_source="$repo_root/ops/systemd/run-cassy-actions-runner-heavy.sh"
    wrapper_dest="$runner_root/run-service-heavy.sh"
else
    # Never cas-ci-32core: merge-queue and release Rust jobs stay off.
    runner_name="soundwave-cas-lane-$runner_slot"
    runner_dir="$runner_root/runner-$runner_slot"
    service_name="cassy-actions-runner-$runner_slot.service"
    unit_source="$repo_root/ops/systemd/$service_name"
    runner_labels=cas-lane-light,trusted-branches
    light=true
fi
case "$registration" in
    org) runner_url=https://github.com/Richards-LLC ;;
    repo) runner_url=https://github.com/Richards-LLC/cassy ;;
    *) echo "RUNNER_REGISTRATION must be org or repo; got $registration" >&2; exit 1 ;;
esac
group_args=()
set_runner_group_args "$registration" "$runner_group" group_args

if [[ "$(id -u)" -ne 0 ]]; then
    echo "run as root (sudo --preserve-env=RUNNER_TOKEN $0)" >&2
    exit 1
fi
# Validate every input before stopping or moving an existing listener.
if "$light"; then
    if [[ ! -f "$unit_source" ]]; then
        echo "light runner unit $unit_source is missing" >&2
        exit 1
    fi
    if ! id "$runner_user" >/dev/null 2>&1; then
        echo "install slot 1 first: the $runner_user service account is missing" >&2
        exit 1
    fi
else
    # The heavy route counts only org runners in the cassy-public-trusted group.
    if [[ "$registration" != org ]]; then
        echo "heavy slot $runner_slot must use RUNNER_REGISTRATION=org; got $registration" >&2
        exit 1
    fi
    if [[ ! -f "$unit_source" || ! -f "$wrapper_source" || ! -x "$pruner_source" ||
          ! -x "$mount_guard_source" || ! -x "$job_lock_source" || ! -f "$process_identity_source" ||
          ! -x "$job_cleanup_source" ||
          ! -f "$prune_service_source" ||
          ! -f "$prune_timer_source" ]]; then
        echo "runner service, cache guard, or pruning files are missing" >&2
        exit 1
    fi
    sccache_source="${SCCACHE_SOURCE:-$(command -v sccache 2>/dev/null || true)}"
    if [[ -z "$sccache_source" || ! -f "$sccache_source" || ! -x "$sccache_source" ]]; then
        echo "sccache is required; set SCCACHE_SOURCE to its absolute executable path" >&2
        exit 1
    fi
    if ! mountpoint -q "$runner_root/cache"; then
        echo "$runner_root/cache must be the dedicated mounted cache volume" >&2
        exit 1
    fi
    "$mount_guard_source"
fi
# A slot whose directory is already registered under its expected name is
# re-rendered without a token. A directory registered under another name (a
# light lane slot becoming heavy, or the reverse) is retired before config.sh,
# which refuses an already-configured directory even with --replace.
registered_name=''
registered_url=''
if [[ -f "$runner_dir/.runner" ]]; then
    registration_record="$(python3 -c 'import json, sys; r = json.load(open(sys.argv[1], encoding="utf-8-sig")); print(r["agentName"] + "\t" + r.get("gitHubUrl", "").rstrip("/"))' \
        "$runner_dir/.runner")" || { echo "cannot read the registration in $runner_dir/.runner" >&2; exit 1; }
    IFS=$'\t' read -r registered_name registered_url <<<"$registration_record"
fi
register=true
[[ "$registered_name" != "$runner_name" ]] || register=false
# Re-rendering keeps the existing registration, so a heavy slot already
# registered to the repository would never join the org runner group.
if ! "$light" && ! "$register" && [[ "$registered_url" != "$runner_url" ]]; then
    echo "$runner_dir is registered as $registered_name at ${registered_url:-an unknown URL}, not $runner_url; retire it (stop $service_name, move the directory aside, delete the runner on GitHub) and rerun with an organization token" >&2
    exit 1
fi
if "$register" && [[ -z "${RUNNER_TOKEN:-}" ]]; then
    echo "RUNNER_TOKEN must contain a short-lived Richards-LLC organization or repository runner registration token" >&2
    exit 1
fi
if "$register" && [[ -n "$registered_name" ]]; then
    if [[ -z "${HEAVY_SLOTS:-}" ]]; then
        echo "$runner_dir is registered as $registered_name, not $runner_name; set HEAVY_SLOTS explicitly to convert the slot" >&2
        exit 1
    fi
    if [[ "$registered_name" == soundwave-cas-ci* && "${ALLOW_HEAVY_DOWNGRADE:-}" != 1 ]]; then
        echo "$runner_dir is heavy runner $registered_name; set ALLOW_HEAVY_DOWNGRADE=1 to make slot $runner_slot light" >&2
        exit 1
    fi
    if systemctl is-active --quiet "$service_name"; then
        systemctl stop "$service_name"
    fi
    retired_dir="$runner_dir.retired-$(date -u +%Y%m%dT%H%M%SZ)"
    mv -T -- "$runner_dir" "$retired_dir"
    printf 'moved %s (registered as %s) to %s; delete that offline runner on GitHub\n' \
        "$runner_dir" "$registered_name" "$retired_dir" >&2
fi
if "$light"; then
    install -d -o "$runner_user" -g "$runner_user" -m 0750 "$runner_dir"
    if "$register"; then
        tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/install-cassy-actions-runner.XXXXXX")"
        chmod 0755 "$tmp_dir"
        trap 'gate_exit "$?" "[W-66]"; rm -rf "$tmp_dir"' EXIT
        curl --fail --location --proto '=https' --tlsv1.2 "$runner_url_archive" -o "$tmp_dir/$runner_archive"
        printf '%s  %s\n' "$runner_sha256" "$tmp_dir/$runner_archive" | sha256sum --check --strict
        tar -xzf "$tmp_dir/$runner_archive" -C "$runner_dir"
        chown -R "$runner_user:$runner_user" "$runner_dir"
        (
            cd "$runner_dir"
            # Keep the token out of sudo's command/audit log; expand it only in the child.
            sudo -u "$runner_user" --preserve-env=RUNNER_TOKEN env HOME="$runner_root" \
                bash -c 'exec ./config.sh --unattended --replace --token "$RUNNER_TOKEN" "$@"' runner-config \
                --url "$runner_url" \
                --name "$runner_name" \
                "${group_args[@]}" \
                --labels "$runner_labels" \
                --work _work
        )
    fi
    install -o root -g root -m 0644 "$unit_source" "/etc/systemd/system/$service_name"
    systemctl daemon-reload
    systemctl enable --now "$service_name"
    systemctl --no-pager --full status "$service_name"
    exit 0
fi
if ! id "$runner_user" >/dev/null 2>&1; then
    useradd --system --create-home --home-dir "$runner_root" --shell /usr/sbin/nologin "$runner_user"
fi
install -d -o "$runner_user" -g "$runner_user" -m 0750 \
    "$runner_dir" "$runner_root/cache" "$cargo_target_dir" \
    "$sccache_dir" "$runner_root/.cargo" \
    "$runner_root/.cargo/bin" "$runner_root/.rustup" "$job_lock_state"
chown -R "$runner_user:$runner_user" \
    "$runner_root/cache" "$runner_root/.cargo" "$runner_root/.rustup"

tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/install-cassy-actions-runner.XXXXXX")"
chmod 0755 "$tmp_dir"
trap 'gate_exit "$?" "[W-66]"; rm -rf "$tmp_dir"' EXIT
if "$register"; then
    curl --fail --location --proto '=https' --tlsv1.2 "$runner_url_archive" -o "$tmp_dir/$runner_archive"
    printf '%s  %s\n' "$runner_sha256" "$tmp_dir/$runner_archive" | sha256sum --check --strict
    tar -xzf "$tmp_dir/$runner_archive" -C "$runner_dir"
    chown -R "$runner_user:$runner_user" "$runner_dir"
fi

# The host already carries the distro dependencies used by CI. Install Rust in
# the isolated service account rather than exposing the operator's home.
if [[ ! -x "$runner_root/.cargo/bin/rustup" ]]; then
    curl --fail --location --proto '=https' --tlsv1.2 https://sh.rustup.rs -o "$tmp_dir/rustup-init.sh"
    chmod 0755 "$tmp_dir/rustup-init.sh"
    sudo -u "$runner_user" env HOME="$runner_root" CARGO_HOME="$runner_root/.cargo" \
        RUSTUP_HOME="$runner_root/.rustup" \
        "$tmp_dir/rustup-init.sh" -y --profile minimal --default-toolchain stable --no-modify-path
fi
sudo -u "$runner_user" env HOME="$runner_root" CARGO_HOME="$runner_root/.cargo" \
    RUSTUP_HOME="$runner_root/.rustup" \
    "$runner_root/.cargo/bin/rustup" toolchain install stable --profile minimal
sudo -u "$runner_user" env HOME="$runner_root" CARGO_HOME="$runner_root/.cargo" \
    RUSTUP_HOME="$runner_root/.rustup" \
    "$runner_root/.cargo/bin/rustup" default stable
# The Cargo cache can remove preexisting binaries in CARGO_HOME/bin.
install -C -o root -g root -m 0755 "$sccache_source" /usr/local/bin/sccache

if "$register"; then
    (
        cd "$runner_dir"
        # Keep the token out of sudo's command/audit log; expand it only in the child.
        sudo -u "$runner_user" --preserve-env=RUNNER_TOKEN env HOME="$runner_root" \
            PATH="$runner_root/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" \
            bash -c 'exec ./config.sh --unattended --replace --token "$RUNNER_TOKEN" "$@"' runner-config \
            --url "$runner_url" \
            --name "$runner_name" \
            "${group_args[@]}" \
            --labels "$runner_labels" \
            --work _work
    )
fi
sed -e "s|@SLOT@|$runner_slot|g" -e "s|@HEAVY_SLOTS@|$heavy_slots|g" \
    -e "s|@RUNNER_DIR@|$runner_dir|g" -e "s|@CARGO_TARGET_DIR@|$cargo_target_dir|g" \
    -e "s|@SCCACHE_DIR@|$sccache_dir|g" -e "s|@SCCACHE_PORT@|$sccache_port|g" \
    -e "s|@CARGO_BUILD_JOBS@|$cargo_build_jobs|g" "$unit_source" >"$tmp_dir/$service_name"
if grep -q '@[A-Z_]*@' "$tmp_dir/$service_name"; then
    echo "heavy unit template left a placeholder unrendered" >&2
    exit 1
fi

install -o "$runner_user" -g "$runner_user" -m 0755 \
    "$wrapper_source" "$wrapper_dest"
install -o root -g root -m 0755 "$mount_guard_source" "$mount_guard_dest"
install -o root -g root -m 0644 "$process_identity_source" "$process_identity_dest"
install -o root -g root -m 0755 "$job_lock_source" "$job_lock_dest"
ln -sfn "$(basename -- "$job_lock_dest")" "$job_started_dest"
ln -sfn "$(basename -- "$job_lock_dest")" "$job_completed_dest"
install -o root -g root -m 0755 "$job_cleanup_source" "$job_cleanup_dest"
install -o root -g root -m 0755 "$pruner_source" "$pruner_dest"
install -o root -g root -m 0644 "$prune_service_source" \
    /etc/systemd/system/cassy-actions-cache-prune.service
install -o root -g root -m 0644 "$prune_timer_source" \
    /etc/systemd/system/cassy-actions-cache-prune.timer
# gate[W-66 watchdog]: systemd Actions runner restart (Restart=always unit)
install -o root -g root -m 0644 "$tmp_dir/$service_name" "/etc/systemd/system/$service_name"
systemctl daemon-reload
systemctl enable --now cassy-actions-cache-prune.timer
systemctl enable "$service_name"
# Restart so a re-rendered unit (a new HEAVY_SLOTS job cap) takes effect.
systemctl restart "$service_name"
systemctl --no-pager --full status "$service_name"
