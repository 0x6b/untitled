#!/bin/bash
set -euo pipefail

if [[ $(uname -s) != Darwin ]]; then
    echo 'Run this script on macOS.' >&2
    exit 1
fi

cd "$(dirname "$0")/.."
target_dir=${CARGO_TARGET_DIR:-target}
cargo build --locked --profile dist -p guntitled --bin guntitled --target-dir "$target_dir"
package=$(cargo pkgid --locked -p guntitled)
version=${package##*#}
version=${version##*@}

app="$target_dir/Untitled.app"
stage=$(mktemp -d "$target_dir/.untitled-bundle.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
contents="$stage/Untitled.app/Contents"
iconset="$stage/untitled.iconset"
mkdir -p "$contents/MacOS" "$contents/Resources" "$iconset"
install -m 755 "$target_dir/dist/guntitled" "$contents/MacOS/guntitled"
install -m 644 assets/tealios/LICENSE "$contents/Resources/LICENSE-Tealios"

for size in 16 32 128 256 512; do
    retina=$((size * 2))
    sips -s format png -z "$size" "$size" assets/icon/untitled.svg \
        --out "$iconset/icon_${size}x${size}.png" >/dev/null
    sips -s format png -z "$retina" "$retina" assets/icon/untitled.svg \
        --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$contents/Resources/untitled.icns"

cat > "$contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>guntitled</string>
    <key>CFBundleIconFile</key><string>untitled.icns</string>
    <key>CFBundleIdentifier</key><string>io.warpnine.untitled</string>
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
