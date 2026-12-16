//! A built library's picture vectors: the TNG fixture's and the Pride and
//! Prejudice example's. Their builds do not embed their pictures, since
//! their inputs change on every build: `update` embeds every picture of the
//! groups named with the real model, through the step's own code, and
//! writes a `picture_vectors.tsv` that is checked in beside the build;
//! `replay` files those vectors in the root's inference cache through the
//! same code, and fails on a picture the file does not hold; `check` embeds
//! again and compares with the file.
//!
//! The file's first line is `# <image key>`; then one line per picture,
//! `<picture hash>\t<vector as JSON>` or `<picture hash>\tnot decoded\t<why>`.
//!
//! Usage: fixture_pictures replay <root> <vectors.tsv> <group>...
//!        fixture_pictures update <root> <model> <projector> <vectors.tsv> <group>...
//!        fixture_pictures check  <root> <model> <projector> <vectors.tsv> <group>...

// A fixture tool with no progress bars: its stdout is the genrule's log.
#![allow(clippy::disallowed_macros)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{bail, ensure, Context, Result};
use datalib_embedder::Image;
use datalib_etl::progress::Progress;
use datalib_etl::stop::StopFlag;
use datalib_step_lib::embed_images::{
    embed_images_with, open_embedder, picture_hash, Done, EmbedImage,
};

/// The command that rewrites the vectors file at `path`, a path under
/// the checkout: the `picture_vectors.update` target of its package.
fn update(path: &str) -> String {
    let package = Path::new(path)
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    format!("bazelisk run //{package}:picture_vectors.update")
}

/// Two embeddings of one picture on two machines agree at least this well.
const SAME: f32 = 0.999;

#[derive(Debug, Clone, PartialEq)]
enum Answer {
    Vector(Vec<f32>),
    NotDecoded(String),
}

impl Answer {
    fn of(image: &Image) -> Answer {
        match image {
            Image::Embedded { vector, .. } => Answer::Vector(vector.clone()),
            Image::NotDecoded { why } => Answer::NotDecoded(why.clone()),
        }
    }

    fn image(&self) -> Image {
        match self {
            Answer::Vector(vector) => Image::Embedded {
                vector: vector.clone(),
                tokens: 0,
            },
            Answer::NotDecoded(why) => Image::NotDecoded { why: why.clone() },
        }
    }
}

type Answers = BTreeMap<String, Answer>;

fn written(answers: &Answers) -> Result<String> {
    let mut out = format!("# {}\n", datalib_search_index::image_key());
    for (hash, answer) in answers {
        match answer {
            Answer::Vector(v) => out.push_str(&format!("{hash}\t{}\n", serde_json::to_string(v)?)),
            Answer::NotDecoded(why) => out.push_str(&format!("{hash}\tnot decoded\t{why}\n")),
        }
    }
    Ok(out)
}

fn read(path: &str) -> Result<Answers> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {path}"))?;
    let mut lines = text.lines();
    let key = lines.next().and_then(|l| l.strip_prefix("# "));
    let want = datalib_search_index::image_key();
    ensure!(
        key == Some(want.as_str()),
        "{path} was embedded with {key:?}, and this build embeds with {want}; run `{}`",
        update(path)
    );
    let mut answers = Answers::new();
    for line in lines {
        let (hash, rest) = line.split_once('\t').context("a line with no tab")?;
        let answer = match rest.strip_prefix("not decoded\t") {
            Some(why) => Answer::NotDecoded(why.to_string()),
            None => Answer::Vector(serde_json::from_str(rest)?),
        };
        answers.insert(hash.to_string(), answer);
    }
    Ok(answers)
}

/// The real model, recording what it made of each picture.
struct Recording<E> {
    inner: E,
    made: Arc<Mutex<Answers>>,
}

impl<E: EmbedImage> EmbedImage for Recording<E> {
    fn embed_image(&mut self, bytes: &[u8], orientation: u16) -> Result<Image> {
        let image = self.inner.embed_image(bytes, orientation)?;
        self.made
            .lock()
            .unwrap()
            .insert(picture_hash(bytes, orientation), Answer::of(&image));
        Ok(image)
    }
}

/// Answers from the checked-in file, noting which pictures asked.
struct Replay {
    answers: Arc<Answers>,
    asked: Arc<Mutex<BTreeSet<String>>>,
    update: String,
}

