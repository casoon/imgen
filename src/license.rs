//! License and provenance (LIC-001): rights of models and assets, the commercial-use check and
//! the provenance record of a scene (the export itself comes with EXT-001).

use serde::{Deserialize, Serialize};

use crate::models::catalog::ModelEntry;
use crate::project::manifest::{AssetKind, Manifest};
use crate::project::resolve::ResolvedScene;

/// Commercial use as stated by the rights holder. Absent means unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommercialUse {
    Allowed,
    /// Allowed under conditions; see the restrictions text.
    Restricted,
    Forbidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RightsStatus {
    Cleared,
    Unknown,
    Restricted,
    Forbidden,
}

impl RightsStatus {
    fn of(c: Option<CommercialUse>) -> Self {
        match c {
            Some(CommercialUse::Allowed) => RightsStatus::Cleared,
            Some(CommercialUse::Restricted) => RightsStatus::Restricted,
            Some(CommercialUse::Forbidden) => RightsStatus::Forbidden,
            None => RightsStatus::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finding {
    /// `model <id>` or `asset <id>`.
    pub subject: String,
    pub license: Option<String>,
    pub status: RightsStatus,
    pub detail: String,
    /// The scene is commercial and this finding stops it.
    pub blocked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LicenseReport {
    pub scene: String,
    pub commercial: bool,
    pub findings: Vec<Finding>,
}

impl LicenseReport {
    pub fn blocked(&self) -> impl Iterator<Item = &Finding> {
        self.findings.iter().filter(|f| f.blocked)
    }

    /// Findings whose rights are not cleared; shown even when nothing is blocked.
    pub fn uncleared(&self) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(|f| f.status != RightsStatus::Cleared)
    }
}

fn unknown_spdx(s: &str) -> bool {
    let s = s.trim();
    s.is_empty()
        || s.eq_ignore_ascii_case("unknown")
        || s.eq_ignore_ascii_case("noassertion")
        || s.eq_ignore_ascii_case("LicenseRef-unknown")
}

fn finding(
    subject: String,
    license: Option<String>,
    commercial_use: Option<CommercialUse>,
    restrictions: Option<&str>,
    commercial: bool,
    allow_unclear: bool,
) -> Finding {
    let license = license.filter(|l| !unknown_spdx(l));
    let status = RightsStatus::of(commercial_use);
    let mut detail = match status {
        RightsStatus::Cleared => "commercial use allowed".to_string(),
        RightsStatus::Unknown => "commercial use not stated (unknown)".to_string(),
        RightsStatus::Restricted => "commercial use restricted".to_string(),
        RightsStatus::Forbidden => "commercial use forbidden".to_string(),
    };
    if license.is_none() {
        detail.push_str("; license unknown");
    }
    if let Some(r) = restrictions {
        detail.push_str(&format!("; restrictions: {r}"));
    }
    let blocked = commercial
        && match status {
            RightsStatus::Cleared => false,
            RightsStatus::Forbidden => true,
            RightsStatus::Unknown | RightsStatus::Restricted => !allow_unclear,
        };
    Finding {
        subject,
        license,
        status,
        detail,
        blocked,
    }
}

/// Checks the model and every asset of a resolved scene. Findings are reported for every scene;
/// they only block when the scene is commercial. Unclear rights block unless the project sets
/// `allow_unclear_rights`; forbidden commercial use always blocks.
pub fn check_scene(
    manifest: &Manifest,
    scene: &ResolvedScene,
    model: &ModelEntry,
) -> LicenseReport {
    let allow = manifest.project.allow_unclear_rights;
    let mut findings = vec![finding(
        format!("model {}", model.id),
        Some(model.license.spdx.clone()),
        model.license.commercial_use,
        model.license.restrictions.as_deref(),
        scene.commercial,
        allow,
    )];
    for id in &scene.assets {
        let Some(a) = manifest.assets.iter().find(|a| &a.id.value == id) else {
            continue;
        };
        let r = a.rights.as_ref();
        findings.push(finding(
            format!("asset {id}"),
            r.and_then(|r| r.license.clone()),
            r.and_then(|r| r.commercial_use),
            r.and_then(|r| r.restrictions.as_deref()),
            scene.commercial,
            allow,
        ));
    }
    LicenseReport {
        scene: scene.id.clone(),
        commercial: scene.commercial,
        findings,
    }
}

// ---------------------------------------------------------------------------
// Provenance
// ---------------------------------------------------------------------------

pub const PROVENANCE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelProvenance {
    pub id: String,
    pub revision: String,
    pub backend: String,
    pub quantization: Option<String>,
    pub license: Option<String>,
    pub license_url: Option<String>,
    pub commercial_use: Option<CommercialUse>,
    pub restrictions: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AssetProvenance {
    pub id: String,
    pub kind: AssetKind,
    pub variant: Option<String>,
    pub source: Option<String>,
    pub author: Option<String>,
    pub revision: Option<String>,
    pub created: Option<String>,
    pub license: Option<String>,
    pub commercial_use: Option<CommercialUse>,
    pub restrictions: Option<String>,
    /// Project-relative reference paths.
    pub references: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProvenanceRecord {
    pub schema_version: u32,
    pub project: String,
    pub scene: String,
    pub model: ModelProvenance,
    pub assets: Vec<AssetProvenance>,
}

/// Replace absolute local paths (`/home/x`, `~/x`, `C:\x`, `file://`) in free text.
pub fn scrub_local_paths(text: &str) -> String {
    const PLACEHOLDER: &str = "[local path removed]";
    let private = |w: &str| {
        let w = w.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | ',' | ';'));
        let drive = w.len() > 2
            && w.as_bytes()[0].is_ascii_alphabetic()
            && w.as_bytes()[1] == b':'
            && matches!(w.as_bytes()[2], b'\\' | b'/');
        (w.starts_with('/') && !w.starts_with("//"))
            || w.starts_with("~/")
            || w.starts_with("file:")
            || w.starts_with("\\\\")
            || drive
    };
    text.split(' ')
        .map(|w| if private(w) { PLACEHOLDER } else { w })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The provenance of one scene: model and assets with source, license and revision. Paths are
/// project-relative and free text is scrubbed of absolute local paths.
pub fn provenance(
    manifest: &Manifest,
    scene: &ResolvedScene,
    model: &ModelEntry,
) -> ProvenanceRecord {
    let clean = |s: &Option<String>| s.as_deref().map(scrub_local_paths);
    let assets = scene
        .assets
        .iter()
        .filter_map(|id| manifest.assets.iter().find(|a| &a.id.value == id))
        .map(|a| {
            let variant = scene
                .asset_variants
                .get(&a.id.value)
                .and_then(|v| a.variants.iter().find(|x| &x.id.value == v));
            let p = a.provenance.as_ref();
            let r = a.rights.as_ref();
            AssetProvenance {
                id: a.id.value.clone(),
                kind: a.kind,
                variant: variant.map(|v| v.id.value.clone()),
                source: p.and_then(|p| clean(&p.source)),
                author: p.and_then(|p| clean(&p.author)),
                revision: p.and_then(|p| clean(&p.revision)),
                created: p.and_then(|p| clean(&p.created)),
                license: r.and_then(|r| clean(&r.license)),
                commercial_use: r.and_then(|r| r.commercial_use),
                restrictions: r.and_then(|r| clean(&r.restrictions)),
                references: a
                    .references
                    .iter()
                    .chain(variant.into_iter().flat_map(|v| v.references.iter()))
                    .map(|r| r.path.value.clone())
                    .collect(),
            }
        })
        .collect();
    ProvenanceRecord {
        schema_version: PROVENANCE_SCHEMA_VERSION,
        project: manifest.project.id.value.clone(),
        scene: scene.id.clone(),
        model: ModelProvenance {
            id: model.id.clone(),
            revision: model.revision.clone(),
            backend: model.backend.clone(),
            quantization: model.quantization.clone(),
            license: Some(model.license.spdx.clone()).filter(|l| !unknown_spdx(l)),
            license_url: model.license.url.clone(),
            commercial_use: model.license.commercial_use,
            restrictions: model.license.restrictions.clone(),
            source: scrub_local_paths(&model.source.url),
        },
        assets,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::catalog::Catalog;
    use crate::project::resolve::resolve_scene;
    use crate::project::testutil::fixture;
    use crate::project::Project;

    const CATALOG: &str = include_str!("../fixtures/models/catalog.fixture.json");

    fn scene_report(scene: &str, commercial: bool, mutate: impl Fn(&mut Project)) -> LicenseReport {
        let mut p = Project::load(&fixture("valid")).unwrap();
        let c = Catalog::parse(CATALOG).unwrap();
        mutate(&mut p);
        let i = p
            .manifest
            .scenes
            .iter()
            .position(|s| s.id.value == scene)
            .unwrap();
        p.manifest.scenes[i].overrides.commercial = Some(commercial);
        let s = resolve_scene(&p, i, &c).unwrap();
        let model = c.get(&s.model).unwrap();
        check_scene(&p.manifest, &s, model)
    }

    #[test]
    fn unknown_status_is_visible_but_does_not_block_non_commercial_scenes() {
        let r = scene_report("meeting", false, |_| {});
        assert!(!r.commercial);
        assert_eq!(r.blocked().count(), 0);
        let model = &r.findings[0];
        assert_eq!(model.subject, "model fixture/many-references");
        assert_eq!(model.status, RightsStatus::Unknown);
        assert!(r.uncleared().count() >= 1);
    }

    #[test]
    fn commercial_scene_blocks_unclear_models_by_default() {
        let r = scene_report("meeting", true, |_| {});
        let blocked: Vec<&str> = r.blocked().map(|f| f.subject.as_str()).collect();
        assert!(
            blocked.contains(&"model fixture/many-references"),
            "{blocked:?}"
        );
        assert!(
            blocked.contains(&"asset ink"),
            "ink has no rights: {blocked:?}"
        );
        assert!(
            !blocked.contains(&"asset elin"),
            "elin is cleared: {blocked:?}"
        );
    }

    #[test]
    fn allow_unclear_rights_lets_unknown_pass_but_never_forbidden() {
        let r = scene_report("meeting", true, |p| {
            p.manifest.project.allow_unclear_rights = true
        });
        assert_eq!(r.blocked().count(), 0);
        assert!(r.uncleared().count() > 0, "still visible");
        let r = scene_report("meeting", true, |p| {
            p.manifest.project.allow_unclear_rights = true;
            p.manifest.assets[0].rights.as_mut().unwrap().commercial_use =
                Some(CommercialUse::Forbidden);
        });
        assert_eq!(r.blocked().count(), 1);
    }

    #[test]
    fn provenance_has_no_private_absolute_paths() {
        let mut p = Project::load(&fixture("valid")).unwrap();
        let c = Catalog::parse(CATALOG).unwrap();
        p.manifest.assets[0].provenance.as_mut().unwrap().source =
            Some("scanned from /Users/someone/Pictures/x.png and ~/y.png".into());
        let i = p
            .manifest
            .scenes
            .iter()
            .position(|s| s.id.value == "meeting")
            .unwrap();
        let s = resolve_scene(&p, i, &c).unwrap();
        let rec = provenance(&p.manifest, &s, c.get(&s.model).unwrap());
        let json = serde_json::to_string(&rec).unwrap();
        assert!(!json.contains("/Users/"), "{json}");
        assert!(!json.contains("~/"), "{json}");
        assert!(json.contains("[local path removed]"));
        assert!(json.contains("refs/elin-front.png"), "relative paths stay");
        assert_eq!(rec.model.revision, "fixture-rev-1");
        assert_eq!(rec.assets.len(), 4);
    }

    #[test]
    fn scrub_keeps_urls_and_relative_paths() {
        assert_eq!(
            scrub_local_paths("https://example.org/a refs/a.png C:\\Users\\x file:///etc/x"),
            "https://example.org/a refs/a.png [local path removed] [local path removed]"
        );
    }
}
