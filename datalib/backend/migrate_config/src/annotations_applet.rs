//! A config that runs the contacts app or the grid applet and has no
//! Annotations app (`datalib_annotations`). The Annotations app holds
//! what both used to keep themselves: the labels on contacts and
//! senders, and the bookmarks the grid applet kept under the Library
//! tree. So a library with either needs it: it is added in the group of
//! the contacts app, or of the grid applet where there is no contacts
//! app, at the end of the file. Every comment and key the file holds
//! survives. A config with neither is left alone.

use anyhow::{Context as _, Result};
use serde::Deserialize;

const CONTACTS: &str = "datalib_contacts";
const GRID: &str = "unified_grid_and_search_index";
const ANNOTATIONS: &str = "datalib_annotations";

#[derive(Deserialize)]
struct View {
    #[serde(default)]
    applets: Vec<Applet>,
}

#[derive(Deserialize)]
struct Applet {
    id: String,
    #[serde(default)]
    group: Option<String>,
}

/// The group the Annotations app joins, when the config has none: the
/// contacts app's, else the grid applet's.
fn group_to_join(text: &str) -> Result<Option<String>> {
    let view: View = toml::from_str(text).context("parse the config")?;
    if view.applets.iter().any(|a| a.id == ANNOTATIONS) {
        return Ok(None);
    }
    let group_of = |id: &str| {
        view.applets
            .iter()
            .find(|a| a.id == id)
            .map(|a| a.group.clone().unwrap_or_default())
    };
    Ok(group_of(CONTACTS).or_else(|| group_of(GRID)))
}

pub fn is_retired(text: &str) -> Result<bool> {
    Ok(group_to_join(text)?.is_some())
}

pub fn rewrite(text: &str) -> Result<String> {
    let Some(group) = group_to_join(text)? else {
        return Ok(text.to_string());
    };
    let group = if group.is_empty() {
        String::new()
    } else {
        format!("group = {}\n", quote(&group))
    };
    Ok(format!(
        "{}\n\n# The Annotations app: labels, stars, thumbs and comments on anything, the \
         contacts' labels\n# and your bookmarks among them. Its store is `datalib_curated/datalib_annotations/`.\n\
         [[applets]]\n{group}id = {}\ncommand = {}\n",
        text.trim_end(),
        quote(ANNOTATIONS),
        quote(&format!("datalib-applet {ANNOTATIONS}")),
    ))
}

fn quote(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = r#"# Picard's library
[[groups]]
id = "unified_grid_and_search_index"

[[applets]]
group = "unified_grid_and_search_index"
id = "datalib_contacts"
command = "datalib-applet datalib_contacts"
"#;

    /// The Annotations app joins the contacts app's group, once; a config
    /// with neither the contacts app nor the grid applet is left as it is.
    #[test]
    fn the_contacts_app_gets_the_annotations_app_beside_it() {
        assert!(is_retired(BEFORE).unwrap());
        let after = rewrite(BEFORE).unwrap();
        assert!(after.starts_with(BEFORE.trim_end()), "{after}");
        let check = crate::check_as_current(&after);
        let applets: Vec<(&str, &str)> = check
            .cfg
            .applets
            .iter()
            .map(|a| (a.id.as_str(), a.group.as_deref().unwrap_or_default()))
            .collect();
        assert_eq!(
            applets,
            [
                ("datalib_contacts", "unified_grid_and_search_index"),
                ("datalib_annotations", "unified_grid_and_search_index")
            ]
        );
        assert!(!is_retired(&after).unwrap());
        assert!(!is_retired("[[groups]]\nid = \"x\"\n").unwrap());
    }

    /// A library with no contacts app kept bookmarks all the same, in the
    /// grid applet's store, and showed none once they moved to the
    /// Annotations app it did not run.
    #[test]
    fn the_grid_applet_alone_gets_the_annotations_app_in_its_group() {
        let before = r#"[[groups]]
id = "index"

[[applets]]
group = "index"
id = "unified_grid_and_search_index"
command = "datalib-applet unified_grid_and_search_index"
"#;
        assert!(is_retired(before).unwrap());
        let after = rewrite(before).unwrap();
        let check = crate::check_as_current(&after);
        let added = check.cfg.applets.last().unwrap();
        assert_eq!(
            (added.id.as_str(), added.group.as_deref()),
            ("datalib_annotations", Some("index"))
        );
        assert!(!is_retired(&after).unwrap());
    }
}
