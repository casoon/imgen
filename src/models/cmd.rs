//! `imgen models …`: list, info, pull, verify, remove.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use super::catalog::Catalog;
use super::store::{Fetcher, HttpFetcher, InstallState, ModelStore};

/// Manage local models.
#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct ModelsArgs {
    /// Model catalog file [default: $IMGEN_CATALOG or ~/.imgen/catalog.json].
    #[cfg_attr(feature = "cli", arg(long, value_name = "FILE", global = true))]
    pub catalog: Option<PathBuf>,

    /// Model store directory [default: $IMGEN_MODELS_DIR or ~/.imgen/models].
    #[cfg_attr(feature = "cli", arg(long, value_name = "DIR", global = true))]
    pub store: Option<PathBuf>,

    #[cfg_attr(feature = "cli", command(subcommand))]
    pub action: ModelsAction,
}

#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Subcommand))]
pub enum ModelsAction {
    /// List catalog models and whether they are installed.
    List,
    /// Show catalog details and install state of one model.
    Info { id: String },
    /// Download and install a model (the only models command that uses the network).
    Pull { id: String },
    /// Check installed files against size and SHA-256 (offline). Without an id: all installed.
    Verify { id: Option<String> },
    /// Remove a model that imgen installed.
    Remove { id: String },
}

fn home_path(rel: &str) -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .context("Cannot locate the home directory; pass --catalog and --store")?;
    Ok(PathBuf::from(home).join(rel))
}

fn env_or(name: &str, rel: &str) -> Result<PathBuf> {
    match std::env::var_os(name) {
        Some(v) if !v.is_empty() => Ok(PathBuf::from(v)),
        _ => home_path(rel),
    }
}

pub async fn run(args: &ModelsArgs) -> Result<()> {
    let catalog_path = match &args.catalog {
        Some(p) => p.clone(),
        None => env_or("IMGEN_CATALOG", ".imgen/catalog.json")?,
    };
    let store_path = match &args.store {
        Some(p) => p.clone(),
        None => env_or("IMGEN_MODELS_DIR", ".imgen/models")?,
    };
    let catalog = Catalog::load(&catalog_path)?;
    let store = ModelStore::new(store_path);
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .build()
        .context("Failed to build HTTP client")?;
    execute(
        &args.action,
        &catalog,
        &store,
        &HttpFetcher::new(client),
        &mut std::io::stdout(),
    )
    .await
}

pub async fn execute<F: Fetcher>(
    action: &ModelsAction,
    catalog: &Catalog,
    store: &ModelStore,
    fetcher: &F,
    out: &mut dyn Write,
) -> Result<()> {
    match action {
        ModelsAction::List => {
            for m in &catalog.models {
                writeln!(
                    out,
                    "{}\t{}\t{}\t{}\t{}{}",
                    m.id,
                    m.revision,
                    m.backend,
                    m.quantization.as_deref().unwrap_or("-"),
                    store.state(m),
                    if m.fixture { "\t[fixture]" } else { "" }
                )?;
            }
        }
        ModelsAction::Info { id } => {
            let m = catalog.get(id)?;
            let c = &m.capabilities;
            writeln!(out, "id:           {}", m.id)?;
            writeln!(out, "revision:     {}", m.revision)?;
            writeln!(out, "backend:      {}", m.backend)?;
            writeln!(
                out,
                "quantization: {}",
                m.quantization.as_deref().unwrap_or("-")
            )?;
            writeln!(out, "references:   up to {}", c.max_references)?;
            writeln!(out, "features:     {}", join_or_dash(&c.features))?;
            writeln!(
                out,
                "size limits:  {}..={} px per side{}",
                m.limits.min_side,
                m.limits.max_side,
                m.limits
                    .max_pixels
                    .map(|p| format!(", at most {p} pixels"))
                    .unwrap_or_default()
            )?;
            writeln!(out, "license:      {}", m.license.spdx)?;
            writeln!(out, "source:       {}", m.source.url)?;
            writeln!(out, "files:        {}", m.files.len())?;
            writeln!(out, "state:        {}", store.state(m))?;
            if m.fixture {
                writeln!(out, "fixture:      yes (test data, cannot be pulled)")?;
            }
        }
        ModelsAction::Pull { id } => {
            let m = catalog.get(id)?;
            let installed = store
                .pull(m, fetcher, &mut |msg| eprintln!("{msg}"))
                .await?;
            writeln!(
                out,
                "{}",
                if installed {
                    format!("Installed {} ({})", m.id, m.revision)
                } else {
                    format!(
                        "{} ({}) is already installed and verified",
                        m.id, m.revision
                    )
                }
            )?;
        }
        ModelsAction::Verify { id } => {
            let targets: Vec<_> = match id {
                Some(id) => vec![catalog.get(id)?],
                None => catalog
                    .models
                    .iter()
                    .filter(|m| store.state(m) == InstallState::Installed)
                    .collect(),
            };
            let mut failed = 0;
            for m in targets {
                match store.verify(m) {
                    Ok(_) => writeln!(out, "{} ({}): ok", m.id, m.revision)?,
                    Err(e) => {
                        failed += 1;
                        writeln!(out, "{} ({}): FAILED: {e}", m.id, m.revision)?;
                    }
                }
            }
            if failed > 0 {
                bail!("{failed} model(s) failed verification");
            }
        }
        ModelsAction::Remove { id } => {
            let m = catalog.get(id)?;
            if store.remove(m)? {
                writeln!(out, "Removed {} ({})", m.id, m.revision)?;
            } else {
                bail!("{} is not installed", m.id);
            }
        }
    }
    Ok(())
}

fn join_or_dash(items: &[String]) -> String {
    if items.is_empty() {
        "-".into()
    } else {
        items.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::models::testutil::TempDir;

    struct CountingFetcher(AtomicUsize);

    impl Fetcher for CountingFetcher {
        async fn fetch(&self, _url: &str, _dest: &Path, _resume_from: u64) -> Result<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            bail!("network must not be used")
        }
    }

    async fn run_action(action: ModelsAction, store: &ModelStore, f: &CountingFetcher) -> String {
        let catalog =
            Catalog::parse(include_str!("../../fixtures/models/catalog.fixture.json")).unwrap();
        let mut out = Vec::new();
        execute(&action, &catalog, store, f, &mut out)
            .await
            .unwrap();
        String::from_utf8(out).unwrap()
    }

    #[tokio::test]
    async fn list_info_verify_never_touch_the_network() {
        let tmp = TempDir::new();
        let store = ModelStore::new(tmp.path());
        let f = CountingFetcher(AtomicUsize::new(0));

        let list = run_action(ModelsAction::List, &store, &f).await;
        assert!(list.contains("fixture/text-only"));
        assert!(list.contains("not installed"));
        assert!(list.contains("[fixture]"));
        let info = run_action(
            ModelsAction::Info {
                id: "fixture/with-references".into(),
            },
            &store,
            &f,
        )
        .await;
        assert!(info.contains("up to 3"));
        run_action(ModelsAction::Verify { id: None }, &store, &f).await;
        assert_eq!(f.0.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn unknown_model_is_an_error() {
        let tmp = TempDir::new();
        let store = ModelStore::new(tmp.path());
        let catalog =
            Catalog::parse(include_str!("../../fixtures/models/catalog.fixture.json")).unwrap();
        let f = CountingFetcher(AtomicUsize::new(0));
        let err = execute(
            &ModelsAction::Pull {
                id: "nope/x".into(),
            },
            &catalog,
            &store,
            &f,
            &mut Vec::new(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("Unknown model"));
        assert_eq!(f.0.load(Ordering::SeqCst), 0);
    }
}
