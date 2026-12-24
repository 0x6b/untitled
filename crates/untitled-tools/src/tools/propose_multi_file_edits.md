Propose edits to explicitly requested Project files beyond the active tab. For the active tab alone use `propose_edits`. Use `read_project_file` for each `file_id`. Use null `selection_id` and match `original` exactly once in the inclusive line range of that file's original snapshot. For insertions, keep `original` as the anchor and supply only the addition. For deletion, replace with an empty string.

List each file once per batch. Avoid overlapping earlier proposals. An error rejects the whole batch.
