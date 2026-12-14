//! The review commands `review`, `select`, `approve` and `reject` (QLT-003).
//!
//! They work on the candidates the build already made: nothing here can reach a backend to
//! generate an image (the backend is only opened to read its name and version, which are part of
//! the fingerprint). People decide; assessments and the ranking only inform.

use std::io::Write;

use anyhow::Result;
use serde_json::json;

use super::build_cmd::{plan_options, CommonArgs, Io, Mode, Runtime, EXIT_OK};
use crate::backend::ImageBackend;
use crate::build::cache::prepare_one;
use crate::build::review::{
    approve_current, reject, review_scene, select, ChoiceSource, Context, Review, ReviewStore,
    Weights,
};
use crate::build::{BackendInfo, Workspace};
use crate::security::redact;

/// Compare the candidates of each scene: assessments, ranking, decisions, notes. Starts nothing.
#[derive(Debug, Default)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct ReviewArgs {
    #[cfg_attr(feature = "cli", command(flatten))]
    pub common: CommonArgs,

    /// Only this scene.
    #[cfg_attr(feature = "cli", arg(long, value_name = "SCENE"))]
    pub scene: Option<String>,

    /// Weight of a criterion in the ranking, e.g. `identity=2` (repeatable; default 1 each,
    /// 0 leaves a criterion out).
    #[cfg_attr(feature = "cli", arg(long = "weight", value_name = "CRITERION=N"))]
    pub weights: Vec<String>,
}

/// Make a candidate the scene's image. A manual choice beats the ranking.
#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct SelectArgs {
    /// Scene id.
    #[cfg_attr(feature = "cli", arg(value_name = "SCENE"))]
    pub scene: String,

    /// Candidate: the start of its SHA-256 as shown by `imgen review`.
    #[cfg_attr(feature = "cli", arg(value_name = "CANDIDATE"))]
    pub candidate: String,

    #[cfg_attr(feature = "cli", command(flatten))]
    pub common: CommonArgs,

    /// Also approve it: it then stays until you select another one.
    #[cfg_attr(feature = "cli", arg(long))]
    pub approve: bool,

    /// A note to keep with the decision.
    #[cfg_attr(feature = "cli", arg(long, value_name = "TEXT"))]
    pub note: Option<String>,
}

/// Approve the scene's current image, or take the approval back.
#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct ApproveArgs {
    /// Scene id.
    #[cfg_attr(feature = "cli", arg(value_name = "SCENE"))]
    pub scene: String,

    #[cfg_attr(feature = "cli", command(flatten))]
    pub common: CommonArgs,

    /// Take the approval back instead.
    #[cfg_attr(feature = "cli", arg(long))]
    pub release: bool,

    /// A note to keep with the decision.
    #[cfg_attr(feature = "cli", arg(long, value_name = "TEXT"))]
    pub note: Option<String>,
}

/// Reject a candidate: it drops out of the ranking. Nothing is deleted.
#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct RejectArgs {
    /// Scene id.
    #[cfg_attr(feature = "cli", arg(value_name = "SCENE"))]
    pub scene: String,

    /// Candidate: the start of its SHA-256 as shown by `imgen review`.
    #[cfg_attr(feature = "cli", arg(value_name = "CANDIDATE"))]
    pub candidate: String,

    #[cfg_attr(feature = "cli", command(flatten))]
    pub common: CommonArgs,

    /// Why; kept with the decision.
    #[cfg_attr(feature = "cli", arg(long, value_name = "TEXT"))]
    pub note: Option<String>,
}

fn short(s: &str) -> &str {
    s.get(..12).unwrap_or(s)
}

fn percent(v: Option<f64>) -> String {
    v.map_or("-".into(), |v| format!("{:.0}%", v * 100.0))
}

fn write_review(out: &mut dyn Write, r: &Review) -> std::io::Result<()> {
    write!(out, "scene {}", r.scene)?;
    if let Some(c) = &r.choice {
        let how = match r.choice_source {
            ChoiceSource::Manual => "chosen by you",
            ChoiceSource::Default => "not chosen yet, first build",
        };
        write!(out, "  image {} ({how})", short(c))?;
    }
    writeln!(out)?;
    for c in &r.candidates {
        let rank = c
            .rank
            .map_or(if c.rejected { "x".into() } else { "-".into() }, |n| {
                n.to_string()
            });
        write!(
            out,
            "  {rank:>2}  {}  candidate {} take {}  score {}  uncertainty {}",
            short(&c.sha256),
            c.index,
            c.take,
            percent(c.score),
            percent(c.uncertainty)
        )?;
        if c.current {
            write!(out, "  [current]")?;
        }
        if c.rejected {
            write!(out, "  [rejected]")?;
        }
        if c.score.is_none() && !c.rejected {
            write!(out, "  [not assessed]")?;
        }
        writeln!(out)?;
        for w in &c.warnings {
            writeln!(out, "        warning: {}", redact(w))?;
        }
        if let Some(n) = &c.note {
            writeln!(out, "        note: {}", redact(n))?;
        }
    }
    match &r.suggestion {
        Some(s) if r.manual.as_deref() != Some(s.as_str()) => writeln!(
            out,
            "  suggestion: {} ranks first; nothing is applied until you run `imgen select`",
            short(s)
        ),
        _ => Ok(()),
    }
}

