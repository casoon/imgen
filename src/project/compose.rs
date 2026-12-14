//! Reference composer (PRJ-004): orders the reference images of a scene by role and priority,
//! checks type and model limits and translates them into the provider-neutral request.

use std::fmt;
use std::io::Read;
use std::path::Path;

use serde::Serialize;

use super::manifest::{AssetKind, ReferenceSpec};
use super::resolve::ResolvedScene;
use super::Project;
use crate::backend::{GenerationRequest, OutputFormat};
use crate::fsguard::{self, MAX_REFERENCE_BYTES};

const DEFAULT_PRIORITY: i32 = 100;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ComposedReference {
    /// Position in the list handed to the provider (0-based).
    pub index: usize,
    pub asset_id: String,
    pub variant: Option<String>,
    pub role: AssetKind,
    pub priority: i32,
    /// Project-relative path.
    pub path: String,
    pub media_type: &'static str,
}

/// A state variant the scene chose for one of its assets (PRJ-005). The base asset is not
/// changed; the state only adds references and text to this scene.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChosenState {
    pub asset_id: String,
    pub variant: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ComposedReferences {
    pub items: Vec<ComposedReference>,
    /// In the order of the scene's asset list.
    pub states: Vec<ChosenState>,
}

#[derive(Debug, PartialEq)]
pub enum ComposeError {
    /// More references than the model takes. Nothing was dropped; the caller must decide.
    TooMany {
        model: String,
        given: usize,
        max: usize,
        /// The references that would not fit, in order.
        excess: Vec<String>,
    },
    File {
        asset_id: String,
        path: String,
        reason: String,
    },
    UnsupportedType {
        asset_id: String,
        path: String,
        reason: String,
    },
}

impl fmt::Display for ComposeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ComposeError::TooMany {
                model,
                given,
                max,
                excess,
            } => write!(
                f,
                "Model {model} takes at most {max} reference images but the scene has {given}; nothing was dropped. Would not fit: {}. Remove references or assets, or use a model that takes more",
                excess.join(", ")
            ),
            ComposeError::File {
                asset_id,
                path,
                reason,
            } => write!(f, "Reference {path} of asset {asset_id}: {reason}"),
            ComposeError::UnsupportedType {
                asset_id,
                path,
                reason,
            } => write!(
                f,
                "Reference {path} of asset {asset_id} has an unsupported file type: {reason} (supported: PNG, JPEG, WebP)"
            ),
        }
    }
}

impl std::error::Error for ComposeError {}

/// Image type from the extension, confirmed by the file's first bytes.
fn media_type(root: &Path, rel: &str) -> Result<&'static str, String> {
    let ext = rel.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let (mime, ok): (&'static str, fn(&[u8]) -> bool) = match ext.as_str() {
        "png" => ("image/png", |b| b.starts_with(&[0x89, b'P', b'N', b'G'])),
        "jpg" | "jpeg" => ("image/jpeg", |b| b.starts_with(&[0xFF, 0xD8, 0xFF])),
        "webp" => ("image/webp", |b| {
            b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP"
        }),
        _ => return Err(format!("extension .{ext}")),
    };
    let path = fsguard::resolve_file(root, rel, MAX_REFERENCE_BYTES).map_err(|e| e.to_string())?;
    let mut head = [0u8; 12];
    let n = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .map_err(|e| e.kind().to_string())?;
    if ok(&head[..n]) {
        Ok(mime)
    } else {
        Err(format!("content is not {mime}"))
    }
}

/// Order: role (figure, object, place, style), then priority (lower first, default 100), then
/// the order of the scene's asset list, then declaration order (asset references before the
/// references of the chosen variant). The same input always gives the same list.
pub fn compose(
    project: &Project,
    scene: &ResolvedScene,
    max_references: usize,
    model: &str,
) -> Result<ComposedReferences, ComposeError> {
    struct Cand<'a> {
        role: AssetKind,
        priority: i32,
        asset_pos: usize,
        decl: usize,
        asset_id: &'a str,
        variant: Option<&'a str>,
        spec: &'a ReferenceSpec,
    }
    let mut cands: Vec<Cand> = Vec::new();
    for (asset_pos, id) in scene.assets.iter().enumerate() {
        let Some(asset) = project.asset(id) else {
            continue;
        };
        let chosen = scene.asset_variants.get(id);
        let variant = chosen.and_then(|v| asset.variants.iter().find(|x| &x.id.value == v));
        let all = asset
            .references
            .iter()
            .map(|r| (None, r))
            .chain(variant.into_iter().flat_map(|v| {
                v.references
                    .iter()
                    .map(move |r| (Some(v.id.value.as_str()), r))
            }));
        for (decl, (variant, spec)) in all.enumerate() {
            cands.push(Cand {
                role: spec.role.unwrap_or(asset.kind),
                priority: spec.priority.unwrap_or(DEFAULT_PRIORITY),
                asset_pos,
                decl,
                asset_id: id,
                variant,
                spec,
            });
        }
    }
    cands.sort_by_key(|c| (c.role, c.priority, c.asset_pos, c.decl));

    let states: Vec<ChosenState> = scene
        .assets
        .iter()
        .filter_map(|id| {
            let asset = project.asset(id)?;
            let v = asset
                .variants
                .iter()
                .find(|x| Some(&x.id.value) == scene.asset_variants.get(id))?;
            Some(ChosenState {
                asset_id: id.clone(),
                variant: v.id.value.clone(),
                description: v.description.clone(),
            })
        })
        .collect();

    let mut items = Vec::with_capacity(cands.len());
    for (index, c) in cands.iter().enumerate() {
        let path = &c.spec.path.value;
        let media_type = media_type(&project.root, path).map_err(|reason| {
            if reason.starts_with("extension") || reason.starts_with("content") {
                ComposeError::UnsupportedType {
                    asset_id: c.asset_id.to_string(),
                    path: path.clone(),
                    reason,
                }
            } else {
                ComposeError::File {
                    asset_id: c.asset_id.to_string(),
                    path: path.clone(),
                    reason,
                }
            }
        })?;
        items.push(ComposedReference {
            index,
            asset_id: c.asset_id.to_string(),
            variant: c.variant.map(str::to_string),
            role: c.role,
            priority: c.priority,
            path: path.clone(),
            media_type,
        });
    }

    if items.len() > max_references {
        return Err(ComposeError::TooMany {
            model: model.to_string(),
            given: items.len(),
            max: max_references,
            excess: items[max_references..]
                .iter()
                .map(|i| format!("{} ({})", i.path, i.asset_id))
                .collect(),
        });
    }
    Ok(ComposedReferences { items, states })
}

