//! The render step of a source that makes every node it has on every run
//! ([`AllAtOnce`]): what it makes is all the store then holds.

use anyhow::{Context, Result};
use datalib_etl_render::all_at_once::AllAtOnce;
use datalib_etl_render::indexed_markdown::IndexedMarkdownStore;
use datalib_schema::render_cursor::RenderCursorRow;
use serde_json::Value;

use crate::render::{RenderReport, RenderSource};
use crate::render_diff::replace_all;

pub fn declared_params(source: &dyn AllAtOnce) -> Value {
    crate::organize::params_of(source.params(), source.version())
}

pub fn render(source: &dyn AllAtOnce, run: RenderSource) -> Result<RenderReport> {
    let RenderSource {
        name,
        provider,
        rendered_root,
        now,
        progress,
        ..
    } = run;
    let nodes = source
        .make(&progress)
        .with_context(|| format!("make {name}'s nodes"))?;
    let made = nodes.len();
    let docs = nodes.iter().filter(|n| n.row.is_document).count();
    let store = IndexedMarkdownStore::open(&rendered_root, provider)
        .map(|s| s.with_now(&now))
        .with_context(|| format!("open render store for {name}"))?;
    let removed = replace_all(&store, source.version(), nodes)?;
    let declared = declared_params(source).to_string();
    // Its row says when, so it is written only when it says more.
    if store.cursor()?.is_none_or(|c| c.params != declared) {
        let stamp = datalib_time::split_stamp(&now);
        store.write_cursor(&RenderCursorRow {
            source_id: name.clone(),
            // It is made from files, which no commit names.
            raw_commit: String::new(),
            params: declared,
            rendered_at_utc: stamp.utc,
            tz_offset: stamp.tz_offset,
        })?;
    }
    progress.metric("documents_rendered_total", &[], docs as i64);
    let summary = format!("render {name}: {docs} document(s), {removed} removed");
    RenderReport::of(store, &summary, docs, removed, made as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::organize::another_build_made;
    use datalib_etl::progress::Progress;
    use datalib_etl_render::node_parts::{DocumentFacts, NodeParts};
    use datalib_schema::datalib_nodes::DatalibNode;
    use datalib_schema::kinds::Kind;
    use datalib_schema::providers::Provider;

    struct Books(u32, &'static [&'static str]);

    impl AllAtOnce for Books {
        fn version(&self) -> u32 {
            self.0
        }
        fn params(&self) -> String {
            String::new()
        }
        fn make(&self, _: &Progress) -> Result<Vec<NodeParts>> {
            let book = |uuid: &&str| {
                let row = DatalibNode::builder()
                    .uuid(*uuid)
                    .kind(Kind::new("Book"))
                    .provider(Provider::Test)
                    .source_label("Test")
                    .words(*uuid)
                    .document_uuid(Some(uuid.to_string()))
                    .is_document(true)
                    .item_count(Some(1));
                Ok(NodeParts {
                    document: Some(DocumentFacts::default()),
                    ..NodeParts::built(row, "library", uuid)?
                })
            };
            self.1.iter().map(book).collect()
        }
    }

    fn run(source: &Books, root: &std::path::Path, now: &str) -> RenderReport {
        let run = RenderSource {
            now: now.into(),
            rendered_root: root.join("library/render_markdown"),
            ..crate::bridge::run_in(root)
        };
        render(source, run).unwrap()
    }

    /// What a run does not make goes, one that makes the same leaves the
    /// store at the version it had, and another build's is made again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_store_holds_what_the_last_run_made() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let both = run(
                &Books(1, &["hamlet", "moby"]),
                &root,
                "2369-04-15T00:00:00+00:00",
            );
            assert_eq!(
                (both.docs, both.removed, both.holdings.documents),
                (2, 0, 2)
            );

            let one = Books(1, &["hamlet"]);
            let left = run(&one, &root, "2369-04-16T00:00:00+00:00");
            assert_eq!(
                (left.docs, left.removed, left.holdings.documents),
                (1, 1, 1)
            );

            let same = run(&one, &root, "2369-04-17T00:00:00+00:00");
            assert_eq!(same.head, left.head, "nothing it holds changed");

            let tree = root.join("library/render_markdown");
            let another = |v| another_build_made(&tree, &declared_params(&Books(v, &[]))).unwrap();
            assert_eq!((another(1), another(2)), (false, true));
        })
        .await
        .unwrap();
    }
}
