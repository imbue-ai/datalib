//! What the bookmarks store an older build kept (`home/README.md`)
//! becomes in this one: each folder a label inside the label *Bookmarks*,
//! each link a filing of what it named. Over values alone; `Store::open`
//! reads the old store and writes what this returns, once.

use std::collections::{BTreeMap, HashSet, VecDeque};

use datalib_home::Entry;

use crate::schema::labels::LabelRow;
use crate::{label_name, target_name};

/// A label's longest name, in characters (`label_name`).
const MAX_LABEL: usize = 64;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// A label per folder, a folder before the folders in it. Each keeps
    /// its folder's uuid, so a link or a pin naming the folder
    /// (`datalib:node/<uuid>`) names the label.
    pub labels: Vec<NewLabel>,
    /// A filing per link whose slot holds none yet.
    pub filings: Vec<NewFiling>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NewLabel {
    pub label_uuid: String,
    pub name: String,
    pub parent_uuid: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NewFiling {
    pub target: String,
    pub label_uuid: String,
    /// The link's name: what its target was called when it was made.
    pub shown_as: String,
}

/// `entries` as labels inside `bookmarks` and filings under them.
/// `labels` is every label the store holds and `filed` every
/// (target, label) that holds a filing. A folder whose parent is missing,
/// or that is above itself, goes directly inside `bookmarks`. An error
/// names an entry that cannot be kept.
pub fn plan(
    entries: &[Entry],
    labels: &[LabelRow],
    filed: &HashSet<(String, String)>,
    bookmarks: &str,
) -> Result<Plan, String> {
    let mut plan = Plan::default();
    let folders: BTreeMap<&str, &Entry> = entries
        .iter()
        .filter(|e| e.target.is_none())
        .map(|e| (e.uuid.as_str(), e))
        .collect();
    if let Some(taken) = labels.iter().find(|l| folders.contains_key(&*l.label_uuid)) {
        return Err(format!(
            "the folder {} of the bookmarks store has the uuid of the label {:?}",
            taken.label_uuid, taken.name
        ));
    }

    let mut names: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    for l in labels {
        if let Some(parent) = &l.parent_uuid {
            names
                .entry(parent.clone())
                .or_default()
                .insert(l.name.to_lowercase());
        }
    }
    let mut inside: BTreeMap<&str, Vec<&Entry>> = BTreeMap::new();
    for f in folders.values() {
        if let Some(parent) = f.parent_uuid.as_deref() {
            inside.entry(parent).or_default().push(f);
        }
    }
    let mut placed: HashSet<&str> = HashSet::new();
    let mut waiting: VecDeque<(&Entry, &str)> = folders
        .values()
        .filter(|f| f.parent_uuid.is_none())
        .map(|f| (*f, bookmarks))
        .collect();
    loop {
        while let Some((folder, parent)) = waiting.pop_front() {
            if !placed.insert(&folder.uuid) {
                continue;
            }
            let siblings = names.entry(parent.to_string()).or_default();
            let name = free_name(siblings, &folder.name);
            siblings.insert(name.to_lowercase());
            plan.labels.push(NewLabel {
                label_uuid: folder.uuid.clone(),
                name,
                parent_uuid: parent.to_string(),
            });
            for f in inside.get(&*folder.uuid).into_iter().flatten() {
                waiting.push_back((f, &folder.uuid));
            }
        }
        match folders.values().find(|f| !placed.contains(&*f.uuid)) {
            Some(unreached) => waiting.push_back((unreached, bookmarks)),
            None => break,
        }
    }

    let mut taken = filed.clone();
    for link in entries {
        let Some(raw) = &link.target else { continue };
        let Some(target) = target_name(raw) else {
            return Err(format!(
                "the link {:?} of the bookmarks store names {raw:?}, which is no `datalib:` name",
                link.name
            ));
        };
        let label = match link.parent_uuid.as_deref() {
            Some(p) if folders.contains_key(p) => p,
            _ => bookmarks,
        };
        if taken.insert((target.clone(), label.to_string())) {
            plan.filings.push(NewFiling {
                target,
                label_uuid: label.to_string(),
                shown_as: link.name.clone(),
            });
        }
    }
    Ok(plan)
}

/// `raw` as a label's name no sibling has: cut to a label's length, and
/// numbered when a sibling is called the same whatever the case.
fn free_name(siblings: &HashSet<String>, raw: &str) -> String {
    let clean: String = raw.chars().filter(|c| !c.is_control()).collect();
    let base = label_name(&clean.chars().take(MAX_LABEL).collect::<String>())
        .unwrap_or_else(|| "Folder".to_string());
    std::iter::once(base.clone())
        .chain((2..).map(|n| {
            let tail = format!(" {n}");
            let kept: String = base.chars().take(MAX_LABEL - tail.len()).collect();
            format!("{}{tail}", kept.trim_end())
        }))
        .find(|name| !siblings.contains(&name.to_lowercase()))
        .expect("one of endlessly many names is free")
}
