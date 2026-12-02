#!/bin/sh
set -eu

usage() {
    printf 'Usage: %s [--system]\n' "${0##*/}"
}

bundle=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
case ${1-} in
    "")
        prefix=$HOME/.local
        app_dir=$prefix/lib/minip
        data_dir=${XDG_DATA_HOME:-$prefix/share}
        launch='exec "$HOME/.local/lib/minip/minip" "$@"'
        ;;
    --system)
        if [ "$(id -u)" -ne 0 ]; then
            printf '%s\n' 'System installation requires root.' >&2
            exit 1
        fi
        prefix=/usr/local
        app_dir=/usr/libexec/minip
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
if [ "$#" -gt 1 ]; then
    usage >&2
    exit 2
fi

for path in bin/minip bin/minip-backend bin/cores/xray bin/cores/sing-box \
            bin/cores/mihomo share/minip.svg; do
    if [ ! -f "$bundle/$path" ]; then
        printf 'Missing archive file %s\n' "$path" >&2
        exit 1
    fi
done
if [ "${1-}" = --system ]; then
    for path in bin/minip-tun-helper share/org.minip.tun.policy; do
        if [ ! -f "$bundle/$path" ]; then
            printf 'Missing archive file %s\n' "$path" >&2
            exit 1
        fi
    done
fi

install -d "$app_dir/cores" "$prefix/bin" "$data_dir/applications" \
    "$data_dir/icons/hicolor/scalable/apps"
install -m 755 "$bundle/bin/minip" "$bundle/bin/minip-backend" "$app_dir/"
install -m 755 "$bundle/bin/cores/xray" "$bundle/bin/cores/sing-box" \
    "$bundle/bin/cores/mihomo" "$app_dir/cores/"
if [ "${1-}" = --system ]; then
    install -m 755 "$bundle/bin/minip-tun-helper" "$app_dir/"
    install -D -m 644 "$bundle/share/org.minip.tun.policy" \
        /usr/share/polkit-1/actions/org.minip.tun.policy
fi
install -m 644 "$bundle/share/minip.svg" "$data_dir/icons/hicolor/scalable/apps/minip.svg"

launcher=$(mktemp "$prefix/bin/.minip.XXXXXX")
entry=$(mktemp "$data_dir/applications/.minip.XXXXXX")
trap 'rm -f -- "$launcher" "$entry"' EXIT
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
printf 'Installed minip at %s\n' "$prefix/bin/minip"
