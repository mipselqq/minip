# Shared by the source installers. Downloads run in separate worker processes.
core_digest() {
    case $platform in
        Darwin-*) shasum -a 256 ;;
        *) sha256sum ;;
    esac
}

download() {
    # Let the worker handle cancellation even while curl is waiting for GitHub.
    curl --proto '=https' --proto-redir '=https' --connect-timeout 15 --retry 2 -fsS "$@" &
    curl_pid=$!
    wait "$curl_pid" || return 1
    curl_pid=
}

matches_digest() {
    [ -f "$1" ] && checksum=$(core_digest < "$1") && [ "${checksum%% *}" = "$2" ]
}

fetch_core() {
    core=$1
    releases=https://github.com/$2/releases
    download_tmp=
    curl_pid=
    trap 'exit 143' TERM
    trap '
        if [ -n "$curl_pid" ]; then
            kill "$curl_pid" 2>/dev/null || :
            wait "$curl_pid" 2>/dev/null || :
        fi
        [ -z "$download_tmp" ] || rm -f -- "$download_tmp"
    ' EXIT

    download --no-location "$releases/latest" -o /dev/null -w '%{redirect_url}\n' > "$work/$core.url" \
        || fail "Could not open $releases/latest"
    read -r latest < "$work/$core.url"
    case $latest in
        "$releases"/tag/*) tag=${latest#"$releases"/tag/} ;;
        *) fail "Unexpected release URL for $core" ;;
    esac
    printf '%s\n' "$tag" | grep -Eq '^v?[0-9]+(\.[0-9]+)+$' || fail "Unexpected release tag for $core"
    version=${tag#v}
    case $platform in
        Linux-x86_64) xray=linux-64; sing=linux-amd64; mihomo=linux-amd64-compatible ;;
        Darwin-arm64) xray=macos-arm64-v8a; sing=darwin-arm64; mihomo=darwin-arm64 ;;
        Darwin-x86_64) xray=macos-64; sing=darwin-amd64; mihomo=darwin-amd64-compatible ;;
        *) fail "No automatic downloads for $platform. Set MINIP_CORE_DIR to local cores." ;;
    esac
    case $core in
        xray) asset=Xray-$xray.zip ;;
        sing-box) asset=sing-box-$version-$sing.tar.gz ;;
        mihomo) asset=mihomo-$mihomo-$tag.gz ;;
    esac
    assets_url=$releases/expanded_assets/$tag
    download -L "$assets_url" -o "$work/$core.html" || fail "Could not open $assets_url"
    # GitHub's assets pane exposes the digest with the exact asset name.
    digest=$(awk -v asset="$asset" '
        index($0, "aria-label=\"Copy to clipboard digest for " asset "\"") &&
        match($0, / value="sha256:[0-9a-f]+"/) {
            checksum = substr($0, RSTART, RLENGTH)
            sub(/^ value="sha256:/, "", checksum)
            sub(/"$/, "", checksum)
            if (length(checksum) == 64) matches++
        }
        END {
            if (matches != 1 || length(checksum) != 64) exit 1
            print checksum
        }
    ' "$work/$core.html") || fail "Missing or ambiguous SHA-256 for $asset in $assets_url"

    archive=$cache/cores/$core
    target=$core_dir/$core
    if matches_digest "$archive" "$digest"; then
        printf 'Using cached %s %s\n' "$core" "$tag"
    else
        printf 'Downloading %s %s\n' "$core" "$tag"
        asset_url=$releases/download/$tag/$asset
        download_tmp=$(mktemp "$cache/cores/.download.XXXXXX")
        download -L "$asset_url" -o "$download_tmp" || fail "Could not download $asset_url"
        matches_digest "$download_tmp" "$digest" || fail "SHA-256 mismatch for $asset"
        [ ! -d "$archive" ] || fail "Invalid cache path: $archive"
        mv -f "$download_tmp" "$archive"
        download_tmp=
    fi
    case $core in
        xray) unzip -p "$archive" xray > "$target" ;;
        sing-box) tar -xOzf "$archive" "sing-box-$version-$sing/sing-box" > "$target" ;;
        mihomo) gzip -dc "$archive" > "$target" ;;
    esac
    [ -s "$target" ] || fail "Missing executable in $asset"
    chmod 755 "$target"
}

prepare_cores() {
    core_dir=$1
    platform=$2
    install -d "$core_dir"
    if [ -n "${MINIP_CORE_DIR:-}" ]; then
        for core in xray sing-box mihomo; do
            [ -f "$MINIP_CORE_DIR/$core" ] && [ -x "$MINIP_CORE_DIR/$core" ] \
                || fail "Missing executable: $MINIP_CORE_DIR/$core"
            install -m 755 "$MINIP_CORE_DIR/$core" "$core_dir/$core"
        done
    else
        require_commands curl awk grep unzip tar gzip
        install -d -m 700 "$cache/cores"
        fetch_core xray XTLS/Xray-core &
        core_pids=$!
        fetch_core sing-box SagerNet/sing-box &
        core_pids="$core_pids $!"
        fetch_core mihomo MetaCubeX/mihomo &
        core_pids="$core_pids $!"
    fi
}

wait_for_cores() {
    for pid in $core_pids; do
        wait "$pid"
    done
    core_pids=
}
