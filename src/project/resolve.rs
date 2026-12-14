//! Scene and profile resolution (PRJ-003). Priority per field: scene, then profile, then
//! project defaults. Incompatible sizes are rejected with a hint, never adjusted.

use std::collections::BTreeMap;

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::manifest::{parse_ratio, ProjectError, SeedMode, Settings};
use super::Project;
use crate::models::catalog::{Catalog, CatalogError, JobRequirements};

/// Which layer a resolved value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    Scene,
    Profile,
    Default,
    /// Not given anywhere: derived or built-in.
    Derived,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolvedScene {
    pub id: String,
    pub prompt: String,
    pub composition: Option<String>,
    pub profile: Option<String>,
    pub model: String,
    pub width: u32,
    pub height: u32,
    pub aspect_ratio: String,
    pub steps: Option<u32>,
    pub seed: u64,
    pub variants: u32,
    pub commercial: bool,
    /// Asset ids in the order the scene lists them.
    pub assets: Vec<String>,
    /// Chosen variant per asset id.
    pub asset_variants: BTreeMap<String, String>,
    /// Layer each setting came from.
    pub sources: BTreeMap<&'static str, Layer>,
}

#[derive(Debug, Serialize)]
pub struct ResolvedProject {
    pub schema_version: u32,
    pub project: String,
    pub scenes: Vec<ResolvedScene>,
}

impl ResolvedProject {
    /// Deterministic JSON: field order is fixed and maps are sorted.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("resolved project serializes")
    }
}

const DEFAULT_VARIANTS: u32 = 1;

