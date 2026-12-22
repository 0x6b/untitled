interface EdDocument {
  /** Top-level blocks only. Enum values are strings: BlockType.Heading === "Heading".
   * @example List section headings with their source lines.
   * return current.blocks().filter(b => b.type === BlockType.Heading && b.level === 2)
   *   .map(b => [b.startLine, b.text.trim()]);
   */
  blocks(): readonly Block[];
}

interface Block extends TextRange {
  readonly type: BlockType;
  /** Only headings have a level (1–6). */
  readonly level?: number;
  /** Direct nested blocks, e.g. List → Item → Paragraph. */
  readonly children: readonly Block[];
  /** Direct inline spans. Tight list items can have spans without a paragraph. */
  spans(): readonly Span[];
}

interface Span extends TextRange {
  readonly type: SpanType;
  /** Direct inline children, e.g. Strong → Text.
   * @example Count 雨 in paragraphs and lists, including emphasis but skipping quotes, links and code.
   * function inline(s) {
   *   if (s.type === SpanType.Text) return s.findAll('雨').length;
   *   if (![SpanType.Strong, SpanType.Emphasis].includes(s.type)) return 0;
   *   return s.children.reduce((n, child) => n + inline(child), 0);
   * }
   * function prose(b) {
   *   if (![BlockType.Paragraph, BlockType.List, BlockType.Item].includes(b.type)) return 0;
   *   return b.spans().reduce((n, s) => n + inline(s), 0)
   *     + b.children.reduce((n, child) => n + prose(child), 0);
   * }
   * return current.blocks().reduce((n, b) => n + prose(b), 0);
   */
  readonly children: readonly Span[];
}
