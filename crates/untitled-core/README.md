# untitled-core

The shared Rust library handles editing, layout, syntax highlighting, Markdown formatting, and session recovery for both frontends. It has no executable or GPUI dependency.

Build and test from the workspace root with stable Rust:

```sh
cargo build --locked -p untitled-core
cargo test --locked -p untitled-core
```

## Session storage

On Linux, session data lives under `$XDG_STATE_HOME/untitled` (default `~/.local/state/untitled`) and per-file history under `$XDG_CACHE_HOME/untitled` (default `~/.cache/untitled`). On Windows, both are under `%LOCALAPPDATA%\untitled`. These files contain plaintext document content, including inserted and deleted text. Deleting the session also deletes unnamed drafts.

Undo and redo share a 16 MiB budget per buffer. The oldest steps are discarded first; a single edit larger than the budget is kept on its own. Older v2 snapshot histories are converted to deltas on load. Back up the session before downgrading to a binary that cannot read delta histories.
