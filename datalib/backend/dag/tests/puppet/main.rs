//! A step that does only what it is told, for the supervisor harness.
//!
//! It reads one instruction per line from `$PUPPET_DIR/<step>.in`, a FIFO
//! the harness holds open, one byte at a time: a buffered reader would
//! take the next invocation's instructions with it when this one ends. It
//! acks each on `$PUPPET_DIR/acks` as `<step> <pid> <what>` once it is
//! done. It keeps nothing of its own: the versions the loop tracks are the
//! ones it reports. Invoked with `--reset`, it acks `reset` after
//! `started`, and then obeys like any other invocation.
//!
//! Instructions: `write <text>`, `fill <bytes>` (incidental IO in its
//! tree); `seal <version> [rows]`; `streams`; `metric <name> <value>`;
//! `progress_len <n>`, `progress_inc <n>`, `progress_msg <text>`;
//! `log <level> <msg>`; `raw <line>`; `stderr <line>`; `reads` (acks
//! `DATALIB_READS`); `env <name>` (acks that variable, its lines joined
//! with `,`);
//! `on_stop graceful|ignore|exit <code>`; `stall` (blocks until a signal
//! ends it); `spin`; and the endings `ok [version]`, `fail <kind>`,
//! `exit <code>`, `crash` (abort), `kill` (SIGKILL itself).

use std::fs::File;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::OnceLock;

const GRACEFUL: i32 = 0;
const IGNORE: i32 = 1;
const EXIT: i32 = 2;

static ON_STOP: AtomicI32 = AtomicI32::new(GRACEFUL);
static STOP_CODE: AtomicI32 = AtomicI32::new(0);
/// Opened, and the stop's ack built, before the handler is installed, so
/// the handler only writes.
static ACKS: OnceLock<File> = OnceLock::new();
static STOP_ACK: OnceLock<Vec<u8>> = OnceLock::new();

const CANCELLED: &[u8] = b"{\"event\":\"outcome\",\"failure\":\"cancelled\"}\n";

/// Only async-signal-safe calls: `write(2)`, which is all rustix's `write`
/// makes, and `_exit`.
extern "C" fn on_sigint(_: libc::c_int) {
    let ack = STOP_ACK.get().expect("set before the handler");
    let acks = ACKS.get().expect("set before the handler");
    let _ = rustix::io::write(acks, ack);
    let exit = match ON_STOP.load(Ordering::SeqCst) {
        GRACEFUL => {
            let _ = rustix::io::write(rustix::stdio::stdout(), CANCELLED);
            130
        }
        EXIT => STOP_CODE.load(Ordering::SeqCst),
        _ => return,
    };
    // SAFETY: `_exit` runs nothing of this process on its way out, which
    // is what makes it callable from a handler.
    unsafe { libc::_exit(exit) }
}

fn open(path: &str, write: bool) -> File {
    std::fs::OpenOptions::new()
        .read(!write)
        .write(write)
        .open(path)
        .unwrap_or_else(|e| panic!("open {path}: {e}"))
}

/// One line from `from`, a byte at a time; `None` at end of file.
fn read_line(mut from: &File) -> Option<String> {
    let mut line = Vec::new();
    loop {
        let mut b = [0u8];
        match from.read(&mut b) {
            Ok(1) if b[0] == b'\n' => return Some(String::from_utf8_lossy(&line).into_owned()),
            Ok(1) => line.push(b[0]),
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => panic!("read: {e}"),
        }
    }
}

struct Puppet {
    step: String,
    pid: u32,
    tree: std::path::PathBuf,
}

impl Puppet {
    fn ack(&self, what: &str) {
        let line = format!("{} {} {}\n", self.step, self.pid, what.replace('\n', " "));
        // One write, under PIPE_BUF, so atomic.
        let _ = ACKS.get().expect("opened in main").write(line.as_bytes());
    }

    fn say(&self, event: serde_json::Value) {
        let mut out = std::io::stdout().lock();
        writeln!(out, "{event}").unwrap();
        out.flush().unwrap();
    }

    fn raw(&self, line: &str) {
        let mut out = std::io::stdout().lock();
        writeln!(out, "{line}").unwrap();
        out.flush().unwrap();
    }

