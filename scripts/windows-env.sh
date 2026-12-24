# Sourced by setup-cross.sh and bundle-windows.sh after resolving the tools directory.
export LLVM_BIN="$tools/usr/lib/llvm-19/bin"
export PATH="$PWD/scripts/windows:$LLVM_BIN:$tools/bin:$tools/opt/microsoft/powershell/7:$PATH"
export LD_LIBRARY_PATH="$tools/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export XDG_CACHE_HOME="$tools/cache"
export XWIN_CROSS_COMPILER=clang-cl XWIN_ARCH=aarch64
export XWIN_SDK_VERSION=10.0.26100 XWIN_CRT_VERSION=14.44.17.14
