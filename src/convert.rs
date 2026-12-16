//! `imgen convert`: turn a JSON batch (`--prompt-file`) into a project manifest (CLI-002).
//!
//! The conversion is lossless or it refuses: whatever a manifest cannot hold (unknown fields,
//! several output folders or formats, output names that are not scene ids) is reported with the
//! job concerned, and nothing is written. The generated manifest is parsed again before it is
//! returned.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::backend::Provider;
use crate::batch::{load_prompt_file, PromptJob};
use crate::project::manifest::{self, valid_manifest_id};
use crate::project::DEFAULT_MODEL;
use crate::project::MANIFEST_NAME;

const DEFAULT_WIDTH: u32 = 1024;
const DEFAULT_HEIGHT: u32 = 768;

/// Convert a JSON batch (`--prompt-file`) into a project manifest.
#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct ConvertArgs {
    /// Batch file (JSON array, or object with `defaults` and `jobs`).
    #[cfg_attr(feature = "cli", arg(value_name = "BATCH"))]
    pub batch: PathBuf,

    /// Manifest to write; an existing file is never overwritten.
    #[cfg_attr(feature = "cli", arg(long, value_name = "FILE", default_value = MANIFEST_NAME))]
    pub out: PathBuf,
}

pub fn run(args: &ConvertArgs) -> Result<()> {
    if args.out.exists() {
        bail!(
            "{} already exists; it was not overwritten",
            args.out.display()
        );
    }
    let jobs = load_prompt_file(&args.batch)?;
    let name = args
        .batch
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("batch.json");
    let yaml = convert_jobs(&jobs, name)?;
    std::fs::write(&args.out, &yaml)
        .with_context(|| format!("Failed to write {}", args.out.display()))?;

    let mut models: Vec<&str> = jobs
        .iter()
        .map(|j| j.model.as_deref().unwrap_or(DEFAULT_MODEL))
        .collect();
    models.sort_unstable();
    models.dedup();
    eprintln!("Converted {} job(s) to {}.", jobs.len(), args.out.display());
    eprintln!(
        "Note: a project is built with plan/apply and needs a model catalog that lists {}; seeds \
         are derived per scene. The batch file itself keeps working with --prompt-file.",
        models.join(", ")
    );
    eprintln!("Next: imgen validate, imgen plan --backend replicate");
    Ok(())
}

/// What a job produces: the folder, the scene id and the file format.
struct Target {
    dir: String,
    id: String,
    webp: Option<f32>,
}

fn target(i: usize, job: &PromptJob) -> Result<Target> {
    let at = |m: String| anyhow::anyhow!("job {} ({}): {m}", i + 1, job.out.display());
    if !job.extra.is_empty() {
        let keys: Vec<&str> = job.extra.keys().map(String::as_str).collect();
        return Err(at(format!(
            "unknown field(s) {} cannot be converted without losing them; remove them or keep \
             using --prompt-file",
            keys.join(", ")
        )));
    }
    if job.provider.is_some_and(|p| p != Provider::Replicate) {
        return Err(at(
            "projects build with Replicate or the local backend only; keep using --prompt-file \
             for Gemini and Higgsfield jobs"
                .into(),
        ));
    }
    if job.crops.is_some() || job.focus.is_some() {
        return Err(at(
            "\"crops\" and \"focus\" have no place in a manifest yet; cut the crops with \
             `imgen crop` after the build, or keep using --prompt-file"
                .into(),
        ));
    }
    let out = job
        .out
        .to_str()
        .ok_or_else(|| at("the output path is not UTF-8".into()))?;
    let (dir, file) = out.rsplit_once('/').ok_or_else(|| {
        at(
            "the output file must be in a folder (a manifest writes to <folder>/<scene id>.<ext>)"
                .into(),
        )
    })?;
    let path = Path::new(file);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if !valid_manifest_id(stem) {
        return Err(at(format!(
            "the file name {stem:?} is not a valid scene id (letters, digits, '.', '_', '-')"
        )));
    }
    // With --webp the batch always ends up with <stem>.webp; without it the file is as named.
    if job.webp.is_none() && ext.as_deref() != Some("png") {
        return Err(at(
            "without \"webp\" the output must end in .png (a manifest writes png or webp)".into(),
        ));
    }
    Ok(Target {
        dir: dir.to_string(),
        id: stem.to_string(),
        webp: job.webp,
    })
}

/// YAML double-quoted scalar (JSON strings are valid YAML).
fn q(s: &str) -> String {
    serde_json::to_string(s).expect("string serializes")
}