pub fn run_review<B: ImageBackend>(args: &ReviewArgs, rt: &Runtime<B>, io: &mut Io) -> Result<u8> {
    let (project, catalog) = super::build_cmd::load(&args.common)?;
    let info = BackendInfo::of(&(rt.open)(Mode::Plan)?);
    let popts = plan_options(&args.common, &project, &[])?;
    let weights = Weights::parse(&args.weights).map_err(anyhow::Error::msg)?;
    let ws = Workspace::peek(&project)?;
    let store = ReviewStore::load(&project.root)?;
    let wanted: Vec<&str> = project
        .manifest
        .scenes
        .iter()
        .map(|s| s.id.value.as_str())
        .filter(|s| args.scene.as_deref().is_none_or(|w| w == *s))
        .collect();
    if let Some(w) = &args.scene {
        if wanted.is_empty() {
            anyhow::bail!("unknown scene {w:?}");
        }
    }

    let mut reviews = Vec::new();
    let mut blocked = Vec::new();
    for id in wanted {
        match prepare_one(&project, &catalog, &info, &popts, id) {
            Ok(p) => reviews.push(review_scene(&ws, &p, &store, &weights)),
            Err(e) => blocked.push((id.to_string(), e.to_string())),
        }
    }

    if args.common.json {
        let doc = json!({
            "project": project.manifest.project.id.value,
            "scenes": reviews,
            "blocked": blocked.iter().map(|(s, r)| json!({"scene": s, "reason": r})).collect::<Vec<_>>(),
            "advisory": "assessments and the ranking are advice; they never approve an image",
        });
        writeln!(
            io.out,
            "{}",
            serde_json::to_string_pretty(&serde_json::from_str::<serde_json::Value>(&redact(
                &doc.to_string()
            ))?)?
        )?;
        return Ok(EXIT_OK);
    }
    for r in &reviews {
        write_review(io.out, r)?;
    }
    for (s, why) in &blocked {
        writeln!(io.out, "scene {s}  blocked: {}", redact(why))?;
    }
    writeln!(
        io.out,
        "Assessments and the ranking are advice. Approving is always your decision (`imgen select --approve`)."
    )?;
    Ok(EXIT_OK)
}

/// The shared setup of the commands that change decisions.
fn prepare<B: ImageBackend>(
    common: &CommonArgs,
    rt: &Runtime<B>,
    scene: &str,
) -> Result<(
    super::Project,
    crate::models::catalog::Catalog,
    BackendInfo,
    crate::build::plan::PlanOptions,
)> {
    let (project, catalog) = super::build_cmd::load(common)?;
    let info = BackendInfo::of(&(rt.open)(Mode::Plan)?);
    let popts = plan_options(common, &project, &[])?;
    if !project.manifest.scenes.iter().any(|s| s.id.value == scene) {
        anyhow::bail!("unknown scene {scene:?}");
    }
    Ok((project, catalog, info, popts))
}

pub fn run_select<B: ImageBackend>(args: &SelectArgs, rt: &Runtime<B>, io: &mut Io) -> Result<u8> {
    let (project, catalog, info, popts) = prepare(&args.common, rt, &args.scene)?;
    let mut ws = Workspace::open(&project)?;
    let mut store = ReviewStore::load(&project.root)?;
    let cx = Context {
        project: &project,
        catalog: &catalog,
        info: &info,
        plan: &popts,
    };
    let sha = select(
        &mut ws,
        &cx,
        &args.scene,
        &args.candidate,
        args.approve,
        args.note.clone(),
        &mut store,
    )?;
    writeln!(
        io.err,
        "{} is now the image of {}{}",
        short(&sha),
        args.scene,
        if args.approve { " (approved)" } else { "" }
    )?;
    Ok(EXIT_OK)
}

pub fn run_approve<B: ImageBackend>(
    args: &ApproveArgs,
    rt: &Runtime<B>,
    io: &mut Io,
) -> Result<u8> {
    let (project, catalog, info, popts) = prepare(&args.common, rt, &args.scene)?;
    let mut ws = Workspace::open(&project)?;
    let mut store = ReviewStore::load(&project.root)?;
    let cx = Context {
        project: &project,
        catalog: &catalog,
        info: &info,
        plan: &popts,
    };
    let sha = approve_current(
        &mut ws,
        &cx,
        &args.scene,
        args.release,
        args.note.clone(),
        &mut store,
    )?;
    writeln!(
        io.err,
        "{} of {} {}",
        short(&sha),
        args.scene,
        if args.release {
            "is no longer approved"
        } else {
            "is approved"
        }
    )?;
    Ok(EXIT_OK)
}

pub fn run_reject<B: ImageBackend>(args: &RejectArgs, rt: &Runtime<B>, io: &mut Io) -> Result<u8> {
    let (project, catalog, info, popts) = prepare(&args.common, rt, &args.scene)?;
    let ws = Workspace::open(&project)?;
    let mut store = ReviewStore::load(&project.root)?;
    let cx = Context {
        project: &project,
        catalog: &catalog,
        info: &info,
        plan: &popts,
    };
    let sha = reject(
        &ws,
        &cx,
        &args.scene,
        &args.candidate,
        args.note.clone(),
        &mut store,
    )?;
    let current = ws
        .lock
        .scenes
        .get(&args.scene)
        .is_some_and(|l| l.output.check.sha256 == sha);
    writeln!(io.err, "{} of {} is rejected", short(&sha), args.scene)?;
    if current {
        writeln!(
            io.err,
            "Note: it is still the scene's image; `imgen select` another candidate to replace it."
        )?;
    }
    Ok(EXIT_OK)
}
