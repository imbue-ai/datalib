//! Pure functions over what Google answered: putting the listing's
//! unordered arrays in an order, taking out of a native file what
//! moves with nothing edited, and packing the rest for the CAS.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;

use serde_json::Value;

/// A listing entry with its sets in a fixed order. Drive returns
/// `permissionIds`, `permissions` and `owners` in a different order from
/// one read to the next, and an unedited file must store the same bytes.
pub fn order_file_entry(entry: &Value) -> Value {
    let mut out = entry.clone();
    let Some(obj) = out.as_object_mut() else {
        return out;
    };
    for key in ["permissionIds", "parents", "spaces"] {
        if let Some(Value::Array(items)) = obj.get_mut(key) {
            items.sort_by_key(|v| v.to_string());
        }
    }
    for (key, by) in [("permissions", "id"), ("owners", "permissionId")] {
        if let Some(Value::Array(items)) = obj.get_mut(key) {
            items.sort_by(|a, b| {
                let ka = (a.get(by).map(Value::to_string), a.to_string());
                let kb = (b.get(by).map(Value::to_string), b.to_string());
                ka.cmp(&kb)
            });
        }
    }
    out
}

/// What a listing entry says of where the file is: its `id`, its
/// `parents`, sorted, left out for a file in no folder, and the shortcuts
/// that point at it from `shortcuts` (by [`shortcuts_by_target`]), left
/// out for none.
pub fn file_parents(entry: &Value, shortcuts: &BTreeMap<String, Vec<Value>>) -> Option<Value> {
    let id = entry.get("id")?.clone();
    let mut out = serde_json::json!({ "id": id });
    if let Some(parents) = order_file_entry(entry).get("parents") {
        out["parents"] = parents.clone();
    }
    if let Some(found) = id.as_str().and_then(|id| shortcuts.get(id)) {
        out["shortcuts"] = Value::Array(found.clone());
    }
    Some(out)
}

/// Each shortcut listing entry as `{id, parents}`, `parents` sorted, by
/// the id of the file it points at, each file's sorted by shortcut id.
/// An entry that names no target is left out.
pub fn shortcuts_by_target(listed: &[Value]) -> BTreeMap<String, Vec<Value>> {
    let mut out: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for entry in listed {
        let target = entry
            .pointer("/shortcutDetails/targetId")
            .and_then(Value::as_str);
        let (Some(target), Some(id)) = (target, entry.get("id")) else {
            continue;
        };
        let mut shortcut = serde_json::json!({ "id": id });
        if let Some(parents) = order_file_entry(entry).get("parents") {
            shortcut["parents"] = parents.clone();
        }
        out.entry(target.to_string()).or_default().push(shortcut);
    }
    for found in out.values_mut() {
        found.sort_by_key(|s| s["id"].to_string());
    }
    out
}

/// Take every image link out of a native file, as `(JSON pointer, URL)`
/// in the order they appear: a Doc's `contentUri`s, a deck's
/// `contentUrl`s. Google signs each afresh on every read and it expires
/// in about 30 minutes, so left in, it would make an unedited file's JSON
/// differ from one read to the next. The image's bytes are stored by
/// where its link was, never by the URL.
pub fn take_image_links(native: &mut Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    walk(native, &mut String::new(), &mut out);
    out
}

