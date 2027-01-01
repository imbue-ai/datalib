//! The embedded images: for each image model, every picture of a source
//! an `embed_images` step has read, by the node it is of and which of the
//! node's pictures it is: a photo is its own one picture, and a message
//! carries each of its images by its BLAKE3. A row names the
//! render it read, so a picture whose render has not changed is not read
//! again, and the hash of what it handed the model, which keys its vector
//! as a chunk's hash keys a text's. A picture the model could not take
//! has no hash and says why. In the inference cache's file, beside the
//! vectors; its writers are the `embed_images` steps, one at a time under
//! the `embedder` lock, and the `unified_grid_and_search_index` step's
//! sweep, which never runs beside one.

use std::collections::HashMap;

use anyhow::{Context, Result};
use datalib_sql::sql;

use crate::InferenceCache;

/// The tables [`DDL`] makes.
pub(crate) const TABLES: &[&str] = &["search_images"];

pub(crate) const DDL: [&str; 2] = [
    "CREATE TABLE IF NOT EXISTS search_images (
        model TEXT NOT NULL,
        source_id TEXT NOT NULL,
        node_uuid TEXT NOT NULL,
        picture TEXT NOT NULL,
        document_uuid TEXT NOT NULL,
        render TEXT NOT NULL,
        hash TEXT,
        not_embedded TEXT,
        PRIMARY KEY (model, node_uuid, picture)
    ) WITHOUT ROWID",
    "CREATE INDEX IF NOT EXISTS search_images_by_source ON search_images (model, source_id)",
];

/// How many pictures one bound JSON array names.
const BATCH: usize = 5_000;

/// `search_images`' node, picture, document, render, hash and reason.
type FiledRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
);

/// The `picture` of a node that is its own one picture: a photo.
pub const OWN_PICTURE: &str = "";

/// A node and which of its pictures: what a filing is kept under.
pub type PictureKey = (String, String);

/// One picture as an `embed_images` step filed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiledImage {
    /// The node the picture is of: a photo, or the message or
    /// note that carries it.
    pub node_uuid: String,
    /// Which of the node's pictures: [`OWN_PICTURE`] for a photo, the
    /// BLAKE3 of the blob for an image a row carries.
    pub picture: String,
    /// The document that node is in, which a search finds.
    pub document_uuid: String,
    /// What the step read, in its reader's own words: which picture, at
    /// which render, size and turn. The same words mean the same bytes.
    pub render: String,
    /// The hash of the pixels the model was handed, which is the key of its
    /// vector, or why there were none.
    pub embedded: Result<String, String>,
}

impl FiledImage {
    pub fn key(&self) -> PictureKey {
        (self.node_uuid.clone(), self.picture.clone())
    }
}

impl InferenceCache {
    /// Every picture of `source_id` filed for `model`, by node and picture.
    pub async fn images(
        &self,
        model: &str,
        source_id: &str,
    ) -> Result<HashMap<PictureKey, FiledImage>> {
        let rows: Vec<FiledRow> = sql!(
            "search_index.images.list_filed_of_source",
            "SELECT node_uuid, picture, document_uuid, render, hash, not_embedded \
               FROM search_images WHERE model = ? AND source_id = ?"
        )
        .query_as()
        .bind(model)
        .bind(source_id)
        .fetch_all(&self.pool)
        .await
        .context("read the filed images")?;
        rows.into_iter()
            .map(
                |(node_uuid, picture, document_uuid, render, hash, not_embedded)| {
                    let embedded = match (hash, not_embedded) {
                        (Some(hash), None) => Ok(hash),
                        (None, Some(why)) => Err(why),
                        (hash, why) => anyhow::bail!(
                            "image {node_uuid} has a hash ({hash:?}) and a reason it was not \
                         embedded ({why:?}): exactly one of them is filed"
                        ),
                    };
                    let filed = FiledImage {
                        node_uuid,
                        picture,
                        document_uuid,
                        render,
                        embedded,
                    };
                    Ok((filed.key(), filed))
                },
            )
            .collect()
    }

