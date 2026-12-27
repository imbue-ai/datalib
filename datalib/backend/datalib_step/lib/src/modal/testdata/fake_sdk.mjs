// A stand-in for Modal's JavaScript SDK (npm `modal`), for the `embed` and
// `embed_images` steps' tests: the part the driver uses (`src/modal/embed_on_modal.mjs`),
// with each Sandbox a local process running the command it was given, and
// a folder of its own standing in for its filesystem: a path the driver
// names under `/tmp/datalib-embed` lands in that folder, in file calls and
// in an `exec`'s arguments alike.
//
//   FAKE_MODAL_LOG        a file that gets one JSON line per Sandbox made:
//                         its image, gpu, cpu, memory, whether its
//                         network is blocked, command, the lines it was
//                         sent, the byte length of each prompt in them,
//                         each file copied out of it and to where,
//                         and how many Sandboxes were still to be sent
//                         theirs, this one included
//   FAKE_MODAL_SIGNED_OUT `apps.fromName` throws as the SDK does with no
//                         credentials
//   FAKE_MODAL_FAIL       how many Sandboxes, the first ones made, fail:
//                         their command exits 1
//   FAKE_MODAL_REFUSE     every command a Sandbox is given but `true` exits
//                         2, as a `datalib-step` that lacks it does
//   FAKE_MODAL_SHORT      how many Sandboxes, the first ones made, hand
//                         back only the first half of their output (rounded
//                         up), however it is read: what a GPU Sandbox's
//                         stdout did on Modal, with no error
//   FAKE_MODAL_SILENT     how many calls in a row each Sandbox leaves
//                         unanswered before it answers, as one still
//                         starting does; Modal says it is running
//   FAKE_MODAL_UNRESOLVED how many handles on each Sandbox, the first
//                         ones (`create`'s, then `sandboxes.fromId`'s),
//                         never reach it: every call on one fails as the
//                         SDK's does once its connection could not look up
//                         the Sandbox's host, which it does not do again
//                         for 30 s; Modal says it is running
//   FAKE_MODAL_GONE       how many Sandboxes, the first ones made, end as
//                         soon as they are made and answer nothing
//   FAKE_MODAL_HANG       an `exec`'s `wait` never ends and keeps Node
//                         alive, as the SDK's own does when nobody answers
//   FAKE_MODAL_OFFLINE    how many calls in a row, to Modal and to a
//                         Sandbox alike, find no network, counted from the
//                         first Sandbox asked for; FAKE_MODAL_OFFLINE_FROM
//                         is how many calls are answered before that
//   FAKE_MODAL_QUEUED     how many Sandboxes, the first ones asked for,
//                         wait for a GPU until they are ended: `create`
//                         never returns them, as the SDK's does not, and
//                         only `sandboxes.list` by their tags finds them.
//                         Each appends `{"queued":id}` to `<log>.queue`
//                         when asked for and `{"ended":id}` when ended
//
// As the driver exits, the most memory it held, in KB, is written to
// `<log>.peak_kb`.

