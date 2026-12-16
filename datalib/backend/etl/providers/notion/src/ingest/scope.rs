//! Which pages a roots-mode run mirrors, and which `tree` rows it keeps:
//! those whose chain of parents in the tree reaches a root, and what
//! sits above them. Decided here over values; the run reads the tree,
//! fetches what this names and deletes what it does not keep.

use std::collections::{HashMap, HashSet};

use super::db::TreeRow;
use super::schema_raw::TreeKind;

/// The pages of `tree` under one of `roots`, a root page included: a
/// child page at any depth, a database's rows and what hangs off them,
/// a page inside a block of a page. A chain that leaves the tree, or
/// loops, ends without reaching a root.
pub fn pages_under(tree: &HashMap<String, TreeRow>, roots: &HashSet<String>) -> HashSet<String> {
    let reach = reach_of_each(tree, roots);
    tree.iter()
        .filter(|(id, row)| is_page(row) && reach[id.as_str()] == Reach::Root)
        .map(|(id, _)| id.clone())
        .collect()
}

/// The ids a roots-mode store keeps in `tree`, `listed_pages` and
/// `tree_bookkeeping`; the rest are pages and what they sit in that the
/// search listed from elsewhere in the workspace. Kept: every row under
/// a root; every row whose chain of parents stops at one not placed yet,
/// which may turn out to be under a root; the roots and the ids of
/// `also`; and every parent above any of those, placed or still owed.
pub fn kept(
    tree: &HashMap<String, TreeRow>,
    roots: &HashSet<String>,
    also: &HashSet<String>,
) -> HashSet<String> {
    let reach = reach_of_each(tree, roots);
    let undecided = reach
        .iter()
        .filter(|(_, r)| **r != Reach::Outside)
        .map(|(id, _)| *id);
    let mut keep: HashSet<String> = HashSet::new();
    let starts = undecided
        .chain(roots.iter().map(String::as_str))
        .chain(also.iter().map(String::as_str));
    for start in starts {
        let mut at = Some(start);
        while let Some(id) = at {
            if !keep.insert(id.to_string()) {
                break;
            }
            at = tree.get(id).and_then(parent_of);
        }
    }
    keep
}

/// Whether a `tree` row is a page, mirrored or not. A body's link can
/// name a block or a database too, and Notion refuses either as a page.
pub fn is_page(row: &TreeRow) -> bool {
    matches!(
        row.kind,
        Some(TreeKind::Page) | Some(TreeKind::UnmirroredPage)
    )
}

/// Where a row's chain of parents ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// At a root.
    Root,
    /// At a parent the tree has no row for yet.
    Unplaced,
    /// At the top of the workspace, at a parent Notion would not show, or
    /// in a loop.
    Outside,
}

fn reach_of_each<'a>(
    tree: &'a HashMap<String, TreeRow>,
    roots: &HashSet<String>,
) -> HashMap<&'a str, Reach> {
    let mut known: HashMap<&'a str, Reach> = HashMap::new();
    for id in tree.keys() {
        reach(id, tree, roots, &mut known);
    }
    known
}

fn reach<'a>(
    start: &'a str,
    tree: &'a HashMap<String, TreeRow>,
    roots: &HashSet<String>,
    known: &mut HashMap<&'a str, Reach>,
) {
    let mut chain: Vec<&'a str> = Vec::new();
    let mut seen: HashSet<&'a str> = HashSet::new();
    let mut at = Some(start);
    let answer = loop {
        let Some(id) = at else {
            break Reach::Outside;
        };
        if let Some(&k) = known.get(id) {
            break k;
        }
        if roots.contains(id) {
            break Reach::Root;
        }
        let Some((id, row)) = tree.get_key_value(id) else {
            break Reach::Unplaced;
        };
        let id = id.as_str();
        if !seen.insert(id) {
            break Reach::Outside;
        }
        chain.push(id);
        at = parent_of(row);
    };
    for id in chain {
        known.insert(id, answer);
    }
    known.insert(start, answer);
}

