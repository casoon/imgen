//! Command-line side of the local backend: the `--backend local` options, the memory budget and
//! the backend itself, built from them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};

use super::backend::{LocalBackend, LocalConfig};
use super::resources::{AdjustPolicy, BudgetProfile, EstimateParams, MemoryBudget, MemoryKind};
use super::worker::{Timeouts, WorkerSpec};
use crate::models::catalog::{Catalog, Platform};
use crate::models::store::ModelStore;
use crate::route::LocalLimits;

/// Options of `--backend local`. Nothing here has an effect for another backend.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct LocalArgs {
    /// Worker script to start (Python, see docs/reference/worker-protocol.md) [env: IMGEN_WORKER].
    #[cfg_attr(
        feature = "cli",
        arg(long, value_name = "FILE", help_heading = "Local backend")
    )]
    pub worker: Option<PathBuf>,

    /// Inference engine the worker uses.
    #[cfg_attr(feature = "cli", arg(
        long,
        value_name = "NAME",
        default_value = "mflux",
        value_parser = ["mflux", "diffusers", "fake"],
        help_heading = "Local backend"
    ))]
    pub engine: String,

    /// Interpreter that runs the worker [env: IMGEN_PYTHON].
    #[cfg_attr(
        feature = "cli",
        arg(long, value_name = "PROGRAM", help_heading = "Local backend")
    )]
    pub python: Option<PathBuf>,

    /// JSON file that maps a model id to the engine parameters passed to the worker.
    #[cfg_attr(
        feature = "cli",
        arg(long, value_name = "FILE", help_heading = "Local backend")
    )]
    pub engine_params: Option<PathBuf>,

    /// Model store [default: $IMGEN_MODELS_DIR, ~/.imgen/models]. Models must be installed there.
    #[cfg_attr(
        feature = "cli",
        arg(long, value_name = "DIR", help_heading = "Local backend")
    )]
    pub models_dir: Option<PathBuf>,

    /// Memory budget as a named size [default: detected: unified memory on a Mac, NVIDIA VRAM
    /// elsewhere]. For other sizes use --memory-gib.
    #[cfg_attr(feature = "cli", arg(
        long,
        value_name = "PROFILE",
        value_parser = clap::builder::PossibleValuesParser::new(BudgetProfile::NAMES),
        conflicts_with_all = ["memory_gib", "memory_kind"],
        help_heading = "Local backend"
    ))]
    pub memory_profile: Option<String>,

    /// Memory budget in GiB; needs --memory-kind.
    #[cfg_attr(feature = "cli", arg(
        long,
        value_name = "N",
        value_parser = clap::value_parser!(u64).range(1..=4096),
        requires = "memory_kind",
        help_heading = "Local backend"
    ))]
    pub memory_gib: Option<u64>,

    /// Kind of the memory given with --memory-gib.
    #[cfg_attr(feature = "cli", arg(
        long,
        value_name = "KIND",
        value_parser = ["unified", "vram"],
        requires = "memory_gib",
        help_heading = "Local backend"
    ))]
    pub memory_kind: Option<String>,

    /// Agree that a job which does not fit the memory budget runs smaller (same aspect ratio,
    /// sides a multiple of 16). Without this flag such a job is refused.
    #[cfg_attr(feature = "cli", arg(long, help_heading = "Local backend"))]
    pub allow_downscale: bool,
}

impl Default for LocalArgs {
    fn default() -> Self {
        Self {
            worker: None,
            engine: "mflux".into(),
            python: None,
            engine_params: None,
            models_dir: None,
            memory_profile: None,
            memory_gib: None,
            memory_kind: None,
            allow_downscale: false,
        }
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home(rel: &str) -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|h| PathBuf::from(h).join(rel))
}

impl LocalArgs {
    fn budget(&self) -> Result<MemoryBudget> {
        if let Some(name) = self.memory_profile.as_deref() {
            let p = BudgetProfile::from_name(name)
                .with_context(|| format!("Unknown memory profile {name:?}"))?;
            return Ok(MemoryBudget::profile(p));
        }
        match (self.memory_gib, self.memory_kind.as_deref()) {
            (Some(g), Some(k)) => {
                let kind = match k {
                    "unified" => MemoryKind::Unified,
                    "vram" => MemoryKind::Vram,
                    other => bail!("Unknown memory kind {other:?} (unified or vram)"),
                };
                Ok(MemoryBudget::from_gib(g, kind))
            }
            (None, None) => MemoryBudget::detect().map_err(|e| {
                anyhow::anyhow!(
                    "{e}; pass --memory-profile NAME or --memory-gib N --memory-kind unified|vram"
                )
            }),
            _ => bail!("--memory-gib and --memory-kind belong together"),
        }
    }

    fn store(&self) -> Result<ModelStore> {
        let dir = self
            .models_dir
            .clone()
            .or_else(|| env_path("IMGEN_MODELS_DIR"))
            .or_else(|| home(".imgen/models"))
            .context("Cannot locate the model store; pass --models-dir")?;
        Ok(ModelStore::new(dir))
    }

