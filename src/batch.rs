use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

use crate::backend::{GenerationRequest, OutputFormat, Provider};
use crate::cli::Cli;

/// Fields a job or the defaults carry that this tool does not know. They are never sent to the
/// provider and never dropped silently: a run and a conversion both refuse the file.
type Extra = BTreeMap<String, serde_json::Value>;

#[derive(Debug, Deserialize)]
pub struct PromptJob {
    pub prompt: String,
    pub out: PathBuf,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub provider: Option<Provider>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub webp: Option<f32>,
    /// Crop presets/profiles for this job: `"og,pin"` or `["og", "pin"]`.
    #[serde(default, deserialize_with = "crop_list")]
    pub crops: Option<Vec<String>>,
    /// Crop focus for this job (`top`, `50:30`, …).
    #[serde(default)]
    pub focus: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `"a,b"` or `["a", "b"]`.
fn crop_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum List {
        One(String),
        Many(Vec<String>),
    }
    Ok(Option::<List>::deserialize(d)?.map(|l| match l {
        List::One(s) => s.split(',').map(|p| p.trim().to_string()).collect(),
        List::Many(v) => v,
    }))
}

#[derive(Debug, Default, Deserialize)]
struct JobDefaults {
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    provider: Option<Provider>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    webp: Option<f32>,
    #[serde(default, deserialize_with = "crop_list")]
    crops: Option<Vec<String>>,
    #[serde(default)]
    focus: Option<String>,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Debug, Deserialize)]
struct PromptFile {
    #[serde(default)]
    defaults: JobDefaults,
    jobs: Vec<PromptJob>,
}

/// Read a prompt file and merge `defaults` into the jobs (job values win).
pub fn load_prompt_file(path: &Path) -> Result<Vec<PromptJob>> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read prompt file {}", path.display()))?;

    let (defaults, mut jobs) = parse_prompt_file(&content)
        .with_context(|| format!("Failed to parse prompt file {}", path.display()))?;

    if jobs.is_empty() {
        bail!("Prompt file contains no jobs");
    }

    for job in &mut jobs {
        job.width = job.width.or(defaults.width);
        job.height = job.height.or(defaults.height);
        job.provider = job.provider.or(defaults.provider);
        job.model = job.model.take().or_else(|| defaults.model.clone());
        job.webp = job.webp.or(defaults.webp);
        job.crops = job.crops.take().or_else(|| defaults.crops.clone());
        job.focus = job.focus.take().or_else(|| defaults.focus.clone());
        for (k, v) in &defaults.extra {
            job.extra.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }

    Ok(jobs)
}

pub fn build_jobs(cli: &Cli) -> Result<Vec<PromptJob>> {
    if let Some(ref path) = cli.prompt_file {
        load_prompt_file(path)
    } else {
        let prompt = cli
            .prompt
            .clone()
            .context("Either a prompt argument or --prompt-file is required")?;

        Ok(vec![PromptJob {
            prompt,
            out: cli.out.clone(),
            width: None,
            height: None,
            provider: None,
            model: None,
            webp: None,
            crops: None,
            focus: None,
            extra: Extra::new(),
        }])
    }
}

/// Refuse a batch that carries fields this tool does not know, before any request is sent.
/// Every unknown field of every job is named, so one run shows all of them.
pub fn check_unknown_fields(jobs: &[PromptJob]) -> Result<()> {
    let problems: Vec<String> = jobs
        .iter()
        .enumerate()
        .flat_map(|(i, job)| {
            job.extra.keys().map(move |k| {
                format!(
                    "  job {} ({}): unknown field \"{k}\"",
                    i + 1,
                    job.out.display()
                )
            })
        })
        .collect();
    if problems.is_empty() {
        return Ok(());
    }
    bail!(
        "the prompt file contains fields imgen does not support; remove or rename them:\n{}",
        problems.join("\n")
    )
}

/// The provider of a job: job value, then `defaults` (already merged), then `--provider`.
pub fn provider_for(job: &PromptJob, cli: &Cli) -> Provider {
    job.provider.unwrap_or(cli.provider)
}

/// The model of a job: job value, then `defaults`, then `--model` (only for jobs of the
/// `--provider` provider, since a model id belongs to one provider), then the provider default.
pub fn model_for(job: &PromptJob, cli: &Cli) -> String {
    let provider = provider_for(job, cli);
    job.model
        .clone()
        .or_else(|| cli.model.clone().filter(|_| provider == cli.provider))
        .unwrap_or_else(|| provider.default_model().to_string())
}

