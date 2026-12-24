#!/bin/bash
set -euo pipefail

if [[ $(uname -s) != Darwin ]]; then
    echo 'Run this script on macOS.' >&2
    exit 1
fi

cd "$(dirname "$0")/.."
target_dir=${CARGO_TARGET_DIR:-target}
cargo build --locked --profile dist -p untitled-gui --bin untitled --target-dir "$target_dir"
package=$(cargo pkgid --locked -p untitled-gui)
version=${package##*#}
version=${version##*@}

app="$target_dir/Untitled.app"
stage=$(mktemp -d "$target_dir/.untitled-bundle.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
contents="$stage/Untitled.app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources/licenses"
install -m 755 "$target_dir/dist/untitled" "$contents/MacOS/untitled"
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
plutil -lint "$contents/Info.plist" >/dev/null

rm -rf "$app"
mv "$stage/Untitled.app" "$app"
printf 'Created %s\n' "$app"
