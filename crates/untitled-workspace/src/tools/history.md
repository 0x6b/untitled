Merge revision branches into the owner's journal without changing the current text or writing the manuscript file. Returns the acknowledged branch tip UUIDs. Use `read` to retrieve history and `save` to publish the text.

For an unnamed project draft only, include `draft_text` matching the revision graph to checkpoint its text in the project database. Use `draft:<UUID>.md` and an empty base for a new draft. Subsequent updates use the returned `base` and `heads`. This never creates a file.
