//! The embedder against EmbeddingGemma 2's reference implementation, on
//! made-up texts and images: the string each text shows the model, the
//! tokens, and the vector. The reference's answers are `tests/reference_golden.json`,
//! made by `scripts/embeddinggemma2_golden.py` from Google's own release of
//! the model in float32; its `made_by` names the revision and the library
//! versions. Never remake it with this embedder: the test would then check
//! the embedder against itself.

use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

use datalib_embedder::{Device, Embedder, Image};
use datalib_image_decode::{Decoded, Turned};
use datalib_runtime::models::IMAGE_TOKENS;
use datalib_search_index::prompt as format;
use serde_json::Value;

fn runfile(var: &str) -> PathBuf {
    let rel = std::env::var(var).unwrap_or_else(|_| panic!("{var} unset: is it on the test rule?"));
    let p = runfiles::Runfiles::create()
        .expect("runfiles")
        .rlocation(&rel)
        .unwrap_or_else(|| panic!("{var}={rel} not in runfiles"));
    assert!(p.exists(), "{var}={rel} resolved to a missing path {p:?}");
    p
}

/// (title, text): the shapes a rendered document has, and the ones a
/// tokenizer gets wrong: leading and repeated spaces, tabs, newlines,
/// accents, CJK, emoji, markup, and text that spells a special token.
/// `scripts/embeddinggemma2_golden.py` writes the same list.
fn docs() -> Vec<(Option<&'static str>, String)> {
    let long = "The away team beamed down to the surface at dawn. ".repeat(60);
    vec![
        (Some("Planning"), "lunch on friday".into()),
        (None, "  two leading spaces,  and   runs\tof\twhitespace\n\nnew paragraph".into()),
        (Some("Café"), "naïve façade — résumé, Straße, Ångström".into()),
        (Some("会議"), "明日の会議は十時からです。よろしくお願いします。".into()),
        (None, "launch 🚀 status: ✅ done, 🙂 thanks".into()),
        (
            Some("Thread"),
            "<div id=\"m-1\" data-section-uuid=\"1\" class=\"msg\">\n**Worf:** _today_ is a [good day](https://example.com)\n</div>".into(),
        ),
        (None, "the literal text <eos> and <bos> and <start_of_turn> is just text".into()),
        (Some("Log"), long),
    ]
}

fn queries() -> Vec<&'static str> {
    vec![
        "warp core breach",
        "who said today is a good day",
        "会議",
        "the planet seen from orbit",
        "a ginger cat's face",
        "red warning stripes",
    ]
}

const TNG_FILES: &str = "datalib/backend/etl/providers/discord/tests/fixtures/discord_tng/files";

/// Made-up TNG images, one of each format llama.cpp decodes that a
/// person's files hold most: JPEG, PNG (a palette one) and GIF.
/// `scripts/embeddinggemma2_golden.py` writes the same list.
fn images() -> Vec<String> {
    ["earth_from_orbit.jpg", "spot.png", "red_alert.gif"]
        .iter()
        .map(|name| format!("{TNG_FILES}/{name}"))
        .collect()
}

/// The caption among [`queries`] each of [`images`] answers, in order.
const CAPTIONS: [&str; 3] = [
    "the planet seen from orbit",
    "a ginger cat's face",
    "red warning stripes",
];

struct Side {
    formatted: String,
    tokens: Vec<i64>,
    vector: Vec<f32>,
}

fn parse(v: &Value) -> Vec<Side> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|d| Side {
            formatted: d["formatted"].as_str().unwrap().to_string(),
            tokens: d["tokens"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t.as_i64().unwrap())
                .collect(),
            vector: d["vector"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_f64().unwrap() as f32)
                .collect(),
        })
        .collect()
}

struct Picture {
    path: String,
    tokens: usize,
    vector: Vec<f32>,
}

/// The reference's answers for every image, in the order of [`images`].
fn reference_images() -> &'static Vec<Picture> {
    static ONCE: OnceLock<Vec<Picture>> = OnceLock::new();
    ONCE.get_or_init(|| {
        let golden = std::fs::read(runfile("REFERENCE_GOLDEN_RLOC")).unwrap();
        let v: Value = serde_json::from_slice(&golden).unwrap();
        v["images"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| Picture {
                path: d["path"].as_str().unwrap().to_string(),
                tokens: d["tokens"].as_u64().unwrap() as usize,
                vector: d["vector"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_f64().unwrap() as f32)
                    .collect(),
            })
            .collect()
    })
}

