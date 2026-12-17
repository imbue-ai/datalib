//! The Library tree as text, every level opened as `GET /library/children`
//! answers it, for a golden (`datalib-applet tree`): one node a line,
//! indented by depth, and under each place what opening it shows, the
//! threads, documents and photos `at:<place>` finds there, held or filed.
//! A link of *Home* is drawn with what it names and not opened, as `ls -l`
//! draws a symlink: a link to a folder holding it would open forever.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use anyhow::{Context, Result};
use datalib_core::repo::RepoError;
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_uri::Name;

use super::columns::Sources;
use super::library::{level_of, Child, Node};
use super::Index;

/// What each place's line is followed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contents {
    /// Every item in it, one a line, by kind and name, for a fixture.
    Named,
    /// How many items of each kind, on its own line, for a real library,
    /// whose mailbox would otherwise be a line per thread.
    Counted,
}

pub async fn text(s: &Index, config: &Sources, contents: Contents) -> Result<String> {
    let mut out = String::new();
    let top = level_of(s, config, Node::Top, true).await?;
    walk(s, config, top, 0, contents, &mut out).await?;
    Ok(out)
}

async fn walk(
    s: &Index,
    config: &Sources,
    level: Vec<Child>,
    depth: usize,
    contents: Contents,
    out: &mut String,
) -> Result<()> {
    let indent = "  ".repeat(depth);
    for child in level {
        writeln!(out, "{indent}{}", line(&child))?;
        let below = if child.has_children && child.target.is_none() {
            let node = Node::parse(Some(&child.name))
                .with_context(|| format!("{} names no node", child.name))?;
            level_of(s, config, node, true).await?
        } else {
            Vec::new()
        };
        if let Some(place) = place_uuid(&child) {
            let places_below: BTreeSet<String> = below.iter().filter_map(place_uuid).collect();
            let items = items_at(s, &place, &places_below).await?;
            write_items(out, &indent, &items, contents);
        }
        Box::pin(walk(s, config, below, depth + 1, contents, out)).await?;
    }
    Ok(())
}

/// `label  [kind]`, then what else the tree draws of it: that it is a
/// document, how many things are filed under a label, what a link names.
fn line(c: &Child) -> String {
    let kind = match (&c.kind, c.home, &c.target) {
        (_, true, Some(_)) => "link".to_string(),
        (_, true, None) => "folder".to_string(),
        (Some(k), _, _) => k.clone(),
        (None, _, _) if c.source.is_some() => "data".to_string(),
        (None, _, _) if c.group.is_some() => "group".to_string(),
        (None, _, _) if c.step.is_some() => "step".to_string(),
        (None, _, _) => match Name::parse(&c.name) {
            Some(Name::Applet { .. }) => "applet",
            _ => "area",
        }
        .to_string(),
    };
    let mut l = format!("{}  [{kind}]", c.label);
    if c.doc.is_some() {
        l.push_str(" · document");
    }
    if let Some(n) = &c.description {
        let _ = write!(l, " · {n} filed");
    }
    if let Some(t) = &c.target {
        let _ = write!(l, " → {t}");
    }
    if c.gone {
        l.push_str(" (gone)");
    }
    l
}

/// The uuid of a place of a source's tree; `None` for anything else the
/// tree draws (an area, a source's data, a group, a step, an applet, a
/// person's label, a folder or link of *Home*).
fn place_uuid(c: &Child) -> Option<String> {
    let is_place = c.kind.is_some() && !c.annotation_label && !c.home;
    match Name::parse(&c.name)? {
        Name::Node { id } if is_place => Some(id),
        _ => None,
    }
}

fn write_items(out: &mut String, indent: &str, items: &[(String, String)], contents: Contents) {
    match contents {
        Contents::Named => {
            for (kind, name) in items {
                let _ = writeln!(out, "{indent}  - {name}  ({kind})");
            }
        }
        Contents::Counted if !items.is_empty() => {
            let mut by_kind: BTreeMap<&str, usize> = BTreeMap::new();
            for (kind, _) in items {
                *by_kind.entry(kind).or_default() += 1;
            }
            let counts: Vec<String> = by_kind.iter().map(|(k, n)| format!("{n} {k}")).collect();
            let _ = writeln!(out, "{indent}  - {}", counts.join(", "));
        }
        Contents::Counted => {}
    }
}

/// What `at:<place>` finds, one item per thread, document or photo it
/// belongs to, as `(kind, name)` in order; the place's own document and
/// the places in it (`below`) are none. Two items may share a name: two
/// reviews of one place are two items.
async fn items_at(
    s: &Index,
    place: &str,
    below: &BTreeSet<String>,
) -> Result<Vec<(String, String)>> {
    let lookup = |e: RepoError| {
        e.into_anyhow()
            .context(format!("read what at:{place} finds"))
    };
    let found = s
        .repo
        .ordered_uuids(&parse_query(&format!("at:{place}")), &[], &[])
        .await
        .map_err(lookup)?
        .uuids;
    let rows = s.repo.rows_by_uuids(&found).await.map_err(lookup)?;
    let conversations: Vec<String> = rows
        .iter()
        .map(|r| r.document_uuid.clone().unwrap_or_else(|| r.uuid.clone()))
        .filter(|c| c != place && !below.contains(c))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let items = s.repo.rows_by_uuids(&conversations).await.map_err(lookup)?;
    let named: BTreeSet<String> = items.iter().map(|r| r.uuid.clone()).collect();
    let mut out: Vec<(String, String)> = items
        .into_iter()
        .map(|r| {
            let name = r
                .name
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "(no name)".to_string());
            (r.kind, name)
        })
        .collect();
    for missing in conversations.iter().filter(|c| !named.contains(*c)) {
        out.push(("(no row)".to_string(), missing.clone()));
    }
    out.sort();
    Ok(out)
}
