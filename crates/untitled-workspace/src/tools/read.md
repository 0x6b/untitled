Read the current manuscript, including unsaved edits. Returns `text` and the `base` required to update this version safely. Includes `history` unless `text_only` is true. Supply cached branch tip UUIDs in `heads` to omit their revisions and ancestors.

With `preview: true`, returns only `text` from the first 8 KiB of a saved Markdown file, without opening a tab or reading revision history.
