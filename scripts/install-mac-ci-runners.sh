#!/bin/bash
# Install the Cassy CI runner slots on an Apple Silicon Mac (cas-e870).
# ci.yml no longer selects label cas-mac-runner (cas-9a68); see
# docs/ci/self-hosted-runner-pilot.md.
#
# Jobs run as the hidden service account _cassyci. It is outside the staff
# group, so it cannot enter the login user's 750 home: no agent state, harness
# logins, ssh keys or keychain. Each slot is a LaunchDaemon at background
# priority, so the Mac's own agents get the CPU first. Run once with sudo from
# the trusted checkout; the registration token comes from a file, which is
# deleted after use, and never reaches output or sudo's command log. Re-running
# is safe: finished steps are skipped. --dry-run (no sudo) prints each
# privileged command and lints the generated files under a staging directory.
#   sudo scripts/install-mac-ci-runners.sh --token-file FILE [--slots N]
#   scripts/install-mac-ci-runners.sh --dry-run --token-file FILE [--slots N]
set -euo pipefail
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH

repo=Richards-LLC/cassy
user=_cassyci
id_num=480
root=/opt/cassy-ci # root-owned: bin/ and node/ stay out of the jobs' reach
home=$root/home
label_prefix=dev.cassy.mac-ci-runner
runner_version=2.338.2
runner_sha256=25a065af409ffa317ab4d5a3b614dd15fc9c40f2172bc1b35a1b1258e919a388
node_version=v24.22.3 # the hosted ubuntu-26.04 image's Node
node_sha256=ff6e17d4874b76d272212b908cc020d6e815fba5a6c7eaaa06add725840307fd

fail() { echo "error: $1" >&2; exit 1; }
slots=4 token_file='' dry=false
while (( $# )); do
    case "$1" in
        --slots) slots="$2"; shift 2 ;;
        --token-file) token_file="$2"; shift 2 ;;
        --dry-run) dry=true; shift ;;
        *) fail "unknown argument $1" ;;
    esac
done
if ! $dry; then
    [[ "$(/usr/bin/id -u)" -eq 0 && -n "${SUDO_USER:-}" ]] || fail "run with sudo from the login user"
fi
[[ "$(/usr/bin/uname -s)/$(/usr/bin/uname -m)" == Darwin/arm64 ]] || fail "needs an Apple Silicon Mac"
[[ "$slots" =~ ^[1-9]$ ]] || fail "--slots must be 1-9"
[[ -f "$token_file" ]] || fail "--token-file must name a repository registration token file"
[[ -d /Applications/Xcode-26.3.0.app ]] || fail "the macOS Check needs /Applications/Xcode-26.3.0.app"
RUNNER_TOKEN="$(<"$token_file")"
export RUNNER_TOKEN
$dry || /bin/rm -f "$token_file"
# sudo keeps this directory for every command it runs as $user, who cannot
# read the login home; macOS cp then fails with "current working directory".
cd /
stage=''
if $dry; then
    stage="$(/usr/bin/mktemp -d "${TMPDIR:-/tmp}/cassy-ci-runners.XXXXXX")"
    echo "dry run: privileged commands are printed, files are staged under $stage"
fi

# Runs a privileged command, or prints it in a dry run.
run() {
    if $dry; then printf '+'; printf ' %q' "$@"; printf '\n'; else "$@"; fi
}
as_ci() { run /usr/bin/sudo -H -u "$user" /usr/bin/env PATH="$PATH" "$@"; }
# Writes stdin to a root- or service-owned file (staged in a dry run).
put() {
    local owner="$1" mode="$2" path="$3"
    if $dry; then
        path="$stage$path"
        /bin/mkdir -p "$(/usr/bin/dirname "$path")"
        echo "+ write $3 ($owner, $mode)"
    fi
    /bin/cat > "$path"
    $dry || { /usr/sbin/chown "$owner" "$path" && /bin/chmod "$mode" "$path"; }
}
staged() { printf '%s%s\n' "$stage" "$1"; }

