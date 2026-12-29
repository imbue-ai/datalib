//! What the config names, matched against the spaces Google lists.

use serde_json::Value;

use datalib_etl::download_problems::{resolve_configured, DownloadProblem};

/// Where a pasted link names a space: `chat.google.com/room/<id>`,
/// `chat.google.com/dm/<id>`, `mail.google.com/chat/…#chat/space/<id>`.
const LINK_PARTS: &[&str] = &["/room/", "/dm/", "/space/"];

/// The space's id in a pasted link or a `spaces/<id>`, or the entry
/// itself.
fn named(entry: &str) -> &str {
    let entry = entry.trim();
    if let Some(id) = entry.strip_prefix("spaces/") {
        return id;
    }
    for part in LINK_PARTS {
        if let Some((_, rest)) = entry.split_once(part) {
            return rest.split(['/', '?', '#']).next().unwrap_or(entry);
        }
    }
    entry
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn is_named(space: &Value, entry: &str) -> bool {
    let entry = named(entry);
    let id = text(space, "name").strip_prefix("spaces/").unwrap_or("");
    let shown = text(space, "displayName");
    (!id.is_empty() && id == entry) || (!shown.is_empty() && shown.eq_ignore_ascii_case(entry))
}

/// The spaces to copy, and the configured entries Google lists no space
/// for.
pub fn spaces(listed: &[Value], wanted: Option<&[String]>) -> (Vec<Value>, Vec<DownloadProblem>) {
    let Some(wanted) = wanted else {
        return (listed.to_vec(), Vec::new());
    };
    let resolution = resolve_configured("spaces", wanted, |entry| {
        let matches: Vec<&Value> = listed.iter().filter(|s| is_named(s, entry)).collect();
        if matches.is_empty() {
            let names: Vec<&str> = listed
                .iter()
                .map(|s| text(s, "displayName"))
                .filter(|n| !n.is_empty())
                .collect();
            return Err(format!(
                "the account is in no such space; its named spaces are: {}",
                names.join(", ")
            ));
        }
        Ok(matches
            .into_iter()
            .map(|s| text(s, "name"))
            .collect::<Vec<_>>())
    });
    let chosen: Vec<&str> = resolution.resolved.iter().flatten().copied().collect();
    let spaces = listed
        .iter()
        .filter(|s| chosen.contains(&text(s, "name")))
        .cloned()
        .collect();
    (spaces, resolution.problems)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn listed() -> Vec<Value> {
        vec![
            json!({"name": "spaces/AAAABridge", "displayName": "Bridge Officers",
                   "spaceType": "SPACE"}),
            json!({"name": "spaces/RikerDM01", "spaceType": "DIRECT_MESSAGE"}),
            json!({"name": "spaces/YarDM0001", "spaceType": "DIRECT_MESSAGE"}),
        ]
    }

    fn names(v: &[Value]) -> Vec<&str> {
        v.iter().map(|s| text(s, "name")).collect()
    }

    #[test]
    fn with_no_list_every_space_is_taken() {
        let (got, problems) = spaces(&listed(), None);
        assert_eq!(got.len(), 3);
        assert!(problems.is_empty());
    }

    #[test]
    fn a_space_is_named_by_its_name_its_id_or_a_link() {
        let take = |w: &[&str]| {
            let (got, problems) = spaces(&listed(), Some(&strings(w)));
            assert!(problems.is_empty(), "{w:?}: {problems:?}");
            names(&got)
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(take(&["bridge officers"]), ["spaces/AAAABridge"]);
        assert_eq!(take(&["spaces/RikerDM01"]), ["spaces/RikerDM01"]);
        assert_eq!(
            take(&["https://chat.google.com/dm/YarDM0001?cls=7"]),
            ["spaces/YarDM0001"]
        );
        assert_eq!(
            take(&["https://chat.google.com/room/AAAABridge"]),
            ["spaces/AAAABridge"]
        );
        assert_eq!(
            take(&["https://mail.google.com/chat/u/0/#chat/space/AAAABridge"]),
            ["spaces/AAAABridge"]
        );
    }

    #[test]
    fn a_space_the_account_is_not_in_costs_that_entry() {
        let (got, problems) = spaces(&listed(), Some(&strings(&["Ten Forward", "RikerDM01"])));
        assert_eq!(names(&got), ["spaces/RikerDM01"]);
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].value, "Ten Forward");
        assert!(
            problems[0].detail.contains("Bridge Officers"),
            "{problems:?}"
        );
    }
}
