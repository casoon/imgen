use std::path::PathBuf;

#[cfg(any(feature = "http-api", feature = "mcp"))]
use clap::Args;
use clap::{Parser, Subcommand};

use crate::backend::Provider;
use crate::convert::ConvertArgs;
use crate::crop::{CropArgs, CropFlags};
use crate::layers::LayersArgs;
#[cfg(any(feature = "http-api", feature = "mcp"))]
use crate::local::cli::LocalArgs;
use crate::models::cmd::ModelsArgs;
use crate::project::build_cmd::{ApplyArgs, GenerateArgs, InitArgs, PlanArgs, StatusArgs};
use crate::project::cmd::ValidateArgs;
use crate::project::export_cmd::ExportArgs;
use crate::project::review_cmd::{ApproveArgs, RejectArgs, ReviewArgs, SelectArgs};
use crate::video::VideoArgs;

/// Generate images via Replicate, Gemini, Higgsfield, fal.ai or Segmind.
#[derive(Parser, Debug)]
#[command(version, about, args_conflicts_with_subcommands = true)]
pub struct Cli {
    /// Text prompt for image generation (ignored when --prompt-file is used).
    pub prompt: Option<String>,

    /// JSON file containing an array of jobs.
    #[arg(long, value_name = "FILE")]
    pub prompt_file: Option<PathBuf>,

    /// Cloud provider for prompt and batch jobs (token: REPLICATE_API_TOKEN, GEMINI_API_KEY,
    /// HF_API_KEY_ID + HF_API_KEY_SECRET, FAL_KEY, SEGMIND_API_KEY).
    #[arg(long, value_enum, default_value_t = Provider::Replicate)]
    pub provider: Provider,

    /// Model: "owner/name" on Replicate, model id on Gemini, endpoint id on Higgsfield and
    /// fal.ai, model slug on Segmind [default: black-forest-labs/flux-1.1-pro,
    /// gemini-nano-banana-3, higgsfield-ai/soul/v2/standard, fal-ai/flux/dev, flux-1.1-pro].
    #[arg(long)]
    pub model: Option<String>,

    /// Input photo(s) the model edits or uses as reference (repeatable; Gemini only). Without
    /// --width/--height the result keeps the first photo's aspect ratio, at most 2048 px.
    #[arg(long, value_name = "PATH")]
    pub image: Vec<PathBuf>,

    /// Output width in pixels [default: 1024].
    #[arg(long)]
    pub width: Option<u32>,

    /// Output height in pixels [default: 768].
    #[arg(long)]
    pub height: Option<u32>,

    /// Output file path (only used for single-prompt mode).
    #[arg(long, default_value = "output.png")]
    pub out: PathBuf,

    /// Convert output to WebP with given quality (0-100). Omit value for default 80.
    #[arg(long, default_missing_value = "80", num_args = 0..=1)]
    pub webp: Option<f32>,

    #[command(flatten)]
    pub crop: CropFlags,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Manage local models (list, info, pull, verify, remove).
    Models(ModelsArgs),
    /// Create an example project (manifest, model catalog entry, .gitignore line).
    Init(InitArgs),
    /// Validate a project manifest (structure, references, models, licenses).
    Validate(ValidateArgs),
    /// Show what a build would create, update or skip, without running anything.
    Plan(PlanArgs),
    /// Build what the plan says is needed.
    Apply(ApplyArgs),
    /// Build one scene.
    Generate(GenerateArgs),
    /// Show built scenes and unfinished jobs.
    Status(StatusArgs),
    /// Compare the candidates of each scene (assessments, ranking, decisions).
    Review(ReviewArgs),
    /// Make a candidate the scene's image; optionally approve it.
    Select(SelectArgs),
    /// Approve the scene's current image, or take the approval back.
    Approve(ApproveArgs),
    /// Reject a candidate; it drops out of the ranking.
    Reject(RejectArgs),
    /// Export the selected images (optionally resized) with a storyboard manifest.
    Export(ExportArgs),
    /// Convert a JSON batch (--prompt-file) into a project manifest.
    Convert(ConvertArgs),
    /// Cut preset formats (16x9, og, pin, linkedin, …) out of an existing image.
    Crop(CropArgs),
    /// Split an image into a background and transparent object layers (Gemini, Nano Banana 3).
    Layers(LayersArgs),
    /// Make a short MP4 clip from a prompt and optional start/end images (Gemini or Higgsfield).
    Video(VideoArgs),
    /// Serve the local HTTP API (loopback unless IMGEN_API_TOKEN is set).
    #[cfg(feature = "http-api")]
    Serve(ServeArgs),
    /// Serve MCP tools over stdio (plan, generate, job status, cancel).
    #[cfg(feature = "mcp")]
    Mcp(ServiceArgs),
}

