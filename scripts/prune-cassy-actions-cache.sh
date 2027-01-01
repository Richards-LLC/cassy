#!/usr/bin/env bash
# Linux-only provisioning/runner script: GNU coreutils and Linux kernel interfaces are required.
# Bound the persistent Rust caches, but only when every GitHub Runner
# job lifecycle is idle. Compiler-process absence alone is not an idle proof.
set -euo pipefail

# Every failed script exit emits its registered check codes, including early
# argument errors and failures propagated from child commands.
gate_exit() {
    local status="$1"; shift
    if (( status != 0 )); then printf '\n%s\n' "$@" >&2; fi
}
trap 'gate_exit "$?" "[W-65]"' EXIT


fail() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

log() {
    printf 'cassy-cache: %s\n' "$*"
}

production_root=/var/lib/cassy-actions/cache
cache_root="$(realpath -e -- "${CASSY_ACTIONS_CACHE_ROOT:-$production_root}")" ||
    fail 'cache root must exist'
cgroup_root="${CASSY_ACTIONS_CGROUP_ROOT:-/sys/fs/cgroup}"
proc_root="${CASSY_ACTIONS_PROC_ROOT:-/proc}"
systemctl_bin="${CASSY_ACTIONS_SYSTEMCTL_BIN:-/usr/bin/systemctl}"
mount_guard_bin="${CASSY_ACTIONS_MOUNT_GUARD_BIN:-/var/lib/cassy-actions/check-cache-mount.sh}"
findmnt_bin="${CASSY_ACTIONS_FINDMNT_BIN:-/usr/bin/findmnt}"
target_budget_bytes="${CASSY_ACTIONS_TARGET_BUDGET_BYTES:-50000000000}"
# sccache parses G as 1024^3 bytes; 8G is exactly 8,589,934,592 bytes.
sccache_budget_bytes="${CASSY_ACTIONS_SCCACHE_BUDGET_BYTES:-8589934592}"
slot_budget_bytes="${CASSY_ACTIONS_SLOT_BUDGET_BYTES:-60000000000}"
max_age_days="${CASSY_ACTIONS_CACHE_MAX_AGE_DAYS:-7}"
runner_services=(cassy-actions-runner.service)
for slot in {2..8}; do runner_services+=("cassy-actions-runner-$slot.service"); done
# Slots 1 and 2 are always heavy. A heavy slot 3..8 (HEAVY_SLOTS in
# scripts/install-cassy-actions-runner.sh) is budgeted once its target exists.
heavy_slot_numbers=(1 2)
target_dirs=("$cache_root/cargo-target" "$cache_root/cargo-target-2")
sccache_dirs=("$cache_root/sccache" "$cache_root/sccache-2")
for slot in {3..8}; do
    [[ -e "$cache_root/cargo-target-$slot" || -L "$cache_root/cargo-target-$slot" ]] || continue
    heavy_slot_numbers+=("$slot")
    target_dirs+=("$cache_root/cargo-target-$slot")
    sccache_dirs+=("$cache_root/sccache-$slot")
done

usage() {
    printf 'Usage: %s {--check-idle|--now|--scheduled}\n' "$0"
}

validate_config() {
    local value
    if [[ "$cache_root" != "$production_root" || "$cgroup_root" != /sys/fs/cgroup ||
          "$proc_root" != /proc || "$systemctl_bin" != /usr/bin/systemctl ||
          "$mount_guard_bin" != /var/lib/cassy-actions/check-cache-mount.sh ||
          "$findmnt_bin" != /usr/bin/findmnt ]]; then
        [[ "${CASSY_ACTIONS_ALLOW_TEST_ROOT:-}" == 1 ]] ||
            fail 'alternate cache/job-state roots are allowed only in a test fixture'
    fi
    [[ "$cache_root" != / && -d "$cache_root" && ! -L "$cache_root" ]] ||
        fail 'cache root must be an existing non-symlink directory'
    [[ -x "$systemctl_bin" ]] || fail "systemctl is not executable: $systemctl_bin"
    [[ -x "$mount_guard_bin" ]] || fail "mount guard is not executable: $mount_guard_bin"
    [[ -x "$findmnt_bin" ]] || fail "findmnt is not executable: $findmnt_bin"
    for value in "$target_budget_bytes" "$sccache_budget_bytes" "$slot_budget_bytes"; do
        [[ "$value" =~ ^[1-9][0-9]*$ ]] || fail 'cache budgets must be positive byte counts'
    done
    [[ "$max_age_days" =~ ^[0-9]+$ ]] || fail 'cache max age must be a non-negative day count'
    (( target_budget_bytes + sccache_budget_bytes <= slot_budget_bytes )) ||
        fail "configured target+sccache budget exceeds slot cap: $target_budget_bytes + $sccache_budget_bytes > $slot_budget_bytes"
}

