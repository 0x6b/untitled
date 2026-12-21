import {
  decryptStream, deriveIdentity, NamespaceSet, selfEncryptStream, SUITE_SELF,
} from "./filekey/src/index";

export const namespaces = new NamespaceSet(["localhost"]);
const [namespace] = namespaces.namespaces;

export interface Info {
  mode: "backup" | "restore";
  name: string;
  size: number;
  app: string;
  filekey: string;
}

// Batch FileKey's 64 KiB chunks to avoid two HTTP requests per chunk.
const batch = 1024 * 1024;

export async function transfer(
  info: Info,
  masterPrk: Uint8Array,
  post: (path: string, body?: Uint8Array<ArrayBuffer>) => Promise<Response>,
  progress: (fraction: number) => void,
) {
  const backup = info.mode === "backup";
  const output = new Uint8Array(batch);
  let input = new Uint8Array();
  let offset = 0;
  let position = 0;
  let used = 0;

  async function flush() {
    await post("/chunk", output.subarray(0, used));
    used = 0;
    progress(position / size);
  }

  let size = info.size;
  try {
    if (backup) ({ size } = await (await post("/prepare")).json());
    const source = {
      size,
      async slice(start: number, end: number) {
        end = Math.min(end, size);
        if (start < offset || end > offset + input.length) {
          input.fill(0);
          offset = start;
          const limit = Math.min(size, Math.max(end, start + batch));
          const response = await post(`/read?start=${start}&end=${limit}`);
          input = new Uint8Array(await response.arrayBuffer());
          if (input.length !== limit - start) throw new Error("Incomplete read from untitled.");
        }
        position = end;
        return input.subarray(start - offset, end - offset);
      },
    };

    let stream: AsyncGenerator<Uint8Array>;
    if (backup) {
      stream = selfEncryptStream({
        masterPrk, namespace, plaintext: source,
        metadata: {
          filename: info.name, mimeType: "application/zip",
          createdAtUnixMs: Date.now(), extras: new Map(),
        },
      });
    } else {
      const identity = await deriveIdentity(masterPrk, namespace);
      try {
        const result = await decryptStream({ file: source, namespaces, resolveIdentity: async () => identity });
        if (result.suiteId !== SUITE_SELF) throw new Error("Expected a self-encrypted backup.");
        stream = result.chunks;
      } finally {
        identity.masterPrk?.fill(0);
      }
    }

    for await (const chunk of stream) {
      masterPrk.fill(0); // The first yield means FileKey has derived both keys.
      try {
        for (let i = 0; i < chunk.length;) {
          const n = Math.min(batch - used, chunk.length - i);
          output.set(chunk.subarray(i, i + n), used);
          used += n;
          i += n;
          if (used === batch) await flush();
        }
      } finally {
        chunk.fill(0);
      }
    }
    // Only normal completion authenticates the entire file. Never finalize a prefix.
    if (used) await flush();
    return await (await post("/finish")).json();
  } finally {
    masterPrk.fill(0);
    input.fill(0);
    output.fill(0);
  }
}