const DEFAULT_WIDTH: u32 = 1024;
const DEFAULT_HEIGHT: u32 = 768;

/// Longest edge an edited photo gets when no size is given: a camera photo would otherwise pick
/// the most expensive 4K tier.
const MAX_IMAGE_EDGE: u32 = 2048;

/// Size of an edited photo: an explicit width/height wins; a missing one follows the photo's
/// aspect ratio, and with neither the photo's aspect ratio is kept with its longer edge capped at
/// `MAX_IMAGE_EDGE`.
pub fn size_from_image(
    width: Option<u32>,
    height: Option<u32>,
    (iw, ih): (u32, u32),
) -> (u32, u32) {
    let scaled = |edge: u32, num: u32, den: u32| {
        (u64::from(edge) * u64::from(num) / u64::from(den.max(1))).max(1) as u32
    };
    match (width, height) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, scaled(w, ih, iw)),
        (None, Some(h)) => (scaled(h, iw, ih), h),
        (None, None) if iw.max(ih) <= MAX_IMAGE_EDGE => (iw, ih),
        (None, None) if iw >= ih => (MAX_IMAGE_EDGE, scaled(MAX_IMAGE_EDGE, ih, iw)),
        (None, None) => (scaled(MAX_IMAGE_EDGE, iw, ih), MAX_IMAGE_EDGE),
    }
}

/// With `--image`, size the request after the first photo unless width/height were given.
/// Reads only the image header.
pub fn fit_to_image(req: &mut GenerationRequest, job: &PromptJob, cli: &Cli) -> Result<()> {
    let Some(first) = req.references.first() else {
        return Ok(());
    };
    let dims = image::ImageReader::open(first)
        .with_context(|| format!("Failed to read {}", first.display()))?
        .with_guessed_format()?
        .into_dimensions()
        .with_context(|| format!("{} is not a usable image", first.display()))?;
    (req.width, req.height) =
        size_from_image(job.width.or(cli.width), job.height.or(cli.height), dims);
    Ok(())
}

/// The request one job sends: job value, then `defaults` (already merged), then CLI flag.
pub fn request_for(job: &PromptJob, cli: &Cli) -> GenerationRequest {
    let webp_quality = job.webp.or(cli.webp);
    GenerationRequest {
        prompt: job.prompt.clone(),
        model: model_for(job, cli),
        width: job.width.or(cli.width).unwrap_or(DEFAULT_WIDTH),
        height: job.height.or(cli.height).unwrap_or(DEFAULT_HEIGHT),
        output_format: match webp_quality {
            Some(quality) => OutputFormat::Webp { quality },
            None => OutputFormat::Png,
        },
        references: cli.image.clone(),
        seed: None,
        steps: None,
    }
}

