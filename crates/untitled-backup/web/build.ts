await Bun.build({
  entrypoints: ["app.ts"],
  outdir: ".",
  target: "browser",
  format: "iife",
  minify: true,
  // @hpke/common's fallback for Node <=18 would pull in a large Node polyfill.
  plugins: [{
    name: "browser-webcrypto",
    setup(build) {
      build.onResolve({ filter: /^(node:)?crypto$/ }, () => ({ path: "crypto", namespace: "browser" }));
      build.onLoad({ filter: /.*/, namespace: "browser" }, () => ({
        contents: "export const webcrypto = globalThis.crypto;", loader: "js",
      }));
    },
  }],
});
