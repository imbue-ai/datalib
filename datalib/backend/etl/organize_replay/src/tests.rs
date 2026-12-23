//! Each source on a few made-up rows: after every change the store is the
//! one a run from nothing makes, and the tree is the one a person expects.

use std::collections::BTreeSet;

use datalib_etl::doltlite_raw;
use datalib_sql::{test_sql_id, Sql};
use sqlx::SqlitePool;

use super::*;

struct World {
    dir: tempfile::TempDir,
    args: Args,
    raw: SqlitePool,
}

impl World {
    async fn new(kind: &str, ddl: Vec<String>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("entities.doltlite_db");
        let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
        let args = ["organize_replay", "--kind", kind, "--source-id", "tng"];
        let rest = ["--commits", "-", "--work", "-", "--raw"];
        let args = args.into_iter().chain(rest).map(str::to_string);
        let raw_path = raw.display().to_string();
        World {
            args: Args {
                work: dir.path().join("work"),
                ..Args::parse_from(args.chain([raw_path]))
            },
            raw: doltlite_raw::open(&raw, &ddl).await.unwrap(),
            dir,
        }
    }

    /// Commit `statements`, organize, and list what is in the tree, each
    /// node as `kind name < parent` and each filing as `name @ place`.
    async fn after(&self, statements: &[&str]) -> BTreeSet<String> {
        for s in statements {
            Sql::dynamic(test_sql_id!(), s)
                .raw()
                .execute(&self.raw)
                .await
                .unwrap_or_else(|e| panic!("{s}: {e}"));
        }
        doltlite_raw::commit_run(&self.raw, "change").await.unwrap();
        let commit = doltlite_raw::head_commit(&self.raw).await.unwrap().unwrap();
        let store = self.dir.path().join("organized/tng/store");
        let fresh = store_of(&self.args, "fresh").unwrap();
        std::fs::create_dir_all(store.parent().unwrap()).unwrap();
        for path in [&store, &fresh] {
            let report = organize(&self.args, &commit, path, Limits::default())
                .await
                .unwrap();
            assert_eq!(report.failed, 0);
        }
        let source = source(&self.args).unwrap();
        assert_eq!(
            contents(&store, &source).await.unwrap(),
            contents(&fresh, &source).await.unwrap()
        );
        let (file, nodes, filings) = match keeps_documents(&source) {
            true => (path_for(&store), "datalib_nodes", "node_filings"),
            false => (store, "nodes", "filings"),
        };
        let reader = doltlite_raw::open_reader(&file, None).await.unwrap();
        let reader = reader.unwrap();
        let text = format!(
            "SELECT n.kind || ' ' || coalesce(n.name, n.upstream_id) || \
                    CASE WHEN n.parent_uuid IS NULL THEN '' ELSE ' < ' || coalesce(p.name, 'nothing held') END \
               FROM {nodes} n LEFT JOIN {nodes} p ON p.uuid = n.parent_uuid \
              UNION ALL \
             SELECT n.name || ' @ ' || coalesce(p.name, 'nothing held') \
               FROM {filings} f JOIN {nodes} n ON n.uuid = f.node_uuid \
               LEFT JOIN {nodes} p ON p.uuid = f.under_uuid"
        );
        let tree = Sql::dynamic(test_sql_id!(), &text).query_scalar();
        let tree: Vec<String> = tree.fetch_all(reader.pool()).await.unwrap();
        reader.close().await;
        tree.into_iter().collect()
    }
}

fn set(lines: &[&str]) -> BTreeSet<String> {
    lines.iter().map(|l| l.to_string()).collect()
}

