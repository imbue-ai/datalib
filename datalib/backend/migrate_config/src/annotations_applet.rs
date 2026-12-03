//! A config whose contacts app is on and that has no Annotations app.
//! Labels on contacts and senders moved from the contacts app to the
//! Annotations app (`datalib_annotations`), so a library that labels its
//! contacts needs it: it is added beside the contacts app, in the same
//! group, at the end of the file. Every comment and key the file holds
//! survives. A config with no contacts app is left alone.

use anyhow::{Context as _, Result};
use serde::Deserialize;

const CONTACTS: &str = "datalib_contacts";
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

/// The group of the contacts app, when the config has it and no
/// Annotations app.
fn contacts_group(text: &str) -> Result<Option<String>> {
    let view: View = toml::from_str(text).context("parse the config")?;
    if view.applets.iter().any(|a| a.id == ANNOTATIONS) {
        return Ok(None);
    }
    Ok(view
        .applets
        .into_iter()
        .find(|a| a.id == CONTACTS)
        .map(|a| a.group.unwrap_or_default()))
}

pub fn is_retired(text: &str) -> Result<bool> {
    Ok(contacts_group(text)?.is_some())
}

pub fn rewrite(text: &str) -> Result<String> {
    let Some(group) = contacts_group(text)? else {
        return Ok(text.to_string());
    };
    let group = if group.is_empty() {
        String::new()
    } else {
        format!("group = {}\n", quote(&group))
    };
    Ok(format!(
        "{}\n\n# The Annotations app: labels, stars, thumbs and comments on anything, the \
         contacts' labels\n# among them. Its store is `datalib_curated/datalib_annotations/`.\n\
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
    /// without the contacts app is left as it is.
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
}