require_safe_delete_path() {
    local candidate="$1" cursor component canonical candidate_device candidate_mount
    local mount_tree nested_mount canonical_mount
    local relative="${candidate#"$cache_root"/}"
    [[ "$candidate" == "$cache_root/"* && "$relative" != "$candidate" && -n "$relative" ]] ||
        fail "refusing deletion outside the cache root: $candidate"
    cursor="$cache_root"
    IFS=/ read -r -a components <<<"$relative"
    for component in "${components[@]}"; do
        [[ -n "$component" && "$component" != . && "$component" != .. ]] ||
            fail "refusing non-canonical cache deletion path: $candidate"
        cursor="$cursor/$component"
        [[ ! -L "$cursor" ]] || fail "refusing deletion below a symlink: $cursor"
    done
    canonical="$(realpath -e -- "$candidate")" || fail "cannot canonicalize deletion path: $candidate"
    [[ "$canonical" == "$cache_root/"* ]] ||
        fail "canonical deletion path escaped the cache root: $candidate -> $canonical"
    candidate_device="$("$findmnt_bin" -f -r -n -o MAJ:MIN -T "$canonical")" ||
        fail "cannot resolve deletion device: $canonical"
    candidate_mount="$("$findmnt_bin" -f -r -n -o TARGET -T "$canonical")" ||
        fail "cannot resolve deletion mount: $canonical"
    [[ "$candidate_device" == "$cache_device" && "$candidate_mount" == "$cache_mount" ]] ||
        fail "deletion path is not on the cache mount/device: $canonical"
    mount_tree="$("$findmnt_bin" -R -r -n -o TARGET -T "$canonical")" ||
        fail "cannot enumerate descendant mounts below deletion path: $canonical"
    while IFS= read -r nested_mount; do
        [[ -n "$nested_mount" ]] || continue
        canonical_mount="$(realpath -e -- "$nested_mount")" ||
            fail "cannot canonicalize enumerated mount target: $nested_mount"
        [[ "$canonical_mount" != "$canonical/"* ]] ||
            fail "refusing recursive deletion across descendant mount: $canonical_mount"
    done <<<"$mount_tree"
}

safe_rm() {
    require_safe_delete_path "$2"
    rm "$1" -- "$2"
    entries_removed=$((entries_removed + 1))
}

bytes_for() {
    du -sx -B1 -- "$1" | awk '{print $1}'
}

