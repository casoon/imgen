//! Capability-based routing (RTE-001): picks the model of a scene whose model is `auto`.
//!
//! Filter first, then sort:
//!
//! 1. A catalog model qualifies only if it belongs to the chosen backend, passes the project's
//!    locality rule, can take the scene's required references (a text-to-image-only model never
//!    can), supports the size and aspect ratio, has a license that fits the scene and, for a
//!    local backend, is installed and fits the memory budget.
//! 2. The qualifying models are ordered by the project's `routing.prefer` criteria, using
//!    measured values (see [`crate::estimate`]); a model without the value comes after those with
//!    it. What remains equal keeps catalog order.
//!
//! The decision lists why the model was chosen and why every other one was not. Without a
//! qualifying model the scene is blocked; nothing is chosen by guess.

use serde::Serialize;

use crate::backend::Locality;
use crate::build::BackendInfo;
use crate::estimate::Estimator;
use crate::license::check_scene;
use crate::local::resources::{
    admit, estimate_bytes, AdjustPolicy, EstimateParams, MemoryBudget, GIB,
};
use crate::models::catalog::{Catalog, JobRequirements, ModelEntry};
use crate::models::store::ModelStore;
use crate::project::manifest::{LocalityRule, Manifest, Prefer};
use crate::project::resolve::ResolvedScene;

/// The model value that asks for routing.
pub const AUTO: &str = "auto";

/// What a local backend can offer; mirrors the backend's configuration so the plan and the run
/// agree.
#[derive(Debug, Clone)]
pub struct LocalLimits {
    pub budget: MemoryBudget,
    pub estimate: EstimateParams,
    pub adjust: AdjustPolicy,
    /// When given, a model must be installed there.
    pub store: Option<ModelStore>,
}

