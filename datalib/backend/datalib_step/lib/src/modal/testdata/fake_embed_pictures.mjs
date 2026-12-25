// A stand-in for `datalib-step embed-pictures` in the fake Modal's
// Sandboxes: each `{"hash","webp"}` line gets the first three bytes of its
// hash as its vector, in order, filed under the model FAKE_EMBED_MODEL
// names.
import { createInterface } from "node:readline";

const model = process.env.FAKE_EMBED_MODEL;

for await (const line of createInterface({ input: process.stdin })) {
  if (!line) continue;
  const { hash, webp } = JSON.parse(line);
  if (Buffer.from(webp, "base64").toString("latin1", 8, 12) !== "WEBP") throw new Error("not a WebP");
  const vector = [...Buffer.from(hash, "hex").subarray(0, 3)];
  process.stdout.write(JSON.stringify({ hash, vector, model }) + "\n");
}
