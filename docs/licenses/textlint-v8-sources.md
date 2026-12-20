# textlint-v8 sources and distribution notices

For each target, ship `licenses/THIRD_PARTY_NOTICES.txt` from the same Cargo
build as the executable. Do not reuse another target's notice. It includes the licenses for
the bundled npm modules and Kuromojin's analyzer and dictionary, including the
NAIST copyright and disclaimer and ICOT's full `NO WARRANTY` terms. Ship the
textlint-v8 `LICENSE` separately. The application does not need a CLI flag.

## Shared source inputs

For a downstream source bundle, preserve the exact app tree and patches,
its `Cargo.lock` and build/packaging scripts, the exact registry `.crate`
files (or equivalent verifiable contents), and the Git dependencies at the
commits in `Cargo.lock`. The [textlint-v8 0.6.0 crate](https://static.crates.io/crates/textlint-v8/textlint-v8-0.6.0.crate)
contains the npm lock, configuration and build scripts. Fetch the npm tarballs
from `resolved` in `textlint-v8.lock` and check their `integrity` values.

For the dictionary, retain the [Kuromojin 3.1.0 source and conversion scripts](https://github.com/textlint/kuromojin/tree/4b62c4a9c9a31b2c4ef01fc4e5731826d59b485c),
[kuromoji.js 0.1.2 source](https://github.com/takuyaa/kuromoji.js/tree/d0357c1427acb912815fc8ab59f284dd08bad0fa)
and the [mecab-ipadic 2.7.0-20070801 data sources with notices](https://deb.debian.org/debian/pool/main/m/mecab-ipadic/mecab-ipadic_2.7.0-20070801+main.orig.tar.gz).
Untitled's separate Shizuku dictionary uses the source revision and packing
script listed in `licenses/NOTICE-Shizuku`.

## Windows ARM64 only (`aarch64-pc-windows-msvc`)

The Windows workflow passes the final build's Cargo JSON messages to
`scripts/package-windows.ps1`. The script selects the `out_dir` of crates.io
`textlint-v8` 0.6.0 and packages the generated notice with Untitled's other
dependency notices. See the [upstream distribution guide](https://github.com/0x6b/textlint-v8/blob/v0.6.0/docs/distribution.md) for how the generated notice is assembled.

### Native archive and source

The notice applies to the default release asset with the checksum below. Set
`RUSTY_V8_ARCHIVE_SHA256` to this value in release CI and use a clean build
directory. If using another archive, V8 version, or `V8_FROM_SOURCE`, audit the
resulting binary separately. The generated V8 notice covers the pinned archive, not
the final executable.

- `rusty_v8_release_aarch64-pc-windows-msvc.lib.gz`:
  `638bf3e29e8d223cebb1cbb4825aa9538e627cb11bc375c5bfb551978ba4be08`.
- `src_binding_release_aarch64-pc-windows-msvc.rs`:
  `eac11a5c2875306002432e66fb82b99259dbe001346f0c537032bb4b4dc297f2`.

The [tagged Windows ARM64 publish job](https://github.com/denoland/rusty_v8/actions/runs/46644431193/job/143324539989)
checked out [`rusty_v8@548adfd54db42c670e0f3fd42211c3af109c0a73`](https://github.com/denoland/rusty_v8/tree/548adfd54db42c670e0f3fd42211c3af109c0a73),
built with `V8_FROM_SOURCE=true` and `cargo build --all-targets --locked
--target aarch64-pc-windows-msvc --release`, and uploaded both files. The
uncompressed COFF archive has 1,867 members. These prefixes identify the
following linked inputs to the archive:

| Input | Archive evidence | Source at the release's gitlink |
| --- | --- | --- |
| V8 (including generated snapshot and torque definitions) and Deno bindings | `obj/v8/`, `obj/rusty_v8/`, `obj/src/deno_inspector/` | [V8 `297f7771`](https://github.com/denoland/v8/tree/297f7771e10071f09a77a53b3d1955957e4ceca5), plus the tagged rusty_v8 tree |
| Abseil | 138 `obj/third_party/abseil-cpp/` members | [`9a0a43cb`](https://chromium.googlesource.com/chromium/src/third_party/abseil-cpp/+/9a0a43cbad88a77703bd73093011a62bbe0a6740) |
| Highway | 7 `obj/third_party/highway/` members | [`2607d3b5`](https://chromium.googlesource.com/external/github.com/google/highway/+/2607d3b5b0113992fe84d3848859eae13b3b52c1) |
| ICU 78 and ICU data | 457 `obj/third_party/icu/` members, including `icudtl_dat.obj` | [`2a51536d`](https://chromium.googlesource.com/chromium/deps/icu/+/2a51536dfb3b448bdf3dae70c782ea2879c90904), including the Chromium ICU data and its build inputs |
| simdutf | `obj/third_party/simdutf/simdutf/simdutf.obj` | [`f7356eed`](https://chromium.googlesource.com/chromium/src/third_party/simdutf/+/f7356eed293f8208c40b3c1b344a50bd70971983) |
| LLVM libc++ | 51 `obj/buildtools/third_party/libc++/` members | [`9ba7713d`](https://chromium.googlesource.com/external/github.com/llvm/llvm-project/libcxx/+/9ba7713d3a0f1e179904c984bb626748b15e57d6), plus Chromium `buildtools` at `2f41b66d4857c8efbfcb2a350f159944f71dbf7e` |
| Inspector Protocol and Chromium Rust allocator shim | `obj/v8/third_party/inspector_protocol/`, `obj/build/rust/allocator/` | V8 tree above; [Chromium build `900eab7e`](https://github.com/denoland/chromium_build/tree/900eab7eb96fec2b619e5c62c41d6197457519c7) |

Archive listings do not expose all inlined or generated inputs. The supplement
therefore also carries the upstream terms for FP16, Dragonbox, fast_float,
LLVM libc headers, fdlibm, Strongtalk, rapidhash, HalfSipHash, the UTF-8 decoder,
V8's vendored builtins/codegen and the Wasm C/C++ API. Rust crates used by
V8's Temporal integration are tracked separately in the Cargo runtime graph;
do not infer their absence from the COFF member names.

For V8, preserve both the [published `v8 158.0.0` crate](https://static.crates.io/crates/v8/v8-158.0.0.crate) and the tagged
rusty_v8 source with its pinned recursive submodules, preserving Chromium
patches and build files. A GitHub tag source ZIP alone omits submodules; the
crate alone omits license files and marks its checkout `dirty: true`. The
publish workflow adds generated bindings before running `cargo publish
--allow-dirty`. Keep the matching generated binding, `.gn`, `BUILD.gn`,
`build.rs`, `Cargo.lock`, Rust toolchain file, the tagged Windows build recipe,
the pinned `tools/win` archive it fetches, and the versions of GN, Ninja,
Clang, the Windows SDK and MSVC used to build. Include any local changes and
scripts needed to regenerate the snapshot, code, and ICU data. This is an
inventory for a downstream source package, not a finding that every listed
permissive license individually requires source distribution.

### Open checks before releasing the app

- This audit did not relink or reproduce the Windows executable or compare its
  link map with the archive. Check actual MSVC runtime/SDK redistributables in
  the finished ZIP and audit other app dependencies separately.
- The upstream recipe and pins are visible, but no byte-for-byte rebuild was
  performed. Retain the actual GN args and toolchain inputs if rebuilding V8.
- See `licenses/THIRD_PARTY_NOTICES.txt` for the Node.js, Chrome DevTools Protocol and `prh`
  notices. The exact Chrome DevTools Protocol commit used upstream is not known.