/// What the servers work on. Clients name projects by id and never send file paths, so these
/// arguments are the whole file access a client gets.
#[cfg(any(feature = "http-api", feature = "mcp"))]
#[derive(Args, Debug)]
pub struct ServiceArgs {
    /// Project directory or manifest the server may work on (repeatable) [default: .].
    #[arg(long = "project", value_name = "DIR")]
    pub projects: Vec<PathBuf>,

    /// Model catalog [default: $IMGEN_CATALOG, ./imgen.catalog.json, ~/.imgen/catalog.json].
    #[arg(long, value_name = "FILE")]
    pub catalog: Option<PathBuf>,

    #[command(flatten)]
    pub local: LocalArgs,

    /// Measured run times [default: $IMGEN_BENCHMARKS or imgen.benchmarks.json in the project].
    #[arg(long, value_name = "FILE", help_heading = "Estimates")]
    pub benchmarks: Option<PathBuf>,

    /// Price list for cloud costs [default: $IMGEN_PRICES or imgen.prices.json in the project].
    #[arg(long, value_name = "FILE", help_heading = "Estimates")]
    pub prices: Option<PathBuf>,

    /// Label under which local measurements are looked up [default: <os>-<arch>-<memory>gb].
    #[arg(long, value_name = "LABEL", help_heading = "Estimates")]
    pub hardware: Option<String>,
}

#[cfg(any(feature = "http-api", feature = "mcp"))]
impl ServiceArgs {
    pub fn registry(&self) -> anyhow::Result<crate::api::jobs::Registry> {
        let mut registry = crate::api::jobs::Registry::new(
            self.catalog.clone(),
            self.local.clone(),
            self.benchmarks.clone(),
            self.prices.clone(),
            self.hardware.clone(),
        );
        let projects = if self.projects.is_empty() {
            vec![PathBuf::from(".")]
        } else {
            self.projects.clone()
        };
        for p in &projects {
            registry.register(p)?;
        }
        Ok(registry)
    }
}

/// Serve the local HTTP API.
#[cfg(feature = "http-api")]
#[derive(Args, Debug)]
pub struct ServeArgs {
    /// Address to listen on. Anything but loopback needs IMGEN_API_TOKEN (16+ characters).
    #[arg(long, value_name = "ADDR", default_value = "127.0.0.1:8750")]
    pub bind: std::net::SocketAddr,

    #[command(flatten)]
    pub service: ServiceArgs,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webp_flag_defaults_to_80_without_value() {
        let cli = Cli::parse_from(["imgen", "x", "--webp"]);
        assert_eq!(cli.webp, Some(80.0));
        assert_eq!(Cli::parse_from(["imgen", "x"]).webp, None);
    }

    #[test]
    fn project_subcommands_parse_with_their_flags() {
        let cli = Cli::parse_from([
            "imgen", "plan", "p", "--json", "--force", "a", "--force", "b",
        ]);
        let Some(Command::Plan(a)) = cli.command else {
            panic!("plan")
        };
        assert!(a.common.json);
        assert_eq!(a.force, ["a", "b"]);
        assert_eq!(a.common.path, PathBuf::from("p"));

        let cli = Cli::parse_from(["imgen", "apply", "--dry-run", "--backend", "replicate"]);
        let Some(Command::Apply(a)) = cli.command else {
            panic!("apply")
        };
        assert!(a.dry_run);
        assert_eq!(a.common.backend.as_deref(), Some("replicate"));
        assert_eq!(a.common.path, PathBuf::from("."));

        let cli = Cli::parse_from(["imgen", "generate", "harbor", "proj", "--force"]);
        let Some(Command::Generate(g)) = cli.command else {
            panic!("generate")
        };
        assert_eq!((g.scene.as_str(), g.force), ("harbor", true));
        assert_eq!(g.common.path, PathBuf::from("proj"));

        for args in [
            vec!["imgen", "init"],
            vec!["imgen", "status", "--json"],
            vec!["imgen", "convert", "batch.json"],
        ] {
            assert!(Cli::try_parse_from(args).unwrap().command.is_some());
        }
        // Only the replicate backend can be chosen in a release build.
        assert!(Cli::try_parse_from(["imgen", "apply", "--backend", "mock"]).is_err());
    }

