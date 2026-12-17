#!/bin/sh
# Install a prebuilt dlm binary from GitHub Releases.
#
#   curl -fsSL https://raw.githubusercontent.com/wrkean/dlm/main/install.sh | sh
#
# Environment:
#   DLM_VERSION       release version to install (default: latest, e.g. 0.1.0)
#   DLM_INSTALL_DIR   where to put the binary (default: $HOME/.local/bin)
set -eu

REPO="wrkean/dlm"
BIN="dlm"
INSTALL_DIR="${DLM_INSTALL_DIR:-$HOME/.local/bin}"

err() {
    echo "error: $*" >&2
    exit 1
}

need() {
    command -v "$1" >/dev/null 2>&1 || err "$1 is required but was not found"
}

need curl
need tar

os="$(uname -s)"
arch="$(uname -m)"

case "$os" in
    Linux) os_suffix="unknown-linux-gnu" ;;
    Darwin) os_suffix="apple-darwin" ;;
    *)
        err "unsupported operating system: $os (on Windows, download the .zip from https://github.com/$REPO/releases)"
        ;;
esac

case "$arch" in
    x86_64|amd64) arch_prefix="x86_64" ;;
    arm64|aarch64) arch_prefix="aarch64" ;;
    *) err "unsupported architecture: $arch" ;;
esac

target="${arch_prefix}-${os_suffix}"

version="${DLM_VERSION:-}"
version="${version#v}"
if [ -z "$version" ]; then
    version="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" \
        | sed -n 's/.*"tag_name": *"v\{0,1\}\([^"]*\)".*/\1/p')"
    [ -n "$version" ] || err "could not determine the latest version; set DLM_VERSION to install a specific release"
fi

name="${BIN}-v${version}-${target}"
url="https://github.com/${REPO}/releases/download/v${version}/${name}.tar.gz"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT INT TERM

echo "Downloading ${name}..."
curl -fsSL "$url" -o "$tmp/${name}.tar.gz" \
    || err "download failed: $url (no prebuilt binary for this platform?)"

if curl -fsSL "https://github.com/${REPO}/releases/download/v${version}/SHA256SUMS" -o "$tmp/SHA256SUMS" 2>/dev/null; then
    expected="$(sed -n "s/^\([0-9a-f]*\)  ${name}\.tar\.gz$/\1/p" "$tmp/SHA256SUMS")"
    if [ -n "$expected" ]; then
        if command -v sha256sum >/dev/null 2>&1; then
            actual="$(sha256sum "$tmp/${name}.tar.gz" | cut -d' ' -f1)"
        elif command -v shasum >/dev/null 2>&1; then
            actual="$(shasum -a 256 "$tmp/${name}.tar.gz" | cut -d' ' -f1)"
        else
            actual=""
        fi
        if [ -n "$actual" ] && [ "$actual" != "$expected" ]; then
            err "checksum mismatch for ${name}.tar.gz"
        fi
    fi
fi

tar -xzf "$tmp/${name}.tar.gz" -C "$tmp"
mkdir -p "$INSTALL_DIR"
install -m 755 "$tmp/$BIN" "$INSTALL_DIR/$BIN"

echo "Installed ${BIN} v${version} to ${INSTALL_DIR}/${BIN}"
case ":${PATH}:" in
    *":${INSTALL_DIR}:"*) ;;
    *) echo "Add ${INSTALL_DIR} to your PATH, e.g.: export PATH=\"${INSTALL_DIR}:\$PATH\"" ;;
esac
