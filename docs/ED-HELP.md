# Asking Ed about untitled

Open Ed in the desktop editor with `:ed`. Type a question and press <kbd>Enter</kbd> to send it. Use <kbd>Shift</kbd>+<kbd>Enter</kbd> for a new line. You can ask about either editor, even though chat itself runs only on desktop. As with [other Ed requests](USAGE.md#desktop-chat), set `OPENAI_API_KEY` before starting the app.

When untitled creates the Ed folder, it installs `skills/help/SKILL.md`. If `$help` is missing or customized, `/ed restore-defaults` previews changes to this file and the other [Ed defaults](USAGE.md#writing-guidance-and-skills). To restore only `$help`, save the [default definition](../crates/untitled-assistant/src/defaults/help/SKILL.md) at that path under `/ed open-directory` and run `/ed reload`.

## Automatic and manual help

Ask in your own language. Ed can choose `$help` even if you leave out the name of the editor. To choose it yourself, start the message with `$help` and a space. The choice lasts for one request.

| Example message | What to look for |
|---|---|
| `Markdown プレビューを開くには？` | [In-editor and browser preview](USAGE.md#markdown-preview-and-editing), and which frontend supports them. |
| `$help Workspace って何？ Space W と Space b はどう使い分ける？` | [Workspaces](USAGE.md#workspaces) distinguishes switching sets of tabs from choosing a tab in the current set. |
| `$help 章ごとにファイルを分けた小説で、同じ会話を続けるには？` | [Opening a project](USAGE.md#workspaces) lets chapters share a conversation. Opening the files individually leaves them in Files if no project is open. |
| `$help Project 内の Scratch と普通の Scratch で Ed の会話はどう違う？` | [Workspaces](USAGE.md#workspaces) explains which drafts share a conversation. |
| `$help macOS で Ed の提案を採用するには？` | [Review shortcuts](USAGE.md#review-and-lint) and which proposal the shortcut acts on. |
| `Helix と同じように Space r でシンボル名を変更できる？` | The [Space mode table](KEYMAP.md#space-mode) distinguishes the Helix action from what untitled does on that key. |

If Ed answers from memory, retry with `$help`. Include the OS, desktop or terminal, and where the cursor is if a shortcut behaves differently than expected. For example, the terminal panel inside the desktop app and the standalone `ut` editor handle keys differently.

## Checking the answer

Look for **Skill: $help · Auto** or **Manual** in the conversation. Click a citation to preview the highlighted line beside the answer. Line numbers start at 1 and count blank lines, not screen wraps. The read-only preview leaves your tab, conversation and unsent draft in place. It works even in the Scratch workspace without Explorer. Scroll to read the surrounding text, click another citation to switch passages, or press <kbd>Esc</kbd> or click **×** to close the preview.

Each **Read** entry identifies a reference Ed requested. Click it to jump to the first line cited for that file, or to open the file from the start if there is no citation. Only references read for that request can be opened from the answer. Older chats open the current version of the reference, so the text at a line number may have changed.

Ed can read the [feature overview](../README.md#features), [usage guide](USAGE.md) and [Helix compatibility tables](KEYMAP.md) from the build you are running. These may differ from the latest online documentation. The model receives the skill description for automatic selection, then the instructions and reference names on activation. It receives a whole reference when it asks for that file. The answer still requires an OpenAI request and can be wrong.

## Editing the help skill

Choose `$help` in `/ed skills` to edit its instructions. Save and run `/ed reload` to try your changes. Ed reads only the saved definition. Moving `skills/help` out of the Ed folder and reloading removes the skill. Updating untitled leaves your edits in place and does not recreate a removed skill.

Only the four manuals travel with the running app. The paths `references/README.md`, `references/USAGE.md`, `references/KEYMAP.md` and `references/ED-HELP.md` in `$help` point to those manuals. You do not need to copy them. Use different names for [your own references](USAGE.md#writing-guidance-and-skills) to avoid a load error.
