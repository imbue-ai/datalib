//! Text and images to vectors, in process: llama.cpp (`third-party/llama_cpp`)
//! running a GGUF embedding model, and its image projector, behind a small C
//! shim (`csrc/embedder.cpp`).
//! `tests/parity.rs` holds the vectors against a golden of the model's
//! reference implementation.

use std::ffi::{c_char, CString};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::OnceLock;

use anyhow::{bail, Context, Result};
use datalib_env::DATALIB_EMBED_THREADS;
pub use datalib_image_decode::DECODES;
use datalib_image_decode::{Decoded, Rgb, Turned};

mod ffi {
    use std::ffi::c_char;

    #[repr(C)]
    pub struct Embedder {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct Tokenizer {
        _private: [u8; 0],
    }

    extern "C" {
        pub fn dl_embedder_open(
            model_path: *const c_char,
            n_ctx: i32,
            n_threads: i32,
            use_gpu: i32,
            n_seq_max: i32,
            n_tokens: i32,
            err: *mut c_char,
            err_len: usize,
        ) -> *mut Embedder;
        pub fn dl_embedder_device_for(use_gpu: i32) -> *const c_char;
        pub fn dl_embedder_load_module(
            path: *const c_char,
            err: *mut c_char,
            err_len: usize,
        ) -> i32;
        pub fn dl_embedder_can_load(name: *const c_char) -> i32;
        pub fn dl_embedder_gpu_available() -> i32;
        pub fn dl_embedder_close(e: *mut Embedder);
        pub fn dl_embedder_device(e: *const Embedder) -> *const c_char;
        pub fn dl_embedder_n_embd(e: *const Embedder) -> i32;
        pub fn dl_embedder_n_ctx(e: *const Embedder) -> i32;
        pub fn dl_embedder_n_seq_max(e: *const Embedder) -> i32;
        pub fn dl_embedder_n_tokens(e: *const Embedder) -> i32;
        pub fn dl_embedder_keeps_cache(e: *const Embedder) -> i32;
        pub fn dl_embedder_tokenize(
            e: *const Embedder,
            text: *const c_char,
            text_len: i32,
            out: *mut i32,
            cap: i32,
        ) -> i32;
        pub fn dl_tokenizer_open(
            model_path: *const c_char,
            err: *mut c_char,
            err_len: usize,
        ) -> *mut Tokenizer;
        pub fn dl_tokenizer_close(t: *mut Tokenizer);
        pub fn dl_tokenizer_ends(
            t: *const Tokenizer,
            text: *const c_char,
            text_len: i32,
            out: *mut i32,
            cap: i32,
        ) -> i32;
        pub fn dl_embedder_embed(
            e: *mut Embedder,
            tokens: *const i32,
            n: i32,
            out: *mut f32,
            err: *mut c_char,
            err_len: usize,
        ) -> i32;
        pub fn dl_embedder_embed_seqs(
            e: *mut Embedder,
            tokens: *const i32,
            lens: *const i32,
            n_seqs: i32,
            out: *mut f32,
            err: *mut c_char,
            err_len: usize,
        ) -> i32;
        pub fn dl_embedder_open_images(
            e: *mut Embedder,
            mmproj_path: *const c_char,
            image_tokens: i32,
            err: *mut c_char,
            err_len: usize,
        ) -> i32;
        pub fn dl_embedder_embed_image(
            e: *mut Embedder,
            bytes: *const u8,
            len: usize,
            orientation: i32,
            out: *mut f32,
            err: *mut c_char,
            err_len: usize,
        ) -> i32;
        pub fn dl_embedder_embed_rgb(
            e: *mut Embedder,
            rgb: *const u8,
            nx: u32,
            ny: u32,
            orientation: i32,
            out: *mut f32,
            err: *mut c_char,
            err_len: usize,
        ) -> i32;
        pub fn dl_embedder_turn_rgb(
            rgb: *const u8,
            nx: u32,
            ny: u32,
            orientation: i32,
            out: *mut u8,
            out_nx: *mut u32,
            out_ny: *mut u32,
        ) -> i32;
    }
}

/// The context the model is opened with: twice the longest chunk, a
/// quarter of the 8,192 tokens EmbeddingGemma 2 reads (README.md § "The
/// model").
pub const CONTEXT_TOKENS: i32 = 2048;

/// Where the model runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    Cpu,
    /// The GPU where there is one (Metal on a mac; CUDA on gnu Linux, when
    /// [`cuda_module_report`] loaded the module), else the CPU.
    Best,
}

