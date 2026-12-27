//! Edit history: `posts/edits_you_made_to_posts.json` and
//! `comments_and_reactions/your_comment_edits.json` hold a post's or a
//! comment's saved versions — the first at the moment it was posted, the
//! last the text it has now — and name neither the post nor the comment.
//! A version is tied to what it is a version of by its text: the most
//! alike post or comment made no later than it ([`tied`]).

use std::collections::BTreeMap;

use datalib_etl_chat_common::types::NormalizedChatItem;
use datalib_etl_render::blocks::{self, typed, Block};
use datalib_schema::problems::Problem;
use serde_json::Value;
use similar::TextDiff;

use crate::common::{
    chat_item, label_value, str_field, strip_mentions, ts_ms, unread_keys, unread_labels,
};
use crate::owner::Owner;
use crate::{ids, kinds};

/// How alike a version's text and a post's must be, as `similar`'s
/// ratio, to be its version. On a real export an earlier version scored
/// 0.95 and 0.999 against the text it became.
const MIN_RATIO: f32 = 0.6;

/// One saved version, as the edit file holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct Version {
    pub row_id: String,
    pub fbid: Option<String>,
    pub text: String,
    pub date_ms: Option<i64>,
    /// What render does not read of the record: a key, or a label with
    /// something in it, beside its `Text`.
    pub problems: Vec<Problem>,
}

impl Version {
    /// From an edit record's `label_values`: the `Text` entry. `None`
    /// for a record with none.
    pub fn from_record(row_id: &str, v: &Value) -> Option<Self> {
        let text = label_value(v, "Text").and_then(|lv| str_field(lv, "value"))?;
        Some(Self {
            row_id: row_id.to_string(),
            fbid: str_field(v, "fbid").map(str::to_string),
            text: text.to_string(),
            date_ms: ts_ms(v, "timestamp"),
            problems: unread_keys(v, &["fbid", "timestamp", "label_values", "media"], "")
                .into_iter()
                .chain(unread_labels(v, &["Text"]))
                .collect(),
        })
    }
}

/// What a version may belong to: a post or a comment by its row, its text
/// now, and when it was made.
pub struct Target {
    pub row_id: String,
    pub text: String,
    pub date_ms: Option<i64>,
}

/// One thing's versions, oldest first, and which target they are of.
#[derive(Debug, Clone, PartialEq)]
struct History {
    target: Option<usize>,
    versions: Vec<Version>,
}

/// What one saved version is a version of, and how it is shown.
#[derive(Debug, PartialEq)]
pub struct Tied {
    pub edit: String,
    /// The post or comment, by its row; for one the export no longer has,
    /// the last version of it.
    pub of: String,
    /// The first of the versions it is folded together with, above the
    /// text they became. None for the version that is the text now, and
    /// for the last one of something gone.
    pub fold: Option<String>,
}

pub fn tied(versions: Vec<Version>, targets: &[Target]) -> Vec<Tied> {
    let mut out = Vec::new();
    for History { target, versions } in histories(versions, targets) {
        let last = &versions.last().expect("a history has a version").row_id;
        let now = target.map(|i| (&targets[i].row_id, words(&targets[i].text)));
        let is_folded = |v: &&Version| match &now {
            Some((_, now)) => words(&v.text) != *now,
            None => v.row_id != *last,
        };
        let first = versions.iter().find(is_folded).map(|v| &v.row_id);
        out.extend(versions.iter().map(|v| Tied {
            edit: v.row_id.clone(),
            of: now.as_ref().map_or(last, |(row, _)| row).clone(),
            fold: first.filter(|_| is_folded(&v)).cloned(),
        }));
    }
    out
}

/// Text as a reader sees it. The export writes a mention with its markup
/// in one file and without it in another; the words are the same.
fn words(text: &str) -> String {
    strip_mentions(text).trim().to_string()
}

/// Every edit record, grouped into one history per thing edited and
/// tied to its target where one is alike enough. Versions sharing an
/// `fbid` are one thing's; a newer export gives none, so versions tied to
/// one target are too, and so are versions of something gone that read
/// alike.
fn histories(versions: Vec<Version>, targets: &[Target]) -> Vec<History> {
    let target_words: Vec<String> = targets.iter().map(|t| words(&t.text)).collect();
    let mut groups: BTreeMap<String, Vec<Version>> = BTreeMap::new();
    for v in versions {
        let key = v
            .fbid
            .clone()
            .unwrap_or_else(|| format!("row:{}", v.row_id));
        groups.entry(key).or_default().push(v);
    }
    let mut groups: Vec<Vec<Version>> = groups.into_values().collect();
    for group in &mut groups {
        group.sort_by_key(|v| v.date_ms);
    }
    groups.sort_by_key(|group| group[0].date_ms);
    let mut out: Vec<History> = Vec::new();
    for versions in groups {
        let target = versions
            .iter()
            .filter_map(|v| best_target(v, targets, &target_words))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i);
        let same = |h: &&mut History| {
            h.target == target && (target.is_some() || read_alike(&h.versions, &versions))
        };
        match out.iter_mut().find(same) {
            Some(history) => {
                history.versions.extend(versions);
                history.versions.sort_by_key(|v| v.date_ms);
            }
            None => out.push(History { target, versions }),
        }
    }
    out
}

/// Whether two runs of versions, neither with an `fbid` to say otherwise,
/// are of one text.
fn read_alike(earlier: &[Version], later: &[Version]) -> bool {
    let (Some(a), Some(b)) = (earlier.last(), later.first()) else {
        return false;
    };
    a.fbid.is_none() && b.fbid.is_none() && ratio(&words(&a.text), &words(&b.text)) >= MIN_RATIO
}

