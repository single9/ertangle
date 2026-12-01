#!/bin/sh
# ertangle one-line installer
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/single9/ertangle/main/install.sh | sh
# Optional env vars:
#   VERSION=v1.7.0   Install a specific release tag (default: latest)
#   BINDIR=...       Install directory (default: ~/.local/bin)

set -eu

REPO="single9/ertangle"
BINDIR="${BINDIR:-${HOME}/.local/bin}"
VERSION="${VERSION:-latest}"

say() {
    printf '%s\n' "$*"
}

err() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

need_cmd() {
    command -v "$1" >/dev/null 2>&1 || err "required command not found: $1"
}

download() {
    url="$1"
    dest="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$url" -o "$dest"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$dest" "$url"
    else
        err "either curl or wget is required to download ertangle"
    fi
}

verify_sha256() {
    archive="$1"
    checksum_file="$2"
    expected="$(awk '{print $1}' "$checksum_file")"
    [ -n "$expected" ] || err "invalid checksum file"
    if command -v sha256sum >/dev/null 2>&1; then
        actual="$(sha256sum "$archive" | awk '{print $1}')"
    elif command -v shasum >/dev/null 2>&1; then
        actual="$(shasum -a 256 "$archive" | awk '{print $1}')"
    else
        say "warning: sha256sum/shasum not found; skipping checksum verification"
        return 0
    fi
    if [ "$actual" != "$expected" ]; then
        err "checksum mismatch: expected ${expected}, got ${actual}"
    fi
}

detect_asset() {
    os="$(uname -s)"
    arch="$(uname -m)"

    case "$os" in
        Linux)  os_part="linux" ;;
        Darwin) os_part="macos" ;;
        *)      err "unsupported operating system: $os" ;;
    esac

    case "$arch" in
        x86_64|amd64)   arch_part="x86_64" ;;
        aarch64|arm64)  arch_part="arm64" ;;
        *)              err "unsupported architecture: $arch" ;;
    esac

    printf 'ertangle-%s-%s' "$os_part" "$arch_part"
}

main() {
    need_cmd tar
    need_cmd uname

    asset="$(detect_asset)"

    if [ "$VERSION" = "latest" ]; then
        base_url="https://github.com/${REPO}/releases/latest/download"
    else
        case "$VERSION" in
            v*) tag="$VERSION" ;;
            *)  tag="v${VERSION}" ;;
        esac
        base_url="https://github.com/${REPO}/releases/download/${tag}"
    fi

    tmpdir="$(mktemp -d)"
    trap 'rm -rf "$tmpdir"' EXIT

    archive="${tmpdir}/${asset}.tar.gz"
    checksum="${tmpdir}/${asset}.tar.gz.sha256"

    say "Downloading ${asset} (${VERSION})..."
    download "${base_url}/${asset}.tar.gz" "$archive"
    download "${base_url}/${asset}.tar.gz.sha256" "$checksum"

    verify_sha256 "$archive" "$checksum"

    tar -xzf "$archive" -C "$tmpdir"
    [ -f "${tmpdir}/${asset}" ] || err "expected binary ${asset} not found in archive"

    mkdir -p "$BINDIR"
    if command -v install >/dev/null 2>&1; then
        install -m 755 "${tmpdir}/${asset}" "${BINDIR}/ertangle"
    else
        cp "${tmpdir}/${asset}" "${BINDIR}/ertangle"
        chmod 755 "${BINDIR}/ertangle"
    fi
    ln -sf ertangle "${BINDIR}/ert"

    say "Installed ertangle to ${BINDIR}/ertangle (alias: ${BINDIR}/ert)"
    if "${BINDIR}/ertangle" --version >/dev/null 2>&1; then
        "${BINDIR}/ertangle" --version
    fi

    case ":${PATH}:" in
        *":${BINDIR}:"*) ;;
        *)
            say ""
            say "Note: ${BINDIR} is not in your PATH. Add it to your shell profile:"
            say "  export PATH=\"${BINDIR}:\$PATH\""
            ;;
    esac
}

main "$@"
