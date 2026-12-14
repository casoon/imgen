//! Versioned model catalog: identity, revision, backend, quantization, capabilities,
//! size limits, license and source. Loaded from a JSON file; no GPU needed to use it.

use std::collections::HashSet;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::backend::Capabilities;
use crate::local::resources::MemoryKind;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub schema_version: u32,
    pub catalog_revision: String,
    pub models: Vec<ModelEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelEntry {
    pub id: String,
    pub revision: String,
    pub backend: String,
    #[serde(default)]
    pub quantization: Option<String>,
    /// Worker engine that loads the model. Only for backend `local-worker`; absent there means
    /// `mflux` (see [`ModelEntry::worker_engine`]).
    #[serde(default)]
    pub engine: Option<Engine>,
    /// Platforms the model runs on; absent means no restriction.
    #[serde(default)]
    pub platforms: Option<Vec<Platform>>,
    /// Runtime memory need, measured or stated by the vendor. When present, admission uses it
    /// instead of the estimate derived from the file sizes.
    #[serde(default)]
    pub memory: Option<MemoryRequirement>,
    pub capabilities: ModelCapabilities,
    pub limits: SizeLimits,
    pub license: License,
    pub source: Source,
    /// Files that make up the model. Empty for models that are not downloaded (e.g. cloud).
    #[serde(default)]
    pub files: Vec<ModelFile>,
    /// Test data. Fixture entries can never be pulled.
    #[serde(default)]
    pub fixture: bool,
}

/// Backend name of the local worker; the only backend that has an `engine`.
pub const LOCAL_WORKER_BACKEND: &str = "local-worker";

/// Engine inside the worker that loads a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Mflux,
    Diffusers,
}

impl Engine {
    pub fn as_str(self) -> &'static str {
        match self {
            Engine::Mflux => "mflux",
            Engine::Diffusers => "diffusers",
        }
    }
}

/// OS and CPU architecture of a host, as written in `platforms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Platform {
    #[serde(rename = "macos-arm64")]
    MacosArm64,
    #[serde(rename = "linux-x86_64")]
    LinuxX86_64,
    #[serde(rename = "windows-x86_64")]
    WindowsX86_64,
    #[serde(rename = "linux-arm64")]
    LinuxArm64,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::MacosArm64 => "macos-arm64",
            Platform::LinuxX86_64 => "linux-x86_64",
            Platform::WindowsX86_64 => "windows-x86_64",
            Platform::LinuxArm64 => "linux-arm64",
        }
    }

    /// Map `std::env::consts::{OS, ARCH}` values; `None` for a combination imgen has no name for.
    pub fn from_os_arch(os: &str, arch: &str) -> Option<Self> {
        match (os, arch) {
            ("macos", "aarch64") => Some(Platform::MacosArm64),
            ("linux", "x86_64") => Some(Platform::LinuxX86_64),
            ("windows", "x86_64") => Some(Platform::WindowsX86_64),
            ("linux", "aarch64") => Some(Platform::LinuxArm64),
            _ => None,
        }
    }

    /// The platform this binary runs on.
    pub fn host() -> Option<Self> {
        Self::from_os_arch(std::env::consts::OS, std::env::consts::ARCH)
    }
}

