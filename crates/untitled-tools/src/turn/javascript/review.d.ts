/** Set run_javascript.targets outside the script: null for analysis, [] for current
 * (within selections if present), or relative globs such as ["chapters/*.md"] for
 * explicitly requested Project edits via project.files() or project.file().
 * Collect all current-tab proposals in one call per turn.
 */
declare const review: {
  /** Link dependent proposals in one file for a single Review decision.
   * @example With targets [] and no selection, rename a footnote and its reference together.
   * const group = review.group('脚注の参照と定義をそろえる');
   * for (const hit of current.findAll('[^old]')) hit.propose('[^new]', {group});
   */
  group(reason: string): ReviewGroup;
};
interface ReviewGroup {
  readonly id: number;
  readonly reason: string;
}

interface TextRange {
  /** Queue a replacement for Review. No writes: all reads and positions still use the original.
   * Unchanged text is ignored. Use disjoint ranges on grapheme boundaries. An error discards
   * the batch. At most 100 edits across files, including splits from diffing large replacements.
   * @example With targets [], normalize a spelling within the selections or the whole tab.
   * const scopes = current.selections.length ? current.selections : [current];
   * for (const scope of scopes) {
   *   for (const hit of scope.findAll('ひとり')) hit.propose('一人', {reason: '表記統一'});
   * }
   */
  propose(text: string, options: {reason: string} | {group: ReviewGroup}): void;
}
