# Using untitled

For a key-by-key comparison with Helix, see [Helix keymap support](KEYMAP.md).

- [Editor commands](#editor-commands)
- [Workspaces](#workspaces)
- [Personal editor network](#personal-editor-network)
  - [Project drafts and independent Scratch](#project-drafts-and-independent-scratch)
  - [Working with remote files](#working-with-remote-files)
  - [Asking Ed about a manuscript](#asking-ed-about-a-manuscript)
  - [Reviewing commits and managing the network](#reviewing-commits-and-managing-the-network)
- [Pickers and project search](#pickers-and-project-search)
- [Tabs](#tabs)
- [Mouse controls](#mouse-controls)
- [Built-in Japanese input](#built-in-japanese-input)
- [Next edit suggestions](#next-edit-suggestions)
- [Desktop chat](#desktop-chat)
  - [Git and jj diffs and commits](#git-and-jj-diffs-and-commits)
  - [Conversation history and handoff](#conversation-history-and-handoff)
  - [Writing guidance and skills](#writing-guidance-and-skills)
  - [What Ed can read](#what-ed-can-read)
  - [Project file operations](#project-file-operations)
  - [Review decisions and storage](#review-decisions-and-storage)
  - [Reading and searching chats](#reading-and-searching-chats)
- [Desktop file browser](#desktop-file-browser)
- [Markdown display](#markdown-display), [paste](#markdown-paste), [preview and editing](#markdown-preview-and-editing)
- [GhostText](#ghosttext)
- [Review and lint](#review-and-lint)
- [Desktop panels and input origins](#desktop-panels-and-input-origins)

## Editor commands

In Normal or Select mode, press <kbd>:</kbd> to open command mode. Each command starts with Japanese conversion off. Use <kbd>;</kbd> to collapse the selection.

In either editor, pause after a prefix such as <kbd>Space</kbd>, <kbd>Ctrl</kbd>+<kbd>w</kbd>, <kbd>m</kbd>, <kbd>g</kbd>, or <kbd>z</kbd> to see the available next keys. Press the next key directly, or <kbd>Esc</kbd> to cancel.

In the terminal, hints, pickers and completions appear above the focused pane's status line. Press <kbd>Tab</kbd> to show command completions. On desktop, the command palette and pickers open at the top center of the window. Document search opens at the top right. The palette filters commands as you type. Clicking a command fills it in; press <kbd>Enter</kbd> to run it. Clicking a picker result opens it directly.

In both editors, press <kbd>Tab</kbd> to complete a path. Command names match by prefix, substring, or fuzzy match, in that order. Command completions show shortcuts for the editor you're using. In an open candidate list, <kbd>Down</kbd> or <kbd>Tab</kbd> selects the next entry; <kbd>Up</kbd> or <kbd>Shift</kbd>+<kbd>Tab</kbd> selects the previous one. Both directions wrap.

Run a supported named editor action from Normal mode by typing <kbd>:</kbd> followed by its command name, then <kbd>Enter</kbd>. For example, `:goto-next-buffer` is equivalent to <kbd>g</kbd> <kbd>n</kbd>, `:buffer-picker` to <kbd>Space</kbd> <kbd>b</kbd>, and `:symbol-picker` to <kbd>Space</kbd> <kbd>s</kbd>. Actions that need another key or a search pattern still wait for that input. Picker and prompt navigation keys operate inside their respective prompts.

Some actions have no separate `:` command. Use the pointer to resize panels, enlarge images or inspect hover details. Navigate and confirm choices in the active picker, panel or dialog. Choose IME candidates, phrase predictions and next edit suggestions where you're typing. A context menu can act on the clicked item instead of the cursor. To cut a selection by command, run `:yank-to-clipboard` followed by `:delete-selection`.

| Key or command | Where | Action |
|---|---|---|
| <kbd>Space</kbd> <kbd>l</kbd> | Normal or Select | Reload the file. If it has unsaved changes, press <kbd>y</kbd> to reload or any other key to cancel. |
| <kbd>Space</kbd> <kbd>m</kbd> | Normal or Select | Format the current buffer without saving, just like `:fmt`. |
| <kbd>Space</kbd> <kbd>p</kbd> / `:paste-as-markdown` | Normal or Select | [Paste rich text as Markdown](#markdown-paste) from the local clipboard. |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>V</kbd> / `:paste-from-clipboard` | GUI | Paste from the system clipboard. In the terminal, use the terminal's paste shortcut. |
| <kbd>Ctrl</kbd> + wheel up/down, <kbd>Ctrl</kbd>+<kbd>+</kbd> (or <kbd>=</kbd>) / <kbd>Ctrl</kbd>+<kbd>-</kbd> | GUI | Increase / decrease the font size, also available as `:zoom-in` / `:zoom-out`. The setting persists across sessions. |
| <kbd>Ctrl</kbd>+<kbd>0</kbd> | GUI | Reset the font size (`:zoom-reset`). The editor and embedded Markdown preview share the same zoom level. |
| `:toggle-font` | GUI | Switch the editor, UI and code in the built-in Markdown preview between Warpnine Mono (default) and JetBrains Mono. Preview prose uses Warpnine Sans for Latin text. Japanese text stays in Warpnine Mono. The choice persists across sessions. |
| `:toggle-ligatures` | GUI | Turn JetBrains Mono editor ligatures on or off (default: on). The setting persists even when you switch back to Warpnine Mono. |
| `:theme dark` / `:theme light` / `:theme system` | GUI or terminal | Set the appearance for the shared session. System (default) follows the desktop appearance in the GUI and uses the terminal's colors at startup (light if unavailable). |
| `:show-version` | GUI or terminal | Show the editor version. |
| `:ask PROMPT` | GUI or terminal | [Ask Ed about the active manuscript](#asking-ed-about-a-manuscript). The request includes unsaved text and selections. |
| `:goto N` / `:N` | GUI or terminal | Go to the start of logical line N (one-based), or the last content line if N is larger. |
| `:w [PATH]` / `:fmt` or `:format` | GUI or terminal | Save / format without saving. Markdown is formatted on save; `.json` and `.jsonc` only format on explicit request. |
| <kbd>Tab</kbd> / <kbd>Shift</kbd>+<kbd>Tab</kbd> / <kbd>→</kbd> | File or folder path argument | Complete the last path component. Prefix matches appear first, followed by other fuzzy matches. Cycle forward / backward, or accept with <kbd>→</kbd>. |
| `:q` / `:q!` / `:wq` | GUI or terminal | Close / discard unsaved changes and close / save and close. |
| `:vsplit` / `:hsplit` | GUI or terminal | Split the current buffer vertically / horizontally. |
| <kbd>Ctrl</kbd>+<kbd>w</kbd> then <kbd>+</kbd>, <kbd>-</kbd> or <kbd>=</kbd> | GUI or terminal | Grow or shrink the focused pane by five percentage points, or equalize both panes. You can also use `:grow-pane`, `:shrink-pane` and `:equalize-panes`. New and restored splits start at 50:50. |
| Drag / double-click the editor divider | GUI | Resize the panes / restore equal sizes. |
| `:only` | GUI or terminal | Keep only the current pane. |
| `:qa` / `:qa!` | GUI or terminal | Both save the shared session and quit. Unsaved tabs are restored on the next launch. Neither quits if the session cannot be saved. |

## Workspaces

A workspace groups the tabs and split panes you see together in one window. Switch workspaces with `Space W` (`:switch-workspace`) in either editor or use the desktop status bar. The previous workspace keeps its tabs and layout. Use `Space b`, `gn` or `gp` to switch tabs within the current workspace.

| Workspace | What belongs here | Ed in the local desktop sidebar |
|---|---|---|
| Scratch | Independent drafts without a file. This workspace is always available. | Each draft has its own conversation. Ed cannot read the neighboring drafts. |
| Files | Individual files outside open projects, even if they share a folder. | Each file has its own conversation. Opening one file does not give Ed access to its folder. |
| GhostText | Text fields connected from a browser. | Each tab has its own conversation. Ed cannot read other tabs. |
| Project | Files under a folder you opened and scratch drafts you create there. Each project appears under its folder name. | Tabs share the selected conversation and unsent message. Ed can also [read unopened project files](#what-ed-can-read). |

For example, open the `Novel` folder to discuss `01.md` and `02.md` in the same conversation. Press `Space N` (`:new-in-project`) in `Novel` to sketch a different ending in a project draft. Ed can refer to both chapters while you work on the ending. If you ask for edits there and switch to `02.md` before Ed replies, the proposal still goes to the draft.

For an unrelated note, press `Space n` (`:new`) from any workspace. This opens a fresh draft in **Scratch** with its own conversation. Use `Space W` to return to `Novel` and resume the chapter discussion.

Pass a directory to `untitled` or `ut`, or run `:open-folder PATH`, to open a project. Each project has its own tabs, splits and scratch drafts. Opening a folder brings existing tabs under that path into the project. Close an overlapping project first. Saving under a new path moves the tab to the workspace that owns the destination.

`:close-folder` moves a project to Recent and returns to Files or Scratch. Open that project again to resume it.

Switching keeps the project and its terminal running. **Close Folder** saves the project to the session database before releasing its tabs from memory. If saving fails, the project stays open. Finish pending Ed requests and reviews first. If the built-in shell is running, even in a hidden panel, the desktop editor asks before ending it. Cancel to keep the shell and its commands running. Reopening a project restores the drafts, splits, selections and undo history, but does not restart the shell. Renaming the folder outside untitled does not move its conversations.

On desktop, `:q`, `:q!` and `:wq` close one tab. Closing the last tab in a project or Scratch leaves an empty draft there. An empty Files or GhostText workspace disappears and you return to another workspace. Use `:qa` to quit. In the terminal, `:q` and `:wq` still exit when they close the last visible tab.

Both editors share session data. The upgrade separates existing drafts and files without guessing project folders. Before upgrading each existing database, untitled saves `session.pre-workspace.sqlite` or `chat.pre-workspace.sqlite` next to it. These one-time snapshots include committed changes from the SQLite write-ahead log. They contain private drafts and conversations. An existing snapshot is never overwritten. If a snapshot cannot be created, that database's upgrade stops.

Before adding UUIDs to existing revisions, untitled saves `session.pre-uuid.sqlite` in the same directory. The upgrade preserves revision numbers, branches and edit times.

Older versions cannot open the upgraded databases. To roll back, quit both editors, move the upgraded databases and their `-wal` and `-shm` files aside, then copy each snapshot back under its original name (`session.sqlite` or `chat.sqlite`). **Snapshots do not include changes made after the upgrade.**

## Personal editor network

Networking is experimental and off by default. Use it only on devices you trust. **Signing in lets your other editors read and change manuscripts in Open and Recent projects and sync Scratch drafts. They also sync IME learning history (including whole sentences) and user dictionary entries automatically.** Closing a folder leaves it available in Recent. No separate Tailscale installation is needed.

**Your other editors can also change Ed’s AI instructions.** Signed-in devices, including headless peers, automatically sync [Ed settings](#writing-guidance-and-skills) alongside Scratch and IME. No new login is needed after an upgrade.

1. Click the network icon to the right of the workspace selector and click **Log in**. Alternatively, run `:login-network` twice on each device. Authorize it in a browser with the same Tailscale account. This registers a persistent node named after the device. Use a personal tailnet. Tagged and shared nodes are excluded.
2. Run `:show-network` or click the network icon between the workspace selector and Explorer on desktop. The panel lists this editor, connected devices, their Open and Recent projects, and pending confirmations. **Last checked** is the last successful pull from that device, not confirmation it received your latest edits. Press Escape to return. In the terminal, run the command again to refresh.
3. A crossed-out cloud means networking is off. A clock means connecting. A plain cloud means the editor is looking for peers. A check mark appears inside the cloud when another editor connects. After a temporary failure, the editor retries automatically, with up to a minute between attempts. If authorization expires, log in again. Only an explicit login can open the browser.

In a local desktop chat, ask Ed “When did Scratch last sync?” or “Are any saves pending?” Ed sees a read-only summary from the start of the turn. It omits device names, paths and credentials. For individual files, use `:show-network`.

Use editors with the same workspace protocol. Version 7 rejects version 6 before transferring project names or tool arguments. When an incompatible peer reports its version, the panel identifies which editor to update. If it closes the connection without reporting a version, check both builds, including any headless editor.

Press `Space W` to choose a project on another device, then choose a file. Use `Space f` to browse again or `:global-search QUERY` to search. The project stays on its device. Running `:close-folder` here moves this view to Recent without closing the project on the other device.

Edits can reach the project's revision history before you save. Switching documents, focusing Ed or leaving the window saves changes to the project device. You can also run `:w`. Wait for **Saved on owner** or check that the tab's unsaved and pending indicators have cleared before closing. If the file changed underneath you, keep your local draft and compare it with the original.

For a remote file, `:w new.md` saves under a new name and leaves the original file in place. Choose an unused path. `:wq` waits for the project device to confirm the save before closing the tab. If you type more while waiting, the tab stays open with your newer edits unsaved.

### Project drafts and independent Scratch

In a remote project, `Space N` creates an unnamed project draft even offline. It survives a restart and reaches the project device when you reconnect. **Other devices can list, search, read and edit the draft once it reaches the project device**, even when the project is in Recent. The draft stays in the project session until you give it a filename with `:w chapter.md`.

Use `Space n` for an independent Scratch draft. An untouched empty tab stays local. When you start writing, the next sync adds the draft to Scratch on your other devices without changing their current workspace. Closing a tab only closes it here. Even drafts closed before the first sync can appear elsewhere. Changes from another device update closed drafts without reopening them. Use `:reopen-closed-tab` to bring one back. Project drafts and GhostText buffers do not join this sync.

Scratch can travel through a third device even if the first and last devices are never online together. If you edit the same draft independently on two devices, each keeps its own text and both versions stay in revision history. Sync does not merge the text or choose a version by timestamp. Compare the drafts on the two devices before combining them yourself.

From Scratch, run `:w @/chapter.md` and choose a remote project. Once the project device confirms the save, the unchanged draft leaves Scratch here and on other devices as they sync. Edits made while you waited or independently on another device survive. Later edits to the file do not sync back to Scratch. If the save is unconfirmed, keep the draft and check the destination before retrying.

### Working with remote files

The same commands work on local projects without signing in. Each command uses the device holding the active project. If that device goes offline, the editor keeps your draft and reports the error instead of running the command elsewhere.

With a project file open, use `:new-file`, `:rename-file` or `:move-file` with a project-relative Markdown path. Moving a file leaves your unsaved edits in the buffer. Use `Space /` and press Enter to [search a remote project](#pickers-and-project-search). Relative Markdown links and images resolve on the project device. Shared images must be visible PNG, JPEG, GIF or WebP files within the project, up to 8 MiB each.

In an empty remote project, use `:new-file chapter.md` to create the first manuscript. If the project device goes offline, `Space f` lists cached manuscripts, including closed drafts. You can keep editing and use History, but you need the project device to confirm a save.

The desktop Explorer shows shared Markdown files and visible folders, including empty ones. Offline, it keeps the last folder tree and lists only cached files. Preview shows the current text of an open tab, including unsaved edits. Desktop tabs show a crossed-out cloud when the project is offline, a cloud with an up arrow while saving, a question mark while checking a lost reply and an exclamation mark when a failed or conflicting write needs your attention. Hover over the tab for details. Terminal tabs use `○`, `↑`, `?` and `!` respectively. Both editors show `•` for unsaved edits alongside the network indicator.

Right-click a folder to create a file, or a file to rename, move or copy a link. Rename and Move open the selected file and wait for Enter. **Copy Absolute Path** uses the project device's folder path when available. **Reveal in File Manager** is local only.

If you move the selection while a PNG uploads, the editor leaves your text alone. Paste the same image again in that tab to reuse the uploaded file if its bytes still match.

After a lost save, create or move reply, the editor checks the destination when the project reconnects, even after a restart. It never repeats the write. If the owner cannot confirm the result, the editor keeps your draft. Check the destination before retrying. Use `:compare-owner` on a remote manuscript to compare it with the saved copy. Press Escape to keep your draft or Ctrl+R to load the displayed copy into the editor. You can undo that change. Neither option writes to disk.

### Asking Ed about a manuscript

In either editor, run `:ask PROMPT` from the manuscript. For a local document you don't need to sign in to the network. On a remote project, the desktop Ed sidebar uses the same manuscript conversation as `:ask`.

To start a request on a remote project, open a shared Markdown file saved on the project device (up to 2 MiB). For an unnamed project draft, first run `:w chapter.md` with an unused name and wait for confirmation. You can ask about subsequent edits before saving them. **Even a help question in manuscript chat sends the current text, including unsaved changes, and selections to the device running Ed.** Ed can send these and project excerpts to OpenAI.

| Where you ask | Where to set `OPENAI_API_KEY` and manage skills | Where Ed saves the conversation | Review across files |
|---|---|---|---|
| Desktop sidebar, local project | This device | Here, shared across project tabs | Review each change set separately. |
| Desktop sidebar, remote project | Project device | On the project device, per manuscript | One decision per file. |
| `:ask` in either editor | This device for local documents, otherwise the project device | On the device running Ed, per manuscript, separate from local sidebar chat | One decision per file. |

Set the key before starting the editor that runs Ed. That editor also supplies the manuals for `$help` and runs `/web` searches. In the remote sidebar, `/ed skills` lists the project device's skills. Use a local desktop chat on that device to edit or restore them. `/handoff` is available only in local desktop chat.

In manuscript chat, Ed sees unsaved text only for the active manuscript. From a saved project file, Ed can also search and read other project files **from disk**, even if you have those files open with unsaved changes. This includes UTF-8 text files up to 2 MiB, excluding hidden and ignored paths, symbolic links and binary files. **Ed can send excerpts from `notes.txt` to OpenAI.** Only saved Markdown files qualify for multi-file edit proposals in this chat.

Ed cannot use Code Mode, search your editing history or past chats with tools, inspect network status, create a Scratch tab, propose file operations or read a Git or jj diff here. You can still browse conversations and review commits yourself.

The remote sidebar streams the answer and shows up to 15 previous exchanges (256 KiB total). Use `/history` to find older conversations or `/new` to start a new one. In the editor, use `:cancel` to stop generation.

If the connection drops, the editor tries to continue reading the same reply without starting another model request. Before sending your question again, check `:ask /history` and use `:ask /resume` to retrieve the latest completed answer. If you see **Ed busy**, wait for the current request to finish. The device running Ed handles one manuscript request at a time per manuscript and up to four across manuscripts.

After an answer, use `:ask /btw QUESTION` for a side conversation. Ed sees a snapshot of the conversation without a new copy of the manuscript or access to tools. Follow-up questions stay in that conversation until `:ask /back` returns to the main answer.

Use `:ask /history` to browse completed exchanges for this manuscript or `:ask /search QUERY` to find a phrase in a prompt or answer. Results show 20 exchanges per page. Use `:ask /history 2` or `:ask /history 2 QUERY` for the next page.

In the remote sidebar, `/history` opens the conversation list and `/search QUERY` searches this manuscript's chats. Use Page Down and Page Up to change pages. Sidebar `/history` takes no arguments. Type `/btw QUESTION`, `/back` and `/resume` directly in the sidebar.

In Ed history on desktop, press `r` to rename a conversation or `R` to ask Ed on the project device for a title. Edit the suggestion, then press Enter to save on that device or Escape to cancel. For remote projects, history stays within the current manuscript.

Use `:ask /resume` for the latest answer or `:ask /resume 4:1` with an ID from the results. Your next question continues that conversation. Browsing, searching and resuming do not start a model request. Even on another device, unanswered proposals reopen if the draft matches the original with exactly the accepted edits applied. Otherwise you can still read the answer.

Review each suggestion with `:accept` or `:decline`, or use `:accept all` for the remaining manuscript suggestions. In the terminal, press Escape to close the preview before each command. `:cancel` drops unanswered suggestions and keeps accepted edits. **Accepting an edit changes the buffer.** Use `:w` to save immediately. Switching documents or leaving the desktop window can also save the file automatically. Session checkpoints retain offline decisions for delivery after reconnecting. On desktop, `:lint-project` checks shared Markdown files with this device's textlint and skips stale results. Use `:cancel-review` to end that review.

For edits across files in manuscript chat, clear the selection before asking from a saved project file. Ed can propose up to 100 edits per request across saved Markdown files. Open each listed file to review it. Each decision covers one file. Even `:accept all` applies only to the active manuscript. If its text has changed, ask Ed for a new proposal.

### Reviewing commits and managing the network

Save first, then use `:review MESSAGE` to preview a Git or jj commit. Escape closes the preview without answering. Within ten minutes, use `:commit` to authorize the reviewed commit once, `:decline` to refuse it or `:cancel` to stop the review. Git records the active manuscript. A jj commit covers the entire reviewed change, so check every path. If the reply is lost, the editor asks the project device for confirmation without repeating the commit. If it remains unconfirmed, check the repository on the project device before trying again. F12 opens a shell on the device you're typing on.

To serve a project without a window, quit the editor and run `ut --login --headless [folder]` on the device holding the files. Confirm sharing in the terminal, then open the Tailscale URL in a browser on any device. The folder opens in the existing session; it does not limit sharing to that folder.

Use `ut --login` alone to sign in and exit. On subsequent starts, `ut --headless [folder]` uses the saved identity without prompting. The desktop binary `untitled` accepts the same options. Stop the headless process before opening that session interactively.

Run `ut --status` or `untitled --status` in another terminal to check the running editor's connection, peer count, remote projects and pending writes and reviews. This works with the desktop, terminal and headless editors. The command does not start a connection. If no editor is reporting, it cannot tell whether you have a saved login.

For a pending save or move, **Open draft** returns to the original tab if it is still open, even in another workspace. It does not retry the write. In the terminal, select the row and press Enter.

**Log out** or `:logout-network` stops sharing and removes the local identity. Unlike a temporary disconnect, logout ends automatic verification. `:show-network` keeps the last 64 **At logout** notices locally. Check any listed files and commits on the project device before retrying. **Dismiss** (Enter in the terminal) removes only that reminder. It never confirms or resends a write or review decision.

To log out from a terminal, stop the editor (including `--headless`) and run `ut --logout` or `untitled --logout`. This works offline and keeps your drafts and revision history.

Logout does not erase copies already transferred. Remove the registration separately in the Tailscale admin console. The unencrypted `session.sqlite` holds private keys, so keep it local. Portable backups omit the keys. Sign in again after restoring one.

## Pickers and project search

<kbd>Space</kbd> <kbd>b</kbd> shows the first nonblank line of each buffer, including unsaved drafts. It shows only enough parent directories to distinguish open files. Filtering searches the full path without changing the displayed name.

For local files, <kbd>Space</kbd> <kbd>f</kbd> and <kbd>Space</kbd> <kbd>F</kbd> list files that look like UTF-8 text in the first 512 bytes, regardless of extension. They look for the preview line in the first 8 KiB. Use `:open` to bypass this local filter. On a remote project, `:open` cannot bypass the project device's sharing rules.

In either file picker, <kbd>Ctrl</kbd>+<kbd>s</kbd> opens the selection below the current pane and <kbd>Ctrl</kbd>+<kbd>v</kbd> opens it to the right. <kbd>Ctrl</kbd>+<kbd>t</kbd> toggles the preview in both frontends. The desktop editor also accepts <kbd>Ctrl</kbd>+<kbd>p</kbd>. Plain <kbd>p</kbd> filters the file list.

Press <kbd>Space</kbd> <kbd>/</kbd> or use `:global-search QUERY`. For a project on another device, press Enter to search its shared Markdown files and [unnamed project drafts](#project-drafts-and-independent-scratch). Independent Scratch drafts, revision history and conversations stay out of those results.

Local search updates as you type. It searches files from the same root as <kbd>Space</kbd> <kbd>f</kbd>, plus drafts, closed scratch tabs, saved revisions and Ed conversations in the current workspace. File discovery respects ignore files. Search uses unsaved tab text and excludes GhostText. Matches are literal, with smart case for documents and exact case for conversations. Ed's `search` tool only searches sources Ed already has permission to read.

Use <kbd>Tab</kbd> / <kbd>Shift</kbd>+<kbd>Tab</kbd> to change sources without retyping. **All scratch** includes other workspaces. Results arrive independently. An ellipsis marks a running source, and `+` means moving near the end asks for another page.

Select a result with <kbd>↑</kbd>/<kbd>↓</kbd> or a click, then press <kbd>p</kbd> to toggle its read-only preview, as in Explorer. Press <kbd>←</kbd> or <kbd>→</kbd> to return to the query, where `p` types a letter. <kbd>Ctrl</kbd>+<kbd>t</kbd> works in either place.

With a result selected, `y` copies a Markdown link to the current document and `Y` copies a permalink to the matched revision. Neither includes a quote. On desktop, `q` adds the matching line or chat excerpt to your Ed draft with a permalink when available. For unopened files it uses a live link. Search keeps focus so you can collect more quotes. Nothing is sent until you send the draft. Check excerpts before sending, especially from **All scratch**: the text you quote can come from outside Ed’s normal scope.

Ask Ed to “show results for rain in the Search panel” to start the same local search. For that query, the panel skips the message you just sent, even when you switch to Chat. The panel sends no results back to Ed. If you switch tabs or start a new draft in chat before Ed opens the panel, the request leaves your work in place.

Press <kbd>Enter</kbd> to jump to a match. Scratch tabs open in their original workspace. A historical revision opens as a new scratch copy, leaving the original untouched. A conversation opens at the message in Ed on desktop; in the terminal, Enter toggles expanded context. Press <kbd>Space</kbd> <kbd>/</kbd> again in the same workspace and search root to return to the results, or <kbd>Esc</kbd> in search to dismiss them.

## Tabs

Switching to another document in either editor or focusing Ed on desktop saves the file you leave, including Markdown formatting. Reordering tabs alone does not save. Untitled drafts stay in the session. If the file changed on disk or text conversion is still in progress, the editor keeps your unsaved edits.

When you save a local or remote file, the editor adds a missing final newline, including in JSON and JSONC. It follows the last line ending (LF or CRLF), or uses LF if there is none. Empty files stay empty, and saving preserves trailing blank lines. This rule does not apply to draft sync or GhostText form submission.

In either editor, `:select-tab N` focuses the tab at position N and `:move-tab N` moves the active tab there. Positions start at 1. On desktop you can also drag a tab, including a background tab. Reordering changes only the current window's tab strip. Both panes keep their documents. The buffer picker (`Space b`) and saved sessions keep the original document order.

`gn` (`:goto-next-buffer`) and `gp` (`:goto-previous-buffer`) follow the displayed order, just like scrolling vertically over the tabs. They wrap at either end and change only the focused pane. For example, with tabs B A C and B active, `gn` goes to A and `gp` or `2gn` goes to C.

Use `:close-other-tabs` to keep the active tab or `:close-all-tabs` to leave one empty draft. Both commands ask before discarding unsaved changes. In the terminal, press `y` to discard or `Esc` to cancel. Unlike `:qa`, they keep the editor open. `:copy-file-path` and `:copy-relative-path` copy the active file's path. On desktop, `:reveal-in-file-manager` reveals that file. The tab menu acts on the clicked tab instead.

<kbd>Ctrl</kbd>+<kbd>Tab</kbd> and <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Tab</kbd> switch to the next and previous editor tabs. If your terminal intercepts these shortcuts, use `gn` and `gp` instead.

<kbd>Ctrl</kbd>+<kbd>1</kbd> through <kbd>Ctrl</kbd>+<kbd>8</kbd> select tabs from left to right in the focused pane. <kbd>Ctrl</kbd>+<kbd>9</kbd> always selects the rightmost tab, as does any number greater than the tab count. `:select-tab 9` selects position 9 exactly. Use <kbd>Cmd</kbd> instead of <kbd>Ctrl</kbd> on macOS. These shortcuts also work in Insert mode and in terminals that report the modifier separately.

In either editor, `:reopen-closed-tab` reopens the most recently closed tab. Repeat to reopen older tabs, even after restarting. Named files reopen from disk; unnamed and GhostText drafts reopen with their previous text. On desktop, <kbd>Ctrl</kbd>+<kbd>T</kbd> opens a new draft in Scratch and <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>T</kbd> reopens the last closed tab. Use <kbd>Cmd</kbd> instead of <kbd>Ctrl</kbd> on macOS. The **+** button adds a draft to the current project or, outside a project, to Scratch.

| Key or command | Where | Action |
|---|---|---|
| <kbd>Space</kbd> <kbd>n</kbd> / `:new` | GUI and terminal, Normal or Select | Switch to Scratch and open a new draft in Insert mode. |
| <kbd>Space</kbd> <kbd>N</kbd> / `:new-in-project` | GUI and terminal, Normal or Select | Open a new draft in Insert mode in the current project or, outside a project, in Scratch. |
| <kbd>Space</kbd> <kbd>q</kbd> / `:q!` | GUI and terminal, Normal or Select | Close the current tab without saving. |
| Middle-click a tab | GUI and terminal | Close that tab without saving, like <kbd>Space</kbd> <kbd>q</kbd>. |
| `:open PATH` | GUI or terminal | Select or open a file tab. |
| `:new-file PATH` | GUI or terminal | Create an empty file in the current project and open it. |
| `:rename-file PATH` / `:move-file PATH` | GUI or terminal | Rename or move the current project file, keeping its history and unsaved edits. |
| `:w PATH` | GUI or terminal | Name and save a scratch tab, or save a file under a new name. |

In a project, `:open`, `:open-folder`, `:w` and `:wq` resolve relative paths and complete them with <kbd>Tab</kbd> from the project root. For example, `:w chapters/intro.md` saves a scratch tab in `chapters/`. Outside a project, relative paths start in the working directory.

For `:new-file`, `:rename-file` and `:move-file`, use an existing folder and an unused filename relative to the project root. For example, `:rename-file chapters/intro.md` keeps the file in `chapters/` and `:move-file intro.md` puts it at the root. Press <kbd>Enter</kbd> to run the command or <kbd>Esc</kbd> to cancel.

| Where | Gesture | Action |
|---|---|---|
| Tab bar (GUI and terminal) | Left-click a tab | Show that tab in the focused pane. |
| Tab bar (GUI and terminal) | Scroll up or down | Switch to the previous or next tab in display order, wrapping at either end. |
| Tab bar (GUI) | Scroll horizontally | Reveal off-screen tabs without switching buffers. Switching tabs also brings the selected tab into view. |
| Tab bar (GUI) | Right-click a tab | Copy its full or project-relative path, reveal the file, split right or down, close tabs, or reopen a closed tab. Closing multiple tabs asks for confirmation if any have unsaved edits. |

## Mouse controls

For clicks and scrolling on the tab bar, see [Tabs](#tabs).

In the desktop editor, clicking the indentation before a wrapped continuation places the caret on that row's first character. The primary caret moves over 80 ms after a single click or keyboard navigation. Typing and IME composition update it immediately. Wheel scrolling covers the same distance over 125 ms, with a quick start and a gradual stop.

| Where | Gesture | Action |
|---|---|---|
| Window (GUI) | Drop files from a file manager | Open each file in a tab, reusing existing tabs. The last file opened becomes active. Directories are ignored. |
| Document (GUI and terminal) | Left-click | Focus the pane and place a single cursor at the clicked position. |
| Document (GUI and terminal) | Left-drag | Select from the pressed character through the character under the pointer. |
| Document (GUI) | Right-click a selection | Cut, copy, search, or quote in Ed without sending. |
| Markdown (GUI) | Right-click a link, image, task or table | Open or copy the target, toggle the task, or format or collapse just that table. **Copy Image** copies the full-size color image, while **Copy Image Path** copies its Markdown destination. |
| Document (GUI and terminal) | Double-click / triple-click | Select the word (<kbd>m</kbd> <kbd>i</kbd> <kbd>w</kbd>) / the logical line, including its line ending if present. |
| Markdown task marker (GUI and terminal) | Left-click inside the brackets | Toggle that task without changing modes in Insert mode. Clicking a bracket or the label only places the cursor. |
| Document (GUI and terminal) | Scroll up or down | Scroll the text under the pointer. If the cursor would leave the viewport, it moves to the nearest visible row. |

## Built-in Japanese input

| Key or command | Where | Action |
|---|---|---|
| <kbd>F2</kbd> | Normal mode | Enter Insert mode with Japanese input on. |
| <kbd>F2</kbd> | Insert mode, supported prompts and pickers | Toggle Japanese input. Turning it off confirms pending text as displayed, just like <kbd>Eisuu</kbd>. |
| <kbd>Eisuu</kbd> (<kbd>F13</kbd>) / <kbd>Kana</kbd> (<kbd>F14</kbd>) | Normal or Insert mode, supported prompts and pickers | <kbd>Eisuu</kbd> confirms pending text as displayed and turns Japanese input off. It leaves Normal mode unchanged. <kbd>Kana</kbd> turns Japanese input on and enters Insert mode from Normal mode. |
| <kbd>Shift</kbd> + letter | Japanese input | Type literal English while holding Shift. Release Shift to resume kana input without confirming the preedit. |
| Tap <kbd>Shift</kbd> alone | Literal English started by an uppercase key reported without Shift | Confirm the English and resume kana input. |
| <kbd>Space</kbd> | Japanese text pending | Open candidates or select the next candidate. With English-looking input, confirm it as typed and insert an ASCII space instead. |
| <kbd>Shift</kbd>+<kbd>Space</kbd> | Japanese text pending | Select the previous candidate or explicitly open candidates, even for English-looking input. |
| <kbd>Tab</kbd> / <kbd>Shift</kbd>+<kbd>Tab</kbd> | Japanese text pending | Cycle forward / backward through clauses. From live conversion, Tab opens candidates on the second clause and Shift+Tab on the last, only if there are multiple clauses and the text can stay unchanged. On desktop, Tab accepts a visible phrase prediction first. |
| <kbd>Up</kbd> / <kbd>Down</kbd> | Candidate panel | Move to the previous / next clause without losing selections. |
| <kbd>Left</kbd> / <kbd>Right</kbd> | Candidate panel | Shorten / lengthen the focused clause by one reading character; reconvert only the affected clauses. |
| <kbd>Up</kbd> / <kbd>Down</kbd> / <kbd>Left</kbd> / <kbd>Right</kbd> | Preedit without a candidate panel | Keep the pending text without confirming it or moving the editor caret. |
| <kbd>1</kbd>–<kbd>9</kbd> | Candidate panel | Pick the numbered candidate for the focused clause and confirm the whole preedit. |
| <kbd>Ctrl</kbd>+<kbd>J</kbd> / <kbd>Ctrl</kbd>+<kbd>I</kbd> or <kbd>Ctrl</kbd>+<kbd>K</kbd> | Candidate panel | Show hiragana / katakana for the focused clause without confirming. |
| <kbd>Ctrl</kbd>+<kbd>J</kbd> / <kbd>Ctrl</kbd>+<kbd>K</kbd> | Preedit without a candidate panel | Show hiragana / katakana without confirming. |
| <kbd>Ctrl</kbd>+<kbd>r</kbd> | Editor candidate panel | Open dictionary registration for the focused kana clause. |
| <kbd>Enter</kbd> | Japanese text pending | Confirm the displayed text without inserting a newline or running the prompt. |
| <kbd>Backspace</kbd> | Japanese text pending | Return from candidates or transliteration to the reading first. Otherwise, delete one reading character, not one romaji keystroke, and update the preview. English input is deleted as typed. |
| <kbd>Esc</kbd> | Japanese text pending | Return from candidates or transliteration to the reading; press again to discard it. |
| <kbd>Tab</kbd> / <kbd>Shift</kbd>+<kbd>Tab</kbd> | Candidate panel | No action. |
| <kbd>Enter</kbd> / <kbd>Esc</kbd> | Dictionary registration panel | Save the spelling and return to candidates / cancel registration. If still composing a spelling, act on that composition first. |
| `:open-ime-dictionary` | GUI or terminal | Open the shared user dictionary in a tab, creating it with instructions and examples if needed. |
| <kbd>z</kbd> <kbd>/</kbd>, <kbd>z</kbd> <kbd>.</kbd>, <kbd>z</kbd> <kbd>h</kbd>, <kbd>z</kbd> <kbd>j</kbd>, <kbd>z</kbd> <kbd>k</kbd>, <kbd>z</kbd> <kbd>l</kbd> | Kana input | Type `・`, `…`, `←`, `↓`, `↑`, `→`, respectively. |
| <kbd>,</kbd>, <kbd>.</kbd>, <kbd>?</kbd>, <kbd>!</kbd> | Kana input | Type `、`, `。`, `？`, `！` and open candidates. The punctuation stays attached to the last clause. |
| <kbd>-</kbd> | Kana input | Type the long vowel mark `ー`. |

`[あ]` in the status line shows that Japanese input is on. Type `nihongo` to see `日本語` at the caret without pressing <kbd>Space</kbd>. The underlined preedit wraps inline, shifts following text, and appears at every caret; the candidate panel opens below the primary caret only. No system IME or separate dictionary installation is needed.

**Phrase prediction (desktop).** By default, the built-in IME suggests the most recent local match from up to 256 phrases saved across restarts. It learns phrases from single-caret document input in both the desktop and terminal editors, excluding GhostText and prompts. Confirm `yorosikuonegaisimasu.` with <kbd>Enter</kbd>, start a new line and type `yo`. Press <kbd>Tab</kbd> to accept the faint suggestion or keep typing. An arrow shows the full replacement when the live conversion differs. <kbd>Space</kbd> still opens the usual conversion panel. Accepted phrases count as typed text in both modes.

Local prediction and Decisions share the same history. When you confirm a live conversion or keep typing after punctuation, the IME remembers the whole commit, consecutive commits joined within a sentence, and individual conversion clauses. Each entry needs a reading of at least three characters and a spelling of at most 80 characters. Whole and joined phrases take priority over their clauses.

`:toggle-ime-decisions` turns OpenAI Decisions on or off. It starts off and the session remembers your choice across restarts. **With Decisions on and `OPENAI_API_KEY` set, typing can trigger paid requests automatically.** When the reading matches history, the app sends the reading, up to 160 preceding characters from one line, and up to eight matching phrases, which may come from other tabs or earlier sessions, including terminal sessions. Decisions can choose a phrase or decline. If the key is missing or the request fails, the IME uses the most recent local match.

Supported prompts and pickers are the regex prompts (<kbd>s</kbd>, <kbd>K</kbd>, <kbd>Alt</kbd>+<kbd>K</kbd>), document search (<kbd>/</kbd>, <kbd>?</kbd>), project search, and the file, buffer, and heading pickers. `:open`, `:w`, `:new-file`, `:rename-file` and `:move-file` support Japanese input in the path argument, not the command name. In the terminal, preedit appears in the status line, with candidates above it. On desktop, candidates appear in the same popup as the prompt. Once you confirm the conversion, the prompt's usual submit and path-completion keys apply. The [desktop file browser](#desktop-file-browser) also supports Japanese input in its sidebar filter.

For mixed text, type `sorosoro`, hold <kbd>Shift</kbd> for `EOS`, release it, then type `de`. The Japanese text and `EOS` all stay pending. <kbd>Space</kbd> converts the Japanese runs separately, and clause navigation skips `EOS`. Clause resizing cannot cross the English run. <kbd>Esc</kbd> closes the candidate panel and restores the reading; press it again to discard the whole preedit. <kbd>Enter</kbd> confirms all of it in one Undo step. To type an English word with mixed case, such as `GitHub`, use <kbd>Eisuu</kbd> (<kbd>F13</kbd>) to turn off Japanese input first.

The GUI and terminals that send Shift release events (for example, via the Kitty keyboard protocol) resume kana input on release. In legacy terminals, Shift release and standalone Shift taps are invisible. The editor infers Shift from uppercase characters there and resumes kana input on the next key reported without Shift. It cannot distinguish Caps Lock from Shift when the terminal sends only the resulting uppercase character.

Each open tab keeps its own pending text and selected candidate. Switch [tabs](#tabs) by keyboard, click, or scroll, then return to continue composing. In the terminal, clicks and scrolling over the candidate panel have no effect. Use the number keys to pick a candidate. Clicking in the document or pasting still discards pending text.

While choosing a candidate, starting a literal English run restores the reading without confirming it. Other characters that are not candidate shortcuts confirm the displayed text and start a new reading with that character. The candidate panel ignores other editing shortcuts. Outside candidate selection, navigation and editing shortcuts other than tab switching and the arrow keys discard pending text before acting. Input that cannot be read entirely as romaji (such as `test`) is shown as typed; this is not English dictionary matching. Japanese input turns off when leaving Insert mode. Each confirmation is one Undo step, whether it confirms the live preview or a candidate. Unconfirmed text is not part of Undo. At 128 pending input characters, the next input key starts a new reading after confirming the previous one.

English-looking input keeps ASCII punctuation. Letters, digits, spaces and these symbols stay half-width, including in conversion candidates: `` () ' " : ; # $ % & @ \ ^ _ ` | * + / < = > ``. After a digit, `.` and `,` also stay half-width and do not open candidates (for example, `1.2.3` and `1,000`).

Press <kbd>Space</kbd> after `きょう`, `あした`, `きのう`, a weekday such as `げつよう`, or a valid month/day such as `12/7` to get `m/d(曜)` (one Japanese weekday character) and `yyyy-mm-dd` candidates. Dates use local time: weekdays offer the next occurrence including today, followed by the same day of the previous calendar week (starting Monday). Month/day uses the current year.

The desktop app disables the OS IME throughout the window, even when you switch to direct input. The embedded terminal accepts direct input and pasted text, so paste Japanese text there.

The Windows GUI treats **Eisuu** (Alphanumeric or IME Off) and **Kana** (Hiragana, Kana or IME On) as F13 and F14. The macOS GUI does the same for JIS **Eisuu** and **Kana** events delivered to the editor, including Karabiner-Elements' `japanese_eisuu` and `japanese_kana`.

The terminal editor only receives what the terminal forwards. Some terminals cannot distinguish <kbd>Shift</kbd>+<kbd>Space</kbd>, <kbd>Ctrl</kbd>+<kbd>J</kbd>, or <kbd>Ctrl</kbd>+<kbd>I</kbd> from other keys. With no preedit, the editor's ordinary shortcuts still apply. If your terminal can remap the keys, configure them to send F13 (`ESC [ 25 ~`) and F14 (`ESC [ 26 ~`), respectively.

Explicit conversion starts with Shizuku's clause boundaries, with a limited preference for previously corrected boundaries. The highlighted clause is the one the candidate panel applies to. Shortening the last clause creates a new clause; lengthening a clause can absorb the next one. <kbd>Enter</kbd> confirms all clauses together.

Dictionary registration accepts a pasted single-line spelling or text composed with the built-in IME. Saving adds the word as a common noun and selects it in the original candidates; it does not insert it into the document until the next confirmation. A save error leaves the registration field intact.

Only explicit candidate picks and manual boundary corrections affect conversion ranking. The desktop and terminal editors share `ime.sqlite` next to the session database. It stores these preferences, readings, confirmed text (including whole sentences), confirmation counts and last confirmation times in plaintext, even when Decisions is off. On Linux the default location is `~/.local/state/untitled/ime.sqlite` (under `$XDG_STATE_HOME` if set). The editors ignore the old `ime-history-v1.json` and leave it untouched. To clear IME history, quit both editors and delete `ime.sqlite` and its `-wal` and `-shm` files if present. Keep `session.sqlite` to retain your tabs and edit history.

The user dictionary is a UTF-8 TSV file. Separate the kana reading, spelling, and optional part of speech with <kbd>Tab</kbd>. The supported parts of speech are `noun` (default), `proper-noun`, `adverb`, `person-name`, `surname`, `given-name`, `organization-name`, `place-name`, `prefix`, `suffix`, and `counter`. The dictionary does not generate inflections.

On Linux the file is `$XDG_DATA_HOME/untitled/ime-dictionary.tsv` (`~/.local/share/untitled/` by default). Changes saved with `:w` apply on the next conversion, including live conversion and words within a sentence. Changes saved in another editor are also picked up on the next conversion; an invalid external edit leaves the last successfully loaded dictionary in use.

## Next edit suggestions

Run `:toggle-suggestions` in the desktop editor to turn suggestions on or off. They start off. The session remembers your choice and the status line shows `NES` while enabled. Set `OPENAI_API_KEY` before launch. NES uses `gpt-6-luna` in Fast mode, billed at twice Luna's standard rates. `OPENAI_NES_MODEL` overrides the model independently of Ed. NES requests Fast mode only for `gpt-6-luna` and disables reasoning for both Luna and `gpt-6.1-terra`.

**When enabled, NES automatically sends text from open tabs to OpenAI, including unsaved edits, scratch tabs and GhostText fields.** Each request can incur charges, even if you dismiss the suggestion or receive no suggestion. Close sensitive tabs or turn NES off before typing. Turning it off discards pending results but cannot recall text already sent.

In Insert mode with one caret, pause for 200 ms after editing to request a short continuation. NES waits for IME input to be committed. Press <kbd>Tab</kbd> to insert the faint text and immediately request another suggestion, or <kbd>Esc</kbd> to dismiss it and stay in Insert mode. Without a suggestion both keys work as usual. Moving the caret, starting composition, switching tabs or changing any open text invalidates the suggestion. Each acceptance takes one Undo step.

NES sends up to 8 KiB from other open tabs in the same project, most recently visited first, then up to 4 KiB before and 1 KiB after the caret. Outside projects it uses only the active tab. These limits count UTF-8 text before JSON encoding. On Luna and Terra, NES marks the end of the other tabs as the prompt cache boundary. An unchanged prefix of at least 1,024 tokens can be reused while you edit the current tab. NES runs one request at a time, limits output to 256 tokens and sends no chat or document history.

**NES always saves request and response JSON in plaintext** in `suggestions.sqlite` beside the session database. This includes the draft excerpts above. NES omits authorization headers and HTTP error bodies. Turning NES off does not erase earlier records. To clear them, quit the editor and delete `suggestions.sqlite` and its `-wal` and `-shm` files if present.

Each row records the model, reasoning effort, service tier, API latency in milliseconds, token and cache counts when available, and request, display and decision times. `accepted` means Tab, `dismissed` means Esc and `ignored` means a displayed suggestion disappeared for another reason. `stale` means invalidated before display, `empty` means no usable insertion and `error` means the request or decoding failed. An unfinished request or suggestion stays `pending`.

To compare only suggestions you saw, run this query against `suggestions.sqlite`:

```sql
SELECT model, outcome, count(*) AS suggestions, round(avg(latency_ms)) AS avg_ms
FROM suggestions
WHERE displayed_at IS NOT NULL AND decided_at IS NOT NULL
GROUP BY model, outcome;
```

## Desktop chat

The following instructions describe the **local desktop sidebar**. For a project on another device or for `:ask`, see [Asking Ed about a manuscript](#asking-ed-about-a-manuscript).

From the manuscript, `:new-chat`, `:list-chats`, `:search-chat`, `:search-all-chats` and `:read-chat` open Ed at a new conversation, the conversation list, either search scope or the latest message. `:copy-chat` copies the conversation as Markdown. `:copy-chat-message` copies the message in the reader or the latest message. **`:send-chat` sends the current draft or retries a pending request** with the same access to open documents as pressing Enter in Ed. `:stop-chat` stops the reply.

Press <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>E</kbd> or run `:ed` (also `:chat`) to show or hide Ed on the right. Set `OPENAI_API_KEY` before launching the GUI. Ed defaults to `gpt-6.1-terra` with `low` reasoning effort. Set `OPENAI_CHAT_MODEL` to choose another model that supports function calling. Other models use their own default reasoning effort.

The ring beside the message box shows how much of the model’s context window the last reply used. Hover over it or press <kbd>Shift</kbd>+<kbd>Tab</kbd> in the draft to see the percentage. Ed uses the total tokens the API reports for the final request, including input and output. Typing a draft does not change the ring. It shows `?` until Ed receives usage for this conversation in the current session, or if the model limit is unknown.

To ask about a passage, select it and press <kbd>Space</kbd> <kbd>r</kbd>, run `:quote`, or right-click and choose **Quote in Ed**. Ed inserts the primary selection into the draft without sending it. Add your question and press <kbd>Enter</kbd> to send.

Start the draft with `/` for commands, `/ed` for management commands, or `$` for loaded skills. Type any part of a name: `/sto` matches `/history` and `$ght` matches `$tighten`. Select with ↑ or ↓ and press <kbd>Tab</kbd>, or click a row, to complete without running it. With multiple matches and no selection, Tab extends a shared prefix but leaves a partial match intact. <kbd>Esc</kbd> closes the list without clearing the draft. <kbd>Shift</kbd>+<kbd>Enter</kbd> inserts a newline. <kbd>Enter</kbd> runs the command or skill as typed.

Press <kbd>Enter</kbd> with just `/`, `/ed` or `$` in the draft to list commands, management commands or loaded skills locally. `$` alone opens the same list as `/ed skills`.

`/new`, `/history`, `/copy`, `/quote` and `/search` run locally. `/search 第三章 結び` opens an editable search across all conversations for the whole phrase, including the space. `/search` alone opens an empty search field.

### Git and jj diffs and commits

Ed uses Jujutsu (jj) when `.jj` and `.git` share a folder. It never falls back to Git in a jj workspace.

To review a tracked manuscript **without sending the diff to OpenAI**, run `/commit MESSAGE` in Ed or `:review MESSAGE` in the editor. Both prepare a preview for `:commit`. With no message, `/commit` opens the local commit card for a local manuscript or prompts for the message in `:review` for a manuscript on another device. The chat examples below apply to local projects.

Ask in your own words. For example, `Git の差分を見せて` or `Show the Git diff` asks for a summary. `今日はこのへんで。コミットしておいて。` or `Commit this file` asks for a commit proposal.

In the main chat, the model decides when to read a diff and can misinterpret your request. Reading a diff sends the current file’s full changes since Git HEAD or the merged parents of jj’s `@` to OpenAI **without a first-use notice or a sharing prompt**. This includes deleted passages and changes outside your selection. Other files’ names and contents stay out of the diff tool’s response. Ed ignores Git replacement objects and marks a missing final newline on the affected side of the diff.

**Saving and committing are separate steps.** [Focusing Ed](#tabs) normally saves the manuscript and formats Markdown. `:send-chat` also attempts that save before capturing the manuscript when it moves focus to Ed. Only if edits remain unsaved does Ed offer **Save and view diff**. You can edit the commit message before confirming. Esc cancels without undoing a save or recalling a sent diff.

In jj, **Commit** records all listed files, replaces the current description and starts an empty change on top. Review the full list of saved changes, including newly tracked files and deletions. The suggested message covers only the open file. Ed snapshots the workspace locally for review without advancing `@`. If the snapshot changes before confirmation, review again. In a colocated repository, Ed updates Git HEAD and the index, so unstage Git changes first.

Set `user.name` and `user.email` in your jj user config. Use Terminal (F12) for signed, conflicted or shared changes, changes with descendants, bookmarks or tags, and workspaces with repository-specific settings, scoped config or custom tracking rules.

In Git, **Commit** records only the open manuscript.

Ed displays the author and committer from Git locally and never changes your Git settings. If either name or email is missing, you can preview the diff but cannot commit. Open Terminal (F12), set the missing values in the manuscript repository with `git config user.name "Your Name"` or `git config user.email "you@example.org"`, then reopen `/commit`.

Ed keeps other files staged and refuses a staged manuscript, detached HEAD, conflicts and operations in progress. If the branch, commit, identity or manuscript changes, review again. Signing, hooks and potential content conversions are preview only. Use your usual Git client for these, branch management and pushes.

If Ed reports `recorded …, but index update failed` or `recorded …, but HEAD reflog update failed`, **the commit already exists. Do not retry it.** Compare the reported ID with `git log -1`. For an index failure, also check `git status` and `git diff --cached` before continuing.

#### Windows cannot verify WSL ownership

The Windows app checks repository ownership on Windows, even when you open a folder in WSL. Ed and Git markers use the same check. A repository that works in a Linux terminal can still fail this check. Neither the WSL user's `~/.gitconfig` nor the repository's own `.git/config` grants trust to the Windows app.

In **Windows PowerShell**, outside the repository, check existing entries with `git.exe config --show-origin --get-all safe.directory`. An empty entry resets earlier approvals. If the exact path is already effective, check that the app and Git use the same Windows home and global configuration before adding anything.

Only if you trust the checkout and everyone who can modify it, add its exact root to your Windows user configuration. Replace the example with the path in Ed's local notice. Keep the same share name (`wsl.localhost` or `wsl$`) and distribution. Do not use `*` or a parent wildcard.

```powershell
git.exe config --global --add safe.directory '//wsl.localhost/Ubuntu/home/me/project'
```

Retry `/commit` with a saved change to a tracked file. Check the diff and Git markers, then press Esc to cancel. To remove the exception, run `git.exe config --global --fixed-value --unset-all safe.directory '//wsl.localhost/Ubuntu/home/me/project'` with the same path. If you don't trust the checkout, leave the check in place.

### Conversation history and handoff

Click the speech bubble in Ed’s header to keep your main draft in place, or send `/btw` to open a side chat inline. Send `/btw Could the two notebooks be a clue?` to ask immediately. Open a speech-bubble row to continue it in the shared message box. Only one row opens at a time. While it’s open, the shaded box sends to BTW and keeps its own draft. Ed sees the conversation and recorded Review decisions as they were at the fork, plus subsequent messages in the side chat. It has no tools in BTW. Quote manuscript text explicitly with Ctrl+Q. Ctrl+C stops only the current reply.

Click the header bubble again or press Esc in Normal mode to return. To bring a passage back, press Tab, select text in the message reader and press `q`. Ed appends the quote to the main draft without sending it. Ctrl+L marks each side chat with a speech bubble under its original conversation. Enter resumes it with its own draft. Ed stores the snapshot and side messages locally in `chat.sqlite`. Side messages are searchable as past conversations, but aren't added to the main chat or its handoff automatically.

Send `/handoff` alone to continue in a new conversation for the same document. The ring suggests it at 80% usage. Nothing switches automatically. Finish any reply and linked Review first. Ed sends the conversation and available Review decisions to the chat model without tools. It generates an **Editorial brief** and titles for both conversations, keeping manual titles. The latest comparison stays intact. Press Esc or Ctrl+C to discard a pending result. Editing the command or leaving the prompt also cancels it. An API call already in progress may still incur charges.

In History (Ctrl+L), press → or `l` to expand the selected conversation, then again to select its parent. Ancestors appear nearest first. Press ← or `h` to return and again to collapse. Enter on an ancestor opens the original at that branch; Enter on a top-level conversation opens the latest message. The brief and the original link to each other. Sending in the original always appends to the end. See [what Ed can search across handoffs](#what-ed-can-read).

Ed suggests a title in the background after the first completed reply. It sends that exchange without tools, using the chat model unless you set `OPENAI_TITLE_MODEL`. If there’s no clear topic or the request fails, History keeps showing the first line. Opening History, editing drafts and switching conversations never request titles.

On any History row, including an ancestor, press `r` to rename locally or Shift+R to ask Ed for an editable suggestion from the current title and up to eight recent messages. Ed excludes the unsent draft and doesn’t read the manuscript for naming. Use F2 for Japanese input. Enter and Esc finish or cancel conversion first. Then press Enter to save a nonempty title as manual, or Esc to discard the edit or pending suggestion. A manual title survives later handoffs. Renaming updates all rows and links without changing the brief or history order. Same-name branches from one parent show numbers in creation order.

### Writing guidance and skills

The default [`$help` skill](ED-HELP.md) answers questions about untitled using the manuals bundled with your version. Try `$help Markdown プレビューを開くには？` or ask without the prefix for automatic selection. Click a citation to preview the highlighted line beside the answer without changing tabs.

**Only `/web` at the start of a main-chat request authorizes web search for that reply.** Try `/web $verify When did Rust 1.85 stabilize the 2024 edition?` or omit `$verify` to let Ed choose a skill. `$verify` alone never enables search. `/search` searches saved chats.

Put a short public question on the **first line** (up to 256 characters). A separate agent receives just that question, without `/web` or the skill name, and uses [OpenAI web search](https://developers.openai.com/api/docs/guides/tools-web-search/). It cannot read your tabs, selections or conversation. Put private context or quotes on later lines. Ed still receives the full message and chat as usual. Search requires a compatible chat model and may incur additional charges. Click source links in Ed’s answer to open them in your browser.

Type `$` in Ed to browse installed skills. Use a name at the start of the draft or after `/web`, or ask in ordinary language. Ed can choose at most one skill per request. Alongside `$help`, untitled includes these skills:

| Try | What Ed checks |
| --- | --- |
| `$tighten 会話文はそのままで` | Cut redundant wording without losing the writer's voice, intentional repetition or qualifications. |
| `$translate 英語に。コードはそのまま` | Translate prose consistently while preserving Markdown, code and link targets. |
| `$logic この稟議書で決裁できる？` | Check the opening recommendation, reasoning, double counting and missing evidence that could change the decision. |
| `$consistency 人物の年齢と時系列を確認して` | Compare passages for conflicting facts, names, terminology or dates. |
| `/web $verify Rust 1.85 のリリース日は？` | Check official sources, versions and dates, and flag unverified claims. |
| `$yomiyasu 社外向けの案内文として整えて` | Refine unnatural Japanese without changing meaning or certainty. Request yomiyasu by name or explicitly ask for a Japanese revision skill. |

The [built-in definitions](../crates/untitled-assistant/src/defaults/) ship inside the binary. `$yomiyasu` adapts [nanaism/yomiyasu-pocket 2.0.0](https://github.com/nanaism/yomiyasu-pocket/blob/1f74853520bb4b79b8be688407c058c0c21f9790/yomiyasu-pocket.txt) for technical prose and Markdown. It asks Ed to preserve terminology, UI labels, code and link targets and to compare the revision with the original. It needs no reference files or scripts.

The logic and translation instructions are original to Ed, informed by the vertical and horizontal checks in [Pyramid Principle](https://github.com/radarist/structured-analytic-skills/blob/d503ff5b164a6bed567a9c48214fd0517cad64dd/skills/pyramid-principle/SKILL.md) and the terminology and review passes in [baoyu-translate](https://github.com/JimLiu/baoyu-skills/blob/bf1ff076e25f8da4a339eb1c8cf03361fea5ea4c/skills/baoyu-translate/SKILL.md).

Choose **Ed** in the desktop workspace switcher or run `/ed skills` locally. Explorer shows `ED.md` (writing guidance), `PREFERENCES.md` (optional preferences) and `skills/`. Open a skill’s `SKILL.md` or a reference in its own tab. The bundled `$help` manuals open as read-only previews. Ed keeps its own tabs and does not advertise a project to peers.

Saving in the editor or receiving a valid update reloads Ed for the next request. Requests already underway keep their original definitions. If validation fails, Ed keeps the last working set. Use `/ed open-directory` to find Ed’s configuration folder and `/ed reload` after editing outside untitled.

`ED.md` and **Built-in** skills follow app updates until you save a local copy. Opening them does not create a file. A saved copy takes priority over the built-in version. **Built-in updated** means the bundled text differs from the version recorded for the override. Use the gutter to review the changes.

Peers exchange saved guidance, preferences, custom skills, skill overrides and text files under `references/` and `assets/`. Unsaved drafts, hidden resources, bundled manuals, licenses and built-in defaults stay local. Files written by older versions remain on disk. Known unmodified defaults are skipped on first sync. A headless peer can relay changes between devices that are never online together.

Restoring a built-in removes its override on other devices too. Deleting `PREFERENCES.md` removes the preferences. If devices independently change or delete the same file, each keeps its local version. Run `/ed conflicts` to review the alternatives. Save the version you want, then run `/ed resolve PREFERENCES.md` (substitute the displayed path). If the file is absent, this confirms deletion. Other peers receive the decision on their next sync.

Hover over a gutter marker in `SKILL.md` to compare the current text with the built-in instructions, including unsaved edits. Click the **Revert Change** arrow on the left of the preview to restore just that change. Even if you revert every change, a saved local copy still takes priority. To follow app updates again, right-click the skill in Explorer and choose **Revert to built-in**. This removes only the local instructions and keeps your references and assets.

Choose **+ Add reference** and type a file name such as `glossary.md` after the prefilled command. Submit it to open a new tab under the skill’s `references/` folder. You can add a reference without copying the built-in instructions. To delete a local resource, close its tab, choose **Remove** for that file and confirm.

Choose **+ New skill** in the main list and enter a name to open a template for a **Custom** skill. Fill in the YAML description and instructions, then save. Move a custom skill folder out of `skills/` and reload to remove it.

`/ed restore-defaults` previews the guidance and skill overrides it will remove and any license files it will create or replace. Review the list and back up edits you want to keep before confirming. **Cancel** leaves everything unchanged. Ed keeps `PREFERENCES.md`, references, assets, custom skills and conversations.

The `name` must match the folder name. Use 1–64 lowercase ASCII letters, digits or hyphens, with no leading, trailing or consecutive hyphens. The `description` must contain 1–1,024 characters. Neither the description nor the instructions below the front matter can be blank.

Add `argument-hint: '[目標の文字数]'` to the front matter to show what to type after the skill name. The hint appears in `$` completions and `/ed skills`. Tab inserts only the name and a space. You can add instructions even if a skill has no hint.

In `/ed skills`, click a row or use ↑, ↓ and Enter. Esc goes back one level. Chat history labels skills you chose **Manual** and skills Ed chose **Auto**. Click the skill name or a **Read** path to preview the current definition or resource. Press Esc or click **×** to close the preview. History stores the skill name, how it was selected and the paths Ed read, without copying file contents. Links only open files in the loaded definitions.

**Ed sends writing guidance and preferences to OpenAI with each request.** For automatic selection it sends skill names and descriptions first. The active skill supplies its instructions and a list of resources. Ed can send the contents of those files on demand. Put local resources under `references/` and `assets/`. Use only UTF-8 text, no links, and keep local definitions and resources together within 1 MiB. Ed does not run skill scripts.

### What Ed can read

Each main chat request tells Ed which workspace and document were active when you sent it. For projects, Ed receives the folder name and a project-relative path or draft title. For Files and Scratch, it receives the filename or draft title. GhostText identifies the document as `GhostText` without the site or page URL. This context omits absolute paths and is not added to side chats or the saved transcript.

**In the local desktop sidebar, Ed can send unsaved text from project tabs and text from unopened project files to OpenAI.** Open tabs reflect the moment you send. Ed can search and read unopened UTF-8 files up to 2 MiB on demand, skipping hidden and ignored paths, symbolic links and binary files. Outside a project, Ed can read only the current document, its history and its chats. [Manuscript chat](#asking-ed-about-a-manuscript) does not include unsaved changes from other tabs.

Try “List the headings and find every mention of ‘river’ in this draft.” Ed can read by line number or follow a match into the surrounding paragraphs. The sidebar shows what Ed read for the latest request.

For counts and repeated edits, Ed can write and run short JavaScript programs locally. Try “Count ‘river’ by chapter, skipping quotations and code.” You don't need to select a mode. The program can inspect document snapshots and propose changes in Review. It has no direct file, shell or network API. Ed sends the result, which can include excerpts, to OpenAI. Stopping a run or reaching its 30-second limit discards that run's proposals. Earlier proposals stay in Review.

In a project, try “Take the last sentence from the notes tab and insert it after the introduction here.” Ed sends the insertion to [Review](#review-decisions-and-storage) for you to accept or decline. By default only the tab active when you sent the request can receive proposals. **A selection limits edits, not reading.** Ed can read multiple selections in document order and check the text between them, but each edit must stay within one selection.

### Project Review

Tell Ed which files to edit, for example “Make the headings in chapters 1 and 2 consistent” or “Use ‘user’ instead of ‘member’ in every chapter except in quotations.” These requests can produce suggestions outside the selection and in unopened project files. Reading a file for context alone does not make it an edit target. The same file filters apply as for reading project files. Ed can send several batches of up to 100 non-overlapping edits each. The reply does not switch tabs.

Click a file name in Ed’s reply to see its first pending change. In Normal mode, if the current tab has no pending review, **Alt+N / Alt+P** start at the first or last pending change in the current conversation’s latest unfinished Project Review. The same keys move between changes in path and text order, opening tabs as needed. **Alt+A / Alt+D** accept or decline the current change set and advance, even at a file boundary. **Switching tabs saves the file you leave**, including normal Markdown formatting. A failed save pauses navigation. Undo works per document. The **←** link takes you back to the starting tab and caret.

Ed shows pending counts per file. If the source has changed since Ed read it, Review skips stale proposals and marks the file **Recheck**. Ask again for that file.

### Project file operations

Try “Create `notes/cast.md` with a list of the characters”, “Move `draft.md` to `chapters/01.md`”, or “Save this scratch as `intro.md`”. Paths start at the **project root**, even when the current file is in a subfolder. Use an existing folder and a new filename. For a rename, give a new name in the same folder.

Ed shows one file proposal at a time above the chat input. Check the project, paths and, for a new file or scratch, the text. Click **Create file**, **Move file** or **Save scratch** to proceed, or **Decline** to cancel. With the proposal visible, use <kbd>Alt</kbd>+<kbd>A</kbd> to accept or <kbd>Alt</kbd>+<kbd>D</kbd> to decline. Chat replies cannot approve a file operation. If the source changes or the destination is taken, ask again. Saving a project scratch uses normal save formatting.

Moving a file keeps its revision history and leaves unsaved edits in the tab. Undo edits the text at the new location. To move the file back, request another move. Links that use a document ID still work. Ask separately to update Markdown links that use the old path.

### Project history and research

In a project, Ed can search project conversations, revisions of open drafts and saved history for files still visible in the project. Your own History search covers all workspaces. GhostText entries omit the browser host, page URL and field ID.

Ed sends the results it retrieves to OpenAI without asking again, including document titles, saved versions, differences, and matching messages. It does not upload the entire archive on each send. The archive includes closed drafts and undo branches.

For independent checks, try “Have two agents compare the dates and character names across these chapters.” Ed can run up to five read-only agents in parallel per turn using the configured chat model. They can read draft snapshots and conversation history and can receive the conversation for context. Only Ed can propose edits. **Delegation makes additional API requests.** Stopping the reply cancels further work, but requests in progress may still incur charges.

Open **Research** under your request to see each agent’s task, time, sources and report without contacting OpenAI. Web sources are citations, not a browsing history. The search time is separate from publication dates. A completed report says **Delivered to Ed** only if Ed received it, whether or not Ed used it. Web reports arrive automatically. Other agents must wait for Ed to collect their reports. Retrying keeps earlier attempts. Restarting marks unfinished work as interrupted and never reruns it.

Ed saves these records locally in plain text in `chat.sqlite`. Tasks and reports may quote your draft. **Quote** inserts a report into your unsent draft, even if Ed never received it. **Delete** removes one record after confirmation and leaves existing quotes intact.

Records stay out of ordinary search, `/copy`, `/btw`, handoff summaries and subsequent prompts unless you quote them. Ask “Which sources did the last search cite?” to let Ed retrieve saved reports. Only Ed can retrieve delivered reports from this conversation and its direct handoff ancestors within the current workspace, up to each handoff. Retrieved material goes to OpenAI. For a fresh check, use `/web` again.

Try “Compare the last two saved versions of this draft. What changed in the ending?” For a missing passage, ask “Find the paragraph about the river I deleted and recover that version in a scratch tab.” Ed searches saved checkpoints, so very recent edits may be missing. Restoring a version leaves the original untouched.

Asking Ed to reopen a document uses its existing tab, bound file on disk, or closed scratch. If the file is gone, Ed opens its last checkpoint in a new scratch tab without recreating the file. Ed cannot choose an arbitrary file path. Ask for one action per message: for example, reopen a draft first, then switch to it and ask for edits.

#### Asking Ed to search conversations

Give Ed a phrase you remember. Both searches match literal, case-sensitive text and exclude unsent chat drafts. Ed can read up to five messages on either side of a matching message.

| Try asking | What Ed searches | Sidebar |
| --- | --- | --- |
| “In other chats about this draft, what titles did you suggest for ‘rainy walk’?” | Message text in other conversations, for this document or across documents. This excludes the current chat and stored Review items, but can find messages added to an earlier chat after a handoff. | `Read: past chats` |
| “In this chat or its handoff history, what did you propose instead of ‘rainy walk’? Did I accept it?” | Messages and both the original and proposed wording of Review edits, only in this conversation and its direct chain of predecessors. Ed can report accepted, declined or no recorded decision. | `Read: chat & Review history` |

The second search skips generated briefs and stops at each handoff. If you returned to an earlier chat and accepted a proposal **after** the handoff, Ed can still find the proposal here, but sees no recorded decision for it. Open the original chat to ask about that later decision.

### Review decisions and storage

Try selecting a paragraph and asking “Shorten this in Review.” If you’re still in the same chat input when Ed proposes edits for the active tab, focus returns to the editor. A reply without edits leaves focus where it is. Press <kbd>Alt</kbd>+<kbd>N</kbd> in the editor to visit each change set. [Accept or decline it](#review-and-lint) as usual. When Review shows “linked edits”, you accept, decline, or undo them together. Editing any linked passage cancels the whole pending set. If you edit the submitted selection while waiting, Ed drops the proposal. With no selection the whole document is the target. To keep both versions, ask Ed to write an alternative in a new scratch tab. It opens in the background.

The totals under each reply count change sets, including those with no recorded decision. A hidden Review still blocks `/handoff` in that conversation while you can act on it. Editing a marked passage, replacing Review with lint, closing a tab or restarting can retire pending changes without declining them. Undo changes the manuscript but keeps your earlier decision. Tell Ed if you reconsider.

**Ed saves the complete original and replacement text of every proposed edit and each explicit decision in plain text in `chat.sqlite`.** This includes declined and undecided items, even after another proposal. A whole-document rewrite can save another copy of the entire manuscript. Review controls and edit positions do not return after restart. If Ed shows `Chat not saved`, check the database and retry closing or switching. Retrying saves the decision without applying the edit twice.

For normal requests and `/handoff`, Ed attaches wording only for decided items in the last proposal in this conversation with any decisions. Earlier decisions include only identifiers and outcomes. Ed can retrieve earlier wording from this conversation and its ancestors when needed. These annotations leave the original messages and Markdown copies unchanged.

### Reading and searching chats

Hover over your message or Ed's reply to see how long ago it was sent and copy its original Markdown. Hover over the time for the exact date and time in your local time zone. Older messages without a timestamp show only the copy button. The header button copies the conversation with `## You` and `## Ed` headings, excluding the unsent draft.

Click the search icon or press <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>F</kbd> (<kbd>Cmd</kbd>+<kbd>F</kbd> on macOS) to search this chat. Press <kbd>Tab</kbd> to switch between this chat and all saved chats, including drafts. From the conversation list, press <kbd>/</kbd> to search all chats directly. Search matches literal, case-sensitive text. Use the arrow keys and <kbd>Enter</kbd> or click a result. In a message, <kbd>n</kbd> / <kbd>N</kbd> move between matches and <kbd>Esc</kbd> returns to the results.

Drafts and the message reader use the editor's Markdown syntax colors. While you read a message, the counter at the bottom shows its position in the conversation (for example, `2/5`). If a reply is still streaming, you read a snapshot. Return to the draft and press <kbd>Tab</kbd> again to see the latest text.

The desktop message box starts in Insert mode (`INS`). Press `Esc` for Normal (`NOR`), then `v` for Select (`SEL`). The mode indicator at the bottom left follows focus between the manuscript and the message box. Use manuscript keys such as `w`, `b`, `e`, `y`, `d`, `p` and `c`, or press `i` or `a` to resume typing. The draft shares the manuscript’s register but has its own undo and redo history (`u` and `U`).

| Key | Action |
| --- | --- |
| <kbd>Ctrl</kbd>+<kbd>N</kbd> | Start a conversation associated with the active document, including scratch and GhostText drafts. |
| <kbd>Ctrl</kbd>+<kbd>L</kbd> | List conversations, current document first. A dot marks an unsent draft. Use <kbd>j</kbd> / <kbd>k</kbd> and <kbd>Enter</kbd> to resume, or <kbd>Esc</kbd> to go back. |
| <kbd>Ctrl</kbd>+<kbd>Q</kbd> | Quote the editor's primary selection in the draft without sending it. |
| <kbd>Enter</kbd> | Confirm pending Japanese input without sending. Otherwise, send the whole draft from any mode. If no reply arrived, press again with an empty draft to retry. <kbd>Ctrl</kbd>+<kbd>Enter</kbd> still sends the draft. |
| <kbd>Shift</kbd>+<kbd>Enter</kbd> | Insert a newline in Insert mode. |
| <kbd>Ctrl</kbd>+<kbd>V</kbd> | Paste text. |
| <kbd>Ctrl</kbd>+<kbd>C</kbd> | Stop receiving a reply and keep the text received so far. Proposals already in Review and tabs already opened stay in place. Wait for the reply to finish or stop it before using Ctrl+N or Ctrl+L. Switching manuscript tabs lets the reply continue. |
| <kbd>Tab</kbd> | Read the latest message. <kbd>&#91;</kbd> / <kbd>&#93;</kbd> move between messages. Streaming continues without moving the selection. |
| <kbd>h</kbd> / <kbd>j</kbd> / <kbd>k</kbd> / <kbd>l</kbd>, <kbd>w</kbd>, <kbd>b</kbd>, <kbd>e</kbd>, <kbd>v</kbd>, <kbd>x</kbd> | Move, select or extend by line in the read-only message. |
| <kbd>y</kbd> / <kbd>Y</kbd> | Copy the selection / entire message as plain text to the register and system clipboard. |
| <kbd>Tab</kbd> or <kbd>Esc</kbd> while reading | Return to the draft. |
| <kbd>Esc</kbd> in the draft | Return to Normal from Insert or Select. Press again to focus the manuscript without hiding Ed. Use <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>E</kbd> to hide Ed directly. |

Project tabs, including scratch drafts, share the selected conversation and unsent draft. Other tabs keep individual conversations. After a restart, Ed opens the most recently updated conversation for the project or document, or a blank one if none exists. Replies in progress continue in their original conversations. Opening a conversation from History, search or a handoff link selects or reopens its project or document. Earlier individual conversations remain separate and are read-only while their files belong to a project.

Ed saves messages and drafts unencrypted in `chat.sqlite` next to the session database. Each send includes the entire current conversation, including earlier quotes and replies. Ed only sends tool results during the current turn and disables response storage (`store: false`). A turn can use up to 32 API requests including the final reply. Start a new conversation to reset the context.

## Desktop file browser

Use `:cycle-file-sort`, `:toggle-file-preview`, `:filter-files` or `:open-files-folder` to focus Explorer and change the sort order, preview the selected file, edit the filter or open the selected folder in the system file manager.

Press <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>B</kbd> or run `:toggle-file-browser` to toggle Explorer or prompt for a folder outside a project. The tree stays rooted at the project folder, even for scratch tabs. Expanded folders update when files appear, disappear or change names. Explorer hides names starting with `.` and lists files that look like UTF-8 text in the first 512 bytes.

An amber dot at the top right of a file icon means a lint finding or review proposal awaits a decision. In Git, file names are blue if any changes on disk are unstaged and green if all changes are staged. In jj, blue means the saved file differs from the parent of the working-copy commit. There is no staging color.

The gutter compares the current text, including unsaved edits, with Git HEAD or the parent of jj's `@`. For a merge, jj combines the parent trees first. The nearest checkout wins, with jj taking precedence when `.jj` and `.git` share a folder. Staging alone does not change the marks. Green bars mark additions, blue bars mark replacements and red ticks mark where lines disappeared. A wrapped line gets one marker. Review highlights stay next to the text.

Hover over a marker to preview the change. Red `-` lines show the original text and green `+` lines show the current text. For large changes, the preview shows an excerpt starting at the hovered line. Move the pointer away to dismiss it.

Click the **Revert Change** arrow on the left of the preview to restore the entire group of changed lines, even when the preview shows only an excerpt. The editor changes the buffer in one undo step. Normal saving rules apply. The command leaves the Git index and repository history alone.

Markers refresh in the background for tracked UTF-8 files up to 2 MiB. They skip conflicts and untracked files. They compare text without running Git filters, so conversions and file permissions can give different results in `git status`.

The gutter reads jj directly without running the CLI or snapshotting the working copy. New files get markers after jj tracks them. If the working-copy tree is stale or multiple operations need reconciliation, markers wait for you to resolve that in jj.

Press <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> or run `:toggle-outline` to toggle Outline. It includes unsaved headings and follows the cursor, or the top of the page when scrolling or reading. It keeps two headings on either side of the current section when space permits. Click a heading to jump there without leaving the editor or preview.

Outline hides when there are no headings. Drag the dividers between Explorer, Outline and History to adjust their heights. A single panel uses the full height. If all are hidden, the manuscript gets the space back. Narrowing the window collapses the left column first, then Ed. When you enlarge the window, the manuscript gets all the extra space. Sidebars keep their current widths, collapsed panels stay hidden, and the terminal keeps its current height.

| Key or gesture | Action |
|---|---|
| <kbd>j</kbd> / <kbd>k</kbd> or ↓ / ↑ | Move the selection down / up. |
| <kbd>l</kbd>, → or <kbd>Enter</kbd> | Expand or collapse the folder, or open the file in an editor tab. |
| Click an entry | Toggle a folder or open a file. While preview is on, clicking a file only selects it for preview. Press <kbd>Enter</kbd> or <kbd>l</kbd> to open it. |
| <kbd>r</kbd> / <kbd>m</kbd> | Rename / move the selected file. Edit the path in the command palette, then press <kbd>Enter</kbd> to confirm or <kbd>Esc</kbd> to cancel. |
| Right-click a project file or its tab | Choose **Rename…** or **Move…** to edit its destination in the command palette. **Reveal in File Manager** works without opening a new tab. |
| Right-click a file, folder or file tab | **Copy Absolute Path** copies the full path. **Copy Relative Path** starts at the project root, for example `chapters/draft.md`. |
| Right-click a folder, file or empty space | Choose **New File…** or, with a scratch tab active, **Save Scratch As…**. The palette starts in the folder, the file’s parent or the project root, respectively. |
| <kbd>h</kbd> or ← | Collapse the selected folder if expanded, otherwise collapse its parent up to the project root. |
| <kbd>x</kbd> | Reveal the selected file or folder in the system file manager. On Linux, open its parent folder. |
| <kbd>o</kbd> | Open the selected folder or the selected file’s parent in the system file manager. |
| <kbd>/</kbd> | Filter names as you type by case-insensitive substring. Use <kbd>F2</kbd> to toggle built-in Japanese input. <kbd>Enter</kbd> applies the filter after any pending composition is confirmed; <kbd>Esc</kbd> cancels filter editing. |
| <kbd>p</kbd> outside filter editing | Toggle the read-only preview. |
| <kbd>Esc</kbd> outside filter editing | Close the preview first, leaving the filter in place. If the preview is closed, clear the filter or close the sidebar when there is no filter. |
| <kbd>s</kbd> | Cycle from name order to newest modified, then newest created, then back to name. Folders always come first in name order. |
| Drag the sidebar's right divider | Resize Explorer. The editor remembers the widths of Explorer and Ed separately across restarts. |

The preview follows the <kbd>j</kbd> / <kbd>k</kbd> selection and shows up to the first 8 KiB of the file. Like Ed’s reference preview, it renders `.md` and `.markdown` files as Markdown and shows other files as plain text. Folders have no preview.

Scroll with the mouse wheel over the preview. It opens next to Explorer and covers the leftmost 70% of the editor without changing the document's wrapping or scroll position. The preview closes when focus leaves the sidebar.

### Project history

On desktop, press <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>H</kbd> or run `:toggle-history` in a project. In Normal mode or when History has focus, <kbd>Ctrl</kbd>+<kbd>Backspace</kbd> also toggles History.

History lists editing sessions and Git or jj commits across the project. Press `f` or click the filter beside the eye to show only the active document. Press `r` to refresh after an external commit or rebase. Project scratch drafts and untracked files have local history only.

For a remote project, History shows editing revisions cached on this device, even while offline. When connected, you can also preview Git or jj revisions of shared Markdown files and compare them with the parent or current draft. The repository stays on the project device.

Days appear as **Today**, **Yesterday** and **2 days ago** through **6 days ago**, then `MM-DD` or `YYYY-MM-DD` outside the current year. A gap of 10 minutes or more, midnight, a commit or an Undo branch separates sessions. Saving or switching files does not. Expand a session or commit to choose a file. A single file appears directly on the timeline.

Use `j` / `k` or the arrow keys to move. Expand a group with `l` or → and collapse it with `h` or ←. A preview follows the selection. Press Esc once to dismiss it and again to close History.

| Key | What you see |
|---|---|
| `p` | The selected snapshot, rendered for Markdown files. |
| `d` | The change counted in the row. A session compares the file before its first edit with its final version. An individual edit compares with its local parent. A commit compares with its Git first parent or jj merged parent tree. A new file starts from empty text. |
| `y` | Copy the full commit hash for the displayed title. Also available as **Copy Commit Hash** in the context menu. |
| `Shift+D` | What changed between the selection and your current draft, including unsaved edits. |
| `m` | Pin the selected version as the starting point for `d` on the same file. Press `m` on the pinned version to unpin it. |
| Enter | Open a past version or the file at the end of a session as a new project draft. On a day or a multi-file group, toggle expansion. |
| Shift+Enter | Restore an editing revision of the active manuscript as one undoable edit. Save separately to update the file. |

Git and jj share a commit icon. Hover over a committed file to see its commit ID and, when the content matches a local revision, the revision number. The counts on the right show lines added and removed in this file.

Expand a file to see its individual revisions. A local-only row shows the first changed fragment (`old → new`, `+ insertion`, or `− deletion`). Press `d` to see the full diff. History reads the metadata first and computes excerpts and line counts in the background as rows come into view.

Only new project saves record blob IDs. The session database upgrade preserves older revisions without inferring matches. Back up before upgrading if you plan to return to a version that only reads session schema 2.

## Links between documents

Use `:copy-link` to follow the latest version or `:copy-permalink` to preserve the version you see now. Both copy Markdown. With just a cursor you get a link to the current line. With a selection you also get the selected text as a block quote. For example:

```markdown
[第一章.md › 雨の朝](untitled://doc/UUID/rev/REVISION-UUID#L5-L6)

> 雨の匂いで目が覚めた。
> 窓を開けると、まだ街は眠っていた。
```

The label uses the file name and the nearest preceding heading at the start of the selection. A scratch uses the first H1 as its title, or a heading or the first nonblank line if it has no H1. Paste links into another document, for example a scratch index. Press `Space o` on a link or a bare URI, or run `:open-uri URI`. To extract the address from a Markdown link, use `:copy-link-address`.

On desktop, right-click a tab for the whole document, the editor for the current lines or a file in Explorer for the file. In Explorer, `y` and `Y` also copy a link and a permalink respectively. Open a file before creating a permalink. In Ed, Ctrl+Shift+M copies a Markdown link to the conversation, the message in the reader or the file in a Read preview, depending on focus.

| Address | Opens |
|---|---|
| `untitled://doc/UUID#L2-L4` | Lines 2 through 4 of the current document, including a closed scratch in its own workspace |
| `untitled://doc/UUID/rev/REVISION-UUID#L3` | A new scratch copy of the stored revision at line 3 |
| `untitled://doc/UUID/rev/12#L3` | An older permalink to revision 12 in the original local history |
| `untitled://chat/7/msg/2` | The second message in chat 7. Omit `/msg/2` for the conversation. The terminal shows read-only context. |
| `file:///path/to/notes.md#L3` | A local file at its current path |
| `untitled://project/KEY/notes.md#L3` | A file relative to the original active project, without its absolute directory in the citation |

Document and chat addresses depend on the local session and chat databases. Line numbers in live links do not track edits. Creating a permalink saves the revision in local history without writing the source file. Further typing in Insert starts a new undo group. A blank scratch with no revision cannot have a permalink. Ed can read linked sources only within its existing read permissions. A link alone never grants access.

## Markdown display

<kbd>Space</kbd> <kbd>o</kbd> supports links with a heading fragment such as `notes.md#決定事項`.

In the desktop editor, Normal mode shows supported inline links and images as `[label]` in scratch tabs, GhostText drafts, and `.md` and `.markdown` files. Press <kbd>v</kbd> to enter Select mode and reveal all link and image destinations. Select the text you want to replace and press <kbd>c</kbd> to change it. Insert mode shows the source only in paragraphs containing a cursor. Press <kbd>Space</kbd> <kbd>o</kbd> to open the link under the cursor. The terminal editor always shows the source.

Once a heading scrolls out of view, its title stays at the top of the pane on a single dimmed line. The number of `#` marks shows its level. Click it to return to the heading. Only the most recent heading appears, even in nested sections.

An image on its own line in a file-backed Markdown buffer, such as `![Diagram](assets/map.png)`, gets a two-line grayscale thumbnail above its source line. Local images must be PNGs at paths relative to the document. The editor fetches HTTPS images in the background as they come into view and supports PNG, JPEG, and WebP. Loading and failure messages reserve the same two lines as the thumbnail. Use <kbd>Space</kbd> <kbd>v</kbd> for the live preview in the editor.

## Markdown paste

Copy formatted text from a browser or chat app and press <kbd>Space</kbd> <kbd>p</kbd> (`:paste-as-markdown`). When the clipboard includes HTML, untitled converts headings, emphasis, links, lists, quotes, code and simple tables to Markdown. Otherwise it pastes plain text. This works on desktop and in a local terminal with clipboard access. Over SSH, use the terminal's paste shortcut for plain text.

Select plain text on one line in Normal or Select mode and paste a single HTTP, HTTPS or local untitled URI to turn the selection into a link. This works in Markdown files and unnamed drafts. Code, existing links and images keep ordinary paste behavior. Use <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>V</kbd> on desktop or your terminal's paste shortcut.

On desktop, paste a screenshot with <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>V</kbd> in a saved Markdown file. The editor creates `images` beside the document and inserts a link such as `![](./images/2026-12-13_14-32-05.png)`. The name uses local time at paste. If it already exists, the editor adds `-2`, `-3`, and so on. Undo removes the link and leaves the PNG on disk.

For remote files, the project device creates the PNG (up to 8 MiB). When you finish the label, it makes a named copy and keeps the original so earlier links still work. If you edit the text or move the selection before confirmation, the editor leaves the image on disk without changing the document. On Windows the project must be on a local drive without reparse points.

With a single cursor, paste starts Insert mode inside `[]`. Type alt text and press <kbd>Enter</kbd> or <kbd>Tab</kbd> to move past the link, or <kbd>Esc</kbd> to return to Normal mode. Leaving the brackets also finishes the label. The editor appends the initial label to the filename, for example `2026-12-13_14-32-05-港の灯台.png`. It uses up to 64 characters, replacing spaces and punctuation other than <kbd>-</kbd> and `_` with hyphens. Leave the label empty to keep the timestamp alone. Later edits to the alt text never rename the file.

## Markdown preview and editing

In either frontend, `:format-table` and `:collapse-table` affect only the table at the cursor. `:copy-image-path`, `:copy-link-address` and `:copy-code-block` copy plain text at the source cursor. Copying code omits the fences. On desktop, `:copy-image` copies the image itself. In the preview, the button or menu targets the clicked block or link instead.

On desktop, run `:edit-diagram` in Markdown source to insert a diagram on a blank line or after the current line. Click to place a box, type its text and press <kbd>Esc</kbd> to finish. <kbd>Enter</kbd> adds a line. Select any box, line or connector and click its label in the toolbar (or press <kbd>i</kbd>) to add, edit or clear the text. Click the stepped line to choose a solid, rounded, heavy, double or dashed stroke. Rounded strokes change only box corners and bends, leaving straight segments and junctions unchanged. The faint solid line removes the border. Press <kbd>t</kbd> to place a borderless box directly.

Press <kbd>F2</kbd> in the toolbar field to toggle the built-in Japanese IME. Space converts the reading. Enter confirms a conversion before it inserts a newline.

Boxes with and without borders can both connect to other boxes. Each line of text reserves one space on either side. Place a borderless box over a border or line to label it. Drag a box to move the objects inside it and the text overlapping its border. Drag a line to move overlapping text with it. Drag the text itself to move it independently. The editor checks overlap at the start of each drag, without saving groups.

Use **Connect** to drag between the circles at the middle of two sides, or click inside two boxes to pick the sides automatically. The connector keeps those sides when the boxes move or resize. To change one end, drag its handle to another side of the same box. If there is no route, the original connection stays in place.

Select a connector and drag a square handle to move a vertical segment left or right, or a horizontal segment up or down. Dragging the middle of a straight connector adds a detour. The circles stay attached to the boxes. Press <kbd>r</kbd> to restore automatic routing. Moving a box into the path allows the connector to route around it.

Use **Line** to join two fixed points. Start or end a line on an existing stroke to create a branch. Select a line or connector to see its preview in the toolbar. Click the upper left or lower right end to choose its symbol, or the middle to choose the stroke.

Select a box and drag a side, bottom edge or corner to set its minimum size. The box grows to fit its own text and shrinks back to that minimum. Drag an edge inward until it fits the text to restore automatic sizing on that axis. A label entered directly on a connector follows its route as it changes, keeping clear of bends and endpoints.

**Apply** writes a plain `text` code block as one undo step. **Cancel** leaves the document alone. In Normal mode, click the **Edit diagram** icon in the gutter beside the opening fence or run `:edit-diagram` inside the block to reopen it. The desktop app caches the shapes and labels locally under `diagrams` beside `session.sqlite`. If you change the block by hand or open it without matching local data, the icon disappears and the block remains editable as plain text.

Press <kbd>Space</kbd> <kbd>v</kbd> or run `:toggle-preview` to switch the center between source and preview at the current reading position. Each tab remembers its own view. Explorer, Outline and Ed stay independent. In either view, use <kbd>Alt</kbd>+<kbd>N</kbd> / <kbd>Alt</kbd>+<kbd>P</kbd> to visit the next or previous proposal and <kbd>Alt</kbd>+<kbd>A</kbd> / <kbd>Alt</kbd>+<kbd>D</kbd> to accept or decline it.

In the live preview, click a task checkbox to edit the original Markdown. Undo it in the editor with <kbd>u</kbd>. Click a link to follow it, or right-click to copy its address. The copy button beside a code block copies the code without the fences.

Click an image or a rendered Mermaid diagram in the live preview to enlarge it. Press <kbd>Esc</kbd> or click again to close the enlarged view.

Use <kbd>j</kbd> and <kbd>k</kbd> or the mouse wheel to scroll. Press <kbd>Ctrl</kbd>+<kbd>d</kbd> or <kbd>Ctrl</kbd>+<kbd>u</kbd> to move down or up half a screen. For a full screen, use <kbd>Ctrl</kbd>+<kbd>f</kbd> (Page Down) or <kbd>Ctrl</kbd>+<kbd>b</kbd> (Page Up). Press <kbd>g</kbd> <kbd>g</kbd> to jump to the top or <kbd>g</kbd> <kbd>e</kbd> to jump to the bottom.

Press <kbd>Esc</kbd> to return to the source near the current section. Double-click prose to edit at that character. For complex blocks, the editor jumps to the start of the block. Double-click a proposed change to jump to the original edit location.

The live preview shows the selected Ed proposal without changing the document. Plain text uses red strikethrough for deletions and green for additions. For code, diagrams and tables, the original appears above the replacement. When the rendered text would hide an edit, such as a link destination, the same two blocks show the Markdown source.

In both the editor and preview, a card below the change explains Ed’s suggestion. Hover over the icons to see the shortcuts. The arrows move between proposals, ✓ accepts all linked edits, and × declines them. In the editor, the original line stays editable above the two source blocks. Scroll within the blocks to read long changes.

The browser preview renders common GitHub-style HTML, including `<details>`, `<ruby>`, and `<kbd>`. For saved documents, it loads PNG, JPEG, WebP, and GIF images up to 16 MiB from relative paths within the document’s directory, such as `![](./images/photo.png)`. It blocks remote images and videos, hides HTML comments outside code, and strips unsupported attributes. Copying formatted HTML still escapes raw HTML from the document.

| Key or command | Where | Action |
|---|---|---|
| <kbd>Space</kbd> <kbd>v</kbd> (Normal or Select) / `:toggle-preview` | GUI | Switch between the source and the live Markdown preview in the same area. |
| `:open-preview` | GUI | Open a live Markdown preview of this tab in the default browser, including unsaved edits. Closing the editor tab ends its preview. |
| **Preview ↗** | GUI status line, tab with a live preview | Reopen the same preview URL. |
| `:format-with-tables` | GUI or terminal | Like `:fmt`, but also formats Markdown tables. Ordinary formatting and saving leave tables as written. |
| `:collapse-tables` | GUI or terminal | Compact only Markdown tables without saving. Keep one space on each side of each cell, without padding to match column widths. Keep alignment markers and use one dash per delimiter cell. |
| `:add-column-right` | Markdown table | Insert an empty column to the right of the current cell. In the GUI, right-click a cell and choose **Add Column Right**. Undo removes the entire new column in one step. |
| <kbd>Tab</kbd> / <kbd>Shift</kbd>+<kbd>Tab</kbd> | Insert mode in a Markdown table | Select the next / previous cell's contents, including in header and alignment rows. Type to replace, or press <kbd>←</kbd> / <kbd>→</kbd> to edit from the start / end. Padding and pipes are preserved. Empty cells get a caret; advancing from the last cell adds a body row. Clicking still places a caret. |
| `:toggle-task` | GUI or terminal | Toggle each Markdown task on the selected lines once. |
| <kbd>Enter</kbd> | Inside a Markdown task marker, Normal, Select, or Insert mode | Toggle that task in place. |

## GhostText

| Key or command | Where | Action |
|---|---|---|
| GhostText extension button | Browser field | Connect the field and bring its dedicated editor tab forward, subject to OS focus rules. Bringing an already connected field's editor tab forward again requires the patched extension. |
| **Browser ↗** / `:focus-browser-field` | GUI, GhostText tab with patched extension | Return to the connected field in the browser. |
| <kbd>Ctrl</kbd>+<kbd>Enter</kbd> / `:submit-browser-field` | GUI, GhostText tab with patched extension | Request submission of the associated HTML form with the current editor text. |

**GhostText.** The GUI listens on `localhost:4001`. If the port is unavailable, it warns and continues without GhostText. Multiple fields sync independently, including across browser tabs. The editor tabs show the browser host when available; closing one disconnects its field. The loopback protocol does not authenticate the peer, so use a trusted extension.

The standard extension sends the browser selection on connection and text input. The patched extension also syncs selection-only changes in native text fields. Sync uses one range and does not send selection direction or secondary editor selections. See the [Chrome and Firefox setup guide](ghosttext/README.md) for the patch and form submission limits.

## Review and lint

On macOS, use <kbd>Option</kbd> for <kbd>Alt</kbd> in the desktop Review shortcuts. For example, press <kbd>Option</kbd>+<kbd>N</kbd> to visit the next proposal and <kbd>Option</kbd>+<kbd>A</kbd> to accept it.

Use `:accept-finding` or `:decline-finding` in place of Alt+A or Alt+D. In source view the cursor must be on a pending marker. In preview the selected finding is the target.

The editor marks each pending finding. The preview marks paragraphs with pending findings along their left edge. Both show one card below the selected finding. If there is no suggested fix, the card shows the reason without a diff or an accept button. Accepting or declining advances to the next finding. The card closes after the last decision.

Each tab keeps its own review, including your place and whether the card is visible. Starting `:lint` replaces only that tab’s review. Ed waits for you to finish any pending review in the target tab before it can offer another proposal. Closing a tab discards its review.

| Key or command | Where | Action |
|---|---|---|
| <kbd>Space</kbd> <kbd>r</kbd> / `:quote` | GUI | Quote the primary selection in [Ed](#desktop-chat) without sending it. |
| `:lint` | GUI | Check the current Markdown buffer locally. |
| `:lint-project` | GUI | Check Markdown in the open folder. Explorer marks files with pending findings. Use Alt+N and Alt+P to move between findings across files. |
| `:stop-lint` | GUI | Stop all lint checks in the current workspace and clear lint findings from tabs and Explorer. Accepted edits and Ed proposals stay in place. |
| `:cancel-review` | GUI | End the current Ed or lint review, even when hidden. For a project review this includes all files in that batch. Keep accepted edits and leave the remaining suggestions undecided. If the tab has no review, stop a running project check. |
| Move the primary cursor onto a review marker | GUI, review visible | Show the finding and any suggested fix. |
| <kbd>Alt</kbd>+<kbd>n</kbd> / `:goto-next-finding`, <kbd>Alt</kbd>+<kbd>p</kbd> / `:goto-previous-finding` | GUI, Normal, Select or preview | Jump to the next / previous pending finding and show its reason and diff. |
| <kbd>Alt</kbd>+<kbd>a</kbd> / <kbd>Alt</kbd>+<kbd>d</kbd> | GUI, review open | Accept (one <kbd>u</kbd> step) or decline. In Normal or Select mode, move the primary cursor onto a pending marker first. In preview, the shortcuts act on the selected finding even when its card is offscreen. |
| <kbd>Space</kbd> <kbd>d</kbd> / `:toggle-review` | GUI | Show or hide the current review without losing your place. |

Editing the buffer while linting discards the result. Afterward, edits, including Undo and Redo, remove only findings they touch; the remaining findings follow the text. Removed findings do not return on Undo.

`:lint-project` checks `.md` and `.markdown` files recursively, using unsaved text in open tabs. It follows project review’s ignore rules and 2 MiB file limit. The check leaves unopened files closed until you visit them. Run it again to refresh the results. It skips files with pending Ed proposals or a separate active review. Lint decisions stay out of chat history.

**Lint.** The GUI includes textlint. Lint checks unsaved text without sending it to OpenAI; it needs no API key, Node.js, or configuration file. The card includes the rule ID. In the Windows ZIP, see `licenses/README.md` for the license guide and `licenses/THIRD_PARTY_NOTICES.txt` for the embedded linter's notices.

## Desktop panels and input origins

| Key or command | Where | Action |
|---|---|---|
| `:toggle-suggestions` | GUI | Toggle [next edit suggestions](#next-edit-suggestions), including automatic requests and local logging. |
| `:toggle-input-origins` | GUI | Show or hide input origins in every mode: orange–violet for pastes, blue–teal for accepted review fixes and next edit suggestions. |
| <kbd>F12</kbd> / `:toggle-terminal` | GUI | Show or hide the terminal panel without ending the shell. If the shell has exited, start a new one. The shortcut also works inside the terminal. **The shell runs on this device**, even in a remote project. Check Git or jj settings and unconfirmed commits on the device holding the repository. |
| Drag the line above Terminal | GUI, terminal open | Resize the terminal. The editor restores its height after restarting. |

**Input origins.** `T67%` means the display is on and 67% of the non-whitespace characters of known origin in the current session were typed directly or committed via IME. Marks follow edits and Undo/Redo but are not saved.
