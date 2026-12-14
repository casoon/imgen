//! `imgen export`: copy the selected images of a project to a directory (EXT-001).

use std::path::PathBuf;

use anyhow::{bail, Result};

use super::build_cmd::{Io, EXIT_INCOMPLETE, EXIT_OK};
use super::Project;
use crate::build::export::{export, ExportFormat, ExportOptions};
use crate::build::Workspace;
use crate::security::redact;

#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum FormatArg {
    Png,
    Webp,
}

/// Export the selected image of each built scene under a stable name (`<scene>.<ext>`) with a
/// `storyboard.json` listing the scenes in manifest order. The originals are never changed.
#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct ExportArgs {
    /// Project directory or manifest file.
    #[cfg_attr(feature = "cli", arg(value_name = "PROJECT", default_value = "."))]
    pub path: PathBuf,

    /// Directory to export to (created if missing).
    #[cfg_attr(feature = "cli", arg(long, value_name = "DIR"))]
    pub out: PathBuf,

    /// Resize to this size, e.g. `1920x1080` (Lanczos3, same aspect ratio only; not an AI
    /// upscaler). The result is a derived file; the original stays.
    #[cfg_attr(feature = "cli", arg(long, value_name = "WxH"))]
    pub size: Option<String>,

    /// Output format [default: the format of the original].
    #[cfg_attr(feature = "cli", arg(long, value_enum))]
    pub format: Option<FormatArg>,

    /// WebP quality 0-100 [default: 80].
    #[cfg_attr(feature = "cli", arg(long, value_name = "N"))]
    pub quality: Option<f32>,

    /// Export only this scene (repeatable).
    #[cfg_attr(feature = "cli", arg(long, value_name = "SCENE"))]
    pub scene: Vec<String>,

    /// Skip scenes whose image is not approved.
    #[cfg_attr(feature = "cli", arg(long))]
    pub approved_only: bool,

    /// Print the storyboard as JSON on stdout.
    #[cfg_attr(feature = "cli", arg(long))]
    pub json: bool,
}

fn parse_size(s: &str) -> Result<(u32, u32)> {
    let (w, h) = s
        .split_once(['x', 'X', '×'])
        .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
        .filter(|(w, h)| *w > 0 && *h > 0)
        .ok_or_else(|| anyhow::anyhow!("--size must look like 1920x1080, got {s:?}"))?;
    Ok((w, h))
}

/// Exit `0` when every selected scene was exported, `3` when some were skipped (the reasons are
/// listed).
pub fn run_export(args: &ExportArgs, io: &mut Io) -> Result<u8> {
    if args.quality.is_some() && matches!(args.format, Some(FormatArg::Png)) {
        bail!("--quality only applies to webp");
    }
    let size = args.size.as_deref().map(parse_size).transpose()?;
    let project = Project::load(&args.path)?;
    let ws = Workspace::peek(&project)?;
    let board = export(
        &ws,
        &project,
        &ExportOptions {
            out_dir: args.out.clone(),
            format: args.format.map(|f| match f {
                FormatArg::Png => ExportFormat::Png,
                FormatArg::Webp => ExportFormat::Webp,
            }),
            quality: args.quality,
            size,
            scenes: args.scene.clone(),
            approved_only: args.approved_only,
        },
    )?;
    if args.json {
        writeln!(io.out, "{}", redact(&serde_json::to_string_pretty(&board)?))?;
    } else {
        for s in &board.scenes {
            writeln!(
                io.out,
                "  {:<16} {}  {}x{}{}",
                s.scene,
                s.file,
                s.transform.width,
                s.transform.height,
                if s.transform.upscaled {
                    "  (upscaled)"
                } else {
                    ""
                }
            )?;
        }
        writeln!(
            io.out,
            "{} exported to {}",
            board.scenes.len(),
            args.out.display()
        )?;
    }
    for s in &board.skipped {
        writeln!(io.err, "skipped {}: {}", s.scene, redact(&s.reason))?;
    }
    Ok(if board.skipped.is_empty() {
        EXIT_OK
    } else {
        EXIT_INCOMPLETE
    })
}
