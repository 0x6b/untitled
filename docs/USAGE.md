# Using untitled

For a key-by-key comparison with Helix, see [Helix keymap support](KEYMAP.md).

- [Editor commands](#editor-commands)
- [Pickers and project search](#pickers-and-project-search)
- [Tabs](#tabs)
- [Mouse controls](#mouse-controls)
- [Built-in Japanese input](#built-in-japanese-input)
- [Desktop chat](#desktop-chat)
- [Desktop file browser](#desktop-file-browser)
- [Markdown display](#markdown-display), [paste](#markdown-paste), [preview and editing](#markdown-preview-and-editing)
- [GhostText](#ghosttext)
- [Review and lint](#review-and-lint)
- [Desktop panels and input origins](#desktop-panels-and-input-origins)

## Editor commands

In either frontend, pressing a prefix such as `Space`, `Ctrl-w`, `m`, `g`, or `z` shows the available next keys above the focused pane's status line. Press the next key directly, or `Esc` to cancel. Pickers and command or path completions use the same area; only selectable candidates are highlighted.

Press `Tab` to show command or path completions. Command names match by prefix, substring, or fuzzy match, in that order. Command completions show shortcuts for the editor you're using (terminal or desktop). In an open candidate list, `Down` or `Tab` selects the next entry; `Up` or `Shift-Tab` selects the previous one. Both directions wrap.

Run a supported named editor action from Normal mode by typing `:` followed by its command name, then Enter. For example, `:goto-next-buffer` is equivalent to `g n`, `:buffer-picker` to `Space b`, and `:symbol-picker` to `Space s`. Actions that need another key or a search pattern still wait for that input. Picker and prompt navigation keys operate inside their respective prompts.

| Key or command | Where | Action |
|---|---|---|
| `Space l` | Normal or Select | Reload the file. If it has unsaved changes, press `y` to reload or any other key to cancel. |
| `Space m` | Normal or Select | Format the current buffer without saving, just like `:fmt`. |
| `Ctrl-Shift-V` / `:paste-from-clipboard` | GUI | Paste from the system clipboard. In the terminal, use the terminal's paste shortcut. |
| `Ctrl` + wheel up/down, `Ctrl` + `+` (or `=`) / `Ctrl` + `-` | GUI | Increase / decrease the font size, also available as `:zoom-in` / `:zoom-out`. The setting persists across sessions. |
| `:theme dark` / `:theme light` / `:theme system` | GUI or terminal | Set the appearance for the shared session. System (default) follows the desktop appearance in the GUI and uses the terminal's colors at startup (light if unavailable). |
| `:show-version` | GUI or terminal | Show the editor version. |
| `:goto N` / `:N` | GUI or terminal | Go to the start of logical line N (one-based), or the last content line if N is larger. |
| `:w [PATH]` / `:fmt` or `:format` | GUI or terminal | Save / format without saving. Markdown is formatted on save; `.json` and `.jsonc` only format on explicit request. |
| `Tab` / `Shift-Tab` / `→` | Path argument to `:open` or `:w` | Complete the last path component. Prefix matches appear first, followed by other fuzzy matches. Cycle forward / backward, or accept with `→`. |
| `:q` / `:q!` / `:wq` | GUI or terminal | Close / discard unsaved changes and close / save and close. |
| `:vsplit` / `:hsplit` | GUI or terminal | Split the current buffer vertically / horizontally. |
| `:only` | GUI or terminal | Keep only the current pane. |
| `:qa` / `:qa!` | GUI or terminal | Both save the shared session and quit. Unsaved tabs are restored on the next launch. Neither quits if the session cannot be saved. |

## Pickers and project search

`Space b` shows the first nonblank line of each buffer, including unsaved drafts. It shows only enough parent directories to distinguish open files. Filtering searches the full path without changing the displayed name.

`Space f` and `Space F` list files that look like UTF-8 text in the first 512 bytes, regardless of extension. They look for the preview line in the first 8 KiB. Use `:open` to bypass the filter.

`Space /` searches project files from the same root as `Space f` and respects ignore files. The query is literal and smart-case. Use `↑`/`↓` to select a result and `Enter` to jump to it.

## Tabs

`Ctrl-Tab` and `Ctrl-Shift-Tab` switch to the next and previous editor tabs, like `gn` and `gp`. In the terminal frontend these shortcuts require a terminal that sends modified Tab keys distinctly.

`Ctrl-1` through `Ctrl-8` select tabs from left to right in the focused pane. `Ctrl-9` always selects the rightmost tab, as does any number greater than the tab count. Use `Cmd` instead of `Ctrl` on macOS. These shortcuts also work in Insert mode and in terminals that report the modifier separately.

In the desktop editor, `Ctrl-T` (`Cmd-T` on macOS) opens a new draft. `Ctrl-Shift-T` (`Cmd-Shift-T` on macOS), or `:reopen-closed-tab`, reopens the most recently closed tab. Repeat to reopen older tabs, even after restarting. Named files reopen from disk; unnamed and GhostText drafts reopen with their previous text.

| Key or command | Where | Action |
|---|---|---|
| `Space n` / `Space q` | GUI and terminal, Normal or Select | Open an untitled tab in Insert mode / close the current tab without saving (`:q!`). Closing the last tab this way leaves a new untitled buffer. |
| Middle-click a tab | GUI and terminal | Close that tab without saving, like `Space q`. If it was the last tab, leave a new untitled buffer. |
| `:open PATH` / `:new` | GUI or terminal | Select or open a file tab / append an untitled tab. |

| Where | Gesture | Action |
|---|---|---|
| Tab bar (GUI and terminal) | Left-click a tab | Show that tab in the focused pane. |
| Tab bar (GUI and terminal) | Scroll up or down | Switch to the previous or next tab, wrapping at either end. |
| Tab bar (GUI) | Scroll horizontally | Reveal off-screen tabs without switching buffers. Switching tabs also brings the selected tab into view. |

## Mouse controls

For clicks and scrolling on the tab bar, see [Tabs](#tabs).

In the desktop editor, clicking the indentation before a wrapped continuation places the caret on that row's first character. The primary caret moves over 80 ms after a single click or keyboard navigation. Typing and IME composition update it immediately. Wheel scrolling covers the same distance over 125 ms, with a quick start and a gradual stop.

| Where | Gesture | Action |
|---|---|---|
| Window (GUI) | Drop files from a file manager | Open each file in a tab, reusing existing tabs. The last file opened becomes active. Directories are ignored. |
| Document (GUI and terminal) | Left-click | Focus the pane and place a single cursor at the clicked position. |
| Document (GUI and terminal) | Left-drag | Select from the pressed character through the character under the pointer. |
| Document (GUI and terminal) | Double-click / triple-click | Select the word (`miw`) / the logical line, including its line ending if present. |
| Markdown task marker (GUI and terminal) | Left-click inside the brackets | Toggle that task without changing modes in Insert mode. Clicking a bracket or the label only places the cursor. |
| Document (GUI and terminal) | Scroll up or down | Scroll the text under the pointer. If the cursor would leave the viewport, it moves to the nearest visible row. |

## Built-in Japanese input

| Key or command | Where | Action |
|---|---|---|
| `F2` | Normal mode | Enter Insert mode with Japanese input on. |
| `F2` | Insert mode, supported prompts and pickers | Toggle Japanese input; turning it off discards pending text. |
| `Eisuu` (`F13`) / `Kana` (`F14`) | Normal or Insert mode, supported prompts and pickers | Turn Japanese input off (discarding pending text) / on. `Kana` also enters Insert mode from Normal mode; `Eisuu` leaves Normal mode unchanged. |
| `Shift` + letter | Japanese input | Type literal English while holding Shift. Release Shift to resume kana input without confirming the preedit. |
| Tap `Shift` alone | Literal English started by an uppercase key reported without Shift | Confirm the English and resume kana input. |
| `Space` | Japanese text pending | Open candidates or select the next candidate. With English-looking input, confirm it as typed and insert an ASCII space instead. |
| `Shift-Space` | Japanese text pending | Select the previous candidate or explicitly open candidates, even for English-looking input. |
| `Up` / `Down` | Candidate panel | Move to the previous / next clause without losing selections. |
| `Left` / `Right` | Candidate panel | Shorten / lengthen the focused clause by one reading character; reconvert only the affected clauses. |
| `Up` / `Down` / `Left` / `Right` | Preedit without a candidate panel | Keep the pending text without confirming it or moving the editor caret. |
| `1`–`9` | Candidate panel | Pick the numbered candidate for the focused clause and confirm the whole preedit. |
| `Ctrl-J` / `Ctrl-I` or `Ctrl-K` | Candidate panel | Show hiragana / katakana for the focused clause without confirming. |
| `Ctrl-J` / `Ctrl-K` | Preedit without a candidate panel | Show hiragana / katakana without confirming. |
| `Ctrl-r` | Editor candidate panel | Open dictionary registration for the focused kana clause. |
| `Enter` | Japanese text pending | Confirm the displayed text without inserting a newline or running the prompt. |
| `Backspace` | Japanese text pending | Return from candidates or transliteration to the reading first. Otherwise, delete one reading character, not one romaji keystroke, and update the preview. English input is deleted as typed. |
| `Esc` | Japanese text pending | Return from candidates or transliteration to the reading; press again to discard it. |
| `Tab` / `Shift-Tab` | Candidate panel | No action. |
| `Enter` / `Esc` | Dictionary registration panel | Save the spelling and return to candidates / cancel registration. If still composing a spelling, act on that composition first. |
| `:open-ime-dictionary` | GUI or terminal | Open the shared user dictionary in a tab, creating it with instructions and examples if needed. |
| `z/`, `z.`, `zh`, `zj`, `zk`, `zl` | Kana input | Type `・`, `…`, `←`, `↓`, `↑`, `→`, respectively. |
| `,`, `.`, `?`, `!` | Kana input | Type `、`, `。`, `？`, `！` and open candidates. The punctuation stays attached to the last clause. |
| `-` | Kana input | Type the long vowel mark `ー`. |

`[あ]` in the status line shows that Japanese input is on. Type `nihongo` to see `日本語` at the caret without pressing `Space`. The underlined preedit wraps inline, shifts following text, and appears at every caret; the candidate panel opens below the primary caret only. No system IME or separate dictionary installation is needed.

Supported prompts and pickers are the regex prompts (`s`, `K`, `Alt-K`), document search (`/`, `?`), project search, and the file, buffer, and heading pickers. `:open` and `:w` support Japanese input in the path argument, not the command name. Preedit appears in the status line, with candidates above it. Once it is confirmed, the prompt's usual submit and path-completion keys apply. The [desktop file browser](#desktop-file-browser) also supports Japanese input in its sidebar filter.

For mixed text, type `sorosoro`, hold `Shift` for `EOS`, release it, then type `de`. The Japanese text and `EOS` all stay pending. `Space` converts the Japanese runs separately, and clause navigation skips `EOS`. Clause resizing cannot cross the English run. `Esc` closes the candidate panel and restores the reading; press it again to discard the whole preedit. `Enter` confirms all of it in one Undo step. To type an English word with mixed case, such as `GitHub`, use `Eisuu` (`F13`) to turn off Japanese input first.

The GUI and terminals that send Shift release events (for example, via the Kitty keyboard protocol) resume kana input on release. In legacy terminals, Shift release and standalone Shift taps are invisible. The editor infers Shift from uppercase characters there and resumes kana input on the next key reported without Shift. It cannot distinguish Caps Lock from Shift when the terminal sends only the resulting uppercase character.

While choosing a candidate, starting a literal English run restores the reading without confirming it. Other characters that are not candidate shortcuts confirm the displayed text and start a new reading with that character. Other keys, such as editor shortcuts, are ignored. Outside candidate selection, navigation and editing shortcuts other than the arrow keys discard pending text before acting. Text clicks, tab switches, and paste also discard pending text. Input that cannot be read entirely as romaji (such as `test`) is shown as typed; this is not English dictionary matching. Japanese input turns off when leaving Insert mode. Each confirmation is one Undo step, whether it confirms the live preview or a candidate. Unconfirmed text is not part of Undo. At 128 pending input characters, the next input key starts a new reading after confirming the previous one.

English-looking input keeps ASCII punctuation. Letters, digits, spaces and these symbols stay half-width, including in conversion candidates: `` () ' " : ; # $ % & @ \ ^ _ ` | * + / < = > ``. After a digit, `.` and `,` also stay half-width and do not open candidates (for example, `1.2.3` and `1,000`).

Press `Space` after `きょう`, `あした`, `きのう`, a weekday such as `げつよう`, or a valid month/day such as `12/7` to get `m/d(曜)` (one Japanese weekday character) and `yyyy-mm-dd` candidates. Dates use local time: weekdays offer the next occurrence including today, followed by the same day of the previous calendar week (starting Monday). Month/day uses the current year.

Some terminals cannot distinguish `Shift-Space`, `Ctrl-J`, or `Ctrl-I` from other keys. With no preedit, the editor's ordinary shortcuts still apply. The Windows GUI treats **Eisuu** (Alphanumeric or IME Off) and **Kana** (Hiragana, Kana or IME On) as F13 and F14. The macOS GUI does the same for JIS **Eisuu** and **Kana** events delivered to the editor, including Karabiner-Elements' `japanese_eisuu` and `japanese_kana`. With built-in Japanese input off, the desktop editor still accepts OS IME text input; use the system input-source menu or shortcut to select it. The terminal editor only receives what the terminal forwards. If your terminal can remap the keys, configure them to send F13 (`ESC [ 25 ~`) and F14 (`ESC [ 26 ~`), respectively.

Explicit conversion starts with Shizuku's clause boundaries, with a limited preference for previously corrected boundaries. The highlighted clause is the one the candidate panel applies to. Shortening the last clause creates a new clause; lengthening a clause can absorb the next one. `Enter` confirms all clauses together.

Dictionary registration accepts a pasted single-line spelling or text composed with the built-in IME. Saving adds the word as a common noun and selects it in the original candidates; it does not insert it into the document until the next confirmation. A save error leaves the registration field intact.

Confirmed candidate picks and manual boundary corrections can influence both live preedit and future candidate panels. Untitled keeps a bounded history locally, shared by the terminal and desktop editors. On Linux it is `$XDG_STATE_HOME/untitled/ime-history-v1.json` (`~/.local/state/untitled/` by default). On other platforms the file is next to the session file. To clear it, quit both editors and delete only `ime-history-v1.json`. The history can contain readings and selected words, but not file names or document contents. Model-based reranking is not supported.

The user dictionary is a UTF-8 TSV file. Separate the kana reading, spelling, and optional part of speech with Tab. The supported parts of speech are `noun` (default), `proper-noun`, `adverb`, `person-name`, `surname`, `given-name`, `organization-name`, `place-name`, `prefix`, `suffix`, and `counter`. The dictionary does not generate inflections.

On Linux the file is `$XDG_DATA_HOME/untitled/ime-dictionary.tsv` (`~/.local/share/untitled/` by default). Changes saved with `:w` apply on the next conversion, including live conversion and words within a sentence. Changes saved in another editor are also picked up on the next conversion; an invalid external edit leaves the last successfully loaded dictionary in use.

## Desktop chat

Press `F8` or run `:chat` to open or focus Chat in the file browser's sidebar. Set `OPENAI_API_KEY` before launching the GUI. Chat uses `gpt-5.4` by default; `OPENAI_CHAT_MODEL` overrides it independently of Review.

Drafts and messages use the editor's Markdown syntax colors. While you read a message, the counter at the bottom shows its position in the conversation (for example, `2/5`). If a reply is still streaming, you read a snapshot. Return to the draft and press `Tab` again to see the latest text.

| Key | Action |
| --- | --- |
| `Ctrl-N` | Start a conversation associated with the active document, including scratch and GhostText drafts. |
| `Ctrl-L` | List conversations, current document first. A dot marks an unsent draft. Use `j` / `k` and `Enter` to resume, or `Esc` to go back. |
| `Ctrl-Q` | Quote the editor's primary selection in the draft without sending it. |
| `Enter` / `Ctrl-V` | Insert a newline / paste text. The built-in Japanese input works here too. |
| `Ctrl-Enter` | Send the draft. If no reply arrived, press again with an empty draft to retry. |
| `Ctrl-C` | Stop receiving a reply and keep the text received so far. Stop before switching conversations. |
| `Tab` | Read the latest message. `[` / `]` move between messages. Streaming continues without moving the selection. |
| `h` / `j` / `k` / `l`, `w`, `b`, `e`, `v`, `x` | Move, select or extend by line in the read-only message. |
| `y` / `Y` | Copy the selection / entire message as plain text to the register and system clipboard. |
| `Tab` or `Esc` while reading | Return to the draft. |
| `Esc` / `F8` in the draft | Focus the editor / hide Chat. |

Switching documents does not switch conversations. Chat saves messages and drafts unencrypted in `chat.sqlite` next to the session database. Each send includes the entire current conversation, including earlier quotes. Longer conversations can cost more. Start a new one to reset the context. Chat disables response storage (`store: false`) and never attaches editor text automatically.

## Desktop file browser

Press `F9` or run `:toggle-file-browser` to show or hide the right sidebar. It starts in the active file's folder, or the working directory for an unnamed draft. Unlike the `Space f` picker, it browses one folder at a time. It hides names starting with `.` and lists files that look like UTF-8 text in the first 512 bytes.

| Key or gesture | Action |
|---|---|
| `j` / `k` | Move the selection down / up. |
| `l` / `Enter`, or click an entry | Enter the folder or open the file in an editor tab. |
| `h` / `o` | Go to the parent folder / open the current folder in the system file manager. |
| `/` | Filter names as you type by case-insensitive substring. Use `F2` to toggle built-in Japanese input. `Enter` applies the filter after any pending composition is confirmed; `Esc` cancels filter editing. |
| `p` outside filter editing | Toggle the read-only preview. |
| `Esc` outside filter editing | Close the preview first, leaving the filter in place. If the preview is closed, clear the filter or close the sidebar when there is no filter. |
| `s` | Cycle from name order to newest modified, then newest created, then back to name. Folders always come first in name order. |
| Drag the sidebar's left divider | Resize the sidebar. The editor restores the saved width after restarting. |

The preview follows the `j` / `k` selection and shows up to the first 8 KiB of the file. It uses the editor's syntax colors for `.md` and `.markdown` files and shows other files as plain text. Folders have no preview.

Scroll with the mouse wheel over the preview. It covers the rightmost 70% of the editor without changing the document's wrapping or scroll position. The preview closes when focus leaves the sidebar.

## Markdown display

`Space o` supports links with a heading fragment such as `notes.md#決定事項`.

In the desktop editor, supported inline links and image labels in `.md` and `.markdown` files appear as `[label]` in Normal mode when no text is selected. The display hides the destination without changing the file. Switch to Insert or Select mode to see the source, or press `Space o` to open the link under the cursor.

Once a heading scrolls out of view, its title stays at the top of the pane on a single dimmed line. The number of `#` marks shows its level. Click it to return to the heading. Only the most recent heading appears, even in nested sections.

An image on its own line in a file-backed Markdown buffer, such as `![Diagram](assets/map.png)`, gets a two-line grayscale thumbnail above its source line. Local images must be PNGs at paths relative to the document. The editor fetches HTTPS images in the background as they come into view and supports PNG, JPEG, and WebP. Loading and failure messages reserve the same two lines as the thumbnail. Use `Space v` for the separate live preview in your web browser.

## Markdown paste

Select plain text on one line in Normal or Select mode and paste a single HTTP or HTTPS URL to turn the selection into a link. This works in Markdown files and unnamed drafts. Code, existing links and images keep ordinary paste behavior. Use `Ctrl-Shift-V` on desktop or your terminal's paste shortcut.

On desktop, paste a screenshot with `Ctrl-Shift-V` in a saved Markdown file. The editor creates `images` beside the document and inserts a link such as `![](./images/2026-12-13_14-32-05.png)`. The name uses local time at paste. If it already exists, the editor adds `-2`, `-3`, and so on. Undo removes the link and leaves the PNG on disk.

With a single cursor, paste starts Insert mode inside `[]`. Type alt text and press `Enter` or `Tab` to move past the link, or `Esc` to return to Normal mode. Leaving the brackets also finishes the label. The editor appends the initial label to the filename, for example `2026-12-13_14-32-05-港の灯台.png`. It uses up to 64 characters, replacing spaces and punctuation other than `-` and `_` with hyphens. Leave the label empty to keep the timestamp alone. Later edits to the alt text never rename the file.

## Markdown preview and editing

| Key or command | Where | Action |
|---|---|---|
| `Space v` (Normal or Select) / `:open-preview` | GUI | Open a live Markdown preview of this tab in the default browser, including unsaved edits. Closing the editor tab ends its preview. |
| **Preview ↗** | GUI status line, tab with a live preview | Reopen the same preview URL. |
| `:format-with-tables` | GUI or terminal | Like `:fmt`, but also formats Markdown tables. Ordinary formatting and saving leave tables as written. |
| `:collapse-tables` | GUI or terminal | Compact only Markdown tables without saving. Keep one space on each side of each cell, without padding to match column widths. Keep alignment markers and use one dash per delimiter cell. |
| `Tab` / `Shift-Tab` | Insert mode in a Markdown table | Select the next / previous cell's contents, including in header and alignment rows. Type to replace, or press `←` / `→` to edit from the start / end. Padding and pipes are preserved. Empty cells get a caret; advancing from the last cell adds a body row. Clicking still places a caret. |
| `:toggle-task` | GUI or terminal | Toggle each Markdown task on the selected lines once. |
| `Enter` | Inside a Markdown task marker, Normal, Select, or Insert mode | Toggle that task in place. |

## GhostText

| Key or command | Where | Action |
|---|---|---|
| GhostText extension button | Browser field | Connect the field and bring its dedicated editor tab forward, subject to OS focus rules. Bringing an already connected field's editor tab forward again requires the patched extension. |
| **Browser ↗** / `:focus-browser-field` | GUI, GhostText tab with patched extension | Return to the connected field in the browser. |
| `Ctrl-Enter` | GUI, GhostText tab with patched extension | Request submission of the associated HTML form with the current editor text. |

**GhostText.** The GUI listens on `localhost:4001`. If the port is unavailable, it warns and continues without GhostText. Multiple fields sync independently, including across browser tabs. The editor tabs show the browser host when available; closing one disconnects its field. The loopback protocol does not authenticate the peer, so use a trusted extension.

The standard extension sends the browser selection on connection and text input. The patched extension also syncs selection-only changes in native text fields. Sync uses one range and does not send selection direction or secondary editor selections. See the [Chrome and Firefox setup guide](ghosttext/README.md) for the patch and form submission limits.

## Review and lint

| Key or command | Where | Action |
|---|---|---|
| `Space r` / `:review` | GUI | Send the primary selection to OpenAI for review. |
| `:lint` | GUI (`textlint` feature) | Check the current Markdown buffer locally and show the findings in the review panel. |
| Move the primary cursor onto a review marker | GUI, review panel open | Show the finding and its diff. |
| `Alt-n` / `:goto-next-finding`, `Alt-p` / `:goto-previous-finding` | GUI, Normal or Select | Jump to the next / previous pending finding and show its reason and per-character diff in the lower panel. |
| `Alt-a` / `Alt-d` | GUI, Normal or Select, review panel open | Accept the replacement (one `u` step), or decline or mark as seen. Only acts on a pending marker under the primary cursor. |
| `Space d` / `:toggle-review` | GUI | Show or hide the current review without losing your place. |

**Review.** Set `OPENAI_API_KEY` in the GUI process environment. The default model is `gpt-5-mini`; set `OPENAI_MODEL` to choose another Responses API model that supports Structured Outputs. The request starts immediately, with response storage disabled, and leaves the editor usable while waiting. Editing the submitted text before the response arrives discards the result. Afterward, edits, including Undo and Redo, remove only findings they touch; the remaining findings follow the text. Removed findings do not return on Undo. The lower panel is shared with the terminal without stopping its shell.

**Lint.** The GUI enables the embedded textlint rules by default. Lint checks unsaved text without sending it to OpenAI; it needs no API key, Node.js, or configuration file. Lint and Review share the panel and keys; only findings with a fix can be accepted. Run `guntitled --textlint-licenses` for the embedded dependency notices, or build with `--no-default-features --features ime` to omit textlint and keep Japanese input.

## Desktop panels and input origins

| Key or command | Where | Action |
|---|---|---|
| `:toggle-input-origins` | GUI | Show or hide input origins in every mode: orange–violet for pastes, blue–teal for additions from accepted review fixes. |
| `F12` / `:toggle-terminal` | GUI | Show or hide the terminal panel without ending the shell. If the shell has exited, start a new one. The shortcut also works inside the terminal. |
| Drag the line above Review, Lint, or Terminal | GUI, lower panel open | Resize the panel. Review and Lint share one saved height; Terminal has its own. The editor restores both heights after restarting. |

**Input origins.** `T67%` means the display is on and 67% of the non-whitespace characters of known origin in the current session were typed directly or committed via IME. Marks follow edits and Undo/Redo but are not saved.
