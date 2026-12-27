//! What the tests of `embed` and `embed_images` run the Modal driver
//! against: a stand-in for Modal's SDK whose Sandboxes are local processes
//! (`modal/testdata/`), and a sink for what a run reports.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::modal::{Driver, Options, SignIn, What};
use crate::modal_run::Modal;

/// The driver over a runtime tree of the test's making: the pinned
/// Node, and the stand-in for Modal's SDK where npm's `modal` would be,
/// whose Sandboxes run `fake_embed_prompts.mjs` here.
pub(crate) struct FakeModal {
    _dir: tempfile::TempDir,
    root: PathBuf,
    log: PathBuf,
    node: PathBuf,
    what: What,
    command: PathBuf,
}

impl FakeModal {
    pub(crate) fn new() -> FakeModal {
        FakeModal::of(What::Chunks)
    }

    /// Whose Sandboxes embed `what`.
    pub(crate) fn of(what: What) -> FakeModal {
        let r = runfiles::Runfiles::create().expect("runfiles");
        let file = |rel: &str| {
            let path = r.rlocation(rel).unwrap_or_else(|| panic!("{rel}"));
            assert!(path.is_file(), "{}", path.display());
            path
        };
        let node = file(&std::env::var("NODE_RLOC").expect("NODE_RLOC"));
        let sdk = file("_main/datalib/backend/datalib_step/lib/src/modal/testdata/fake_sdk.mjs");
        let command = file(match what {
            What::Chunks => {
                "_main/datalib/backend/datalib_step/lib/src/modal/testdata/fake_embed_prompts.mjs"
            }
            What::Pictures => {
                "_main/datalib/backend/datalib_step/lib/src/modal/testdata/fake_embed_pictures.mjs"
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("runtime");
        let node_at = root.join(datalib_runtime::node_runtime::NODE_REL);
        std::fs::create_dir_all(node_at.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&node, &node_at).unwrap();
        let entry = root
            .join("modal")
            .join(datalib_runtime::node_runtime::MODAL_SDK_VERSION)
            .join(datalib_runtime::node_runtime::MODAL_SDK_ENTRY_REL);
        std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
        std::fs::copy(&sdk, &entry).unwrap();
        let log = dir.path().join("sandboxes.jsonl");
        FakeModal {
            _dir: dir,
            root,
            log,
            node,
            what,
            command,
        }
    }

    /// The step's own options, but for the command each Sandbox runs
    /// and slices small enough that a test makes several.
    pub(crate) fn modal(&self, threshold: u64, signed_in: bool, env: &[(&str, &str)]) -> Modal {
        self.modal_with(threshold, signed_in, env, 2)
    }

    pub(crate) fn modal_with(
        &self,
        threshold: u64,
        signed_in: bool,
        env: &[(&str, &str)],
        sandboxes: usize,
    ) -> Modal {
        let mut options = Options::for_this_build(self.what);
        options.command = vec![
            self.node.display().to_string(),
            self.command.display().to_string(),
        ];
        options.slicing.most_items = 2;
        options.sandboxes = sandboxes;
        options.uploads = options.uploads.min(sandboxes);
        // Pauses of 1, 2, 4 ms and so on, six of them.
        options.pause_ms = 1;
        options.reach_ms = 40;
        options.offline_ms = 40;
        let root = self.root.clone();
        // The model this build files under, unless the test's `env`
        // names another: a later variable wins.
        let model = match self.what {
            What::Chunks => datalib_search_index::model_key(),
            What::Pictures => datalib_search_index::image_key(),
        };
        let env: Vec<(String, String)> = [("FAKE_EMBED_MODEL", model.as_str())]
            .iter()
            .chain(env)
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .chain([("FAKE_MODAL_LOG".into(), self.log.display().to_string())])
            .collect();
        Modal {
            threshold,
            sign_in: Box::new(move || SignIn {
                token_in_env: signed_in,
                config_file: None,
            }),
            driver: Box::new(move || {
                let mut driver = Driver::in_tree(&root, options)?;
                driver.env = env;
                Ok(driver)
            }),
        }
    }

    /// One line per Sandbox the run made.
    pub(crate) fn sandboxes(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// The most memory the driver held, in MB, once it has exited.
    pub(crate) fn driver_peak_mb(&self) -> u64 {
        let said = std::fs::read_to_string(format!("{}.peak_kb", self.log.display())).unwrap();
        said.parse::<u64>().unwrap() / 1024
    }

    /// What happened to the Sandboxes that waited for a GPU, in order:
    /// `("queued", id)` when asked for, `("ended", id)` when ended.
    pub(crate) fn queue(&self) -> Vec<(String, String)> {
        let path = format!("{}.queue", self.log.display());
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|l| {
                let event: BTreeMap<String, String> = serde_json::from_str(l).unwrap();
                event.into_iter().next().unwrap()
            })
            .collect()
    }
}

/// What a run reported: each metric's newest value by name and labels,
/// and its progress messages in order.
#[derive(Default)]
pub(crate) struct Reported {
    metrics: Mutex<BTreeMap<String, i64>>,
    messages: Mutex<Vec<String>>,
}

impl datalib_etl::progress::ProgressSink for Reported {
    fn set_message(&self, msg: &str) {
        self.messages.lock().unwrap().push(msg.to_string());
    }
    fn metric(&self, name: &str, labels: &[(&str, &str)], value: i64) {
        let labels: Vec<String> = labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let key = format!("{name}{{{}}}", labels.join(","));
        self.metrics.lock().unwrap().insert(key, value);
    }
}

impl Reported {
    pub(crate) fn metric(&self, key: &str) -> Option<i64> {
        self.metrics.lock().unwrap().get(key).copied()
    }
    pub(crate) fn last_message(&self) -> String {
        self.messages
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default()
    }
}