fn image_bytes(path: &str) -> Vec<u8> {
    let p = runfiles::Runfiles::create()
        .expect("runfiles")
        .rlocation(format!("_main/{path}"))
        .unwrap_or_else(|| panic!("{path} not in runfiles"));
    std::fs::read(&p).unwrap_or_else(|e| panic!("read {p:?}: {e}"))
}

fn open_with_images() -> Embedder {
    let mut embedder = open(Device::Cpu);
    embedder
        .open_images(&runfile("PROJECTOR_RLOC"), IMAGE_TOKENS)
        .unwrap();
    embedder
}

fn embedded(image: Image) -> (Vec<f32>, usize) {
    match image {
        Image::Embedded { vector, tokens } => (vector, tokens),
        Image::NotDecoded { why } => panic!("not decoded: {why}"),
    }
}

/// The reference's answers for every text: (docs, queries), in the order
/// of [`docs`] and [`queries`].
fn reference() -> &'static (Vec<Side>, Vec<Side>) {
    static ONCE: OnceLock<(Vec<Side>, Vec<Side>)> = OnceLock::new();
    ONCE.get_or_init(|| {
        let golden = std::fs::read(runfile("REFERENCE_GOLDEN_RLOC")).unwrap();
        let v: Value = serde_json::from_slice(&golden).unwrap();
        let (docs, queries) = (parse(&v["docs"]), parse(&v["queries"]));
        assert_eq!(
            (docs.len(), queries.len()),
            (self::docs().len(), self::queries().len()),
            "the golden answers every text"
        );
        (docs, queries)
    })
}

fn open(device: Device) -> Embedder {
    Embedder::open(&runfile("EMBED_MODEL_RLOC"), device, 2).unwrap()
}

fn ours_formatted() -> (Vec<String>, Vec<String>) {
    (
        docs()
            .iter()
            .map(|(title, text)| format::document(text, *title))
            .collect(),
        queries().iter().map(|q| format::query(q)).collect(),
    )
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let dot: f64 = a.iter().zip(b).map(|(x, y)| *x as f64 * *y as f64).sum();
    let norm = |v: &[f32]| v.iter().map(|x| (*x as f64).powi(2)).sum::<f64>().sqrt();
    dot / (norm(a) * norm(b))
}

/// The prompts are the model's own (its `config_sentence_transformers.json`
/// names them), string for string.
#[test]
fn the_prompts_are_the_references_string_for_string() {
    let (docs, queries) = reference();
    let (our_docs, our_queries) = ours_formatted();
    let theirs: Vec<&str> = docs.iter().map(|d| d.formatted.as_str()).collect();
    assert_eq!(our_docs, theirs);
    let theirs: Vec<&str> = queries.iter().map(|d| d.formatted.as_str()).collect();
    assert_eq!(our_queries, theirs);
}

/// llama.cpp's tokenizer, read from the GGUF, gives the reference's
/// tokens, BOS and EOS included.
#[test]
fn the_tokens_are_the_references() {
    let (docs, queries) = reference();
    let embedder = open(Device::Cpu);
    for side in docs.iter().chain(queries) {
        let got: Vec<i64> = embedder
            .tokenize(&side.formatted)
            .unwrap()
            .into_iter()
            .map(i64::from)
            .collect();
        assert_eq!(got, side.tokens, "{:?}", side.formatted);
    }
}

/// How closely the Q8_0 model on llama.cpp's CPU backend agrees with the
/// reference in float32: 0.9996 or closer on every text, on x86's portable
/// kernels, when the golden was made.
const CPU_AGREEMENT: f64 = 0.999;

#[test]
fn the_vectors_match_the_reference_on_the_cpu() {
    let (docs, queries) = reference();
    let mut embedder = open(Device::Cpu);
    for side in docs.iter().chain(queries) {
        let tokens = embedder.tokenize(&side.formatted).unwrap();
        let got = embedder.embed_tokens(&tokens).unwrap();
        assert_eq!(got.len(), side.vector.len());
        let c = cosine(&got, &side.vector);
        assert!(c > CPU_AGREEMENT, "cosine {c} for {:?}", side.formatted);
    }
}