/// The two things the export keeps saved versions of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edited {
    Post,
    Comment,
}

/// A version as an item of its own: folded, where `fold` names the first
/// of its fold, or all there is to show of something gone.
pub fn version_item(
    v: &Version,
    of: Edited,
    fold: Option<&str>,
    owner: &Owner,
) -> NormalizedChatItem {
    let (entity_kind, kind_label, what) = match of {
        Edited::Post => (ids::KIND_POST_VERSION, kinds::FACEBOOK_POST_VERSION, "post"),
        Edited::Comment => (
            ids::KIND_COMMENT_VERSION,
            kinds::FACEBOOK_COMMENT_VERSION,
            "comment",
        ),
    };
    let mut text = typed(&strip_mentions(&v.text));
    if fold.is_none() {
        let gone = format!("The last saved version of a {what} the export no longer has.");
        text.push(Block::Para(vec![blocks::em(&gone)]));
    }
    let id = ids::version(&owner.source_id, entity_kind, &v.row_id, v.date_ms);
    NormalizedChatItem {
        kind_label: Some(kind_label),
        branch: fold.map(|f| format!("versions:{f}")).into_iter().collect(),
        problems: v.problems.clone(),
        ..chat_item(id, owner.author(), v.date_ms, text, Vec::new())
    }
}

fn best_target(v: &Version, targets: &[Target], target_words: &[String]) -> Option<(usize, f32)> {
    let version_words = words(&v.text);
    targets
        .iter()
        .enumerate()
        .filter(|(_, t)| match (t.date_ms, v.date_ms) {
            (Some(made), Some(saved)) => made <= saved,
            _ => true,
        })
        .map(|(i, _)| (i, ratio(&target_words[i], &version_words)))
        .filter(|(_, r)| *r >= MIN_RATIO)
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

fn ratio(a: &str, b: &str) -> f32 {
    if a == b {
        return 1.0;
    }
    TextDiff::from_chars(a, b).ratio()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(row: &str, fbid: Option<&str>, text: &str, ms: i64) -> Version {
        Version {
            row_id: row.to_string(),
            fbid: fbid.map(str::to_string),
            text: text.to_string(),
            date_ms: Some(ms),
            problems: Vec::new(),
        }
    }

    fn target(row: &str, text: &str, ms: i64) -> Target {
        Target {
            row_id: row.to_string(),
            text: text.to_string(),
            date_ms: Some(ms),
        }
    }

    /// Each version as `edit of what it is a version of, in the fold`.
    fn said(versions: Vec<Version>, targets: &[Target]) -> Vec<String> {
        let mut out: Vec<String> = tied(versions, targets)
            .into_iter()
            .map(|t| {
                format!(
                    "{} of {} in {}",
                    t.edit,
                    t.of,
                    t.fold.as_deref().unwrap_or("-")
                )
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn versions_go_to_the_most_alike_post_made_before_them() {
        let now = "Tea, Earl Grey, hot. ☕ Evening in Ten Forward.";
        let got = said(
            vec![
                version("e2", Some("9"), now, 1_013),
                version(
                    "e1",
                    Some("9"),
                    "Tea, Earl Grey, hot. Evening in Ten Forward",
                    1_000,
                ),
                version("e3", None, "Something nobody can place at all", 5_000),
            ],
            &[
                target("tea", now, 1_000),
                target("engage", "Engage.", 2_000),
            ],
        );
        assert_eq!(
            got,
            ["e1 of tea in e1", "e2 of tea in -", "e3 of e3 in -"],
            "the version it has now is not folded, and an edit of nothing in the \
             export is of itself"
        );
    }

    /// A newer export's edits carry no `fbid`, so each version came out as
    /// a history of its own: two folds over one post, and a document per
    /// version of a post gone.
    #[test]
    fn versions_with_no_fbid_are_grouped_by_what_they_are_versions_of() {
        let got = said(
            vec![
                version("b", None, "Tea, Earl Grey, hot. Evening in Ten Fwd.", 1_020),
                version("a", None, "Tea, Earl Grey, hot. Evening in Ten", 1_010),
                version("d", None, "Set a course for Risa, warp six.", 1_040),
                version("c", None, "Set a course for Risa, warp five", 1_030),
                version("e", None, "Shields up", 1_050),
            ],
            &[target(
                "tea",
                "Tea, Earl Grey, hot. Evening in Ten Forward.",
                1_000,
            )],
        );
        assert_eq!(
            got,
            [
                "a of tea in a",
                "b of tea in a",
                "c of d in c",
                "d of d in -",
                "e of e in -",
            ]
        );
    }

    /// A life event's words are its description, and an edit writes a
    /// mention with its markup where the post has it without: neither of
    /// two such edits is another version of it.
    #[test]
    fn a_mentions_markup_is_no_other_version() {
        let got = said(
            vec![
                version(
                    "e1",
                    Some("1"),
                    "A new ship, a new crew.\n\n@[170100000000003:2048:William Riker]",
                    100,
                ),
                version(
                    "e2",
                    Some("2"),
                    "A new ship, a new crew.\n\n2048:William Riker",
                    100,
                ),
            ],
            &[target(
                "r1",
                "A new ship, a new crew.\n\n2048:William Riker",
                100,
            )],
        );
        assert_eq!(got, ["e1 of r1 in -", "e2 of r1 in -"]);
    }

    #[test]
    fn a_post_made_after_the_version_cannot_be_its_target() {
        let got = said(
            vec![version("e", None, "Make it so.", 5_000)],
            &[target("r", "Make it so.", 10_000)],
        );
        assert_eq!(got, ["e of e in -"]);
    }
}
