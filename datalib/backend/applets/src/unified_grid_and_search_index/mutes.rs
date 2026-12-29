//! What the search reads of the problems a person muted, which are what is
//! filed in the Annotations app's label for them
//! (`annotations/README.md` §"Muting a problem"): which rows `muted:`
//! keeps, and which to mark.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use datalib_annotations::read::AnnotationsReader;
use datalib_annotations::schema::annotations::AnnotationRow;
use datalib_annotations::Role;
use datalib_columns::{Chip, ChipKind};
use datalib_decision::DecidedHow;
use datalib_unified_grid_and_search_index::query::ParsedQuery;
use datalib_unified_grid_and_search_index::search::SearchRow;

/// The mutes, by the problem's node, as of one commit of the Annotations
/// app's store: none, at no commit, where there is no store.
#[derive(Default)]
struct Muted {
    commit: String,
    by_node: HashMap<String, AnnotationRow>,
}

async fn read(root: &Path) -> Result<Muted, String> {
    let failed = |e: anyhow::Error| format!("could not read which problems are muted: {e:#}");
    let Some(reader) = AnnotationsReader::open(root).await.map_err(failed)? else {
        return Ok(Muted::default());
    };
    let commit = reader.commit().to_string();
    let filed = reader.filed_in(Role::Muted).await;
    reader.close().await;
    let by_node = filed
        .map_err(failed)?
        .into_iter()
        .filter_map(|row| match datalib_uri::Name::parse(&row.target) {
            Some(datalib_uri::Name::Node { id }) => Some((id, row)),
            _ => None,
        })
        .collect();
    Ok(Muted { commit, by_node })
}

/// `parsed` with the muted problems its `muted:` terms read, and the key
/// its results are cached under: a search after a mute is a new search.
pub async fn with_muted(
    root: &Path,
    q: &str,
    parsed: ParsedQuery,
) -> Result<(ParsedQuery, String), String> {
    if !parsed.asks_muted() {
        return Ok((parsed, q.to_string()));
    }
    let muted = read(root).await?;
    let key = format!("{q}\u{1f}muted={}", muted.commit);
    let nodes: Vec<String> = muted.by_node.into_keys().collect();
    Ok((parsed.with_muted(&nodes), key))
}

/// Says of each problem among `rows` whether a person muted it.
pub async fn mark(root: &Path, rows: &mut [SearchRow]) -> Result<(), String> {
    if rows.iter().all(|r| r.severity.is_none()) {
        return Ok(());
    }
    let muted = read(root).await?.by_node;
    for row in rows.iter_mut().filter(|r| r.severity.is_some()) {
        let mute = muted.get(&row.uuid);
        row.muted = Some(mute.map_or("no", |_| "yes").to_string());
        row.muted_chip = mute.map(chip).into_iter().collect();
    }
    Ok(())
}

/// Which of `uuids` a person muted.
pub async fn among(root: &Path, uuids: &[&str]) -> Result<HashSet<String>, String> {
    if uuids.is_empty() {
        return Ok(HashSet::new());
    }
    let muted = read(root).await?.by_node;
    Ok(uuids
        .iter()
        .filter(|u| muted.contains_key(**u))
        .map(|u| u.to_string())
        .collect())
}

