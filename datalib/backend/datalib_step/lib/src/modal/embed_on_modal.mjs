// Embeds prompts or pictures on Modal's GPUs for `datalib-step`'s `embed`
// and `embed_images` steps (docs/dev/embed_on_modal.md § "How the step
// drives Modal"). Run by the step on the bundled Node with
// `--input-type=module --eval`.
//
// Reads a line for each on stdin, JSON with a `hash`, which it passes on as
// it came, cut into slices by `{"slice":{"items","bytes","expected_ms"}}`
// lines, each ending the slice before it: the step decides where
// (`modal::Slicer`). Runs each slice through `options.command` in a Modal
// Sandbox of its own, a few at once. On stdout, as each Sandbox returns: the
// `{"hash","vector","cut","model"}` lines it brought back, `model` as the
// command named it (null where it named none), for the step to check against
// its own; for what is still missing of a slice after a second Sandbox, one
// `{"failed":[…],"error":…}`; as each Sandbox ends,
// `{"sandbox_ms":…,"ok":<bool>}`, its life from when Modal placed it to its
// end, what Modal bills, and whether it brought back a line for each it was
// sent; or, when nothing could start, one
// `{"fatal":…,"sign_in":<bool>}` and exit 1, with `"refused":true` when the
// image's `datalib-step` does not take the command. On stderr, what it is
// doing, never what it was sent. SIGTERM ends every Sandbox it asked for,
// then the driver: those still waiting for a GPU too, found by the tag each
// is made with, since the SDK names a Sandbox only once Modal has placed it.
//
// A slice goes in and its vectors come out as files in the Sandbox, never
// through the Sandbox's stdin and stdout: on a GPU Sandbox, a 32 MB answer
// written to stdout arrived as 702 of its 4,096 lines and still ended
// cleanly, where the same bytes read as a file arrived whole. So the
// Sandbox idles, the slice is written to it, the command runs with its
// stdin and stdout on files, and the answer is copied to a file here once
// it has exited, and handed to the step from there (`relay`).
// Whatever comes back is checked line by line against what was sent, and
// what is missing is sent again once.
//
// A Sandbox that does not answer is not a Sandbox that died: one still
// starting, and a laptop with no network, look the same to the SDK. So a
// call that could not reach one asks Modal whether it is still running and
// calls again if so, on a handle of its own (`reattach`), and a second
// Sandbox is made only when the first has ended or stayed silent.
//
// DATALIB_MODAL_SDK_ENTRY names Modal's SDK (npm `modal`, from the runtime
// tree) or a test's stand-in; DATALIB_MODAL_OPTIONS holds `image`, `gpu`,
// `command`, `app`, `sandboxes`, `uploads`, `timeoutMs`, `pauseMs`,
// `reachMs` and `offlineMs`; DATALIB_MODAL_SPOOL is a folder of the step's,
// which it deletes, for answers on their way to it.

import { randomUUID } from "node:crypto";
import { createReadStream } from "node:fs";
import { rm } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { pathToFileURL } from "node:url";

const options = JSON.parse(process.env.DATALIB_MODAL_OPTIONS);
const sdkEntry = process.env.DATALIB_MODAL_SDK_ENTRY;
const spool = process.env.DATALIB_MODAL_SPOOL;

function say(line) {
  process.stderr.write(`[modal] ${line}\n`);
}

// Every slice writing while stdout is full waits on this one drain, not
// on a listener of its own: past ten, Node warns on every write.
let draining = null;
async function emit(obj) {
  while (draining) await draining;
  if (!process.stdout.write(JSON.stringify(obj) + "\n")) {
    draining = new Promise((resolve) =>
      process.stdout.once("drain", () => {
        draining = null;
        resolve();
      }),
    );
    await draining;
  }
}

async function fatal(message, signIn) {
  await emit({ fatal: message, sign_in: signIn });
  process.exit(1);
}

/// Ends the run: no other Sandbox would take the command either. The first
/// caller does it, and the rest wait for it.
let refusing = false;
async function refuse(message) {
  if (refusing) return new Promise(() => {});
  refusing = true;
  await emit({ fatal: message, sign_in: false, refused: true });
  await endAll();
  process.exit(1);
}

// Every Sandbox this run asks for carries this tag.
const TAGS = { datalib_embed_run: randomUUID().replaceAll("-", "") };

