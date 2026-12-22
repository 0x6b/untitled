/** Null outside a Project. Per run: 16 MiB of reads, 32 KiB of output, 30 seconds. */
declare const project: Project | null;

interface Project {
  /** Eligible documents matching a relative glob. Defaults to "**" (all depths).
   * Paths are relative; reading content uses the snapshot, including unsaved tab edits.
   * @example Find root chapters that mix two spellings. For recursive search use '**' + '/*.md'.
   * if (!project) return null;
   * return project.files('*.md').map(d => ({path: d.path,
   *   kana: d.findAll('ひとり').length, kanji: d.findAll('一人').length
   * })).filter(row => row.kana && row.kanji);
   */
  files(glob?: string): EdDocument[];
  /** Read one eligible relative path, e.g. project.file('notes.txt'). Throws if unavailable. */
  file(path: string): EdDocument;
}
