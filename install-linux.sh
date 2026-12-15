#!/bin/sh
set -eu

usage() {
    printf 'Usage: %s [--system | --archive PATH]\n' "${0##*/}"
    printf '%s\n' 'Install a prebuilt bundle or build from the source checkout.' \
        'Update existing system TUN components when the bundle includes them and they differ.' \
        'Use --system to install the application and TUN components system-wide.' \
        'Use --archive PATH to build an installable Linux archive without installing.' \
        'Set MINIP_CORE_DIR to use local xray, sing-box and mihomo binaries for a source build.'
}

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

require_commands() {
    for command_name do
        command -v "$command_name" >/dev/null 2>&1 || fail "Required command: $command_name"
    done
}

build_bundle() {
    flock 9
    install -d "$bundle/share"
    . "$source/packaging/cores.sh"
    prepare_cores "$bundle/bin/cores" "Linux-$(uname -m)"

    printf '%s\n' 'Checking source build with the persistent Cargo and CMake caches'
    cargo build --manifest-path "$source/Cargo.toml" --locked --release --target-dir "$build/rust"
    cmake -S "$source/frontend" -B "$build/qt" -DCMAKE_BUILD_TYPE=Release
    cmake --build "$build/qt" --parallel
    wait_for_cores
    cmake --install "$build/qt" --prefix "$bundle"
    install -m 755 "$build/rust/release/minip-backend" "$build/rust/release/minip-tun-helper" "$bundle/bin/"
    install -m 644 "$source/packaging/minip.svg" "$source/linux/org.minip.tun.policy" "$bundle/share/"
    install -m 755 "$source/install-linux.sh" "$bundle/"
}

missing_bundle_file() {
    if [ "${1-}" = --system ]; then
        set -- bin/minip-tun-helper share/org.minip.tun.policy
    else
        set --
    fi
    for path in bin/minip bin/minip-backend bin/cores/xray bin/cores/sing-box \
                bin/cores/mihomo share/minip.svg "$@"; do
        if [ ! -f "$bundle/$path" ] || [ ! -s "$bundle/$path" ]; then
            printf '%s\n' "$path"
            return
        fi
    done
}

install_tun() {
    "$@" install -D -m 755 "$bundle/bin/cores/sing-box" "$system_app_dir/cores/sing-box"
    "$@" install -D -m 644 "$bundle/share/org.minip.tun.policy" "$system_tun_policy"
    "$@" install -D -m 755 "$bundle/bin/minip-tun-helper" "$system_app_dir/minip-tun-helper"
}

refresh_installed_tun() {
    [ -f "$system_app_dir/minip-tun-helper" ] || return 0
    if [ ! -s "$bundle/bin/minip-tun-helper" ] || [ ! -s "$bundle/share/org.minip.tun.policy" ]; then
        printf '%s\n' 'The bundle lacks TUN components. The installed TUN helper will stay on its current version.' >&2
        return 0
    fi
    if cmp -s "$bundle/bin/minip-tun-helper" "$system_app_dir/minip-tun-helper" &&
        cmp -s "$bundle/bin/cores/sing-box" "$system_app_dir/cores/sing-box" &&
        cmp -s "$bundle/share/org.minip.tun.policy" "$system_tun_policy"; then
        return 0
    fi
    printf '%s\n' 'Updating the installed system TUN components'
    if [ "$(id -u)" -eq 0 ]; then
        install_tun
    else
        require_commands sudo
        install_tun sudo --
    fi
}

bundle=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
system_app_dir=/usr/libexec/minip
system_tun_policy=/usr/share/polkit-1/actions/org.minip.tun.policy
archive_path=
if [ "${1-}" = --archive ]; then
    [ "$#" -eq 2 ] && [ -n "$2" ] || fail 'Usage: --archive PATH'
    archive_path=$2
    shift 2
elif [ "$#" -gt 1 ]; then
    usage >&2
    exit 2
fi
case ${1-} in
    "")
        prefix=$HOME/.local
        app_dir=$prefix/lib/minip
        data_dir=${XDG_DATA_HOME:-$prefix/share}
        launch='exec "$HOME/.local/lib/minip/minip" "$@"'
        ;;
    --system)
        prefix=/usr/local
        app_dir=$system_app_dir
        data_dir=$prefix/share
        launch='exec /usr/libexec/minip/minip "$@"'
        ;;
    -h|--help)
        usage
        exit 0
        ;;
    *)
        usage >&2
        exit 2
        ;;
esac

