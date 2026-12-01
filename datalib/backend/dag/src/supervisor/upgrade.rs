//! Which steps the prepare pass runs with `--prepare` each time the loop
//! starts (`dag/README.md` §"Upgrading a root"): every step whose program
//! takes the verb, to make what it wrote usable. The runner knows nothing
//! of any store or of when a program changed; each step's program is
//! responsible for its own (`step_protocol.md` § Verbs).

use std::path::Path;

use crate::graph::Graph;
use crate::step::StepId;

/// The steps a prepare pass runs with `--prepare`, producers before what
/// reads them, so a render's `--prepare` runs after its raw store has
/// been brought up to date.
pub fn steps_to_prepare(graph: &Graph) -> Vec<StepId> {
    graph
        .topo
        .iter()
        .map(|&i| &graph.steps[i])
        .filter(|spec| spec.takes(datalib_config::Verb::Prepare))
        .map(|spec| spec.id.clone())
        .collect()
}

/// What a `datalib-pipeline` verb says as it exits with the upgrade not
/// over: the steps the prepare pass marked `needs_rerun` that have not run
/// since, and the command that runs them. `None` when there are none.
pub fn unfinished(data_root: &Path, owed: &[StepId]) -> Option<String> {
    let root = data_root.to_string_lossy();
    let argv = ["datalib-pipeline", "sync", root.as_ref()]
        .into_iter()
        .chain(owed.iter().map(String::as_str));
    let command = shlex::try_join(argv).ok().filter(|_| !owed.is_empty())?;
    let (steps, what) = match owed {
        [one] => (one.clone(), "what it wrote"),
        _ => (owed.join(", "), "what they wrote"),
    };
    Some(format!(
        "the upgrade is not finished: {steps} must run again before this version reads \
         {what}. To finish it, run:\n  {command}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unfinished_upgrade_names_the_sync_that_finishes_it() {
        let root = Path::new("/data/my library");
        assert_eq!(unfinished(root, &[]), None);
        assert_eq!(
            unfinished(root, &["gmail/render_markdown".into()]).unwrap(),
            "the upgrade is not finished: gmail/render_markdown must run again before this \
             version reads what it wrote. To finish it, run:\n  \
             datalib-pipeline sync '/data/my library' gmail/render_markdown"
        );
        let two = unfinished(
            root,
            &["a/render_markdown".into(), "b/render_markdown".into()],
        );
        assert!(two.unwrap().ends_with(
            "what they wrote. To finish it, run:\n  \
                 datalib-pipeline sync '/data/my library' a/render_markdown b/render_markdown"
        ));
    }
    use crate::step::{StepOutcome, StepRun, StepSpec};

    fn step(id: &str, inputs: &[&str], migrates: bool) -> StepSpec {
        let mut spec = StepSpec::new(
            id,
            StepRun::in_process(|_| async { Ok(StepOutcome::default()) }),
        );
        for i in inputs {
            spec = spec.input(i);
        }
        if migrates {
            spec.verbs.insert(datalib_config::Verb::Prepare);
        }
        spec
    }

    /// Only steps that take the verb are run with it, and a reader after
    /// what it reads.
    #[test]
    fn a_pass_prepares_the_steps_that_take_the_verb_in_graph_order() {
        let graph = Graph::build(vec![
            step("mail/render_markdown", &["mail/ingest"], true),
            step("custom/out", &["mail/ingest"], false),
            step("mail/ingest", &[], true),
        ])
        .unwrap();
        assert_eq!(
            steps_to_prepare(&graph),
            ["mail/ingest", "mail/render_markdown"]
        );
    }
}
