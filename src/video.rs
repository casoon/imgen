//! `imgen video`: short MP4 clips from a prompt and optional start/end images (Gemini Omni
//! Flash or Higgsfield).
//!
//! Everything is checked before the first request: model limits, input files, output files and
//! the cost gate. Gemini's cost is a table estimate; Higgsfield's comes from its estimate
//! endpoint.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::Client;
use serde::Deserialize;
use serde_json::Value;

use crate::backend::gemini::prepare_input;
use crate::backend::gemini::{
    self, video_price_per_second, GeminiBackend, VideoImage, VideoRequest,
};
use crate::backend::higgsfield::{
    video_body, video_model, HiggsfieldBackend, VideoParams, DEFAULT_VIDEO_MODEL,
};
use crate::backend::{Locality, PollOptions};
use crate::security::{ensure_egress, missing_secret, redact, secrets, CloudConsent, SecretStore};

/// Above this estimated total (USD) the run needs `--yes`.
const YES_THRESHOLD_USD: f64 = 1.0;
const DEFAULT_DURATION_S: u32 = 5;
const DEFAULT_ASPECT: &str = "16:9";
const GEMINI_DEFAULT_RESOLUTION: &str = "720p";
const HIGGSFIELD_POLL: PollOptions = PollOptions {
    interval: Duration::from_secs(5),
    timeout: Duration::from_secs(15 * 60),
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum VideoProvider {
    Gemini,
    Higgsfield,
}

impl VideoProvider {
    fn name(self) -> &'static str {
        match self {
            VideoProvider::Gemini => "gemini",
            VideoProvider::Higgsfield => "higgsfield",
        }
    }

    fn default_model(self) -> &'static str {
        match self {
            VideoProvider::Gemini => gemini::VIDEO_MODEL,
            VideoProvider::Higgsfield => DEFAULT_VIDEO_MODEL,
        }
    }
}

/// Make a short MP4 clip from a prompt and optional start and end images (Gemini or Higgsfield).
#[derive(Debug, clap::Args)]
pub struct VideoArgs {
    /// What happens in the clip.
    #[arg(value_name = "PROMPT", conflicts_with = "batch")]
    pub prompt: Option<String>,

    /// The MP4 file to write.
    #[arg(
        long,
        value_name = "FILE",
        required_unless_present = "batch",
        conflicts_with = "batch"
    )]
    pub out: Option<PathBuf>,

    /// Make several clips from a video-lab JSON file (`clips[]` + `gemeinsam`, or one clip).
    #[arg(long, value_name = "FILE")]
    pub batch: Option<PathBuf>,

    /// Directory for the batch clips, named <name>.mp4 [default: the directory of the JSON file].
    #[arg(long, value_name = "DIR", requires = "batch")]
    pub out_dir: Option<PathBuf>,

    /// Provider [default: gemini; with --batch: higgsfield].
    #[arg(long, value_enum)]
    pub provider: Option<VideoProvider>,

    /// Model: gemini-omni-1.2-flash (Gemini), bytedance/seedance-2.5/image-to-video (default),
    /// kling-video/o3/first-last-frame or bytedance/seedance-2.5/reference-to-video (Higgsfield).
    #[arg(long, value_name = "ID")]
    pub model: Option<String>,

    /// Length in seconds [default: 5]. Gemini 3-15 (3-10 with an end image), Seedance 4-30,
    /// Kling 3-15.
    #[arg(long, value_name = "SECONDS")]
    pub duration: Option<u32>,

    /// Aspect ratio, e.g. 16:9 or 9:16 [default: 16:9]. Models that animate a start image keep
    /// its ratio.
    #[arg(long, value_name = "RATIO")]
    pub aspect: Option<String>,

    /// Resolution: 360p, 480p, 720p, 1080p or 4k, as far as the model offers it [default: 720p;
    /// Kling 1080p].
    #[arg(long, value_name = "RES")]
    pub resolution: Option<String>,

    /// Start image (JPEG, PNG, WebP, …); it is uploaded to the provider. Repeatable for
    /// reference-to-video.
    #[arg(long, value_name = "FILE", conflicts_with = "batch")]
    pub image: Vec<PathBuf>,

    /// End image; the clip ends on it. Uploaded to the provider as well.
    #[arg(long, value_name = "FILE", conflicts_with = "batch")]
    pub last_image: Option<PathBuf>,

    /// Generate sound (Higgsfield; off by default). Gemini clips always have sound.
    #[arg(long)]
    pub audio: bool,

    /// Print the estimated cost and stop. Gemini: from a price table, without any request.
    #[arg(long)]
    pub estimate: bool,

    /// Start even if the estimate is over 1 USD or there is no terminal to ask on.
    #[arg(long)]
    pub yes: bool,

    /// Overwrite existing output files.
    #[arg(long)]
    pub force: bool,
}