/// How many prompts one call to the model takes, and how many tokens they
/// may be in all. The model keeps no cache, so a call attends over all of
/// its tokens, the prompts masked from each other: its time and scratch
/// memory grow with the square of `tokens`. A budget of one full prompt's
/// tokens costs no more than one long prompt alone and lets short ones
/// share a call. `tokens` below [`CONTEXT_TOKENS`] is raised to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Batching {
    pub prompts: usize,
    pub tokens: usize,
}

impl Batching {
    /// One prompt per call, as qmd embedded.
    pub const ONE: Batching = Batching {
        prompts: 1,
        tokens: CONTEXT_TOKENS as usize,
    };

    /// What a device runs best with, by the name [`device_for`] gives.
    /// Metal gained nothing from sharing a call, and more tokens per call
    /// only took more memory; CUDA ran 15% (T4) to 80% (A100) faster at 8
    /// prompts in one context's tokens, and slower at any larger budget
    /// (docs/dev/embed_on_modal.md § "Measured on Modal").
    pub fn for_device(device: &str) -> Batching {
        if device == "CPU" || device.starts_with("MTL") {
            Batching::ONE
        } else {
            Batching {
                prompts: 8,
                tokens: CONTEXT_TOKENS as usize,
            }
        }
    }
}

/// The device [`Embedder::open`] would choose: `CPU`, or the GPU's name.
pub fn device_for(device: Device) -> String {
    if device == Device::Best {
        cuda_module_report();
    }
    let name = unsafe { ffi::dl_embedder_device_for(i32::from(device == Device::Best)) };
    unsafe { std::ffi::CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

/// `lens` cut into consecutive runs, each at most `b.prompts` long and
/// `b.tokens` in sum, but never empty: a length over the budget runs alone.
pub fn pack(lens: &[usize], b: Batching) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut sum = 0;
    for (i, &len) in lens.iter().enumerate() {
        let full = i - start == b.prompts.max(1) || sum + len > b.tokens;
        if i > start && full {
            out.push(start..i);
            start = i;
            sum = 0;
        }
        sum += len;
    }
    if start < lens.len() {
        out.push(start..lens.len());
    }
    out
}

/// Whether this build and machine offer a GPU.
pub fn gpu_available() -> bool {
    unsafe { ffi::dl_embedder_gpu_available() != 0 }
}

/// Adds the ggml backend module at exactly `path` to the devices
/// [`Device::Best`] chooses from; the count of devices it offers.
pub fn load_gpu_module(path: &Path) -> Result<usize> {
    let c_path = CString::new(path.as_os_str().as_encoded_bytes())
        .context("a module path with a NUL in it")?;
    let mut err = [0 as c_char; 512];
    let n = unsafe { ffi::dl_embedder_load_module(c_path.as_ptr(), err.as_mut_ptr(), err.len()) };
    if n < 0 {
        bail!("{}", message(&err));
    }
    Ok(usize::try_from(n)?)
}

/// Whether the dynamic loader can load the library `name` names.
pub fn can_load(name: &str) -> bool {
    let Ok(name) = CString::new(name) else {
        return false;
    };
    unsafe { ffi::dl_embedder_can_load(name.as_ptr()) != 0 }
}

/// Where a process finds `libggml-cuda.so`, or why it has none, asking
/// [`can_load`] about the libraries the module needs. The one there is,
/// `datalib_runtime::cuda_module::find`, knows the release's layout; it
/// is handed in rather than linked so the embedder depends on no layout,
/// and `//tests/fixtures:ingested_tng_vectors`, which links the embedder
/// alone, does not embed again when that layout changes.
pub type FindCudaModule = fn(can_load: fn(&str) -> bool) -> Result<PathBuf, String>;

static FIND_CUDA_MODULE: OnceLock<FindCudaModule> = OnceLock::new();

/// Let [`Device::Best`] run on CUDA, with the module `find` names. Called
/// once, early, by a binary that embeds on a GPU, before its first open;
/// a second call is ignored.
pub fn look_for_cuda_module(find: FindCudaModule) {
    let _ = FIND_CUDA_MODULE.set(find);
}

/// What became of the CUDA module, decided once per process on the first
/// [`Device::Best`] open: `None` on a build that does not look for one
/// (macOS, musl). The module is the one [`look_for_cuda_module`]'s
/// `find` names; never one on the loader's search path, which would run
/// whatever library it found first.
pub fn cuda_module_report() -> Option<&'static str> {
    static REPORT: OnceLock<Option<String>> = OnceLock::new();
    REPORT
        .get_or_init(|| {
            if !cfg!(all(target_os = "linux", target_env = "gnu")) {
                return None;
            }
            let Some(find) = FIND_CUDA_MODULE.get() else {
                return Some("no CUDA module: this program does not look for one".into());
            };
            Some(match find(can_load) {
                Err(why) => why,
                Ok(path) => match load_gpu_module(&path) {
                    Ok(n) => format!("loaded {}: {n} CUDA device(s)", path.display()),
                    Err(e) => format!("could not load {}: {e:#}", path.display()),
                },
            })
        })
        .as_deref()
}