#[tokio::test]
async fn a_label_put_on_an_email_files_its_thread() {
    let ddl = datalib_etl_email::ingest::schema_raw::full_ddl();
    let w = World::new("email", ddl).await;
    let at_first = w
        .after(&[
            r#"INSERT INTO accounts (id, payload) VALUES ('a', '{"name":"picard@enterprise.test"}')"#,
            r#"INSERT INTO mailboxes (id, account_id, payload) VALUES
                ('in', 'a', '{"id":"in","name":"Inbox"}'),
                ('log', 'a', '{"id":"log","name":"Logs"}')"#,
            r#"INSERT INTO emails (id, account_id, thread_id, received_at, subject, from_json) VALUES
                ('e1', 'a', 't1', '2366-01-02T03:04:05Z', 'Tea', '[{"email":"riker@enterprise.test"}]'),
                ('e2', 'a', 't1', '2366-01-03T03:04:05Z', 'Re: Tea', '[{"email":"picard@enterprise.test"}]')"#,
            "INSERT INTO email_mailboxes (id, email_id, mailbox_id) VALUES ('1', 'e1', 'in')",
        ])
        .await;
    let nodes = [
        "Email Account picard@enterprise.test",
        "Email e1 < Tea",
        "Email e2 < Tea",
        "Email Thread Tea < picard@enterprise.test",
        "Email Label Inbox < picard@enterprise.test",
        "Email Label Logs < picard@enterprise.test",
    ];
    let with = |more: &[&str]| set(&[&nodes[..], more].concat());
    assert_eq!(at_first, with(&["Tea @ Inbox"]));

    let labelled = w
        .after(&[
            "INSERT INTO email_mailboxes (id, email_id, mailbox_id) VALUES ('2', 'e2', 'log')",
        ])
        .await;
    assert_eq!(labelled, with(&["Tea @ Inbox", "Tea @ Logs"]));

    let archived = w
        .after(&["DELETE FROM email_mailboxes WHERE id = '1'"])
        .await;
    assert_eq!(archived, with(&["Tea @ Logs"]));

    let renamed = w
        .after(&[
            r#"UPDATE mailboxes SET payload = '{"id":"log","name":"Captain"}' WHERE id = 'log'"#,
        ])
        .await;
    assert!(renamed.contains("Tea @ Captain"), "{renamed:#?}");
    assert!(!renamed.iter().any(|l| l.contains("Logs")), "{renamed:#?}");

    let gone = w
        .after(&["DELETE FROM emails", "DELETE FROM email_mailboxes"])
        .await;
    assert!(!gone.iter().any(|l| l.contains("Tea")), "{gone:#?}");
}

