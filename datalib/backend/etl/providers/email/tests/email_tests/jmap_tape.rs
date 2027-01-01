//! A JMAP account as upstream holds it at one moment, and the playback
//! answers a download of it can ask for. Each request is keyed on its
//! exact bytes, built by `api::method_request` as the provider builds it,
//! and a later write to the same request replaces the answer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use datalib_etl_email::ingest::api;
use datalib_etl_email::ingest::session::Session;
use datalib_etl_web::http::{HttpRequest, HttpResponse, HttpService};
use datalib_etl_web::synthesize::{json_response, write_fixture};
use serde_json::{json, Value};

pub const HOST: &str = "jmap.example.test";
pub const ACCOUNT: &str = "A1";

#[derive(Clone)]
pub struct Email {
    pub mailboxes: Vec<String>,
    pub thread: String,
    pub flagged: bool,
    pub seen: bool,
    pub muted: bool,
    pub preview: String,
}

#[derive(Clone)]
pub struct Account {
    pub mailbox_state: String,
    pub email_state: String,
    pub mailboxes: BTreeMap<String, String>,
    pub emails: BTreeMap<String, Email>,
}

impl Account {
    /// Mailboxes as `(id, name)`, emails as `(id, the mailboxes it is
    /// filed under)`, each email its own thread `T<id>`.
    pub fn new(mailboxes: &[(&str, &str)], emails: &[(&str, &[&str])]) -> Self {
        Self {
            mailbox_state: "mbox-1".into(),
            email_state: "email-1".into(),
            mailboxes: mailboxes
                .iter()
                .map(|(id, name)| (id.to_string(), name.to_string()))
                .collect(),
            emails: emails
                .iter()
                .map(|(id, filed)| {
                    let email = Email {
                        mailboxes: filed.iter().map(|m| m.to_string()).collect(),
                        thread: format!("T{id}"),
                        flagged: false,
                        seen: true,
                        muted: false,
                        preview: format!("Preview of log {id}"),
                    };
                    (id.to_string(), email)
                })
                .collect(),
        }
    }

    pub fn ids(&self) -> Vec<String> {
        self.emails.keys().cloned().collect()
    }

    fn email(&self, id: &str) -> Option<Value> {
        let e = self.emails.get(id)?;
        let filed: serde_json::Map<String, Value> = e
            .mailboxes
            .iter()
            .map(|m| (m.clone(), Value::Bool(true)))
            .collect();
        let mut keywords = json!({});
        if e.seen {
            keywords["$seen"] = json!(true);
        }
        if e.flagged {
            keywords["$flagged"] = json!(true);
        }
        if e.muted {
            keywords["$muted"] = json!(true);
        }
        Some(json!({
            "id": id,
            "blobId": format!("B{id}"),
            "threadId": e.thread,
            "mailboxIds": filed,
            "keywords": keywords,
            "from": [{ "name": "Data", "email": "data@enterprise.starfleet" }],
            "subject": format!("Stardate log {id}"),
            "sentAt": null,
            "messageId": [format!("{id}@enterprise.starfleet")],
            "attachments": [],
            "receivedAt": "2026-09-01T10:00:00Z",
            "size": 256,
            "hasAttachment": false,
            "preview": e.preview,
        }))
    }
}

pub fn status(code: u16) -> HttpResponse {
    HttpResponse {
        status: code,
        headers: BTreeMap::new(),
        body: b"{}".to_vec(),
        duration_ms: 0,
    }
}

fn eml(id: &str) -> HttpResponse {
    let body = format!(
        "Message-ID: <{id}@enterprise.starfleet>\r\n\
         Date: Tue, 1 Sep 2026 10:00:00 +0000\r\n\
         From: data@enterprise.starfleet\r\n\
         Subject: Stardate log {id}\r\n\
         \r\n\
         body of {id}\r\n",
    );
    eml_answer(body.into_bytes())
}

/// A `.eml` download as Fastmail answers it: typed `text/plain`, though
/// the request asked for `message/rfc822`.
pub fn eml_answer(body: Vec<u8>) -> HttpResponse {
    HttpResponse {
        status: 200,
        headers: [(
            "content-type".to_string(),
            "text/plain; charset=utf-8".to_string(),
        )]
        .into(),
        body,
        duration_ms: 0,
    }
}

pub struct Tape {
    out: PathBuf,
    session: Session,
    /// Ids per `Email/query` answer, whatever limit the request names: a
    /// server may return fewer than it was asked for.
    pub query_page: usize,
}

impl Tape {
    /// A server whose session states no limits.
    pub fn new(out: &Path) -> Self {
        Self::with_session(out, json!({}))
    }

