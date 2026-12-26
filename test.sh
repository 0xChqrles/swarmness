#!/bin/sh
# Runs every test of the workspace, each in a process of its own and several at once: many of them
# mostly wait. `cargo test --workspace` runs the same tests, one binary after the other. JOBS sets
# how many run at once; else three quarters of the cores have one each.
set -eu
cd "$(dirname "$0")"
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT

cargo test --workspace --no-run --message-format=json-render-diagnostics >"$out/built"
# Each test with its binary and the folder that it expects to be in.
sed -n 's/.*"manifest_path":"\([^"]*\)\/Cargo.toml".*"test":true},"features".*"executable":"\([^"]*\)".*/\1 \2/p' "$out/built" |
    while read -r folder binary; do
        "$binary" --list --format terse | sed -n "s|\(.*\): test\$|$folder $binary \1|p"
    done >"$out/all"
# The longest first, so that nothing waits for one of them at the end.
{ grep alpha_walk "$out/all"; grep -v alpha_walk "$out/all"; } >"$out/tests"

mkdir "$out/logs"
run='cd "$1"
log="$0/$(basename "$2").$(echo "$3" | tr : _)"
"$2" --exact "$3" >"$log" 2>&1 || cat "$log"'
jobs=${JOBS:-$(($(getconf _NPROCESSORS_ONLN) * 3 / 4 + 1))}
xargs -P "$jobs" -L 1 sh -c "$run" "$out/logs" <"$out/tests"

# A test that did not run is no pass.
all=$(wc -l <"$out/tests" | tr -d ' ')
passed=$(cat "$out"/logs/* | grep -c '^test result: ok. 1 passed') || true
echo "$passed of $all tests passed"
[ "$all" -gt 0 ] && [ "$passed" = "$all" ]
