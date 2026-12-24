#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/.."
target_dir=${CARGO_TARGET_DIR:-target}
tools=$(realpath -m "$target_dir/cross/windows")
if [[ ! -x $tools/bin/cargo-xwin || ! -f $tools/cache/cargo-xwin/xwin/DONE ]]; then
    echo 'Run bash scripts/setup-cross.sh windows first.' >&2
    exit 1
fi

source scripts/windows-env.sh
stage=$(mktemp -d "$tools/build.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT

# build.rs only embeds the icon on a Windows host. Give Cargo a stable
# link argument that changes when the compiled resource changes.
llvm-rc /no-preprocess /FO "$stage/untitled.res" crates/untitled-gui/untitled.rc
hash=$(sha256sum < "$stage/untitled.res")
resource="$tools/untitled-${hash%% *}.res"
mv "$stage/untitled.res" "$resource"
export RUSTY_V8_ARCHIVE_SHA256=638bf3e29e8d223cebb1cbb4825aa9538e627cb11bc375c5bfb551978ba4be08
cargo xwin rustc --release --locked --target aarch64-pc-windows-msvc -p untitled-gui --bin untitled \
    --message-format=json-render-diagnostics -- -C link-arg="$resource" > "$stage/build.jsonl"

HOME="$stage" POWERSHELL_TELEMETRY_OPTOUT=1 pwsh -NoProfile -File scripts/package-windows.ps1 \
    -BuildMessages "$stage/build.jsonl" -SourceRepository https://github.com/0x6b/untitled \
    -SourceCommit "$(git rev-parse HEAD)" -OutputDirectory "$target_dir/dist"
printf 'Created %s/dist/untitled-windows-arm64.zip\n' "$target_dir"