impl ComposedReferences {
    /// Provider-neutral request: references become the file paths, in composed order.
    pub fn to_request(
        &self,
        scene: &ResolvedScene,
        root: &Path,
        output_format: OutputFormat,
    ) -> GenerationRequest {
        let mut prompt = match &scene.composition {
            Some(c) => format!("{}\n{}", scene.prompt, c),
            None => scene.prompt.clone(),
        };
        for s in &self.states {
            if let Some(d) = &s.description {
                prompt.push_str(&format!("\n{} ({}): {d}", s.asset_id, s.variant));
            }
        }
        GenerationRequest {
            prompt,
            model: scene.model.clone(),
            width: scene.width,
            height: scene.height,
            output_format,
            references: self.items.iter().map(|i| root.join(&i.path)).collect(),
            seed: Some(scene.seed),
            steps: scene.steps,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::catalog::Catalog;
    use crate::project::resolve::resolve_scene;
    use crate::project::testutil::fixture;

    const CATALOG: &str = include_str!("../../fixtures/models/catalog.fixture.json");

    fn setup() -> (Project, ResolvedScene) {
        let p = Project::load(&fixture("valid")).unwrap();
        let c = Catalog::parse(CATALOG).unwrap();
        // Scene "meeting": figures elin and bjorn, place hall, style ink.
        let i = p
            .manifest
            .scenes
            .iter()
            .position(|s| s.id.value == "meeting")
            .unwrap();
        let s = resolve_scene(&p, i, &c).unwrap();
        (p, s)
    }

    #[test]
    fn two_figures_and_a_style_come_in_role_priority_order() {
        let (p, s) = setup();
        // Scene lists: ink (style), bjorn, elin, hall; bjorn has the lower priority number.
        assert_eq!(s.assets, ["ink", "bjorn", "elin", "hall"]);
        let r = compose(&p, &s, 3 + 2, "fixture/with-references").unwrap();
        let order: Vec<(&str, AssetKind)> = r
            .items
            .iter()
            .map(|i| (i.asset_id.as_str(), i.role))
            .collect();
        assert_eq!(
            order,
            [
                ("bjorn", AssetKind::Figure),
                ("elin", AssetKind::Figure),
                ("elin", AssetKind::Figure),
                ("hall", AssetKind::Place),
                ("ink", AssetKind::Style),
            ]
        );
        assert_eq!(r.items[1].path, "refs/elin-front.png");
        assert_eq!(r.items[2].path, "refs/elin-side.jpg");
        assert_eq!(r.items[2].media_type, "image/jpeg");
        assert!(r.items.iter().enumerate().all(|(i, x)| x.index == i));
        assert_eq!(compose(&p, &s, 5, "m").unwrap(), r, "deterministic");
    }

    #[test]
    fn limit_overflow_is_an_error_and_names_what_would_not_fit() {
        let (p, s) = setup();
        let e = compose(&p, &s, 3, "fixture/with-references").unwrap_err();
        let ComposeError::TooMany {
            given, max, excess, ..
        } = &e
        else {
            panic!("{e:?}")
        };
        assert_eq!((*given, *max), (5, 3));
        assert_eq!(excess.len(), 2);
        assert!(e.to_string().contains("nothing was dropped"));
        let e0 = compose(&p, &s, 0, "fixture/text-only").unwrap_err();
        assert!(matches!(e0, ComposeError::TooMany { max: 0, .. }));
    }

    #[test]
    fn wrong_type_missing_file_and_fake_content_are_rejected() {
        let (mut p, s) = setup();
        p.manifest.assets[0].references[0].path.value = "refs/notes.txt".into();
        let e = compose(&p, &s, 9, "m").unwrap_err();
        assert!(matches!(e, ComposeError::UnsupportedType { .. }), "{e}");

        let (mut p, s) = setup();
        p.manifest.assets[0].references[0].path.value = "refs/fake.png".into();
        let e = compose(&p, &s, 9, "m").unwrap_err();
        assert!(e.to_string().contains("content is not image/png"), "{e}");

        let (mut p, s) = setup();
        p.manifest.assets[0].references[0].path.value = "refs/missing.png".into();
        let e = compose(&p, &s, 9, "m").unwrap_err();
        assert!(matches!(e, ComposeError::File { .. }), "{e}");
    }

    #[test]
    fn request_carries_references_in_order() {
        let (p, s) = setup();
        let r = compose(&p, &s, 5, "m").unwrap();
        let req = r.to_request(&s, &p.root, OutputFormat::Png);
        assert_eq!(req.references.len(), 5);
        assert!(req.references[0].ends_with("refs/bjorn.png"));
        assert!(req.references[4].ends_with("refs/ink.png"));
        assert_eq!((req.width, req.height), (s.width, s.height));
    }
}
