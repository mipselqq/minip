#!/usr/bin/env bash
# Run only on a fresh macOS CI machine. This also provisions the system helper.
set -euo pipefail

tmp=$(mktemp -d)
pid=
trap '
    if [[ -n $pid ]]; then kill "$pid" 2>/dev/null || true; fi
    rm -rf "$tmp"
' EXIT

export HOME="$tmp/clean home"
export CFFIXED_USER_HOME="$HOME"
unset QT_PLUGIN_PATH QT_QPA_PLATFORM_PLUGIN_PATH QML2_IMPORT_PATH QML_IMPORT_PATH DYLD_FRAMEWORK_PATH DYLD_LIBRARY_PATH
mkdir -p "$HOME" "$tmp/bundle"
cp "$1" "$tmp/archive.tar.gz"
tar -xzf "$tmp/archive.tar.gz" -C "$tmp/bundle"
cd "$tmp/bundle"
./install-macos.sh
app="$HOME/Applications/minip.app/Contents"
state="$HOME/Library/Application Support/minip"
install -d -m 700 "$state"
touch "$state/preserved"

# Verify both installation paths and ensure a reinstall cannot replace state.
./install-macos.sh --system
launchctl print system/org.minip.tun >/dev/null
test -S /var/run/org.minip.tun.sock
for tool in minip-tun-helper sing-box; do
    test "$(stat -f '%Su:%Sg:%Lp' "/Library/PrivilegedHelperTools/org.minip.tun/$tool")" = root:wheel:755
done
./install-macos.sh
test -f "$state/preserved"
mv minip.app/Contents/MacOS/minip-backend .
if ./install-macos.sh; then
    echo 'Incomplete archive unexpectedly installed' >&2
    exit 1
fi

cd "$HOME"
rm -rf "$tmp/bundle" "$tmp/archive.tar.gz"
codesign --verify --deep --strict "$HOME/Applications/minip.app"
test -s "$app/Resources/minip.icns"
"$app/Helpers/xray" version
"$app/Helpers/sing-box" version
"$app/Helpers/mihomo" -v

# Exercise the packaged default paths, not a checkout or development override.
python3 - "$app/MacOS/minip-backend" <<'PY'
import json, os, pathlib, plistlib, signal, socket, subprocess, sys
signal.alarm(90)
# Even on a clean machine with a provisioned helper, TUN requires user approval.
with socket.socket(socket.AF_UNIX) as channel:
    channel.settimeout(10)
    channel.connect("/var/run/org.minip.tun.sock")
    assert channel.makefile("rb").readline() == b"failed 127\n"
executable = pathlib.Path(sys.argv[1])
child = subprocess.Popen([executable, "--proxy", "127.0.0.1:0"],
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
def receive():
    return json.loads(child.stdout.readline())

request = 0
events = {}
def send(command, **args):
    global request
    request += 1
    print(json.dumps(dict(command=command, id=request, **args)), file=child.stdin, flush=True)
    while True:
        reply = receive()
        if reply.get("reply") == request:
            assert reply["ok"], reply
            return reply.get("data")
        if reply.get("event") == "operation":
            events[reply["operation"]] = reply

def completed(operation):
    while events.get(operation, {}).get("phase") not in ("completed", "failed", "cancelled"):
        event = receive()
        if event.get("event") == "operation":
            events[event["operation"]] = event
    assert events[operation]["phase"] == "completed", events[operation]

assert receive()["protocol"] == 1
send("import_text", name="Local test", text="socks5://127.0.0.1:1#Loopback")
snapshot = send("snapshot")
settings = snapshot["settings"]
profile = snapshot["profiles"][0]["id"]
settings["probes"] = [{"url":"https://127.0.0.1:1/", "expect":{"type":"ip"}}]
settings["autostart"] = True
for core in ["xray", "sing_box", "mihomo"]:
    settings["preferred_core"] = core
    send("apply_settings", settings=settings)
    completed(send("connect", profile=profile, mode="proxy")["operation"])
    active = send("snapshot")["connection"]["active"]
    assert active["core"] == core and active["proxy"].startswith("127.0.0.1:"), active
    send("disconnect")
agent = pathlib.Path(os.environ["HOME"]) / "Library/LaunchAgents/org.minip.login.plist"
args = plistlib.loads(agent.read_bytes())["ProgramArguments"]
assert pathlib.Path(args[0]).samefile(executable.with_name("minip")) and args[1:] == ["--tray"]
send("quit")
assert child.wait(timeout=10) == 0
PY

"$app/MacOS/minip" >"$tmp/startup.log" 2>&1 &
pid=$!
for ((attempt=0; attempt<150; attempt++)); do
    if backend=$(pgrep -P "$pid" -x minip-backend) && pgrep -P "$backend" -x minip-network >/dev/null; then
        "$app/MacOS/minip" --tray || { cat "$tmp/startup.log" >&2; exit 1; }
        sleep 1
        kill -0 "$pid" "$backend" || { cat "$tmp/startup.log" >&2; exit 1; }
        /usr/sbin/lsof -p "$pid" > "$tmp/loaded"
        grep -F "$app/Frameworks/QtQuick.framework/" "$tmp/loaded"
        grep -F "$app/PlugIns/platforms/libqcocoa.dylib" "$tmp/loaded"
        exit 0
    fi
    if ! kill -0 "$pid" 2>/dev/null; then break; fi
    sleep 0.1
done
cat "$tmp/startup.log" >&2
exit 1