    /// A server whose session states `maxObjectsInGet`, and lets a client
    /// have four requests out at once.
    pub fn with_max_objects_in_get(out: &Path, max: usize) -> Self {
        let core = json!({ "maxObjectsInGet": max, "maxConcurrentRequests": 4 });
        Self::with_session(
            out,
            json!({ "capabilities": { "urn:ietf:params:jmap:core": core } }),
        )
    }

    fn with_session(out: &Path, extra: Value) -> Self {
        let mut session_json = json!({
            "apiUrl": "https://jmap.example.test/jmap/api/",
            "downloadUrl": "https://jmap.example.test/jmap/download/{accountId}/{blobId}/{name}?type={type}",
            "uploadUrl": "https://jmap.example.test/jmap/upload/{accountId}/",
            "username": "t@example.test",
            "primaryAccounts": { "urn:ietf:params:jmap:mail": ACCOUNT },
            "accounts": { ACCOUNT: { "name": "t@example.test", "isPersonal": true } },
        });
        for (key, value) in extra.as_object().expect("an object") {
            session_json[key] = value.clone();
        }
        write_fixture(
            out,
            &HttpRequest::get(
                HttpService::Jmap,
                format!("https://{HOST}/.well-known/jmap"),
            ),
            &json_response(&session_json),
        )
        .expect("write the session fixture");
        Self {
            out: out.to_path_buf(),
            session: Session::from_value(session_json).expect("parse the fixture session"),
            query_page: 500,
        }
    }

    fn answer(&self, method: &str, args: Value, response: &HttpResponse) {
        let req = api::method_request(&self.session, method, args).expect("build the request");
        write_fixture(&self.out, &req, response).expect("write fixture");
    }

    pub fn call(&self, method: &str, args: Value, result: Value) {
        let body = json!({ "methodResponses": [[method, result, "a"]] });
        self.answer(method, args, &json_response(&body));
    }

    pub fn refuse(&self, method: &str, args: Value, code: u16) {
        self.answer(method, args, &status(code));
    }

    /// A JMAP method-level error, as `cannotCalculateChanges` arrives.
    pub fn method_error(&self, method: &str, args: Value, kind: &str) {
        let body = json!({ "methodResponses": [["error", { "type": kind }, "a"]] });
        self.answer(method, args, &json_response(&body));
    }

    /// Everything a run finds when upstream is `a` and has not moved
    /// since the states `a` names: the full mailbox list, the unfiltered
    /// `Email/query` pages, the state, both `/changes` saying nothing
    /// changed, one `Email/get` of every email, and every `.eml`.
    pub fn serve(&self, a: &Account) {
        self.call(
            "Mailbox/get",
            mailbox_get_args(None),
            json!({ "state": a.mailbox_state, "list": mailbox_list(a, None) }),
        );
        self.mailbox_changes(a, &a.mailbox_state, &[], &[]);
        self.email_changes(&a.email_state, &[], &[], &[], &a.email_state, false);
        self.gets(a, &[]);
        self.query(a, &[]);
        let ids = a.ids();
        self.gets(a, &ids.iter().map(String::as_str).collect::<Vec<_>>());
        for id in &ids {
            self.blob(id, eml(id));
        }
    }

    /// As [`Tape::serve`], with the states an earlier run stored, which
    /// are `a`'s, too old for either `/changes` to replay: the run lists
    /// the account again.
    pub fn serve_aged_out(&self, a: &Account) {
        self.serve(a);
        let expired = "cannotCalculateChanges";
        self.method_error("Mailbox/changes", changes_args(&a.mailbox_state), expired);
        self.method_error("Email/changes", changes_args(&a.email_state), expired);
    }

    /// The `Email/query` pages for `a`'s emails under `in_mailboxes`, or
    /// for all of them.
    pub fn query(&self, a: &Account, in_mailboxes: &[&str]) {
        let ids: Vec<&String> = a
            .emails
            .iter()
            .filter(|(_, e)| {
                in_mailboxes.is_empty()
                    || e.mailboxes
                        .iter()
                        .any(|m| in_mailboxes.contains(&m.as_str()))
            })
            .map(|(id, _)| id)
            .collect();
        let pages: Vec<&[&String]> = if ids.is_empty() {
            vec![&[]]
        } else {
            ids.chunks(self.query_page).collect()
        };
        let mut position = 0;
        for page in pages {
            self.call(
                "Email/query",
                query_args(position, in_mailboxes),
                json!({ "ids": page, "queryState": "q-1", "total": ids.len() }),
            );
            position += page.len();
        }
    }

    /// The walk of the whole account a label filter keeps the thread
    /// index with: the unfiltered `Email/query` pages, and an `Email/get`
    /// of each page's `threadId`s.
    pub fn index(&self, a: &Account) {
        self.query(a, &[]);
        let ids = a.ids();
        for page in ids.chunks(self.query_page) {
            for chunk in page.chunks(250) {
                let list: Vec<Value> = chunk
                    .iter()
                    .map(|id| json!({ "id": id, "threadId": a.emails[id].thread }))
                    .collect();
                self.call(
                    "Email/get",
                    json!({ "accountId": ACCOUNT, "ids": chunk, "properties": ["threadId"] }),
                    json!({ "state": a.email_state, "list": list, "notFound": [] }),
                );
            }
        }
    }