/// Where a [`MemoryRequirement`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemorySource {
    Measured,
    Vendor,
    Estimate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryRequirement {
    pub peak_bytes: u64,
    pub kind: MemoryKind,
    pub source: MemorySource,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelCapabilities {
    /// Maximum number of reference images; `0` means none.
    #[serde(default)]
    pub max_references: usize,
    #[serde(default)]
    pub aspect_ratios: Option<Vec<String>>,
    /// Further named features, e.g. "inpainting".
    #[serde(default)]
    pub features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizeLimits {
    pub min_side: u32,
    pub max_side: u32,
    #[serde(default)]
    pub max_pixels: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct License {
    pub spdx: String,
    #[serde(default)]
    pub url: Option<String>,
    /// Commercial use as stated by the license; absent means unknown (LIC-001).
    #[serde(default)]
    pub commercial_use: Option<crate::license::CommercialUse>,
    #[serde(default)]
    pub restrictions: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    /// Base URL; a file without its own `url` is fetched from `<url>/<path>`.
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelFile {
    /// Relative path inside the model directory.
    pub path: String,
    /// Lowercase hex SHA-256.
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub url: Option<String>,
}

impl ModelFile {
    pub fn download_url(&self, entry: &ModelEntry) -> String {
        match &self.url {
            Some(u) => u.clone(),
            None => format!("{}/{}", entry.source.url.trim_end_matches('/'), self.path),
        }
    }
}

/// What a job needs from a model.
#[derive(Debug, Clone, Default)]
pub struct JobRequirements {
    pub model: String,
    pub width: u32,
    pub height: u32,
    pub references: usize,
    pub features: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub enum CatalogError {
    Invalid(String),
    UnsupportedSchema { found: u32 },
    UnknownModel(String),
    MissingCapability { model: String, detail: String },
    SizeNotSupported { model: String, detail: String },
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CatalogError::Invalid(m) => write!(f, "Invalid model catalog: {m}"),
            CatalogError::UnsupportedSchema { found } => write!(
                f,
                "Unsupported model catalog schema_version {found} (supported: {SCHEMA_VERSION})"
            ),
            CatalogError::UnknownModel(id) => write!(f, "Unknown model: {id}"),
            CatalogError::MissingCapability { model, detail } => {
                write!(f, "Model {model} lacks a required capability: {detail}")
            }
            CatalogError::SizeNotSupported { model, detail } => {
                write!(f, "Model {model} does not support this size: {detail}")
            }
        }
    }
}

impl std::error::Error for CatalogError {}

impl Catalog {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("Cannot read model catalog {}: {e}", path.display()))?;
        Ok(Self::parse(&text)?)
    }

    pub fn parse(text: &str) -> Result<Self, CatalogError> {
        let catalog: Catalog =
            serde_json::from_str(text).map_err(|e| CatalogError::Invalid(e.to_string()))?;
        catalog.validate()?;
        Ok(catalog)
    }

    fn validate(&self) -> Result<(), CatalogError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(CatalogError::UnsupportedSchema {
                found: self.schema_version,
            });
        }
        let mut seen = HashSet::new();
        for m in &self.models {
            let bad = |what: &str| CatalogError::Invalid(format!("{}: {what}", m.id));
            if !valid_id(&m.id) {
                return Err(CatalogError::Invalid(format!(
                    "invalid model id {:?}",
                    m.id
                )));
            }
            if !seen.insert(m.id.as_str()) {
                return Err(bad("duplicate id"));
            }
            if m.revision.is_empty()
                || !m.revision.chars().all(valid_id_char)
                || m.revision.chars().all(|c| c == '.')
            {
                return Err(bad("invalid revision"));
            }
            if m.engine.is_some() && m.backend != LOCAL_WORKER_BACKEND {
                return Err(bad("engine is only for backend local-worker"));
            }
            if m.platforms.as_ref().is_some_and(|p| p.is_empty()) {
                return Err(bad(
                    "platforms must not be empty (omit it for no restriction)",
                ));
            }
            if m.memory.as_ref().is_some_and(|x| x.peak_bytes == 0) {
                return Err(bad("memory.peak_bytes must be greater than 0"));
            }
            if m.limits.min_side == 0 || m.limits.min_side > m.limits.max_side {
                return Err(bad("invalid size limits"));
            }
            for f in &m.files {
                if !valid_rel_path(&f.path) {
                    return Err(bad(&format!("invalid file path {:?}", f.path)));
                }
                if f.sha256.len() != 64
                    || !f
                        .sha256
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                {
                    return Err(bad(&format!("invalid sha256 for {}", f.path)));
                }
            }
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<&ModelEntry, CatalogError> {
        self.models
            .iter()
            .find(|m| m.id == id)
            .ok_or_else(|| CatalogError::UnknownModel(id.to_string()))
    }

    /// Reject a job before it starts: unknown model, missing capability or unsupported size.
    pub fn check_job(&self, req: &JobRequirements) -> Result<&ModelEntry, CatalogError> {
        let m = self.get(&req.model)?;
        let missing = |detail: String| CatalogError::MissingCapability {
            model: m.id.clone(),
            detail,
        };
        if req.references > m.capabilities.max_references {
            return Err(missing(format!(
                "{} reference images requested, at most {} supported",
                req.references, m.capabilities.max_references
            )));
        }
        for feature in &req.features {
            if !m.capabilities.features.contains(feature) {
                return Err(missing(format!("feature {feature:?} not supported")));
            }
        }
        let too_big = |detail: String| CatalogError::SizeNotSupported {
            model: m.id.clone(),
            detail,
        };
        let l = &m.limits;
        for (name, v) in [("width", req.width), ("height", req.height)] {
            if v < l.min_side || v > l.max_side {
                return Err(too_big(format!(
                    "{name} {v} outside {}..={}",
                    l.min_side, l.max_side
                )));
            }
        }
        if let Some(max) = l.max_pixels {
            let px = u64::from(req.width) * u64::from(req.height);
            if px > max {
                return Err(too_big(format!("{px} pixels exceed the limit of {max}")));
            }
        }
        Ok(m)
    }
}

impl ModelEntry {
    /// The engine this entry needs: the stated one, `mflux` for a `local-worker` entry that
    /// states none (catalogs from before the field), `None` for other backends.
    pub fn worker_engine(&self) -> Option<Engine> {
        match self.engine {
            Some(e) => Some(e),
            None if self.backend == LOCAL_WORKER_BACKEND => Some(Engine::Mflux),
            None => None,
        }
    }

    /// Why this entry does not run on `host` (`None` host: unknown platform), if it does not.
    pub fn platform_mismatch(&self, host: Option<Platform>) -> Option<String> {
        let allowed = self.platforms.as_ref()?;
        if host.is_some_and(|h| allowed.contains(&h)) {
            return None;
        }
        Some(format!(
            "not for {} (runs on: {})",
            host.map_or("this platform", Platform::as_str),
            allowed
                .iter()
                .map(|p| p.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    /// Why the worker engine `selected` cannot load this entry, if it cannot. The `fake` test
    /// engine loads nothing and therefore accepts every entry.
    pub fn engine_mismatch(&self, selected: &str) -> Option<String> {
        let needed = self.worker_engine()?;
        (selected != "fake" && selected != needed.as_str())
            .then(|| format!("needs engine {} (selected: {selected})", needed.as_str()))
    }

    /// The backend-contract view of this entry.
    pub fn to_capabilities(&self) -> Capabilities {
        Capabilities {
            model_revision: Some(self.revision.clone()),
            aspect_ratios: self.capabilities.aspect_ratios.clone(),
            native_output_format: false,
            max_references: self.capabilities.max_references,
        }
    }
}

fn valid_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

/// `owner/name` style ids: segments of `[A-Za-z0-9._-]`, no empty or dot-only segments.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .split('/')
            .all(|s| !s.is_empty() && s.chars().all(valid_id_char) && !s.chars().all(|c| c == '.'))
}

/// Relative path without `..`, absolute roots, backslashes or empty segments.
fn valid_rel_path(p: &str) -> bool {
    !p.is_empty()
        && p.split('/')
            .all(|s| !s.is_empty() && s != "." && s != ".." && !s.contains(['\\', ':']))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../fixtures/models/catalog.fixture.json");

    fn req(model: &str) -> JobRequirements {
        JobRequirements {
            model: model.into(),
            width: 1024,
            height: 768,
            ..Default::default()
        }
    }

    #[test]
    fn fixture_catalog_loads_without_gpu_and_is_marked_as_fixture() {
        let c = Catalog::parse(FIXTURE).unwrap();
        assert_eq!(c.models.len(), 3);
        assert!(c.models.iter().all(|m| m.fixture));
    }

    #[test]
    fn unknown_model_is_rejected() {
        let c = Catalog::parse(FIXTURE).unwrap();
        let err = c.check_job(&req("nope/none")).unwrap_err();
        assert_eq!(err, CatalogError::UnknownModel("nope/none".into()));
    }

    #[test]
    fn missing_capability_is_rejected() {
        let c = Catalog::parse(FIXTURE).unwrap();
        let mut r = req("fixture/text-only");
        r.references = 1;
        assert!(matches!(
            c.check_job(&r),
            Err(CatalogError::MissingCapability { .. })
        ));
        let mut r = req("fixture/with-references");
        r.references = 3;
        assert!(c.check_job(&r).is_ok());
        r.references = 4;
        assert!(c.check_job(&r).is_err());
        r.references = 0;
        r.features = vec!["inpainting".into()];
        assert!(matches!(
            c.check_job(&r),
            Err(CatalogError::MissingCapability { .. })
        ));
    }

    #[test]
    fn size_limits_are_enforced() {
        let c = Catalog::parse(FIXTURE).unwrap();
        let mut r = req("fixture/text-only");
        r.width = 4096;
        assert!(matches!(
            c.check_job(&r),
            Err(CatalogError::SizeNotSupported { .. })
        ));
        r.width = 1536;
        r.height = 1024;
        assert!(c.check_job(&r).is_err(), "max_pixels");
    }

    #[test]
    fn maps_to_backend_capabilities() {
        let c = Catalog::parse(FIXTURE).unwrap();
        let caps = c.get("fixture/with-references").unwrap().to_capabilities();
        assert_eq!(caps.max_references, 3);
        assert_eq!(caps.model_revision.as_deref(), Some("fixture-rev-1"));
    }

    #[test]
    fn schema_version_unknown_fields_and_bad_entries_are_rejected() {
        let v2 = FIXTURE.replace("\"schema_version\": 1", "\"schema_version\": 2");
        assert_eq!(
            Catalog::parse(&v2).unwrap_err(),
            CatalogError::UnsupportedSchema { found: 2 }
        );
        let extra = FIXTURE.replacen(
            "\"catalog_revision\"",
            "\"bogus\": 1, \"catalog_revision\"",
            1,
        );
        assert!(Catalog::parse(&extra).is_err());
        let dup = FIXTURE.replace("fixture/with-references", "fixture/text-only");
        assert!(Catalog::parse(&dup).is_err());
        let traversal = FIXTURE.replace("weights.bin", "../weights.bin");
        assert!(Catalog::parse(&traversal).is_err());
        let bad_id = FIXTURE.replace("fixture/text-only", "../evil");
        assert!(Catalog::parse(&bad_id).is_err());
    }

    #[test]
    fn engine_platforms_and_memory_are_optional_and_checked() {
        let c = Catalog::parse(FIXTURE).unwrap();
        let m = c
            .get("fixture/with-references")
            .unwrap()
            .memory
            .clone()
            .unwrap();
        assert_eq!(
            (m.peak_bytes, m.kind, m.source),
            (2 << 30, MemoryKind::Unified, MemorySource::Estimate)
        );
        let many = c.get("fixture/many-references").unwrap();
        assert_eq!(many.platforms.as_ref().unwrap().len(), 4);
        assert!(c.get("fixture/text-only").unwrap().platforms.is_none());

        // An entry without `engine` on the local worker means mflux (catalogs before the field).
        let local = FIXTURE.replacen("\"backend\": \"mock\"", "\"backend\": \"local-worker\"", 1);
        let c = Catalog::parse(&local).unwrap();
        let e = c.get("fixture/text-only").unwrap();
        assert_eq!(e.engine, None);
        assert_eq!(e.worker_engine(), Some(Engine::Mflux));
        assert_eq!(
            e.engine_mismatch("diffusers").unwrap(),
            "needs engine mflux (selected: diffusers)"
        );
        assert!(e.engine_mismatch("mflux").is_none() && e.engine_mismatch("fake").is_none());

        let with_engine = |backend: &str, engine: &str| {
            FIXTURE.replacen(
                "\"backend\": \"mock\"",
                &format!("\"backend\": \"{backend}\", \"engine\": \"{engine}\""),
                1,
            )
        };
        let c = Catalog::parse(&with_engine("local-worker", "diffusers")).unwrap();
        assert_eq!(c.models[0].worker_engine(), Some(Engine::Diffusers));
        assert!(Catalog::parse(&with_engine("local-worker", "comfy")).is_err());
        assert!(
            Catalog::parse(&with_engine("mock", "mflux")).is_err(),
            "engine needs local-worker"
        );

        let bad_platform = FIXTURE.replace("linux-arm64", "plan9-mips");
        assert!(Catalog::parse(&bad_platform).is_err());
        let empty = FIXTURE.replacen("\"platforms\": [\"macos-arm64\", \"linux-x86_64\", \"windows-x86_64\", \"linux-arm64\"]", "\"platforms\": []", 1);
        assert!(Catalog::parse(&empty).is_err());
        let zero = FIXTURE.replace("2147483648", "0");
        assert!(Catalog::parse(&zero).is_err());
        let extra = FIXTURE.replace(
            "\"note\": \"fixture figure\"",
            "\"note\": \"x\", \"bogus\": 1",
        );
        assert!(Catalog::parse(&extra).is_err());
    }

    #[test]
    fn platform_names_and_host_mapping() {
        assert_eq!(
            Platform::from_os_arch("macos", "aarch64"),
            Some(Platform::MacosArm64)
        );
        assert_eq!(
            Platform::from_os_arch("windows", "x86_64"),
            Some(Platform::WindowsX86_64)
        );
        assert_eq!(
            Platform::from_os_arch("linux", "aarch64"),
            Some(Platform::LinuxArm64)
        );
        assert_eq!(Platform::from_os_arch("macos", "x86_64"), None);
        let c = Catalog::parse(FIXTURE).unwrap();
        let e = c.get("fixture/many-references").unwrap();
        assert!(e.platform_mismatch(Some(Platform::WindowsX86_64)).is_none());
        let mut restricted = e.clone();
        restricted.platforms = Some(vec![Platform::MacosArm64]);
        let why = restricted
            .platform_mismatch(Some(Platform::WindowsX86_64))
            .unwrap();
        assert!(why.starts_with("not for windows-x86_64"), "{why}");
        assert!(restricted.platform_mismatch(None).is_some());
    }
}
