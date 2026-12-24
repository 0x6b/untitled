# untitled

A minimal Markdown editor, just for my needs.

## Features

**Terminal and desktop**

- No configuration file needed. Helix-style selections and motions recognize Japanese word boundaries. Run supported actions like `:goto-next-buffer` by name, with prefix, substring, and fuzzy completion. Project-wide text search updates as you type.
- Built-in Japanese input based on [Shizuku](https://github.com/n-seiji/shizuku-ime), independent of the OS IME. Live conversion works inline, including at multiple carets, and the built-in IME also works in search prompts, pickers, and path arguments. The dictionary is embedded; candidate choices are learned locally, and `:open-ime-dictionary` opens the editable user dictionary.
- Markdown formats on save, including fenced JSON blocks. Lists, task markers, and tables have editing shortcuts, and <kbd>Space</kbd> <kbd>y</kbd> copies Markdown selections as rich text. Standalone `.json` and `.jsonc` have syntax highlighting and format only on request with `:fmt`.
- [Paste a URL over selected text](docs/USAGE.md#markdown-paste) to make a Markdown link.
- Both editors share a local SQLite session that restores open tabs, splits, cursor positions, and unnamed drafts. When a tab resumes from its saved state, undo and redo pick up where you left off within the editor's usual history limit. SQLite also retains older revisions and branches left behind when you undo and then edit. The editor has no branch browser, and redo follows only the active branch.
- The experimental [personal editor network](docs/USAGE.md#personal-editor-network) is off by default. Signing in lets your other devices read and edit manuscripts in Open and Recent projects. Scratch drafts, IME learning history (including whole sentences) and user dictionary entries sync automatically.
- Use [`:ask PROMPT`](docs/USAGE.md#asking-ed-about-a-manuscript) to ask Ed about a manuscript or review suggested edits. On a remote project, the project device receives the current text and selections, runs Ed and stores the conversation. Ed can send unsaved text and project excerpts to OpenAI.
- Files save when you switch documents, focus Ed, or leave the window (with terminal focus reporting). External changes reload when there are no unsaved edits.
- Press `Space n` (`:new`) for an independent draft in Scratch or `Space N` (`:new-in-project`) for a draft in the current project. Outside a project, both open a new draft in Scratch.
- Every empty scratch tab shows the local date, time, and current weather in Celsius. [wttr.in](https://wttr.in) estimates the location from the connection's IP address; no document text or device location is sent. If weather is unavailable, only the clock is shown.
- Built-in [light](assets/themes/warpnine-odyssey.toml) and [dark](assets/themes/warpnine-odyssey-dark.toml) Warpnine Odyssey themes. `:toggle-font` switches the desktop editor and UI between Warpnine Mono and JetBrains Mono. The editor also bundles Noto Color Emoji and can use system fonts for missing glyphs. The terminal editor uses the terminal's font.
- The tab bar and each pane's status bar stay visible in Insert mode.
- `:select-tab N` and `:move-tab N` work even when the terminal intercepts shortcuts. `:reopen-closed-tab` reopens tabs in reverse close order, even after restarting. Named files reopen from disk. Scratch and GhostText drafts reopen with their text and available undo/redo at the time of closing.

**Desktop only**

- Long lines wrap with two extra columns of indentation beyond the line's original indent when space allows. At the end of the file, the editor keeps a blank row marked `~` below the last row as you type. Neither change adds characters to the file.
- The mouse wheel scrolls smoothly. The primary caret glides into place on a click or keyboard movement, but follows typing and IME composition immediately.
- The current Markdown heading stays on one line at the top as you scroll. Click it to jump back.
- [Paste a screenshot](docs/USAGE.md#markdown-paste) with <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>V</kbd> in a saved Markdown file to save a PNG in `./images` and insert its relative link. The editor adds the first alt text you enter to the timestamp in the filename.
- Press <kbd>Space</kbd> <kbd>v</kbd> to [read the rendered Markdown and review Ed’s suggestions](docs/USAGE.md#markdown-preview-and-editing) in place. Double-click text to return to its source. The browser preview also shows unsaved edits.
- Open a local folder to share sidebar conversations across chapters and project drafts. Switch [workspaces](docs/USAGE.md#workspaces) in the status bar or with `Space W` in either editor. <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>B</kbd> toggles [Explorer](docs/USAGE.md#desktop-file-browser) in a project or prompts for a folder. Toggle Outline independently with <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd>.
- A built-in terminal keeps the shell running when its panel is hidden and remembers its height across restarts.
- Check Markdown locally with `:lint` for the current tab or `:lint-project` for the open folder. For feedback from Ed, select a passage and press <kbd>Space</kbd> <kbd>r</kbd> to quote it in a draft. Add your question before sending.
- <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>E</kbd> opens [Ed](docs/USAGE.md#desktop-chat), a writing assistant powered by OpenAI. In local sidebar chat, customize [writing guidance and skills](docs/USAGE.md#writing-guidance-and-skills) or use `/handoff` to [continue a conversation](docs/USAGE.md#conversation-history-and-handoff) with an editorial brief. Ed can send [unsaved text, history, past chats and unopened project files](docs/USAGE.md#what-ed-can-read) to OpenAI.
- [Ask Ed how to use untitled](docs/ED-HELP.md) in your own language, or start with `$help` to select the skill explicitly. Ed consults the manuals bundled on the device running Ed.
- Approve Ed’s edits in the editor or preview. Local sidebar chat saves conversations, unsent drafts, [Review decisions and the full original and replacement text](docs/USAGE.md#review-decisions-and-storage) in plain text, even for declined or undecided proposals.
- Ask Ed in local sidebar chat for a [Git or jj diff or commit](docs/USAGE.md#git-and-jj-diffs-and-commits) and it can send the open file’s full diff, including deletions outside your selection, to OpenAI. Use `/commit` to review locally without sending the diff. Both routes require your approval to commit the open file in Git or the entire change in jj.
- `:toggle-ime-decisions` enables [OpenAI Decisions](docs/USAGE.md#built-in-japanese-input) for Japanese input. When enabled, typing can automatically send the reading, preceding text and matching phrases from earlier sessions to OpenAI. This can incur charges.
- `:toggle-suggestions` enables [inline next edit suggestions](docs/USAGE.md#next-edit-suggestions). Typing can automatically send unsaved text from the active tab and other open tabs in its project to OpenAI. NES saves requests and replies locally in plaintext. The setting survives restarts.
- An optional input-origin view distinguishes pasted text from accepted review edits and suggestions and shows the share typed by hand.
- [GhostText](docs/ghosttext/README.md) syncs browser fields with dedicated editor tabs. The patched Chrome and Firefox extension adds selection-only sync, return-to-field, and form submission with <kbd>Ctrl</kbd>+<kbd>Enter</kbd>. It can remember a custom submit button and retry a dropped connection to the same field.

## Usage

```console
$ ut notes.md             # Open in the terminal
$ untitled notes.md:12:3  # Open in a desktop window at line 12, column 3
```

Either command accepts multiple files. Lines and columns start at 1; columns count graphemes, not bytes or screen cells. Opening a file with `untitled`, including by double-clicking an associated file in Explorer, uses the running desktop window if there is one. An already-open file is selected without discarding edits.

On Windows, put `untitled.exe` in a permanent folder. From that folder, run `.\untitled.exe --write-file-association-script` to create `register-file-association.cmd`. Review and run the script to add untitled to **Open with** for `.md` files. To make it the default, select untitled in **Settings → Apps → Default apps**.

Run either editor without arguments to resume the shared SQLite session (`session.sqlite`). Quit one before opening the other. If `session.sqlite` is missing, the editor automatically moves `session-v3.sqlite` to the new name, preserving drafts and edit history. If both exist, it uses `session.sqlite` and leaves the old file alone. It does not import `session-v2.json`. Drafts are saved locally without encryption, separately from your files. After a crash, the most recent keystrokes may be missing.

To edit browser text fields in the desktop editor, see the [GhostText build and setup guide for Chrome and Firefox](docs/ghosttext/README.md).

See the [usage guide](docs/USAGE.md) for commands, [tabs](docs/USAGE.md#tabs), and [mouse controls](docs/USAGE.md#mouse-controls). The [Helix keymap reference](docs/KEYMAP.md) lists supported keys and differences from Helix.

For source builds, see the [terminal editor](crates/untitled-tui/README.md), [desktop editor](crates/untitled-gui/README.md), or [shared application library](crates/untitled-app/README.md). Both editors include the Japanese IME and its dictionary. The desktop editor also includes textlint.

## Back up and restore

Quit both editors first. Either binary accepts both commands. If an editor or another backup or restore is running, the command exits before opening the browser or touching the backup.

```console
$ untitled --backup
$ ut --restore untitled-backup-20261221T093015Z.zip.filekey
```

`--backup` opens a local page in your default browser. Create a passkey with a [PRF-capable provider](https://github.com/RockwellShah/filekey/blob/0ef38e8231894112e92d93c3a30470093ae77546/docs/web.md), then select that same passkey to verify it. **Keep the 24 recovery words somewhere safe, separate from your backups.** Anyone with those words can decrypt your backups. If you lose both the passkey and the words, untitled cannot recover your data. For subsequent backups, choose **Use existing passkey**.

The command writes one encrypted `.zip.filekey` file in the current directory. There is no plaintext ZIP option. The [bundled FileKey code](crates/untitled-backup/web/README.md) runs locally without contacting filekey.app. Its passkeys belong to `localhost`, shared with other local apps across ports. Only approve prompts on the page opened by the command you just ran. The local server stops on completion, cancellation or after 15 minutes.

The backup includes Scratch, drafts, edit history, workspaces, Ed conversations and review records, Ed guidance and skills, IME learning and dictionary, and display settings. It excludes external files and images, Git repositories, credentials, logs, caches, migration snapshots and NES request logs. History and conversations can still contain sensitive text. Back up your project files separately and restore them to the same paths. The ZIP and its uncompressed contents must each fit within 512 MiB; untitled processes them in memory.

`--restore` accepts the original passkey or recovery words. Check the creation time, untitled and FileKey versions, destinations and retirement paths before confirming. Restore replaces all editor data together, without merging. Each existing `untitled` directory becomes a sibling named `untitled.before-restore-<UTC timestamp>`, including files excluded from the backup. **Those directories still contain the original unencrypted data.** Keep them private and remove them yourself after checking the result. If the switch is interrupted, the next launch attempts to roll it back before opening the editor.

## Runtime logs

Both editors write local diagnostics to the same file:

| Platform | Log file |
| --- | --- |
| Linux | `$XDG_STATE_HOME/untitled/logs/runtime.log` (defaults to `~/.local/state/untitled/logs/runtime.log`) |
| Windows | `%LOCALAPPDATA%\untitled\logs\runtime.log` |
| macOS | `~/Library/Logs/untitled/runtime.log` |

The file holds at most 5,000,000 bytes (5 MB). If the next record would exceed that limit, the editor clears the old contents before writing it. It creates no backups. If the file is unavailable or another process is writing to it, the editor skips the record and keeps running.

The default `info` level includes startup, shutdown, and window or terminal readiness, as well as failures such as session saves, disk sync, and requests to open a file in a running desktop window. Records contain UTC timestamps, process IDs, fixed event names, and, when available, I/O error categories and numeric OS error codes. Ordinary events exclude document and input text, document paths, command arguments, credentials, and raw error messages.

On a Rust panic, `runtime.panic` includes the source filename, line and column when available, the panic message (up to 4,096 bytes before escaping), and a stack trace even without `RUST_BACKTRACE`. **Check the log before sharing it.** Panic messages can include document text, input, paths, or other sensitive values. The Windows ARM64 ZIP ships without debug symbols, so individual frames may show only addresses and `<unknown>`.

Set `UNTITLED_LOG_LEVEL=debug` to add details such as session restoration and whether file watching started. Set it to `error` for failures only or `off` to stop writing. Both editors accept `--log-level <off|error|info|debug>` to override the environment for that invocation. Turning logging off leaves any existing log file in place. Use `--` before a positional path that starts with <kbd>-</kbd>.

## How to Contribute

This is my editor. I’m not looking for contributions, but feel free to fork it and adapt it to your own needs.

## License

Untitled's own code is distributed under the [GNU General Public License v3.0 or later](LICENSE). Third-party material retains its applicable license and notices.

The desktop editor uses [icons adapted from Zed](assets/icons/NOTICE-Zed). See the [Zed, Lucide, Feather and Phosphor notices](assets/icons).

Ed's [writing skills](docs/USAGE.md#writing-guidance-and-skills) include an adaptation of [yomiyasu-pocket](https://github.com/nanaism/yomiyasu-pocket) by nanaism ([MIT](crates/untitled-assistant/src/defaults/yomiyasu/LICENSE)).

See also the licenses for the bundled [Warpnine Sans and Mono](assets/fonts/LICENSE-Warpnine), [JetBrains Mono](assets/fonts/LICENSE-JetBrainsMono) and [Noto Color Emoji](assets/fonts/LICENSE-Emoji) fonts and the [Shizuku engine and Japanese input data](crates/untitled-ime/assets/NOTICE).

The [syntax highlighting queries](assets/queries) and [PaperColor Light theme](assets/themes/papercolor-light.toml) are based on Helix and retain the [Mozilla Public License 2.0](LICENSE-MPL-2.0). The [GhostText patch](docs/ghosttext) includes the upstream MIT notice for the GhostText code it contains.
