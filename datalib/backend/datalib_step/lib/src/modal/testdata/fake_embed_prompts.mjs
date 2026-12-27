// A stand-in for `datalib-step embed-prompts` in the fake Modal's
// Sandboxes: each `{"hash","prompt"}` line gets the vector
// [prompt length, 1], in order, filed under the model FAKE_EMBED_MODEL
// names. FAKE_EMBED_MODEL set but empty answers with no model at all, as
// an `embed-prompts` from before replies named one does. FAKE_EMBED_DIMS makes
// a vector that long, as big a line as a real one.
import { createInterface } from "node:readline";

const model = process.env.FAKE_EMBED_MODEL;
const rest = Array(Math.max(0, Number(process.env.FAKE_EMBED_DIMS ?? 2) - 2)).fill(0.0123456789);

for await (const line of createInterface({ input: process.stdin })) {
  if (!line) continue;
  const { hash, prompt } = JSON.parse(line);
  const reply = { hash, vector: [prompt.length, 1, ...rest], cut: false };
  if (model) reply.model = model;
  process.stdout.write(JSON.stringify(reply) + "\n");
}
