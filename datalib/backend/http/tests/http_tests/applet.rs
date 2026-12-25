//! Tests that start real applet processes and bind loopback ports, so
//! they cannot be sandboxed: `//datalib/backend/http:applet_tests` runs
//! this module alone, outside the sandbox.

mod applet_endpoint;
mod applet_proxy;

use std::path::{Path, PathBuf};

use datalib_schema::providers::Provider;

fn applet_command() -> String {
    let bin = PathBuf::from(std::env::var("APPLET_BIN").expect("APPLET_BIN set by the BUILD rule"))
        .canonicalize()
        .expect("applet binary exists");
    format!("{} slack", bin.display())
}

fn seed_doc(tree: &Path, md: &str, channel: &str, msgs: &[(i64, &str, &str, &str)]) {
    use datalib_etl_render::grid_index::{RenderedDocument, RenderedNode};
    use datalib_etl_render::indexed_markdown::IndexedMarkdownStore;
    use datalib_schema::data_nodes::DataNodeRow;
    use datalib_schema::datalib_nodes::DatalibNode;
    use datalib_schema::kinds::{Kind, NodeKey};

    let mk = |uuid: String, index: Option<i64>, author: Option<&str>, text: &str, when: &str| {
        DatalibNode::builder()
            .uuid(uuid)
            .provider(Provider::Slack)
            .kind(if index.is_some() {
                datalib_schema::kinds::Kind::new("Slack Message")
            } else {
                datalib_schema::kinds::Kind::new("Slack Thread")
            })
            .source_label("Slack")
            .is_document(index.is_none())
            .item_count(Some(1))
            .created_at(Some(when.to_string()))
            .author(author.map(str::to_string))
            .words(text)
            .document_uuid(Some(md.to_string()))
            .build()
            .unwrap()
    };

    let first = msgs.first().expect("a thread has at least one message");
    let mut rows = vec![mk(md.to_string(), None, None, first.2, first.3)];
    for (index, author, text, when) in msgs {
        rows.push(mk(
            format!("{md}-m{index}"),
            Some(*index),
            Some(author),
            text,
            when,
        ));
    }

    // The thread sits under its channel, which is where the applet reads
    // the channel's name.
    let channel_uuid = format!("channel-{channel}");
    let channel_node = DataNodeRow::new(
        channel_uuid.as_str(),
        "slack",
        Kind::new("Slack Channel").found_by(NodeKey::Channel),
    )
    .named(Some(channel.to_string()));
    let mut thread = DataNodeRow::new(md, "slack", Kind::new("Slack Thread"));
    thread.parent_uuid = Some(channel_uuid);
    rows[0].set_node(&thread);
    for message in &mut rows[1..] {
        message.parent_uuid = Some(md.to_string());
    }
    let store =
        IndexedMarkdownStore::open(tree, datalib_schema::providers::Provider::Test).unwrap();
    store
        .put_nodes(vec![RenderedNode::new(
            channel_node,
            Provider::Slack,
            "Slack",
            "channels",
            1,
        )
        .into()])
        .unwrap();
    store
        .put_document(&RenderedDocument {
            heading: None,
            document_uuid: md.to_string(),
            source_id: "slack".into(),
            render_unit_key: None,
            render_version: 1,
            rows,
            sections: Vec::new(),
            front: Default::default(),
            edges: Vec::new(),
            contact: None,
            filings: Vec::new(),
            photos: Vec::new(),
            images: Vec::new(),
            problems: Vec::new(),
        })
        .unwrap();
    // The applet reads at HEAD, as the render step leaves it.
    store.commit("test").unwrap();
    store.close();
}
