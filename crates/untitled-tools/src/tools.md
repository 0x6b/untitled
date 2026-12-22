# Ed tools

## read_javascript_api

Look up unfamiliar methods as TypeScript declarations with runnable JavaScript examples. Request all needed topics together: ranges (search and positions), markdown (element types and traversal), project (files), review (proposals). Works alongside any skill.

## run_javascript

Compute exact counts, check patterns or transform repeated passages locally across Markdown elements or files. Supply a synchronous JavaScript function body using `current`, `project` and `return`. Look up methods with `read_javascript_api`. Return compact findings, not entire drafts. Only propose changes the writer requested. Returns result, read sources and pending Review counts; never writes files. An error discards this call's proposals.

## read_vcs_diff

Only on an explicit version control diff or commit request, read the whole current file's changes against its version control baseline, including deleted text. Returns `{diff}` without a separate sharing prompt. The editor asks the writer to save unsaved changes first. Use `diff_revisions` for editor history.

## propose_commit

After `read_vcs_diff` in this turn, suggest a one-line subject in the writer's language for a requested commit. Returns `pending` for local review. Only the writer can commit. Never ask for identity details in chat.

## read_document

Read an open tab as of send time, including unsaved text, by inclusive line range. Returns `{output}`. Up to 200 lines or 32 KiB. If more text is needed, use a non-null `next_line` as `start_line`.

## read_uri

Read a source by its `uri` from search or a link the writer supplies. Open tabs, revisions and accessible Project files return a `read_document` page for the linked lines. A past chat returns a `read_conversation` page with up to six initial messages or just the linked message. Use the corresponding reader for more context.

## search

Only when the writer explicitly asks to display search results in the editor, use `source: "panel"` with the literal query and a null cursor. This opens the local Search panel, counts as one action and returns no matches to you. For research or an answer in chat, use the read-only sources below.

Find a case-sensitive literal when its location is uncertain. `all` searches accessible open tabs (including Project scratch drafts), Project files if available (first match per file), revision history and other chats for this document or Project. Excludes GhostText documents. Each source returns `{results,next_cursor}` or `{error}`. Continue each unfinished source separately with its name and `next_cursor` as `cursor`, even on empty Project pages. Tab hits include `document_id` (null for current), title, kind, line and excerpt. Use `find` for current-tab context, `search_history` for filters and `search_conversations` for lineage or Review.

Use `read_uri` to check a hit. Cite retrieved sources inline as Markdown links with a descriptive label and the exact returned `uri`. If no URI is available, name the source without inventing a link.

## search_project

List Project text files with null `query`, or find the first line per file containing a case-sensitive literal. Returns `{output}`. Follow `next_cursor` even on empty pages: each page scans 20 files. Skips hidden, ignored, linked, binary and over-2-MiB files.

## read_project_file

Read an inclusive line range without opening a tab. Use the exact relative `path` from `search_project`. Returns `{output}` including a `file_id` valid for this turn. Open files reflect send time; others reflect the first read this turn.

## propose_file_operations

Propose one Project file operation at a new path. Use `create` for new text, `move` to move or rename a file without editing it, or `save_scratch` to save the entire current Project scratch tab as it was at send time. Returns `pending` for local confirmation. No file has changed yet.

## propose_multi_file_edits

Propose up to 100 edits per call for explicitly requested Project files beyond the active tab. For local edits use `propose_edits`. Use `read_project_file` for each `file_id`. Use null `selection_id` and match `original` exactly once in the inclusive line range of that file's original snapshot. For insertions, keep `original` as the anchor and supply only the addition. For deletion, replace with an empty string. Group edits into one change set only if they must be accepted together.

Returns `{proposed:count}` for pending change sets in this batch. An error rejects the whole batch. Continue with more batches as needed, without overlapping earlier proposals.

## read_selection

Read all selected passages in document order, excluding gaps. Returns `{output}` with absolute document lines. Follow `next_cursor` until null to read all passages. Pages split at 200 lines or 32 KiB; a passage keeps its `selection_id` across pages.

