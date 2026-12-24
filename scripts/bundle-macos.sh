#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/.."
target_dir=${CARGO_TARGET_DIR:-target}
args=(--locked -p untitled-gui --bin untitled --target-dir "$target_dir")
host=$(uname -s)
case "$host" in
    Darwin)
        cargo build --profile dist "${args[@]}"
        binary="$target_dir/dist/untitled"
        ;;
    Linux)
        tools=$(realpath -m "$target_dir/cross/macos")
        if [[ ! -x $tools/bin/rcodesign || ! -f $tools/sdk/usr/lib/libSystem.tbd ]]; then
            echo 'Run SDKROOT=/path/to/MacOSX.sdk bash scripts/setup-cross.sh macos first.' >&2
            exit 1
        fi
        export PATH="$tools/bin:$tools/ziglang:$PATH" SDKROOT="$tools/sdk"
        export XDG_CACHE_HOME="$tools/cache" ZIG_GLOBAL_CACHE_DIR="$tools/zig-cache"
        export RUSTY_V8_ARCHIVE_SHA256=203e881127da14e928f4fff6de5433bfd6c93519828ee9c822786836f63bc358
        export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-13.0}
        # Match Apple's linker: discard unused Tree-sitter symbols from Helix's
        # tree-house bindings before checking for duplicate definitions.
        cargo-zigbuild rustc --release --target aarch64-apple-darwin "${args[@]}" -- \
            -C linker=rust-lld -C linker-flavor=ld64.lld -C link-arg=--dead-strip-duplicates
        binary="$target_dir/aarch64-apple-darwin/release/untitled"
        ;;
    *) echo 'Run this script on macOS or Linux.' >&2; exit 1 ;;
esac
package=$(cargo pkgid --locked -p untitled-gui)
version=${package##*#}
version=${version##*@}

app="$target_dir/Untitled.app"
stage=$(mktemp -d "$target_dir/.untitled-bundle.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
contents="$stage/Untitled.app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources/licenses"
install -m 755 "$binary" "$contents/MacOS/untitled"
cp assets/icon/untitled.icns "$contents/Resources/"
cp LICENSE assets/icons/NOTICE-Zed assets/icons/LICENSE-* "$contents/Resources/licenses/"

cat > "$contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>untitled</string>
    <key>CFBundleIconFile</key><string>untitled.icns</string>
    <key>CFBundleIdentifier</key><string>io.warpnine.untitled</string>
    <key>CFBundleDocumentTypes</key>
    <array><dict>
        <key>CFBundleTypeName</key><string>Markdown</string>
        <key>CFBundleTypeRole</key><string>Editor</string>
        <key>LSHandlerRank</key><string>Alternate</string>
        <key>LSItemContentTypes</key><array><string>net.daringfireball.markdown</string></array>
    </dict></array>
    <key>CFBundleName</key><string>Untitled</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
</dict>
</plist>
EOF
if [[ $host == Darwin ]]; then
    plutil -lint "$contents/Info.plist" >/dev/null
else
    python3 -c 'import plistlib, sys; plistlib.load(sys.stdin.buffer)' < "$contents/Info.plist"
    rcodesign sign "$stage/Untitled.app"
    (cd "$stage" && zip -qr untitled-macos-arm64.zip Untitled.app)
    mkdir -p "$target_dir/dist"
    mv "$stage/untitled-macos-arm64.zip" "$target_dir/dist/"
fi

rm -rf "$app"
mv "$stage/Untitled.app" "$app"
printf 'Created %s\n' "$app"