/// How closely the Q8_0 model and projector on llama.cpp's CPU backend
/// agree with the reference in float32 on an image: 0.9998 or closer on
/// each of these, scaled up, and 0.9996 on a 2400×1600 photo scaled down,
/// when the golden was made.
const CPU_IMAGE_AGREEMENT: f64 = 0.999;

/// An image is cut into as many tokens as the reference cuts it into, its
/// framing included, and its vector is the reference's.
#[test]
fn an_image_is_the_references_tokens_and_vector_on_the_cpu() {
    let reference = reference_images();
    let paths: Vec<&str> = reference.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(paths, images(), "the golden answers every image");
    let mut embedder = open_with_images();
    for picture in reference {
        let (vector, tokens) = embedded(
            embedder
                .embed_image(&image_bytes(&picture.path), 1)
                .unwrap(),
        );
        assert_eq!(tokens, picture.tokens, "{}", picture.path);
        let c = cosine(&vector, &picture.vector);
        assert!(c > CPU_IMAGE_AGREEMENT, "cosine {c} for {}", picture.path);
    }
}

/// A text and an image share one space: each caption, embedded as a query,
/// is nearest its own image.
#[test]
fn each_caption_is_nearest_its_image() {
    let mut embedder = open_with_images();
    let vectors: Vec<Vec<f32>> = images()
        .iter()
        .map(|path| embedded(embedder.embed_image(&image_bytes(path), 1).unwrap()).0)
        .collect();
    for (i, caption) in CAPTIONS.iter().enumerate() {
        let query = embedder.embed(&format::query(caption)).unwrap();
        let scores: Vec<f64> = vectors.iter().map(|v| cosine(&query, v)).collect();
        let best = (0..scores.len())
            .max_by(|&a, &b| scores[a].total_cmp(&scores[b]))
            .unwrap();
        assert_eq!(
            best,
            i,
            "{caption:?} scores {scores:?} against {:?}",
            images()
        );
    }
}

/// An 8×8 lossless WebP, which llama.cpp does not decode and
/// `datalib_image_decode` does.
const WEBP: &[u8] = &[
    0x52, 0x49, 0x46, 0x46, 0x1e, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x4c,
    0x11, 0x00, 0x00, 0x00, 0x2f, 0x07, 0xc0, 0x01, 0x00, 0x07, 0x50, 0x8f, 0x22, 0xd7, 0xa3, 0xff,
    0x81, 0x88, 0xe8, 0x7f, 0x00, 0x00,
];

#[test]
fn bytes_that_are_no_image_it_decodes_are_not_decoded() {
    let mut embedder = open_with_images();
    for bytes in [
        &b"not an image at all"[..],
        &WEBP[..24],
        &image_bytes(&images()[0])[..200],
    ] {
        assert!(
            matches!(
                embedder.embed_image(bytes, 1).unwrap(),
                Image::NotDecoded { .. }
            ),
            "{} bytes starting {:?}",
            bytes.len(),
            &bytes[..8]
        );
    }
}

/// A WebP was filed as not decoded, since llama.cpp hands WebP to
/// ffmpeg, which this build leaves out. It is decoded by
/// `datalib_image_decode` and embedded as its pixels are: the vector of
/// the same pixels as a BMP, to the bit.
#[test]
fn a_webp_is_embedded_as_its_pixels_are() {
    let Decoded::Pixels(rgb, Turned::AsStored) = datalib_image_decode::decode(WEBP) else {
        panic!("the WebP did not decode");
    };
    let mut embedder = open_with_images();
    let webp = embedded(embedder.embed_image(WEBP, 1).unwrap()).0;
    let as_bmp = embedded(
        embedder
            .embed_image(&bmp(&rgb.pixels, rgb.width, rgb.height), 1)
            .unwrap(),
    )
    .0;
    assert_eq!(webp, as_bmp);
}