    #[test]
    fn local_backend_review_and_export_commands_parse() {
        let cli = Cli::parse_from([
            "imgen",
            "apply",
            "--backend",
            "local",
            "--worker",
            "w.py",
            "--allow-downscale",
            "--memory-profile",
            "vram8",
            "--max-cost",
            "1.5",
        ]);
        let Some(Command::Apply(a)) = cli.command else {
            panic!("apply")
        };
        assert_eq!(a.common.backend.as_deref(), Some("local"));
        assert!(a.common.local.allow_downscale);
        assert_eq!(a.common.local.memory_profile.as_deref(), Some("vram8"));
        assert_eq!(a.common.max_cost, Some(1.5));
        // Downscaling is never on by itself.
        let cli = Cli::parse_from(["imgen", "apply", "--backend", "local"]);
        let Some(Command::Apply(a)) = cli.command else {
            panic!("apply")
        };
        assert!(!a.common.local.allow_downscale);

        let cli = Cli::parse_from(["imgen", "select", "harbor", "ab12cd", "proj", "--approve"]);
        let Some(Command::Select(s)) = cli.command else {
            panic!("select")
        };
        assert_eq!(
            (s.scene.as_str(), s.candidate.as_str(), s.approve),
            ("harbor", "ab12cd", true)
        );
        assert_eq!(s.common.path, PathBuf::from("proj"));
        for args in [
            vec!["imgen", "review", "--weight", "identity=2", "--scene", "a"],
            vec!["imgen", "approve", "harbor", "--release"],
            vec!["imgen", "reject", "harbor", "ab", "--note", "no"],
            vec!["imgen", "export", "--out", "dist", "--size", "1920x1080"],
        ] {
            assert!(Cli::try_parse_from(args).unwrap().command.is_some());
        }
        assert!(
            Cli::try_parse_from(["imgen", "export"]).is_err(),
            "--out is required"
        );
    }

    #[test]
    fn crop_flags_parse_for_generation_and_the_crop_command() {
        let cli = Cli::parse_from(["imgen", "x", "--crops", "16x9,4x3,og", "--focus", "top"]);
        assert_eq!(cli.crop.crops, ["16x9", "4x3", "og"]);
        assert_eq!(cli.crop.focus.as_deref(), Some("top"));
        assert_eq!(cli.crop.crop_pattern, "{name}-{preset}.webp");
        assert_eq!(cli.crop.crop_quality, 80.0);

        let cli = Cli::parse_from([
            "imgen",
            "crop",
            "m.png",
            "--crops",
            "linkedin",
            "--crop-dir",
            "out",
            "--crop-upscale",
        ]);
        let Some(Command::Crop(c)) = cli.command else {
            panic!("crop")
        };
        assert_eq!(c.master, Some(PathBuf::from("m.png")));
        assert_eq!(c.flags.crop_dir, Some(PathBuf::from("out")));
        assert!(c.flags.crop_upscale);
        assert!(Cli::try_parse_from(["imgen", "crop", "--list"]).is_ok());
        assert!(
            Cli::try_parse_from(["imgen", "crop"]).is_err(),
            "MASTER or --list"
        );
    }

    #[test]
    fn models_subcommand_parses_and_prompt_mode_is_unchanged() {
        let cli = Cli::parse_from(["imgen", "models", "list"]);
        assert!(matches!(cli.command, Some(Command::Models(_))));
        let cli = Cli::parse_from(["imgen", "a cat", "--model", "o/n"]);
        assert!(cli.command.is_none());
        assert_eq!(cli.prompt.as_deref(), Some("a cat"));
    }
}