// ---------------------------------------------------------------------------
// Requests and validation (pure)
// ---------------------------------------------------------------------------

/// What the user asked for one clip, before the model's rules are applied.
#[derive(Debug, Clone, Default, PartialEq)]
struct ClipRequest {
    prompt: Option<String>,
    model: Option<String>,
    duration_s: Option<u32>,
    resolution: Option<String>,
    aspect: Option<String>,
    audio: bool,
    images: Vec<PathBuf>,
    last_image: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq)]
struct Clip {
    name: String,
    out: PathBuf,
    request: ClipRequest,
}

/// A clip with every value decided and checked against the model.
#[derive(Debug, PartialEq)]
struct Spec {
    provider: VideoProvider,
    model: String,
    prompt: Option<String>,
    duration_s: u32,
    resolution: String,
    /// `None` when the model keeps the start image's ratio.
    aspect: Option<String>,
    audio: bool,
    notes: Vec<String>,
}

fn one_of(what: &str, value: &str, allowed: &[&str]) -> Result<()> {
    if allowed.contains(&value) {
        Ok(())
    } else {
        bail!("invalid {what} {value:?}: use {}", allowed.join(", "))
    }
}

fn check_duration(model: &str, d: u32, min: u32, max: u32) -> Result<()> {
    if (min..=max).contains(&d) {
        Ok(())
    } else {
        bail!("{model} makes clips of {min} to {max} seconds, not {d}")
    }
}

/// Apply the provider's and model's rules to `req`.
fn resolve(provider: VideoProvider, req: &ClipRequest) -> Result<Spec> {
    let model = req
        .model
        .clone()
        .unwrap_or_else(|| provider.default_model().to_string());
    let prompt = req.prompt.clone().filter(|p| !p.trim().is_empty());
    let duration_s = req.duration_s.unwrap_or(DEFAULT_DURATION_S);
    let images = req.images.len();
    let last = req.last_image.is_some();
    let mut notes = Vec::new();

    if last && images == 0 {
        bail!("--last-image needs a start image (--image)");
    }

    match provider {
        VideoProvider::Gemini => {
            if !model.starts_with("gemini-omni-") {
                bail!(
                    "{model} is not a Gemini video model; use {}",
                    gemini::VIDEO_MODEL
                );
            }
            if prompt.is_none() {
                bail!("Gemini needs a prompt");
            }
            if images > 1 {
                bail!("Gemini takes one start image (--image), plus an optional --last-image");
            }
            check_duration(&model, duration_s, gemini::VIDEO_MIN_S, gemini::VIDEO_MAX_S)?;
            if images + usize::from(last) == 2 && duration_s > gemini::VIDEO_TWO_IMAGE_MAX_S {
                bail!(
                    "with a start and an end image {model} makes clips of {} to {} seconds, not {duration_s}",
                    gemini::VIDEO_MIN_S,
                    gemini::VIDEO_TWO_IMAGE_MAX_S
                );
            }
            let resolution = req
                .resolution
                .clone()
                .unwrap_or_else(|| GEMINI_DEFAULT_RESOLUTION.into());
            one_of("resolution", &resolution, &gemini::VIDEO_RESOLUTIONS)?;
            let aspect = req.aspect.clone().unwrap_or_else(|| DEFAULT_ASPECT.into());
            one_of("aspect ratio", &aspect, &gemini::VIDEO_RATIOS)?;
            if req.audio {
                notes.push("Gemini clips always have sound; --audio has no effect".into());
            }
            Ok(Spec {
                provider,
                model,
                prompt,
                duration_s,
                resolution,
                aspect: Some(aspect),
                audio: true,
                notes,
            })
        }
        VideoProvider::Higgsfield => {
            let m = video_model(&model)?;
            if prompt.is_none() && m.prompt_required {
                bail!("{} needs a prompt", m.id);
            }
            if images < m.min_images || images > m.max_images {
                bail!(
                    "{} needs {} start image(s) (--image), got {images}",
                    m.id,
                    if m.min_images == m.max_images {
                        m.min_images.to_string()
                    } else {
                        format!("{} to {}", m.min_images, m.max_images)
                    }
                );
            }
            if last && !m.last_image {
                bail!("{} does not take an end image (--last-image)", m.id);
            }
            check_duration(m.id, duration_s, m.min_s, m.max_s)?;
            let resolution = req
                .resolution
                .clone()
                .unwrap_or_else(|| m.default_resolution.into());
            one_of("resolution", &resolution, m.resolutions)?;
            let aspect = if m.ratios.is_empty() {
                if req.aspect.is_some() {
                    notes.push(format!("{} keeps the ratio of the start image", m.id));
                }
                None
            } else {
                let aspect = req.aspect.clone().unwrap_or_else(|| DEFAULT_ASPECT.into());
                one_of("aspect ratio", &aspect, m.ratios)?;
                Some(aspect)
            };
            Ok(Spec {
                provider,
                model,
                prompt,
                duration_s,
                resolution,
                aspect,
                audio: req.audio,
                notes,
            })
        }
    }
}