# Service account and group, hidden, without a login shell or password.
if ! /usr/bin/dscl . -read "/Groups/$user" > /dev/null 2>&1; then
    run /usr/bin/dscl . -create "/Groups/$user" PrimaryGroupID "$id_num"
    run /usr/bin/dscl . -create "/Groups/$user" Password '*'
fi
if ! /usr/bin/dscl . -read "/Users/$user" > /dev/null 2>&1; then
    for attr in "UniqueID $id_num" "PrimaryGroupID $id_num" "NFSHomeDirectory $home" \
        "UserShell /usr/bin/false" "IsHidden 1" "Password *"; do
        # shellcheck disable=SC2086 # attribute name and value
        run /usr/bin/dscl . -create "/Users/$user" $attr
    done
    run /usr/bin/dscl . -create "/Users/$user" RealName "Cassy CI runner"
fi
run /usr/bin/install -d -o root -g wheel -m 755 "$root" "$root/bin" "$root/node"
run /usr/bin/install -d -o "$user" -g "$user" -m 755 "$home" "$home/logs" "$home/cargo-target"

# Pinned Node matching the hosted image, and the pinned runner archive.
if [[ "$("$root/node/bin/node" --version 2> /dev/null)" != "$node_version" ]]; then
    run /usr/bin/curl -fsSL -o "$root/node.tar.gz" "https://nodejs.org/dist/$node_version/node-$node_version-darwin-arm64.tar.gz"
    run /bin/sh -c "echo '$node_sha256  $root/node.tar.gz' | /usr/bin/shasum -a 256 -c -"
    run /bin/rm -rf "$root/node"
    run /bin/mkdir "$root/node"
    run /usr/bin/tar -xzf "$root/node.tar.gz" -C "$root/node" --strip-components 1
    run /bin/rm "$root/node.tar.gz"
fi
archive="$home/actions-runner.tar.gz"
if ! echo "$runner_sha256  $archive" | /usr/bin/shasum -a 256 -c - > /dev/null 2>&1; then
    as_ci /usr/bin/curl -fsSL -o "$archive" \
        "https://github.com/actions/runner/releases/download/v$runner_version/actions-runner-osx-arm64-$runner_version.tar.gz"
    run /bin/sh -c "echo '$runner_sha256  $archive' | /usr/bin/shasum -a 256 -c -"
fi

# Hosted Linux steps probe Chromium with ldd; otool -L answers the same
# question here, and lists no "not found" library.
printf '#!/bin/sh\nexec /usr/bin/otool -L "$@"\n' | put root:wheel 755 "$root/bin/ldd"
# Second trust boundary, after the runner is assigned: only this repository's
# trusted events (workflow_call reports its caller's event); never a pull request.
put root:wheel 755 "$root/bin/job-started.sh" <<HOOK
#!/bin/bash
case "\$GITHUB_REPOSITORY:\$GITHUB_EVENT_NAME" in
    $repo:push | $repo:merge_group | $repo:schedule | $repo:workflow_dispatch) exit 0 ;;
esac
echo "cas-mac-runner refuses \$GITHUB_EVENT_NAME from \$GITHUB_REPOSITORY (\$GITHUB_REF)" >&2
exit 1
HOOK
/bin/bash -n "$(staged "$root/bin/job-started.sh")"
# ci.yml's macOS Check sets DEVELOPER_DIR to the hosted image's Xcode path.
[[ -e /Applications/Xcode_26.3.app ]] || run /bin/ln -s /Applications/Xcode-26.3.0.app /Applications/Xcode_26.3.app

