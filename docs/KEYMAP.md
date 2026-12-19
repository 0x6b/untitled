# Helix keymap support in untitled

This reference adds a **untitled support** column to the [Helix keymap](https://docs.helix-editor.com/keymap.html), using the [25.07.1 source](https://github.com/helix-editor/helix/blob/25.07.1/book/src/keymap.md) under [MPL-2.0](https://github.com/helix-editor/helix/blob/25.07.1/LICENSE). The tables use untitled's kebab-case spelling for command names. Configuration examples describe Helix; untitled does not read Helix configuration files.

**○** Same key and mode. **△** Partial support or different behavior; see the note in that row. **×** Not supported on this key, even if another binding performs the action.

For untitled's own shortcuts and features, see the [usage guide](USAGE.md).

## Shared commands and desktop panels

Both editors support [tab and file commands](USAGE.md#tabs), [copying Markdown links, image paths and code](USAGE.md#markdown-preview-and-editing), `:format-table` and `:collapse-table`. If the terminal takes a shortcut, use `:select-tab N`, `:move-tab N`, `:reopen-closed-tab`, `:close-other-tabs` or `:close-all-tabs` directly.

The desktop command palette also covers [Ed](USAGE.md#desktop-chat), [Files](USAGE.md#desktop-file-browser), [GhostText](USAGE.md#ghosttext), [review decisions](USAGE.md#review-and-lint), `:copy-image` and `:reveal-in-file-manager`.

Some interactions have no separate `:` command:

- Pointer coordinates, drag selection, scrolling, panel sizes, focus, image enlargement and hover details depend on the current layout. Clicking an Outline entry or search result supplies the destination directly.
- Ed's message and match navigation, search scope switch, Files tree navigation and picker selection operate on the current panel or prompt. Enter and Escape confirm or cancel that local interaction. Confirmation dialogs require an answer for the specific pending operation.
- IME candidates, phrase predictions and next edit suggestions belong to the current composition or insertion point. Entering command mode would end that context. The settings have separate commands.
- Cut combines `:yank-to-clipboard` and `:delete-selection`. A menu can supply a different target than the cursor without defining a separate command for every target.

| Key | Action | Command |
|---|---|---|
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>B</kbd> | Toggle Files for file-backed tabs | `:toggle-file-browser` |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd> | Toggle Outline for documents with headings | `:toggle-outline` |
| <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>E</kbd> | Toggle Ed | `:ed` |
| <kbd>Space</kbd> <kbd>v</kbd> | Switch this tab between editing and reading | `:toggle-preview` |

Each tab remembers its central view. The left column collapses before Ed when space runs out. In Normal mode, <kbd>Ctrl</kbd>+<kbd>B</kbd> still moves up a page. In prompts, <kbd>Ctrl</kbd>+<kbd>B</kbd> and <kbd>Ctrl</kbd>+<kbd>E</kbd> move left and to the end of the line. <kbd>F2</kbd> toggles Japanese input. The terminal receives its own keystrokes.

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

Normal mode is the default mode when you launch helix. You can return to it from other modes by pressing the <kbd>Escape</kbd> key.

### Movement

> NOTE: Unlike Vim, <kbd>f</kbd>, <kbd>F</kbd>, <kbd>t</kbd> and <kbd>T</kbd> are not confined to the current line.

| Key | Description | Command | untitled support |
| ----- | ----------- | ------- | --- |
| <kbd>h</kbd>, <kbd>Left</kbd> | Move left | `move-char-left` | ○ |
| <kbd>j</kbd>, <kbd>Down</kbd> | Move down | `move-visual-line-down` | △ With a count, `j` moves by logical lines to match relative line numbers. `Down` always moves by display rows. |
| <kbd>k</kbd>, <kbd>Up</kbd> | Move up | `move-visual-line-up` | △ With a count, `k` moves by logical lines to match relative line numbers. `Up` always moves by display rows. |
| <kbd>l</kbd>, <kbd>Right</kbd> | Move right | `move-char-right` | ○ |
| <kbd>w</kbd> | Move next word start | `move-next-word-start` | △ Also stops at Japanese character-type boundaries |
| <kbd>b</kbd> | Move previous word start | `move-prev-word-start` | △ Also stops at Japanese character-type boundaries |
| <kbd>e</kbd> | Move next word end | `move-next-word-end` | △ Also stops at Japanese character-type boundaries |
| <kbd>W</kbd> | Move next WORD start | `move-next-long-word-start` | ○ |
| <kbd>B</kbd> | Move previous WORD start | `move-prev-long-word-start` | ○ |
| <kbd>E</kbd> | Move next WORD end | `move-next-long-word-end` | ○ |
| <kbd>t</kbd> | Find till next char | `find-till-char` | ○ |
| <kbd>f</kbd> | Find next char | `find-next-char` | ○ |
| <kbd>T</kbd> | Find till previous char | `till-prev-char` | ○ |
| <kbd>F</kbd> | Find previous char | `find-prev-char` | ○ |
| <kbd>G</kbd> | Go to line number `<n>` | `goto-line` | ○ Prefix with a line number, e.g. <kbd>3</kbd> <kbd>G</kbd> |
| <kbd>Alt</kbd>+<kbd>.</kbd> | Repeat last motion (<kbd>f</kbd>, <kbd>t</kbd>, <kbd>m</kbd>, <kbd>&#91;</kbd> or <kbd>&#93;</kbd>) | `repeat-last-motion` | × |
| <kbd>Home</kbd> | Move to the start of the line | `goto-line-start` | ○ |
| <kbd>End</kbd> | Move to the end of the line | `goto-line-end` | ○ |
| <kbd>Ctrl</kbd>+<kbd>b</kbd>, <kbd>PageUp</kbd> | Move page up | `page-up` | ○ |
| <kbd>Ctrl</kbd>+<kbd>f</kbd>, <kbd>PageDown</kbd> | Move page down | `page-down` | ○ |
| <kbd>Ctrl</kbd>+<kbd>u</kbd> | Move cursor and page half page up | `page-cursor-half-up` | ○ |
| <kbd>Ctrl</kbd>+<kbd>d</kbd> | Move cursor and page half page down | `page-cursor-half-down` | ○ |
| <kbd>Ctrl</kbd>+<kbd>i</kbd> | Jump forward on the jumplist | `jump-forward` | × |
| <kbd>Ctrl</kbd>+<kbd>o</kbd> | Jump backward on the jumplist | `jump-backward` | × |
| <kbd>Ctrl</kbd>+<kbd>s</kbd> | Save the current selection to the jumplist | `save-selection` | × |

### Changes

| Key | Description | Command | untitled support |
| ----- | ----------- | ------- | --- |
| <kbd>r</kbd> | Replace with a character | `replace` | ○ |
| <kbd>R</kbd> | Replace with yanked text | `replace-with-yanked` | ○ |
| <kbd>~</kbd> | Switch case of the selected text | `switch-case` | ○ |
| <kbd>&#96;</kbd> | Set the selected text to lower case | `switch-to-lowercase` | × |
| <kbd>Alt</kbd>+<kbd>&#96;</kbd> | Set the selected text to upper case | `switch-to-uppercase` | × |
| <kbd>i</kbd> | Insert before selection | `insert-mode` | ○ |
| <kbd>a</kbd> | Insert after selection (append) | `append-mode` | ○ |
| <kbd>I</kbd> | Insert at the start of the line | `insert-at-line-start` | ○ |
| <kbd>A</kbd> | Insert at the end of the line | `insert-at-line-end` | ○ |
| <kbd>o</kbd> | Open new line below selection | `open-below` | ○ |
| <kbd>O</kbd> | Open new line above selection | `open-above` | ○ |
| <kbd>.</kbd> | Repeat last insert | N/A | × |
| <kbd>u</kbd> | Undo change | `undo` | ○ |
| <kbd>U</kbd> | Redo change | `redo` | ○ |
| <kbd>Alt</kbd>+<kbd>u</kbd> | Move backward in history | `earlier` | × |
| <kbd>Alt</kbd>+<kbd>U</kbd> | Move forward in history | `later` | × |
| <kbd>y</kbd> | Yank selection | `yank` | ○ |
| <kbd>p</kbd> | Paste after selection | `paste-after` | ○ |
| <kbd>P</kbd> | Paste before selection | `paste-before` | ○ |
| <kbd>"</kbd> `<reg>` | Select a register to yank to or paste from | `select-register` | × |
| <kbd>&gt;</kbd> | Indent selection | `indent` | ○ |
| <kbd>&lt;</kbd> | Unindent selection | `unindent` | ○ |
| <kbd>=</kbd> | Format selection (**LSP**) | `format-selections` | × |
| <kbd>d</kbd> | Delete selection | `delete-selection` | ○ |
| <kbd>Alt</kbd>+<kbd>d</kbd> | Delete selection, without yanking | `delete-selection-noyank` | × |
| <kbd>c</kbd> | Change selection (delete and enter insert mode) | `change-selection` | ○ |
| <kbd>Alt</kbd>+<kbd>c</kbd> | Change selection (delete and enter insert mode, without yanking) | `change-selection-noyank` | × |
| <kbd>Ctrl</kbd>+<kbd>a</kbd> | Increment object (number) under cursor | `increment` | ○ |
| <kbd>Ctrl</kbd>+<kbd>x</kbd> | Decrement object (number) under cursor | `decrement` | ○ |
| <kbd>Q</kbd> | Start/stop macro recording to the selected register (experimental) | `record-macro` | × |
| <kbd>q</kbd> | Play back a recorded macro from the selected register (experimental) | `replay-macro` | × |

#### Shell

| Key | Description | Command | untitled support |
| ------ | ----------- | ------- | --- |
| <kbd>&#124;</kbd> | Pipe each selection through shell command, replacing with output | `shell-pipe` | ○ |
| <kbd>Alt</kbd>+<kbd>&#124;</kbd> | Pipe each selection into shell command, ignoring output | `shell-pipe-to` | × |
| <kbd>!</kbd> | Run shell command, inserting output before each selection | `shell-insert-output` | ○ |
| <kbd>Alt</kbd>+<kbd>!</kbd> | Run shell command, appending output after each selection | `shell-append-output` | × |
| <kbd>$</kbd> | Pipe each selection into shell command, keep selections where command returned 0 | `shell-keep-pipe` | × |


### Selection manipulation

| Key | Description | Command | untitled support |
| ----- | ----------- | ------- | --- |
| <kbd>s</kbd> | Select all regex matches inside selections | `select-regex` | ○ Shows the last search pattern as a placeholder; empty <kbd>Enter</kbd> reuses it. |
| <kbd>S</kbd> | Split selection into sub selections on regex matches | `split-selection` | × |
| <kbd>Alt</kbd>+<kbd>s</kbd> | Split selection on newlines | `split-selection-on-newline` | ○ |
| <kbd>Alt</kbd>+<kbd>minus</kbd> | Merge selections | `merge-selections` | × |
| <kbd>Alt</kbd>+<kbd>&#95;</kbd> | Merge consecutive selections | `merge-consecutive-selections` | × |
| <kbd>&amp;</kbd> | Align selection in columns | `align-selections` | ○ |
| <kbd>&#95;</kbd> | Trim whitespace from the selection | `trim-selections` | ○ |
| <kbd>;</kbd> | Collapse selection onto a single cursor | `collapse-selection` | ○ |
| <kbd>Alt</kbd>+<kbd>;</kbd> | Flip selection cursor and anchor | `flip-selections` | ○ |
| <kbd>Alt</kbd>+<kbd>:</kbd> | Ensures the selection is in forward direction | `ensure-selections-forward` | × |
| <kbd>,</kbd> | Keep only the primary selection | `keep-primary-selection` | ○ |
| <kbd>Alt</kbd>+<kbd>,</kbd> | Remove the primary selection | `remove-primary-selection` | ○ |
| <kbd>C</kbd> | Copy selection onto the next line (Add cursor below) | `copy-selection-on-next-line` | ○ |
| <kbd>Alt</kbd>+<kbd>C</kbd> | Copy selection onto the previous line (Add cursor above) | `copy-selection-on-prev-line` | × |
| <kbd>(</kbd> | Rotate main selection backward | `rotate-selections-backward` | ○ |
| <kbd>)</kbd> | Rotate main selection forward | `rotate-selections-forward` | ○ |
| <kbd>Alt</kbd>+<kbd>(</kbd> | Rotate selection contents backward | `rotate-selection-contents-backward` | × |
| <kbd>Alt</kbd>+<kbd>)</kbd> | Rotate selection contents forward | `rotate-selection-contents-forward` | × |
| <kbd>%</kbd> | Select entire file | `select-all` | ○ |
| <kbd>x</kbd> | Select current line, if already selected, extend to next line | `extend-line-below` | ○ |
| <kbd>X</kbd> | Extend selection to line bounds (line-wise selection) | `extend-to-line-bounds` | × |
| <kbd>Alt</kbd>+<kbd>x</kbd> | Shrink selection to line bounds (line-wise selection) | `shrink-to-line-bounds` | × |
| <kbd>J</kbd> | Join lines inside selection | `join-selections` | △ Also selects the inserted space |
| <kbd>Alt</kbd>+<kbd>J</kbd> | Join lines inside selection and select the inserted space | `join-selections-space` | × Use <kbd>J</kbd> in untitled |
| <kbd>K</kbd> | Keep selections matching the regex | `keep-selections` | ○ Shows the last search pattern as a placeholder; empty <kbd>Enter</kbd> reuses it. |
| <kbd>Alt</kbd>+<kbd>K</kbd> | Remove selections matching the regex | `remove-selections` | ○ Shows the last search pattern as a placeholder; empty <kbd>Enter</kbd> reuses it. |
| <kbd>Ctrl</kbd>+<kbd>c</kbd> | Comment/uncomment the selections | `toggle-comments` | × |
| <kbd>Alt</kbd>+<kbd>o</kbd>, <kbd>Alt</kbd>+<kbd>up</kbd> | Expand selection to parent syntax node (**TS**) | `expand-selection` | ○ Expands each selection through Markdown syntax and whole lines, including their line endings. |
| <kbd>Alt</kbd>+<kbd>i</kbd>, <kbd>Alt</kbd>+<kbd>down</kbd> | Shrink syntax tree object selection (**TS**) | `shrink-selection` | ○ Retraces expansion steps, restoring the original selections even after they merge. |
| <kbd>Alt</kbd>+<kbd>p</kbd>, <kbd>Alt</kbd>+<kbd>left</kbd> | Select previous sibling node in syntax tree (**TS**) | `select-prev-sibling` | × |
| <kbd>Alt</kbd>+<kbd>n</kbd>, <kbd>Alt</kbd>+<kbd>right</kbd> | Select next sibling node in syntax tree (**TS**) | `select-next-sibling` | × |
| <kbd>Alt</kbd>+<kbd>a</kbd> | Select all sibling nodes in syntax tree (**TS**) | `select-all-siblings` | × |
| <kbd>Alt</kbd>+<kbd>I</kbd>, <kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>down</kbd>| Select all children nodes in syntax tree (**TS**) | `select-all-children` | × |
| <kbd>Alt</kbd>+<kbd>e</kbd> | Move to end of parent node in syntax tree (**TS**) | `move-parent-node-end` | × |
| <kbd>Alt</kbd>+<kbd>b</kbd> | Move to start of parent node in syntax tree (**TS**) | `move-parent-node-start` | × |

<kbd>C</kbd> copies each selection to the same visual columns below. If a target column falls inside a wide character, such as a kanji, the copy uses the start of that character. If an endpoint would fall past the end of a line, <kbd>C</kbd> skips that target.

### Search

Search commands all operate on the `/` register by default. To use a different register, use `"<char>`.

| Key | Description | Command | untitled support |
| ----- | ----------- | ------- | --- |
| <kbd>/</kbd> | Search for regex pattern | `search` | ○ |
| <kbd>?</kbd> | Search for previous pattern | `rsearch` | ○ |
| <kbd>n</kbd> | Select next search match | `search-next` | ○ |
| <kbd>N</kbd> | Select previous search match | `search-prev` | ○ |
| <kbd>&#42;</kbd> | Use current selection as the search pattern, automatically wrapping with `\b` on word boundaries | `search-selection-detect-word-boundaries` | ○ |
| <kbd>Alt</kbd>+<kbd>&#42;</kbd> | Use current selection as the search pattern | `search-selection` | ○ |

### Minor modes

These sub-modes are accessible from normal mode and typically switch back to normal mode after a command.

| Key | Description | Command | untitled support |
| ----- | ----------- | ------- | --- |
| <kbd>v</kbd> | Enter [select (extend) mode](#select--extend-mode) | `select-mode` | ○ |
| <kbd>g</kbd> | Enter [goto mode](#goto-mode) | N/A | ○ |
| <kbd>m</kbd> | Enter [match mode](#match-mode) | N/A | ○ |
| <kbd>:</kbd> | Enter command mode | `command-mode` | ○ |
| <kbd>z</kbd> | Enter [view mode](#view-mode) | N/A | △ Centering only |
| <kbd>Z</kbd> | Enter sticky [view mode](#view-mode) | N/A | × |
| <kbd>Ctrl</kbd>+<kbd>w</kbd> | Enter [window mode](#window-mode) | N/A | △ Split or keep the focused pane |
| <kbd>Space</kbd> | Enter [space mode](#space-mode) | N/A | ○ |

These modes (except command mode) can be configured by
[remapping keys](https://docs.helix-editor.com/remapping.html#minor-modes).

#### View mode

Accessed by typing <kbd>z</kbd> in [normal mode](#normal-mode).

View mode is intended for scrolling and manipulating the view without changing
the selection. The "sticky" variant of this mode (accessed by typing <kbd>Z</kbd> in
normal mode) is persistent and can be exited using the escape key. This is
useful when you're simply looking over text and not actively editing it.


| Key | Description | Command | untitled support |
| ----- | ----------- | ------- | --- |
| <kbd>z</kbd>, <kbd>c</kbd> | Vertically center the line | `align-view-center` | ○ |
| <kbd>t</kbd> | Align the line to the top of the screen | `align-view-top` | × |
| <kbd>b</kbd> | Align the line to the bottom of the screen | `align-view-bottom` | × |
| <kbd>m</kbd> | Align the line to the middle of the screen (horizontally) | `align-view-middle` | × |
| <kbd>j</kbd>, <kbd>down</kbd> | Scroll the view downwards | `scroll-down` | × |
| <kbd>k</kbd>, <kbd>up</kbd> | Scroll the view upwards | `scroll-up` | × |
| <kbd>Ctrl</kbd>+<kbd>f</kbd>, <kbd>PageDown</kbd> | Move page down | `page-down` | × |
| <kbd>Ctrl</kbd>+<kbd>b</kbd>, <kbd>PageUp</kbd> | Move page up | `page-up` | × |
| <kbd>Ctrl</kbd>+<kbd>u</kbd> | Move cursor and page half page up | `page-cursor-half-up` | × |
| <kbd>Ctrl</kbd>+<kbd>d</kbd> | Move cursor and page half page down | `page-cursor-half-down` | × |

#### Goto mode

Accessed by typing <kbd>g</kbd> in [normal mode](#normal-mode).

Jumps to various locations.

| Key | Description | Command | untitled support |
| ----- | ----------- | ------- | --- |
| <kbd>g</kbd> | Go to line number `<n>` else start of file | `goto-file-start` | ○ |
| <kbd>&#124;</kbd> | Go to column number `<n>` else start of line | `goto-column` | ○ |
| <kbd>e</kbd> | Go to the end of the file | `goto-last-line` | ○ |
| <kbd>f</kbd> | Go to files in the selections | `goto-file` | × |
| <kbd>h</kbd> | Go to the start of the line | `goto-line-start` | ○ |
| <kbd>l</kbd> | Go to the end of the line | `goto-line-end` | ○ |
| <kbd>s</kbd> | Go to first non-whitespace character of the line | `goto-first-nonwhitespace` | ○ |
| <kbd>t</kbd> | Go to the top of the screen | `goto-window-top` | ○ |
| <kbd>c</kbd> | Go to the middle of the screen | `goto-window-center` | ○ |
| <kbd>b</kbd> | Go to the bottom of the screen | `goto-window-bottom` | ○ |
| <kbd>d</kbd> | Go to definition (**LSP**) | `goto-definition` | × |
| <kbd>y</kbd> | Go to type definition (**LSP**) | `goto-type-definition` | × |
| <kbd>r</kbd> | Go to references (**LSP**) | `goto-reference` | × |
| <kbd>i</kbd> | Go to implementation (**LSP**) | `goto-implementation` | × |
| <kbd>a</kbd> | Go to the last accessed/alternate file | `goto-last-accessed-file` | × |
| <kbd>m</kbd> | Go to the last modified/alternate file | `goto-last-modified-file` | × |
| <kbd>n</kbd> | Go to next buffer | `goto-next-buffer` | △ Cycles through tabs in display order |
| <kbd>p</kbd> | Go to previous buffer | `goto-previous-buffer` | △ Cycles through tabs in reverse display order |
| <kbd>.</kbd> | Go to last modification in current file | `goto-last-modification` | ○ Uses the current tab’s restored undo history, including unnamed drafts |
| <kbd>j</kbd> | Move down textual (instead of visual) line | `move-line-down` | ○ |
| <kbd>k</kbd> | Move up textual (instead of visual) line | `move-line-up` | ○ |
| <kbd>w</kbd> | Show labels at each word and select the word that belongs to the entered labels | `goto-word` | × |

#### Match mode

Accessed by typing <kbd>m</kbd> in [normal mode](#normal-mode).

Please refer to the relevant sections for detailed explanations about [surround](https://docs.helix-editor.com/surround.html) and [textobjects](https://docs.helix-editor.com/textobjects.html).

| Key | Description | Command | untitled support |
| ----- | ----------- | ------- | --- |
| <kbd>m</kbd> | Goto matching bracket (**TS**) | `match-brackets` | × |
| <kbd>s</kbd> `<char>` | Surround current selection with `<char>` | `surround-add` | ○ |
| <kbd>r</kbd> `<from><to>` | Replace surround character `<from>` with `<to>` | `surround-replace` | ○ |
| <kbd>d</kbd> `<char>` | Delete surround character `<char>` | `surround-delete` | ○ |
| <kbd>a</kbd> `<object>` | Select around textobject | `select-textobject-around` | △ <kbd>w</kbd>, <kbd>W</kbd>, <kbd>p</kbd>, an explicit pair, or the closest pair (<kbd>m</kbd>) |
| <kbd>i</kbd> `<object>` | Select inside textobject | `select-textobject-inner` | △ <kbd>w</kbd>, <kbd>W</kbd>, <kbd>p</kbd>, an explicit pair, or the closest pair (<kbd>m</kbd>) |

TODO: Mappings for selecting syntax nodes (a superset of <kbd>&#91;</kbd>).

#### Window mode

Accessed by typing <kbd>Ctrl</kbd>+<kbd>w</kbd> in [normal mode](#normal-mode).

This layer is similar to Vim keybindings as Kakoune does not support windows.

| Key | Description | Command | untitled support |
| ----- | ------------- | ------- | --- |
| <kbd>w</kbd>, <kbd>Ctrl</kbd>+<kbd>w</kbd> | Switch to next window | `rotate-view` | × |
| <kbd>v</kbd>, <kbd>Ctrl</kbd>+<kbd>v</kbd> | Vertical right split | `vsplit` | ○ |
| <kbd>s</kbd>, <kbd>Ctrl</kbd>+<kbd>s</kbd> | Horizontal bottom split | `hsplit` | ○ |
| <kbd>f</kbd> | Go to files in the selections in horizontal splits | `goto-file` | × |
| <kbd>F</kbd> | Go to files in the selections in vertical splits | `goto-file` | × |
| <kbd>h</kbd>, <kbd>Ctrl</kbd>+<kbd>h</kbd>, <kbd>Left</kbd> | Move to left split | `jump-view-left` | × |
| <kbd>j</kbd>, <kbd>Ctrl</kbd>+<kbd>j</kbd>, <kbd>Down</kbd> | Move to split below | `jump-view-down` | × |
| <kbd>k</kbd>, <kbd>Ctrl</kbd>+<kbd>k</kbd>, <kbd>Up</kbd> | Move to split above | `jump-view-up` | × |
| <kbd>l</kbd>, <kbd>Ctrl</kbd>+<kbd>l</kbd>, <kbd>Right</kbd> | Move to right split | `jump-view-right` | × |
| <kbd>q</kbd>, <kbd>Ctrl</kbd>+<kbd>q</kbd> | Close current window | `wclose` | × |
| <kbd>o</kbd>, <kbd>Ctrl</kbd>+<kbd>o</kbd> | Only keep the current window, closing all the others | `wonly` | ○ Runs `:only`; keeps all buffers open |
| <kbd>H</kbd> | Swap window to the left | `swap-view-left` | × |
| <kbd>J</kbd> | Swap window downwards | `swap-view-down` | × |
| <kbd>K</kbd> | Swap window upwards | `swap-view-up` | × |
| <kbd>L</kbd> | Swap window to the right | `swap-view-right` | × |

#### Space mode

Accessed by typing <kbd>Space</kbd> in [normal mode](#normal-mode).

This layer is a kludge of mappings, mostly pickers.

| Key | Description | Command | untitled support |
| ----- | ----------- | ------- | --- |
| <kbd>f</kbd> | Open file picker at LSP workspace root | `file-picker` | △ Uses the Git root instead of the LSP workspace root |
| <kbd>F</kbd> | Open file picker at current working directory | `file-picker-in-current-directory` | ○ |
| <kbd>b</kbd> | Open buffer picker | `buffer-picker` | ○ Includes unnamed drafts |
| <kbd>j</kbd> | Open jumplist picker | `jumplist-picker` | × |
| <kbd>g</kbd> | Open changed file picker | `changed-file-picker` | × |
| <kbd>G</kbd> | Debug (experimental) | N/A | × |
| <kbd>k</kbd> | Show documentation for item under cursor in a [popup](#popup) (**LSP**) | `hover` | × |
| <kbd>s</kbd> | Open document symbol picker (**LSP**) | `symbol-picker` | △ Markdown table of contents from the current buffer, without LSP. Filter by heading or parent, then press <kbd>Enter</kbd> to jump or <kbd>Esc</kbd> to cancel. |
| <kbd>S</kbd> | Open workspace symbol picker (**LSP**) | `workspace-symbol-picker` | × |
| <kbd>d</kbd> | Open document diagnostics picker (**LSP**) | `diagnostics-picker` | × Toggles the [review card and markers](USAGE.md#review-and-lint) on desktop |
| <kbd>D</kbd> | Open workspace diagnostics picker (**LSP**) | `workspace-diagnostics-picker` | × |
| <kbd>r</kbd> | Rename symbol (**LSP**) | `rename-symbol` | × Quotes the selection in [Ed](USAGE.md#desktop-chat) without sending it on desktop |
| <kbd>a</kbd> | Apply code action (**LSP**) | `code-action` | × |
| <kbd>h</kbd> | Select symbol references (**LSP**) | `select-references-to-symbol-under-cursor` | × |
| <kbd>'</kbd> | Open last fuzzy picker | `last-picker` | × |
| <kbd>w</kbd> | Enter [window mode](#window-mode) | N/A | △ Split or keep the focused pane |
| <kbd>c</kbd> | Comment/uncomment selections | `toggle-comments` | × |
| <kbd>C</kbd> | Block comment/uncomment selections | `toggle-block-comments` | × |
| <kbd>Alt</kbd>+<kbd>c</kbd> | Line comment/uncomment selections | `toggle-line-comments` | × |
| <kbd>p</kbd> | Paste system clipboard after selections | `paste-clipboard-after` | △ [Paste as Markdown](USAGE.md#markdown-paste) (`paste-as-markdown`) at the ordinary paste position. |
| <kbd>P</kbd> | Paste system clipboard before selections | `paste-clipboard-before` | × |
| <kbd>y</kbd> | Yank selections to clipboard | `yank-to-clipboard` | △ Joins selections with newlines; copies HTML and the original Markdown. Over SSH or without a supported system clipboard, the terminal uses OSC 52 for plain text. |
| <kbd>Y</kbd> | Yank main selection to clipboard | `yank-main-selection-to-clipboard` | × |
| <kbd>R</kbd> | Replace selections by clipboard contents | `replace-selections-with-clipboard` | ○ |
| <kbd>/</kbd> | Search text in project files | `global-search` | ○ Results update as you type; <kbd>Enter</kbd> jumps to the selected match |
| <kbd>o</kbd> | Open the Markdown link under the cursor | `open-link` | ○ Local `.md` and `.txt` open in editor tabs; other files and web links use the system default app |
| <kbd>?</kbd> | Open command palette | `command-palette` | × |

##### Popup

Displays documentation for item under cursor. Remapping currently not supported.

| Key | Description | untitled support |
| ---- | ----------- | --- |
| <kbd>Ctrl</kbd>+<kbd>u</kbd> | Scroll up | × |
| <kbd>Ctrl</kbd>+<kbd>d</kbd> | Scroll down | × |

##### Completion Menu

Displays documentation for the selected completion item. Remapping currently not supported.

| Key | Description | untitled support |
| ---- | ----------- | --- |
| <kbd>Shift</kbd>+<kbd>Tab</kbd>, <kbd>Ctrl</kbd>+<kbd>p</kbd>, <kbd>Up</kbd> | Previous entry | × |
| <kbd>Tab</kbd>, <kbd>Ctrl</kbd>+<kbd>n</kbd>, <kbd>Down</kbd> | Next entry | × |
| <kbd>Enter</kbd> | Close menu and accept completion | × |
| <kbd>Ctrl</kbd>+<kbd>c</kbd> | Close menu and reject completion | × |

Any other keypresses result in the completion being accepted.

##### Signature-help Popup

Displays the signature of the selected completion item. Remapping currently not supported.

| Key | Description | untitled support |
| ---- | ----------- | --- |
| <kbd>Alt</kbd>+<kbd>p</kbd> | Previous signature | × |
| <kbd>Alt</kbd>+<kbd>n</kbd> | Next signature | × |

#### Unimpaired

These mappings are in the style of [vim-unimpaired](https://github.com/tpope/vim-unimpaired).

| Key | Description | Command | untitled support |
| ----- | ----------- | ------- | --- |
| <kbd>&#93;</kbd> <kbd>d</kbd> | Go to next diagnostic (**LSP**) | `goto-next-diag` | × |
| <kbd>&#91;</kbd> <kbd>d</kbd> | Go to previous diagnostic (**LSP**) | `goto-prev-diag` | × |
| <kbd>&#93;</kbd> <kbd>D</kbd> | Go to last diagnostic in document (**LSP**) | `goto-last-diag` | × |
| <kbd>&#91;</kbd> <kbd>D</kbd> | Go to first diagnostic in document (**LSP**) | `goto-first-diag` | × |
| <kbd>&#93;</kbd> <kbd>f</kbd> | Go to next function (**TS**) | `goto-next-function` | × |
| <kbd>&#91;</kbd> <kbd>f</kbd> | Go to previous function (**TS**) | `goto-prev-function` | × |
| <kbd>&#93;</kbd> <kbd>t</kbd> | Go to next type definition (**TS**) | `goto-next-class` | × |
| <kbd>&#91;</kbd> <kbd>t</kbd> | Go to previous type definition (**TS**) | `goto-prev-class` | × |
| <kbd>&#93;</kbd> <kbd>a</kbd> | Go to next argument/parameter (**TS**) | `goto-next-parameter` | × |
| <kbd>&#91;</kbd> <kbd>a</kbd> | Go to previous argument/parameter (**TS**) | `goto-prev-parameter` | × |
| <kbd>&#93;</kbd> <kbd>c</kbd> | Go to next comment (**TS**) | `goto-next-comment` | × |
| <kbd>&#91;</kbd> <kbd>c</kbd> | Go to previous comment (**TS**) | `goto-prev-comment` | × |
| <kbd>&#93;</kbd> <kbd>T</kbd> | Go to next test (**TS**) | `goto-next-test` | × |
| <kbd>&#91;</kbd> <kbd>T</kbd> | Go to previous test (**TS**) | `goto-prev-test` | × |
| <kbd>&#93;</kbd> <kbd>p</kbd> | Go to next paragraph | `goto-next-paragraph` | ○ |
| <kbd>&#91;</kbd> <kbd>p</kbd> | Go to previous paragraph | `goto-prev-paragraph` | ○ |
| <kbd>&#93;</kbd> <kbd>g</kbd> | Go to next change | `goto-next-change` | × |
| <kbd>&#91;</kbd> <kbd>g</kbd> | Go to previous change | `goto-prev-change` | × |
| <kbd>&#93;</kbd> <kbd>G</kbd> | Go to last change | `goto-last-change` | × |
| <kbd>&#91;</kbd> <kbd>G</kbd> | Go to first change | `goto-first-change` | × |
| <kbd>&#93;</kbd> <kbd>Space</kbd> | Add newline below | `add-newline-below` | × |
| <kbd>&#91;</kbd> <kbd>Space</kbd> | Add newline above | `add-newline-above` | × |

## Insert mode

Accessed by typing <kbd>i</kbd> in [normal mode](#normal-mode).

Insert mode bindings are minimal by default. Helix is designed to
be a modal editor, and this is reflected in the user experience and internal
mechanics. Changes to the text are only saved for undos when
escaping from insert mode to normal mode.

> 💡 New users are strongly encouraged to learn the modal editing paradigm
> to get the smoothest experience.

| Key | Description | Command | untitled support |
| ----- | ----------- | ------- | --- |
| <kbd>Escape</kbd> | Switch to normal mode | `normal-mode` | ○ |
| <kbd>Ctrl</kbd>+<kbd>s</kbd> | Commit undo checkpoint | `commit-undo-checkpoint` | × |
| <kbd>Ctrl</kbd>+<kbd>x</kbd> | Autocomplete | `completion` | × |
| <kbd>Ctrl</kbd>+<kbd>r</kbd> | Insert a register content | `insert-register` | × |
| <kbd>Ctrl</kbd>+<kbd>w</kbd>, <kbd>Alt</kbd>+<kbd>Backspace</kbd> | Delete previous word | `delete-word-backward` | ○ |
| <kbd>Alt</kbd>+<kbd>d</kbd>, <kbd>Alt</kbd>+<kbd>Delete</kbd> | Delete next word | `delete-word-forward` | ○ |
| <kbd>Ctrl</kbd>+<kbd>u</kbd> | Delete to start of line | `kill-to-line-start` | ○ |
| <kbd>Ctrl</kbd>+<kbd>k</kbd> | Delete to end of line | `kill-to-line-end` | ○ |
| <kbd>Ctrl</kbd>+<kbd>h</kbd>, <kbd>Backspace</kbd>, <kbd>Shift</kbd>+<kbd>Backspace</kbd> | Delete previous char | `delete-char-backward` | △ Backspace variants only |
| <kbd>Ctrl</kbd>+<kbd>d</kbd>, <kbd>Delete</kbd> | Delete next char | `delete-char-forward` | ○ |
| <kbd>Ctrl</kbd>+<kbd>j</kbd>, <kbd>Enter</kbd> | Insert new line | `insert-newline` | ○ Keeps indentation and continues Markdown lists, tasks (unchecked), and quotes. <kbd>Enter</kbd> on an empty item exits one level. |
| <kbd>Tab</kbd>, <kbd>Shift</kbd>+<kbd>Tab</kbd> | Navigate tables or nest/unnest list items | N/A | ○ In a list, from the line start through the marker's trailing space. <kbd>Tab</kbd> nests under the preceding item; <kbd>Shift</kbd>+<kbd>Tab</kbd> moves out one level. Elsewhere, <kbd>Tab</kbd> inserts a tab and <kbd>Shift</kbd>+<kbd>Tab</kbd> does nothing. |

These keys are not recommended, but are included for new users less familiar
with modal editors.

| Key | Description | Command | untitled support |
| ----- | ----------- | ------- | --- |
| <kbd>Up</kbd> | Move to previous line | `move-line-up` | ○ |
| <kbd>Down</kbd> | Move to next line | `move-line-down` | ○ |
| <kbd>Left</kbd> | Backward a char | `move-char-left` | ○ |
| <kbd>Right</kbd> | Forward a char | `move-char-right` | ○ |
| <kbd>PageUp</kbd> | Move one page up | `page-up` | × |
| <kbd>PageDown</kbd> | Move one page down | `page-down` | × |
| <kbd>Home</kbd> | Move to line start | `goto-line-start` | × |
| <kbd>End</kbd> | Move to line end | `goto-line-end-newline` | × |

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

Accessed by typing <kbd>v</kbd> in [normal mode](#normal-mode).

Select mode echoes Normal mode, but changes any movements to extend
selections rather than replace them. Goto motions are also changed to
extend, so that <kbd>v</kbd> <kbd>g</kbd> <kbd>l</kbd>, for example, extends the selection to the end of
the line.

Search is also affected. By default, <kbd>n</kbd> and <kbd>N</kbd> will remove the current
selection and select the next instance of the search term. Toggling this
mode before pressing <kbd>n</kbd> or <kbd>N</kbd> makes it possible to keep the current
selection. Toggling it on and off during your iterative searching allows
you to selectively add search terms to your selections.

## Picker

Keys to use within picker. Remapping currently not supported.
See the documentation page on [pickers](https://docs.helix-editor.com/pickers.html) for more info.
[Prompt](#prompt) keybinds also work in pickers, except where they conflict with picker keybinds.

| Key | Description | untitled support |
| ----- | ------------- | --- |
| <kbd>Shift</kbd>+<kbd>Tab</kbd>, <kbd>Up</kbd>, <kbd>Ctrl</kbd>+<kbd>p</kbd> | Previous entry | △ <kbd>Shift</kbd>+<kbd>Tab</kbd> and <kbd>Up</kbd> only |
| <kbd>Tab</kbd>, <kbd>Down</kbd>, <kbd>Ctrl</kbd>+<kbd>n</kbd> | Next entry | △ <kbd>Tab</kbd> and <kbd>Down</kbd> only |
| <kbd>PageUp</kbd>, <kbd>Ctrl</kbd>+<kbd>u</kbd> | Page up | ○ |
| <kbd>PageDown</kbd>, <kbd>Ctrl</kbd>+<kbd>d</kbd> | Page down | ○ |
| <kbd>Home</kbd> | Go to first entry | ○ |
| <kbd>End</kbd> | Go to last entry | ○ |
| <kbd>Enter</kbd> | Open selected | ○ |
| <kbd>Alt</kbd>+<kbd>Enter</kbd> | Open selected in the background without closing the picker | ○ |
| <kbd>Ctrl</kbd>+<kbd>s</kbd> | Open horizontally | ○ |
| <kbd>Ctrl</kbd>+<kbd>v</kbd> | Open vertically | ○ |
| <kbd>Ctrl</kbd>+<kbd>t</kbd> | Toggle preview | ○ |
| <kbd>Escape</kbd>, <kbd>Ctrl</kbd>+<kbd>c</kbd> | Close picker | ○ |

## Prompt

Keys to use within prompt, Remapping currently not supported.

| Key | Description | untitled support |
| ----- | ------------- | --- |
| <kbd>Escape</kbd>, <kbd>Ctrl</kbd>+<kbd>c</kbd> | Close prompt | ○ |
| <kbd>Alt</kbd>+<kbd>b</kbd>, <kbd>Ctrl</kbd>+<kbd>Left</kbd> | Backward a word | ○ |
| <kbd>Ctrl</kbd>+<kbd>b</kbd>, <kbd>Left</kbd> | Backward a char | ○ |
| <kbd>Alt</kbd>+<kbd>f</kbd>, <kbd>Ctrl</kbd>+<kbd>Right</kbd> | Forward a word | ○ |
| <kbd>Ctrl</kbd>+<kbd>f</kbd>, <kbd>Right</kbd> | Forward a char | ○ |
| <kbd>Ctrl</kbd>+<kbd>e</kbd>, <kbd>End</kbd> | Move prompt end | ○ |
| <kbd>Ctrl</kbd>+<kbd>a</kbd>, <kbd>Home</kbd> | Move prompt start | ○ |
| <kbd>Ctrl</kbd>+<kbd>w</kbd>, <kbd>Alt</kbd>+<kbd>Backspace</kbd>, <kbd>Ctrl</kbd>+<kbd>Backspace</kbd> | Delete previous word | ○ |
| <kbd>Alt</kbd>+<kbd>d</kbd>, <kbd>Alt</kbd>+<kbd>Delete</kbd>, <kbd>Ctrl</kbd>+<kbd>Delete</kbd> | Delete next word | ○ |
| <kbd>Ctrl</kbd>+<kbd>u</kbd> | Delete to start of line | ○ |
| <kbd>Ctrl</kbd>+<kbd>k</kbd> | Delete to end of line | ○ |
| <kbd>Backspace</kbd>, <kbd>Ctrl</kbd>+<kbd>h</kbd>, <kbd>Shift</kbd>+<kbd>Backspace</kbd> | Delete previous char | ○ |
| <kbd>Delete</kbd>, <kbd>Ctrl</kbd>+<kbd>d</kbd> | Delete next char | ○ |
| <kbd>Ctrl</kbd>+<kbd>s</kbd> | Insert a word under doc cursor, may be changed to Ctrl-r Ctrl-w later | × |
| <kbd>Ctrl</kbd>+<kbd>p</kbd>, <kbd>Up</kbd> | Select previous history | × |
| <kbd>Ctrl</kbd>+<kbd>n</kbd>, <kbd>Down</kbd> | Select next history | × |
| <kbd>Ctrl</kbd>+<kbd>r</kbd> | Insert the content of the register selected by following input char | × |
| <kbd>Tab</kbd> | Select next completion item | △ Completes command names and path arguments to `:open` and `:w` |
| <kbd>BackTab</kbd> | Select previous completion item | ○ |
| <kbd>Enter</kbd> | Open selected | ○ |
