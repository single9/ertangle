#!/bin/sh
# ertangle one-line installer
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/single9/ertangle/main/install.sh | sh
# Optional env vars:
#   VERSION=v1.7.0   Install a specific release tag (default: latest)
#   BINDIR=...       Install directory (default: ~/.local/bin)
#   ERTANGLE_REQUIRE_SHA256=1
#                    Fail when no SHA-256 tool is found (default: warn and go on)

set -eu

REPO="single9/ertangle"
BINDIR="${BINDIR:-${HOME}/.local/bin}"
VERSION="${VERSION:-latest}"
REQUIRE_SHA256="${ERTANGLE_REQUIRE_SHA256:-}"
tmpdir=""
tmpbin=""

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
        curl -fsSL "$url" -o "$dest" --connect-timeout 20 --speed-limit 1 --speed-time 60
    elif command -v wget >/dev/null 2>&1; then
        wget -q -T 60 -O "$dest" "$url"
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
    elif [ "$REQUIRE_SHA256" = "1" ]; then
        err "sha256sum/shasum not found; cannot verify the download"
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

cleanup() {
    if [ -n "$tmpdir" ]; then rm -rf "$tmpdir"; fi
    if [ -n "$tmpbin" ]; then rm -f "$tmpbin"; fi
}

# Links ert to ertangle unless something else already uses that name.
link_alias() {
    ert="${BINDIR}/ert"
    if [ ! -e "$ert" ] && [ ! -L "$ert" ]; then
        ln -s ertangle "$ert"
        return
    fi
    if [ -L "$ert" ]; then
        case "$(readlink "$ert")" in
            ertangle|"${BINDIR}/ertangle") return 0 ;;
        esac
    fi
    say "Note: ${ert} is not a link to ertangle; left as is."
    return 1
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
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM

    archive="${tmpdir}/${asset}.tar.gz"
    checksum="${tmpdir}/${asset}.tar.gz.sha256"

    say "Downloading ${asset} (${VERSION})..."
    download "${base_url}/${asset}.tar.gz" "$archive"
    download "${base_url}/${asset}.tar.gz.sha256" "$checksum"

    verify_sha256 "$archive" "$checksum"

    tar -xzf "$archive" -C "$tmpdir"
    [ -f "${tmpdir}/${asset}" ] || err "expected binary ${asset} not found in archive"

    mkdir -p "$BINDIR"
    [ ! -d "${BINDIR}/ertangle" ] || err "${BINDIR}/ertangle is a directory"
    # Written next to the target and renamed over it, so a failure leaves the old binary whole.
    tmpbin="$(mktemp "${BINDIR}/.ertangle.XXXXXX")" || err "cannot write to ${BINDIR}"
    cp "${tmpdir}/${asset}" "$tmpbin"
    chmod 755 "$tmpbin"
    # For example a libc older than the one the release was built against.
    "$tmpbin" --version >/dev/null || err "the downloaded binary does not run on this system; nothing was changed"
    mv -f "$tmpbin" "${BINDIR}/ertangle"
    tmpbin=""

    if link_alias; then
        say "Installed ertangle to ${BINDIR}/ertangle (alias: ${BINDIR}/ert)"
    else
        say "Installed ertangle to ${BINDIR}/ertangle"
    fi
    "${BINDIR}/ertangle" --version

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
