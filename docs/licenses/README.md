# Untitled licenses and notices

Keep the `licenses/` folder with the application. In the Windows ZIP, `SOURCE.txt` tells you how to get the source for that build.

| File in `licenses/` | What it covers |
| --- | --- |
| `LICENSE` | Untitled and the Shizuku conversion engine (GPL-3.0-or-later) |
| `FileKey/` | FileKey reference implementation (GPL-3.0-or-later) and its MIT dependencies. See `crates/untitled-backup/web/README.md` in the application source for the pinned revision and build instructions. |
| `LICENSE-MPL-2.0` | Helix code, syntax queries and the PaperColor Light theme (MPL 2.0) |
| `LICENSE-Warpnine`, `LICENSE-JetBrainsMono`, `LICENSE-Emoji` | Warpnine Sans, Warpnine Mono, JetBrains Mono and Noto Color Emoji (SIL Open Font License 1.1) |
| `LICENSE-gh-mdp`, `LICENSE-github-markdown-css`, `LICENSE-octicons` | Markdown preview code, styles and icons (MIT) |
| `NOTICE-Zed`, `LICENSE-Zed`, `LICENSE-Lucide`, `LICENSE-Phosphor` | Zed desktop icons and upstream Lucide, Feather and Phosphor notices (GPL-3.0-or-later, ISC, MIT) |
| `LICENSE-yomiyasu` | Ed's adaptation of nanaism's yomiyasu-pocket (MIT) |
| `NOTICE-Shizuku` | Japanese input sources, modifications and AzooKeyKanaKanjiConverter attribution (MIT) |
| `LICENSE-AzooKey`, `LICENSE-Mozc` | Japanese dictionary data (Apache 2.0) and romaji table (BSD 3-Clause) |
| `LICENSE-simdutf` | Rust bindings for simdutf (MIT) |
| `LICENSE-simdutf-cpp-MIT`, `LICENSE-simdutf-cpp-APACHE` | Native simdutf code (MIT or Apache 2.0) |
| `THIRD_PARTY_NOTICES.txt` | Notices from the executable's textlint-v8 0.6.0 build: V8, npm packages, Kuromojin analyzer and dictionary, including NAIST and ICOT's `NO WARRANTY` terms |
| [textlint-v8-sources.md](textlint-v8-sources.md) | Embedded linter sources and a Windows ARM64 audit of the V8 archive |

## Rust dependencies

The inventory depends on the build target and enabled features. In the packaged README, search this section for a package or file name, such as `textlint-v8` for its MIT license or `rune` for its notices and fonts. Each entry maps the original path in that package to the file here (`original -> packaged name`). Use this mapping for paths mentioned in upstream notices, which retain their original wording. The inventory includes build tools and marks packages without a top-level notice.