/// A loaded model and one context over it. One still open when the
/// process exits is freed then (README § "Exit"), so it may live in a static.
pub struct Embedder {
    raw: NonNull<ffi::Embedder>,
    dim: usize,
    context: usize,
    batching: Batching,
}

// The context is used from one thread at a time: `embed` takes `&mut self`,
// and tokenizing reads only the model's vocabulary.
unsafe impl Send for Embedder {}

impl Embedder {
    /// `threads` of 0 is [`DATALIB_EMBED_THREADS`] where it is set and
    /// llama.cpp's own choice where not; the batching is the device's own
    /// ([`Batching::for_device`]).
    pub fn open(model: &Path, device: Device, threads: u32) -> Result<Embedder> {
        let batching = Batching::for_device(&device_for(device));
        Embedder::open_with(model, device, threads, batching)
    }

    pub fn open_with(
        model: &Path,
        device: Device,
        threads: u32,
        batching: Batching,
    ) -> Result<Embedder> {
        if device == Device::Best {
            cuda_module_report();
        }
        let threads = threads_to_use(
            threads,
            std::env::var(DATALIB_EMBED_THREADS).ok().as_deref(),
        )?;
        let path = CString::new(model.as_os_str().as_encoded_bytes())
            .context("a model path with a NUL in it")?;
        let mut err = [0 as c_char; 256];
        let raw = unsafe {
            ffi::dl_embedder_open(
                path.as_ptr(),
                CONTEXT_TOKENS,
                i32::try_from(threads)?,
                i32::from(device == Device::Best),
                i32::try_from(batching.prompts.max(1))?,
                i32::try_from(batching.tokens)?,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        let Some(raw) = NonNull::new(raw) else {
            bail!("open {}: {}", model.display(), message(&err));
        };
        let dim = unsafe { ffi::dl_embedder_n_embd(raw.as_ptr()) };
        let context = unsafe { ffi::dl_embedder_n_ctx(raw.as_ptr()) };
        let prompts = unsafe { ffi::dl_embedder_n_seq_max(raw.as_ptr()) };
        let tokens = unsafe { ffi::dl_embedder_n_tokens(raw.as_ptr()) };
        Ok(Embedder {
            raw,
            dim: usize::try_from(dim)?,
            context: usize::try_from(context)?,
            batching: Batching {
                prompts: usize::try_from(prompts)?,
                tokens: usize::try_from(tokens)?,
            },
        })
    }

    /// Whether llama.cpp keeps a cache for the model. Without one, a call
    /// attends over every token in it ([`Batching`]).
    pub fn keeps_cache(&self) -> bool {
        unsafe { ffi::dl_embedder_keeps_cache(self.raw.as_ptr()) != 0 }
    }

    /// The batching the context was made with, as llama.cpp took it.
    pub fn batching(&self) -> Batching {
        self.batching
    }

    /// What the model runs on: `CPU`, or the GPU's name (`MTL0` on a mac,
    /// `CUDA0`).
    pub fn device(&self) -> String {
        let name = unsafe { std::ffi::CStr::from_ptr(ffi::dl_embedder_device(self.raw.as_ptr())) };
        name.to_string_lossy().into_owned()
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    /// How many tokens one input may be, BOS and EOS included.
    pub fn context(&self) -> usize {
        self.context
    }

    /// The tokens `embed` would run for `text`, BOS and EOS included.
    pub fn tokenize(&self, text: &str) -> Result<Vec<i32>> {
        let len = i32::try_from(text.len()).context("a text over 2 GB")?;
        let mut out = vec![0i32; text.len() / 2 + 8];
        loop {
            let cap = i32::try_from(out.len())?;
            let n = unsafe {
                ffi::dl_embedder_tokenize(
                    self.raw.as_ptr(),
                    text.as_ptr().cast(),
                    len,
                    out.as_mut_ptr(),
                    cap,
                )
            };
            if n < 0 {
                bail!("llama.cpp could not tokenize the text");
            }
            let n = n as usize;
            if n <= out.len() {
                out.truncate(n);
                return Ok(out);
            }
            out.resize(n, 0);
        }
    }

    /// The embedding of `text`, as the model's pooling leaves it (not unit
    /// length). Fails on a text longer than the context.
    pub fn embed(&mut self, text: &str) -> Result<Vec<f32>> {
        let tokens = self.tokenize(text)?;
        self.embed_tokens(&tokens)
    }

    /// [`Self::embed`], with a text longer than the context cut to fit
    /// first, as qmd did; and whether it was cut.
    pub fn embed_fitted(&mut self, text: &str) -> Result<(Vec<f32>, bool)> {
        let tokens = self.tokenize(text)?;
        let (tokens, cut) = fit(tokens, self.context);
        Ok((self.embed_tokens(&tokens)?, cut))
    }

    /// [`Self::embed_fitted`] of each text, as many to a call as the
    /// batching allows.
    pub fn embed_fitted_many<S: AsRef<str>>(
        &mut self,
        texts: &[S],
    ) -> Result<Vec<(Vec<f32>, bool)>> {
        let fitted = texts
            .iter()
            .map(|t| Ok(fit(self.tokenize(t.as_ref())?, self.context)))
            .collect::<Result<Vec<_>>>()?;
        let lens: Vec<usize> = fitted.iter().map(|(tokens, _)| tokens.len()).collect();
        let mut out = Vec::with_capacity(texts.len());
        for run in pack(&lens, self.batching) {
            let vectors = self.embed_runs(&fitted[run.clone()])?;
            out.extend(
                vectors
                    .into_iter()
                    .zip(fitted[run].iter().map(|(_, cut)| *cut)),
            );
        }
        Ok(out)
    }

    fn embed_runs(&mut self, inputs: &[(Vec<i32>, bool)]) -> Result<Vec<Vec<f32>>> {
        let tokens: Vec<i32> = inputs.iter().flat_map(|(t, _)| t.iter().copied()).collect();
        let lens = inputs
            .iter()
            .map(|(t, _)| i32::try_from(t.len()))
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = vec![0f32; self.dim * inputs.len()];
        let mut err = [0 as c_char; 256];
        let rc = unsafe {
            ffi::dl_embedder_embed_seqs(
                self.raw.as_ptr(),
                tokens.as_ptr(),
                lens.as_ptr(),
                i32::try_from(inputs.len())?,
                out.as_mut_ptr(),
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc != 0 {
            bail!(
                "embed {} inputs, {} tokens: {}",
                inputs.len(),
                tokens.len(),
                message(&err)
            );
        }
        Ok(out.chunks(self.dim).map(<[f32]>::to_vec).collect())
    }

    /// Reads the image projector made for this model, onto the model's
    /// device, so [`Self::embed_image`] can run. Each image is scaled to as
    /// near `image_tokens` tokens as its shape allows
    /// (`datalib_runtime::models::IMAGE_TOKENS`, the one budget a library uses).
    pub fn open_images(&mut self, projector: &Path, image_tokens: u32) -> Result<()> {
        let path = CString::new(projector.as_os_str().as_encoded_bytes())
            .context("a projector path with a NUL in it")?;
        let mut err = [0 as c_char; 256];
        let rc = unsafe {
            ffi::dl_embedder_open_images(
                self.raw.as_ptr(),
                path.as_ptr(),
                i32::try_from(image_tokens)?,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc != 0 {
            bail!("open {}: {}", projector.display(), message(&err));
        }
        Ok(())
    }

    /// The embedding of one encoded image, in the same space as a text's,
    /// shown turned as EXIF's `orientation` says ([`turn_rgb`]). llama.cpp
    /// decodes JPEG, PNG, GIF and BMP; `datalib_image_decode` the rest it
    /// can ([`datalib_image_decode::DECODES`]).
    pub fn embed_image(&mut self, bytes: &[u8], orientation: u16) -> Result<Image> {
        check_orientation(orientation)?;
        match datalib_image_decode::decode(bytes) {
            Decoded::NotOurs => self.embed_encoded(bytes, orientation),
            Decoded::Refused(why) => Ok(Image::NotDecoded { why }),
            Decoded::Pixels(rgb, Turned::AsStored) => self.embed_rgb(&rgb, orientation),
            Decoded::Pixels(rgb, Turned::AsShown) => self.embed_rgb(&rgb, 1),
        }
    }

    fn embed_encoded(&mut self, bytes: &[u8], orientation: u16) -> Result<Image> {
        let mut out = vec![0f32; self.dim];
        let mut err = [0 as c_char; 256];
        let rc = unsafe {
            ffi::dl_embedder_embed_image(
                self.raw.as_ptr(),
                bytes.as_ptr(),
                bytes.len(),
                i32::from(orientation),
                out.as_mut_ptr(),
                err.as_mut_ptr(),
                err.len(),
            )
        };
        match rc {
            -2 => Ok(Image::NotDecoded { why: message(&err) }),
            n if n > 0 => Ok(Image::Embedded {
                vector: out,
                tokens: usize::try_from(n)?,
            }),
            _ => bail!("embed an image of {} bytes: {}", bytes.len(), message(&err)),
        }
    }

    fn embed_rgb(&mut self, rgb: &Rgb, orientation: u16) -> Result<Image> {
        if rgb.pixels.len() != 3 * rgb.width as usize * rgb.height as usize {
            bail!(
                "{} bytes for {}x{} pixels of three bytes",
                rgb.pixels.len(),
                rgb.width,
                rgb.height
            );
        }
        let mut out = vec![0f32; self.dim];
        let mut err = [0 as c_char; 256];
        let rc = unsafe {
            ffi::dl_embedder_embed_rgb(
                self.raw.as_ptr(),
                rgb.pixels.as_ptr(),
                rgb.width,
                rgb.height,
                i32::from(orientation),
                out.as_mut_ptr(),
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc <= 0 {
            bail!(
                "embed an image of {}x{} pixels: {}",
                rgb.width,
                rgb.height,
                message(&err)
            );
        }
        Ok(Image::Embedded {
            vector: out,
            tokens: usize::try_from(rc)?,
        })
    }

    pub fn embed_tokens(&mut self, tokens: &[i32]) -> Result<Vec<f32>> {
        let mut out = vec![0f32; self.dim];
        let mut err = [0 as c_char; 256];
        let rc = unsafe {
            ffi::dl_embedder_embed(
                self.raw.as_ptr(),
                tokens.as_ptr(),
                i32::try_from(tokens.len())?,
                out.as_mut_ptr(),
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc != 0 {
            bail!("embed {} tokens: {}", tokens.len(), message(&err));
        }
        Ok(out)
    }
}

fn check_orientation(orientation: u16) -> Result<()> {
    if !(1..=8).contains(&orientation) {
        bail!("EXIF's orientation is 1 to 8, not {orientation}");
    }
    Ok(())
}

/// `rgb`, `nx` by `ny` pixels of three bytes each, as EXIF's `orientation`
/// says to show it: 1 as stored, 6 turned a quarter clockwise, and the
/// rest of the eight. Returns the pixels and their width and height. A
/// decoder reads no EXIF, so [`Embedder::embed_image`] turns an image
/// this way after decoding it.
pub fn turn_rgb(rgb: &[u8], nx: u32, ny: u32, orientation: u16) -> Result<(Vec<u8>, u32, u32)> {
    check_orientation(orientation)?;
    let len = 3 * nx as usize * ny as usize;
    if rgb.len() != len {
        bail!("{} bytes for {nx}x{ny} pixels of three bytes", rgb.len());
    }
    let mut out = vec![0u8; len];
    let (mut w, mut h) = (0u32, 0u32);
    let rc = unsafe {
        ffi::dl_embedder_turn_rgb(
            rgb.as_ptr(),
            nx,
            ny,
            i32::from(orientation),
            out.as_mut_ptr(),
            &mut w,
            &mut h,
        )
    };
    if rc != 0 {
        bail!("turn {nx}x{ny} pixels to orientation {orientation}");
    }
    Ok((out, w, h))
}

/// What one image came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Image {
    /// Its embedding, as the model's pooling leaves it, and the tokens it
    /// was evaluated as: the image's own and the five that frame it.
    Embedded { vector: Vec<f32>, tokens: usize },
    /// Bytes llama.cpp does not decode as an image (it reads JPEG, PNG, GIF
    /// and BMP), and its reason.
    NotDecoded { why: String },
}

/// The model's tokenizer alone, read from the model file without its
/// weights: what the chunker counts its budget in, where nothing is
/// embedded.
pub struct Tokenizer {
    raw: NonNull<ffi::Tokenizer>,
}

// llama.cpp's vocabulary is read-only once loaded, and each tokenize call
// works on state of its own.
unsafe impl Send for Tokenizer {}
unsafe impl Sync for Tokenizer {}

impl Tokenizer {
    pub fn open(model: &Path) -> Result<Tokenizer> {
        let path = CString::new(model.as_os_str().as_encoded_bytes())
            .context("a model path with a NUL in it")?;
        let mut err = [0 as c_char; 256];
        let raw = unsafe { ffi::dl_tokenizer_open(path.as_ptr(), err.as_mut_ptr(), err.len()) };
        let Some(raw) = NonNull::new(raw) else {
            bail!("open {}: {}", model.display(), message(&err));
        };
        Ok(Tokenizer { raw })
    }

    /// Where each of `text`'s tokens ends, as a byte offset into `text`,
    /// without BOS and EOS: its length is the token count, and its last
    /// offset is `text.len()`. A token can end inside a character, where
    /// the model spells it in bytes.
    pub fn ends(&self, text: &str) -> Result<Vec<usize>> {
        let len = i32::try_from(text.len()).context("a text over 2 GB")?;
        let mut out = vec![0i32; text.len() / 2 + 8];
        loop {
            let cap = i32::try_from(out.len())?;
            let n = unsafe {
                ffi::dl_tokenizer_ends(
                    self.raw.as_ptr(),
                    text.as_ptr().cast(),
                    len,
                    out.as_mut_ptr(),
                    cap,
                )
            };
            if n == -2 {
                bail!("a token's piece does not line up with the text");
            }
            if n < 0 {
                bail!("llama.cpp could not tokenize the text");
            }
            let n = n as usize;
            if n > out.len() {
                out.resize(n, 0);
                continue;
            }
            out.truncate(n);
            let ends: Vec<usize> = out.into_iter().map(|e| e as usize).collect();
            let covered = ends.last().copied().unwrap_or(0);
            if covered != text.len() {
                bail!(
                    "the tokens' pieces are {covered} bytes, the text {}: \
                     the tokenizer changed the text",
                    text.len()
                );
            }
            return Ok(ends);
        }
    }
}

impl Drop for Tokenizer {
    fn drop(&mut self) {
        unsafe { ffi::dl_tokenizer_close(self.raw.as_ptr()) }
    }
}

impl Drop for Embedder {
    fn drop(&mut self) {
        unsafe { ffi::dl_embedder_close(self.raw.as_ptr()) }
    }
}

/// The threads an embedder computes on: what its caller asked for, or,
/// where that is llama.cpp's own choice (0), what [`DATALIB_EMBED_THREADS`]
/// says. A value that is not a count fails rather than being ignored.
pub fn threads_to_use(asked: u32, from_env: Option<&str>) -> Result<u32> {
    match (asked, from_env) {
        (0, Some(value)) => value
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|&n| n > 0)
            .with_context(|| format!("{DATALIB_EMBED_THREADS}={value:?} is not a thread count")),
        _ => Ok(asked),
    }
}

fn message(err: &[c_char]) -> String {
    let bytes: Vec<u8> = err
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `tokens` cut to `context`, its last token (the end of input) kept last,
/// and whether anything was cut.
pub fn fit(mut tokens: Vec<i32>, context: usize) -> (Vec<i32>, bool) {
    if tokens.len() <= context || context == 0 {
        return (tokens, false);
    }
    let last = tokens[tokens.len() - 1];
    tokens.truncate(context - 1);
    tokens.push(last);
    (tokens, true)
}

#[cfg(test)]
mod tests {
    use super::{can_load, fit, load_gpu_module, pack, threads_to_use, turn_rgb, Batching};

    /// Each of EXIF's eight turns of a 3×2 picture whose pixels are the
    /// letters `abc` over `def`, as the EXIF specification draws them.
    #[test]
    fn every_exif_turn_shows_the_picture_as_the_specification_draws_it() {
        let rgb: Vec<u8> = b"abcdef".iter().flat_map(|&c| [c, c, c]).collect();
        let shown = |orientation| {
            let (out, w, h) = turn_rgb(&rgb, 3, 2, orientation).unwrap();
            let letters: Vec<u8> = out.chunks(3).map(|px| px[0]).collect();
            let rows: Vec<String> = letters
                .chunks(w as usize)
                .map(|r| String::from_utf8(r.to_vec()).unwrap())
                .collect();
            assert_eq!(rows.len(), h as usize);
            rows.join("/")
        };
        for (orientation, want) in [
            (1, "abc/def"),
            (2, "cba/fed"),
            (3, "fed/cba"),
            (4, "def/abc"),
            (5, "ad/be/cf"),
            (6, "da/eb/fc"),
            (7, "fc/eb/da"),
            (8, "cf/be/ad"),
        ] {
            assert_eq!(shown(orientation), want, "orientation {orientation}");
        }
        assert!(turn_rgb(&rgb, 3, 2, 0).is_err());
        assert!(turn_rgb(&rgb, 3, 2, 9).is_err());
        assert!(turn_rgb(&rgb[1..], 3, 2, 1).is_err());
    }

    /// The tests' cap reaches an embedder whose caller left the count to
    /// llama.cpp, never one that asked for its own, and a typo fails.
    #[test]
    fn the_thread_cap_fills_in_only_where_the_caller_left_it_open() {
        assert_eq!(threads_to_use(0, None).unwrap(), 0);
        assert_eq!(threads_to_use(0, Some("1")).unwrap(), 1);
        assert_eq!(threads_to_use(2, Some("1")).unwrap(), 2);
        assert!(threads_to_use(0, Some("one")).is_err());
        assert!(threads_to_use(0, Some("0")).is_err());
    }

    #[test]
    fn prompts_share_a_call_up_to_its_count_and_its_tokens() {
        let b = Batching {
            prompts: 3,
            tokens: 100,
        };
        assert_eq!(pack(&[10, 20, 30, 40, 5], b), vec![0..3, 3..5]);
        assert_eq!(pack(&[60, 50, 40, 10], b), vec![0..1, 1..4]);
        assert_eq!(pack(&[150, 10], b), vec![0..1, 1..2], "too long runs alone");
        assert_eq!(pack(&[1, 1, 1], Batching::ONE), vec![0..1, 1..2, 2..3]);
        assert!(pack(&[], b).is_empty());
    }

    /// How the embedder asks whether there is an NVIDIA driver to fetch
    /// the module for: a library that loads says so, and one that is not
    /// there does not.
    #[test]
    fn can_load_asks_the_dynamic_loader() {
        let libc = if cfg!(target_os = "macos") {
            "/usr/lib/libSystem.B.dylib"
        } else {
            "libc.so.6"
        };
        assert!(can_load(libc));
        assert!(!can_load("libdatalib-no-such-library.so.1"));
    }

    /// A module that will not load says why, in the loader's words.
    #[test]
    fn a_module_that_will_not_load_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("libggml-cuda.so");
        let err = load_gpu_module(&missing).unwrap_err().to_string();
        assert!(err.contains("libggml-cuda.so"), "{err}");

        let not_a_library = dir.path().join("not-a-library.so");
        std::fs::write(&not_a_library, b"not an ELF file").unwrap();
        let err = load_gpu_module(&not_a_library).unwrap_err().to_string();
        assert!(!err.is_empty());
    }

    #[test]
    fn a_long_input_is_cut_to_the_context_keeping_its_end() {
        assert_eq!(
            fit(vec![2, 10, 11, 12, 1], 5),
            (vec![2, 10, 11, 12, 1], false)
        );
        assert_eq!(
            fit(vec![2, 10, 11, 12, 13, 1], 4),
            (vec![2, 10, 11, 1], true)
        );
    }
}

/// ggml picks its SIMD kernels when it is compiled, and these answer from
/// the same `#if`s, so they say what the linked ggml was built with.
#[cfg(test)]
mod simd {
    #[cfg(target_arch = "x86_64")]
    extern "C" {
        fn ggml_cpu_has_avx2() -> i32;
        fn ggml_cpu_has_fma() -> i32;
        fn ggml_cpu_has_f16c() -> i32;
    }

    #[cfg(target_arch = "aarch64")]
    extern "C" {
        fn ggml_cpu_has_neon() -> i32;
    }

    /// Without `X86_COPTS` in llama_cpp.BUILD, ggml builds its SSE2
    /// baseline and the fixture's embed took 30-48 minutes on CI.
    #[test]
    #[cfg(target_arch = "x86_64")]
    fn ggml_is_built_with_avx2_fma_and_f16c() {
        let built = unsafe { (ggml_cpu_has_avx2(), ggml_cpu_has_fma(), ggml_cpu_has_f16c()) };
        assert_eq!(built, (1, 1, 1), "ggml's (AVX2, FMA, F16C)");
    }

    #[test]
    #[cfg(target_arch = "aarch64")]
    fn ggml_is_built_with_neon() {
        assert_eq!(unsafe { ggml_cpu_has_neon() }, 1);
    }
}