/// What [`strip_native`] took out, as the capture's volatile half:
/// `{"image_links": {"<pointer>": "<url>"}, "revision_id": "<token>"}`,
/// each key left out when there is none, or `None` for neither.
pub fn capture_volatile(links: &[(String, String)], revision_id: Option<&str>) -> Option<Value> {
    let mut out = serde_json::Map::new();
    if !links.is_empty() {
        let by_pointer: serde_json::Map<String, Value> = links
            .iter()
            .map(|(pointer, url)| (pointer.clone(), Value::String(url.clone())))
            .collect();
        out.insert("image_links".into(), by_pointer.into());
    }
    if let Some(id) = revision_id {
        out.insert("revision_id".into(), id.into());
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn is_image_link(key: &str, v: &Value) -> bool {
    (key == "contentUri" || key == "contentUrl")
        && v.as_str().is_some_and(|url| url.starts_with("https://"))
}

fn walk(v: &mut Value, at: &mut String, out: &mut Vec<(String, String)>) {
    match v {
        Value::Object(map) => {
            let links: Vec<String> = map
                .iter()
                .filter(|(key, child)| is_image_link(key, child))
                .map(|(key, _)| key.clone())
                .collect();
            for key in links {
                if let Some(Value::String(url)) = map.remove(&key) {
                    out.push((format!("{at}/{}", escape(&key)), url));
                }
            }
            for (key, child) in map.iter_mut() {
                let len = at.len();
                at.push('/');
                at.push_str(&escape(key));
                walk(child, at, out);
                at.truncate(len);
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter_mut().enumerate() {
                let len = at.len();
                at.push('/');
                at.push_str(&i.to_string());
                walk(child, at, out);
                at.truncate(len);
            }
        }
        _ => {}
    }
}

fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// Every item either listing named, keyed by `id`, oldest first by
/// `modifiedTime`, and the ids only one of them named.
pub fn union_of_listings(a: &[Value], b: &[Value]) -> (Vec<Value>, Vec<String>) {
    let id_of = |v: &Value| v.get("id").and_then(Value::as_str).map(str::to_string);
    let ids_a: BTreeSet<String> = a.iter().filter_map(id_of).collect();
    let ids_b: BTreeSet<String> = b.iter().filter_map(id_of).collect();
    let disagreed: Vec<String> = ids_a.symmetric_difference(&ids_b).cloned().collect();
    let mut seen = BTreeSet::new();
    let mut out: Vec<Value> = b
        .iter()
        .chain(a)
        .filter(|v| id_of(v).is_some_and(|id| seen.insert(id)))
        .cloned()
        .collect();
    out.sort_by(|x, y| {
        let at = |v: &Value| {
            v.get("modifiedTime")
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        at(x).cmp(&at(y))
    });
    (out, disagreed)
}

/// Take the native file's own revision token out of it (Docs and Slides).
/// Google can answer two reads of an unedited Doc with two tokens, so
/// left in, it would make the Doc's JSON differ.
fn take_revision_id(native: &mut Value) -> Option<String> {
    match native.as_object_mut()?.remove("revisionId")? {
        Value::String(id) => Some(id),
        _ => None,
    }
}

/// A native file as the capture keeps it: its image links and its
/// revision token taken out, and the rest gzipped.
pub struct StrippedNative {
    pub links: Vec<(String, String)>,
    pub revision_id: Option<String>,
    pub gzipped: Vec<u8>,
}

pub fn strip_native(bytes: &[u8]) -> anyhow::Result<StrippedNative> {
    let mut native: Value = serde_json::from_slice(bytes)?;
    let links = take_image_links(&mut native);
    let revision_id = take_revision_id(&mut native);
    let gzipped = gzip(&serde_json::to_vec(&native)?)?;
    Ok(StrippedNative {
        links,
        revision_id,
        gzipped,
    })
}

/// `bytes` gzipped. The header's mtime is zero and the level fixed, so
/// the same input always packs to the same blob.
pub fn gzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut enc = flate2::GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), flate2::Compression::best());
    enc.write_all(bytes)?;
    enc.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Read as _;

    /// Google gave one unedited Doc two `revisionId`s in turn, minutes
    /// apart, so a re-download stored it as changed. Two reads that differ
    /// in nothing else pack to the same blob, and the id is still read.
    #[test]
    fn a_new_revision_id_alone_does_not_move_the_stored_native_json() {
        let read = |revision: &str| {
            let native = json!({
                "documentId": "1Picard",
                "revisionId": revision,
                "title": "Captain's log",
                "body": {"content": [{"textRun": {"content": "Make it so."}}]},
            });
            strip_native(&serde_json::to_vec(&native).unwrap()).unwrap()
        };
        let (first, second) = (read("ALm37-a"), read("ALm37-b"));
        assert_eq!(first.revision_id.as_deref(), Some("ALm37-a"));
        assert_eq!(second.revision_id.as_deref(), Some("ALm37-b"));
        assert_eq!(first.gzipped, second.gzipped);
    }

    /// A shortcut files the Doc it points at under the shortcut's own
    /// folder. Two shortcuts listed in either order, and a shortcut's
    /// `parents` in either order, store the same bytes.
    #[test]
    fn a_files_shortcuts_are_kept_with_its_parents_in_a_fixed_order() {
        let listed = [
            json!({"id": "s2", "parents": ["ready", "bridge"],
                   "shortcutDetails": {"targetId": "doc"}}),
            json!({"id": "s1", "parents": ["logs"],
                   "shortcutDetails": {"targetId": "doc"}}),
            json!({"id": "s3", "parents": ["logs"],
                   "shortcutDetails": {"targetId": "folder"}}),
            json!({"id": "s4", "parents": ["logs"]}),
        ];
        let by_target = shortcuts_by_target(&listed);
        let mut reversed = listed.to_vec();
        reversed.reverse();
        assert_eq!(shortcuts_by_target(&reversed), by_target);
        assert_eq!(
            file_parents(&json!({"id": "doc", "parents": ["41000"]}), &by_target),
            Some(json!({"id": "doc", "parents": ["41000"], "shortcuts": [
                {"id": "s1", "parents": ["logs"]},
                {"id": "s2", "parents": ["bridge", "ready"]},
            ]}))
        );
        assert_eq!(
            file_parents(&json!({"id": "other"}), &by_target),
            Some(json!({"id": "other"}))
        );
    }

    #[test]
    fn sets_are_ordered_whatever_order_they_came_in() {
        let a = json!({"permissionIds": ["b", "a"],
                       "permissions": [{"id": "2", "role": "reader"}, {"id": "1", "role": "owner"}],
                       "name": "Ten Forward menu"});
        let b = json!({"permissionIds": ["a", "b"],
                       "permissions": [{"id": "1", "role": "owner"}, {"id": "2", "role": "reader"}],
                       "name": "Ten Forward menu"});
        assert_eq!(order_file_entry(&a), order_file_entry(&b));
        assert_eq!(order_file_entry(&a)["permissions"][0]["id"], "1");
    }

    #[test]
    fn image_links_are_taken_out_and_kept_by_where_they_were() {
        let mut doc = json!({"tabs": [{"documentTab": {"inlineObjects": {"kix.a/b": {
            "inlineObjectProperties": {"embeddedObject": {"imageProperties": {
                "contentUri": "https://docs.google.com/docs-images-rt/one",
                "sourceUri": "https://example.com/not-ours.png"}}}}}}}],
            "slides": [{"pageElements": [{"image": {"contentUrl": "https://docs.google.com/slides-images-rt/two"}}]}]});
        let mut found = take_image_links(&mut doc);
        found.sort();
        let one = "/tabs/0/documentTab/inlineObjects/kix.a~1b/inlineObjectProperties/\
                   embeddedObject/imageProperties/contentUri";
        assert_eq!(
            found,
            vec![
                (
                    "/slides/0/pageElements/0/image/contentUrl".to_string(),
                    "https://docs.google.com/slides-images-rt/two".to_string()
                ),
                (
                    one.to_string(),
                    "https://docs.google.com/docs-images-rt/one".to_string()
                ),
            ]
        );
        let props = doc.pointer(one.trim_end_matches("/contentUri")).unwrap();
        assert_eq!(
            props,
            &json!({"sourceUri": "https://example.com/not-ours.png"}),
            "the link is gone and nothing else is"
        );
        assert!(doc.pointer("/slides/0/pageElements/0/image").unwrap()["contentUrl"].is_null());
    }

    /// The same file read twice, its image links signed afresh, must
    /// pack to the same JSON.
    #[test]
    fn two_reads_with_fresh_links_store_the_same_json() {
        let read = |sig: &str| {
            json!({"documentId": "1enterprise", "inlineObjects": {"kix.1": {"inlineObjectProperties":
                {"embeddedObject": {"imageProperties": {"contentUri": format!("https://docs.google.com/docs-images-rt/x?sig={sig}")}}}}}})
        };
        let (mut a, mut b) = (read("first"), read("second"));
        take_image_links(&mut a);
        take_image_links(&mut b);
        assert_eq!(
            serde_json::to_vec(&a).unwrap(),
            serde_json::to_vec(&b).unwrap()
        );
    }

    /// The listing Drive cut short and the one right after it: the
    /// union is the whole list, in order, and names what one left out.
    #[test]
    fn a_revision_one_listing_left_out_is_kept() {
        let rev = |id: &str, at: &str| json!({"id": id, "modifiedTime": at});
        let short = vec![rev("4007", "2364-03-02"), rev("5308", "2364-03-03")];
        let whole = vec![
            rev("1", "2364-03-01"),
            rev("4007", "2364-03-02"),
            rev("5308", "2364-03-03"),
        ];
        for (a, b) in [(&short, &whole), (&whole, &short)] {
            let (all, disagreed) = union_of_listings(a, b);
            let ids: Vec<&str> = all.iter().map(|v| v["id"].as_str().unwrap()).collect();
            assert_eq!(ids, ["1", "4007", "5308"]);
            assert_eq!(disagreed, ["1"]);
        }
        let (all, disagreed) = union_of_listings(&whole, &whole);
        assert_eq!(all.len(), 3);
        assert!(disagreed.is_empty());
    }

    #[test]
    fn gzip_is_deterministic_and_round_trips() {
        let body = br#"{"documentId":"1enterprise","title":"Captain's log"}"#;
        let a = gzip(body).unwrap();
        assert_eq!(a, gzip(body).unwrap());
        let mut back = Vec::new();
        flate2::read::GzDecoder::new(&a[..])
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back, body);
    }
}
