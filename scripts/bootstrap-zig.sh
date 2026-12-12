#!/bin/bash
#
# Bootstrap script for installing Zig compiler
#
# This script installs the pinned Zig release to .context/zig/ for building
# libghostty-vt. The release archive is kept in a per-user cache and checked
# against the SHA-256 pinned below on every use, before anything is extracted
# or run; a missing or mismatching archive is downloaded again.
#
# Usage: ./scripts/bootstrap-zig.sh
#   CAS_ZIG_ARCHIVE_CACHE  archive cache directory (default ~/.cache/cassy/zig)

set -euo pipefail

ZIG_VERSION="0.15.2"
INSTALL_DIR=".context/zig"

# Detect platform
OS=$(uname -s | tr '[:upper:]' '[:lower:]')
ARCH=$(uname -m)

case "$ARCH" in
    x86_64)
        ARCH="x86_64"
        ;;
    arm64|aarch64)
        ARCH="aarch64"
        ;;
    *)
        echo "Unsupported architecture: $ARCH"
        exit 1
        ;;
esac

case "$OS" in
    darwin)
        OS="macos"
        ;;
    linux)
        OS="linux"
        ;;
    *)
        echo "Unsupported OS: $OS"
        exit 1
        ;;
esac

# Zig uses arch-os order in filenames
ARCHIVE_NAME="zig-${ARCH}-${OS}-${ZIG_VERSION}"
DOWNLOAD_URL="https://ziglang.org/download/${ZIG_VERSION}/${ARCHIVE_NAME}.tar.xz"

# "shasum" of each archive in https://ziglang.org/download/index.json. A
# version bump has no pin until its digests are added here.
case "$ARCHIVE_NAME" in
    zig-x86_64-linux-0.15.2)
        ARCHIVE_SHA256="02aa270f183da276e5b5920b1dac44a63f1a49e55050ebde3aecc9eb82f93239"
        ;;
    zig-aarch64-linux-0.15.2)
        ARCHIVE_SHA256="958ed7d1e00d0ea76590d27666efbf7a932281b3d7ba0c6b01b0ff26498f667f"
        ;;
    zig-x86_64-macos-0.15.2)
        ARCHIVE_SHA256="375b6909fc1495d16fc2c7db9538f707456bfc3373b14ee83fdd3e22b3d43f7f"
        ;;
    zig-aarch64-macos-0.15.2)
        ARCHIVE_SHA256="3cc2bab367e185cdfb27501c4b30b1b0653c28d9f73df8dc91488e66ece5fa6b"
        ;;
    *)
        echo "No pinned SHA-256 for $ARCHIVE_NAME"
        exit 1
        ;;
esac

# True only for an existing file whose SHA-256 is the pinned one.
verified() {
    local actual
    [ -f "$1" ] || return 1
    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum "$1")
    else
        actual=$(shasum -a 256 "$1")
    fi
    [ "${actual%% *}" = "$ARCHIVE_SHA256" ]
}

echo "=== Zig Bootstrap ==="
echo "Version: $ZIG_VERSION"
echo "Platform: $OS-$ARCH"
echo "Install directory: $INSTALL_DIR"
echo ""

# Check if already installed
if [ -x "$INSTALL_DIR/zig" ]; then
    INSTALLED_VERSION=$("$INSTALL_DIR/zig" version 2>/dev/null || echo "unknown")
    if [ "$INSTALLED_VERSION" = "$ZIG_VERSION" ]; then
        echo "Zig $ZIG_VERSION already installed at $INSTALL_DIR/zig"
        exit 0
    else
        echo "Upgrading from $INSTALLED_VERSION to $ZIG_VERSION"
    fi
fi

# Create install directory
mkdir -p "$INSTALL_DIR"

TEMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/bootstrap-zig.XXXXXX")
PARTIAL=""
trap 'rm -rf -- "$TEMP_DIR" ${PARTIAL:+"$PARTIAL"}' EXIT

# Without a writable cache the archive lives only for this run.
CACHE_DIR="${CAS_ZIG_ARCHIVE_CACHE:-${HOME:+$HOME/.cache/cassy/zig}}"
if [ -z "$CACHE_DIR" ] || ! mkdir -p "$CACHE_DIR" 2>/dev/null || [ ! -w "$CACHE_DIR" ]; then
    CACHE_DIR="$TEMP_DIR"
fi
ARCHIVE="$CACHE_DIR/$ARCHIVE_NAME.tar.xz"

if verified "$ARCHIVE"; then
    echo "Using verified archive $ARCHIVE"
else
    if [ -e "$ARCHIVE" ]; then
        echo "Cached archive $ARCHIVE does not match its pinned SHA-256; replacing it"
    fi
    # Runner slots share this cache: publish only a verified archive, by rename.
    PARTIAL="$ARCHIVE.partial.$$"
    echo "Downloading $DOWNLOAD_URL..."
    curl --fail --location --retry 3 --retry-all-errors --progress-bar "$DOWNLOAD_URL" -o "$PARTIAL"
    if ! verified "$PARTIAL"; then
        echo "ERROR: $DOWNLOAD_URL does not match pinned SHA-256 $ARCHIVE_SHA256"
        exit 1
    fi
    mv -f "$PARTIAL" "$ARCHIVE"
fi

# Extract (use xz + tar since macOS tar doesn't support .tar.xz natively)
echo "Extracting..."
xz -dc "$ARCHIVE" | tar -xf - -C "$TEMP_DIR"

# Install
echo "Installing to $INSTALL_DIR..."
rm -rf "$INSTALL_DIR"/*
mv "$TEMP_DIR/$ARCHIVE_NAME"/* "$INSTALL_DIR/"

# Verify
if [ -x "$INSTALL_DIR/zig" ] && [ "$("$INSTALL_DIR/zig" version)" = "$ZIG_VERSION" ]; then
    echo ""
    echo "=== Installation Complete ==="
    echo "Zig installed at: $INSTALL_DIR/zig"
    echo "Version: $($INSTALL_DIR/zig version)"
    echo ""
    echo "Add to your PATH or set ZIG environment variable:"
    echo "  export ZIG=$(pwd)/$INSTALL_DIR/zig"
else
    echo "ERROR: Installation failed"
    exit 1
fi