fn parent_of(row: &TreeRow) -> Option<&str> {
    match row.parent_type.as_deref() {
        Some("workspace") | None => None,
        Some(_) => row.parent_id.as_deref(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use TreeKind::{Block, Database, Page, UnmirroredPage};

    fn tree(rows: &[(&str, TreeKind, Option<&str>)]) -> HashMap<String, TreeRow> {
        rows.iter()
            .map(|(id, kind, parent)| {
                let row = TreeRow {
                    kind: Some(*kind),
                    title: None,
                    parent_type: Some(match parent {
                        Some(_) => "page_id".to_string(),
                        None => "workspace".to_string(),
                    }),
                    parent_id: parent.map(String::from),
                    created_time: None,
                };
                (id.to_string(), row)
            })
            .collect()
    }

    fn under(t: &HashMap<String, TreeRow>, roots: &[&str]) -> Vec<String> {
        let roots: HashSet<String> = roots.iter().map(|r| r.to_string()).collect();
        let mut out: Vec<String> = pages_under(t, &roots).into_iter().collect();
        out.sort();
        out
    }

    /// The case that sent this in: a database pasted as a root mirrored
    /// nothing, though its rows and their sub-pages are what was wanted.
    #[test]
    fn a_database_root_brings_its_rows_and_what_hangs_off_them() {
        let t = tree(&[
            ("missions", Database, None),
            ("away-team", UnmirroredPage, Some("missions")),
            ("debrief", UnmirroredPage, Some("away-team")),
            ("crew", Database, None),
            ("picard", UnmirroredPage, Some("crew")),
        ]);
        assert_eq!(under(&t, &["missions"]), ["away-team", "debrief"]);
    }

    /// A child page is found by its parent, whatever the root's body
    /// says, at any depth, and through a block (a toggle, a column) and a
    /// database inside a page; mirrored or not yet.
    #[test]
    fn a_page_root_brings_every_page_under_it() {
        let t = tree(&[
            ("bridge", Page, None),
            ("ops", Page, Some("bridge")),
            ("toggle", Block, Some("bridge")),
            ("column", Block, Some("toggle")),
            ("helm", UnmirroredPage, Some("column")),
            ("logs", Database, Some("ops")),
            ("stardate-1", UnmirroredPage, Some("logs")),
            ("sickbay", UnmirroredPage, None),
        ]);
        assert_eq!(
            under(&t, &["bridge"]),
            ["bridge", "helm", "ops", "stardate-1"]
        );
    }

    /// A parent the credential cannot see ends the chain, and so does a
    /// loop, rather than spinning.
    #[test]
    fn a_chain_that_leaves_the_tree_or_loops_reaches_nothing() {
        let t = tree(&[
            ("orphan", UnmirroredPage, Some("unseen")),
            ("a", Page, Some("b")),
            ("b", Page, Some("a")),
            ("loose-block", Block, None),
            ("in-loose", UnmirroredPage, Some("loose-block")),
        ]);
        assert!(under(&t, &["bridge"]).is_empty());
        assert_eq!(under(&t, &["a"]), ["a", "b"]);
    }

    /// One answer per chain is shared, so siblings deep under one root
    /// and pages outside it are told apart in one pass.
    #[test]
    fn siblings_share_the_answer_for_their_chain() {
        let t = tree(&[
            ("root", Page, None),
            ("mid", Page, Some("root")),
            ("leaf-1", UnmirroredPage, Some("mid")),
            ("leaf-2", UnmirroredPage, Some("mid")),
            ("other", Page, None),
            ("other-leaf", UnmirroredPage, Some("other")),
        ]);
        assert_eq!(under(&t, &["mid"]), ["leaf-1", "leaf-2", "mid"]);
    }

    fn keep(t: &HashMap<String, TreeRow>, roots: &[&str], also: &[&str]) -> Vec<String> {
        let set = |ids: &[&str]| ids.iter().map(|r| r.to_string()).collect::<HashSet<_>>();
        let mut out: Vec<String> = kept(t, &set(roots), &set(also)).into_iter().collect();
        out.sort();
        out
    }

    /// The case that sent this in: a source rooted at one page kept the
    /// title of every page edited anywhere in the workspace. A row of a
    /// database outside the root goes with its database; what is under
    /// the root stays, and so does the page above it, which its path
    /// names.
    #[test]
    fn what_the_search_listed_from_outside_the_roots_is_not_kept() {
        let t = tree(&[
            ("enterprise", UnmirroredPage, None),
            ("bridge", Page, Some("enterprise")),
            ("toggle", Block, Some("bridge")),
            ("ready-room", UnmirroredPage, Some("toggle")),
            ("crew", Database, None),
            ("picard", UnmirroredPage, Some("crew")),
            ("ten-forward", UnmirroredPage, Some("enterprise")),
        ]);
        assert_eq!(
            keep(&t, &["bridge"], &[]),
            ["bridge", "enterprise", "ready-room", "toggle"]
        );
    }

    /// A page whose parent has not been fetched yet, because the run
    /// stopped or the fetch failed, may sit under a root: it stays, and
    /// so does the parent's id, which is still owed.
    #[test]
    fn a_chain_not_placed_to_its_top_is_kept() {
        let t = tree(&[
            ("bridge", Page, None),
            ("stardate", UnmirroredPage, Some("logs")),
            ("holodeck", UnmirroredPage, Some("program")),
            ("program", Block, Some("arch")),
        ]);
        assert_eq!(
            keep(&t, &["bridge"], &[]),
            ["arch", "bridge", "holodeck", "logs", "program", "stardate"]
        );
    }

    /// A page the store holds stays where it sits, a page that left the
    /// roots and one a root links among them, as does a link the tree
    /// placed as no page, so none of them is asked for again. What hangs
    /// under them does not.
    #[test]
    fn what_the_store_holds_or_a_root_links_is_kept_with_its_parents() {
        let t = tree(&[
            ("bridge", Page, None),
            ("deck-ten", UnmirroredPage, None),
            ("sickbay", Page, Some("deck-ten")),
            ("chart", UnmirroredPage, Some("sickbay")),
            ("crew", Database, None),
            ("picard", UnmirroredPage, Some("crew")),
        ]);
        assert_eq!(
            keep(&t, &["bridge"], &["sickbay", "crew"]),
            ["bridge", "crew", "deck-ten", "sickbay"]
        );
    }

    /// A loop outside the roots ends rather than spinning, and goes; a
    /// root the tree has no row for yet is kept, for the run to ask for.
    #[test]
    fn a_loop_outside_the_roots_goes_and_an_unplaced_root_stays() {
        let t = tree(&[("a", Page, Some("b")), ("b", Page, Some("a"))]);
        assert_eq!(keep(&t, &["bridge"], &[]), ["bridge"]);
    }
}