/// Table estimate for Gemini: seconds times the price of the resolution.
fn gemini_cost(spec: &Spec) -> f64 {
    video_price_per_second(&spec.resolution).unwrap_or_default() * f64::from(spec.duration_s)
}

fn usd(x: f64) -> String {
    if x >= 0.1 {
        format!("${x:.2}")
    } else {
        format!("${x:.3}")
    }
}

/// Refuse to start when the cost needs a `--yes` and there is none.
fn check_gate(total: f64, yes: bool, interactive: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    if !interactive {
        bail!(
            "Estimated cost {}; stdin is not a terminal, so pass --yes to start",
            usd(total)
        );
    }
    if total > YES_THRESHOLD_USD {
        bail!(
            "Estimated cost {} is over {}; pass --yes to start",
            usd(total),
            usd(YES_THRESHOLD_USD)
        );
    }
    Ok(())
}

/// An MP4 starts with an `ftyp` box: size (4 bytes), then the type.
fn check_mp4(bytes: &[u8]) -> Result<()> {
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        Ok(())
    } else {
        bail!("The downloaded file is not an MP4 (no ftyp box)")
    }
}

fn check_overwrite(path: &Path, force: bool) -> Result<()> {
    if !force && path.exists() {
        bail!(
            "{} already exists; use --force to overwrite",
            path.display()
        );
    }
    Ok(())
}

fn write_mp4(path: &Path, bytes: &[u8], force: bool) -> Result<()> {
    check_mp4(bytes)?;
    check_overwrite(path, force)?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("Failed to create {}", dir.display()))?;
    }
    std::fs::write(path, bytes).with_context(|| format!("Failed to write {}", path.display()))
}

// ---------------------------------------------------------------------------
// Batch file (video-lab format)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Clone, Default)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
    #[default]
    None,
}

/// One clip of the file; every field may also come from `gemeinsam`. Other keys (`szene`,
/// `hinweis`, `kapitel`, `einblendung`) are ignored.
#[derive(Debug, Deserialize, Clone, Default)]
struct ClipFile {
    name: Option<String>,
    endpunkt: Option<String>,
    referenz: Option<OneOrMany>,
    endbild: Option<String>,
    prompt: Option<String>,
    dauer_s: Option<u32>,
    aufloesung: Option<String>,
    seitenverhaeltnis: Option<String>,
    ton: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct BatchFile {
    clips: Vec<ClipFile>,
    #[serde(default)]
    gemeinsam: ClipFile,
}

/// A clip name becomes a file name: no separators, no dots at the start.
fn check_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.starts_with('.')
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
    {
        bail!("invalid clip name {name:?}: use a plain file name without a path");
    }
    Ok(())
}