fn project_id(batch_name: &str) -> String {
    let stem = Path::new(batch_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let mut id: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .take(63)
        .collect();
    if !valid_manifest_id(&id) {
        id = format!("p{id}");
    }
    if !valid_manifest_id(&id) {
        id = "converted-batch".into();
    }
    id
}

/// The manifest text for jobs that already have their `defaults` merged in.
pub fn convert_jobs(jobs: &[PromptJob], batch_name: &str) -> Result<String> {
    let mut targets = Vec::new();
    for (i, job) in jobs.iter().enumerate() {
        targets.push(target(i, job)?);
    }
    let first = &targets[0];
    for (i, t) in targets.iter().enumerate() {
        if t.dir != first.dir {
            bail!(
                "job {} writes to {:?} but job 1 to {:?}; a manifest has one output folder. \
                 Convert one batch per folder.",
                i + 1,
                t.dir,
                first.dir
            );
        }
        if t.webp != first.webp {
            bail!(
                "job {} and job 1 use different WebP settings; a manifest has one output format. \
                 Convert one batch per format.",
                i + 1
            );
        }
        if let Some(j) = targets[..i].iter().position(|o| o.id == t.id) {
            bail!(
                "job {} and job {} would both be scene {:?}",
                j + 1,
                i + 1,
                t.id
            );
        }
    }

    // The project defaults are what most jobs share; a scene overrides only what differs.
    let model_of = |j: &PromptJob| j.model.clone().unwrap_or_else(|| DEFAULT_MODEL.to_string());
    let width_of = |j: &PromptJob| j.width.unwrap_or(DEFAULT_WIDTH);
    let height_of = |j: &PromptJob| j.height.unwrap_or(DEFAULT_HEIGHT);
    let (dm, dw, dh) = (model_of(&jobs[0]), width_of(&jobs[0]), height_of(&jobs[0]));

    let mut y = String::new();
    y.push_str("# Converted from ");
    y.push_str(&batch_name.replace(['\n', '\r'], " "));
    y.push_str(". Check with `imgen validate`, then `imgen plan`.\n");
    y.push_str("schema_version: 1\n\nproject:\n");
    y.push_str(&format!("  id: {}\n", q(&project_id(batch_name))));
    y.push_str(&format!(
        "  name: {}\n",
        q(&format!("Converted from {batch_name}"))
    ));
    y.push_str("\ndefaults:\n");
    y.push_str(&format!("  model: {}\n", q(&dm)));
    y.push_str(&format!("  width: {dw}\n  height: {dh}\n"));
    y.push_str("\nscenes:\n");
    for (job, t) in jobs.iter().zip(&targets) {
        y.push_str(&format!("  - id: {}\n", q(&t.id)));
        y.push_str(&format!("    prompt: {}\n", q(&job.prompt)));
        let mut overrides = Vec::new();
        if model_of(job) != dm {
            overrides.push(format!("model: {}", q(&model_of(job))));
        }
        if width_of(job) != dw {
            overrides.push(format!("width: {}", width_of(job)));
        }
        if height_of(job) != dh {
            overrides.push(format!("height: {}", height_of(job)));
        }
        if !overrides.is_empty() {
            y.push_str(&format!("    overrides: {{ {} }}\n", overrides.join(", ")));
        }
    }
    y.push_str("\noutputs:\n");
    match first.webp {
        Some(quality) => y.push_str(&format!(
            "  - {{ id: images, dir: {}, format: webp, quality: {quality} }}\n",
            q(&first.dir)
        )),
        None => y.push_str(&format!(
            "  - {{ id: images, dir: {}, format: png }}\n",
            q(&first.dir)
        )),
    }

    // The text must be a manifest, and every scene must have survived.
    let parsed = manifest::parse(&y, MANIFEST_NAME)
        .map_err(|e| anyhow::anyhow!("the converted manifest is not valid:\n{e}"))?;
    if parsed.scenes.len() != jobs.len() {
        bail!("internal error: the converted manifest has a different number of scenes");
    }
    Ok(y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::catalog::Catalog;
    use crate::models::testutil::TempDir;
    use crate::project::manifest::OutputFormat as Format;
    use crate::project::resolve::resolve_scene;
    use crate::project::Project;

    const CATALOG: &str = r#"{
      "schema_version": 1, "catalog_revision": "t",
      "models": [
        { "id": "black-forest-labs/flux-1.1-pro", "revision": "r", "backend": "replicate",
          "capabilities": {}, "limits": { "min_side": 64, "max_side": 4096 },
          "license": { "spdx": "LicenseRef-x" }, "source": { "url": "https://example.invalid" } },
        { "id": "black-forest-labs/flux-schnell", "revision": "r", "backend": "replicate",
          "capabilities": {}, "limits": { "min_side": 64, "max_side": 4096 },
          "license": { "spdx": "LicenseRef-x" }, "source": { "url": "https://example.invalid" } }
      ] }"#;

    fn jobs_of(path: &str) -> Vec<PromptJob> {
        load_prompt_file(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
    }

    fn load(yaml: &str) -> (TempDir, Project) {
        let dir = TempDir::new();
        std::fs::write(dir.path().join(MANIFEST_NAME), yaml).unwrap();
        let p = Project::load(dir.path()).unwrap();
        (dir, p)
    }

    #[test]
    fn example_batch_converts_without_loss() {
        let jobs = jobs_of("prompts.example.json");
        let yaml = convert_jobs(&jobs, "prompts.example.json").unwrap();
        let (_dir, project) = load(&yaml);
        let catalog = Catalog::parse(CATALOG).unwrap();
        assert_eq!(project.manifest.scenes.len(), jobs.len());

        let out = &project.manifest.outputs[0];
        assert_eq!(out.dir.value, "output");
        assert!(matches!(out.format, Format::Webp));
        assert_eq!(out.quality, Some(80.0));

        for (i, job) in jobs.iter().enumerate() {
            let scene = resolve_scene(&project, i, &catalog).unwrap();
            let stem = job.out.file_stem().unwrap().to_str().unwrap();
            assert_eq!(scene.id, stem);
            assert_eq!(scene.prompt, job.prompt);
            assert_eq!(Some(&scene.model), job.model.as_ref());
            assert_eq!(Some(scene.width), job.width);
            assert_eq!(Some(scene.height), job.height);
            // Where the batch wrote (<stem>.webp because of "webp"), the project writes.
            assert_eq!(
                format!("{}/{}.webp", out.dir.value, scene.id),
                job.out.with_extension("webp").to_str().unwrap()
            );
        }
    }

    #[test]
    fn built_in_defaults_apply_when_the_batch_sets_nothing() {
        let jobs = vec![
            PromptJob {
                prompt: "a \"quoted\"\nprompt: yes".into(),
                out: "img/a.png".into(),
                width: None,
                height: None,
                provider: None,
                model: None,
                webp: None,
                crops: None,
                focus: None,
                extra: Default::default(),
            },
            PromptJob {
                prompt: "b".into(),
                out: "img/b.png".into(),
                width: Some(512),
                height: None,
                provider: None,
                model: Some("black-forest-labs/flux-schnell".into()),
                webp: None,
                crops: None,
                focus: None,
                extra: Default::default(),
            },
        ];
        let yaml = convert_jobs(&jobs, "my batch.json").unwrap();
        let (_dir, project) = load(&yaml);
        let catalog = Catalog::parse(CATALOG).unwrap();
        let a = resolve_scene(&project, 0, &catalog).unwrap();
        assert_eq!(a.prompt, jobs[0].prompt, "special characters survive");
        assert_eq!(
            (a.model.as_str(), a.width, a.height),
            (DEFAULT_MODEL, DEFAULT_WIDTH, DEFAULT_HEIGHT)
        );
        let b = resolve_scene(&project, 1, &catalog).unwrap();
        assert_eq!(
            (b.model.as_str(), b.width, b.height),
            ("black-forest-labs/flux-schnell", 512, DEFAULT_HEIGHT)
        );
        assert!(matches!(project.manifest.outputs[0].format, Format::Png));
        assert_eq!(project.manifest.project.id.value, "my-batch");
    }

    #[test]
    fn what_a_manifest_cannot_hold_is_refused_with_the_job_named() {
        let mut jobs = jobs_of("prompts.example.json");
        jobs[2]
            .extra
            .insert("guidance".into(), serde_json::json!(3.5));
        let e = convert_jobs(&jobs, "b.json").unwrap_err().to_string();
        assert!(e.contains("job 3") && e.contains("guidance"), "{e}");

        let mut jobs = jobs_of("prompts.example.json");
        jobs[1].out = "elsewhere/x.png".into();
        let e = convert_jobs(&jobs, "b.json").unwrap_err().to_string();
        assert!(e.contains("one output folder"), "{e}");

        let mut jobs = jobs_of("prompts.example.json");
        jobs[1].webp = Some(50.0);
        let e = convert_jobs(&jobs, "b.json").unwrap_err().to_string();
        assert!(e.contains("WebP"), "{e}");

        let mut jobs = jobs_of("prompts.example.json");
        jobs[0].webp = None;
        jobs[0].out = "output/a.jpg".into();
        jobs[1..].iter_mut().for_each(|j| j.webp = None);
        let e = convert_jobs(&jobs, "b.json").unwrap_err().to_string();
        assert!(e.contains(".png"), "{e}");

        let mut jobs = jobs_of("prompts.example.json");
        jobs[1].out = "output/mountain_sunset.webp".into();
        let e = convert_jobs(&jobs, "b.json").unwrap_err().to_string();
        assert!(e.contains("both be scene"), "{e}");

        let mut jobs = jobs_of("prompts.example.json");
        jobs[0].out = "top-level.png".into();
        let e = convert_jobs(&jobs, "b.json").unwrap_err().to_string();
        assert!(e.contains("in a folder"), "{e}");
    }

    #[test]
    fn run_refuses_to_overwrite_and_writes_a_valid_manifest() {
        let dir = TempDir::new();
        let out = dir.path().join("imgen.yaml");
        let args = ConvertArgs {
            batch: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("prompts.example.json"),
            out: out.clone(),
        };
        run(&args).unwrap();
        assert!(Project::load(&out).is_ok());
        let e = run(&args).unwrap_err().to_string();
        assert!(e.contains("not overwritten"), "{e}");
    }
}
