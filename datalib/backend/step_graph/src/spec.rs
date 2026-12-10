//! A step as a config declares it ([`StepSpec`]), and the command it runs
//! ([`Command`]).

use std::collections::BTreeMap;

use crate::artifact::ArtifactPath;

use datalib_config::Verb;

pub type StepId = String;

/// The program a step runs, as its config entry says.
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// The entry's `params` subtree as JSON. Handed to the child in
    /// a file only its owner can read, never on argv: params carry
    /// tokens and device ids, and argv is visible to every user on
    /// the machine through `ps`.
    pub params: Option<String>,
    /// What its process may reach (`datalib_step_sandbox`).
    pub network: datalib_config::Network,
}

/// How a step runs, as far as its fingerprint is concerned.
pub trait Run {
    /// Appends what about running the step changes what it makes.
    fn fingerprint_material(&self, m: &mut String);
}

impl Run for Command {
    fn fingerprint_material(&self, m: &mut String) {
        for a in &self.argv {
            m.push_str(a);
            m.push('\u{2}');
        }
        m.push('\u{1}');
        m.push_str(self.params.as_deref().unwrap_or(""));
        m.push('\u{1}');
        for (k, v) in &self.env {
            m.push_str(k);
            m.push('=');
            m.push_str(v);
            m.push('\u{2}');
        }
    }
}

/// A step declaration.
#[derive(Debug, Clone)]
pub struct StepSpec<R = Command> {
    /// Identity, and the tree this step writes: `<data_root>/<id>/`.
    /// Unique across the config, which is what makes single-writer true
    /// by construction.
    pub id: StepId,
    /// The ids of the steps this one reads. Every entry must name a
    /// declared step; the loader refuses anything else.
    pub inputs: Vec<ArtifactPath>,
    /// Whether its `inputs` named anything as written. A pattern that
    /// matches no step leaves `inputs` empty, and the step is still a
    /// fan-in with nothing to read yet, not a source.
    pub inputs_written: bool,
    /// How to run it: a [`Command`] as the config writes it; the runner
    /// adds a way of its own for its tests.
    pub run: R,
    /// Optional author-declared version of the step's own behavior,
    /// for steps whose output can change without their command line
    /// changing — a renderer whose formatting was reworked, say. It
    /// feeds the fingerprint, so bumping it re-runs the step once.
    /// Most steps leave this `None`: `params` is already in the
    /// fingerprint.
    pub code_version: Option<String>,
    /// The verbs its program takes, from the program's `[[programs]]`
    /// entry (`docs/dev/step_protocol.md` § Verbs). Not in the
    /// fingerprint: it says which verbs the runner may append to the
    /// step's command, not what the step makes.
    pub verbs: std::collections::BTreeSet<Verb>,
    /// Whether a consumer may read this step's output *while it is still
    /// being written* — P2 in
    /// `datalib/backend/dag/README.md` § "What a sink owes its consumers".
    ///
    /// Default `false`, and deliberately so: most sinks cannot, and the
    /// failure when they cannot is a consumer acting on a torn read rather
    /// than anything that looks like an error. A step earns this by having
    /// a sink that can hand out a stable view under a live writer — a
    /// doltlite store does, an index rewritten in place does not.
    ///
    /// Not in `fingerprint_material`: it changes when a consumer may run,
    /// never what this step produces, so flipping it should not re-run
    /// anything.
    pub streams_output: bool,
    /// Whether this step reads its inputs at a pinned commit. One that does
    /// not — it reads files off disk — must not overlap with a writer of
    /// what it reads, in either order. Not in the fingerprint, for the same
    /// reason as `streams_output`.
    pub reads_pinned: bool,
    /// Whether it starts only once nothing upstream of it is running or
    /// about to (`start = "after_inputs_settle"`): it reads every streaming
    /// producer as one that does not stream. Not in the fingerprint either.
    pub waits_for_settled_inputs: bool,
    /// The named locks it holds while it runs (`supervisor::locks`);
    /// `None` for the default one its shape gives it. Not in the
    /// fingerprint: it changes when the step may run, not what it makes.
    pub locks: Option<Vec<(String, datalib_config::locks::Hold)>>,
    /// The `[[groups]]` entry its id's first part names, when one does.
    /// Labels what the step reports; the runner does nothing else with it.
    pub group: Option<String>,
}

impl<R: Run> StepSpec<R> {
    /// Everything about this step except the *contents* of what it
    /// reads, as the bytes its fingerprint is taken over: its id (which
    /// is also the tree it writes), the step ids it declares as inputs —
    /// since editing an `inputs =` line changes what the step is — its
    /// code version, and how it runs ([`Run::fingerprint_material`]).
    pub fn fingerprint_material(&self) -> String {
        let mut m = String::new();
        m.push_str(&self.id);
        m.push('\u{1}');
        for i in &self.inputs {
            m.push_str(i.as_str());
            m.push('\u{2}');
        }
        m.push('\u{1}');
        m.push_str(self.code_version.as_deref().unwrap_or(""));
        m.push('\u{1}');
        self.run.fingerprint_material(&mut m);
        m
    }
}

impl<R> StepSpec<R> {
    pub fn new(id: impl Into<String>, run: R) -> Self {
        Self {
            id: id.into(),
            inputs: Vec::new(),
            inputs_written: false,
            run,
            code_version: None,
            verbs: std::collections::BTreeSet::new(),
            streams_output: false,
            reads_pinned: true,
            waits_for_settled_inputs: false,
            locks: None,
            group: None,
        }
    }

    /// Whether its real input is outside the graph (a download, an
    /// import): it declared no inputs at all.
    pub fn is_source(&self) -> bool {
        self.inputs.is_empty() && !self.inputs_written
    }

    /// The one tree this step writes, which is its id. Panics only on
    /// an id that never passed the loader's validation.
    pub fn output(&self) -> ArtifactPath {
        ArtifactPath::parse(&self.id).expect("step id is a valid artifact path")
    }

    pub fn code_version(mut self, v: impl Into<String>) -> Self {
        self.code_version = Some(v.into());
        self
    }

    /// Declare that this step's output can be read while it is being
    /// written, so consumers may be dispatched on its checkpoints.
    pub fn streams_output(mut self) -> Self {
        self.streams_output = true;
        self
    }

    /// Whether its program takes `verb`.
    pub fn takes(&self, verb: Verb) -> bool {
        self.verbs.contains(&verb)
    }

    pub fn input(mut self, id: &str) -> Self {
        self.inputs
            .push(ArtifactPath::parse(id).expect("input step id"));
        self
    }

    /// The same step, run another way: the runner turns a config's
    /// [`Command`] into its own run type.
    pub fn map_run<S>(self, f: impl FnOnce(R) -> S) -> StepSpec<S> {
        StepSpec {
            id: self.id,
            inputs: self.inputs,
            inputs_written: self.inputs_written,
            run: f(self.run),
            code_version: self.code_version,
            verbs: self.verbs,
            streams_output: self.streams_output,
            reads_pinned: self.reads_pinned,
            waits_for_settled_inputs: self.waits_for_settled_inputs,
            locks: self.locks,
            group: self.group,
        }
    }
}
