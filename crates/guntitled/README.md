# guntitled — desktop editor

Press <kbd>F2</kbd> in Normal mode to start [built-in Japanese input](../../docs/USAGE.md#built-in-japanese-input), or in Insert mode to toggle it. It uses the same embedded dictionary and conversion keys as the terminal editor, independently of the OS IME.

Press <kbd>F12</kbd> to open or hide the integrated terminal. It starts in the current file's directory (the working directory for an unnamed draft). Windows runs `wsl.exe --cd` inside the native GUI; files opened through a WSL share use that share's distribution. Linux uses `$SHELL`. Click the document or the terminal to move keyboard focus. Hiding the panel keeps the shell running; quitting the editor closes it.

On Windows, the editor's <kbd>&#124;</kbd> and <kbd>!</kbd> commands use the same directory and WSL distribution that <kbd>F12</kbd> would choose for the current document. They run through `/bin/sh` in WSL, so enter `sort -u` directly. If WSL is unavailable, the editor reports an error instead of running the command in `cmd.exe`.

Run `uopen 'draft notes.md'` in the panel to open a path relative to the shell's current directory. It focuses the document, reusing an existing tab without discarding edits. The bundled helper requires fish on `PATH` (inside WSL on Windows); no shell configuration or separate client install is needed.

Build from the workspace root with stable Rust:

```sh
cargo build --release --locked -p guntitled
target/release/guntitled notes.md
```

The desktop and terminal editors share a SQLite session. The local database retains draft text, edit history, and full GhostText URLs, including query strings and fragments. If it cannot open, quit both editors and back up the database and any SQLite sidecar files before moving them aside to start a fresh session.

Every SQLite table records `created_at` and `updated_at` as Unix milliseconds (UTC). On revisions, these mark the first and last edits in the Undo group. On the other tables, they mark the first and latest writes of the row.

For distribution, `cargo build --profile dist --locked -p guntitled` enables ThinLTO and writes the executable to `target/dist/`.

**macOS:** With stable Rust and the Xcode Command Line Tools installed, run the following from the workspace root:

```sh
bash scripts/bundle-macos.sh
open target/Untitled.app
```

The script packages the native `dist` build with its app icon. If `CARGO_TARGET_DIR` is set, look for `Untitled.app` there instead. You can move the bundle to Applications for local use. The script does not use a Developer ID or notarize the bundle.

To install from the workspace, use `cargo install --locked --path crates/guntitled`. Without `--locked`, Cargo can resolve transitive dependencies to versions not compatible with the bundled textlint build.

**Linux and WSLg:** GPUI uses Vulkan with X11 or Wayland. Building audio support requires the ALSA development headers (`libasound2-dev` on Ubuntu or Debian). If the linker cannot find `xcb`, `xkbcommon`, or `xkbcommon-x11`, install `libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev` with `apt`. If GPUI reports `UnsupportedVersion` under WSLg, run `env -u WAYLAND_DISPLAY target/release/guntitled notes.md` to use X11 (`DISPLAY` must be set).

**Windows ARM64:** Use the `aarch64-pc-windows-msvc` toolchain, MSVC ARM64 C++ Build Tools, and a Windows SDK containing `fxc.exe`. Set `GPUI_FXC_PATH` to that executable if the build cannot locate it. Associate Markdown files with `guntitled.exe` to open them without a console window.

See [runtime logs](../../README.md#runtime-logs) for log locations, retention, and `guntitled --log-level`.

The GUI embeds [Warpnine Mono Regular and Bold](https://github.com/0x6b/warpnine-fonts/releases/tag/v2026-07-31.1). Emoji use the system's Apple Color Emoji on macOS and the bundled Noto Color Emoji elsewhere. On Linux, fonts are cached under `$XDG_CACHE_HOME/untitled/fonts-v1` (default `~/.cache/untitled/fonts-v1`). See the [font licenses](../../assets/fonts) and the [Japanese input notices](../untitled-ime/assets/NOTICE). The Windows ZIP includes these notices and a `SOURCE.txt` pointing to the exact build source.