/// The boxes of the Sandboxes placed and not yet ended.
const live = new Set();
async function endAll() {
  const ending = new Map([...live].map(({ sb }) => [sb.sandboxId, sb]));
  const placed = ending.size;
  try {
    for await (const sb of client.sandboxes.list({ appId: app.appId, tags: TAGS })) {
      if (!ending.has(sb.sandboxId)) ending.set(sb.sandboxId, sb);
    }
  } catch (e) {
    say(`stopping: could not list the Sandboxes still waiting for a GPU: ${messageOf(e)}`);
  }
  say(`stopping: ending ${placed} Sandbox(es) placed and ${ending.size - placed} not yet`);
  await Promise.all([...ending.values()].map((sb) => sb.terminate().catch(() => {})));
}
process.on("SIGTERM", async () => {
  await endAll();
  process.exit(143);
});

let sdk;
try {
  sdk = await import(pathToFileURL(sdkEntry).href);
} catch (e) {
  await fatal(`could not load Modal's SDK from ${sdkEntry}: ${e?.message ?? e}`, false);
}

let client;
let app;
let image;
try {
  client = new sdk.ModalClient();
  app = await client.apps.fromName(options.app, { createIfMissing: true });
  image = client.images.fromRegistry(options.image);
} catch (e) {
  const message = String(e?.message ?? e);
  await fatal(message, /credential|token|unauthenticated|not authorized/i.test(message));
}

const NEWLINE = Buffer.from("\n");
const WORK = "/tmp/datalib-embed";
const IN = `${WORK}/in.jsonl`;
const ERR = `${WORK}/err.log`;

/// A megabyte at a time: at Node's 64 KB, a busy machine kept the step
/// waiting on the disk.
function reading(file) {
  return createReadStream(file, { highWaterMark: 1 << 20 });
}

/// The lines in `file`.
async function countLines(file) {
  let n = 0;
  for await (const chunk of reading(file)) {
    for (let at = -1; (at = chunk.indexOf(NEWLINE, at + 1)) !== -1; ) n += 1;
  }
  return n;
}

/// Hands the step the rows of `file` that answer a hash in `missing`,
/// taking each out of it, then deletes the file. One file at a time and a
/// row at a time: the answers of a hundred Sandboxes can come back at once,
/// and are gigabytes once parsed.
let relaying = Promise.resolve();
async function relay(file, missing) {
  const before = relaying;
  let done;
  relaying = new Promise((resolve) => (done = resolve));
  await before;
  try {
    for await (const text of linesOf(reading(file))) {
      let row;
      try {
        row = JSON.parse(text);
      } catch {
        continue;
      }
      if (!Array.isArray(row?.vector) || !missing.delete(row.hash)) continue;
      const { hash, vector, cut } = row;
      await emit({ hash, vector, cut, model: row.model ?? null });
    }
  } finally {
    done();
    await rm(file, { force: true });
  }
}

const LONGEST_PAUSE_MS = 30_000;

/// Waits longer each time it is called, and answers how long. A wait's
/// nominal length is what the limits below add up: the clock also counts
/// the hours a laptop slept.
function pauses() {
  let next = options.pauseMs;
  return async () => {
    const ms = next;
    next = Math.min(next * 2, LONGEST_PAUSE_MS);
    await sleep(ms);
    return ms;
  };
}

function messageOf(e) {
  return String(e?.message ?? e);
}

/// The gRPC codes the SDK retries: CANCELLED, UNKNOWN, DEADLINE_EXCEEDED,
/// INTERNAL and UNAVAILABLE.
const TRANSIENT = new Set([1, 2, 4, 13, 14]);
function transient(e) {
  return TRANSIENT.has(e?.code);
}

/// A Sandbox, once Modal has placed it: waits out a network that is gone.
async function place(n) {
  const pause = pauses();
  let waited = 0;
  for (;;) {
    try {
      const sb = await client.sandboxes.create(app, image, {
        gpu: options.gpu,
        // Idles for its whole life: a slice not done by then is lost, and
        // the second Sandbox does it again.
        command: ["sleep", String(Math.ceil(options.timeoutMs / 1000))],
        timeoutMs: options.timeoutMs,
        tags: TAGS,
        // The model is in the image and the slice arrives as a file, so
        // the code reading them is given no network to send them on.
        blockNetwork: true,
      });
      const placed = Date.now();
      return { sb, placed, limit: placed + options.timeoutMs };
    } catch (e) {
      if (!transient(e) || waited >= options.offlineMs) throw e;
      if (waited === 0) {
        say(`slice ${n}: waiting up to ${options.offlineMs / 1000} s for Modal: ${messageOf(e)}`);
      }
      waited += await pause();
    }
  }
}