#[tokio::test]
async fn a_slack_thread_outlives_its_root_and_follows_a_rename() {
    let ddl = datalib_etl_slack::ingest::schema_raw::full_ddl();
    let w = World::new("slack", ddl).await;
    let message = |ts: &str, root: &str, said: &str| {
        format!(
            "INSERT INTO messages (id, team_id, channel_id, ts, thread_key, is_top_level, user_id, payload) \
             VALUES ('T1#C1#{ts}', 'T1', 'C1', '{ts}', 'T1#C1#{root}', {}, 'U1', \
                     '{{\"ts\":\"{ts}\",\"user\":\"U1\",\"text\":\"{said}\"}}')",
            u8::from(ts == root)
        )
    };
    let at_first = w
        .after(&[
            r#"INSERT INTO workspaces (id, payload) VALUES
                ('T1', '{"team_id":"T1","team":"Enterprise","user_id":"U2"}')"#,
            r#"INSERT INTO users (id, team_id, payload) VALUES
                ('U1', 'T1', '{"id":"U1","name":"data","real_name":"Data"}')"#,
            r#"INSERT INTO channels (id, name, is_dm, payload) VALUES ('C1', 'bridge', 0, '{}')"#,
            &message("100.000000", "100.000000", "Sensors for <@U1>"),
            &message("101.000000", "100.000000", "On it"),
        ])
        .await;
    assert!(
        at_first.contains("Slack Channel bridge < Enterprise"),
        "{at_first:#?}"
    );
    assert!(
        at_first.contains("Slack Thread Sensors for @Data < bridge"),
        "{at_first:#?}"
    );
    assert_eq!(
        at_first
            .iter()
            .filter(|l| l.ends_with("< Sensors for @Data"))
            .count(),
        2
    );

    let renamed = w
        .after(&[r#"UPDATE users SET payload = '{"id":"U1","name":"data","real_name":"Lore"}'"#])
        .await;
    assert!(
        renamed.contains("Slack Thread Sensors for @Lore < bridge"),
        "{renamed:#?}"
    );

    let rootless = w
        .after(&["DELETE FROM messages WHERE id = 'T1#C1#100.000000'"])
        .await;
    assert!(
        rootless.contains("Slack Thread On it < bridge"),
        "{rootless:#?}"
    );
    assert_eq!(
        rootless.iter().filter(|l| l.ends_with("< On it")).count(),
        1
    );

    let dm = w.after(&["UPDATE channels SET is_dm = 1"]).await;
    assert!(
        dm.iter()
            .any(|l| l.starts_with("Slack DM") && l.ends_with("< DMs")),
        "{dm:#?}"
    );

    let empty = w.after(&["DELETE FROM messages"]).await;
    assert!(
        !empty
            .iter()
            .any(|l| l.contains("DM") || l.contains("Thread")),
        "{empty:#?}"
    );
}

#[tokio::test]
async fn a_moved_note_takes_its_folders_with_it() {
    let ddl = datalib_etl_markdown::ingest::schema_raw::full_ddl();
    let w = World::new("markdown", ddl).await;
    let at_first = w
        .after(&[
            "INSERT INTO markdown_files (id, blake3, size_bytes, text) VALUES \
              ('ship/deck/log.md', 'x', 1, '# Log'), ('ship/crew.md', 'x', 1, '# Crew')",
        ])
        .await;
    assert!(
        at_first.iter().any(|l| l.ends_with("deck < ship")),
        "{at_first:#?}"
    );
    assert!(
        at_first.iter().any(|l| l.ends_with("< deck")),
        "{at_first:#?}"
    );

    let moved = w
        .after(&["UPDATE markdown_files SET id = 'planet/log.md' WHERE id = 'ship/deck/log.md'"])
        .await;
    assert!(!moved.iter().any(|l| l.contains("deck")), "{moved:#?}");
    assert!(moved.iter().any(|l| l.ends_with("< planet")), "{moved:#?}");

    let gone = w.after(&["DELETE FROM markdown_files"]).await;
    assert_eq!(gone, set(&[]));
}

#[tokio::test]
async fn a_subagent_is_named_after_a_session_that_comes_later() {
    let ddl = datalib_etl_claude_code::ingest::schema_raw::full_ddl();
    let w = World::new("claude_code", ddl).await;
    let transcript = |id: &str, agent: &str, title: &str| {
        format!(
            "INSERT INTO transcripts (id, session_id, rel_path, payload) VALUES ('{id}', 's1', '{id}', \
              '{{\"session_id\":\"s1\",{agent}\"cwd\":\"/ship\",\"title\":\"{title}\",\
                \"started_at\":\"2366-01-02T03:04:05Z\"}}')"
        )
    };
    let early = w
        .after(&[
            &transcript("s1#a1", "\"agent_id\":\"a1\",", "Scan"),
            r#"INSERT INTO records (id, transcript_id, payload) VALUES ('r1', 's1#a1',
                '{"type":"user","uuid":"r1","timestamp":"2366-01-02T03:04:05Z",
                  "message":{"role":"user","content":"Scan the nebula"}}')"#,
        ])
        .await;
    assert!(
        early
            .iter()
            .any(|l| l.starts_with("Claude Code Session Scan — subagent <")),
        "{early:#?}"
    );
    assert!(
        early.iter().any(|l| l.ends_with("< Scan — subagent")),
        "{early:#?}"
    );

    let late = w.after(&[&transcript("s1", "", "Nebula")]).await;
    let name = "Scan — subagent of Nebula";
    assert!(
        late.contains(&format!("Claude Code Session {name} < Nebula")),
        "{late:#?}"
    );
    assert!(
        late.iter().any(|l| l.ends_with(&format!("< {name}"))),
        "{late:#?}"
    );

    let alone = w
        .after(&["DELETE FROM transcripts WHERE id = 's1#a1'"])
        .await;
    assert!(
        alone
            .iter()
            .any(|l| l.starts_with("Claude Code Session Nebula <")),
        "{alone:#?}"
    );
    assert!(!alone.iter().any(|l| l.contains("subagent")), "{alone:#?}");
}

#[tokio::test]
async fn an_event_moves_between_calendars() {
    let ddl = datalib_etl_calendar::ingest::schema_raw::full_ddl();
    let w = World::new("calendar", ddl).await;
    let ics = r#"{"ics":"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:poker\r\nDTSTAMP:20660102T030405Z\r\nDTSTART:20660102T190000Z\r\nSUMMARY:Poker\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"}"#;
    let insert = |id: &str, calendar: &str| {
        format!(
            "INSERT INTO ics_objects (id, calendar_id, uid, payload) \
             VALUES ('{id}', '{calendar}', 'poker', '{ics}')"
        )
    };
    let at_first = w
        .after(&[
            "INSERT INTO accounts (id, method) VALUES ('a', 'caldav')",
            "INSERT INTO calendars (id, account_id, display_name) VALUES \
              ('one', 'a', 'Duty'), ('two', 'a', 'Leisure')",
            &insert("o1", "one"),
        ])
        .await;
    assert!(
        at_first.iter().any(|l| l.ends_with("Poker < Duty")),
        "{at_first:#?}"
    );

    let both = w.after(&[&insert("o2", "two")]).await;
    assert!(both.contains("Poker @ Leisure"), "{both:#?}");

    let moved = w.after(&["DELETE FROM ics_objects WHERE id = 'o1'"]).await;
    assert!(
        moved.iter().any(|l| l.ends_with("Poker < Leisure")),
        "{moved:#?}"
    );
    assert!(!moved.iter().any(|l| l.contains(" @ ")), "{moved:#?}");
}

#[tokio::test]
async fn a_day_goes_with_its_last_entry() {
    let ddl = datalib_etl_baby_connect::ingest::schema_raw::full_ddl();
    let w = World::new("baby_connect", ddl).await;
    let at_first = w
        .after(&[
            r#"INSERT INTO kids (id, payload) VALUES ('11', '{"Id":11,"Name":"Wesley"}')"#,
            r#"INSERT INTO entries (id, payload) VALUES
                ('1', '{"Id":1,"Kid":11,"Pdt":481012,"Utm":210,"Cat":352}'),
                ('2', '{"Id":2,"Kid":11,"Pdt":481013,"Utm":905,"Cat":2600}')"#,
        ])
        .await;
    let days = |tree: &BTreeSet<String>| tree.iter().filter(|l| l.ends_with("< Wesley")).count();
    assert_eq!(days(&at_first), 2, "{at_first:#?}");

    let corrected = w
        .after(&[
            r#"UPDATE entries SET payload = '{"Id":2,"Kid":11,"Pdt":481012,"Utm":905,"Cat":2600}'
                WHERE id = '2'"#,
        ])
        .await;
    assert_eq!(days(&corrected), 1, "{corrected:#?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_discord_channel_is_a_place_while_a_message_is_in_it() {
    use datalib_etl_discord::ingest::schema_raw::{full_ddl, message_key};
    let w = World::new("discord", full_ddl()).await;
    let message = |channel: &str, id: u64| {
        format!(
            "INSERT INTO messages (id, channel_id, payload) VALUES ('{}', '{channel}', \
              '{{\"id\":\"{id}\",\"content\":\"Engage\",\"author\":{{\"id\":\"5\",\"username\":\"picard\"}}}}')",
            message_key(channel, id)
        )
    };
    let at_first = w
        .after(&[
            r#"INSERT INTO guilds (id, payload) VALUES ('9', '{"id":"9","name":"Enterprise"}')"#,
            r#"INSERT INTO channels (id, payload) VALUES
                ('7', '{"id":"7","type":0,"guild_id":"9","name":"bridge"}'),
                ('8', '{"id":"8","type":11,"guild_id":"9","parent_id":"7","name":"warp"}')"#,
            &message("8", 175928847299117063),
        ])
        .await;
    assert!(
        at_first.contains("Discord Channel bridge < Enterprise"),
        "{at_first:#?}"
    );
    assert!(
        at_first.contains("Discord Chat warp < bridge"),
        "{at_first:#?}"
    );

    let renamed = w
        .after(&[r#"UPDATE channels SET payload = '{"id":"7","type":0,"guild_id":"9","name":"ops"}' WHERE id = '7'"#])
        .await;
    assert!(renamed.contains("Discord Chat warp < ops"), "{renamed:#?}");

    let gone = w.after(&["DELETE FROM messages"]).await;
    assert_eq!(gone, set(&[]));
}