fn pick<T: Clone>(
    layers: &[(Layer, &Settings)],
    get: impl Fn(&Settings) -> Option<T>,
) -> Option<(T, Layer)> {
    layers.iter().find_map(|(l, s)| get(s).map(|v| (v, *l)))
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

fn reduced_ratio(w: u32, h: u32) -> (u32, u32) {
    let g = gcd(w, h);
    (w / g, h / g)
}

/// Derived seed of the `per_scene` rule: first four bytes of SHA-256 over salt and scene id.
fn derive_seed(salt: u64, scene_id: &str) -> u64 {
    let d = Sha256::digest(format!("imgen-seed-v1:{salt}:{scene_id}"));
    u64::from(u32::from_be_bytes([d[0], d[1], d[2], d[3]]))
}

/// Picks the model of a scene whose model is `auto` (RTE-001). Gets the scene with everything but
/// the model resolved; returns the model id or why none qualifies.
pub type Router<'a> = &'a mut dyn FnMut(&ResolvedScene) -> Result<String, String>;

#[allow(dead_code)] // the plan resolves per scene itself; kept for tests and callers
pub fn resolve_project(
    project: &Project,
    catalog: &Catalog,
) -> Result<ResolvedProject, Vec<ProjectError>> {
    resolve_project_with(project, catalog, &mut |_| {
        Err("model \"auto\" is chosen by routing".to_string())
    })
}

pub fn resolve_project_with(
    project: &Project,
    catalog: &Catalog,
    router: Router,
) -> Result<ResolvedProject, Vec<ProjectError>> {
    let mut scenes = Vec::new();
    let mut errors = Vec::new();
    for i in 0..project.manifest.scenes.len() {
        match resolve_scene_with(project, i, catalog, router) {
            Ok(s) => scenes.push(s),
            Err(e) => errors.push(e),
        }
    }
    if errors.is_empty() {
        Ok(ResolvedProject {
            schema_version: project.manifest.schema_version,
            project: project.manifest.project.id.value.clone(),
            scenes,
        })
    } else {
        Err(errors)
    }
}

#[allow(dead_code)] // the plan resolves per scene itself; kept for tests and callers
pub fn resolve_scene(
    project: &Project,
    index: usize,
    catalog: &Catalog,
) -> Result<ResolvedScene, ProjectError> {
    resolve_scene_with(project, index, catalog, &mut |_| {
        Err("model \"auto\" is chosen by routing".to_string())
    })
}

pub fn resolve_scene_with(
    project: &Project,
    index: usize,
    catalog: &Catalog,
    router: Router,
) -> Result<ResolvedScene, ProjectError> {
    let m = &project.manifest;
    let scene = &m.scenes[index];
    let fail = |path: &str, message: String| ProjectError {
        file: project.file.clone(),
        line: Some(scene.id.referenced.line()),
        column: Some(scene.id.referenced.column()),
        path: format!("scenes[{index}]{path}"),
        message,
    };

    let profile_id = scene
        .profile
        .as_ref()
        .or(m.project.default_profile.as_ref())
        .map(|p| p.value.clone());
    let profile = profile_id
        .as_deref()
        .and_then(|id| m.profiles.iter().find(|p| p.id.value == id));

    let scene_layer = Settings {
        aspect_ratio: scene
            .aspect_ratio
            .clone()
            .or_else(|| scene.overrides.aspect_ratio.clone()),
        ..scene.overrides.clone()
    };
    let profile_layer = profile.map(|p| p.settings()).unwrap_or_default();
    let layers = [
        (Layer::Scene, &scene_layer),
        (Layer::Profile, &profile_layer),
        (Layer::Default, &m.defaults),
    ];

    let mut sources = BTreeMap::new();
    fn take<T>(
        sources: &mut BTreeMap<&'static str, Layer>,
        name: &'static str,
        v: Option<(T, Layer)>,
    ) -> Option<T> {
        v.map(|(x, l)| {
            sources.insert(name, l);
            x
        })
    }

    let model =
        take(&mut sources, "model", pick(&layers, |s| s.model.clone())).ok_or_else(|| {
            fail(
                ".model",
                "no model set in the scene, its profile or defaults".into(),
            )
        })?;
    let width = take(&mut sources, "width", pick(&layers, |s| s.width));
    let height = take(&mut sources, "height", pick(&layers, |s| s.height));
    let (Some(width), Some(height)) = (width, height) else {
        return Err(fail(
            ".width",
            "no width and height set in the scene, its profile or defaults".into(),
        ));
    };
    let steps = take(&mut sources, "steps", pick(&layers, |s| s.steps));
    let variants =
        take(&mut sources, "variants", pick(&layers, |s| s.variants)).unwrap_or_else(|| {
            sources.insert("variants", Layer::Derived);
            DEFAULT_VARIANTS
        });
    let commercial = take(&mut sources, "commercial", pick(&layers, |s| s.commercial))
        .unwrap_or_else(|| {
            sources.insert("commercial", Layer::Derived);
            false
        });
    let seed = match take(&mut sources, "seed", pick(&layers, |s| s.seed.clone())) {
        Some(r) if r.rule == SeedMode::Fixed => r.value.unwrap_or(0),
        Some(r) => derive_seed(r.value.unwrap_or(0), &scene.id.value),
        None => {
            sources.insert("seed", Layer::Derived);
            derive_seed(0, &scene.id.value)
        }
    };

    // Size against aspect ratio and model: rejected, never adjusted.
    let (rw, rh) = reduced_ratio(width, height);
    let declared = take(
        &mut sources,
        "aspect_ratio",
        pick(&layers, |s| s.aspect_ratio.clone()),
    );
    let aspect_ratio = match declared {
        Some(r) => {
            let (dw, dh) = parse_ratio(&r).expect("validated when the manifest was loaded");
            if reduced_ratio(dw, dh) != (rw, rh) {
                return Err(fail(
                    ".aspect_ratio",
                    format!(
                        "{width}x{height} is {rw}:{rh}, not the requested {r}; size was not changed. Set width and height in the scene overrides to match {r}"
                    ),
                ));
            }
            r
        }
        None => {
            sources.insert("aspect_ratio", Layer::Derived);
            format!("{rw}:{rh}")
        }
    };

    let mut resolved = ResolvedScene {
        id: scene.id.value.clone(),
        prompt: scene.prompt.clone(),
        composition: scene.composition.clone(),
        profile: profile_id,
        model: model.clone(),
        width,
        height,
        aspect_ratio: aspect_ratio.clone(),
        steps,
        seed,
        variants,
        commercial,
        assets: scene.assets.iter().map(|a| a.value.clone()).collect(),
        asset_variants: scene.variants.clone(),
        sources,
    };

    let mut model = model;
    if model == "auto" {
        model = router(&resolved).map_err(|m| fail(".model", m))?;
        resolved.model = model.clone();
    }

    let entry = catalog
        .check_job(&JobRequirements {
            model: model.clone(),
            width,
            height,
            ..Default::default()
        })
        .map_err(|e| {
            let hint = match &e {
                CatalogError::SizeNotSupported { .. } => {
                    "; size was not changed. Choose a size the model supports or another model"
                }
                _ => "",
            };
            fail(".model", format!("{e}{hint}"))
        })?;
    if let Some(allowed) = &entry.capabilities.aspect_ratios {
        if !allowed.iter().any(|a| a == &aspect_ratio || a == "custom") {
            return Err(fail(
                ".aspect_ratio",
                format!(
                    "Model {} does not support aspect ratio {aspect_ratio} (supported: {}); size was not changed",
                    entry.id,
                    allowed.join(", ")
                ),
            ));
        }
    }

    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::testutil::fixture;

    const CATALOG: &str = include_str!("../../fixtures/models/catalog.fixture.json");

    fn load(name: &str) -> Project {
        Project::load(&fixture(name)).unwrap()
    }

    fn catalog() -> Catalog {
        Catalog::parse(CATALOG).unwrap()
    }

    #[test]
    fn priority_is_scene_then_profile_then_default_and_output_is_deterministic() {
        let p = load("valid");
        let a = resolve_project(&p, &catalog()).unwrap();
        let b = resolve_project(&p, &catalog()).unwrap();
        assert_eq!(a.to_json(), b.to_json());

        let s1 = &a.scenes[0];
        assert_eq!(s1.id, "forest-edge");
        assert_eq!(
            (s1.model.as_str(), s1.sources["model"]),
            ("fixture/with-references", Layer::Profile)
        );
        assert_eq!((s1.width, s1.height), (1024, 576));
        assert_eq!(s1.sources["width"], Layer::Profile);
        assert_eq!(s1.steps, Some(20));
        assert_eq!(s1.sources["steps"], Layer::Default);
        assert_eq!(s1.aspect_ratio, "16:9");

        let s2 = &a.scenes[1];
        assert_eq!((s2.width, s2.height), (768, 768));
        assert_eq!(s2.sources["width"], Layer::Scene);
        assert_eq!(s2.sources["steps"], Layer::Scene);
        assert_eq!(s2.steps, Some(30));
        assert_ne!(s1.seed, s2.seed, "per-scene seeds differ");
        assert_eq!(a.scenes[2].seed, 1234, "fixed seed");

        let json: serde_json::Value = serde_json::from_str(&a.to_json()).unwrap();
        assert_eq!(json["scenes"][0]["id"], "forest-edge");
    }

    #[test]
    fn incompatible_size_is_rejected_with_hint_and_not_changed() {
        let mut p = load("valid");
        p.manifest.scenes[0].overrides.width = Some(4000);
        p.manifest.scenes[0].aspect_ratio = None;
        let e = resolve_scene(&p, 0, &catalog()).unwrap_err();
        assert!(e.message.contains("does not support this size"), "{e}");
        assert!(e.message.contains("size was not changed"), "{e}");
        assert_eq!(e.path, "scenes[0].model");
        assert!(e.line.is_some());
    }

    #[test]
    fn aspect_ratio_mismatch_and_unsupported_ratio_are_rejected() {
        let mut p = load("valid");
        p.manifest.scenes[0].aspect_ratio = Some("1:1".into());
        let e = resolve_scene(&p, 0, &catalog()).unwrap_err();
        assert!(e.message.contains("not the requested 1:1"), "{e}");

        // 16:9 is not offered by fixture/text-only.
        let mut p = load("valid");
        p.manifest.scenes[0].overrides.model = Some("fixture/text-only".into());
        p.manifest.scenes[0].overrides.width = Some(1024);
        p.manifest.scenes[0].overrides.height = Some(576);
        let e = resolve_scene(&p, 0, &catalog()).unwrap_err();
        assert!(e.message.contains("aspect ratio 16:9"), "{e}");
    }

    #[test]
    fn unknown_model_is_rejected() {
        let mut p = load("valid");
        p.manifest.scenes[0].overrides.model = Some("nope/none".into());
        let e = resolve_scene(&p, 0, &catalog()).unwrap_err();
        assert!(e.message.contains("Unknown model"), "{e}");
    }
}