# Return 0 for known idle, 1 for busy, and 2 for missing/unreadable state.
runner_job_state() {
    local unit properties property value cgroup active_state load_state cgroup_file pid comm busy=0
    for unit in "${runner_services[@]}"; do
        properties="$("$systemctl_bin" show --property=ControlGroup,ActiveState,LoadState "$unit")" || return 2
        cgroup=unknown active_state= load_state=
        while IFS='=' read -r property value; do
            case "$property" in
                ControlGroup) cgroup="$value" ;;
                ActiveState) active_state="$value" ;;
                LoadState) load_state="$value" ;;
            esac
        done <<< "$properties"
        # A slot without an installed unit has no listener.
        if [[ -z "$cgroup" && "$active_state" == inactive &&
              ( "$load_state" == loaded || "$load_state" == not-found ) ]]; then
            continue
        fi
        [[ "$cgroup" == /* ]] || return 2
        cgroup_file="$cgroup_root$cgroup/cgroup.procs"
        [[ -r "$cgroup_file" ]] || return 2
        while IFS= read -r pid; do
            [[ "$pid" =~ ^[0-9]+$ ]] || return 2
            if ! comm="$(tr -d '\n' 2>/dev/null < "$proc_root/$pid/comm")" || [[ -z "$comm" ]]; then
                [[ -d "$proc_root/$pid" ]] || continue
                return 2
            fi
            [[ "$comm" == Runner.Worker ]] && busy=1
        done < "$cgroup_file"
    done
    (( busy == 0 ))
}

require_idle() {
    local state
    if runner_job_state; then
        return 0
    else
        state=$?
    fi
    (( state == 1 )) && fail 'refusing to prune while Runner.Worker owns an active job'
    fail 'refusing to prune because runner job state is missing or unreadable'
}

remove_stale() {
    local target="$1" path tree
    while IFS= read -r -d '' tree; do
        while IFS= read -r -d '' path; do
            require_idle
            safe_rm -rf "$path"
        done < <(find "$tree" -xdev -mindepth 1 -maxdepth 1 \
            -mtime "+$max_age_days" -print0)
    done < <(find "$target" -xdev -type d -name incremental -print0)
    while IFS= read -r -d '' path; do
        require_idle
        safe_rm -f "$path"
    done < <(find "$target" -xdev -type d -name deps -print0 | while IFS= read -r -d '' path; do
        find "$path" -xdev -mindepth 1 -maxdepth 1 \( -type f -o -type l \) \
            -mtime "+$max_age_days" -print0
    done)
}

prune_slot() {
    local index="$1" target="${target_dirs[$1]}" sccache="${sccache_dirs[$1]}"
    local slot="${heavy_slot_numbers[$1]}"
    local target_bytes initial_target_bytes sccache_bytes allowed_target profile
    [[ -d "$target" && ! -L "$target" ]] || fail "target directory is unsafe or missing: $target"
    [[ -d "$sccache" && ! -L "$sccache" ]] || fail "sccache directory is unsafe or missing: $sccache"

    initial_target_bytes="$(bytes_for "$target")"
    remove_stale "$target"
    sccache_bytes="$(bytes_for "$sccache")"
    (( sccache_bytes <= sccache_budget_bytes )) ||
        fail "slot $slot sccache exceeds its configured 8G ceiling: $sccache_bytes > $sccache_budget_bytes"
    allowed_target=$((slot_budget_bytes - sccache_bytes))
    (( allowed_target > target_budget_bytes )) && allowed_target="$target_budget_bytes"
    target_bytes="$(bytes_for "$target")"

    if (( target_bytes > allowed_target )); then
        for profile in \
            "$target/debug" "$target/x86_64-unknown-linux-gnu/debug" \
            "$target/release" "$target/x86_64-unknown-linux-gnu/release" \
            "$target/release-fast" "$target/x86_64-unknown-linux-gnu/release-fast"; do
            [[ -e "$profile" && ! -L "$profile" ]] || continue
            require_idle
            safe_rm -rf "$profile"
            target_bytes="$(bytes_for "$target")"
            (( target_bytes <= allowed_target )) && break
        done
    fi
    target_bytes="$(bytes_for "$target")"
    (( target_bytes <= allowed_target )) ||
        fail "slot $slot target remains above its safe budget: $target_bytes > $allowed_target"
    (( target_bytes + sccache_bytes <= slot_budget_bytes )) ||
        fail "slot $slot total exceeds $slot_budget_bytes bytes"
    bytes_freed=$((bytes_freed + initial_target_bytes - target_bytes))
    log "slot=$slot target=$target_bytes sccache=$sccache_bytes total=$((target_bytes + sccache_bytes)) cap=$slot_budget_bytes"
}

# gate[W-65 watchdog]: Scheduled Actions cache prune when runners are idle
prune_all() {
    local mode="$1" index state bytes_freed=0 entries_removed=0
    exec 9>>"$cache_root/.cassy-actions-cache-job.lock"
    if ! flock -n -x 9; then
        if [[ "$mode" == --scheduled ]]; then
            log 'scheduled prune skipped: a runner job or another prune holds the cache lock'
            return 0
        fi
        fail 'refusing forced prune: a runner job or another prune holds the cache lock'
    fi
    "$mount_guard_bin" || fail 'exact Shockwave cache mount verification failed'
    if runner_job_state; then
        :
    else
        state=$?
        if (( state == 1 )) && [[ "$mode" == --scheduled ]]; then
            log 'scheduled prune skipped: Runner.Worker owns an active job'
            return 0
        fi
        (( state == 1 )) && fail 'refusing to prune while Runner.Worker owns an active job'
        fail 'refusing to prune because runner job state is missing or unreadable'
    fi
    cache_device="$("$findmnt_bin" -f -r -n -o MAJ:MIN -T "$cache_root")" ||
        fail 'cannot resolve cache device'
    cache_mount="$("$findmnt_bin" -f -r -n -o TARGET -T "$cache_root")" ||
        fail 'cannot resolve cache mount'
    for index in "${!target_dirs[@]}"; do prune_slot "$index"; done
    log "bytes_freed=$bytes_freed entries_removed=$entries_removed"
}

main() {
    local state
    [[ $# == 1 ]] || { usage >&2; exit 2; }
    validate_config
    case "$1" in
        --check-idle)
            if runner_job_state; then
                log 'runner idle proof: no Runner.Worker exists in either service cgroup'
            else
                state=$?
                (( state == 1 )) && fail 'Runner.Worker owns an active job'
                fail 'runner job state is missing or unreadable'
            fi
            ;;
        --now) prune_all --now ;;
        --scheduled) prune_all --scheduled ;;
        *) usage >&2; exit 2 ;;
    esac
}

main "$@"
