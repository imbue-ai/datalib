//! The contact labels, copied once into the Annotations store when it is
//! first made: before this store, the contacts store kept labels in its
//! own `labels` table, keyed by a contact or a handle and the label's
//! text. The copy reads that table at one commit and records the commit
//! in `once`, so it is made once. The contacts app reads and writes the
//! table no more, so whichever applet starts first, nothing is lost.

use std::path::Path;

use anyhow::Result;
use datalib_contacts::schema::labels::LabelRow as ContactLabel;
use datalib_etl::doltlite_raw;
use sqlx::sqlite::SqlitePool;

use crate::schema::annotations::AnnotationRow;
use crate::schema::labels::LabelRow;
use crate::{all_labels, contact_label_uuid, insert_label, target_name, upsert_row, Role};

/// What `once` names the copy by.
pub const FROM_CONTACTS: &str = "copy the contacts app's labels";

/// The labels and filings the contact labels become.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Copy {
    pub labels: Vec<LabelRow>,
    pub filings: Vec<AnnotationRow>,
    /// The rows that name nothing an annotation can be about.
    pub skipped: Vec<String>,
}

/// Each contact label but `real` becomes a label at the top (or the one
/// already called that, ignoring case), keeping the uuid the Library tree
/// gave it; `real` becomes the label with [`Role::Real`]. Each row becomes
/// a filing of the contact or the handle, in or out, with who said so.
pub(crate) fn plan(rows: &[ContactLabel], held: &[LabelRow], now: &str, tz: &str) -> Copy {
    let mut out = Copy::default();
    let real = held.iter().find(|l| l.role == Some(Role::Real));
    for r in rows {
        let label_uuid = if r.label.eq_ignore_ascii_case(Role::Real.as_str()) {
            match real {
                Some(l) => l.label_uuid.clone(),
                None => {
                    out.skipped.push(format!("{} {}", r.subject, r.label));
                    continue;
                }
            }
        } else {
            let called = |l: &LabelRow| {
                l.parent_uuid.is_none() && l.name.to_lowercase() == r.label.to_lowercase()
            };
            match held.iter().chain(&out.labels).find(|l| called(l)) {
                Some(l) => l.label_uuid.clone(),
                None => {
                    let label = LabelRow {
                        label_uuid: contact_label_uuid(&r.label),
                        name: r.label.clone(),
                        parent_uuid: None,
                        role: None,
                        created_at_utc: now.to_string(),
                        tz_offset: tz.to_string(),
                    };
                    let uuid = label.label_uuid.clone();
                    out.labels.push(label);
                    uuid
                }
            }
        };
        let subject = match r.subject.strip_prefix("contact:") {
            Some(id) => format!("datalib:contact/{id}"),
            None => r.subject.clone(),
        };
        let Some(target) = target_name(&subject) else {
            out.skipped.push(format!("{} {}", r.subject, r.label));
            continue;
        };
        out.filings.push(AnnotationRow {
            annotation_uuid: filing_uuid(&r.subject, &r.label),
            kind: crate::AnnotationKind::Filing,
            target,
            shown_as: None,
            label_uuid: Some(label_uuid),
            value: Some(i64::from(r.applies)),
            text: None,
            decided_how: r.decided_how,
            agent: r.agent.clone(),
            reason: r.reason.clone(),
            confidence: r.confidence,
            run: r.run.clone(),
            decided_at_utc: r.decided_at_utc.clone(),
            reviewed_at_utc: r.reviewed_at_utc.clone(),
            edited_at_utc: None,
            tz_offset: r.tz_offset.clone(),
        });
    }
    out
}

/// A copied filing's uuid, minted from the row it came from by the one
/// rule (`docs/dev/entity_ids.md`), so the copy says the same each time.
fn filing_uuid(subject: &str, label: &str) -> String {
    datalib_id::Identity::mint(
        datalib_id::IdNamespace::Contacts,
        "datalib_contacts",
        None,
        "label_filing",
        format!("{subject}\n{label}"),
        None,
    )
    .uuid
}