impl EmbedImage for Replay {
    fn embed_image(&mut self, bytes: &[u8], orientation: u16) -> Result<Image> {
        let hash = picture_hash(bytes, orientation);
        let Some(answer) = self.answers.get(&hash) else {
            bail!(
                "picture {hash} ({} bytes, turned {orientation}) has no vector in the \
                 checked-in file; run `{}`",
                bytes.len(),
                self.update
            );
        };
        self.asked.lock().unwrap().insert(hash);
        Ok(answer.image())
    }
}

async fn each_group<E: EmbedImage + Clone>(root: &Path, groups: &[String], model: E) -> Result<()> {
    for group in groups {
        let model = model.clone();
        let done: Done = embed_images_with(
            root,
            group,
            move || Ok(model),
            &Progress::noop(),
            &StopFlag::new(),
        )
        .await?;
        println!(
            "[fixture_pictures] {group}: {} pictures, {} embedded, {} not embedded, {} too small",
            done.pictures, done.embedded, done.not_embedded, done.too_small
        );
    }
    Ok(())
}

/// One opened model, shared by every group's run.
struct Shared<E>(Arc<Mutex<E>>);

impl<E> Clone for Shared<E> {
    fn clone(&self) -> Self {
        Shared(self.0.clone())
    }
}

impl<E: EmbedImage> EmbedImage for Shared<E> {
    fn embed_image(&mut self, bytes: &[u8], orientation: u16) -> Result<Image> {
        self.0.lock().unwrap().embed_image(bytes, orientation)
    }
}

async fn embed(root: &Path, model: &str, projector: &str, groups: &[String]) -> Result<Answers> {
    let made = Arc::new(Mutex::new(Answers::new()));
    let recording = Recording {
        inner: open_embedder(Path::new(model), Path::new(projector))?,
        made: made.clone(),
    };
    each_group(root, groups, Shared(Arc::new(Mutex::new(recording)))).await?;
    let made = made.lock().unwrap().clone();
    Ok(made)
}

async fn replay(root: &Path, path: &str, groups: &[String]) -> Result<()> {
    let answers = Arc::new(read(path)?);
    let asked = Arc::new(Mutex::new(BTreeSet::new()));
    let replay = Replay {
        answers: answers.clone(),
        asked: asked.clone(),
        update: update(path),
    };
    each_group(root, groups, Shared(Arc::new(Mutex::new(replay)))).await?;
    let asked = asked.lock().unwrap();
    let unasked: Vec<&String> = answers.keys().filter(|h| !asked.contains(*h)).collect();
    ensure!(
        unasked.is_empty(),
        "{path} holds pictures the library no longer has, {unasked:?}; run `{}`",
        update(path)
    );
    Ok(())
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    dot / (norm(a) * norm(b))
}

/// What differs between the checked-in answers and the model's now.
fn differences(kept: &Answers, now: &Answers) -> Vec<String> {
    let hashes: BTreeSet<&String> = kept.keys().chain(now.keys()).collect();
    hashes
        .into_iter()
        .filter_map(|hash| match (kept.get(hash), now.get(hash)) {
            (Some(Answer::Vector(a)), Some(Answer::Vector(b))) => {
                let c = cosine(a, b);
                (c < SAME).then(|| format!("{hash}: cosine {c} to the model's vector now"))
            }
            (Some(a), Some(b)) if a == b => None,
            (Some(_), Some(_)) => Some(format!("{hash}: the model now decodes it otherwise")),
            (Some(_), None) => Some(format!("{hash}: no picture of the library")),
            (None, _) => Some(format!("{hash}: not in the checked-in file")),
        })
        .collect()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [mode, root, path, groups @ ..] if mode == "replay" => {
            replay(Path::new(root), path, groups).await
        }
        [mode, root, model, projector, path, groups @ ..] if mode == "update" => {
            let made = embed(Path::new(root), model, projector, groups).await?;
            std::fs::write(path, written(&made)?).with_context(|| format!("write {path}"))?;
            println!("[fixture_pictures] wrote {} pictures to {path}", made.len());
            Ok(())
        }
        [mode, root, model, projector, path, groups @ ..] if mode == "check" => {
            let kept = read(path)?;
            let now = embed(Path::new(root), model, projector, groups).await?;
            let differ = differences(&kept, &now);
            ensure!(
                differ.is_empty(),
                "{path} is not what the model makes now; run `{}`:\n{}",
                update(path),
                differ.join("\n")
            );
            println!("[fixture_pictures] {} pictures as checked in", kept.len());
            Ok(())
        }
        _ => bail!(
            "usage: fixture_pictures replay <root> <vectors.tsv> <group>...\n       \
             fixture_pictures update|check <root> <model> <projector> <vectors.tsv> <group>..."
        ),
    }
}