    /// One `Email/get` of exactly `ids`, whole or only what can have
    /// changed: the ones `a` has in `list`, the rest in `notFound`.
    pub fn gets(&self, a: &Account, ids: &[&str]) {
        let list: Vec<Value> = ids.iter().filter_map(|id| a.email(id)).collect();
        let not_found: Vec<&&str> = ids
            .iter()
            .filter(|id| !a.emails.contains_key(**id))
            .collect();
        self.call(
            "Email/get",
            email_get_args(ids),
            json!({ "state": a.email_state, "list": list, "notFound": not_found }),
        );
        let filings: Vec<Value> = list
            .iter()
            .map(|e| {
                json!({
                    "id": e["id"], "threadId": e["threadId"],
                    "mailboxIds": e["mailboxIds"], "keywords": e["keywords"],
                })
            })
            .collect();
        self.call(
            "Email/get",
            filing_get_args(ids),
            json!({ "state": a.email_state, "list": filings, "notFound": not_found }),
        );
    }

    pub fn email_changes(
        &self,
        since: &str,
        created: &[&str],
        updated: &[&str],
        destroyed: &[&str],
        new_state: &str,
        has_more: bool,
    ) {
        self.call(
            "Email/changes",
            changes_args(since),
            json!({
                "created": created, "updated": updated, "destroyed": destroyed,
                "newState": new_state, "hasMoreChanges": has_more,
            }),
        );
    }

    /// `Mailbox/changes` from `since` to `a`'s state, and the
    /// `Mailbox/get` of what it names as changed.
    pub fn mailbox_changes(&self, a: &Account, since: &str, changed: &[&str], destroyed: &[&str]) {
        self.call(
            "Mailbox/changes",
            changes_args(since),
            json!({
                "created": [], "updated": changed, "destroyed": destroyed,
                "newState": a.mailbox_state, "hasMoreChanges": false,
            }),
        );
        if !changed.is_empty() {
            self.call(
                "Mailbox/get",
                mailbox_get_args(Some(changed)),
                json!({ "state": a.mailbox_state, "list": mailbox_list(a, Some(changed)) }),
            );
        }
    }

    pub fn blob(&self, email_id: &str, response: HttpResponse) {
        let url = self.session.download_url_for(
            ACCOUNT,
            &format!("B{email_id}"),
            "message.eml",
            "message/rfc822",
        );
        write_fixture(
            &self.out,
            &HttpRequest::get(HttpService::Jmap, url),
            &response,
        )
        .expect("write a blob fixture");
    }
}

fn mailbox_list(a: &Account, only: Option<&[&str]>) -> Vec<Value> {
    a.mailboxes
        .iter()
        .filter(|(id, _)| only.is_none_or(|only| only.contains(&id.as_str())))
        .map(|(id, name)| json!({ "id": id, "name": name, "parentId": null }))
        .collect()
}

pub fn mailbox_get_args(ids: Option<&[&str]>) -> Value {
    json!({ "accountId": ACCOUNT, "ids": ids })
}

pub fn changes_args(since: &str) -> Value {
    json!({ "accountId": ACCOUNT, "sinceState": since, "maxChanges": 5000 })
}

pub fn query_args(position: usize, in_mailboxes: &[&str]) -> Value {
    let mut args = json!({
        "accountId": ACCOUNT,
        "sort": [{ "property": "receivedAt", "isAscending": false }],
        "limit": 5000,
        "position": position,
        "calculateTotal": true,
    });
    match in_mailboxes {
        [] => {}
        [one] => args["filter"] = json!({ "inMailbox": one }),
        many => {
            let conditions: Vec<Value> = many.iter().map(|m| json!({ "inMailbox": m })).collect();
            args["filter"] = json!({ "operator": "OR", "conditions": conditions });
        }
    }
    args
}

pub fn email_get_args(ids: &[&str]) -> Value {
    json!({
        "accountId": ACCOUNT,
        "ids": ids,
        "properties": [
            "id", "blobId", "threadId", "mailboxIds", "keywords", "from",
            "subject", "sentAt", "receivedAt", "size", "messageId",
            "hasAttachment", "attachments", "preview",
        ],
    })
}

/// The `Email/get` of emails the store holds: only what can have changed.
pub fn filing_get_args(ids: &[&str]) -> Value {
    json!({
        "accountId": ACCOUNT,
        "ids": ids,
        "properties": ["id", "threadId", "mailboxIds", "keywords"],
    })
}
