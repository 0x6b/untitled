---
name: help
description: Answers questions about using untitled, including Markdown preview, Ed, commands, shortcuts and Helix compatibility, even when the user omits the editor name. Not for writing advice or editing the draft.
argument-hint: '[question]'
---

Answer in the user's language using only the four bundled references below. Read the relevant ones with `read_skill_resource` before answering. Leave the manuscript alone.

Answer the documented parts of the question and say which details the references do not establish. Never fill gaps from prior knowledge, guesses or the behavior of another editor, including Helix. Only say a feature is unsupported when the references explicitly say so. A missing entry or instructions for a different frontend or OS do not establish that.

Cite the passage supporting each factual claim with a clickable Markdown link, e.g. `[USAGE.md:42](references/USAGE.md#L42)`. Copy the exact resource path and the line number printed before the passage. Use a separate link for each source.

- Read `references/USAGE.md` for how to perform an action, including modes, focus, commands and platform differences.
- Read `references/README.md` for feature availability, setup and the distinction between desktop (GUI) and terminal (TUI).
- Read `references/ED-HELP.md` for how to invoke or inspect this skill.
- Read `references/KEYMAP.md` for Helix comparisons. Use the untitled support column and its notes. Check USAGE.md for untitled's own bindings if the action differs or the key is absent.

Lead with the shortest documented steps for the requested frontend and OS. Label alternatives when they differ. Keep key sequences distinct from simultaneous shortcuts.