    /// Files `images` of `source_id` for `model`, each replacing what was
    /// filed for its node and picture, in one transaction. Put an image's vector
    /// first ([`InferenceCache::put`]): filed first, a run stopped between
    /// the two would leave a hash no vector answers, which the next run
    /// takes as done.
    pub async fn file_images(
        &self,
        model: &str,
        source_id: &str,
        images: &[FiledImage],
    ) -> Result<()> {
        let rows: Vec<serde_json::Value> = images
            .iter()
            .map(|i| {
                let (hash, why) = match &i.embedded {
                    Ok(hash) => (Some(hash), None),
                    Err(why) => (None, Some(why)),
                };
                serde_json::json!([i.node_uuid, i.picture, i.document_uuid, i.render, hash, why])
            })
            .collect();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for batch in rows.chunks(BATCH) {
            let batch = serde_json::to_string(batch)?;
            let replaced: i64 = sql!(
                "search_index.images.count_filed_again",
                "SELECT count(*) FROM json_each(?2) j \
                   CROSS JOIN search_images i INDEXED BY sqlite_autoindex_search_images_1 \
                    ON i.model = ?1 AND i.node_uuid = j.value ->> 0 AND i.picture = j.value ->> 1"
            )
            .query_scalar()
            .bind(model)
            .bind(&batch)
            .fetch_one(&mut *tx)
            .await?;
            crate::chunked::discarded(&mut tx, u64::try_from(replaced)?).await?;
            sql!(
                "search_index.images.upsert_filed",
                "INSERT OR REPLACE INTO search_images \
                   (model, source_id, node_uuid, picture, document_uuid, render, hash, \
                    not_embedded) \
                 SELECT ?, ?, value ->> 0, value ->> 1, value ->> 2, value ->> 3, value ->> 4, \
                   value ->> 5 FROM json_each(?)"
            )
            .query()
            .bind(model)
            .bind(source_id)
            .bind(batch)
            .execute(&mut *tx)
            .await
            .context("file the images")?;
        }
        tx.commit().await.context("commit the filed images")
    }

