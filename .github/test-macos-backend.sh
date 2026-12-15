#!/usr/bin/env bash
# Cargo embeds the absolute path of target/release/minip-backend in integration
# tests. Keep that path available on cache hits, without restoring a target tree.
set -euo pipefail

tests=target/backend-tests
if [[ ! -d $tests ]]; then
    cargo test --locked --release --no-run --message-format=json-render-diagnostics |
        jq -r 'select(.reason == "compiler-artifact" and .profile.test and .executable) |
               [.target.kind[0] + "-" + .target.name, .executable] | @tsv' > target/test-binaries
    mkdir "$tests"
    while IFS=$'\t' read -r name executable; do
        ln "$executable" "$tests/$name"
    done < target/test-binaries
else
    mkdir -p target/release
    ln -f "$MINIP_MACOS_PRODUCTS/minip-backend" target/release/minip-backend
fi

test -x "$tests/lib-minip_backend"
test -x "$tests/test-backend"
status=0
speedtest=speedtest_confirms_on_slow_and_fast_links_and_keeps_results_on_cancel
for suite in "$tests"/*; do
    echo "Running ${suite##*/}"
    "$suite" --skip "$speedtest" || status=1
done
"$tests/test-backend" --exact "$speedtest" || status=1
exit "$status"
