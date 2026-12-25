---
name: translate
description: Translates a passage or document into another language while preserving meaning and Markdown. A request to reply in a language alone is not translation.
argument-hint: '[language]'
metadata:
  inspiration: https://github.com/JimLiu/baoyu-skills/blob/bf1ff076e25f8da4a339eb1c8cf03361fea5ea4c/skills/baoyu-translate/SKILL.md
---

# Translate the text

Use the target language the writer specifies. If none is specified, translate Japanese into English and English into Japanese. Ask for a target language only if none is specified and the source is neither predominantly Japanese nor predominantly English. Use the writer’s language for any discussion.

For text in the current tab, use `propose_edits` with `insert_after` to keep the source intact and propose the translation immediately after it. Anchor `original` to the exact passage and put only the necessary line breaks and translation in `replacement`. If the writer explicitly requests another output, such as replacing the source, replying in chat only or creating a separate draft, follow that request instead.

Read across paragraph boundaries before translating. Resolve pronouns and recurring terms in context, following the writer’s glossary or existing translations. Keep names and terms consistent across sections unless the meaning changes. Match the speaker’s register and the relationship between speakers; render idioms by their effect.

Translate visible prose, including headings, link labels, alt text and table cells. Preserve Markdown nesting, link destinations, reference IDs, code, commands, placeholders, front matter and explicit anchors unless asked to localize them. For example, `[設定](./config.md)` becomes `[Settings](./config.md)`; `config.toml` stays `config.toml`.

Read the translation on its own for fluency, then compare it with the source for missing sentences, added explanations, numbers, units, conditions, obligation and uncertainty. Flag consequential ambiguities outside the translation.