host="$(/usr/sbin/scutil --get LocalHostName)"
for n in $(/usr/bin/seq 1 "$slots"); do
    dir="$root/runner-$n" label="$label_prefix-$n"
    plist="/Library/LaunchDaemons/$label.plist"
    run /bin/launchctl bootout "system/$label" 2> /dev/null || true
    if [[ ! -f "$dir/.runner" ]]; then
        run /bin/rm -rf "$dir"
        run /usr/bin/install -d -o "$user" -g "$user" -m 755 "$dir"
        as_ci /usr/bin/tar -xzf "$archive" -C "$dir"
        # The token expands only inside the service account's shell.
        run /usr/bin/sudo -H -u "$user" --preserve-env=RUNNER_TOKEN /usr/bin/env PATH="$PATH" /bin/bash -c \
            'cd "$1" && shift && exec ./config.sh --unattended --replace --token "$RUNNER_TOKEN" "$@" > /dev/null' \
            runner-config "$dir" --url "https://github.com/$repo" --name "$host-cas-mac-ci-$n" \
            --labels cas-mac-runner --work "$home/work-$n"
    fi
    put "$user:$user" 644 "$dir/.path" <<< "$root/bin:$root/node/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"
    put "$user:$user" 644 "$dir/.env" <<ENV
LANG=en_US.UTF-8
HOME=$home
CARGO_TARGET_DIR=$home/cargo-target
SCCACHE_SERVER_PORT=$((4300 + n))
ACTIONS_RUNNER_HOOK_JOB_STARTED=$root/bin/job-started.sh
ENV
    as_ci /bin/cp "$dir/bin/runsvc.sh" "$dir/runsvc.sh"
    put root:wheel 644 "$plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$label</string>
  <key>UserName</key><string>$user</string>
  <key>GroupName</key><string>$user</string>
  <key>ProgramArguments</key><array><string>$dir/runsvc.sh</string></array>
  <key>WorkingDirectory</key><string>$dir</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>ACTIONS_RUNNER_SVC</key><string>1</string>
    <key>HOME</key><string>$home</string>
    <key>PATH</key><string>$PATH</string>
  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ProcessType</key><string>Background</string>
  <key>Nice</key><integer>10</integer>
  <key>LowPriorityIO</key><true/>
  <key>SoftResourceLimits</key><dict><key>NumberOfFiles</key><integer>65536</integer></dict>
  <key>HardResourceLimits</key><dict><key>NumberOfFiles</key><integer>65536</integer></dict>
  <key>StandardOutPath</key><string>$home/logs/runner-$n.log</string>
  <key>StandardErrorPath</key><string>$home/logs/runner-$n.log</string>
</dict>
</plist>
PLIST
    /usr/bin/plutil -lint "$(staged "$plist")" > /dev/null
    run /bin/launchctl bootstrap system "$plist"
done
run /bin/rm -f "$archive"

# Permission check only: list as the service account, never read contents.
login_user="${SUDO_USER:-$(/usr/bin/id -un)}"
owner_home="$(/usr/bin/dscl . -read "/Users/$login_user" NFSHomeDirectory | /usr/bin/awk '{print $2}')"
# dsmemberutil exits 0 either way; only its answer tells membership apart.
staff="$(/usr/bin/dsmemberutil checkmembership -U "$user" -G staff)"
echo "staff group: $staff"
[[ "$staff" == "user is not a member of the group" ]] || fail "$user must stay outside staff"
leaks=0
for path in "$owner_home"/.cas "$owner_home"/.claude* "$owner_home"/.codex* "$owner_home"/.ssh "$owner_home"/Library/Keychains; do
    [[ -e "$path" ]] || continue
    if $dry; then
        as_ci /bin/test -r "$path"
    elif as_ci /bin/test -r "$path" || as_ci /bin/test -x "$path"; then
        echo "READABLE by $user: $path"; leaks=1
    else
        echo "denied to $user: $(as_ci /bin/ls -ld "$path" 2>&1)"
    fi
done
(( leaks == 0 )) || fail "$user can reach the login user's private files"
if $dry; then echo "dry run complete; staged files: $stage"; exit 0; fi
echo "installed $slots slots; check: gh api repos/$repo/actions/runners --jq '.runners[] | [.name, .status] | @tsv'"
