//! What the grid applet reads of the Annotations store without being its
//! writer: a detached read of `main`'s head (`doltlite_raw::open_reader`),
//! so it takes no lock the `datalib_annotations` applet needs. It draws
//! the labels in the Library tree, and gives the search what a person
//! said as search terms (`Said::terms`).

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use anyhow::Result;
use datalib_etl::doltlite_raw;

use crate::schema::annotations::AnnotationRow;
use crate::schema::labels::LabelRow;
use crate::{
    about_in, all_labels, all_rows_in, filed_under_in, filings_under_in, labels_in, store_path,
    Annotation, AnnotationKind, Label, Role, LADDER,
};

pub struct AnnotationsReader {
    reader: doltlite_raw::Reader,
}

impl AnnotationsReader {
    /// `None` when the root has no Annotations store, or nothing committed
    /// in one yet.
    pub async fn open(data_root: &Path) -> Result<Option<Self>> {
        let path = store_path(data_root);
        if !path.is_file() {
            return Ok(None);
        }
        let Some(reader) = doltlite_raw::open_reader(&path, None).await? else {
            return Ok(None);
        };
        // The applet that writes it brings it to this build's shape when
        // it opens it; until then it is refused, not read around.
        let want = doltlite_raw::curated_shape(crate::schema::DDL, LADDER);
        if let Err(e) = datalib_store_meta::require(
            &path,
            None,
            datalib_store_meta::read(reader.pool()).await?.as_ref(),
            &want,
        ) {
            reader.close().await;
            return Err(e);
        }
        Ok(Some(Self { reader }))
    }

    pub async fn close(self) {
        self.reader.close().await;
    }

    /// The commit this read is of: what a search over it is cached under.
    pub fn commit(&self) -> &str {
        self.reader.pin().commit()
    }

    pub async fn labels(&self) -> Result<Vec<Label>> {
        labels_in(self.reader.pool()).await
    }

    pub async fn filed_under(&self, label_uuid: &str) -> Result<Vec<Annotation>> {
        filed_under_in(self.reader.pool(), label_uuid).await
    }

    pub async fn about(&self, targets: &[String]) -> Result<Vec<Annotation>> {
        about_in(self.reader.pool(), targets).await
    }

    /// What is filed in the label with `role`, settled: for
    /// [`Role::Muted`], the problems a person muted.
    pub async fn filed_in(&self, role: Role) -> Result<Vec<AnnotationRow>> {
        let pool = self.reader.pool();
        let labels = all_labels(pool).await?;
        match labels.iter().find(|l| l.role == Some(role)) {
            Some(label) => filings_under_in(pool, &label.label_uuid).await,
            None => Ok(Vec::new()),
        }
    }

    /// Everything a person has said, or said Yes to.
    pub async fn said(&self) -> Result<Said> {
        let pool = self.reader.pool();
        Ok(Said {
            rows: all_rows_in(pool)
                .await?
                .into_iter()
                .filter(|r| !r.awaiting())
                .collect(),
            labels: all_labels(pool).await?,
        })
    }
}

/// What a person has said, or said Yes to: an agent's suggestion is in
/// none of it.
#[derive(Debug, Clone, Default)]
pub struct Said {
    pub rows: Vec<AnnotationRow>,
    pub labels: Vec<LabelRow>,
}

/// One thing a person said, as a search term is: what it is about, the
/// kind of term, and the value a key matches.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SaidTerm {
    pub target: String,
    pub kind: AnnotationKind,
    pub value: String,
}

/// How a pick reads in a search: `pick:up`, `pick:down`.
pub fn pick_word(value: i64) -> Option<&'static str> {
    match value {
        1 => Some("up"),
        -1 => Some("down"),
        _ => None,
    }
}

impl Said {
    /// Each annotation as the search terms it adds to what it is about: a
    /// filing in, by its label's name and the name of every label it is
    /// inside, as a photo keyword answers to the keywords above it; a
    /// rating by its stars; a pick by `up` or `down`; a comment by its
    /// text. A filing out, and a rating or pick a person said No to, adds
    /// none.
    pub fn terms(&self) -> Vec<SaidTerm> {
        let paths = crate::paths(&self.labels);
        let mut out: Vec<SaidTerm> = Vec::new();
        for r in &self.rows {
            let term = |kind, value: &str| SaidTerm {
                target: r.target.clone(),
                kind,
                value: value.to_string(),
            };
            match (r.kind, r.value) {
                (AnnotationKind::Filing, Some(1)) => {
                    let names = r.label_uuid.as_ref().and_then(|l| paths.get(l));
                    out.extend(
                        names
                            .into_iter()
                            .flatten()
                            .map(|n| term(AnnotationKind::Filing, n)),
                    );
                }
                (AnnotationKind::Rating, Some(stars)) => {
                    out.push(term(AnnotationKind::Rating, &stars.to_string()))
                }
                (AnnotationKind::Pick, Some(v)) => {
                    out.extend(pick_word(v).map(|w| term(AnnotationKind::Pick, w)))
                }
                (AnnotationKind::Comment, _) => {
                    out.extend(r.text.as_deref().map(|t| term(AnnotationKind::Comment, t)))
                }
                _ => {}
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// The targets filed out of the label with `role`: for
    /// [`Role::Real`], the senders a person or an agent said are spam.
    pub fn filed_out_of(&self, role: Role) -> BTreeSet<String> {
        let Some(label) = self.labels.iter().find(|l| l.role == Some(role)) else {
            return BTreeSet::new();
        };
        crate::filings_by_label(&self.rows)
            .get(label.label_uuid.as_str())
            .into_iter()
            .flatten()
            .filter(|r| r.value == Some(0))
            .map(|r| r.target.clone())
            .collect()
    }

    /// The labels each target is filed under, in, by path: what a list of
    /// contacts shows as their labels. The labels with a role are left
    /// out: they say something else.
    pub fn labels_of_targets(&self) -> HashMap<String, Vec<Vec<String>>> {
        let paths = crate::paths(&self.labels);
        let with_role: BTreeSet<&str> = self
            .labels
            .iter()
            .filter(|l| l.role.is_some())
            .map(|l| l.label_uuid.as_str())
            .collect();
        let mut out: HashMap<String, Vec<Vec<String>>> = HashMap::new();
        for r in &self.rows {
            let Some(label) = r.label_uuid.as_deref() else {
                continue;
            };
            if r.kind != AnnotationKind::Filing || r.value != Some(1) || with_role.contains(label) {
                continue;
            }
            if let Some(path) = paths.get(label) {
                out.entry(r.target.clone()).or_default().push(path.clone());
            }
        }
        for paths in out.values_mut() {
            paths.sort();
        }
        out
    }
}