    /// What routing and the plan need to know about this machine.
    pub fn limits(&self) -> Result<LocalLimits> {
        Ok(LocalLimits {
            budget: self.budget()?,
            estimate: EstimateParams::default(),
            adjust: self.adjust(),
            store: Some(self.store()?),
            platform: Platform::host(),
            engine: self.engine.clone(),
        })
    }

    pub fn adjust(&self) -> AdjustPolicy {
        if self.allow_downscale {
            AdjustPolicy::AllowDownscale
        } else {
            AdjustPolicy::Reject
        }
    }

    fn engine_params(&self) -> Result<HashMap<String, serde_json::Value>> {
        let Some(path) = &self.engine_params else {
            return Ok(HashMap::new());
        };
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("Cannot read {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| {
            format!(
                "{} must be a JSON object that maps model ids to parameters",
                path.display()
            )
        })
    }

    /// The local backend for the project in `root`. Creating it starts no process; the worker
    /// starts with the first job. Planning does not need a worker (`for_jobs` is `false`).
    pub fn backend(&self, root: &Path, catalog: &Catalog, for_jobs: bool) -> Result<LocalBackend> {
        // The worker runs in the project directory, so relative paths given on the command line
        // are resolved against the current directory first.
        let script = match self.worker.clone().or_else(|| env_path("IMGEN_WORKER")) {
            Some(s) => std::path::absolute(&s)?,
            None if for_jobs => {
                bail!("--backend local needs a worker: pass --worker FILE or set IMGEN_WORKER")
            }
            None => PathBuf::new(),
        };
        let python = self
            .python
            .clone()
            .or_else(|| env_path("IMGEN_PYTHON"))
            .unwrap_or_else(|| PathBuf::from("python3"));
        // A bare name like `python3` is looked up on PATH; a relative path is not.
        let python = if python.components().count() > 1 {
            std::path::absolute(&python)?
        } else {
            python
        };
        let spec = WorkerSpec {
            program: python,
            args: vec![
                script.to_string_lossy().into_owned(),
                "--engine".into(),
                self.engine.clone(),
            ],
            work_dir: root.to_path_buf(),
            timeouts: Timeouts::default(),
        };
        let mut cfg = LocalConfig::new(spec, self.budget()?);
        cfg.adjust = self.adjust();
        cfg.platform = Platform::host();
        cfg.engine = self.engine.clone();
        cfg.engine_params = self.engine_params()?;
        Ok(LocalBackend::new(catalog.clone(), Some(self.store()?), cfg))
    }
}

/// Polling is a formality for the local backend (the job is done when it is submitted), but a
/// slow model must not run into the cloud default.
pub const LOCAL_POLL: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(3600));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_and_downscale_consent_are_explicit() {
        let a = LocalArgs {
            memory_profile: Some("vram8".into()),
            ..LocalArgs::default()
        };
        assert_eq!(
            a.budget().unwrap(),
            MemoryBudget::profile(BudgetProfile::Vram8)
        );
        assert_eq!(a.adjust(), AdjustPolicy::Reject, "never without the flag");
        let a = LocalArgs {
            allow_downscale: true,
            ..a
        };
        assert_eq!(a.adjust(), AdjustPolicy::AllowDownscale);
    }

    #[test]
    fn generic_memory_flags_and_profiles_give_the_same_budget() {
        let g = LocalArgs {
            memory_gib: Some(32),
            memory_kind: Some("unified".into()),
            ..LocalArgs::default()
        };
        let p = LocalArgs {
            memory_profile: Some("unified32".into()),
            ..LocalArgs::default()
        };
        assert_eq!(g.budget().unwrap(), p.budget().unwrap());
        let v = LocalArgs {
            memory_gib: Some(20),
            memory_kind: Some("vram".into()),
            ..LocalArgs::default()
        };
        let b = v.budget().unwrap();
        assert_eq!(
            (b.total_bytes, b.kind),
            (20 * crate::local::resources::GIB, MemoryKind::Vram)
        );
        let half = LocalArgs {
            memory_gib: Some(20),
            ..LocalArgs::default()
        };
        assert!(half.budget().is_err());
    }

    #[test]
    fn a_missing_worker_is_reported_before_anything_starts() {
        std::env::remove_var("IMGEN_WORKER");
        let a = LocalArgs {
            memory_profile: Some("unified16".into()),
            models_dir: Some(PathBuf::from("/nonexistent-models")),
            ..LocalArgs::default()
        };
        let catalog =
            Catalog::parse(include_str!("../../fixtures/models/catalog.fixture.json")).unwrap();
        let e = a.backend(Path::new("."), &catalog, true).err().unwrap();
        assert!(
            a.backend(Path::new("."), &catalog, false).is_ok(),
            "planning needs no worker"
        );
        assert!(e.to_string().contains("--worker"), "{e}");
    }
}