    /// Deletes what every model filed for these pictures of `source_id`:
    /// ones the source no longer has.
    pub async fn delete_images(&self, source_id: &str, pictures: &[PictureKey]) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for batch in pictures.chunks(BATCH) {
            let gone = sql!(
                "search_index.images.delete_filed_of_pictures",
                "DELETE FROM search_images WHERE source_id = ? \
                   AND (node_uuid, picture) IN \
                     (SELECT value ->> 0, value ->> 1 FROM json_each(?))"
            )
            .query()
            .bind(source_id)
            .bind(serde_json::to_string(batch)?)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            crate::chunked::discarded(&mut tx, gone).await?;
        }
        tx.commit().await.context("commit the deleted images")
    }

    /// Deletes the filed images of every source but `sources`: one taken
    /// out of the config or out of search. Returns how many went.
    pub async fn keep_image_sources(&self, sources: &[String]) -> Result<u64> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let gone = sql!(
            "search_index.images.delete_filed_of_dropped_sources",
            "DELETE FROM search_images WHERE source_id NOT IN (SELECT value FROM json_each(?))"
        )
        .query()
        .bind(serde_json::to_string(sources)?)
        .execute(&mut *tx)
        .await
        .context("delete the images of sources not searched")?
        .rows_affected();
        crate::chunked::discarded(&mut tx, gone).await?;
        tx.commit()
            .await
            .context("commit the images of dropped sources")?;
        Ok(gone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGES: &str = "images-model";
    const TEXT: &str = "text-model";

    async fn open() -> (tempfile::TempDir, InferenceCache) {
        let dir = tempfile::tempdir().unwrap();
        let cache = InferenceCache::open(&dir.path().join("cache.sqlite"))
            .await
            .unwrap();
        (dir, cache)
    }

    fn embedded(node: &str, hash: &str) -> FiledImage {
        FiledImage {
            node_uuid: node.into(),
            picture: OWN_PICTURE.into(),
            document_uuid: format!("doc-of-{node}"),
            render: format!("render of {node}"),
            embedded: Ok(hash.into()),
        }
    }

    fn not_embedded(node: &str, why: &str) -> FiledImage {
        FiledImage {
            node_uuid: node.into(),
            picture: OWN_PICTURE.into(),
            document_uuid: format!("doc-of-{node}"),
            render: format!("render of {node}"),
            embedded: Err(why.into()),
        }
    }

    /// What is filed reads back by node, under its model and source alone,
    /// a later filing of a node replacing the earlier.
    #[tokio::test]
    async fn an_image_reads_back_as_it_was_filed() {
        let (_dir, cache) = open().await;
        let a = embedded("a", "ha");
        let b = not_embedded("b", "a WebP");
        cache
            .file_images(IMAGES, "lr", &[a.clone(), b.clone()])
            .await
            .unwrap();
        cache
            .file_images(IMAGES, "other", &[embedded("c", "hc")])
            .await
            .unwrap();
        let filed = cache.images(IMAGES, "lr").await.unwrap();
        assert_eq!(filed.len(), 2);
        assert_eq!(filed[&a.key()], a);
        assert_eq!(filed[&b.key()], b);
        assert!(cache.images(TEXT, "lr").await.unwrap().is_empty());

        let a_again = embedded("a", "ha2");
        cache
            .file_images(IMAGES, "lr", std::slice::from_ref(&a_again))
            .await
            .unwrap();
        assert_eq!(cache.images(IMAGES, "lr").await.unwrap()[&a.key()], a_again);

        cache.delete_images("lr", &[a.key()]).await.unwrap();
        let left: Vec<PictureKey> = cache
            .images(IMAGES, "lr")
            .await
            .unwrap()
            .into_keys()
            .collect();
        assert_eq!(left, [b.key()]);
        assert_eq!(cache.keep_image_sources(&["lr".into()]).await.unwrap(), 1);
        assert!(cache.images(IMAGES, "other").await.unwrap().is_empty());
    }

    /// A message that carries two images files each under its own
    /// picture, and deleting one leaves the other.
    #[tokio::test]
    async fn a_node_files_each_of_its_pictures_apart() {
        let (_dir, cache) = open().await;
        let picture = |blake3: &str| FiledImage {
            picture: blake3.into(),
            render: format!("blob:{blake3}"),
            ..embedded("message", blake3)
        };
        let (one, two) = (picture("b1"), picture("b2"));
        cache
            .file_images(IMAGES, "chat", &[one.clone(), two.clone()])
            .await
            .unwrap();
        let filed = cache.images(IMAGES, "chat").await.unwrap();
        assert_eq!((filed.len(), &filed[&one.key()]), (2, &one));
        cache.delete_images("chat", &[one.key()]).await.unwrap();
        let left: Vec<FiledImage> = cache
            .images(IMAGES, "chat")
            .await
            .unwrap()
            .into_values()
            .collect();
        assert_eq!(left, [two]);
    }

    /// A sweep keeps each model's vectors by what is filed for that model:
    /// an image model's by its images, a text model's by its chunks, and a
    /// model with nothing filed all of its own. An image filed as not
    /// embedded names no vector.
    #[tokio::test]
    async fn a_sweep_keeps_an_image_models_vectors_by_its_images() {
        let (_dir, cache) = open().await;
        cache
            .file_images(IMAGES, "lr", &[embedded("a", "stale")])
            .await
            .unwrap();
        cache
            .file_images(
                IMAGES,
                "lr",
                &[embedded("a", "ha"), not_embedded("b", "a WebP")],
            )
            .await
            .unwrap();
        cache
            .put(
                IMAGES,
                &[("ha".into(), vec![1.0]), ("stale".into(), vec![2.0])],
            )
            .await
            .unwrap();
        cache.put(TEXT, &[("t".into(), vec![3.0])]).await.unwrap();
        let kept = [IMAGES.to_string(), TEXT.to_string()];
        assert_eq!(cache.sweep(&kept).await.unwrap(), 1);
        assert!(cache
            .missing(IMAGES, &["ha".into()])
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            cache.missing(IMAGES, &["stale".into()]).await.unwrap(),
            ["stale"]
        );
        assert!(
            cache.missing(TEXT, &["t".into()]).await.unwrap().is_empty(),
            "a model with nothing filed keeps its vectors"
        );

        assert_eq!(cache.sweep(&[TEXT.to_string()]).await.unwrap(), 1);
        assert!(cache.images(IMAGES, "lr").await.unwrap().is_empty());
    }
}
