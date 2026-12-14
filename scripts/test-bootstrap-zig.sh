#!/usr/bin/env bash
# Fixture for scripts/bootstrap-zig.sh. An archive is extracted or run only
# after it matches its pinned SHA-256, and a verified archive is reused without
# a download. curl is a stub: no network, no real Zig.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
script="$repo_root/scripts/bootstrap-zig.sh"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/test-bootstrap-zig.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

fail() {
    printf 'FAIL %s\n' "$1" >&2
    exit 1
}

sha256() {
    local sum
    if command -v sha256sum >/dev/null 2>&1; then sum=$(sha256sum "$1"); else sum=$(shasum -a 256 "$1"); fi
    printf '%s\n' "${sum%% *}"
}

version="$(sed -n 's/^ZIG_VERSION="\(.*\)"$/\1/p' "$script")"
arch="$(uname -m)"
[[ "$arch" != arm64 ]] || arch=aarch64
os="$(uname -s | tr '[:upper:]' '[:lower:]')"
[[ "$os" != darwin ]] || os=macos
name="zig-$arch-$os-$version"

# Two archives with the release layout. Each "zig" records that it ran; only
# the genuine one may ever do so.
ran="$tmp/ran"
make_archive() {
    mkdir -p "$tmp/$1/$name"
    printf '#!/bin/sh\necho %s >>"%s"\necho %s\n' "$1" "$ran" "$version" >"$tmp/$1/$name/zig"
    chmod 0755 "$tmp/$1/$name/zig"
    tar -cf - -C "$tmp/$1" "$name" | xz -c >"$tmp/$1.tar.xz"
}
make_archive genuine
make_archive tampered

# The script under test, with its four pins moved to the genuine fixture.
pinned="$tmp/bootstrap-zig.sh"
sed -E "s/[0-9a-f]{64}/$(sha256 "$tmp/genuine.tar.xz")/" "$script" >"$pinned"
chmod 0755 "$pinned"
[[ "$(grep -c "$(sha256 "$tmp/genuine.tar.xz")" "$pinned")" == 4 ]] || fail 'expected four pinned digests to repin'

mkdir "$tmp/bin"
cat >"$tmp/bin/curl" <<'EOF'
#!/usr/bin/env bash
echo download >>"$FIXTURE_DOWNLOADS"
while (($#)); do
    if [[ "$1" == -o ]]; then cp "$FIXTURE_ORIGIN" "$2"; fi
    shift
done
EOF
chmod 0755 "$tmp/bin/curl"

cache="$tmp/cache"
downloads="$tmp/downloads"
fresh_checkout() {
    rm -rf "$tmp/work"
    mkdir "$tmp/work"
}
# bootstrap <script> <origin archive>: the current checkout, the shared cache.
bootstrap() {
    (cd "$tmp/work" && PATH="$tmp/bin:$PATH" CAS_ZIG_ARCHIVE_CACHE="$cache" \
        FIXTURE_DOWNLOADS="$downloads" FIXTURE_ORIGIN="$2" "$1") >"$tmp/log" 2>&1
}
download_count() { wc -l <"$downloads" | tr -d ' '; }
installed_version() { "$tmp/work/.context/zig/zig" version; }

# The real pins reject a download that is not the Zig release.
fresh_checkout
if bootstrap "$script" "$tmp/tampered.tar.xz"; then
    fail 'real pins accepted a tampered download'
fi
grep -q 'does not match pinned SHA-256' "$tmp/log" || fail 'tampered download was not reported'
[[ ! -e "$tmp/work/.context/zig/zig" && ! -e "$ran" ]] || fail 'tampered download was installed or run'
[[ -z "$(ls -A "$cache")" ]] || fail 'tampered download was left in the cache'
printf 'PASS a download that fails its pinned SHA-256 is neither cached, installed nor run\n'

# Miss: one download, verified, installed.
bootstrap "$pinned" "$tmp/genuine.tar.xz" || fail "cache miss failed: $(cat "$tmp/log")"
[[ "$(installed_version)" == "$version" && "$(download_count)" == 2 ]] || fail 'cache miss did not install from one download'
printf 'PASS cache miss downloads, verifies and installs Zig %s\n' "$version"

# Hit: replace a pre-existing executable without running it or contacting the origin.
marker="$tmp/pre-existing-ran"
printf '#!/bin/sh\ntouch "%s"\necho %s\n' "$marker" "$version" >"$tmp/work/.context/zig/zig"
chmod 0755 "$tmp/work/.context/zig/zig"
bootstrap "$pinned" /nonexistent || fail "cache hit failed: $(cat "$tmp/log")"
[[ ! -e "$marker" ]] || fail 'pre-existing Zig was run'
cmp -s "$tmp/genuine/$name/zig" "$tmp/work/.context/zig/zig" || fail 'pre-existing Zig was not replaced by the cached archive'
[[ "$(installed_version)" == "$version" && "$(download_count)" == 2 ]] || fail 'cache hit did not install Zig without a download'
printf 'PASS cache hit replaces pre-existing Zig without running it or downloading again\n'

# Corruption: a cached archive that fails its pin is replaced, never run.
fresh_checkout
cp "$tmp/tampered.tar.xz" "$cache/$name.tar.xz"
: >"$ran"
bootstrap "$pinned" "$tmp/genuine.tar.xz" || fail "corrupt cache entry was not recovered: $(cat "$tmp/log")"
[[ "$(installed_version)" == "$version" && "$(download_count)" == 3 ]] || fail 'corrupt cache entry was not replaced by one download'
! grep -q tampered "$ran" || fail 'corrupt cache entry was run'
[[ "$(sha256 "$cache/$name.tar.xz")" == "$(sha256 "$tmp/genuine.tar.xz")" ]] || fail 'cache still holds the corrupt archive'
printf 'PASS corrupt cache entry is replaced by a verified download before anything runs\n'