/// The clips of a batch file or of a single-clip file. Image paths are relative to the file's
/// directory; outputs are `<out_dir>/<name>.mp4`. `fallback` supplies what neither the clip nor
/// `gemeinsam` set (the command line options).
fn parse_batch(
    json: &str,
    file: &Path,
    out_dir: Option<&Path>,
    fallback: &ClipRequest,
) -> Result<Vec<Clip>> {
    let dir = file
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let value: Value = serde_json::from_str(json)
        .with_context(|| format!("{} is not valid JSON", file.display()))?;
    let (clips, common) = if value.get("clips").is_some() {
        let batch: BatchFile = serde_json::from_value(value)
            .with_context(|| format!("{} is not a valid clip list", file.display()))?;
        (batch.clips, batch.gemeinsam)
    } else {
        let mut clip: ClipFile = serde_json::from_value(value)
            .with_context(|| format!("{} is not a valid clip", file.display()))?;
        if clip.name.is_none() {
            let parent = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
            clip.name = parent.file_name().map(|n| n.to_string_lossy().into_owned());
        }
        (vec![clip], ClipFile::default())
    };
    if clips.is_empty() {
        bail!("{} has no clips", file.display());
    }

    let out_dir = out_dir.unwrap_or(dir);
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::new();
    for (i, c) in clips.into_iter().enumerate() {
        let name = c
            .name
            .clone()
            .or_else(|| common.name.clone())
            .ok_or_else(|| anyhow!("clip {} has no name", i + 1))?;
        check_name(&name)?;
        if !seen.insert(name.clone()) {
            bail!("clip name {name:?} appears twice");
        }
        let referenz = match c.referenz.clone().or_else(|| common.referenz.clone()) {
            Some(OneOrMany::One(p)) => vec![p],
            Some(OneOrMany::Many(ps)) => ps,
            Some(OneOrMany::None) | None => Vec::new(),
        };
        let request = ClipRequest {
            prompt: c
                .prompt
                .or_else(|| common.prompt.clone())
                .or(fallback.prompt.clone()),
            model: c
                .endpunkt
                .or_else(|| common.endpunkt.clone())
                .or(fallback.model.clone()),
            duration_s: c.dauer_s.or(common.dauer_s).or(fallback.duration_s),
            resolution: c
                .aufloesung
                .or_else(|| common.aufloesung.clone())
                .or(fallback.resolution.clone()),
            aspect: c
                .seitenverhaeltnis
                .or_else(|| common.seitenverhaeltnis.clone())
                .or(fallback.aspect.clone()),
            audio: c.ton.or(common.ton).unwrap_or(fallback.audio),
            images: referenz.iter().map(|p| dir.join(p)).collect(),
            last_image: c
                .endbild
                .or_else(|| common.endbild.clone())
                .map(|p| dir.join(p)),
        };
        result.push(Clip {
            out: out_dir.join(format!("{name}.mp4")),
            name,
            request,
        });
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// Running
// ---------------------------------------------------------------------------

struct Job {
    clip: Clip,
    spec: Spec,
    /// The start image(s), then the end image.
    images: Vec<Loaded>,
}

struct Loaded {
    mime: &'static str,
    bytes: Vec<u8>,
    path: PathBuf,
}

fn load_image(path: &Path) -> Result<Loaded> {
    let bytes =
        std::fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?;
    let (bytes, mime, _, _) = prepare_input(bytes)
        .with_context(|| format!("{} is not a usable image", path.display()))?;
    Ok(Loaded {
        mime,
        bytes,
        path: path.to_path_buf(),
    })
}

fn build_clips(args: &VideoArgs) -> Result<Vec<Clip>> {
    let fallback = ClipRequest {
        prompt: args.prompt.clone(),
        model: args.model.clone(),
        duration_s: args.duration,
        resolution: args.resolution.clone(),
        aspect: args.aspect.clone(),
        audio: args.audio,
        images: args.image.clone(),
        last_image: args.last_image.clone(),
    };
    match &args.batch {
        Some(file) => {
            let json = std::fs::read_to_string(file)
                .with_context(|| format!("Failed to read {}", file.display()))?;
            parse_batch(&json, file, args.out_dir.as_deref(), &fallback)
        }
        None => {
            let out = args.out.clone().context("--out is required")?;
            Ok(vec![Clip {
                name: out
                    .file_stem()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                out,
                request: fallback,
            }])
        }
    }
}

pub async fn run(args: &VideoArgs) -> Result<()> {
    let provider = args.provider.unwrap_or(if args.batch.is_some() {
        VideoProvider::Higgsfield
    } else {
        VideoProvider::Gemini
    });

    let mut jobs = Vec::new();
    for clip in build_clips(args)? {
        let spec =
            resolve(provider, &clip.request).with_context(|| format!("clip {}", clip.name))?;
        check_overwrite(&clip.out, args.force)?;
        let mut images = Vec::new();
        for path in clip.request.images.iter().chain(&clip.request.last_image) {
            images.push(load_image(path)?);
        }
        for note in &spec.notes {
            eprintln!("Note ({}): {note}", clip.name);
        }
        jobs.push(Job { clip, spec, images });
    }

    let need_network = provider == VideoProvider::Higgsfield || !args.estimate;
    if need_network {
        ensure_egress(
            provider.name(),
            Locality::Cloud,
            CloudConsent::ExplicitProvider,
        )?;
    }
    let secret = |name: &str| -> Result<String> {
        Ok(secrets()
            .get(name)
            .with_context(|| missing_secret(name))?
            .expose()
            .to_string())
    };

    let failures = match provider {
        VideoProvider::Gemini => run_gemini(args, &jobs, secret).await?,
        VideoProvider::Higgsfield => run_higgsfield(args, &jobs, secret).await?,
    };

    let total = jobs.len();
    match failures.len() {
        0 => Ok(()),
        _ if total == 1 => Err(anyhow!(failures.into_iter().next().unwrap().1)),
        n => {
            eprintln!("{n} of {total} clips failed:");
            for (name, message) in &failures {
                eprintln!("  {name}: {message}");
            }
            bail!("{n} of {total} clips failed")
        }
    }
}

type Failures = Vec<(String, String)>;

fn print_estimates(jobs: &[Job], costs: &[f64], source: &str) -> f64 {
    let total: f64 = costs.iter().sum();
    if jobs.len() > 1 {
        for (job, cost) in jobs.iter().zip(costs) {
            eprintln!(
                "  {}: {} ({} s, {})",
                job.clip.name,
                usd(*cost),
                job.spec.duration_s,
                job.spec.resolution
            );
        }
    }
    let first = &jobs[0].spec;
    let detail = if jobs.len() == 1 {
        format!(" ({} s, {})", first.duration_s, first.resolution)
    } else {
        format!(" for {} clips", jobs.len())
    };
    eprintln!("Estimated cost: {}{detail}, {source}", usd(total));
    total
}

fn report_failure(failures: &mut Failures, name: &str, error: impl std::fmt::Display) {
    let message = redact(&error.to_string());
    eprintln!("{name}: failed: {message}");
    failures.push((name.to_string(), message));
}

async fn run_gemini(
    args: &VideoArgs,
    jobs: &[Job],
    secret: impl Fn(&str) -> Result<String>,
) -> Result<Failures> {
    let costs: Vec<f64> = jobs.iter().map(|j| gemini_cost(&j.spec)).collect();
    let total = print_estimates(jobs, &costs, "from the Gemini price table (2026-12-16)");
    if args.estimate {
        return Ok(Vec::new());
    }
    check_gate(total, args.yes, std::io::stdin().is_terminal())?;

    // Redirects are followed by hand so the key header never leaves Google's host.
    let client = Client::builder()
        .timeout(Duration::from_secs(600))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("Failed to build HTTP client")?;
    let backend = GeminiBackend::new(client, secret("GEMINI_API_KEY")?);

    let mut failures = Vec::new();
    for job in jobs {
        let images: Vec<VideoImage> = job
            .images
            .iter()
            .map(|i| VideoImage {
                mime: i.mime.to_string(),
                bytes: i.bytes.clone(),
            })
            .collect();
        let spec = &job.spec;
        let req = VideoRequest {
            model: &spec.model,
            prompt: spec.prompt.as_deref().unwrap_or_default(),
            images: &images,
            aspect_ratio: spec.aspect.as_deref().unwrap_or(DEFAULT_ASPECT),
            resolution: &spec.resolution,
            duration_s: spec.duration_s,
        };
        eprintln!(
            "Generating {} with Gemini ({}, {} s, {}). This can take a few minutes.",
            job.clip.name, spec.model, spec.duration_s, spec.resolution
        );
        let result = async {
            let bytes = backend
                .generate_video(&req)
                .await
                .map_err(|e| anyhow!(redact(&e.to_string())))?;
            write_mp4(&job.clip.out, &bytes, args.force)
        }
        .await;
        match result {
            Ok(()) => println!("{}", job.clip.out.display()),
            Err(e) => report_failure(&mut failures, &job.clip.name, e),
        }
    }
    Ok(failures)
}

/// The settings of a Higgsfield request once the images are public URLs.
fn higgsfield_params(spec: &Spec, urls: &[String], has_last: bool) -> VideoParams {
    let (start, last) = if has_last {
        (&urls[..urls.len() - 1], urls.last().cloned())
    } else {
        (urls, None)
    };
    VideoParams {
        prompt: spec.prompt.clone(),
        duration_s: spec.duration_s,
        resolution: spec.resolution.clone(),
        aspect_ratio: spec.aspect.clone().unwrap_or_default(),
        audio: spec.audio,
        image_urls: start.to_vec(),
        last_image_url: last,
    }
}

async fn run_higgsfield(
    args: &VideoArgs,
    jobs: &[Job],
    secret: impl Fn(&str) -> Result<String>,
) -> Result<Failures> {
    let client = Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .context("Failed to build HTTP client")?;
    let backend = HiggsfieldBackend::new(
        client,
        secret("HF_API_KEY_ID")?,
        secret("HF_API_KEY_SECRET")?,
    );

    // Upload every image once, then price the finished request bodies.
    let mut uploaded: HashMap<PathBuf, String> = HashMap::new();
    let mut bodies: Vec<Value> = Vec::new();
    for job in jobs {
        let mut urls = Vec::new();
        for image in &job.images {
            if !uploaded.contains_key(&image.path) {
                eprintln!("Uploading {} to Higgsfield…", image.path.display());
                let url = backend
                    .upload_image(image.bytes.clone(), image.mime)
                    .await
                    .map_err(|e| anyhow!(redact(&e.to_string())))?;
                uploaded.insert(image.path.clone(), url);
            }
            urls.push(uploaded[&image.path].clone());
        }
        let model = video_model(&job.spec.model)?;
        let has_last = job.clip.request.last_image.is_some();
        bodies.push(video_body(
            model,
            &higgsfield_params(&job.spec, &urls, has_last),
        ));
    }

    let mut costs = Vec::new();
    for (job, body) in jobs.iter().zip(&bodies) {
        let cost = backend
            .estimate(&job.spec.model, body)
            .await
            .map_err(|e| anyhow!(redact(&e.to_string())))?;
        costs.push(cost);
    }
    let total = print_estimates(jobs, &costs, "from Higgsfield's estimate endpoint");
    if args.estimate {
        return Ok(Vec::new());
    }
    check_gate(total, args.yes, std::io::stdin().is_terminal())?;

    let mut failures = Vec::new();
    for (job, body) in jobs.iter().zip(&bodies) {
        eprintln!(
            "Generating {} with Higgsfield ({}, {} s, {}).",
            job.clip.name, job.spec.model, job.spec.duration_s, job.spec.resolution
        );
        let result = async {
            let bytes = backend
                .generate_video(&job.spec.model, body, HIGGSFIELD_POLL)
                .await
                .map_err(|e| anyhow!(redact(&e.to_string())))?;
            write_mp4(&job.clip.out, &bytes, args.force)
        }
        .await;
        match result {
            Ok(()) => println!("{}", job.clip.out.display()),
            Err(e) => report_failure(&mut failures, &job.clip.name, e),
        }
    }
    Ok(failures)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::testutil::TempDir;

    fn req() -> ClipRequest {
        ClipRequest {
            prompt: Some("waves".into()),
            ..Default::default()
        }
    }

    fn err(provider: VideoProvider, r: &ClipRequest) -> String {
        resolve(provider, r).unwrap_err().to_string()
    }

    #[test]
    fn gemini_defaults_and_limits() {
        let s = resolve(VideoProvider::Gemini, &req()).unwrap();
        assert_eq!(s.model, gemini::VIDEO_MODEL);
        assert_eq!(
            (s.duration_s, s.resolution.as_str(), s.aspect.as_deref()),
            (5, "720p", Some("16:9"))
        );
        assert!(s.audio);

        let mut r = req();
        r.duration_s = Some(2);
        assert!(err(VideoProvider::Gemini, &r).contains("3 to 15"));
        r.duration_s = Some(16);
        assert!(err(VideoProvider::Gemini, &r).contains("3 to 15"));
        r.duration_s = Some(15);
        assert!(resolve(VideoProvider::Gemini, &r).is_ok());

        let mut r = req();
        r.aspect = Some("1:1".into());
        assert!(err(VideoProvider::Gemini, &r).contains("aspect ratio"));
        let mut r = req();
        r.resolution = Some("480p".into());
        assert!(err(VideoProvider::Gemini, &r).contains("resolution"));
        assert!(err(VideoProvider::Gemini, &ClipRequest::default()).contains("prompt"));
    }

    #[test]
    fn gemini_images_and_two_image_duration() {
        let mut r = req();
        r.images = vec!["a.png".into()];
        r.last_image = Some("b.png".into());
        r.duration_s = Some(10);
        assert!(resolve(VideoProvider::Gemini, &r).is_ok());
        r.duration_s = Some(11);
        assert!(err(VideoProvider::Gemini, &r).contains("3 to 10"));
        // One image allows the full range.
        r.last_image = None;
        assert!(resolve(VideoProvider::Gemini, &r).is_ok());
        // An end image alone, or two start images, are refused.
        let mut r = req();
        r.last_image = Some("b.png".into());
        assert!(err(VideoProvider::Gemini, &r).contains("start image"));
        let mut r = req();
        r.images = vec!["a.png".into(), "b.png".into()];
        assert!(err(VideoProvider::Gemini, &r).contains("one start image"));
    }

    #[test]
    fn gemini_audio_flag_is_noted_and_other_models_refused() {
        let mut r = req();
        r.audio = true;
        let s = resolve(VideoProvider::Gemini, &r).unwrap();
        assert_eq!(s.notes.len(), 1);
        let mut r = req();
        r.model = Some("bytedance/seedance-2.5/image-to-video".into());
        assert!(err(VideoProvider::Gemini, &r).contains("not a Gemini video model"));
    }

    #[test]
    fn higgsfield_models_enforce_their_inputs() {
        let mut r = ClipRequest::default();
        // Seedance image-to-video needs an image; the prompt is optional.
        assert!(err(VideoProvider::Higgsfield, &r).contains("start image"));
        r.images = vec!["a.png".into()];
        let s = resolve(VideoProvider::Higgsfield, &r).unwrap();
        assert_eq!(s.model, DEFAULT_VIDEO_MODEL);
        assert_eq!(s.aspect, None);
        assert!(!s.audio);
        r.duration_s = Some(3);
        assert!(err(VideoProvider::Higgsfield, &r).contains("4 to 30"));
        r.duration_s = Some(30);
        assert!(resolve(VideoProvider::Higgsfield, &r).is_ok());
        r.resolution = Some("4k".into());
        assert!(err(VideoProvider::Higgsfield, &r).contains("resolution"));
        r.resolution = None;
        r.aspect = Some("16:9".into());
        assert_eq!(
            resolve(VideoProvider::Higgsfield, &r).unwrap().notes.len(),
            1
        );

        // Kling needs a prompt and takes 3-15 s, ratios and 4k.
        let mut k = ClipRequest {
            model: Some("kling-video/o3/first-last-frame".into()),
            images: vec!["a.png".into()],
            last_image: Some("b.png".into()),
            ..Default::default()
        };
        assert!(err(VideoProvider::Higgsfield, &k).contains("prompt"));
        k.prompt = Some("x".into());
        k.duration_s = Some(3);
        k.resolution = Some("4k".into());
        let s = resolve(VideoProvider::Higgsfield, &k).unwrap();
        assert_eq!(s.aspect.as_deref(), Some("16:9"));
        k.aspect = Some("21:9".into());
        assert!(err(VideoProvider::Higgsfield, &k).contains("aspect ratio"));

        // The reference model takes many images but no end image.
        let mut m = ClipRequest {
            model: Some("bytedance/seedance-2.5/reference-to-video".into()),
            images: vec!["a.png".into(), "b.png".into()],
            ..Default::default()
        };
        assert!(resolve(VideoProvider::Higgsfield, &m).is_ok());
        m.last_image = Some("c.png".into());
        assert!(err(VideoProvider::Higgsfield, &m).contains("end image"));
        m.last_image = None;
        m.images = (0..31).map(|i| PathBuf::from(format!("{i}.png"))).collect();
        assert!(err(VideoProvider::Higgsfield, &m).contains("1 to 30"));

        r.model = Some("nope".into());
        assert!(err(VideoProvider::Higgsfield, &r).contains("Unknown Higgsfield video model"));
    }

    #[test]
    fn gemini_cost_is_seconds_times_price() {
        let mut r = req();
        r.duration_s = Some(8);
        let s = resolve(VideoProvider::Gemini, &r).unwrap();
        assert!((gemini_cost(&s) - 0.56).abs() < 1e-9);
        r.resolution = Some("360p".into());
        r.duration_s = Some(3);
        let s = resolve(VideoProvider::Gemini, &r).unwrap();
        assert!((gemini_cost(&s) - 0.069).abs() < 1e-9);
    }

    #[test]
    fn cost_gate() {
        assert!(check_gate(0.56, false, true).is_ok());
        assert!(check_gate(1.0, false, true).is_ok());
        assert!(check_gate(1.01, false, true)
            .unwrap_err()
            .to_string()
            .contains("--yes"));
        assert!(check_gate(1.01, true, true).is_ok());
        // No terminal: always --yes.
        assert!(check_gate(0.01, false, false)
            .unwrap_err()
            .to_string()
            .contains("not a terminal"));
        assert!(check_gate(0.01, true, false).is_ok());
    }

    #[test]
    fn mp4_needs_an_ftyp_box() {
        let mut mp4 = vec![0, 0, 0, 0x18];
        mp4.extend_from_slice(b"ftypisom\0\0\0\0");
        assert!(check_mp4(&mp4).is_ok());
        assert!(check_mp4(b"\x89PNG\r\n\x1a\n\0\0\0\0").is_err());
        assert!(check_mp4(b"ftyp").is_err());
        assert!(check_mp4(b"").is_err());
    }

    #[test]
    fn write_refuses_non_mp4_and_existing_files() {
        let dir = TempDir::new();
        let path = dir.path().join("sub/clip.mp4");
        assert!(write_mp4(&path, b"not a video at all", false).is_err());
        assert!(!path.exists());
        let mut mp4 = vec![0, 0, 0, 0x18];
        mp4.extend_from_slice(b"ftypisom\0\0\0\0");
        write_mp4(&path, &mp4, false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), mp4);
        assert!(write_mp4(&path, &mp4, false)
            .unwrap_err()
            .to_string()
            .contains("--force"));
        write_mp4(&path, &mp4, true).unwrap();
    }

    const BATCH: &str = r#"{
        "hinweis": "ignored", "kapitel": "/x/",
        "clips": [
            {"szene": 2, "name": "a", "endpunkt": "bytedance/seedance-2.5/image-to-video",
             "referenz": "ref/a.png", "prompt": "pa", "dauer_s": 10},
            {"name": "b", "endpunkt": "kling-video/o3/first-last-frame",
             "referenz": "ref/b.png", "endbild": "ref/c.png", "prompt": "pb", "dauer_s": 8,
             "ton": true}
        ],
        "gemeinsam": {"aufloesung": "1080p", "seitenverhaeltnis": "16:9", "ton": false,
                      "einblendung": "x"}
    }"#;

    #[test]
    fn batch_file_uses_gemeinsam_and_relative_paths() {
        let file = Path::new("/p/clips/clips.json");
        let clips = parse_batch(BATCH, file, None, &ClipRequest::default()).unwrap();
        assert_eq!(clips.len(), 2);
        let a = &clips[0];
        assert_eq!(a.name, "a");
        assert_eq!(a.out, PathBuf::from("/p/clips/a.mp4"));
        assert_eq!(a.request.images, [PathBuf::from("/p/clips/ref/a.png")]);
        assert_eq!(a.request.resolution.as_deref(), Some("1080p"));
        assert_eq!(a.request.aspect.as_deref(), Some("16:9"));
        assert_eq!(a.request.duration_s, Some(10));
        assert!(!a.request.audio);
        let b = &clips[1];
        assert!(b.request.audio, "the clip's own ton wins over gemeinsam");
        assert_eq!(
            b.request.last_image,
            Some(PathBuf::from("/p/clips/ref/c.png"))
        );
        assert_eq!(
            b.request.model.as_deref(),
            Some("kling-video/o3/first-last-frame")
        );

        let clips = parse_batch(
            BATCH,
            file,
            Some(Path::new("/out")),
            &ClipRequest::default(),
        )
        .unwrap();
        assert_eq!(clips[1].out, PathBuf::from("/out/b.mp4"));
    }

    #[test]
    fn single_clip_file_is_named_after_its_directory() {
        let dir = TempDir::new();
        let clip_dir = dir.path().join("beispiel-polar");
        std::fs::create_dir_all(&clip_dir).unwrap();
        let file = clip_dir.join("clip.json");
        let json = r#"{"endpunkt": "bytedance/seedance-2.5/image-to-video",
            "referenz": "start.png", "prompt": "p", "dauer_s": 8, "aufloesung": "1080p",
            "ton": false, "einblendung": "x"}"#;
        let clips = parse_batch(json, &file, None, &ClipRequest::default()).unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].name, "beispiel-polar");
        assert_eq!(clips[0].out, clip_dir.join("beispiel-polar.mp4"));
        assert_eq!(clips[0].request.images, [clip_dir.join("start.png")]);
        assert_eq!(clips[0].request.duration_s, Some(8));
    }

    #[test]
    fn batch_file_errors() {
        let f = Path::new("c.json");
        let d = ClipRequest::default();
        assert!(parse_batch("nope", f, None, &d).is_err());
        assert!(parse_batch(r#"{"clips": []}"#, f, None, &d).is_err());
        assert!(parse_batch(r#"{"clips": [{"prompt": "x"}]}"#, f, None, &d)
            .unwrap_err()
            .to_string()
            .contains("no name"));
        assert!(parse_batch(r#"{"clips": [{"name": "../x"}]}"#, f, None, &d).is_err());
        assert!(
            parse_batch(r#"{"clips": [{"name": "a"}, {"name": "a"}]}"#, f, None, &d)
                .unwrap_err()
                .to_string()
                .contains("twice")
        );
    }

    #[test]
    fn batch_clips_fall_back_to_the_command_line() {
        let fallback = ClipRequest {
            model: Some("kling-video/o3/first-last-frame".into()),
            duration_s: Some(6),
            ..Default::default()
        };
        let clips = parse_batch(
            r#"{"clips": [{"name": "a", "dauer_s": 9}, {"name": "b"}]}"#,
            Path::new("c.json"),
            None,
            &fallback,
        )
        .unwrap();
        assert_eq!(clips[0].request.duration_s, Some(9));
        assert_eq!(clips[1].request.duration_s, Some(6));
        assert_eq!(
            clips[1].request.model.as_deref(),
            Some("kling-video/o3/first-last-frame")
        );
    }

    #[test]
    fn higgsfield_params_split_start_and_end_urls() {
        let mut r = ClipRequest {
            images: vec!["a.png".into()],
            last_image: Some("b.png".into()),
            ..Default::default()
        };
        let s = resolve(VideoProvider::Higgsfield, &r).unwrap();
        let urls = vec!["https://cdn/a".to_string(), "https://cdn/b".to_string()];
        let p = higgsfield_params(&s, &urls, true);
        assert_eq!(p.image_urls, ["https://cdn/a"]);
        assert_eq!(p.last_image_url.as_deref(), Some("https://cdn/b"));
        r.last_image = None;
        let p = higgsfield_params(&s, &urls[..1], false);
        assert_eq!(p.image_urls, ["https://cdn/a"]);
        assert!(p.last_image_url.is_none());
    }
}
