# Local FileKey UI

The Rust server embeds `index.html`, `style.css` and the checked-in `app.js`.
No JavaScript tooling, network downloads, storage APIs or service worker are
needed at runtime. Open only the `localhost` link from your own untitled
process. The passkey's relying party is **localhost**, not a specific port.
The official provider uses a discoverable credential: after enrollment, select
the newly created untitled passkey for verification. The recovery words and
backup correspond to the selected credential.

## Rebuild

Run here with Bun 1.4.4. The frozen lockfile pins all six packages. Add
`--offline` to the install command if the packages are already cached.

```sh
bun install --frozen-lockfile --ignore-scripts
bun test transfer.test.ts
bun run build
git diff --exit-code -- app.js
```

`build.ts` bundles `app.ts` and `transfer.ts` for the browser, using native
Web Crypto instead of bundling a Node polyfill for an unused fallback.
The test runs the actual FileKey stream and recovery functions with an
in-memory substitute for the local HTTP endpoints. It also checks that a
corrupted final chunk prevents `/finish` after a partial upload. The server
must keep restore data in memory and wait for `/apply` before writing it.
The UI clears its key buffers and recovery fields, but JavaScript cannot
guarantee erasure of strings or copies made by the browser.

## Source and licenses

This web UI and bundle are distributed under GPL-3.0-or-later, without
warranty. See `licenses/GPL-3.0.txt`. Include this directory's source,
build instructions and licenses when distributing the bundle.

`filekey/src/` and `filekey/web/webauthn.ts` are unmodified copies from
[`reference/` in FileKey](https://github.com/RockwellShah/filekey/tree/0ef38e8231894112e92d93c3a30470093ae77546/reference)
(`filekey-ref` 1.13.1, GPL-3.0-or-later). The untitled integration replaces
the upstream web app, not its WebAuthn or cryptography implementations.

The bundled MIT libraries are `@hpke/common`, `@hpke/core`, `@noble/curves`,
`@noble/hashes`, `@scure/base` and `@scure/bip39`. Their notices are in
`licenses/<package-name>.txt`, without the scope.