pub struct RouteContext<'a> {
    /// `None` while validating a project: the backend is not chosen yet, so only capabilities,
    /// size and license filter.
    pub backend: Option<&'a BackendInfo>,
    pub local: Option<&'a LocalLimits>,
    pub estimator: &'a Estimator,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RouteCandidate {
    pub model: String,
    pub revision: String,
    pub quantization: Option<String>,
    /// Measured run time of one image; `None` when unknown.
    pub seconds: Option<f64>,
    /// Price of one image; `None` when unknown. Local is `0`.
    pub cost_usd: Option<f64>,
    /// Measured or estimated memory; `None` when unknown.
    pub memory_bytes: Option<u64>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rejection {
    pub model: String,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RouteDecision {
    pub chosen: Option<String>,
    pub prefer: Vec<Prefer>,
    /// Why the chosen model was chosen.
    pub reasons: Vec<String>,
    /// Qualifying models, best first.
    pub ranked: Vec<RouteCandidate>,
    pub rejected: Vec<Rejection>,
}

impl RouteDecision {
    /// Lines for a blocked scene: why no model qualifies.
    pub fn blocked_reasons(&self, scene: &str) -> Vec<String> {
        let mut out = vec![format!(
            "no model qualifies for scene {scene} (model: auto)"
        )];
        for r in &self.rejected {
            out.push(format!("{}: {}", r.model, r.reasons.join("; ")));
        }
        if self.rejected.is_empty() {
            out.push("the model catalog is empty".into());
        }
        out
    }
}

fn hardware_key(ctx: &RouteContext) -> Option<String> {
    ctx.backend.map(|b| match b.locality {
        Locality::Local => ctx.estimator.hardware.clone(),
        Locality::Cloud => b.name.clone(),
    })
}

fn gib(b: u64) -> String {
    format!("{:.1} GiB", b as f64 / GIB as f64)
}

/// Why `entry` cannot run `scene`, empty when it can; plus notes for a model that can.
fn check(
    ctx: &RouteContext,
    manifest: &Manifest,
    catalog: &Catalog,
    scene: &ResolvedScene,
    references: usize,
    entry: &ModelEntry,
) -> (Vec<String>, Vec<String>) {
    let mut why = Vec::new();
    let mut notes = Vec::new();
    if let Some(info) = ctx.backend {
        if entry.backend != info.name {
            why.push(format!(
                "belongs to backend {}, not {}",
                entry.backend, info.name
            ));
        }
        if manifest.routing.locality == LocalityRule::LocalOnly && info.locality == Locality::Cloud
        {
            why.push(format!(
                "routing.locality is local_only, but backend {} sends data to an external service",
                info.name
            ));
        }
    }

    if references > 0 && entry.capabilities.max_references == 0 {
        why.push(format!(
            "text-to-image only, but the scene requires {references} reference image(s)"
        ));
    } else if let Err(e) = catalog.check_job(&JobRequirements {
        model: entry.id.clone(),
        width: scene.width,
        height: scene.height,
        references,
        features: Vec::new(),
    }) {
        why.push(e.to_string());
    }
    if let Some(allowed) = &entry.capabilities.aspect_ratios {
        if !allowed
            .iter()
            .any(|a| a == &scene.aspect_ratio || a == "custom")
        {
            why.push(format!(
                "does not support aspect ratio {} (supported: {})",
                scene.aspect_ratio,
                allowed.join(", ")
            ));
        }
    }
    for f in check_scene(manifest, scene, entry).blocked() {
        why.push(format!("{}: {}", f.subject, f.detail));
    }

    let local = ctx
        .backend
        .is_some_and(|b| b.locality == Locality::Local)
        .then_some(ctx.local)
        .flatten();
    if let Some(l) = local {
        if l.store
            .as_ref()
            .is_some_and(|s| s.installed_dir(entry).is_none())
        {
            why.push(format!(
                "not installed; run `imgen models pull {}`",
                entry.id
            ));
        }
        match admit(
            entry,
            scene.width,
            scene.height,
            references,
            &l.budget,
            &l.estimate,
            l.adjust,
        ) {
            Ok(a) if a.adjusted => notes.push(format!(
                "does not fit the memory budget at {}x{}; runs at {}x{} with the agreed downscale",
                scene.width, scene.height, a.width, a.height
            )),
            Ok(_) => {}
            Err(e) => why.push(e.to_string()),
        }
    }
    (why, notes)
}

fn key(c: &RouteCandidate, p: Prefer) -> Option<f64> {
    match p {
        Prefer::Fastest => c.seconds,
        Prefer::Cheapest => c.cost_usd,
        Prefer::Lightest => c.memory_bytes.map(|b| b as f64),
    }
}

/// Known values come before unknown ones; smaller first.
fn cmp_known(a: Option<f64>, b: Option<f64>) -> std::cmp::Ordering {
    match (a, b) {
        (Some(x), Some(y)) => x.total_cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

/// Choose a model for `scene` (whose `model` is `auto`) needing `references` reference images.
pub fn route(
    ctx: &RouteContext,
    manifest: &Manifest,
    catalog: &Catalog,
    scene: &ResolvedScene,
    references: usize,
) -> RouteDecision {
    let prefer = manifest.routing.prefer.clone();
    let hw = hardware_key(ctx);
    let local_info = ctx.backend.is_some_and(|b| b.locality == Locality::Local);
    let mut ranked = Vec::new();
    let mut rejected = Vec::new();

    for entry in &catalog.models {
        let (why, notes) = check(ctx, manifest, catalog, scene, references, entry);
        if !why.is_empty() {
            rejected.push(Rejection {
                model: entry.id.clone(),
                reasons: why,
            });
            continue;
        }
        let q = entry.quantization.as_deref();
        let seconds = hw.as_deref().and_then(|h| {
            ctx.estimator
                .seconds_per_job(h, &entry.id, q, scene.width, scene.height)
        });
        let cost_usd = match ctx.backend.map(|b| b.locality) {
            Some(Locality::Local) => Some(0.0),
            Some(Locality::Cloud) => ctx.estimator.cost_per_job(&entry.id),
            None => None,
        };
        let memory_bytes = if local_info {
            hw.as_deref()
                .and_then(|h| {
                    ctx.estimator
                        .benchmarks
                        .peak_bytes(h, &entry.id, q, scene.width, scene.height)
                })
                .or_else(|| {
                    ctx.local.map(|l| {
                        estimate_bytes(entry, scene.width, scene.height, references, &l.estimate)
                    })
                })
        } else {
            None
        };
        ranked.push(RouteCandidate {
            model: entry.id.clone(),
            revision: entry.revision.clone(),
            quantization: entry.quantization.clone(),
            seconds,
            cost_usd,
            memory_bytes,
            notes,
        });
    }

    // Stable sort: whatever the criteria leave equal stays in catalog order.
    ranked.sort_by(|a, b| {
        prefer
            .iter()
            .map(|p| cmp_known(key(a, *p), key(b, *p)))
            .find(|o| o.is_ne())
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut reasons = Vec::new();
    let chosen = ranked.first().map(|c| c.model.clone());
    if let Some(top) = ranked.first() {
        reasons.push(format!(
            "{} of {} catalog model(s) qualify (capabilities, size, license, backend, memory)",
            ranked.len(),
            catalog.models.len()
        ));
        if prefer.is_empty() {
            reasons.push("no routing.prefer set: first qualifying model in catalog order".into());
        }
        for p in &prefer {
            let line = match (p, key(top, *p)) {
                (Prefer::Fastest, Some(s)) => format!("fastest: measured {s:.0} s per image"),
                (Prefer::Fastest, None) => {
                    "fastest: no measurement for it (unknown, ranked after measured models)".into()
                }
                (Prefer::Cheapest, Some(c)) if c == 0.0 && local_info => {
                    "cheapest: local, no cost".into()
                }
                (Prefer::Cheapest, Some(c)) => format!("cheapest: ${c:.2} per image"),
                (Prefer::Cheapest, None) => "cheapest: price unknown".into(),
                (Prefer::Lightest, Some(b)) => format!("lightest: about {}", gib(b as u64)),
                (Prefer::Lightest, None) => "lightest: memory unknown".into(),
            };
            reasons.push(line);
        }
        reasons.extend(top.notes.iter().cloned());
    }

    RouteDecision {
        chosen,
        prefer,
        reasons,
        ranked,
        rejected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::mock::MockBackend;
    use crate::estimate::{Benchmarks, Measurement, PriceTable};
    use crate::models::testutil::TempDir;
    use crate::project::resolve::resolve_scene_with;
    use crate::project::Project;

    const CATALOG: &str = include_str!("../fixtures/models/catalog.fixture.json");

    fn project(routing: &str, scene_extra: &str) -> (TempDir, Project) {
        let dir = crate::models::testutil::TempDir::new();
        std::fs::create_dir(dir.path().join("refs")).unwrap();
        std::fs::write(
            dir.path().join("refs/elin.png"),
            crate::build::quality::testutil::png(1, 1, 1),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("imgen.yaml"),
            format!(
                r#"schema_version: 1
project: {{ id: t, default_profile: p }}
{routing}
profiles:
  - {{ id: p, model: auto, width: 1024, height: 1024 }}
assets:
  - {{ id: elin, kind: figure, description: Elin, references: [{{ path: refs/elin.png }}] }}
  - {{ id: sky, kind: style, description: Sky }}
scenes:
  - {{ id: with-ref, prompt: Elin, assets: [elin]{scene_extra} }}
  - {{ id: no-ref, prompt: A sky, assets: [sky]{scene_extra} }}
"#
            ),
        )
        .unwrap();
        let p = Project::load(dir.path()).unwrap();
        (dir, p)
    }

    fn decide(p: &Project, i: usize, est: &Estimator, backend: &BackendInfo) -> RouteDecision {
        let catalog = Catalog::parse(CATALOG).unwrap();
        let mut out = None;
        let ctx = RouteContext {
            backend: Some(backend),
            local: None,
            estimator: est,
        };
        let refs = if i == 0 { 1 } else { 0 };
        let r = resolve_scene_with(p, i, &catalog, &mut |s| {
            let d = route(&ctx, &p.manifest, &catalog, s, refs);
            let chosen = d.chosen.clone().ok_or_else(|| "none".to_string());
            out = Some(d);
            chosen
        });
        let d = out.expect("routing ran");
        assert_eq!(r.is_ok(), d.chosen.is_some());
        d
    }

    fn mock() -> BackendInfo {
        BackendInfo::of(&MockBackend::instant())
    }

    #[test]
    fn required_references_never_pick_a_text_to_image_model() {
        let (_dir, p) = project("", "");
        let d = decide(&p, 0, &Estimator::default(), &mock());
        // text-only comes first in the catalog and would be the default pick without references.
        assert_eq!(d.chosen.as_deref(), Some("fixture/with-references"));
        let rej = d
            .rejected
            .iter()
            .find(|r| r.model == "fixture/text-only")
            .unwrap();
        assert!(
            rej.reasons[0].contains("text-to-image only"),
            "{:?}",
            rej.reasons
        );
        assert!(d.ranked.iter().all(|c| c.model != "fixture/text-only"));

        let d = decide(&p, 1, &Estimator::default(), &mock());
        assert_eq!(d.chosen.as_deref(), Some("fixture/text-only"));
        assert!(d.reasons.iter().any(|r| r.contains("catalog order")));
    }

    #[test]
    fn measured_values_order_the_candidates_and_unknown_comes_last() {
        let (_dir, p) = project("routing: { prefer: [fastest] }", "");
        let measured = |model: &str, s: f64| Measurement {
            hardware: "mock".into(),
            model: model.into(),
            quantization: None,
            width: 1024,
            height: 1024,
            seconds: s,
            load_seconds: None,
            peak_bytes: None,
        };
        let mut b = Benchmarks::default();
        b.record(measured("fixture/many-references", 5.0)).unwrap();
        let est = Estimator {
            hardware: "mock".into(),
            benchmarks: b,
            ..Estimator::default()
        };
        // A local backend looks measurements up under the estimator's hardware label.
        let d = decide(&p, 0, &est, &mock());
        assert_eq!(d.chosen.as_deref(), Some("fixture/many-references"));
        assert_eq!(d.ranked[0].seconds, Some(5.0));
        assert_eq!(d.ranked[1].seconds, None, "unmeasured stays unknown");
        assert!(d.reasons.iter().any(|r| r.contains("measured 5 s")));

        // Without measurements the order is the catalog's and the reason says so.
        let d = decide(&p, 0, &Estimator::default(), &mock());
        assert_eq!(d.chosen.as_deref(), Some("fixture/with-references"));
        assert!(d.reasons.iter().any(|r| r.contains("no measurement")));
    }

    #[test]
    fn cheapest_uses_known_prices_and_unknown_prices_rank_last() {
        let (_dir, p) = project("routing: { prefer: [cheapest] }", "");
        let prices = PriceTable::parse(
            r#"{"price_version":1,"revision":"r","example":true,
                "prices":[{"model":"fixture/with-references","usd_per_image":0.09},
                          {"model":"fixture/many-references","usd_per_image":0.02}]}"#,
        )
        .unwrap();
        let est = Estimator {
            prices: Some(prices),
            ..Estimator::default()
        };
        let mut cloud = mock();
        cloud.locality = Locality::Cloud;
        let d = decide(&p, 0, &est, &cloud);
        assert_eq!(d.chosen.as_deref(), Some("fixture/many-references"));
        assert_eq!(d.ranked[0].cost_usd, Some(0.02));
        // Local is free, whatever the price list says.
        let d = decide(&p, 0, &est, &mock());
        assert_eq!(d.ranked[0].cost_usd, Some(0.0));
    }

    #[test]
    fn local_only_rule_and_missing_candidates_block_with_reasons() {
        let (_dir, p) = project("routing: { locality: local_only }", "");
        let mut cloud = mock();
        cloud.locality = Locality::Cloud;
        let d = decide(&p, 1, &Estimator::default(), &cloud);
        assert_eq!(d.chosen, None);
        let lines = d.blocked_reasons("no-ref");
        assert!(lines[0].contains("no model qualifies"));
        assert!(lines.iter().any(|l| l.contains("local_only")), "{lines:?}");
        // Every model has a reason.
        assert_eq!(d.rejected.len(), 3);

        // A size no model takes: blocked, nothing changed.
        let (_dir, p) = project("", ", overrides: { width: 4000, height: 4000 }");
        let d = decide(&p, 1, &Estimator::default(), &mock());
        assert_eq!(d.chosen, None);
        assert!(d.rejected.iter().all(|r| !r.reasons.is_empty()));
    }

    #[test]
    fn commercial_scenes_skip_models_with_unclear_licenses() {
        // The fixture models state no commercial use, so a commercial scene finds none.
        let (_dir, p) = project("", ", overrides: { commercial: true }");
        let d = decide(&p, 1, &Estimator::default(), &mock());
        assert_eq!(d.chosen, None);
        assert!(d
            .rejected
            .iter()
            .any(|r| r.reasons.iter().any(|x| x.contains("commercial use"))));
    }
}
