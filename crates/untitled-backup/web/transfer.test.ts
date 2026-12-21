import { expect, test } from "bun:test";
import { decodeRecoveryAuto, encodeRecoveryBip39, masterPrkFromPrfSecret } from "./filekey/src/index";
import { namespaces, transfer, type Info } from "./transfer";

test("stream a backup, recover with 24 words, and never finish a damaged restore", async () => {
  const info: Info = { mode: "backup", name: "test.zip", size: 0, app: "test", filekey: "1.13.1" };
  const original = new Uint8Array(2 ** 21 + 17).map((_, i) => i % 251);
  let source = original;
  let output: Uint8Array[] = [];
  let finishes = 0;
  async function post(path: string, data?: Uint8Array) {
    if (path === "/prepare") return Response.json({ size: source.length });
    if (path === "/chunk" && data) {
      expect(data.length).toBeLessThanOrEqual(8 * 1024 * 1024);
      output.push(data.slice());
      return new Response();
    }
    if (path === "/finish") {
      finishes++;
      return Response.json({});
    }
    const range = /^\/read\?start=(\d+)&end=(\d+)$/.exec(path);
    if (!range) throw new Error(path);
    return new Response(source.slice(Number(range[1]), Number(range[2])));
  }

  const key = masterPrkFromPrfSecret(crypto.getRandomValues(new Uint8Array(32)));
  const words = encodeRecoveryBip39(key);
  expect(words.split(" ")).toHaveLength(24);
  await transfer(info, key, post, () => {});
  expect(key).toEqual(new Uint8Array(32));
  source = new Uint8Array(await new Blob(output).arrayBuffer());
  info.mode = "restore";
  info.size = source.length;
  output = [];
  const recover = () => transfer(info, decodeRecoveryAuto(words, namespaces).masterPrk, post, () => {});
  await recover();
  expect(new Uint8Array(await new Blob(output).arrayBuffer())).toEqual(original);
  expect(finishes).toBe(2);

  output = [];
  source[source.length - 1] ^= 1;
  await expect(recover()).rejects.toThrow("authentication failed");
  expect(output.length).toBeGreaterThan(0);
  expect(finishes).toBe(2);
});
