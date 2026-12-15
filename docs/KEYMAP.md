# Helix keymap support in untitled

This reference adds a **untitled support** column to the [Helix keymap](https://docs.helix-editor.com/keymap.html), using the [25.07.1 source](https://github.com/helix-editor/helix/blob/25.07.1/book/src/keymap.md) under [MPL-2.0](https://github.com/helix-editor/helix/blob/25.07.1/LICENSE). The tables use untitled's kebab-case spelling for command names. Configuration examples describe Helix; untitled does not read Helix configuration files.

**○** Same key and mode. **△** Partial support or different behavior; see the note in that row. **×** Not supported on this key, even if another binding performs the action.

For untitled's own shortcuts and features, see the [usage guide](USAGE.md).

## Keymap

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
| `d`     | Open document diagnostics picker (**LSP**)                              | `diagnostics-picker`                       | × Toggles the [review panel](USAGE.md#review-and-lint) on desktop |
| `D`     | Open workspace diagnostics picker (**LSP**)                             | `workspace-diagnostics-picker`             | × |
| `r`     | Rename symbol (**LSP**)                                                 | `rename-symbol`                            | × Sends the selection for [review](USAGE.md#review-and-lint) on desktop |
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

For Japanese input keys in Insert mode, see [Built-in Japanese input](USAGE.md#built-in-japanese-input).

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
