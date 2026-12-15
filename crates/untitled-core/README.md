# untitled-core

The shared Rust library handles editing, layout, syntax highlighting, Markdown formatting, and session recovery for both frontends. It has no executable or GPUI dependency.

Both frontends depend directly on `untitled-core` and `untitled-host`. Neither library depends on the other. The core decides which links to open externally and how to handle disk conflicts. The host launches external targets, watches directories, writes diagnostics, copies rich text and fetches weather. The frontends run checkpoint tasks on their own executors.

Use `Editor::from_text` for an in-memory document, `buffer.text()` for a borrowed view and `buffer.snapshot()` for background work. `Buffer` stays in the editor module because each edit also updates Markdown syntax, selection history and the session journal.

Build and test from the workspace root with stable Rust:

```sh
cargo build --locked -p untitled-core
cargo test --locked -p untitled-core
```

## Session storage

On Linux, session data lives under `$XDG_STATE_HOME/untitled` (default `~/.local/state/untitled`) and per-file history under `$XDG_CACHE_HOME/untitled` (default `~/.cache/untitled`). On Windows, both are under `%LOCALAPPDATA%\untitled`. These files contain plaintext document content, including inserted and deleted text. Deleting the session also deletes unnamed drafts.

Undo and redo share a 16 MiB budget per buffer. The oldest steps are discarded first; a single edit larger than the budget is kept on its own. Older v2 snapshot histories are converted to deltas on load. Back up the session before downgrading to a binary that cannot read delta histories.