## get_outline

List Markdown headings in the current tab. Returns `{output}`.

## find

Find literal text in the current tab. Returns `{output}`. Use `next_line` as `start_line` to continue. `context` is the number of surrounding lines.

## propose_edits

Send one batch of up to 100 non-overlapping edits to Review in the {scope}. The writer accepts or declines each change set as a unit. Use a separate change set for each independent line edit, even when the reason repeats. Group edits only when accepting one without the others would break the text, such as merging two paragraphs.

Each `original` must match exactly once within its inclusive line range. Use null bounds if unique. For `insert_before` or `insert_after`, keep `original` as the anchor and put only the addition, including needed newlines, in `replacement`. Use empty `original` only in an empty document. Use `replace` for rewrites or deletion (empty `replacement`). Returns `{proposed:count}` for pending change sets, never applied edits. An error rejects the entire batch.

## create_scratch

Create a separate draft in a background tab. Returns `{created:title}`.

## search_conversations

Find a literal, case-sensitive phrase in sent messages. `lineage` also searches original and replacement text in Review, starting with this conversation (generation 0), then ancestors as of each handoff, excluding briefs. Review matches give the item and decision instead of an excerpt. `current_document` and `all` search message bodies in other chats for this document or shared Project by last update. Use null `kinds` for lineage and Projects. Returns up to 10 matches: `{output}`. Position is zero-based. A null `next_cursor` ends the search.

## read_conversation

Read a message with `context` neighbors on each side (`review_item`: null). Use `lineage: true` for this conversation and its ancestors as of each handoff. To check earlier Review wording, pass `lineage: true`, the conversation ID, position, and one-based `review_item` with context 0. This returns that item's original and replacement edits as JSON text and its decision. Returns `{output}`, up to 8192 characters per message. Continue with the same identifiers and `next_cursor` as `cursor` until null. Continuations omit neighbors.

## list_research

Find saved agent reports without starting a new search. Lists up to 20 delivered reports from this conversation (generation 0) and its handoff ancestors as of each handoff: `{output}`. Tasks show the first 400 characters; `start` is Unix milliseconds. Pass `research_id` to `read_research` for the report and sources.

## read_research

Read a saved report using `research_id` from `list_research`. Returns `{output}` with up to 8192 report characters and the original sources, without fetching them again. Continue with the same ID and `next_cursor` as `cursor` until null.

## list_documents

List accessible documents with editor history or open tabs. Returns `{output}`. Saved revision number `current` and Unix milliseconds `updated_at` are null before the first checkpoint. Use `read_document` when `closed` is false.

## search_history

Search literal text across saved revisions and branches. A document UUID narrows the selected `kinds`. Returns distinct matching lines as `{output}`. Timestamps are Unix milliseconds.

## list_revisions

List revisions newest first, including branches. Returns `{output}`, timestamps in Unix milliseconds.

## read_revision

Read a saved version by inclusive line range. Returns `{output}` as in `read_document`.

## diff_revisions

Compare two saved versions. Returns `{output}` with a unified line diff.

## restore_revision

Copy a saved version into a new scratch tab without changing the source. Returns `{created:title}`.

## open_document

Open or reuse a background tab. Returns `{opened:title}`. For missing files and GhostText, create a scratch copy from the last checkpoint without recreating the file or connecting to the browser; returns `{created:title}`. The current turn still reads its original snapshots.

## spawn_agent

Spawn a read-only agent for a separate research task. The writer sees the task, so state the question and evidence needed without repeating the agent's permissions. Returns `{agent_id,nickname}` immediately. Use direct tools for simple lookups. Start independent investigations before waiting. Up to two agents can be open this turn. Verify sources before relying on a report.

## wait_agent

Wait for agents to reach a final status. Returns `{status,timed_out}` with statuses keyed by agent id. Completed statuses include the final message. A timeout returns empty status without stopping the agents. Reports are delivered only here.

## close_agent

Close an agent and return its `previous_status` without its report. Completed agents remain open and count toward the concurrency limit until closed.