work=
archive_tmp=
core_pids=
launcher=
entry=
autostart_entry=
cleanup() {
    for pid in $core_pids; do
        kill "$pid" 2>/dev/null || :
    done
    wait
    [ -z "$archive_tmp" ] || rm -f -- "$archive_tmp"
    [ -z "$launcher" ] || rm -f -- "$launcher"
    [ -z "$entry" ] || rm -f -- "$entry"
    [ -z "$autostart_entry" ] || rm -f -- "$autostart_entry"
    [ -z "$work" ] || rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

missing=$(missing_bundle_file "$@")
if [ -n "$archive_path" ] || [ -n "$missing" ]; then
    source=$bundle
    if [ ! -f "$source/Cargo.toml" ] || [ ! -f "$source/frontend/CMakeLists.txt" ]; then
        [ -z "$archive_path" ] || fail '--archive requires the source checkout'
        fail "Missing archive file $missing. Run the installer from a complete bundle or the source checkout."
    fi
    require_commands cargo cmake flock sha256sum
    cache=${XDG_CACHE_HOME:-$HOME/.cache}/minip/install
    build_key=$(printf '%s\n' "$source" "$(uname -m)" "${CMAKE_GENERATOR:-}" "${CC:-}" "${CXX:-}" | sha256sum)
    build=$cache/build/${build_key%% *}
    install -d -m 700 "$cache" "$build"
    work=$(mktemp -d)
    bundle=$work/bundle
    build_bundle 9>"$cache/build.lock"
    if [ -n "$archive_path" ]; then
        require_commands tar gzip
        missing=$(missing_bundle_file --system)
        [ -z "$missing" ] || fail "Source build did not produce $missing"
        archive_tmp=$(mktemp -- "$(dirname -- "$archive_path")/.minip-archive.XXXXXX")
        tar -czf "$archive_tmp" -C "$bundle" bin share install-linux.sh
        chmod 644 "$archive_tmp"
        mv -fT -- "$archive_tmp" "$archive_path"
        archive_tmp=
        printf 'Wrote Linux archive to %s\n' "$archive_path"
        exit 0
    fi
    missing=$(missing_bundle_file "$@")
    [ -z "$missing" ] || fail "Source build did not produce $missing"
fi
if [ "${1-}" = --system ] && [ "$(id -u)" -ne 0 ]; then
    require_commands sudo
    sudo -- "$bundle/install-linux.sh" --system
    exit
fi
if [ "${1-}" != --system ]; then
    refresh_installed_tun
fi

install -d "$app_dir/cores" "$prefix/bin" "$data_dir/applications" \
    "$data_dir/icons/hicolor/scalable/apps"
install -m 755 "$bundle/bin/minip" "$bundle/bin/minip-backend" "$app_dir/"
install -m 755 "$bundle/bin/cores/xray" "$bundle/bin/cores/mihomo" "$app_dir/cores/"
if [ "${1-}" = --system ]; then
    install_tun
else
    install -m 755 "$bundle/bin/cores/sing-box" "$app_dir/cores/"
fi
install -m 644 "$bundle/share/minip.svg" "$data_dir/icons/hicolor/scalable/apps/minip.svg"

launcher=$(mktemp "$prefix/bin/.minip.XXXXXX")
entry=$(mktemp "$data_dir/applications/.minip.XXXXXX")
printf '#!/bin/sh\n%s\n' "$launch" > "$launcher"
chmod 755 "$launcher"
mv -fT "$launcher" "$prefix/bin/minip"
cat > "$entry" <<EOF
[Desktop Entry]
Type=Application
Name=minip
Comment=VPN and proxy client
Exec="$prefix/bin/minip"
Icon=minip
Terminal=false
Categories=Network;
EOF
install -m 644 "$entry" "$data_dir/applications/minip.desktop"

# Migrate entries from older user-local installs before the next login.
if [ "${1-}" != --system ]; then
    case ${XDG_CONFIG_HOME:-} in
        /*) config_dir=$XDG_CONFIG_HOME ;;
        *) config_dir=$HOME/.config ;;
    esac
    autostart=$config_dir/autostart/minip.desktop
    if cmp -s "$autostart" - <<'EOF'
[Desktop Entry]
Type=Application
Name=minip
Exec=minip --tray
Icon=minip
EOF
    then
        autostart_entry=$(mktemp "$config_dir/autostart/.minip.XXXXXX")
        sed '/^Exec=/s/$/ --tray/' "$entry" > "$autostart_entry"
        mv -fT "$autostart_entry" "$autostart"
        autostart_entry=
    fi
fi

printf 'Installed minip at %s\n' "$prefix/bin/minip"
