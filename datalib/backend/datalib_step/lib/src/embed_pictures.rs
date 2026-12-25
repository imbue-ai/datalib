//! `datalib-step embed-pictures`: pictures' pixels on stdin, vectors on
//! stdout, through the embedder the `embed_images` step uses: what a rented
//! GPU runs for a source whose pictures are embedded elsewhere
//! (docs/dev/embed_on_modal.md). One JSON object a line each way,
//! `{"hash", "webp"}` in, the pixels the model reads as a lossless WebP in
//! base64 under their own BLAKE3 (`ModelPicture`), and `{"hash", "vector",
//! "model"}` out, in order; stdout holds nothing else. `model` is the key
//! the inference cache files the vector under, so a caller can refuse one
//! made by another model.

use std::io::{BufRead, Write};

use anyhow::{bail, ensure, Context, Result};
use base64::prelude::{Engine, BASE64_STANDARD};
use datalib_embedder::ModelPicture;
use datalib_runtime::models::IMAGE_TOKENS;
use serde::{Deserialize, Serialize};

use crate::embed_images::EmbedImage;
use crate::embed_prompts::Loaded;

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Line {
    hash: String,
    webp: String,
}

#[derive(Serialize)]
struct Embedded<'a> {
    hash: &'a str,
    vector: &'a [f32],
    model: &'a str,
}

/// The input line for one picture: its pixels, and nothing else of the file
/// they came from.
pub(crate) fn request_line(hash: &str, picture: &ModelPicture) -> Result<String> {
    let mut line = serde_json::to_string(&Line {
        hash: hash.to_string(),
        webp: BASE64_STANDARD.encode(picture.to_webp()?),
    })?;
    line.push('\n');
    Ok(line)
}

/// The hash and the picture of a [`request_line`], refused unless its
/// pixels have that hash.
pub(crate) fn read_line(line: &str) -> Result<(String, ModelPicture)> {
    let Line { hash, webp } =
        serde_json::from_str(line).context("not a {\"hash\", \"webp\"} object")?;
    let webp = BASE64_STANDARD
        .decode(webp)
        .context("its picture is not base64")?;
    let picture = ModelPicture::from_webp(&webp, IMAGE_TOKENS)?;
    let is = picture.hash();
    ensure!(is == hash, "pixels of {is} sent as {hash}");
    Ok((hash, picture))
}

/// Embeds every picture `input` holds and writes each vector to `out` as it
/// is made; the count read. `open` runs only when the
/// first picture arrives, so an empty input loads no model.
pub fn run<E: EmbedImage>(
    input: impl BufRead,
    mut out: impl Write,
    open: impl FnOnce() -> Result<Loaded<E>>,
) -> Result<usize> {
    let mut open = Some(open);
    let mut loaded: Option<Loaded<E>> = None;
    let mut done = 0;
    for (i, line) in input.lines().enumerate() {
        let line = line.context("read stdin")?;
        if line.trim().is_empty() {
            continue;
        }
        let n = i + 1;
        let (hash, picture) = read_line(&line).with_context(|| format!("line {n}"))?;
        let e = match &mut loaded {
            Some(e) => e,
            None => {
                let Some(open) = open.take() else {
                    bail!("the embedder is gone");
                };
                loaded.insert(open()?)
            }
        };
        let vector = e.embedder.embed_picture(&picture)?;
        let reply = serde_json::to_string(&Embedded {
            hash: &hash,
            vector: &vector,
            model: &e.model,
        })?;
        writeln!(out, "{reply}").context("write stdout")?;
        out.flush().context("write stdout")?;
        done += 1;
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture_files::webp_file;

    /// A vector of the picture's size.
    struct Sizes;

    impl EmbedImage for Sizes {
        fn embed_picture(&mut self, picture: &ModelPicture) -> Result<Vec<f32>> {
            let rgb = picture.rgb();
            Ok(vec![rgb.width as f32, rgb.height as f32])
        }
    }

    fn loaded() -> Result<Loaded<Sizes>> {
        Ok(Loaded {
            embedder: Sizes,
            model: "m@1".into(),
        })
    }

    fn picture(w: u32, h: u32, exif: Option<u16>) -> ModelPicture {
        ModelPicture::of(&webp_file(w, h, exif), 1, IMAGE_TOKENS).unwrap()
    }

    fn line(p: &ModelPicture) -> String {
        request_line(&p.hash(), p).unwrap()
    }

    #[test]
    fn each_picture_comes_back_in_order_with_its_vector() {
        let (wide, tall) = (picture(480, 300, None), picture(300, 480, None));
        let input = [line(&wide), "\n".into(), line(&tall)].concat();
        let mut out = Vec::new();
        assert_eq!(run(input.as_bytes(), &mut out, loaded).unwrap(), 2);
        let got: Vec<serde_json::Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            got,
            [
                serde_json::json!({"hash": wide.hash(), "vector": [1008.0, 624.0], "model": "m@1"}),
                serde_json::json!({"hash": tall.hash(), "vector": [624.0, 1008.0], "model": "m@1"}),
            ]
        );
    }

    /// A phone's photo was once sent as its file, with where it was taken.
    /// What is sent is the same line whether or not the file had EXIF, and
    /// a WebP of one chunk, the pixels.
    #[test]
    fn nothing_of_a_file_but_its_pixels_is_sent() {
        let with_exif = webp_file(480, 300, Some(1));
        assert!(with_exif.windows(4).any(|w| w == b"EXIF"));
        let sent = line(&picture(480, 300, Some(1)));
        assert_eq!(sent, line(&picture(480, 300, None)));
        let fields: serde_json::Value = serde_json::from_str(&sent).unwrap();
        let names: Vec<&String> = fields.as_object().unwrap().keys().collect();
        assert_eq!(names, ["hash", "webp"]);
        let webp = BASE64_STANDARD
            .decode(fields["webp"].as_str().unwrap())
            .unwrap();
        assert_eq!(&webp[8..16], b"WEBPVP8L");
        let chunk = u32::from_le_bytes(webp[16..20].try_into().unwrap()) as usize;
        assert_eq!(webp.len(), 20 + chunk.next_multiple_of(2));
    }

    #[test]
    fn an_empty_input_loads_no_model() {
        let n = run("\n".as_bytes(), Vec::new(), || -> Result<Loaded<Sizes>> {
            panic!("opened the model for nothing")
        })
        .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn a_line_that_is_not_a_picture_fails_by_its_number() {
        let wide = picture(480, 300, None);
        let good = line(&wide);
        let misnamed = request_line("h", &wide).unwrap();
        for bad in [
            "not json",
            r#"{"hash":"h","prompt":"p"}"#,
            r#"{"hash":"h","webp":"%%"}"#,
            r#"{"hash":"h","webp":"RWFybCBHcmV5"}"#,
            misnamed.trim_end(),
        ] {
            let err = run(format!("{good}{bad}\n").as_bytes(), Vec::new(), loaded).unwrap_err();
            assert!(format!("{err:#}").contains("line 2"), "{bad}: {err:#}");
        }
    }
}
