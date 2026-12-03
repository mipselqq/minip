#!/usr/bin/env bash
set -euo pipefail

tmp=$(mktemp -d)
pid=
cleanup() {
    if [[ -n $pid ]]; then kill "$pid" 2>/dev/null || true; fi
    rm -rf -- "$tmp"
}
trap cleanup EXIT

export HOME="$tmp/home"
export XDG_DATA_HOME="$HOME/.local/share"
export XDG_CONFIG_HOME="$HOME/.config"
export XDG_CACHE_HOME="$HOME/.cache"
export XDG_STATE_HOME="$HOME/.local/state"
export XDG_RUNTIME_DIR="$tmp/run"
export QT_QPA_PLATFORM=offscreen QT_QUICK_BACKEND=software QT_QUICK_CONTROLS_STYLE=Fusion
mkdir -p "$HOME" "$tmp/bundle"
install -d -m 700 "$XDG_RUNTIME_DIR"
cp "$1" "$tmp/bundle.tar.gz"
tar -xzf "$tmp/bundle.tar.gz" -C "$tmp/bundle"
(cd "$tmp/bundle" && ./install-linux.sh)
rm -rf -- "$tmp/bundle" "$tmp/bundle.tar.gz"

desktop="$XDG_DATA_HOME/applications/minip.desktop"
desktop-file-validate "$desktop"
grep -Fxq 'Icon=minip' "$desktop"
test -s "$XDG_DATA_HOME/icons/hicolor/scalable/apps/minip.svg"
cores="$HOME/.local/lib/minip/cores"
"$cores/xray" version
"$cores/sing-box" version
"$cores/mihomo" -v

# The GUI starts its backend only after the root QML component has loaded.
cd "$HOME"
if ! gio launch "$desktop" >"$tmp/startup.log" 2>&1; then
    cat "$tmp/startup.log" >&2
    exit 1
fi
for ((attempt=0; attempt<100; attempt++)); do
    if [[ -s $XDG_RUNTIME_DIR/minip.lock ]]; then
        read -r pid < "$XDG_RUNTIME_DIR/minip.lock" || true
    fi
    if [[ $pid =~ ^[0-9]+$ ]] && pgrep -P "$pid" -x minip-backend >/dev/null; then
        exit 0
    fi
    sleep 0.1
done
cat "$tmp/startup.log" >&2
exit 1
