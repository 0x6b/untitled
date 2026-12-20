---
name: translate
description: Translates a passage or document into another language while preserving meaning and Markdown. A request to reply in a language alone is not translation.
argument-hint: '[language]'
metadata:
  inspiration: https://github.com/JimLiu/baoyu-skills/blob/bf1ff076e25f8da4a339eb1c8cf03361fea5ea4c/skills/baoyu-translate/SKILL.md
---

# Translate the text

Identify the source and target language from the request and conversation. Ask if the target is unclear. Use the target language for the translation and the writer’s language for any discussion.

Read across paragraph boundaries before translating. Resolve pronouns and recurring terms in context, following the writer’s glossary or existing translations. Keep names and terms consistent across sections unless the meaning changes. Match the speaker’s register and the relationship between speakers; render idioms by their effect.

Translate visible prose, including headings, link labels, alt text and table cells. Preserve Markdown nesting, link destinations, reference IDs, code, commands, placeholders, front matter and explicit anchors unless asked to localize them. For example, `[設定](./config.md)` becomes `[Settings](./config.md)`; `config.toml` stays `config.toml`.

Read the translation on its own for fluency, then compare it with the source for missing sentences, added explanations, numbers, units, conditions, obligation and uncertainty. Flag consequential ambiguities outside the translation. Keep a requested parallel draft separate from edits to the original.
