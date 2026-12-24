#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/.."
if [[ $(uname -sm) != 'Linux x86_64' ]]; then
    echo 'Cross-build setup requires x86-64 Linux.' >&2
    exit 1
fi

case ${1:-} in
    macos|windows) ;;
    *) echo 'Usage: bash scripts/setup-cross.sh macos|windows' >&2; exit 1 ;;
esac

tools=$(realpath -m "${CARGO_TARGET_DIR:-target}/cross/$1")
mkdir -p "$tools"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

download() {
    curl -fsSL --retry 3 "$1" -o "$tmp/archive"
    echo "$2  $tmp/archive" | sha256sum -c -
}

if [[ $1 == macos ]]; then
    sdk=${SDKROOT:-$tools/sdk}
    if [[ ! -f $sdk/System/Library/Frameworks/AppKit.framework/AppKit.tbd || ! -f $sdk/usr/lib/libSystem.tbd ]]; then
        echo 'Set SDKROOT to an extracted macOS SDK before setup.' >&2
        exit 1
    fi
    if [[ $(realpath "$sdk") != "$tools/sdk" ]]; then
        cp -aT "$(realpath "$sdk")" "$tools/sdk"
    fi
    rustup target add aarch64-apple-darwin
    uv pip install --target "$tools" cargo-zigbuild==0.25.1 ziglang==0.17.1
    download https://github.com/indygreg/apple-platform-rs/releases/download/apple-codesign/0.29.0/apple-codesign-0.29.0-x86_64-unknown-linux-musl.tar.gz \
        dbe85cedd8ee4217b64e9a0e4c2aef92ab8bcaaa41f20bde99781ff02e600002
    tar -xzf "$tmp/archive" --strip-components=1 -C "$tools/bin" --wildcards '*/rcodesign'
else
    rustup target add aarch64-pc-windows-msvc
    uv pip install --target "$tools" cargo-xwin==0.25.0 ninja==1.13.2
    # Extract the distribution's LLVM packages locally, without sudo.
    (cd "$tmp" && apt-get download clang-19 libclang-common-19-dev libclang-cpp19 libllvm19 llvm-19 lld-19)
    for deb in "$tmp"/*.deb; do dpkg-deb -x "$deb" "$tools"; done
    download https://packages.microsoft.com/ubuntu/24.04/prod/pool/main/p/powershell/powershell_7.6.5-1.deb_amd64.deb \
        dd683d29a5c95ed43e426f4fe1679469d8b89e78ea955455f6238a0b0e6f1a24
    dpkg-deb -x "$tmp/archive" "$tools"
    source scripts/windows-env.sh
    ln -sfn clang "$LLVM_BIN/clang-cl"
    cargo xwin env --target aarch64-pc-windows-msvc >/dev/null
fi