/// A 24-bit BMP of `rgb`, `w` by `h` pixels, top row first: a format the
/// decoder reads that a test can write without an encoder.
fn bmp(rgb: &[u8], w: u32, h: u32) -> Vec<u8> {
    let row = (3 * w as usize).div_ceil(4) * 4;
    let size = 54 + row * h as usize;
    let mut out = Vec::with_capacity(size);
    out.extend(b"BM");
    out.extend((size as u32).to_le_bytes());
    out.extend([0u8; 4]);
    out.extend(54u32.to_le_bytes());
    out.extend(40u32.to_le_bytes());
    out.extend((w as i32).to_le_bytes());
    out.extend((-(h as i32)).to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(24u16.to_le_bytes());
    out.extend([0u8; 24]);
    for y in 0..h as usize {
        let at = out.len();
        for px in rgb[3 * w as usize * y..3 * w as usize * (y + 1)].chunks(3) {
            out.extend([px[2], px[1], px[0]]);
        }
        out.resize(at + row, 0);
    }
    out
}

/// An image shown turned is embedded as its turned pixels are: a stored
/// picture with EXIF's 6 gives the vector its pixels turned a quarter
/// clockwise give as they are, to the bit, and not the vector it gives
/// unturned.
#[test]
fn an_image_is_embedded_as_it_is_shown() {
    let (w, h) = (96u32, 64u32);
    let rgb: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).flat_map(move |x| [(x * 255 / w) as u8, (y * 255 / h) as u8, 40]))
        .collect();
    let (turned, tw, th) = datalib_embedder::turn_rgb(&rgb, w, h, 6).unwrap();
    assert_eq!((tw, th), (h, w));
    let mut embedder = open_with_images();
    let as_stored = bmp(&rgb, w, h);
    let shown = embedded(embedder.embed_image(&as_stored, 6).unwrap()).0;
    let pre_turned = embedded(embedder.embed_image(&bmp(&turned, tw, th), 1).unwrap()).0;
    let unturned = embedded(embedder.embed_image(&as_stored, 1).unwrap()).0;
    assert_eq!(shown, pre_turned);
    assert_ne!(shown, unturned);
}

/// The rate on images, the TNG three in turn, on every core. Not a check:
/// run it with `--test_arg=--ignored --test_output=all`.
#[test]
#[ignore]
fn measure_image_rate() {
    let threads = std::thread::available_parallelism().unwrap().get() as u32;
    for device in [Device::Cpu, Device::Best] {
        let mut embedder = Embedder::open(&runfile("EMBED_MODEL_RLOC"), device, threads).unwrap();
        embedder
            .open_images(&runfile("PROJECTOR_RLOC"), IMAGE_TOKENS)
            .unwrap();
        let images: Vec<Vec<u8>> = images().iter().map(|p| image_bytes(p)).collect();
        embedded(embedder.embed_image(&images[0], 1).unwrap());
        let n = 12;
        let started = std::time::Instant::now();
        for i in 0..n {
            embedded(embedder.embed_image(&images[i % images.len()], 1).unwrap());
        }
        let secs = started.elapsed().as_secs_f64();
        writeln!(
            std::io::stderr(),
            "{device:?}: {threads} threads: {:.2} images/s",
            n as f64 / secs
        )
        .unwrap();
    }
}

/// The rate on 3,600-byte inputs, the chunk budget, on every core. Not a
/// check: run it with `--test_arg=--ignored --test_output=all`.
#[test]
#[ignore]
fn measure_rate() {
    let text = "The away team beamed down to the surface at dawn, and the tricorder readings were unusual. "
        .repeat(40);
    let text = format::document(&text[..3600], Some("Log"));
    let threads = std::thread::available_parallelism().unwrap().get() as u32;
    for device in [Device::Cpu, Device::Best] {
        let mut embedder = Embedder::open(&runfile("EMBED_MODEL_RLOC"), device, threads).unwrap();
        let tokens = embedder.tokenize(&text).unwrap();
        embedder.embed_tokens(&tokens).unwrap();
        let n = 40;
        let started = std::time::Instant::now();
        for _ in 0..n {
            embedder.embed_tokens(&tokens).unwrap();
        }
        let secs = started.elapsed().as_secs_f64();
        writeln!(
            std::io::stderr(),
            "{device:?}: {} tokens per input, {threads} threads: {:.1} inputs/s",
            tokens.len(),
            n as f64 / secs
        )
        .unwrap();
    }
}