import { spawn } from "node:child_process";
import {
  appendFileSync,
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

const log = process.env.FAKE_MODAL_LOG;
const REMOTE = "/tmp/datalib-embed";
process.on("exit", () => writeFileSync(`${log}.peak_kb`, `${process.resourceUsage().maxRSS}`));

function nextSandbox() {
  // Counted in a file beside the log, so a test can fail the first ones.
  const counter = `${log}.count`;
  let n = 0;
  try {
    n = Number(readFileSync(counter, "utf8"));
  } catch {}
  writeFileSync(counter, String(n + 1));
  return n + 1;
}

/// What nice-grpc throws for a call that reached nobody.
function unavailable(why) {
  const e = new Error(`/modal.client.ModalClient UNAVAILABLE: ${why}`);
  e.name = "ClientError";
  e.code = 14;
  return e;
}

const offlineFrom = Number(process.env.FAKE_MODAL_OFFLINE_FROM ?? 0);
const offline = Number(process.env.FAKE_MODAL_OFFLINE ?? 0);
/// Sandboxes made and not yet sent their slice.
let unsent = 0;
let calls = 0;
function network() {
  const n = calls++;
  if (n >= offlineFrom && n < offlineFrom + offline) throw unavailable("ENETUNREACH");
}

/// The first half of `text`'s lines, rounded up.
function halved(text) {
  const lines = text.split("\n").filter((l) => l);
  return lines.slice(0, Math.ceil(lines.length / 2)).map((l) => l + "\n").join("");
}

/// The part of a stream the driver uses.
function readable(stream, short) {
  stream.setEncoding("utf8");
  let text = "";
  stream.on("data", (chunk) => (text += chunk));
  const ended = new Promise((resolve) => stream.on("end", resolve));
  return { readText: async () => (await ended, short ? halved(text) : text) };
}

function run(argv, stdio) {
  const [program, ...args] = argv;
  const child = spawn(program, args, { stdio });
  const exit = new Promise((resolve) => child.on("close", (code) => resolve(code ?? 1)));
  return { child, exit };
}

class Sandbox {
  constructor(n, params) {
    this.sandboxId = `sb-fake-${n}`;
    this.fail = n <= Number(process.env.FAKE_MODAL_FAIL ?? 0);
    this.short = n <= Number(process.env.FAKE_MODAL_SHORT ?? 0);
    this.dir = mkdtempSync(join(tmpdir(), "fake-modal-sb-"));
    this.lines = 0;
    this.promptBytes = [];
    this.gone = n <= Number(process.env.FAKE_MODAL_GONE ?? 0);
    this.silent = Number(process.env.FAKE_MODAL_SILENT ?? 0);
    const answer = () => {
      network();
      if (this.gone || this.silent-- > 0) throw unavailable("not answering");
    };
    // The SDK's file calls throw this for every transient code.
    const answerFile = () => {
      try {
        answer();
      } catch {
        const e = new Error("The Sandbox is unavailable. This Sandbox may have already shut down.");
        e.name = "NotFoundError";
        throw e;
      }
    };
    this.answer = answer;
    const local = (path) => {
      if (!path.startsWith(REMOTE)) throw new Error(`the stand-in has no ${path}`);
      return join(this.dir, path.slice(REMOTE.length));
    };
    const { child, exit } = run(
      this.fail || this.gone ? [process.execPath, "-e", "process.exit(1)"] : params.command,
      ["pipe", "pipe", "pipe"],
    );
    child.stdin.on("error", () => {});
    this.child = child;
    this.exit = exit;
    this.stdin = {
      writeText: async (text) => {
        this.lines += text.split("\n").filter((l) => l).length;
        await new Promise((resolve) => child.stdin.write(text, resolve));
      },
      close: async () => {
        await new Promise((resolve) => child.stdin.end(resolve));
      },
    };
    this.stdout = readable(child.stdout, this.short);
    this.stderr = readable(child.stderr, false);
    this.filesystem = {
      writeBytes: async (bytes, path) => {
        answerFile();
        const text = Buffer.from(bytes).toString();
        const lines = text.split("\n").filter((l) => l);
        this.lines += lines.length;
        for (const l of lines) this.promptBytes.push(Buffer.byteLength(JSON.parse(l).prompt ?? ""));
        unsent -= 1;
        mkdirSync(dirname(local(path)), { recursive: true });
        writeFileSync(local(path), text);
      },
      readText: async (path) => {
        answerFile();
        const text = readFileSync(local(path), "utf8");
        return this.short ? halved(text) : text;
      },
      copyToLocal: async (path, to) => {
        answerFile();
        // Never held here, as the SDK does not: what the driver holds is measured.
        if (this.short) writeFileSync(to, halved(readFileSync(local(path), "utf8")));
        else copyFileSync(local(path), to);
        this.copied.push([path, to]);
      },
    };
    this.copied = [];
    this.execs = [];
    this.handles = 0;
    this.unsent = ++unsent;
  }
  async exec(command) {
    this.answer();
    const refused = process.env.FAKE_MODAL_REFUSE && command[0] !== "true";
    if (refused) command = ["sh", "-c", "exit 2"];
    const argv = this.fail
      ? [process.execPath, "-e", "process.exit(1)"]
      : command.map((a) => a.replaceAll(REMOTE, this.dir));
    const { child, exit } = run(argv, ["ignore", "pipe", "pipe"]);
    this.execs.push(command);
    return {
      stdout: readable(child.stdout, false),
      stderr: readable(child.stderr, false),
      wait: async () => {
        if (!process.env.FAKE_MODAL_HANG) return exit;
        setInterval(() => {}, 1000);
        return new Promise(() => {});
      },
    };
  }
  async wait() {
    return this.exit;
  }
  async poll() {
    network();
    if (this.gone) return this.exit;
    return this.child.exitCode;
  }
  async terminate() {
    network();
    this.child.kill();
    await this.logged;
  }
  /// What `create` and `sandboxes.fromId` hand back: this Sandbox, through
  /// a connection of its own, which `detach` gives up.
  handle() {
    const unresolved = ++this.handles <= Number(process.env.FAKE_MODAL_UNRESOLVED ?? 0);
    let detached = false;
    const usable = () => {
      if (detached) throw new Error(`${this.sandboxId}: a call on a detached handle`);
    };
    const reaches = () => {
      usable();
      if (unresolved) {
        network();
        throw unavailable("Name resolution failed for target dns:task-fake.w.modal.host:443");
      }
    };
    // The SDK's file calls throw this for every transient code.
    const reachesFile = () => {
      try {
        reaches();
      } catch (e) {
        if (e.code !== 14) throw e;
        const nf = new Error("The Sandbox is unavailable. This Sandbox may have already shut down.");
        nf.name = "NotFoundError";
        throw nf;
      }
    };
    return {
      sandboxId: this.sandboxId,
      exec: async (command) => (reaches(), this.exec(command)),
      filesystem: {
        writeBytes: async (bytes, path) => (reachesFile(), this.filesystem.writeBytes(bytes, path)),
        readText: async (path) => (reachesFile(), this.filesystem.readText(path)),
        copyToLocal: async (path, to) => (reachesFile(), this.filesystem.copyToLocal(path, to)),
      },
      wait: async () => (usable(), this.wait()),
      poll: async () => (usable(), this.poll()),
      terminate: async () => (usable(), this.terminate()),
      detach: () => {
        detached = true;
      },
    };
  }
}

/// Every Sandbox asked for and not yet ended, queued or placed, with the
/// tags it was made with.
const unended = new Map();

function queued(n, params) {
  const sandboxId = `sb-fake-${n}`;
  const queue = `${log}.queue`;
  mkdirSync(dirname(queue), { recursive: true });
  appendFileSync(queue, JSON.stringify({ queued: sandboxId }) + "\n");
  // Waiting on Modal keeps the SDK's Node alive.
  const waiting = setInterval(() => {}, 1000);
  unended.set(sandboxId, {
    tags: params.tags ?? {},
    sb: {
      sandboxId,
      terminate: async () => {
        network();
        clearInterval(waiting);
        unended.delete(sandboxId);
        appendFileSync(queue, JSON.stringify({ ended: sandboxId }) + "\n");
      },
    },
  });
  return new Promise(() => {});
}

export class ModalClient {
  constructor() {
    this.apps = {
      fromName: async (name) => {
        if (process.env.FAKE_MODAL_SIGNED_OUT) {
          throw new Error(
            "Profile is missing credentials. Please set them in .modal.toml, as environment variables, or via the ModalClient constructor.",
          );
        }
        return { name, appId: `ap-fake-${name}` };
      },
    };
    this.images = { fromRegistry: (tag) => ({ tag }) };
    this.sandboxes = {
      create: async (app, image, params) => {
        network();
        const n = nextSandbox();
        if (n <= Number(process.env.FAKE_MODAL_QUEUED ?? 0)) return queued(n, params);
        const sb = new Sandbox(n, params);
        unended.set(sb.sandboxId, { tags: params.tags ?? {}, sb });
        sb.exit.then(() => unended.delete(sb.sandboxId));
        sb.logged = sb.exit.then(() => {
          mkdirSync(dirname(log), { recursive: true });
          appendFileSync(
            log,
            JSON.stringify({
              app: app.name,
              image: image.tag,
              gpu: params.gpu,
              cpu: params.cpu,
              memoryMiB: params.memoryMiB,
              blockNetwork: params.blockNetwork,
              command: params.command,
              execs: sb.execs,
              copied: sb.copied,
              lines: sb.lines,
              promptBytes: sb.promptBytes,
              unsent: sb.unsent,
            }) + "\n",
          );
        });
        return sb.handle();
      },
      fromId: async (sandboxId) => {
        network();
        const sb = unended.get(sandboxId)?.sb;
        if (!(sb instanceof Sandbox)) {
          const e = new Error(`Sandbox with id: '${sandboxId}' not found`);
          e.name = "NotFoundError";
          throw e;
        }
        return sb.handle();
      },
      list: async function* ({ appId, tags }) {
        network();
        if (!appId?.startsWith("ap-fake-")) throw new Error(`no app ${appId}`);
        for (const { tags: has, sb } of [...unended.values()]) {
          if (Object.entries(tags ?? {}).every(([k, v]) => has[k] === v)) yield sb;
        }
      },
    };
  }
}
