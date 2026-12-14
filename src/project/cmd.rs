//! `imgen validate`: a thin entry point to load and check a project before generation.
//! The full project CLI follows with CLI-001.

use std::path::PathBuf;

use anyhow::{bail, Result};

use super::compose::compose;
use super::resolve::{resolve_project_with, ResolvedScene};
use super::Project;
use crate::estimate::Estimator;
use crate::license::check_scene;
use crate::models::catalog::Catalog;
use crate::route::{route, RouteContext, AUTO};

/// Check a project manifest: structure, ids, references, files, and (with a catalog) model
/// compatibility, reference limits and licenses.
#[derive(Debug)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct ValidateArgs {
    /// Project directory or manifest file.
    #[cfg_attr(feature = "cli", arg(value_name = "PROJECT", default_value = "."))]
    pub path: PathBuf,

    /// Model catalog; enables resolving scenes against model limits, reference limits and
    /// license checks.
    #[cfg_attr(feature = "cli", arg(long, value_name = "FILE"))]
    pub catalog: Option<PathBuf>,

    /// Print the resolved configuration as JSON on stdout (needs --catalog).
    #[cfg_attr(feature = "cli", arg(long))]
    pub json: bool,
}

pub fn run(args: &ValidateArgs) -> Result<()> {
    if args.json && args.catalog.is_none() {
        bail!("--json needs --catalog to resolve models");
    }
    let project = Project::load(&args.path)?;
    let mut problems: Vec<String> = project
        .check_files()
        .iter()
        .map(|e| e.to_string())
        .collect();

    let Some(catalog_path) = &args.catalog else {
        if !problems.is_empty() {
            bail!("{}", problems.join("\n"));
        }
        eprintln!(
            "ok: {} assets, {} scenes (structure only; pass --catalog to resolve scenes)",
            project.manifest.assets.len(),
            project.manifest.scenes.len()
        );
        return Ok(());
    };

    let catalog = Catalog::load(catalog_path)?;
    // `model: auto` is routed without a backend here: capabilities, size and license only. The
    // plan routes again with the backend of the run.
    let estimator = Estimator::default();
    let mut router = |s: &ResolvedScene| {
        let references = compose(&project, s, usize::MAX, AUTO)
            .map_err(|e| e.to_string())?
            .items
            .len();
        let ctx = RouteContext {
            backend: None,
            local: None,
            estimator: &estimator,
        };
        let d = route(&ctx, &project.manifest, &catalog, s, references);
        d.chosen
            .clone()
            .ok_or_else(|| d.blocked_reasons(&s.id).join("; "))
    };
    let resolved = match resolve_project_with(&project, &catalog, &mut router) {
        Ok(r) => Some(r),
        Err(errors) => {
            problems.extend(errors.iter().map(|e| e.to_string()));
            None
        }
    };
    if let Some(resolved) = &resolved {
        for scene in &resolved.scenes {
            let entry = catalog.get(&scene.model)?;
            if let Err(e) = compose(
                &project,
                scene,
                entry.capabilities.max_references,
                &entry.id,
            ) {
                problems.push(format!("scene {}: {e}", scene.id));
            }
            let report = check_scene(&project.manifest, scene, entry);
            for f in report.uncleared() {
                let level = if f.blocked { "blocked" } else { "warning" };
                eprintln!("{level}: scene {}: {}: {}", scene.id, f.subject, f.detail);
                if f.blocked {
                    problems.push(format!(
                        "scene {}: {} is blocked for commercial use ({})",
                        scene.id, f.subject, f.detail
                    ));
                }
            }
        }
    }
    if !problems.is_empty() {
        bail!("{}", problems.join("\n"));
    }
    let resolved = resolved.expect("no problems implies resolved");
    if args.json {
        println!("{}", resolved.to_json());
    } else {
        eprintln!("ok: {} scenes resolved", resolved.scenes.len());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::fixture;

    fn args(path: PathBuf, catalog: bool, json: bool) -> ValidateArgs {
        ValidateArgs {
            path,
            catalog: catalog.then(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("fixtures/models/catalog.fixture.json")
            }),
            json,
        }
    }

    #[test]
    fn valid_project_passes_with_and_without_catalog() {
        assert!(run(&args(fixture("valid"), false, false)).is_ok());
        assert!(run(&args(fixture("valid"), true, true)).is_ok());
    }

    #[test]
    fn auto_models_validate_by_capability_without_a_backend() {
        let dir = crate::models::testutil::TempDir::new();
        std::fs::create_dir(dir.path().join("refs")).unwrap();
        std::fs::write(
            dir.path().join("refs/e.png"),
            crate::build::quality::testutil::png(1, 1, 1),
        )
        .unwrap();
        let manifest = |extra: &str| {
            format!(
                "schema_version: 1\nproject: {{ id: t, default_profile: p }}\n\
                 profiles:\n  - {{ id: p, model: auto, width: 1024, height: 1024{extra} }}\n\
                 assets:\n  - {{ id: e, kind: figure, description: E, references: [{{ path: refs/e.png }}] }}\n\
                 scenes:\n  - {{ id: s, prompt: E, assets: [e] }}\n"
            )
        };
        std::fs::write(dir.path().join("imgen.yaml"), manifest("")).unwrap();
        assert!(run(&args(dir.path().to_path_buf(), true, false)).is_ok());
        // A size no model supports: validation fails and says why for every model.
        std::fs::write(
            dir.path().join("imgen.yaml"),
            manifest("").replace("1024, height: 1024", "9000, height: 9000"),
        )
        .unwrap();
        let e = run(&args(dir.path().to_path_buf(), true, false))
            .unwrap_err()
            .to_string();
        assert!(e.contains("no model qualifies"), "{e}");
    }

    #[test]
    fn json_needs_a_catalog_and_invalid_manifests_fail() {
        assert!(run(&args(fixture("valid"), false, true)).is_err());
        let bad = fixture("invalid").join("duplicate-id.yaml");
        let e = run(&args(bad, false, false)).unwrap_err().to_string();
        assert!(e.contains("duplicate asset id"), "{e}");
    }
}
