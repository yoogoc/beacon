#!/usr/bin/env bash
set -euo pipefail

arch=${1:-$(uname -m)}
case "$arch" in
    x86_64) digest=f30140a43a0a59e46db21bdefdf749b9e9f2c6946e92afabbacf98b8ae73fb4f ;;
    aarch64) digest=072f17c0895a85c490282fe5395c5007e5fc75da727e553b3b8fb680feb11578 ;;
    *) echo "Unsupported AppImage architecture: $arch" >&2; exit 1 ;;
esac

# cargo-packager 0.11.8 copies this launcher into the AppDir with its cached mode.
tool_dir="${XDG_CACHE_HOME:-$HOME/.cache}/.cargo-packager/AppImage"
mkdir -p "$tool_dir"
cd "$tool_dir"
launcher="AppRun-$arch"
if printf '%s  %s\n' "$digest" "$launcher" | sha256sum -c - >/dev/null 2>&1; then
    chmod 0755 "$launcher"
else
    tmp=$(mktemp ".$launcher.XXXXXX")
    trap 'rm -f "$tmp"' EXIT
    curl --fail --silent --show-error --location --retry 3 \
        "https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/$launcher" -o "$tmp"
    printf '%s  %s\n' "$digest" "$tmp" | sha256sum -c -
    chmod 0755 "$tmp"
    mv -f "$tmp" "$launcher"
fi
