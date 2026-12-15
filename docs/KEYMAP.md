# Helix keymap support in untitled

This reference adds a **untitled support** column to the [Helix keymap](https://docs.helix-editor.com/keymap.html), using the [25.07.1 source](https://github.com/helix-editor/helix/blob/25.07.1/book/src/keymap.md) under [MPL-2.0](https://github.com/helix-editor/helix/blob/25.07.1/LICENSE). The tables use untitled's kebab-case spelling for command names. Configuration examples describe Helix; untitled does not read Helix configuration files.

**○** Same key and mode. **△** Partial support or different behavior; see the note in that row. **×** Not supported on this key, even if another binding performs the action. See also [untitled-specific commands](#untitled-specific-commands).

## Keymap

In either frontend, pressing a prefix such as `Space`, `Ctrl-w`, `m`, `g`, or `z` shows the available next keys above the focused pane's status line. Press the next key directly, or `Esc` to cancel. Pickers and command or path completions use the same area; only selectable candidates are highlighted.

Press `Tab` to show command or path completions. Command names match by prefix, substring, or fuzzy match, in that order. Command completions show shortcuts for the editor you're using (terminal or desktop). In an open candidate list, `Down` or `Tab` selects the next entry; `Up` or `Shift-Tab` selects the previous one. Both directions wrap.

`Ctrl-Tab` and `Ctrl-Shift-Tab` switch to the next and previous editor tabs, like `gn` and `gp`. In the terminal frontend these shortcuts require a terminal that sends modified Tab keys distinctly.

`Ctrl-1` through `Ctrl-8` select tabs from left to right. If the number exceeds the tab count, the rightmost tab is selected. `Ctrl-9` always selects the rightmost tab. Use `Cmd` instead of `Ctrl` on macOS. These shortcuts also work in Insert mode and in terminals that report the modifier separately.

In the desktop editor, `Ctrl-T` (`Cmd-T` on macOS) opens a new draft. `Ctrl-Shift-T` (`Cmd-Shift-T` on macOS), or `:reopen-closed-tab`, reopens the most recently closed tab. Repeat to reopen older tabs, even after restarting. Named files reopen from disk; unnamed and GhostText drafts reopen with their previous text.

Run a supported named editor action from Normal mode by typing `:` followed by its command name, then Enter. For example, `:goto-next-buffer` is equivalent to `g n`, `:buffer-picker` to `Space b`, and `:symbol-picker` to `Space s`. Actions that need another key or a search pattern still wait for that input. Picker and prompt navigation keys operate inside their respective prompts.

- [Normal mode](#normal-mode)
  - [Movement](#movement)
  - [Changes](#changes)
    - [Shell](#shell)
  - [Selection manipulation](#selection-manipulation)
  - [Search](#search)
  - [Minor modes](#minor-modes)
    - [View mode](#view-mode)
    - [Goto mode](#goto-mode)
    - [Match mode](#match-mode)
    - [Window mode](#window-mode)
    - [Space mode](#space-mode)
      - [Popup](#popup)
      - [Completion Menu](#completion-menu)
      - [Signature-help Popup](#signature-help-popup)
    - [Unimpaired](#unimpaired)
- [Insert mode](#insert-mode)
- [Select / extend mode](#select--extend-mode)
- [Picker](#picker)
- [Prompt](#prompt)
- [Mouse controls](#mouse-controls)
- [untitled-specific commands](#untitled-specific-commands)
  - [Built-in Japanese input](#built-in-japanese-input)
  - [Other editor commands](#other-editor-commands)

> 💡 Mappings marked (**LSP**) require an active language server for the file.

> 💡 Mappings marked (**TS**) require a tree-sitter grammar for the file type.

> ⚠️ Some terminals' default key mappings conflict with Helix's. If any of the mappings described on this page do not work as expected, check your terminal's mappings to ensure they do not conflict. See the [wiki](https://github.com/helix-editor/helix/wiki/Terminal-Support) for known conflicts.

## Normal mode

Normal mode is the default mode when you launch helix. You can return to it from other modes by pressing the `Escape` key.

### Movement

> NOTE: Unlike Vim, `f`, `F`, `t` and `T` are not confined to the current line.

| Key                   | Description                                        | Command                     | untitled support |
| -----                 | -----------                                        | -------                     | --- |
| `h`, `Left`           | Move left                                          | `move-char-left`            | ○ |
| `j`, `Down`           | Move down                                          | `move-visual-line-down`     | ○ |
| `k`, `Up`             | Move up                                            | `move-visual-line-up`       | ○ |
| `l`, `Right`          | Move right                                         | `move-char-right`           | ○ |
| `w`                   | Move next word start                               | `move-next-word-start`      | △ Also stops at Japanese character-type boundaries |
| `b`                   | Move previous word start                           | `move-prev-word-start`      | △ Also stops at Japanese character-type boundaries |
| `e`                   | Move next word end                                 | `move-next-word-end`        | △ Also stops at Japanese character-type boundaries |
| `W`                   | Move next WORD start                               | `move-next-long-word-start` | ○ |
| `B`                   | Move previous WORD start                           | `move-prev-long-word-start` | ○ |
| `E`                   | Move next WORD end                                 | `move-next-long-word-end`   | ○ |
| `t`                   | Find till next char                                | `find-till-char`            | ○ |
| `f`                   | Find next char                                     | `find-next-char`            | ○ |
| `T`                   | Find till previous char                            | `till-prev-char`            | ○ |
| `F`                   | Find previous char                                 | `find-prev-char`            | ○ |
| `G`                   | Go to line number `<n>`                            | `goto-line`                 | ○ Prefix with a line number, e.g. `3G` |
| `Alt-.`               | Repeat last motion (`f`, `t`, `m`, `[` or `]`)     | `repeat-last-motion`        | × |
| `Home`                | Move to the start of the line                      | `goto-line-start`           | ○ |
| `End`                 | Move to the end of the line                        | `goto-line-end`             | ○ |
| `Ctrl-b`, `PageUp`    | Move page up                                       | `page-up`                   | ○ |
| `Ctrl-f`, `PageDown`  | Move page down                                     | `page-down`                 | ○ |
| `Ctrl-u`              | Move cursor and page half page up                  | `page-cursor-half-up`       | ○ |
| `Ctrl-d`              | Move cursor and page half page down                | `page-cursor-half-down`     | ○ |
| `Ctrl-i`              | Jump forward on the jumplist                       | `jump-forward`              | × |
| `Ctrl-o`              | Jump backward on the jumplist                      | `jump-backward`             | × |
| `Ctrl-s`              | Save the current selection to the jumplist         | `save-selection`            | × |

### Changes

| Key         | Description                                                          | Command                   | untitled support |
| -----       | -----------                                                          | -------                   | --- |
| `r`         | Replace with a character                                             | `replace`                 | ○ |
| `R`         | Replace with yanked text                                             | `replace-with-yanked`     | ○ |
| `~`         | Switch case of the selected text                                     | `switch-case`             | ○ |
| `` ` ``     | Set the selected text to lower case                                  | `switch-to-lowercase`     | × |
| `` Alt-` `` | Set the selected text to upper case                                  | `switch-to-uppercase`     | × |
| `i`         | Insert before selection                                              | `insert-mode`             | ○ |
| `a`         | Insert after selection (append)                                      | `append-mode`             | ○ |
| `I`         | Insert at the start of the line                                      | `insert-at-line-start`    | ○ |
| `A`         | Insert at the end of the line                                        | `insert-at-line-end`      | ○ |
| `o`         | Open new line below selection                                        | `open-below`              | ○ |
| `O`         | Open new line above selection                                        | `open-above`              | ○ |
| `.`         | Repeat last insert                                                   | N/A                       | × |
| `u`         | Undo change                                                          | `undo`                    | ○ |
| `U`         | Redo change                                                          | `redo`                    | ○ |
| `Alt-u`     | Move backward in history                                             | `earlier`                 | × |
| `Alt-U`     | Move forward in history                                              | `later`                   | × |
| `y`         | Yank selection                                                       | `yank`                    | ○ |
| `p`         | Paste after selection                                                | `paste-after`             | ○ |
| `P`         | Paste before selection                                               | `paste-before`            | ○ |
| `"` `<reg>` | Select a register to yank to or paste from                           | `select-register`         | × |
| `>`         | Indent selection                                                     | `indent`                  | ○ |
| `<`         | Unindent selection                                                   | `unindent`                | ○ |
| `=`         | Format selection (**LSP**)                                           | `format-selections`       | × |
| `d`         | Delete selection                                                     | `delete-selection`        | ○ |
| `Alt-d`     | Delete selection, without yanking                                    | `delete-selection-noyank` | × |
| `c`         | Change selection (delete and enter insert mode)                      | `change-selection`        | ○ |
| `Alt-c`     | Change selection (delete and enter insert mode, without yanking)     | `change-selection-noyank` | × |
| `Ctrl-a`    | Increment object (number) under cursor                               | `increment`               | ○ |
| `Ctrl-x`    | Decrement object (number) under cursor                               | `decrement`               | ○ |
| `Q`         | Start/stop macro recording to the selected register (experimental)   | `record-macro`            | × |
| `q`         | Play back a recorded macro from the selected register (experimental) | `replay-macro`            | × |

#### Shell

| Key     | Description                                                                      | Command               | untitled support |
| ------  | -----------                                                                      | -------               | --- |
| <code>&#124;</code>     | Pipe each selection through shell command, replacing with output                 | `shell-pipe`          | ○ |
| <code>Alt-&#124;</code> | Pipe each selection into shell command, ignoring output                          | `shell-pipe-to`       | × |
| `!`     | Run shell command, inserting output before each selection                        | `shell-insert-output` | ○ |
| `Alt-!` | Run shell command, appending output after each selection                         | `shell-append-output` | × |
| `$`     | Pipe each selection into shell command, keep selections where command returned 0 | `shell-keep-pipe`     | × |


### Selection manipulation

| Key                      | Description                                                       | Command                              | untitled support |
| -----                    | -----------                                                       | -------                              | --- |
| `s`                      | Select all regex matches inside selections                        | `select-regex`                       | ○ Shows the last search pattern as a placeholder; empty Enter reuses it. |
| `S`                      | Split selection into sub selections on regex matches              | `split-selection`                    | × |
| `Alt-s`                  | Split selection on newlines                                       | `split-selection-on-newline`         | ○ |
| `Alt-minus`              | Merge selections                                                  | `merge-selections`                   | × |
| `Alt-_`                  | Merge consecutive selections                                      | `merge-consecutive-selections`       | × |
| `&`                      | Align selection in columns                                        | `align-selections`                   | ○ |
| `_`                      | Trim whitespace from the selection                                | `trim-selections`                    | ○ |
| `;`                      | Collapse selection onto a single cursor                           | `collapse-selection`                 | ○ |
| `Alt-;`                  | Flip selection cursor and anchor                                  | `flip-selections`                    | ○ |
| `Alt-:`                  | Ensures the selection is in forward direction                     | `ensure-selections-forward`          | × |
| `,`                      | Keep only the primary selection                                   | `keep-primary-selection`             | ○ |
| `Alt-,`                  | Remove the primary selection                                      | `remove-primary-selection`           | ○ |
| `C`                      | Copy selection onto the next line (Add cursor below)              | `copy-selection-on-next-line`        | ○ |
| `Alt-C`                  | Copy selection onto the previous line (Add cursor above)          | `copy-selection-on-prev-line`        | × |
| `(`                      | Rotate main selection backward                                    | `rotate-selections-backward`         | ○ |
| `)`                      | Rotate main selection forward                                     | `rotate-selections-forward`          | ○ |
| `Alt-(`                  | Rotate selection contents backward                                | `rotate-selection-contents-backward` | × |
| `Alt-)`                  | Rotate selection contents forward                                 | `rotate-selection-contents-forward`  | × |
| `%`                      | Select entire file                                                | `select-all`                         | ○ |
| `x`                      | Select current line, if already selected, extend to next line     | `extend-line-below`                  | ○ |
| `X`                      | Extend selection to line bounds (line-wise selection)             | `extend-to-line-bounds`              | × |
| `Alt-x`                  | Shrink selection to line bounds (line-wise selection)             | `shrink-to-line-bounds`              | × |
| `J`                      | Join lines inside selection                                       | `join-selections`                    | △ Also selects the inserted space |
| `Alt-J`                  | Join lines inside selection and select the inserted space         | `join-selections-space`              | × Use `J` in untitled |
| `K`                      | Keep selections matching the regex                                | `keep-selections`                    | ○ Shows the last search pattern as a placeholder; empty Enter reuses it. |
| `Alt-K`                  | Remove selections matching the regex                              | `remove-selections`                  | ○ Shows the last search pattern as a placeholder; empty Enter reuses it. |
| `Ctrl-c`                 | Comment/uncomment the selections                                  | `toggle-comments`                    | × |
| `Alt-o`, `Alt-up`        | Expand selection to parent syntax node (**TS**)                   | `expand-selection`                   | ○ Expands each selection through Markdown syntax and whole lines, including their line endings. |
| `Alt-i`, `Alt-down`      | Shrink syntax tree object selection (**TS**)                      | `shrink-selection`                   | ○ Retraces expansion steps, restoring the original selections even after they merge. |
| `Alt-p`, `Alt-left`      | Select previous sibling node in syntax tree (**TS**)              | `select-prev-sibling`                | × |
| `Alt-n`, `Alt-right`     | Select next sibling node in syntax tree (**TS**)                  | `select-next-sibling`                | × |
| `Alt-a`                  | Select all sibling nodes in syntax tree (**TS**)                  | `select-all-siblings`                | × |
| `Alt-I`, `Alt-Shift-down`| Select all children nodes in syntax tree (**TS**)                 | `select-all-children`                | × |
| `Alt-e`                  | Move to end of parent node in syntax tree (**TS**)                | `move-parent-node-end`               | × |
| `Alt-b`                  | Move to start of parent node in syntax tree (**TS**)              | `move-parent-node-start`             | × |

`C` copies each selection to the same visual columns below. If a target column falls inside a wide character, such as a kanji, the copy uses the start of that character. If an endpoint would fall past the end of a line, `C` skips that target.

### Search

Search commands all operate on the `/` register by default. To use a different register, use `"<char>`.

| Key   | Description                                 | Command              | untitled support |
| ----- | -----------                                 | -------              | --- |
| `/`   | Search for regex pattern                    | `search`             | ○ |
| `?`   | Search for previous pattern                 | `rsearch`            | ○ |
| `n`   | Select next search match                    | `search-next`        | ○ |
| `N`   | Select previous search match                | `search-prev`        | ○ |
| `*`   | Use current selection as the search pattern, automatically wrapping with `\b` on word boundaries | `search-selection-detect-word-boundaries` | ○ |
| `Alt-*` | Use current selection as the search pattern | `search-selection` | ○ |

### Minor modes

These sub-modes are accessible from normal mode and typically switch back to normal mode after a command.

| Key      | Description                                        | Command        | untitled support |
| -----    | -----------                                        | -------        | --- |
| `v`      | Enter [select (extend) mode](#select--extend-mode) | `select-mode`  | ○ |
| `g`      | Enter [goto mode](#goto-mode)                      | N/A            | ○ |
| `m`      | Enter [match mode](#match-mode)                    | N/A            | ○ |
| `:`      | Enter command mode                                 | `command-mode` | ○ |
| `z`      | Enter [view mode](#view-mode)                      | N/A            | △ Centering only |
| `Z`      | Enter sticky [view mode](#view-mode)               | N/A            | × |
| `Ctrl-w` | Enter [window mode](#window-mode)                  | N/A            | △ Split or keep the focused pane |
| `Space`  | Enter [space mode](#space-mode)                    | N/A            | ○ |

These modes (except command mode) can be configured by
[remapping keys](https://docs.helix-editor.com/remapping.html#minor-modes).

#### View mode

Accessed by typing `z` in [normal mode](#normal-mode).

View mode is intended for scrolling and manipulating the view without changing
the selection. The "sticky" variant of this mode (accessed by typing `Z` in
normal mode) is persistent and can be exited using the escape key. This is
useful when you're simply looking over text and not actively editing it.


| Key                  | Description                                               | Command                 | untitled support |
| -----                | -----------                                               | -------                 | --- |
| `z`, `c`             | Vertically center the line                                | `align-view-center`     | ○ |
| `t`                  | Align the line to the top of the screen                   | `align-view-top`        | × |
| `b`                  | Align the line to the bottom of the screen                | `align-view-bottom`     | × |
| `m`                  | Align the line to the middle of the screen (horizontally) | `align-view-middle`     | × |
| `j`, `down`          | Scroll the view downwards                                 | `scroll-down`           | × |
| `k`, `up`            | Scroll the view upwards                                   | `scroll-up`             | × |
| `Ctrl-f`, `PageDown` | Move page down                                            | `page-down`             | × |
| `Ctrl-b`, `PageUp`   | Move page up                                              | `page-up`               | × |
| `Ctrl-u`             | Move cursor and page half page up                         | `page-cursor-half-up`   | × |
| `Ctrl-d`             | Move cursor and page half page down                       | `page-cursor-half-down` | × |

#### Goto mode

Accessed by typing `g` in [normal mode](#normal-mode).

Jumps to various locations.

| Key   | Description                                      | Command                    | untitled support |
| ----- | -----------                                      | -------                    | --- |
| `g`   | Go to line number `<n>` else start of file       | `goto-file-start`          | ○ |
| <code>&#124;</code>  | Go to column number `<n>` else start of line     | `goto-column`              | ○ |
| `e`   | Go to the end of the file                        | `goto-last-line`           | ○ |
| `f`   | Go to files in the selections                    | `goto-file`                | × |
| `h`   | Go to the start of the line                      | `goto-line-start`          | ○ |
| `l`   | Go to the end of the line                        | `goto-line-end`            | ○ |
| `s`   | Go to first non-whitespace character of the line | `goto-first-nonwhitespace` | ○ |
| `t`   | Go to the top of the screen                      | `goto-window-top`          | ○ |
| `c`   | Go to the middle of the screen                   | `goto-window-center`       | ○ |
| `b`   | Go to the bottom of the screen                   | `goto-window-bottom`       | ○ |
| `d`   | Go to definition (**LSP**)                       | `goto-definition`          | × |
| `y`   | Go to type definition (**LSP**)                  | `goto-type-definition`     | × |
| `r`   | Go to references (**LSP**)                       | `goto-reference`           | × |
| `i`   | Go to implementation (**LSP**)                   | `goto-implementation`      | × |
| `a`   | Go to the last accessed/alternate file           | `goto-last-accessed-file`  | × |
| `m`   | Go to the last modified/alternate file           | `goto-last-modified-file`  | × |
| `n`   | Go to next buffer                                | `goto-next-buffer`         | △ Cycles through open tabs |
| `p`   | Go to previous buffer                            | `goto-previous-buffer`     | △ Cycles through open tabs |
| `.`   | Go to last modification in current file          | `goto-last-modification`   | ○ Uses the current tab’s restored undo history, including unnamed drafts |
| `j`   | Move down textual (instead of visual) line       | `move-line-down`           | ○ |
| `k`   | Move up textual (instead of visual) line         | `move-line-up`             | ○ |
| `w`   | Show labels at each word and select the word that belongs to the entered labels | `goto-word` | × |

#### Match mode

Accessed by typing `m` in [normal mode](#normal-mode).

Please refer to the relevant sections for detailed explanations about [surround](https://docs.helix-editor.com/surround.html) and [textobjects](https://docs.helix-editor.com/textobjects.html).

| Key              | Description                                     | Command                    | untitled support |
| -----            | -----------                                     | -------                    | --- |
| `m`              | Goto matching bracket (**TS**)                  | `match-brackets`           | × |
| `s` `<char>`     | Surround current selection with `<char>`        | `surround-add`             | ○ |
| `r` `<from><to>` | Replace surround character `<from>` with `<to>` | `surround-replace`         | ○ |
| `d` `<char>`     | Delete surround character `<char>`              | `surround-delete`          | ○ |
| `a` `<object>`   | Select around textobject                        | `select-textobject-around` | △ `w`, `W`, `p`, an explicit pair, or the closest pair (`m`) |
| `i` `<object>`   | Select inside textobject                        | `select-textobject-inner`  | △ `w`, `W`, `p`, an explicit pair, or the closest pair (`m`) |

TODO: Mappings for selecting syntax nodes (a superset of `[`).

#### Window mode

Accessed by typing `Ctrl-w` in [normal mode](#normal-mode).

This layer is similar to Vim keybindings as Kakoune does not support windows.

| Key                    | Description                                          | Command           | untitled support |
| -----                  | -------------                                        | -------           | --- |
| `w`, `Ctrl-w`          | Switch to next window                                | `rotate-view`     | × |
| `v`, `Ctrl-v`          | Vertical right split                                 | `vsplit`          | ○ |
| `s`, `Ctrl-s`          | Horizontal bottom split                              | `hsplit`          | ○ |
| `f`                    | Go to files in the selections in horizontal splits   | `goto-file`       | × |
| `F`                    | Go to files in the selections in vertical splits     | `goto-file`       | × |
| `h`, `Ctrl-h`, `Left`  | Move to left split                                   | `jump-view-left`  | × |
| `j`, `Ctrl-j`, `Down`  | Move to split below                                  | `jump-view-down`  | × |
| `k`, `Ctrl-k`, `Up`    | Move to split above                                  | `jump-view-up`    | × |
| `l`, `Ctrl-l`, `Right` | Move to right split                                  | `jump-view-right` | × |
| `q`, `Ctrl-q`          | Close current window                                 | `wclose`          | × |
| `o`, `Ctrl-o`          | Only keep the current window, closing all the others | `wonly`           | ○ Runs `:only`; keeps all buffers open |
| `H`                    | Swap window to the left                              | `swap-view-left`  | × |
| `J`                    | Swap window downwards                                | `swap-view-down`  | × |
| `K`                    | Swap window upwards                                  | `swap-view-up`    | × |
| `L`                    | Swap window to the right                             | `swap-view-right` | × |

#### Space mode

Accessed by typing `Space` in [normal mode](#normal-mode).

This layer is a kludge of mappings, mostly pickers.

`Space b` shows the first nonblank line of each buffer, including unsaved drafts. It shows only enough parent directories to distinguish open files. Filtering searches the full path without changing the displayed name.
`Space f` and `Space F` list files that look like UTF-8 text in the first 512 bytes, regardless of extension. They look for the preview line in the first 8 KiB. Use `:open` to bypass the filter.

| Key     | Description                                                             | Command                                    | untitled support |
| -----   | -----------                                                             | -------                                    | --- |
| `f`     | Open file picker at LSP workspace root                                  | `file-picker`                              | △ Uses the Git root instead of the LSP workspace root |
| `F`     | Open file picker at current working directory                           | `file-picker-in-current-directory`         | ○ |
| `b`     | Open buffer picker                                                      | `buffer-picker`                            | ○ Includes unnamed drafts |
| `j`     | Open jumplist picker                                                    | `jumplist-picker`                          | × |
| `g`     | Open changed file picker                                                | `changed-file-picker`                      | × |
| `G`     | Debug (experimental)                                                    | N/A                                        | × |
| `k`     | Show documentation for item under cursor in a [popup](#popup) (**LSP**) | `hover`                                    | × |
| `s`     | Open document symbol picker (**LSP**)                                   | `symbol-picker`                            | △ Markdown table of contents from the current buffer, without LSP. Filter by heading or parent, then press Enter to jump or Esc to cancel. |
| `S`     | Open workspace symbol picker (**LSP**)                                  | `workspace-symbol-picker`                  | × |
| `d`     | Open document diagnostics picker (**LSP**)                              | `diagnostics-picker`                       | × |
| `D`     | Open workspace diagnostics picker (**LSP**)                             | `workspace-diagnostics-picker`             | × |
| `r`     | Rename symbol (**LSP**)                                                 | `rename-symbol`                            | × |
| `a`     | Apply code action (**LSP**)                                             | `code-action`                              | × |
| `h`     | Select symbol references (**LSP**)                                      | `select-references-to-symbol-under-cursor` | × |
| `'`     | Open last fuzzy picker                                                  | `last-picker`                              | × |
| `w`     | Enter [window mode](#window-mode)                                       | N/A                                        | △ Split or keep the focused pane |
| `c`     | Comment/uncomment selections                                            | `toggle-comments`                          | × |
| `C`     | Block comment/uncomment selections                                      | `toggle-block-comments`                    | × |
| `Alt-c` | Line comment/uncomment selections                                       | `toggle-line-comments`                     | × |
| `p`     | Paste system clipboard after selections                                 | `paste-clipboard-after`                    | × |
| `P`     | Paste system clipboard before selections                                | `paste-clipboard-before`                   | × |
| `y`     | Yank selections to clipboard                                            | `yank-to-clipboard`                        | △ Joins selections with newlines; copies HTML and the original Markdown. Over SSH or without a supported system clipboard, the terminal uses OSC 52 for plain text. |
| `Y`     | Yank main selection to clipboard                                        | `yank-main-selection-to-clipboard`         | × |
| `R`     | Replace selections by clipboard contents                                | `replace-selections-with-clipboard`        | ○ |
| `/`     | Search text in project files                                             | `global-search`                            | ○ Results update as you type; Enter jumps to the selected match |
| `o`     | Open the Markdown link under the cursor                                  | `open-link`                                | ○ Local `.md` and `.txt` open in editor tabs; other files and web links use the system default app |
| `?`     | Open command palette                                                    | `command-palette`                          | × |

Project text search uses the same root as `Space f` and respects ignore files. The query is literal and smart-case. Use ↑/↓ to select a result. Markdown links can include a heading fragment such as `notes.md#決定事項`.

##### Popup

Displays documentation for item under cursor. Remapping currently not supported.

| Key      | Description | untitled support |
| ----     | ----------- | --- |
| `Ctrl-u` | Scroll up   | × |
| `Ctrl-d` | Scroll down | × |

##### Completion Menu

Displays documentation for the selected completion item. Remapping currently not supported.

| Key                         | Description                      | untitled support |
| ----                        | -----------                      | --- |
| `Shift-Tab`, `Ctrl-p`, `Up` | Previous entry                   | × |
| `Tab`, `Ctrl-n`, `Down`     | Next entry                       | × |
| `Enter`                     | Close menu and accept completion | × |
| `Ctrl-c`                    | Close menu and reject completion | × |

Any other keypresses result in the completion being accepted.

##### Signature-help Popup

Displays the signature of the selected completion item. Remapping currently not supported.

| Key     | Description        | untitled support |
| ----    | -----------        | --- |
| `Alt-p` | Previous signature | × |
| `Alt-n` | Next signature     | × |

#### Unimpaired

These mappings are in the style of [vim-unimpaired](https://github.com/tpope/vim-unimpaired).

| Key      | Description                                  | Command               | untitled support |
| -----    | -----------                                  | -------               | --- |
| `]d`     | Go to next diagnostic (**LSP**)              | `goto-next-diag`      | × |
| `[d`     | Go to previous diagnostic (**LSP**)          | `goto-prev-diag`      | × |
| `]D`     | Go to last diagnostic in document (**LSP**)  | `goto-last-diag`      | × |
| `[D`     | Go to first diagnostic in document (**LSP**) | `goto-first-diag`     | × |
| `]f`     | Go to next function (**TS**)                 | `goto-next-function`  | × |
| `[f`     | Go to previous function (**TS**)             | `goto-prev-function`  | × |
| `]t`     | Go to next type definition (**TS**)          | `goto-next-class`     | × |
| `[t`     | Go to previous type definition (**TS**)      | `goto-prev-class`     | × |
| `]a`     | Go to next argument/parameter (**TS**)       | `goto-next-parameter` | × |
| `[a`     | Go to previous argument/parameter (**TS**)   | `goto-prev-parameter` | × |
| `]c`     | Go to next comment (**TS**)                  | `goto-next-comment`   | × |
| `[c`     | Go to previous comment (**TS**)              | `goto-prev-comment`   | × |
| `]T`     | Go to next test (**TS**)                     | `goto-next-test`      | × |
| `[T`     | Go to previous test (**TS**)                 | `goto-prev-test`      | × |
| `]p`     | Go to next paragraph                         | `goto-next-paragraph` | ○ |
| `[p`     | Go to previous paragraph                     | `goto-prev-paragraph` | ○ |
| `]g`     | Go to next change                            | `goto-next-change`    | × |
| `[g`     | Go to previous change                        | `goto-prev-change`    | × |
| `]G`     | Go to last change                            | `goto-last-change`    | × |
| `[G`     | Go to first change                           | `goto-first-change`   | × |
| `]Space` | Add newline below                            | `add-newline-below`   | × |
| `[Space` | Add newline above                            | `add-newline-above`   | × |

## Insert mode

Accessed by typing `i` in [normal mode](#normal-mode).

Insert mode bindings are minimal by default. Helix is designed to
be a modal editor, and this is reflected in the user experience and internal
mechanics. Changes to the text are only saved for undos when
escaping from insert mode to normal mode.

> 💡 New users are strongly encouraged to learn the modal editing paradigm
> to get the smoothest experience.

| Key                                         | Description                 | Command                  | untitled support |
| -----                                       | -----------                 | -------                  | --- |
| `Escape`                                    | Switch to normal mode       | `normal-mode`            | ○ |
| `Ctrl-s`                                    | Commit undo checkpoint      | `commit-undo-checkpoint` | × |
| `Ctrl-x`                                    | Autocomplete                | `completion`             | × |
| `Ctrl-r`                                    | Insert a register content   | `insert-register`        | × |
| `Ctrl-w`, `Alt-Backspace`                   | Delete previous word        | `delete-word-backward`   | ○ |
| `Alt-d`, `Alt-Delete`                       | Delete next word            | `delete-word-forward`    | ○ |
| `Ctrl-u`                                    | Delete to start of line     | `kill-to-line-start`     | ○ |
| `Ctrl-k`                                    | Delete to end of line       | `kill-to-line-end`       | ○ |
| `Ctrl-h`, `Backspace`, `Shift-Backspace`    | Delete previous char        | `delete-char-backward`   | △ Backspace variants only |
| `Ctrl-d`, `Delete`                          | Delete next char            | `delete-char-forward`    | ○ |
| `Ctrl-j`, `Enter`                           | Insert new line             | `insert-newline`         | ○ Keeps indentation and continues Markdown lists, tasks (unchecked), and quotes. Enter on an empty item exits one level. |
| `Tab`, `Shift-Tab`                          | Navigate tables or nest/unnest list items | N/A          | ○ In a list, from the line start through the marker's trailing space. `Tab` nests under the preceding item; `Shift-Tab` moves out one level. Elsewhere, `Tab` inserts a tab and `Shift-Tab` does nothing. |

These keys are not recommended, but are included for new users less familiar
with modal editors.

| Key                                         | Description                 | Command                  | untitled support |
| -----                                       | -----------                 | -------                  | --- |
| `Up`                                        | Move to previous line       | `move-line-up`           | ○ |
| `Down`                                      | Move to next line           | `move-line-down`         | ○ |
| `Left`                                      | Backward a char             | `move-char-left`         | ○ |
| `Right`                                     | Forward a char              | `move-char-right`        | ○ |
| `PageUp`                                    | Move one page up            | `page-up`                | × |
| `PageDown`                                  | Move one page down          | `page-down`              | × |
| `Home`                                      | Move to line start          | `goto-line-start`        | × |
| `End`                                       | Move to line end            | `goto-line-end-newline`  | × |

As you become more comfortable with modal editing, you may want to disable some
insert mode bindings. You can do this by editing your `config.toml` file.

```toml
[keys.insert]
up = "no_op"
down = "no_op"
left = "no_op"
right = "no_op"
pageup = "no_op"
pagedown = "no_op"
home = "no_op"
end = "no_op"
```

For Japanese input keys in Insert mode, see [Built-in Japanese input](#built-in-japanese-input).

## Select / extend mode

Accessed by typing `v` in [normal mode](#normal-mode).

Select mode echoes Normal mode, but changes any movements to extend
selections rather than replace them. Goto motions are also changed to
extend, so that `vgl`, for example, extends the selection to the end of
the line.

Search is also affected. By default, `n` and `N` will remove the current
selection and select the next instance of the search term. Toggling this
mode before pressing `n` or `N` makes it possible to keep the current
selection. Toggling it on and off during your iterative searching allows
you to selectively add search terms to your selections.

## Picker

Keys to use within picker. Remapping currently not supported.
See the documentation page on [pickers](https://docs.helix-editor.com/pickers.html) for more info.
[Prompt](#prompt) keybinds also work in pickers, except where they conflict with picker keybinds.

| Key                          | Description                                                | untitled support |
| -----                        | -------------                                              | --- |
| `Shift-Tab`, `Up`, `Ctrl-p`  | Previous entry                                             | △ `Shift-Tab` and `Up` only |
| `Tab`, `Down`, `Ctrl-n`      | Next entry                                                 | △ `Tab` and `Down` only |
| `PageUp`, `Ctrl-u`           | Page up                                                    | ○ |
| `PageDown`, `Ctrl-d`         | Page down                                                  | ○ |
| `Home`                       | Go to first entry                                          | ○ |
| `End`                        | Go to last entry                                           | ○ |
| `Enter`                      | Open selected                                              | ○ |
| `Alt-Enter`                  | Open selected in the background without closing the picker | ○ |
| `Ctrl-s`                     | Open horizontally                                          | ○ |
| `Ctrl-v`                     | Open vertically                                            | ○ |
| `Ctrl-t`                     | Toggle preview                                             | ○ |
| `Escape`, `Ctrl-c`           | Close picker                                               | ○ |

## Prompt

Keys to use within prompt, Remapping currently not supported.

| Key                                         | Description                                                             | untitled support |
| -----                                       | -------------                                                           | --- |
| `Escape`, `Ctrl-c`                          | Close prompt                                                            | ○ |
| `Alt-b`, `Ctrl-Left`                        | Backward a word                                                         | ○ |
| `Ctrl-b`, `Left`                            | Backward a char                                                         | ○ |
| `Alt-f`, `Ctrl-Right`                       | Forward a word                                                          | ○ |
| `Ctrl-f`, `Right`                           | Forward a char                                                          | ○ |
| `Ctrl-e`, `End`                             | Move prompt end                                                         | ○ |
| `Ctrl-a`, `Home`                            | Move prompt start                                                       | ○ |
| `Ctrl-w`, `Alt-Backspace`, `Ctrl-Backspace` | Delete previous word                                                    | ○ |
| `Alt-d`, `Alt-Delete`, `Ctrl-Delete`        | Delete next word                                                        | ○ |
| `Ctrl-u`                                    | Delete to start of line                                                 | ○ |
| `Ctrl-k`                                    | Delete to end of line                                                   | ○ |
| `Backspace`, `Ctrl-h`, `Shift-Backspace`    | Delete previous char                                                    | ○ |
| `Delete`, `Ctrl-d`                          | Delete next char                                                        | ○ |
| `Ctrl-s`                                    | Insert a word under doc cursor, may be changed to Ctrl-r Ctrl-w later   | × |
| `Ctrl-p`, `Up`                              | Select previous history                                                 | × |
| `Ctrl-n`, `Down`                            | Select next history                                                     | × |
| `Ctrl-r`                                    | Insert the content of the register selected by following input char     | × |
| `Tab`                                       | Select next completion item                                             | △ Completes command names and path arguments to `:open` and `:w` |
| `BackTab`                                   | Select previous completion item                                         | ○ |
| `Enter`                                     | Open selected                                                           | ○ |

## Mouse controls

In the desktop editor, clicking the indentation before a wrapped continuation places the caret on that row's first character. The primary caret moves over 80 ms after a single click or keyboard navigation. Typing and IME composition update it immediately. Wheel scrolling covers the same distance over 125 ms, with a quick start and a gradual stop.

| Where | Gesture | Action |
|---|---|---|
| Window (GUI) | Drop files from a file manager | Open each file in a tab, reusing existing tabs. The last file opened becomes active. Directories are ignored. |
| Document (GUI and terminal) | Left-click | Focus the pane and place a single cursor at the clicked position. |
| Document (GUI and terminal) | Left-drag | Select from the pressed character through the character under the pointer. |
| Document (GUI and terminal) | Double-click / triple-click | Select the word (`miw`) / the logical line, including its line ending if present. |
| Markdown task marker (GUI and terminal) | Left-click inside the brackets | Toggle that task without changing modes in Insert mode. Clicking a bracket or the label only places the cursor. |
| Document (GUI and terminal) | Scroll up or down | Scroll the text under the pointer. If the cursor would leave the viewport, it moves to the nearest visible row. |
| Tab bar (GUI and terminal) | Left-click a tab | Show that tab in the focused pane. |
| Tab bar (GUI and terminal) | Scroll up or down | Switch to the previous or next tab, wrapping at either end. |
| Tab bar (GUI) | Scroll horizontally | Reveal off-screen tabs without switching buffers. Switching tabs also brings the selected tab into view. |

## untitled-specific commands

### Built-in Japanese input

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

### Desktop chat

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

### Desktop file browser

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

### Markdown display

In the desktop editor, supported inline links and image labels in `.md` and `.markdown` files appear as `[label]` in Normal mode when no text is selected. The display hides the destination without changing the file. Switch to Insert or Select mode to see the source, or press `Space o` to open the link under the cursor.

Once a heading scrolls out of view, its title stays at the top of the pane on a single dimmed line. The number of `#` marks shows its level. Click it to return to the heading. Only the most recent heading appears, even in nested sections.

An image on its own line in a file-backed Markdown buffer, such as `![Diagram](assets/map.png)`, gets a two-line grayscale thumbnail above its source line. Local images must be PNGs at paths relative to the document. The editor fetches HTTPS images in the background as they come into view and supports PNG, JPEG, and WebP. Loading and failure messages reserve the same two lines as the thumbnail. Use `Space v` for the separate live preview in your web browser.

### Markdown paste

Select plain text on one line in Normal or Select mode and paste a single HTTP or HTTPS URL to turn the selection into a link. This works in Markdown files and unnamed drafts. Code, existing links and images keep ordinary paste behavior. Use `Ctrl-Shift-V` on desktop or your terminal's paste shortcut.

On desktop, paste a screenshot with `Ctrl-Shift-V` in a saved Markdown file. The editor creates `images` beside the document and inserts a link such as `![](./images/2026-12-13_14-32-05.png)`. The name uses local time at paste. If it already exists, the editor adds `-2`, `-3`, and so on. Undo removes the link and leaves the PNG on disk.

With a single cursor, paste starts Insert mode inside `[]`. Type alt text and press `Enter` or `Tab` to move past the link, or `Esc` to return to Normal mode. Leaving the brackets also finishes the label. The editor appends the initial label to the filename, for example `2026-12-13_14-32-05-港の灯台.png`. It uses up to 64 characters, replacing spaces and punctuation other than `-` and `_` with hyphens. Leave the label empty to keep the timestamp alone. Later edits to the alt text never rename the file.

### Other editor commands

| Key or command | Where | Action |
|---|---|---|
| `Space v` (Normal or Select) / `:open-preview` | GUI | Open a live Markdown preview of this tab in the default browser, including unsaved edits. Closing the editor tab ends its preview. |
| **Preview ↗** | GUI status line, tab with a live preview | Reopen the same preview URL. |
| GhostText extension button | Browser field | Connect the field and bring its dedicated editor tab forward, subject to OS focus rules. Bringing an already connected field's editor tab forward again requires the patched extension. |
| **Browser ↗** / `:focus-browser-field` | GUI, GhostText tab with patched extension | Return to the connected field in the browser. |
| `Ctrl-Enter` | GUI, GhostText tab with patched extension | Request submission of the associated HTML form with the current editor text. |
| `Space r` / `:review` | GUI | Send the primary selection to OpenAI for review. |
| `:lint` | GUI (`textlint` feature) | Check the current Markdown buffer locally and show the findings in the review panel. |
| Move the primary cursor onto a review marker | GUI, review panel open | Show the finding and its diff. |
| `Alt-n` / `:goto-next-finding`, `Alt-p` / `:goto-previous-finding` | GUI, Normal or Select | Jump to the next / previous pending finding and show its reason and per-character diff in the lower panel. |
| `Alt-a` / `Alt-d` | GUI, Normal or Select, review panel open | Accept the replacement (one `u` step), or decline or mark as seen. Only acts on a pending marker under the primary cursor. |
| `Space d` / `:toggle-review` | GUI | Show or hide the current review without losing your place. |
| `:toggle-input-origins` | GUI | Show or hide input origins in every mode: orange–violet for pastes, blue–teal for additions from accepted review fixes. |
| `F12` / `:toggle-terminal` | GUI | Show or hide the terminal panel without ending the shell. If the shell has exited, start a new one. The shortcut also works inside the terminal. |
| Drag the line above Review, Lint, or Terminal | GUI, lower panel open | Resize the panel. Review and Lint share one saved height; Terminal has its own. The editor restores both heights after restarting. |
| `Space n` / `Space q` | GUI and terminal, Normal or Select | Open an untitled tab in Insert mode / close the current tab without saving (`:q!`). Closing the last tab this way leaves a new untitled buffer. |
| Middle-click a tab | GUI and terminal | Close that tab without saving, like `Space q`. If it was the last tab, leave a new untitled buffer. |
| `Space l` | Normal or Select | Reload the file. If it has unsaved changes, press `y` to reload or any other key to cancel. |
| `Space m` | Normal or Select | Format the current buffer without saving, just like `:fmt`. |
| `Ctrl-Shift-V` / `:paste-from-clipboard` | GUI | Paste from the system clipboard. In the terminal, use the terminal's paste shortcut. |
| `Ctrl` + wheel up/down, `Ctrl` + `+` (or `=`) / `Ctrl` + `-` | GUI | Increase / decrease the font size, also available as `:zoom-in` / `:zoom-out`. The setting persists across sessions. |
| `:open PATH` / `:new` | GUI or terminal | Select or open a file tab / append an untitled tab. |
| `:theme dark` / `:theme light` / `:theme system` | GUI or terminal | Set the appearance for the shared session. System (default) follows the desktop appearance in the GUI and uses the terminal's colors at startup (light if unavailable). |
| `:show-version` | GUI or terminal | Show the editor version. |
| `:goto N` / `:N` | GUI or terminal | Go to the start of logical line N (one-based), or the last content line if N is larger. |
| `:w [PATH]` / `:fmt` or `:format` | GUI or terminal | Save / format without saving. Markdown is formatted on save; `.json` and `.jsonc` only format on explicit request. |
| `:format-with-tables` | GUI or terminal | Like `:fmt`, but also formats Markdown tables. Ordinary formatting and saving leave tables as written. |
| `:collapse-tables` | GUI or terminal | Compact only Markdown tables without saving. Keep one space on each side of each cell, without padding to match column widths. Keep alignment markers and use one dash per delimiter cell. |
| `Tab` / `Shift-Tab` | Insert mode in a Markdown table | Select the next / previous cell's contents, including in header and alignment rows. Type to replace, or press `←` / `→` to edit from the start / end. Padding and pipes are preserved. Empty cells get a caret; advancing from the last cell adds a body row. Clicking still places a caret. |
| `:toggle-task` | GUI or terminal | Toggle each Markdown task on the selected lines once. |
| `Enter` | Inside a Markdown task marker, Normal, Select, or Insert mode | Toggle that task in place. |
| `Tab` / `Shift-Tab` / `→` | Path argument to `:open` or `:w` | Complete the last path component. Prefix matches appear first, followed by other fuzzy matches. Cycle forward / backward, or accept with `→`. |
| `:q` / `:q!` / `:wq` | GUI or terminal | Close / discard unsaved changes and close / save and close. |
| `:vsplit` / `:hsplit` | GUI or terminal | Split the current buffer vertically / horizontally. |
| `:only` | GUI or terminal | Keep only the current pane. |
| `:qa` / `:qa!` | GUI or terminal | Both save the shared session and quit. Unsaved tabs are restored on the next launch. Neither quits if the session cannot be saved. |

**GhostText.** The GUI listens on `localhost:4001`. If the port is unavailable, it warns and continues without GhostText. Multiple fields sync independently, including across browser tabs. The editor tabs show the browser host when available; closing one disconnects its field. The loopback protocol does not authenticate the peer, so use a trusted extension.

The standard extension sends the browser selection on connection and text input. The patched extension also syncs selection-only changes in native text fields. Sync uses one range and does not send selection direction or secondary editor selections. See the [Chrome and Firefox setup guide](ghosttext/README.md) for the patch and form submission limits.

**Review.** Set `OPENAI_API_KEY` in the GUI process environment. The default model is `gpt-5-mini`; set `OPENAI_MODEL` to choose another Responses API model that supports Structured Outputs. The request starts immediately, with response storage disabled, and leaves the editor usable while waiting. Editing the submitted text before the response arrives discards the result. Afterward, edits, including Undo and Redo, remove only findings they touch; the remaining findings follow the text. Removed findings do not return on Undo. The lower panel is shared with the terminal without stopping its shell.

**Lint.** The GUI enables the embedded textlint rules by default. Lint checks unsaved text without sending it to OpenAI; it needs no API key, Node.js, or configuration file. Lint and Review share the panel and keys; only findings with a fix can be accepted. Run `guntitled --textlint-licenses` for the embedded dependency notices, or build with `--no-default-features --features ime` to omit textlint and keep Japanese input.

**Input origins.** `T67%` means the display is on and 67% of the non-whitespace characters of known origin in the current session were typed directly or committed via IME. Marks follow edits and Undo/Redo but are not saved.