/// `promise`, given up once the Sandbox is past its limit: the SDK waits on
/// a process for ever.
async function withinLife(box, promise) {
  const given = new AbortController();
  const left = Math.max(0, box.limit - Date.now());
  const over = sleep(left, undefined, { signal: given.signal }).then(() => {
    throw new Error(`${box.sb.sandboxId} is past its limit of ${options.timeoutMs / 1000} s`);
  });
  over.catch(() => {});
  try {
    return await Promise.race([promise, over]);
  } finally {
    given.abort();
  }
}

/// Puts a new handle on the Sandbox in `box.sb`, and lets the old one go.
/// The SDK keeps one connection per handle, and a connection whose lookup
/// of the Sandbox's host failed does not look it up again for 30 s
/// (grpc-js's `grpc.dns_min_time_between_resolutions_ms`), however soon the
/// name resolves; a new handle looks it up at its first call. On Modal, 69
/// of 100 Sandboxes made at once found their host's name did not resolve
/// at the first call, and answered one to two minutes after the rest.
async function reattach(box) {
  let fresh;
  try {
    fresh = await client.sandboxes.fromId(box.sb.sandboxId);
  } catch (e) {
    if (transient(e) || e?.name === "NotFoundError") return;
    throw e;
  }
  const old = box.sb;
  box.sb = fresh;
  old.detach();
}

/// `call(box.sb)`, made again for as long as Modal says the Sandbox is
/// running or cannot be asked, up to the Sandbox's own limit; `reachMs` of
/// waiting on one Modal says is running ends it sooner. Each time again
/// on a new handle, unless `sameHandle`: a call on what an earlier call
/// returned needs the handle that made it.
async function reach(n, box, call, { sameHandle = false } = {}) {
  const { sandboxId } = box.sb;
  const pause = pauses();
  const first = Date.now();
  let silent = 0;
  let said = false;
  for (;;) {
    try {
      const answer = await withinLife(box, call(box.sb));
      if (said) say(`slice ${n}: ${sandboxId} answered after ${((Date.now() - first) / 1000).toFixed(1)} s`);
      return answer;
    } catch (e) {
      // The SDK retries a call for about ten seconds (ten tries from 10 ms,
      // doubling), then throws the same error for a Sandbox that is gone
      // and one only not answering yet; its file calls throw one
      // NotFoundError for every transient code. So `poll` asks Modal which.
      if (!transient(e) && e?.name !== "NotFoundError") throw e;
      const [known, ended] = await withinLife(box, box.sb.poll()).then(
        (code) => [true, code],
        () => [false, null],
      );
      if (known && ended !== null) {
        throw new Error(`${sandboxId} ended with ${ended}: ${messageOf(e)}`);
      }
      if (silent >= options.reachMs) {
        throw new Error(`${sandboxId} is running and does not answer: ${messageOf(e)}`);
      }
      if (Date.now() >= box.limit) throw e;
      if (!said) {
        said = true;
        const state = known ? "is running and does not answer yet" : "cannot be reached, and neither can Modal";
        say(`slice ${n}: ${sandboxId} ${state}, trying it again: ${messageOf(e)}`);
      }
      const ms = await pause();
      if (known) silent += ms;
      if (!sameHandle) await withinLife(box, reattach(box));
    }
  }
}

/// Ends a Sandbox, waiting out a network that is gone: one that is not
/// ended is billed up to its limit.
async function end(box) {
  const pause = pauses();
  while (Date.now() < box.limit) {
    try {
      return await box.sb.terminate();
    } catch (e) {
      if (!transient(e)) return;
      await pause();
    }
  }
}

/// Slices on their way into a Sandbox, and those waiting to be. The slices
/// share this machine's uplink, and a Sandbox is billed while it waits for
/// its own.
let uploading = 0;
const waiting = [];
async function takeUpload() {
  if (uploading >= options.uploads) await new Promise((go) => waiting.push(go));
  else uploading += 1;
  let held = true;
  return () => {
    if (!held) return;
    held = false;
    const next = waiting.shift();
    if (next) next();
    else uploading -= 1;
  };
}

