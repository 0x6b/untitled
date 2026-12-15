# untitled — terminal editor

Build from the workspace root with stable Rust:

```sh
cargo build --release --locked -p untitled
target/release/untitled notes.md
```

The terminal editor uses your terminal's font. It does not need GPUI, Vulkan, X11, or Wayland. On Windows ARM64, use the `aarch64-pc-windows-msvc` toolchain and MSVC ARM64 C++ Build Tools, then run `target\release\untitled.exe` directly in a console.

Press <kbd>F2</kbd> in Normal mode to start [built-in Japanese input](../../docs/USAGE.md#built-in-japanese-input), or in Insert mode to toggle it. The [dictionary and other Japanese input data](../untitled-ime/assets/NOTICE) are embedded.

See [runtime logs](../../README.md#runtime-logs) for log locations, retention, and `untitled --log-level`.

For distribution, `cargo build --profile dist --locked -p untitled` enables ThinLTO and writes the executable to `target/dist/`.
