#!/bin/sh
set -eu

usage() {
    printf 'Usage: %s [--system | --archive PATH]\n' "${0##*/}"
    printf '%s\n' 'Install minip.app from a bundle or build it from source.' \
        'Default: install to ~/Applications and refresh previously installed TUN components.' \
        'Use --system to install to /Applications and provision TUN with administrator access.' \
        'Use --archive PATH to create an installable tar.gz from source without installing.' \
        'Set MINIP_CORE_DIR to use local xray, sing-box and mihomo binaries for a source build.'
}

fail() { printf '%s\n' "$*" >&2; exit 1; }

require_commands() {
    for name do
        command -v "$name" >/dev/null 2>&1 || fail "Required command: $name"
    done
}

build_bundle() {
    require_commands cargo xcrun iconutil shasum cmake macdeployqt
    . "$source/packaging/cores.sh"
    arch=$(uname -m)
    cache="$HOME/Library/Caches/org.minip.desktop/install/$arch"
    build_key=$(printf '%s\n' "$source" | shasum -a 256)
    build="$cache/build/${build_key%% *}"
    install -d -m 700 "$cache" "$build"
    install -d "$app/MacOS" "$app/Resources" "$work/minip.iconset"
    prepare_cores "$work/cores" "Darwin-$arch"

    export MACOSX_DEPLOYMENT_TARGET=14.0
    # CI restores only products with an exact source and toolchain cache key.
    # Local installs always let Cargo and CMake check their incremental builds.
    products=${MINIP_MACOS_PRODUCTS:-"$work/products"}
    install -d "$products"
    if [ ! -x "$products/minip-backend" ] || [ ! -x "$products/minip-tun-helper" ]; then
        rust=${CARGO_TARGET_DIR:-"$build/rust"}
        cargo build --manifest-path "$source/Cargo.toml" --locked --release --target-dir "$rust" &
        rust_pid=$!
    fi
    qt_tests=${MINIP_MACOS_QT_TESTS:-OFF}
    if [ ! -x "$products/minip" ] || { [ "$qt_tests" = ON ] && [ ! -x "$products/minip_frontend_test" ]; }; then
        cmake -S "$source/frontend" -B "$build/qt" -DCMAKE_BUILD_TYPE=Release \
            -DCMAKE_OSX_ARCHITECTURES="$arch" -DMINIP_FRONTEND_TESTS="$qt_tests"
        cmake --build "$build/qt" --parallel "${CMAKE_BUILD_PARALLEL_LEVEL:-3}"
        install -m 755 "$build/qt/minip" "$products/"
        if [ "$qt_tests" = ON ]; then
            install -m 755 "$build/qt/minip_frontend_test" "$products/"
        fi
    fi
    install -m 755 "$products/minip" "$app/MacOS/"
    install -m 644 "$source/packaging/macos/Info.plist" "$app/"
    macdeployqt "$bundle/minip.app" -qmldir="$source/frontend" -codesign=-
    if [ ! -x "$products/minip-network" ]; then
        xcrun swiftc -O -swift-version 5 "$source/macos/backend/Network.swift" -o "$products/minip-network"
    fi
    xcrun swift "$source/packaging/macos/Icon.swift" "$source/packaging/minip.svg" "$work/minip.iconset"
    iconutil -c icns -o "$app/Resources/minip.icns" "$work/minip.iconset"
    install -m 644 "$source/packaging/macos/org.minip.tun.plist" "$app/Resources/"
    install -m 755 "$source/install-macos.sh" "$bundle/"
    if [ -n "$rust_pid" ]; then
        wait "$rust_pid"
        rust_pid=
        install -m 755 "$rust/release/minip-backend" "$rust/release/minip-tun-helper" "$products/"
    fi
    install -m 755 "$products/minip-network" "$products/minip-backend" \
        "$products/minip-tun-helper" "$app/MacOS/"
    wait_for_cores
    mv "$work/cores" "$app/Helpers"

    # A release core can require a newer OS than Qt or the Rust backend.
    for binary in "$app"/Helpers/* "$app"/MacOS/*; do
        xcrun lipo "$binary" -verify_arch "$arch" || fail "Wrong architecture: $binary"
        xcrun otool -arch "$arch" -l "$binary" >>"$work/build-info"
        if [ "$binary" != "$app/MacOS/minip" ]; then
            codesign --force --sign - "$binary"
        fi
    done
    xcrun otool -arch "$arch" -l "$app/Frameworks/QtCore.framework/QtCore" >>"$work/build-info"
    minimum=$(awk '
        BEGIN { max = 14 }
        $1 == "cmd" { legacy = ($2 == "LC_VERSION_MIN_MACOSX") }
        ($1 == "minos" || (legacy && $1 == "version")) && $2+0 > max+0 { max = $2 }
        END { print max }
    ' "$work/build-info")
    plutil -replace LSMinimumSystemVersion -string "$minimum" "$app/Info.plist"
    codesign --force --sign - "$bundle/minip.app"
}

verify_bundle() {
    for path in MacOS/minip MacOS/minip-backend MacOS/minip-network MacOS/minip-tun-helper \
                Helpers/xray Helpers/sing-box Helpers/mihomo; do
        [ -x "$app/$path" ] && [ -f "$app/$path" ] || fail "Missing executable: $path"
    done
    [ -s "$app/Resources/minip.icns" ] || fail 'Missing application icon'
    for path in Frameworks/QtQuick.framework/QtQuick PlugIns/platforms/libqcocoa.dylib \
                Resources/qt.conf Resources/qml/QtQuick/Controls/qmldir Resources/qml/QtQuick/Dialogs/qmldir; do
        [ -s "$app/$path" ] || fail "Missing Qt runtime component: $path"
    done
    plutil -lint "$app/Info.plist" "$app/Resources/org.minip.tun.plist"
    codesign --verify --deep --strict "$bundle/minip.app"
}

# Escalate only the final installation commands, never the build or the desktop client.
as_root() {
    if [ "$(id -u)" -eq 0 ]; then "$@"; else /usr/bin/sudo -- "$@"; fi
}

install_tun() {
    helper=/Library/PrivilegedHelperTools/org.minip.tun
    job=/Library/LaunchDaemons/org.minip.tun.plist
    [ "$system" = yes ] || [ -f "$helper/minip-tun-helper" ] || return 0
    if cmp -s "$app/MacOS/minip-tun-helper" "$helper/minip-tun-helper" &&
       cmp -s "$app/Helpers/sing-box" "$helper/sing-box" &&
       cmp -s "$app/Resources/org.minip.tun.plist" "$job" && [ -S /var/run/org.minip.tun.sock ]; then
        return 0
    fi
    printf '%s\n' 'Installing system TUN components'
    as_root /usr/bin/install -d -o root -g wheel -m 755 "$helper"
    as_root /usr/bin/install -o root -g wheel -m 755 "$app/MacOS/minip-tun-helper" "$app/Helpers/sing-box" "$helper/"
    as_root /usr/bin/install -o root -g wheel -m 644 "$app/Resources/org.minip.tun.plist" "$job"
    if /bin/launchctl print system/org.minip.tun >/dev/null 2>&1; then
        as_root /bin/launchctl bootout system/org.minip.tun
    fi
    as_root /bin/launchctl bootstrap system "$job"
}

install_app() {
    "$@" /bin/mkdir -p "$dest"
    stage=$("$@" /usr/bin/mktemp -d "$dest/.minip.XXXXXX")
    "$@" /usr/bin/ditto "$bundle/minip.app" "$stage/minip.app"
    if [ "$system" = yes ]; then
        "$@" /usr/sbin/chown -Rh root:wheel "$stage/minip.app"
    fi
    "$@" /usr/bin/codesign --verify --deep --strict "$stage/minip.app"
    if [ -e "$dest/minip.app" ]; then
        [ ! -L "$dest/minip.app" ] && [ -f "$dest/minip.app/Contents/Info.plist" ] &&
            [ "$(plutil -extract CFBundleIdentifier raw "$dest/minip.app/Contents/Info.plist")" = org.minip.desktop ] \
            || fail "Refusing to replace an unrelated item at $dest/minip.app"
        "$@" /bin/mv "$dest/minip.app" "$stage/previous.app"
    fi
    "$@" /bin/mv "$stage/minip.app" "$dest/minip.app"
}

cleanup_stage() {
    if "$@" /bin/test -d "$stage/previous.app" && [ ! -e "$dest/minip.app" ]; then
        "$@" /bin/mv "$stage/previous.app" "$dest/minip.app" || return 1
    fi
    "$@" /bin/rm -rf "$stage"
}

cleanup() {
    for pid in $core_pids $rust_pid; do kill "$pid" 2>/dev/null || :; done
    wait
    if [ -n "$stage" ]; then
        if [ "$system" = yes ]; then cleanup_stage as_root; else cleanup_stage; fi
    fi
    [ -z "$archive_tmp" ] || rm -f "$archive_tmp"
    [ -z "$work" ] || rm -rf "$work"
}

archive=
system=no
case ${1-} in
    --help|-h) usage; exit 0 ;;
    --system) [ "$#" -eq 1 ] || fail 'Usage: --system'; system=yes ;;
    --archive) [ "$#" -eq 2 ] && [ -n "$2" ] || fail 'Usage: --archive PATH'; archive=$2 ;;
    "") [ "$#" -eq 0 ] || exit 2 ;;
    *) usage >&2; exit 2 ;;
esac
[ "$(uname -s)" = Darwin ] || fail 'Run this installer on macOS.'
bundle=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
app="$bundle/minip.app/Contents"
work=
stage=
archive_tmp=
core_pids=
rust_pid=
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
if [ ! -d "$app" ] || [ -n "$archive" ]; then
    source=$bundle
    [ -f "$source/Cargo.toml" ] && [ -f "$source/frontend/CMakeLists.txt" ] || fail 'A complete source checkout is required.'
    work=$(mktemp -d)
    bundle=$work/bundle
    app="$bundle/minip.app/Contents"
    build_bundle
fi
verify_bundle
if [ -n "$archive" ]; then
    [ ! -d "$archive" ] || fail 'Archive path must be a file.'
    archive_tmp=$(mktemp "$(dirname "$archive")/.minip-archive.XXXXXX")
    COPYFILE_DISABLE=1 tar -czf "$archive_tmp" -C "$bundle" minip.app install-macos.sh
    chmod 644 "$archive_tmp"
    mv -f "$archive_tmp" "$archive"
    archive_tmp=
    printf 'Wrote macOS archive to %s\n' "$archive"
    exit 0
fi
install_tun
if [ "$system" = yes ]; then
    dest=/Applications
    install_app as_root
else
    dest=$HOME/Applications
    install_app
fi
printf 'Installed minip at %s/minip.app\n' "$dest"
