# Ed tools

## read_document

Read the current tab as of send time, including unsaved text, by inclusive line range. Returns `{output}`. Up to 200 lines or 32 KiB. If more text is needed, use a non-null `next_line` as `start_line`.

## read_selection

Read only the primary selection, up to 200 lines or 32 KiB. Returns `{output}` with absolute document lines. Pages can split a long line. Use `next_cursor` if more text is needed; null ends the selection.

## get_outline

List Markdown headings in the current tab. Returns `{output}`.

## find

Find literal text in the current tab. Returns `{output}`. Use `next_line` as `start_line` to continue. `context` is the number of surrounding lines.

## propose_edits

Send one non-overlapping batch to Review in the {scope}. Each `original` must match exactly once within its inclusive line range. Use null bounds if unique. For `insert_before` or `insert_after`, keep `original` as the anchor and put only the addition, including needed newlines, in `replacement`. Use empty `original` only in an empty document. Use `replace` for rewrites or deletion (empty `replacement`). Returns `{proposed:count}` for pending suggestions, never applied edits. An error rejects the entire batch.

## create_scratch

Create a separate draft in a background tab. Returns `{created:title}`.
