# Ed Code Mode

Code Mode is available in the main chat of the local desktop sidebar. [Manuscript chat](USAGE.md#asking-ed-about-a-manuscript) (`:ask` in either editor and the remote project sidebar) and side conversations do not expose JavaScript tools.

Ed runs short JavaScript programs locally in QuickJS to inspect manuscripts and propose changes through [Review](USAGE.md#review-decisions-and-storage). Only the writer can apply a change. Code Mode supports Markdown structure and Project-wide proposals, including unopened files.

Keep the [existing tools](../crates/untitled-tools/src/tools/) for literal searches and individual rewrites. Use Code Mode when a task needs counting, cross-references, or a rule that combines several conditions. Ed can compute the result without sending every match back to the model. The writer does not need to switch modes or approve JavaScript.

## Code Mode works alongside a skill

Ed can [activate one skill per request](../crates/untitled-assistant/src/definitions.rs). Only that skill's resources are available through `read_skill_resource`. Make Code Mode available through two standard tools, whether or not a skill is active:

- `run_javascript({ code, targets })` runs a synchronous function body. A top-level `return` supplies a JSON-serializable result. Ed declares `targets` separately from the script: `null` for analysis, `[]` for the current tab or selections, and relative globs such as `["chapters/**/*.md"]` for requested Project edits. Rust enforces this declaration; interpreting the writer's request is Ed's responsibility.
- `read_javascript_api({ topics: ["markdown", "review"] })` returns types and short examples for the requested topics. The fixed, bundled topics are `ranges`, `markdown`, `project` and `review`. This call cannot read a manuscript, run code, change the active skill or grant access.

Keep only the purpose, the Review boundary and the reference lookup in the standing tool descriptions. For example, `$consistency 全章の人名の表記揺れを調べて` can use the skill's editorial guidance and count names across chapters. A request to report inconsistencies does not authorize proposals.

## Select Markdown elements by type

For example, the writer asks Ed to standardize サーバー in ordinary paragraphs across all chapters and report the affected lines. Leave headings, quotations, links, formatted spans and code alone.

```js
const hits = [];
for (const doc of project.files("chapters/**/*.md")) {
  for (const block of doc.blocks()) {
    if (block.type !== BlockType.Paragraph) continue;
    for (const span of block.spans()) {
      if (span.type !== SpanType.Text) continue;
      for (const hit of span.findAll("サーバー")) {
        hit.propose("サーバ", { reason: "本文の表記を統一" });
        hits.push({ path: doc.path, line: hit.startLine });
      }
    }
  }
}
return hits;
```

Define the enums in Rust. Generate both the reference and the read-only QuickJS objects from those definitions. The following TypeScript notation describes the API; scripts run as JavaScript.

```ts
enum BlockType {
  Heading, Paragraph, BlockQuote, List, Item, CodeBlock,
  Table, TableHead, TableRow, TableCell, ThematicBreak,
  FrontMatter, FootnoteDefinition, HtmlBlock, Other
}
enum SpanType {
  Text, Emphasis, Strong, Strikethrough, Code, Link, Image,
  SoftBreak, HardBreak, FootnoteReference, TaskListMarker,
  Html, Other
}
```

`blocks()` and `spans()` return direct children in source order. Descend into `block.children` for paragraphs inside a quotation or `span.children` for text inside emphasis or links. Tight list items can expose spans directly without a paragraph. Map unrecognized elements to `Other` rather than treating them as prose.

Use the [preview parser's options and front matter detection](../crates/untitled-markdown/src/preview.rs). Enable footnotes explicitly for Code Mode only. Test the difference in interpretation without changing preview rendering.

## A range identifies its source

Documents, selections, lines, Markdown elements and search hits are all `TextRange` objects. Rust binds each range to its document and original snapshot. `text` always returns the exact Markdown source, including markup, even after a proposal.

| Object | API |
|---|---|
| Globals | `current`, `project` (null outside a Project), `review.group(reason)` |
| Project | `files(glob?)`, `file(relativePath)`. Enumerate only eligible files and load text on demand. |
| Document | `path` (null for scratch drafts), `selections`, `line(n)`, `lines(from, to)`, `blocks()` |
| Block and Span | `type`, `children`. Blocks also have `spans()` and headings have `level`. |
| TextRange | `text`, `start`, `end`, `startLine`, `endLine`, `slice(start, end?)`, `findAll(stringOrRegExp)`, `propose(text, options)` |

`start` and `end` are zero-based UTF-16 offsets from the start of the document, with an exclusive end. `slice()` takes offsets relative to the range. Line numbers are one-based and inclusive. `line(n)` excludes the line ending. `findAll()` returns non-overlapping matches in source order.

Rust retains UTF-8 byte ranges and validates positions supplied by JavaScript. A proposal on the second occurrence of a word on one line needs no second search for the original. Reject edits that split a grapheme cluster, as [Review does today](../crates/untitled-tools/src/turn.rs).

## Project-wide proposals keep decisions within each document

Open tabs reflect unsaved text at send time. Unopened files reflect their first read in the turn. By default only the original active document can receive proposals. With selections, each edit must fit inside one selection. The host fixes the allowed targets before execution, expanding them only for an explicit request such as all chapters in a Project. Ask for clarification if the scope is ambiguous. Reading a glossary does not make it editable.

`hit.propose(text, { reason })` targets that match. For a paragraph or a whole document, Rust computes the diff inside the range and offers independent changes separately. Ignore unchanged text. To accept or decline a footnote reference and its definition together, pass the same `{ group }` from `review.group("脚注番号を更新")` to both proposals. A group cannot span files.

Rust collects edits by document and routes them to the current tab's Review or [Project Review](../crates/untitled-gui/src/review/project.rs). Keep the existing file-by-file navigation and stale-source checks. A changed chapter gets **Recheck** without invalidating the other chapters.

## Publish only a complete batch

Run each invocation in a fresh, restricted process. Expose no `std`, `os`, module loader, network, environment, shell or direct filesystem access. Rust brokers document access and rechecks permissions, ranges and overlaps before submitting proposals. Use [QuickJS memory, stack and interrupt controls](https://bellard.org/quickjs/quickjs.html) and enforce the deadline from the host.

| Limit | Initial policy |
|---|---|
| Elapsed time | 30 seconds per invocation, including reads, parsing and diffing. The writer can cancel earlier. |
| Project files | Keep the [existing filters](../crates/untitled-tools/src/project.rs): up to 2 MiB per file, excluding hidden, ignored, symlinked and binary files. |
| Review | Keep the limit of 100 edits across all files per invocation, counted after diffing and before grouping. |
| Provisional budgets to measure | 64 MiB JS heap, 16 MiB total reads, 32 KiB returned to the model. |

On an exception, cancellation, limit violation, invalid range or overlap, discard the entire invocation's proposals and report why. Do not silently submit the first 100 edits. Earlier batches already in Review remain intact. On success return the script result, documents read and counts of affected files, edits and change sets. Do not automatically return the original or rewritten manuscript to the model.

## Acceptance checks

- Read the API reference with and without `$consistency`. Verify that the active skill and permissions stay unchanged.
- Change only the second identical match on a line following an emoji. Reject a range that splits a grapheme.
- Run the example against nested Markdown and verify that only direct paragraph text changes. Review a footnote reference and definition together.
- Propose edits to an unsaved chapter and an unopened chapter together. Change one source and verify that only that file needs **Recheck**.
- Attempt an out-of-selection edit, a reference-only edit, overlapping edits, a 101st edit, cancellation and an infinite loop separately. Each must leave no new proposals.
