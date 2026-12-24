# Asking Ed about untitled

Ask about either editor in your own language. Set `OPENAI_API_KEY` before starting the editor that runs Ed. For a remote project, that is the device holding the project.

- On desktop, open Ed with `:ed`. Type a question and press <kbd>Enter</kbd> to send it. Use <kbd>Shift</kbd>+<kbd>Enter</kbd> for a new line.
- In the terminal editor or on desktop, run `:ask $help How do I reopen a closed tab?` from the manuscript.

**[Manuscript chat](USAGE.md#asking-ed-about-a-manuscript) sends the current text and selections to the device running Ed, even for help.** This applies to `:ask` and the remote sidebar. To ask without sharing a manuscript, switch to a new empty Scratch tab on this device first.

## Automatic and manual help

Ask in your own language. Ed can choose `$help` even if you leave out the name of the editor. To choose it yourself, start the message with `$help` and a space. The choice lasts for one request.

| Example message | What to look for |
|---|---|
| `Markdown プレビューを開くには？` | [In-editor and browser preview](USAGE.md#markdown-preview-and-editing), and which frontend supports them. |
| `$help Workspace って何？ Space W と Space b はどう使い分ける？` | [Workspaces](USAGE.md#workspaces) distinguishes switching sets of tabs from choosing a tab in the current set. |
| `$help 章ごとにファイルを分けた小説で、同じ会話を続けるには？` | The [local desktop sidebar](USAGE.md#workspaces) shares a project conversation. [Manuscript chat](USAGE.md#asking-ed-about-a-manuscript) keeps chapters separate. |
| `$help ut で前の回答を開いて会話を続けるには？` | [History and resume](USAGE.md#asking-ed-about-a-manuscript) in the terminal editor. |
| `$help 別の端末のプロジェクトで Ed を使うとき、API キーはどちらに設定する？` | [Where Ed runs](USAGE.md#asking-ed-about-a-manuscript) and which device supplies skills. |
| `$help 別の端末のプロジェクトで、名前のない下書きについて Ed に質問するには？` | [When to save the draft first](USAGE.md#asking-ed-about-a-manuscript). |
| `$help リモートの Ed は notes.txt も読める？ 編集も提案できる？` | [Which files Ed can read and which it can propose edits to](USAGE.md#asking-ed-about-a-manuscript). |
| `$help Ed の回答中に接続が切れた。もう一度送るべき？` | [How to check for a completed answer](USAGE.md#asking-ed-about-a-manuscript) before resending. |
| `$help Scratch の同期日時はどこで確認できる？` | [Network status](USAGE.md#personal-editor-network) and what **Last checked** means. |
| `$help オフラインで Space N で作った下書きは、再接続すると別の端末から読める？` | [Who can see an unnamed project draft](USAGE.md#project-drafts-and-independent-scratch). |
| `$help 同じ Scratch を2台で別々に編集したら、どちらが残る？` | [How Scratch preserves both versions](USAGE.md#project-drafts-and-independent-scratch). |
| `$help :w @/chapter.md で保存すると、ほかの端末の Scratch はどうなる？` | [What happens after the save is confirmed](USAGE.md#project-drafts-and-independent-scratch). |
| `$help リモートで :wq の直後に追記したら、タブが閉じなかったのはなぜ？` | [When a remote tab closes](USAGE.md#personal-editor-network). |
| `$help リモートプロジェクトで F12 を押すと、どちらの端末でコマンドが動く？` | [Where the shell runs](USAGE.md#desktop-panels-and-input-origins). |
| `$help 保存中に接続が切れた。書き直す前に元のファイルと比較するには？` | [Recovery](USAGE.md#personal-editor-network) with `:compare-owner` after reconnecting. |
| `$help Project 内の Scratch と普通の Scratch で Ed の会話はどう違う？` | [Workspaces](USAGE.md#workspaces) explains which drafts share a conversation. |
| `$help macOS で Ed の提案を採用するには？` | [Review shortcuts](USAGE.md#review-and-lint) and which proposal the shortcut acts on. |
| `Helix と同じように Space r でシンボル名を変更できる？` | The [Space mode table](KEYMAP.md#space-mode) distinguishes the Helix action from what untitled does on that key. |

If Ed answers from memory, retry with `$help`. Include the OS, desktop or terminal, and where the cursor is if a shortcut behaves differently than expected. For example, the terminal panel inside the desktop app and the standalone `ut` editor handle keys differently.

## Checking the answer

In the local desktop sidebar, look for **Skill: $help · Auto** or **Manual** in the conversation. Click a citation to preview the highlighted line beside the answer. Line numbers start at 1 and count blank lines, not screen wraps. The read-only preview leaves your tab, conversation and unsent draft in place. It works even in the Scratch workspace without Explorer. Scroll to read the surrounding text, click another citation to switch passages, or press <kbd>Esc</kbd> or click **×** to close the preview.

Each **Read** entry identifies a reference Ed requested. Click it to jump to the first line cited for that file, or to open the file from the start if there is no citation. Only references read for that request can be opened from the answer. Older chats open the current version of the reference, so the text at a line number may have changed.

Ed reads this guide, the [feature overview](../README.md#features), [usage guide](USAGE.md) and [Helix compatibility tables](KEYMAP.md) from the build running Ed. On a remote project these may differ from your local build and the latest online documentation. The model receives the skill description for automatic selection, then the instructions and reference names on activation. It receives a whole reference when it asks for that file. The answer still requires an OpenAI request and can be wrong.

## Editing the help skill

Use the local desktop sidebar on the device running Ed. When untitled creates the Ed folder, it installs `skills/help/SKILL.md`. If `$help` is missing or customized, `/ed restore-defaults` previews changes to this file and the other [Ed defaults](USAGE.md#writing-guidance-and-skills). To restore only `$help`, save the [default definition](../crates/untitled-assistant/src/defaults/help/SKILL.md) at that path under `/ed open-directory` and run `/ed reload`.

Choose `$help` in `/ed skills` to edit its instructions. Save and run `/ed reload` to try your changes. Ed reads only the saved definition. Moving `skills/help` out of the Ed folder and reloading removes the skill. Updating untitled leaves your edits in place and does not recreate a removed skill.

Only the four manuals travel with the running app. The paths `references/README.md`, `references/USAGE.md`, `references/KEYMAP.md` and `references/ED-HELP.md` in `$help` point to those manuals. You do not need to copy them. Use different names for [your own references](USAGE.md#writing-guidance-and-skills) to avoid a load error.