    /// Does `line`; returns only if the process goes on.
    fn obey(&self, line: &str) {
        let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        let args: Vec<&str> = rest.split_whitespace().collect();
        match verb {
            "write" => {
                std::fs::create_dir_all(&self.tree).unwrap();
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.tree.join("out.txt"))
                    .unwrap();
                writeln!(f, "{rest}").unwrap();
            }
            "fill" => {
                std::fs::create_dir_all(&self.tree).unwrap();
                let n: usize = args[0].parse().unwrap();
                std::fs::write(self.tree.join("fill.bin"), vec![b'x'; n]).unwrap();
            }
            "seal" => {
                let mut e =
                    serde_json::json!({"event": "checkpoint", "step": "me", "version": args[0]});
                if let Some(rows) = args.get(1) {
                    e["rows"] = serde_json::json!(rows.parse::<u64>().unwrap());
                }
                self.say(e);
            }
            "streams" => self.say(
                serde_json::json!({"event": "capabilities", "step": "me", "streams_output": true}),
            ),
            "metric" => self.say(serde_json::json!({
                "event": "metric", "step": "me", "name": args[0],
                "value": args[1].parse::<i64>().unwrap(),
            })),
            "progress_len" => self.say(serde_json::json!({
                "event": "progress_length", "step": "me",
                "total": args[0].parse::<u64>().unwrap(),
            })),
            "progress_inc" => self.say(serde_json::json!({
                "event": "progress_inc", "step": "me",
                "delta": args[0].parse::<u64>().unwrap(),
            })),
            "progress_msg" => self
                .say(serde_json::json!({"event": "progress_message", "step": "me", "msg": rest})),
            "log" => {
                let (level, msg) = rest.split_once(' ').unwrap_or((rest, ""));
                self.say(
                    serde_json::json!({"event": "log", "step": "me", "level": level, "msg": msg}),
                )
            }
            "raw" => self.raw(rest),
            "stderr" => std::io::stderr()
                .write_all(format!("{rest}\n").as_bytes())
                .unwrap(),
            "reads" => {
                let reads = std::env::var("DATALIB_READS").unwrap_or_default();
                return self.ack(&format!("reads {reads}"));
            }
            "env" => {
                let value = std::env::var(args[0]).unwrap_or_default();
                return self.ack(&format!("env {} {}", args[0], value.replace('\n', ",")));
            }
            "on_stop" => {
                let mode = match args[0] {
                    "graceful" => GRACEFUL,
                    "ignore" => IGNORE,
                    "exit" => {
                        STOP_CODE.store(args[1].parse().unwrap(), Ordering::SeqCst);
                        EXIT
                    }
                    other => panic!("on_stop {other}"),
                };
                ON_STOP.store(mode, Ordering::SeqCst);
            }
            "stall" => {
                self.ack("did stall");
                loop {
                    // Waits for a signal; the handler ends the process
                    // unless it is ignoring stops.
                    rustix::event::pause();
                }
            }
            "spin" => {
                self.ack("did spin");
                loop {
                    std::hint::spin_loop();
                }
            }
            "ok" => {
                if let Some(v) = args.first() {
                    self.say(serde_json::json!({
                        "event": "outcome",
                        "outputs": [{"path": self.step, "version": v}],
                    }));
                }
                self.ack(&format!("did {line}"));
                std::process::exit(0);
            }
            "fail" => {
                self.say(serde_json::json!({"event": "outcome", "failure": args[0]}));
                self.ack(&format!("did fail {}", args[0]));
                std::process::exit(1);
            }
            "exit" => {
                self.ack(&format!("did exit {}", args[0]));
                std::process::exit(args[0].parse().unwrap());
            }
            "crash" => {
                self.ack("did crash");
                std::process::abort();
            }
            "kill" => {
                self.ack("did kill");
                let _ = rustix::process::kill_process(
                    rustix::process::getpid(),
                    rustix::process::Signal::KILL,
                );
                unreachable!("SIGKILL returned");
            }
            other => panic!("no instruction {other:?}"),
        }
        self.ack(&format!("did {line}"));
    }
}

fn main() {
    let dir = std::env::var("PUPPET_DIR").expect("PUPPET_DIR");
    let step = std::env::var("DATALIB_DAG_STEP").expect("DATALIB_DAG_STEP");
    let root = std::env::var("DATALIB_DAG_DATA_ROOT").expect("DATALIB_DAG_DATA_ROOT");
    let attempt = std::env::var("DATALIB_DAG_ATTEMPT").unwrap_or_default();
    let puppet = Puppet {
        pid: std::process::id(),
        tree: std::path::Path::new(&root).join(&step),
        step,
    };
    let _ = ACKS.set(open(&format!("{dir}/acks"), true));
    let _ = STOP_ACK.set(format!("{} {} sigint\n", puppet.step, puppet.pid).into_bytes());
    // SAFETY: installs a handler that only writes and exits. No
    // SA_RESTART, so a read blocked on the next instruction is
    // interrupted and resumed by `read_line`.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_sigint as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
    }
    let fifo = format!("{dir}/{}.in", puppet.step.replace('/', "__"));
    let instructions = open(&fifo, false);
    puppet.ack(&format!("started {attempt}"));
    if std::env::args().any(|a| a == "--reset") {
        puppet.ack("reset");
    }
    while let Some(line) = read_line(&instructions) {
        puppet.obey(&line);
    }
    panic!("the harness closed {fifo}");
}