/// The file of what one Sandbox brought back of `lines`, which may be short
/// of them all; a throw when its command did not finish.
async function runSandbox(n, lines) {
  const uploaded = await takeUpload();
  const box = await place(n).catch((e) => {
    uploaded();
    throw e;
  });
  const { sandboxId } = box.sb;
  live.add(box);
  let file;
  try {
    // Until it answers. An `exec` says which code it failed with, which a
    // file call does not.
    await reach(n, box, (sb) => sb.exec(["true"]));
    await reach(n, box, (sb) =>
      sb.filesystem.writeBytes(Buffer.concat(lines.flatMap((l) => [l.line, NEWLINE])), IN),
    );
    uploaded();
    // Each try writes a file of its own: one whose answer was lost may be
    // running.
    let out;
    let tries = 0;
    const run = await reach(n, box, (sb) => {
      out = `${WORK}/out-${++tries}.jsonl`;
      return sb.exec([
        "sh",
        "-c",
        `exec "$0" "$@" < ${IN} > ${out} 2> ${ERR}`,
        ...options.command,
      ]);
    });
    const code = await reach(n, box, () => run.wait(), { sameHandle: true });
    if (code !== 0) {
      const err = await box.sb.filesystem.readText(ERR).catch(() => "");
      const tail = err.trim().split("\n").slice(-3).join(" | ");
      const error = new Error(`${sandboxId} exited ${code}: ${tail}`);
      // How a command line that does not parse exits, and nothing else the
      // command does.
      error.refused = code === 2;
      throw error;
    }
    const copy = join(spool, sandboxId);
    await reach(n, box, (sb) => sb.filesystem.copyToLocal(out, copy));
    file = copy;
    const secs = ((Date.now() - box.placed) / 1000).toFixed(1);
    return { file, sandboxId, secs };
  } finally {
    uploaded();
    await end(box);
    live.delete(box);
    const sandbox_ms = Math.min(Date.now(), box.limit) - box.placed;
    const ok = file !== undefined && (await countLines(file)) === lines.length;
    await emit({ sandbox_ms, ok });
  }
}

/// A slice: its vectors out as each Sandbox brings them, what is missing
/// sent once more, and what is missing after that out as failed. `planned`
/// is what the step said of it, logged beside how long it took.
async function handle(n, lines, planned) {
  const missing = new Set(lines.map((l) => l.hash));
  let error;
  for (const attempt of [1, 2]) {
    const pending = lines.filter((l) => missing.has(l.hash));
    try {
      const { file, sandboxId, secs } = await runSandbox(n, pending);
      const sent = missing.size;
      await relay(file, missing);
      const came = sent - missing.size;
      const expected =
        attempt === 1 && planned
          ? `, expected ${(planned.expected_ms / 1000).toFixed(1)} s for ${planned.bytes} bytes`
          : "";
      say(`slice ${n}: ${came} of ${sent} on ${options.gpu} in ${secs} s${expected} (${sandboxId})`);
      if (missing.size === 0) return;
      error = `${sandboxId} answered ${came} of ${sent}`;
    } catch (e) {
      if (e.refused) await refuse(messageOf(e));
      error = messageOf(e);
      say(`slice ${n}, attempt ${attempt}: ${error}`);
    }
  }
  await emit({ failed: [...missing], error });
}

const inflight = new Set();
let slices = 0;
async function launch(lines, planned) {
  while (inflight.size >= options.sandboxes) {
    await Promise.race(inflight);
  }
  const n = ++slices;
  const p = handle(n, lines, planned).finally(() => inflight.delete(p));
  inflight.add(p);
}

/// Each line of `stream` as bytes, without its newline. `node:readline`
/// reads on while nothing takes its lines, a thousand of them and more,
/// which is gigabytes of pictures.
async function* linesOf(stream) {
  let parts = [];
  for await (const chunk of stream) {
    let from = 0;
    for (let at; (at = chunk.indexOf(NEWLINE, from)) !== -1; from = at + 1) {
      parts.push(chunk.subarray(from, at));
      yield Buffer.concat(parts);
      parts = [];
    }
    if (from < chunk.length) parts.push(chunk.subarray(from));
  }
  if (parts.length > 0) yield Buffer.concat(parts);
}

let slice = [];
for await (const line of linesOf(process.stdin)) {
  if (line.length === 0) continue;
  const row = JSON.parse(line);
  if (row.slice) {
    if (slice.length > 0) await launch(slice, row.slice);
    slice = [];
  } else {
    slice.push({ line, hash: row.hash });
  }
}
// The step ends every slice it sends; what comes after the last end is a
// slice too.
if (slice.length > 0) await launch(slice, null);
await Promise.all(inflight);
say(`${slices} slice(s) done`);
// An SDK call given up on may still be trying, which would keep Node alive.
process.stdout.write("", () => process.exit(0));