/// Copies the contact labels unless `once` says it has. A contacts
/// store in another shape is refused by its reader; then nothing is
/// copied or recorded, and the next open tries again.
pub(crate) async fn from_contacts_once(pool: &SqlitePool, data_root: &Path) -> Result<()> {
    if crate::done_once(pool, FROM_CONTACTS).await? {
        return Ok(());
    }
    let reader = match datalib_contacts::read::ContactsReader::open(data_root).await {
        Ok(reader) => reader,
        Err(e) => {
            tracing::warn!(
                "annotations: the contacts store cannot be read yet, so its labels are not \
                 copied; the next start tries again: {e:#}"
            );
            return Ok(());
        }
    };
    let (rows, commit) = match reader {
        Some(reader) => {
            let rows = reader.label_rows().await;
            let commit = reader.commit().to_string();
            reader.close().await;
            (rows?, Some(commit))
        }
        None => (Vec::new(), None),
    };
    let (now, tz) = crate::now();
    let copy = plan(&rows, &all_labels(pool).await?, &now, &tz);
    for s in &copy.skipped {
        tracing::warn!("annotations: a contact label names nothing to file, not copied: {s}");
    }
    let mut tx = pool.begin().await?;
    for l in &copy.labels {
        insert_label(&mut *tx, l).await?;
    }
    for f in &copy.filings {
        upsert_row(&mut *tx, f).await?;
    }
    crate::record_once(
        &mut *tx,
        FROM_CONTACTS,
        commit.as_deref(),
        copy.filings.len(),
        &now,
        &tz,
    )
    .await?;
    tx.commit().await?;
    doltlite_raw::commit_run(
        pool,
        &format!(
            "annotations: copy {} of the contacts app's labels",
            copy.filings.len()
        ),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_decided_how::DecidedHow;

    fn contact_label(subject: &str, label: &str, applies: bool) -> ContactLabel {
        ContactLabel {
            subject: subject.into(),
            label: label.into(),
            applies,
            decided_how: DecidedHow::Manual,
            agent: None,
            reason: None,
            decided_at_utc: "2026-11-01T00:00:00Z".into(),
            reviewed_at_utc: Some("2026-11-01T00:00:00Z".into()),
            tz_offset: "+00:00".into(),
            confidence: None,
            run: None,
        }
    }

    const RIKER: &str = "4b1d0000-0000-4000-8000-000000000005";

    /// A contact label keeps the uuid the tree gave it, `real` goes under
    /// the label with that role, a handle becomes its link, an out stays
    /// out, and a label already there by name (any case) is reused.
    #[test]
    fn the_contact_labels_become_filings() {
        let real = LabelRow {
            label_uuid: contact_label_uuid("real"),
            name: "Real".into(),
            parent_uuid: None,
            role: Some(Role::Real),
            created_at_utc: "t".into(),
            tz_offset: "+00:00".into(),
        };
        let crew = LabelRow {
            label_uuid: "c0000000-0000-4000-8000-000000000001".into(),
            name: "Bridge crew".into(),
            role: None,
            ..real.clone()
        };
        let rows = [
            contact_label(&format!("contact:{RIKER}"), "Away team", true),
            contact_label(&format!("contact:{RIKER}"), "bridge crew", true),
            contact_label("email:offers@ferengi.test", "real", false),
            contact_label("not a handle", "Away team", true),
        ];
        let copy = plan(&rows, &[real.clone(), crew.clone()], "now", "+00:00");
        assert_eq!(copy.labels.len(), 1);
        assert_eq!(copy.labels[0].label_uuid, contact_label_uuid("Away team"));
        assert_eq!(copy.skipped, ["not a handle Away team"]);
        let filed: Vec<(&str, &str, Option<i64>)> = copy
            .filings
            .iter()
            .map(|f| (f.target.as_str(), f.label_uuid.as_deref().unwrap(), f.value))
            .collect();
        let away = contact_label_uuid("Away team");
        let riker = format!("datalib:contact/{RIKER}");
        assert_eq!(
            filed,
            [
                (riker.as_str(), away.as_str(), Some(1)),
                (riker.as_str(), crew.label_uuid.as_str(), Some(1)),
                (
                    "mailto:offers@ferengi.test",
                    real.label_uuid.as_str(),
                    Some(0)
                ),
            ]
        );
        assert_eq!(
            plan(&rows, &[real, crew], "now", "+00:00"),
            copy,
            "the same rows copy the same"
        );
    }
}
