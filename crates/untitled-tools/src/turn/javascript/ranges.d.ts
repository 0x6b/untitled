/** The active tab. For Markdown traversal see markdown; for propose() see review. */
declare const current: EdDocument;

/** Documents, selections, blocks, spans and matches all refer to the original snapshot. */
interface TextRange {
  /** Exact source, including any Markdown delimiters. Proposals never change it. */
  readonly text: string;
  /** Absolute zero-based UTF-16 offsets in the document, [start, end). */
  readonly start: number;
  readonly end: number;
  /** One-based document lines, both inclusive. */
  readonly startLine: number;
  readonly endLine: number;
  /** Relative UTF-16 offsets: 0 <= start <= end <= text.length. Defaults to the remaining text. */
  slice(start: number, end?: number): TextRange;
  /** All non-overlapping full matches in source order. Strings are literal; regexes search globally.
   * @example Report lines and digits for figure references, even after emoji.
   * return current.findAll(/図[0-9]+/g).map(hit => [hit.startLine, hit.slice(1).text]);
   */
  findAll(pattern: string | RegExp): TextRange[];
}

interface EdDocument extends TextRange {
  /** Project-relative path, or null if unavailable. */
  readonly path: string | null;
  /** Empty without a selection. Reading current.text still returns the entire tab. */
  readonly selections: readonly TextRange[];
  /** One-based, excluding the line ending. */
  line(n: number): TextRange;
  /** Inclusive one-based lines, excluding only the final line ending. */
  lines(first: number, last: number): TextRange;
}