/// Parse prompt file supporting two formats:
/// 1. Plain array: `[{ "prompt": ..., "out": ... }, ...]`
/// 2. Object with defaults: `{ "defaults": { ... }, "jobs": [...] }`
fn parse_prompt_file(content: &str) -> Result<(JobDefaults, Vec<PromptJob>)> {
    let value: serde_json::Value = serde_json::from_str(content).context("Invalid JSON")?;

    if value.is_array() {
        let jobs: Vec<PromptJob> =
            serde_json::from_value(value).context("Failed to parse jobs array")?;
        Ok((JobDefaults::default(), jobs))
    } else if value.is_object() {
        let file: PromptFile = serde_json::from_value(value)
            .context("Failed to parse prompt file object (expected \"defaults\" + \"jobs\")")?;
        Ok((file.defaults, file.jobs))
    } else {
        bail!("Prompt file must be a JSON array or an object with \"jobs\"");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse(content: &str) -> Result<(JobDefaults, Vec<PromptJob>)> {
        parse_prompt_file(content)
    }

    #[test]
    fn parses_plain_array() {
        let (defaults, jobs) = parse(
            r#"[{"prompt":"a","out":"a.png"},{"prompt":"b","out":"b.png","width":512,"height":256,"model":"o/m","webp":70}]"#,
        )
        .unwrap();
        assert!(defaults.width.is_none() && defaults.model.is_none());
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].prompt, "a");
        assert_eq!(jobs[0].out, PathBuf::from("a.png"));
        assert_eq!(jobs[0].width, None);
        assert_eq!(jobs[1].width, Some(512));
        assert_eq!(jobs[1].height, Some(256));
        assert_eq!(jobs[1].model.as_deref(), Some("o/m"));
        assert_eq!(jobs[1].webp, Some(70.0));
    }

    #[test]
    fn crops_and_focus_come_from_the_job_or_the_defaults() {
        let (defaults, mut jobs) = parse(
            r#"{"defaults":{"crops":"16x9, og","focus":"top"},"jobs":[
                {"prompt":"a","out":"a.png"},
                {"prompt":"b","out":"b.png","crops":["pin"],"focus":"50:30"},
                {"prompt":"c","out":"c.png","crops":[]}]}"#,
        )
        .unwrap();
        assert_eq!(defaults.crops, Some(vec!["16x9".into(), "og".into()]));
        for job in &mut jobs {
            job.crops = job.crops.take().or_else(|| defaults.crops.clone());
            job.focus = job.focus.take().or_else(|| defaults.focus.clone());
        }
        assert_eq!(
            jobs[0].crops.as_deref(),
            Some(&["16x9".into(), "og".into()][..])
        );
        assert_eq!(jobs[0].focus.as_deref(), Some("top"));
        assert_eq!(jobs[1].crops.as_deref(), Some(&["pin".into()][..]));
        assert_eq!(jobs[1].focus.as_deref(), Some("50:30"));
        assert_eq!(
            jobs[2].crops.as_deref(),
            Some(&[][..]),
            "an empty list stays empty"
        );
        assert!(jobs.iter().all(|j| j.extra.is_empty()));
    }

    #[test]
    fn parses_object_with_defaults() {
        let (defaults, jobs) = parse(
            r#"{"defaults":{"width":800,"height":600,"model":"o/m","webp":80},"jobs":[{"prompt":"a","out":"a.png"}]}"#,
        )
        .unwrap();
        assert_eq!(defaults.width, Some(800));
        assert_eq!(defaults.height, Some(600));
        assert_eq!(defaults.model.as_deref(), Some("o/m"));
        assert_eq!(defaults.webp, Some(80.0));
        assert_eq!(jobs.len(), 1);
    }

    #[test]
    fn object_without_defaults_is_valid() {
        let (defaults, jobs) = parse(r#"{"jobs":[{"prompt":"a","out":"a.png"}]}"#).unwrap();
        assert!(defaults.width.is_none());
        assert_eq!(jobs.len(), 1);
    }

    #[test]
    fn object_without_jobs_is_rejected() {
        assert!(parse(r#"{"defaults":{"width":1}}"#).is_err());
    }

    #[test]
    fn job_without_out_or_prompt_is_rejected() {
        assert!(parse(r#"[{"prompt":"a"}]"#).is_err());
        assert!(parse(r#"[{"out":"a.png"}]"#).is_err());
    }

    #[test]
    fn invalid_json_and_scalars_are_rejected() {
        assert!(parse("not json").is_err());
        let err = parse("42").unwrap_err().to_string();
        assert!(err.contains("JSON array or an object"), "{err}");
        assert!(parse("\"x\"").is_err());
    }

    #[test]
    fn unknown_fields_are_kept_and_refuse_the_run() {
        // CLI-002 AK-02: a provider parameter this tool does not know is never dropped silently.
        let (defaults, jobs) = parse(
            r#"{"defaults":{"guidance":3.5},
                "jobs":[{"prompt":"a","out":"a.png","seed":1,"num_outputs":2}]}"#,
        )
        .unwrap();
        assert_eq!(jobs.len(), 1);
        let keys: Vec<&str> = jobs[0].extra.keys().map(String::as_str).collect();
        assert_eq!(keys, ["num_outputs", "seed"]);
        assert_eq!(jobs[0].extra["seed"], serde_json::json!(1));
        assert!(defaults.extra.contains_key("guidance"));

        let err = check_unknown_fields(&jobs).unwrap_err().to_string();
        assert!(err.contains("\"seed\""), "{err}");
        assert!(err.contains("\"num_outputs\""), "{err}");
        assert!(err.contains("a.png"), "{err}");
    }

    #[test]
    fn defaults_extras_reach_every_job_and_job_values_win() {
        let dir = std::env::temp_dir().join(format!("imgen-test-extra-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("b.json");
        std::fs::write(
            &file,
            r#"{"defaults":{"guidance":3.5},"jobs":[{"prompt":"a","out":"a.png"},
                {"prompt":"b","out":"b.png","guidance":7}]}"#,
        )
        .unwrap();
        let jobs = load_prompt_file(&file).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(jobs[0].extra["guidance"], serde_json::json!(3.5));
        assert_eq!(jobs[1].extra["guidance"], serde_json::json!(7));
        let err = check_unknown_fields(&jobs).unwrap_err().to_string();
        assert_eq!(err.matches("\"guidance\"").count(), 2, "{err}");
    }

    #[test]
    fn known_fields_pass_the_check() {
        let (_, jobs) =
            parse(r#"[{"prompt":"a","out":"a.png","width":1,"height":2,"model":"o/m","webp":70}]"#)
                .unwrap();
        check_unknown_fields(&jobs).unwrap();
    }

    #[test]
    fn empty_jobs_parse_but_build_jobs_rejects_them() {
        let (_, jobs) = parse(include_str!("../examples/prompt-files/empty.json")).unwrap();
        assert!(jobs.is_empty());
    }

    #[test]
    fn shipped_example_files_behave_as_documented() {
        let (defaults, jobs) = parse(include_str!("../prompts.example.json")).unwrap();
        assert_eq!(
            defaults.model.as_deref(),
            Some("black-forest-labs/flux-1.1-pro")
        );
        assert_eq!(defaults.webp, Some(80.0));
        assert_eq!(jobs.len(), 5);
        assert!(parse(include_str!("../examples/prompt-files/missing-out.json")).is_err());
    }

    #[test]
    fn shipped_example_batch_builds_the_same_requests_as_before() {
        // CLI-002 AK-01: the old example batch is executable unchanged; these are the requests
        // it has always produced (job value, then defaults, then CLI flag, then built-in).
        let cli = Cli::parse_from([
            "imgen",
            "--prompt-file",
            concat!(env!("CARGO_MANIFEST_DIR"), "/prompts.example.json"),
        ]);
        let jobs = build_jobs(&cli).unwrap();
        let reqs: Vec<_> = jobs.iter().map(|j| request_for(j, &cli)).collect();
        assert_eq!(reqs.len(), 5);
        let sizes: Vec<_> = reqs.iter().map(|r| (r.width, r.height)).collect();
        assert_eq!(
            sizes,
            [
                (1024, 768),
                (1920, 1080),
                (1024, 768),
                (768, 1024),
                (1024, 768)
            ]
        );
        let models: Vec<_> = reqs.iter().map(|r| r.model.as_str()).collect();
        assert_eq!(models[2], "black-forest-labs/flux-schnell");
        assert!(models
            .iter()
            .enumerate()
            .all(|(i, m)| i == 2 || *m == "black-forest-labs/flux-1.1-pro"));
        assert!(reqs
            .iter()
            .all(|r| r.output_format == OutputFormat::Webp { quality: 80.0 }
                && r.references.is_empty()
                && r.seed.is_none()
                && r.steps.is_none()));
        check_unknown_fields(&jobs).unwrap();
        assert_eq!(jobs[1].out, PathBuf::from("output/neon_city.png"));
    }

    #[test]
    fn cli_flags_fill_what_job_and_defaults_leave_open() {
        let cli = Cli::parse_from([
            "imgen", "a cat", "--width", "640", "--webp", "--out", "c.png",
        ]);
        let jobs = build_jobs(&cli).unwrap();
        let r = request_for(&jobs[0], &cli);
        assert_eq!((r.width, r.height), (640, 768));
        assert_eq!(r.model, "black-forest-labs/flux-1.1-pro");
        assert_eq!(r.output_format, OutputFormat::Webp { quality: 80.0 });
    }

    #[test]
    fn image_flag_fills_references_and_sets_the_size_unless_given() {
        let dir = crate::models::testutil::TempDir::new();
        let photo = dir.path().join("p.png");
        image::RgbImage::new(40, 30).save(&photo).unwrap();
        let p = photo.to_str().unwrap();
        let size = |extra: &[&str]| {
            let mut args = vec!["imgen", "winter", "--image", p];
            args.extend_from_slice(extra);
            let cli = Cli::parse_from(args);
            let jobs = build_jobs(&cli).unwrap();
            let mut r = request_for(&jobs[0], &cli);
            assert_eq!(r.references, vec![photo.clone()]);
            fit_to_image(&mut r, &jobs[0], &cli).unwrap();
            (r.width, r.height)
        };
        assert_eq!(size(&[]), (40, 30));
        assert_eq!(size(&["--width", "400", "--height", "100"]), (400, 100));
        assert_eq!(size(&["--width", "400"]), (400, 300));
        assert_eq!(size(&["--height", "60"]), (80, 60));
    }

    #[test]
    fn a_large_photo_is_capped_at_the_2k_edge() {
        assert_eq!(size_from_image(None, None, (6000, 4000)), (2048, 1365));
        assert_eq!(size_from_image(None, None, (3000, 4500)), (1365, 2048));
        assert_eq!(
            size_from_image(Some(4096), None, (6000, 4000)),
            (4096, 2730)
        );
    }

    #[test]
    fn build_jobs_single_prompt() {
        let cli = Cli::parse_from(["imgen", "a cat", "--out", "cat.png"]);
        let jobs = build_jobs(&cli).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].prompt, "a cat");
        assert_eq!(jobs[0].out, PathBuf::from("cat.png"));
        assert!(jobs[0].width.is_none() && jobs[0].model.is_none());
    }

    #[test]
    fn build_jobs_requires_prompt_or_file() {
        let cli = Cli::parse_from(["imgen"]);
        let err = build_jobs(&cli).unwrap_err().to_string();
        assert_eq!(err, "Either a prompt argument or --prompt-file is required");
    }

    #[test]
    fn build_jobs_merges_defaults_with_job_priority() {
        let dir = std::env::temp_dir().join(format!("imgen-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("batch.json");
        std::fs::write(
            &file,
            r#"{"defaults":{"width":800,"height":600,"model":"d/m","webp":80},
                "jobs":[{"prompt":"a","out":"a.png"},{"prompt":"b","out":"b.png","width":10,"model":"j/m"}]}"#,
        )
        .unwrap();
        let cli = Cli::parse_from(["imgen", "--prompt-file", file.to_str().unwrap()]);
        let jobs = build_jobs(&cli).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((jobs[0].width, jobs[0].height), (Some(800), Some(600)));
        assert_eq!(jobs[0].model.as_deref(), Some("d/m"));
        assert_eq!(jobs[0].webp, Some(80.0));
        assert_eq!((jobs[1].width, jobs[1].height), (Some(10), Some(600)));
        assert_eq!(jobs[1].model.as_deref(), Some("j/m"));
    }

    #[test]
    fn build_jobs_rejects_empty_batch() {
        let dir = std::env::temp_dir().join(format!("imgen-test-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("empty.json");
        std::fs::write(&file, "[]").unwrap();
        let cli = Cli::parse_from(["imgen", "--prompt-file", file.to_str().unwrap()]);
        let err = build_jobs(&cli).unwrap_err().to_string();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(err, "Prompt file contains no jobs");
    }

    /// The provider comes from the job, then `defaults`, then `--provider`; `--model` only
    /// applies to jobs of the `--provider` provider, others get their provider's default.
    #[test]
    fn provider_and_model_precedence() {
        let dir = std::env::temp_dir().join(format!("imgen-provider-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("b.json");
        std::fs::write(
            &file,
            r#"{"defaults":{"provider":"gemini"},"jobs":[
                {"prompt":"a","out":"a.png"},
                {"prompt":"b","out":"b.png","provider":"replicate"},
                {"prompt":"c","out":"c.png","provider":"higgsfield","model":"z-image/turbo"}]}"#,
        )
        .unwrap();
        let path = file.to_str().unwrap();

        let cli = Cli::parse_from(["imgen", "--prompt-file", path, "--model", "o/m"]);
        let jobs = build_jobs(&cli).unwrap();
        let got: Vec<_> = jobs
            .iter()
            .map(|j| (provider_for(j, &cli), model_for(j, &cli)))
            .collect();
        assert_eq!(
            got,
            [
                (Provider::Gemini, "gemini-nano-banana-3".to_string()),
                (Provider::Replicate, "o/m".to_string()),
                (Provider::Higgsfield, "z-image/turbo".to_string()),
            ]
        );

        let cli = Cli::parse_from(["imgen", "x", "--provider", "gemini", "--model", "g"]);
        let job = &build_jobs(&cli).unwrap()[0];
        assert_eq!(
            (provider_for(job, &cli), model_for(job, &cli)),
            (Provider::Gemini, "g".into())
        );
        let cli = Cli::parse_from(["imgen", "x"]);
        let job = &build_jobs(&cli).unwrap()[0];
        assert_eq!(model_for(job, &cli), "black-forest-labs/flux-1.1-pro");

        assert!(Cli::try_parse_from(["imgen", "x", "--provider", "openai"]).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