/// A muted row's chip: who muted it and when, on hover.
fn chip(mute: &AnnotationRow) -> Chip {
    let who = match (mute.decision.decided_how, mute.decision.agent.as_deref()) {
        (DecidedHow::Agent, Some(agent)) => format!("the agent {agent}, and you said Yes,"),
        (DecidedHow::Agent, None) => "an agent, and you said Yes,".to_string(),
        (DecidedHow::Manual, _) => "you".to_string(),
    };
    let when = datalib_time::join_stamp(&mute.decision.decided_at_utc, Some(&mute.tz_offset));
    Chip {
        kind: ChipKind::Metric,
        text: "MUTED".into(),
        title: format!(
            "Muted by {who} at {when}: it counts toward nothing until it changes or is unmuted"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{groups, index_over, search};
    use super::super::Index;
    use super::*;
    use datalib_annotations::{LabelRef, Proposals, Store};

    /// Mutes, or unmutes, as the app does: through the Annotations app.
    async fn mute(root: &Path, problem: &str, muted: bool) {
        let store = Store::open(root).await.unwrap();
        let label = LabelRef {
            role: Some(Role::Muted),
            ..Default::default()
        };
        let target = datalib_uri::Name::node(problem).write();
        let applies = muted.then_some(true);
        let changed = store.file(&[target], &label, applies, &[]).await;
        assert_eq!(changed.unwrap().unwrap(), 1);
        store.close().await;
    }

    /// Each group's count, by the values of the columns it is grouped by.
    async fn counted(s: &Index, q: &str, by: &str) -> Vec<(Vec<String>, u64)> {
        let answer = groups(s, q, by).await;
        assert!(answer.errors.is_empty(), "{:?}", answer.errors);
        assert!(answer.refused.is_empty(), "{:?}", answer.refused);
        assert!(!answer.truncated);
        answer
            .groups
            .into_iter()
            .map(|g| (g.values.into_iter().flatten().collect(), g.count))
            .collect()
    }

    /// A number beside a source or a step is the groups of one search, and
    /// a double-click on it runs that search for the one source or step
    /// (`ui/src/cards/problems.ts`): the two are the same problems, muted
    /// ones left out of both.
    #[tokio::test]
    async fn every_count_is_the_problems_its_search_lists() {
        let root = tempfile::tempdir().unwrap();
        datalib_search_fixture::copy_grid_index(root.path());
        let s = index_over(root.path()).await;
        let listed = search(&s, "kind:Problem muted:no", None, 1_000, None).await;
        assert!(listed.total > 5, "the fixture has problems to count");
        // One in no document said nothing, and two in one chat each listed
        // what is above the chat twice.
        for row in &listed.rows {
            assert!(!row.snippet.is_empty(), "no message: {row:?}");
            let above: HashSet<&str> = row.above.iter().map(|n| n.uuid.as_str()).collect();
            assert_eq!(above.len(), row.above.len(), "twice above: {row:?}");
        }
        let muted = listed.rows[0].clone();
        mute(root.path(), &muted.uuid, true).await;

        for (by, key) in [
            ("source_ref,severity", "source"),
            ("step_id,severity", "step"),
        ] {
            let counts = counted(&s, "kind:Problem muted:no", by).await;
            assert_eq!(
                counts.iter().map(|(_, n)| n).sum::<u64>(),
                listed.total - 1,
                "every problem has a {key}"
            );
            for (values, count) in counts {
                let [of, severity] = &values[..] else {
                    panic!("a problem without its {key} or severity: {values:?}");
                };
                let q = format!("kind:Problem {key}:{of} muted:no severity:{severity}");
                let list = search(&s, &q, None, 1_000, None).await;
                assert_eq!(list.total, count, "{q}");
                assert!(list.rows.iter().all(|r| r.uuid != muted.uuid), "{q}");
            }
        }
        drop(root);
    }

    #[tokio::test]
    async fn a_muted_problem_stays_marked_and_muted_terms_keep_or_leave_it() {
        let root = tempfile::tempdir().unwrap();
        datalib_search_fixture::copy_grid_index(root.path());
        let s = index_over(root.path()).await;
        let store = datalib_annotations::store_path(root.path());
        let found = |q: &'static str| {
            let s = s.clone();
            async move { search(&s, q, None, 1_000, None).await }
        };
        let all = found("kind:Problem").await;
        assert!(all.rows.iter().all(|r| r.muted.as_deref() == Some("no")));
        assert_eq!(found("muted:yes").await.total, 0);
        assert!(!store.exists(), "reading made the store");

        let in_document = all.rows.iter().find(|r| r.document_uuid.is_some()).unwrap();
        mute(root.path(), &in_document.uuid, true).await;
        let marked = found("kind:Problem").await;
        assert_eq!(marked.total, all.total, "a muted problem is still listed");
        let only = found("muted:yes").await;
        assert_eq!(only.total, 1);
        assert_eq!(only.rows[0].uuid, in_document.uuid);
        let chip = &only.rows[0].muted_chip[0];
        assert!(chip.title.starts_with("Muted by you at "), "{}", chip.title);
        assert_eq!(found("kind:Problem muted:no").await.total, all.total - 1);
        assert_eq!(found("kind:Problem -muted:yes").await.total, all.total - 1);
        let documents = found("is:document").await.total;
        assert_eq!(found("is:document muted:no").await.total, documents);
        assert!(!found("muted:sometimes").await.refused.is_empty());

        let document = in_document.document_uuid.clone().unwrap();
        let banner = s.repo.document_problems(&document).await.unwrap();
        assert!(banner.iter().any(|p| p.uuid == in_document.uuid));
        let uuids: Vec<&str> = banner.iter().map(|p| p.uuid.as_str()).collect();
        let muted = among(root.path(), &uuids).await.unwrap();
        assert_eq!(muted, HashSet::from([in_document.uuid.clone()]));

        mute(root.path(), &in_document.uuid, false).await;
        assert_eq!(found("muted:yes").await.total, 0);
    }

    /// An agent's mute is a suggestion: it takes nothing off a count until
    /// a person says Yes.
    #[tokio::test]
    async fn an_agents_mute_waits_for_a_person() {
        let root = tempfile::tempdir().unwrap();
        datalib_search_fixture::copy_grid_index(root.path());
        let s = index_over(root.path()).await;
        let all = search(&s, "kind:Problem", None, 1, None).await;
        let problem = all.rows[0].uuid.clone();
        let store = Store::open(root.path()).await.unwrap();
        let batch: Proposals = serde_json::from_value(serde_json::json!({
            "agent": "tng-curator",
            "annotations": [{
                "target": datalib_uri::Name::node(&problem).write(),
                "kind": "filing",
                "role": "muted",
            }],
        }))
        .unwrap();
        assert_eq!(store.propose(&batch).await.unwrap().unwrap().written, 1);
        assert_eq!(search(&s, "muted:yes", None, 1, None).await.total, 0);

        let waiting = store.suggestions().await.unwrap();
        let uuids = [waiting[0].annotation_uuid.clone()];
        assert_eq!(store.review(&uuids, true).await.unwrap().unwrap(), 1);
        store.close().await;
        let muted = search(&s, "muted:yes", None, 1, None).await;
        assert_eq!(muted.rows[0].uuid, problem);
        let title = &muted.rows[0].muted_chip[0].title;
        assert!(
            title.starts_with("Muted by the agent tng-curator, "),
            "{title}"
        );
    }
}
