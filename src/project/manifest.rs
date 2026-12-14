//! Project manifest (PRJ-001, PRJ-002): the YAML document model, parsing with locations and
//! structural validation (ids, duplicate ids, references, cycles).

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use serde::Deserialize;
use serde_saphyr::{Location, Spanned};

use crate::fsguard::{validate_relative, MAX_MANIFEST_BYTES};
use crate::license::CommercialUse;

pub const SCHEMA_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// Errors with locations
// ---------------------------------------------------------------------------

/// A problem in the manifest, located by file, line, column and path inside the document.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectError {
    pub file: String,
    pub line: Option<u64>,
    pub column: Option<u64>,
    /// Path inside the document, e.g. `scenes[2].assets[0]`; empty when unknown.
    pub path: String,
    pub message: String,
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.file)?;
        if let Some(l) = self.line {
            write!(f, ":{l}")?;
            if let Some(c) = self.column {
                write!(f, ":{c}")?;
            }
        }
        write!(f, ": ")?;
        if !self.path.is_empty() {
            write!(f, "{}: ", self.path)?;
        }
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProjectError {}

/// All problems found in one pass.
#[derive(Debug, PartialEq)]
pub struct ProjectErrors(pub Vec<ProjectError>);

impl fmt::Display for ProjectErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, e) in self.0.iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(f, "{e}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ProjectErrors {}

// ---------------------------------------------------------------------------
// Document model
// ---------------------------------------------------------------------------

pub type Id = Spanned<String>;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    pub project: ProjectInfo,
    #[serde(default)]
    pub defaults: Settings,
    #[serde(default)]
    pub backend: BackendRules,
    #[serde(default)]
    pub routing: RoutingRules,
    #[serde(default)]
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub assets: Vec<Asset>,
    #[serde(default)]
    pub scenes: Vec<Scene>,
    #[serde(default)]
    pub outputs: Vec<Output>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectInfo {
    pub id: Id,
    #[serde(default)]
    #[allow(dead_code)] // part of the manifest format; nothing reads it yet
    pub name: Option<String>,
    /// Profile used by scenes that name none.
    #[serde(default)]
    pub default_profile: Option<Id>,
    /// Let models and assets with unclear commercial rights pass commercial profiles.
    #[serde(default)]
    pub allow_unclear_rights: bool,
}

/// Backend rules of the project.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendRules {
    /// The project approves backends that send data to an external service.
    #[serde(default)]
    pub allow_cloud: bool,
    /// Backend names the project may use; empty means no restriction.
    #[serde(default)]
    pub allowed: Vec<String>,
    /// Spending limit of one plan for backends that charge (USD). Scenes that would pass it, or
    /// whose cost is unknown, are blocked before anything is sent.
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
}

/// Where a scene may run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalityRule {
    #[default]
    Any,
    /// Never run on a backend that sends data to an external service, whatever was chosen.
    LocalOnly,
}

/// What orders the models that qualify for `model: auto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Prefer {
    /// Shortest measured run time; models without a measurement come last.
    Fastest,
    /// Lowest known price per image (local is free); unknown prices come last.
    Cheapest,
    /// Least estimated memory; only known for local backends.
    Lightest,
}

/// Routing rules for scenes whose model is `auto` (RTE-001).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingRules {
    #[serde(default)]
    pub locality: LocalityRule,
    /// Criteria in priority order; ties and an empty list fall back to catalog order.
    #[serde(default)]
    pub prefer: Vec<Prefer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedMode {
    Fixed,
    /// Derived from the scene id, so every scene gets its own stable seed.
    PerScene,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedRule {
    pub rule: SeedMode,
    /// The seed for `fixed`, a salt for `per_scene` (default 0).
    #[serde(default)]
    pub value: Option<u64>,
}

/// Generation settings that can be given by project defaults, a profile or a scene override.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub model: Option<String>,
    pub aspect_ratio: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub steps: Option<u32>,
    pub seed: Option<SeedRule>,
    /// Number of candidates per scene.
    pub variants: Option<u32>,
    /// Commercial use: the license check blocks unclear models and assets.
    pub commercial: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: Id,
    pub model: Option<String>,
    pub aspect_ratio: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub steps: Option<u32>,
    pub seed: Option<SeedRule>,
    pub variants: Option<u32>,
    pub commercial: Option<bool>,
}

impl Profile {
    pub fn settings(&self) -> Settings {
        Settings {
            model: self.model.clone(),
            aspect_ratio: self.aspect_ratio.clone(),
            width: self.width,
            height: self.height,
            steps: self.steps,
            seed: self.seed.clone(),
            variants: self.variants,
            commercial: self.commercial,
        }
    }
}

/// Kind of a visual resource; also the role of its references.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, serde::Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Figure,
    Object,
    Place,
    Style,
}

impl fmt::Display for AssetKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            AssetKind::Figure => "figure",
            AssetKind::Object => "object",
            AssetKind::Place => "place",
            AssetKind::Style => "style",
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceSpec {
    /// Project-relative path of the image.
    pub path: Id,
    /// Defaults to the kind of the asset.
    #[serde(default)]
    pub role: Option<AssetKind>,
    /// Lower comes first within a role (default 100).
    #[serde(default)]
    pub priority: Option<i32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    pub id: Id,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub references: Vec<ReferenceSpec>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    /// URL or free text. Local absolute paths are removed from exports.
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub created: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rights {
    #[serde(default)]
    pub license: Option<String>,
    /// Absent means the commercial status is unknown.
    #[serde(default)]
    pub commercial_use: Option<CommercialUse>,
    #[serde(default)]
    pub restrictions: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub id: Id,
    pub kind: AssetKind,
    pub description: String,
    #[serde(default)]
    pub references: Vec<ReferenceSpec>,
    /// Other assets this one builds on (e.g. a figure that wears an object).
    #[serde(default)]
    pub uses: Vec<Id>,
    #[serde(default)]
    pub variants: Vec<Variant>,
    #[serde(default)]
    pub provenance: Option<Provenance>,
    #[serde(default)]
    pub rights: Option<Rights>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub id: Id,
    pub prompt: String,
    #[serde(default)]
    pub assets: Vec<Id>,
    /// Chosen variant per asset id.
    #[serde(default)]
    pub variants: BTreeMap<String, String>,
    #[serde(default)]
    pub composition: Option<String>,
    #[serde(default)]
    pub aspect_ratio: Option<String>,
    #[serde(default)]
    pub profile: Option<Id>,
    #[serde(default)]
    pub overrides: Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    Png,
    Webp,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub id: Id,
    /// Project-relative directory.
    pub dir: Id,
    pub format: OutputFormat,
    #[serde(default)]
    pub quality: Option<f32>,
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

fn loc(l: &Location) -> (Option<u64>, Option<u64>) {
    (Some(l.line()), Some(l.column()))
}

/// Parses and structurally validates manifest text. `file` is only used in error messages.
pub fn parse(text: &str, file: &str) -> Result<Manifest, ProjectErrors> {
    let err = |line, column, path: &str, message: String| {
        ProjectErrors(vec![ProjectError {
            file: file.to_string(),
            line,
            column,
            path: path.to_string(),
            message,
        }])
    };
    if text.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(err(
            None,
            None,
            "",
            format!("manifest is larger than {MAX_MANIFEST_BYTES} bytes"),
        ));
    }

    // The schema version is checked first, so a newer manifest gets a version error and not a
    // confusing "unknown field".
    #[derive(Deserialize)]
    struct Probe {
        schema_version: Option<Spanned<u32>>,
    }
    let probe: Probe = serde_saphyr::from_str(text).map_err(|e| from_yaml(&e, file))?;
    match probe.schema_version {
        None => {
            return Err(err(
                Some(1),
                Some(1),
                "schema_version",
                format!("missing schema_version (supported: {SCHEMA_VERSION})"),
            ))
        }
        Some(v) if v.value != SCHEMA_VERSION => {
            let (l, c) = loc(&v.referenced);
            return Err(err(
                l,
                c,
                "schema_version",
                format!(
                    "unsupported schema_version {} (supported: {SCHEMA_VERSION})",
                    v.value
                ),
            ));
        }
        Some(_) => {}
    }

    let manifest: Manifest = serde_saphyr::from_str(text).map_err(|e| from_yaml(&e, file))?;
    let errors = validate(&manifest, file);
    if errors.is_empty() {
        Ok(manifest)
    } else {
        Err(ProjectErrors(errors))
    }
}

fn from_yaml(e: &serde_saphyr::Error, file: &str) -> ProjectErrors {
    let loc = e.location();
    ProjectErrors(vec![ProjectError {
        file: file.to_string(),
        line: loc.map(|l| l.line()),
        column: loc.map(|l| l.column()),
        path: String::new(),
        message: strip_position(&e.original_error().to_string()),
    }])
}

/// The position is reported separately, so drop the " at line N, column M" suffix.
fn strip_position(msg: &str) -> String {
    match msg.rfind(" at line ") {
        Some(i) if msg[i..].contains("column") => msg[..i].to_string(),
        _ => msg.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Structural validation
// ---------------------------------------------------------------------------

pub(crate) fn valid_manifest_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

struct Sink<'a> {
    file: &'a str,
    out: Vec<ProjectError>,
}

impl Sink<'_> {
    fn add(&mut self, at: &Location, path: String, message: String) {
        let (line, column) = loc(at);
        self.out.push(ProjectError {
            file: self.file.to_string(),
            line,
            column,
            path,
            message,
        });
    }

    /// Checks id syntax and uniqueness; `seen` maps id to the line of its first definition.
    fn id(&mut self, seen: &mut HashMap<String, u64>, id: &Id, path: String, what: &str) {
        if !valid_manifest_id(&id.value) {
            self.add(
                &id.referenced,
                path.clone(),
                format!(
                    "invalid {what} id {:?} (use letters, digits, `.`, `_`, `-`; start with a letter or digit; at most 64 characters)",
                    id.value
                ),
            );
        }
        let line = id.referenced.line();
        if let Some(first) = seen.get(&id.value) {
            self.add(
                &id.referenced,
                path,
                format!(
                    "duplicate {what} id {:?} (first defined at line {first})",
                    id.value
                ),
            );
        } else {
            seen.insert(id.value.clone(), line);
        }
    }

    fn rel_path(&mut self, p: &Id, path: String) {
        if let Err(e) = validate_relative(&p.value) {
            self.add(
                &p.referenced,
                path,
                format!("invalid path {:?}: {e}", p.value),
            );
        }
    }
}

fn validate(m: &Manifest, file: &str) -> Vec<ProjectError> {
    let mut s = Sink {
        file,
        out: Vec::new(),
    };

    let mut project_ids = HashMap::new();
    s.id(
        &mut project_ids,
        &m.project.id,
        "project.id".into(),
        "project",
    );

    let mut profile_ids = HashMap::new();
    for (i, p) in m.profiles.iter().enumerate() {
        s.id(
            &mut profile_ids,
            &p.id,
            format!("profiles[{i}].id"),
            "profile",
        );
        check_settings(
            &mut s,
            &p.settings(),
            &p.id.referenced,
            &format!("profiles[{i}]"),
        );
    }
    check_settings(&mut s, &m.defaults, &m.project.id.referenced, "defaults");
    if m.backend
        .max_cost_usd
        .is_some_and(|c| !(c.is_finite() && c >= 0.0))
    {
        s.add(
            &m.project.id.referenced,
            "backend.max_cost_usd".into(),
            "max_cost_usd must be a number of at least 0".into(),
        );
    }
    if let Some(d) = &m.project.default_profile {
        if !profile_ids.contains_key(&d.value) {
            s.add(
                &d.referenced,
                "project.default_profile".into(),
                format!("unknown profile {:?}", d.value),
            );
        }
    }

    // Assets and their references.
    let mut asset_ids: HashMap<String, u64> = HashMap::new();
    for (i, a) in m.assets.iter().enumerate() {
        let p = format!("assets[{i}]");
        s.id(&mut asset_ids, &a.id, format!("{p}.id"), "asset");
        for (j, r) in a.references.iter().enumerate() {
            s.rel_path(&r.path, format!("{p}.references[{j}].path"));
        }
        let mut variant_ids = HashMap::new();
        for (j, v) in a.variants.iter().enumerate() {
            s.id(
                &mut variant_ids,
                &v.id,
                format!("{p}.variants[{j}].id"),
                "variant",
            );
            for (k, r) in v.references.iter().enumerate() {
                s.rel_path(&r.path, format!("{p}.variants[{j}].references[{k}].path"));
            }
        }
    }
    for (i, a) in m.assets.iter().enumerate() {
        for (j, u) in a.uses.iter().enumerate() {
            if !asset_ids.contains_key(&u.value) {
                s.add(
                    &u.referenced,
                    format!("assets[{i}].uses[{j}]"),
                    format!("unknown asset {:?}", u.value),
                );
            }
        }
    }
    for cycle in find_cycles(m) {
        let (at, path) = cycle.0;
        s.add(&at, path, format!("asset cycle: {}", cycle.1.join(" -> ")));
    }

    // Scenes.
    let mut scene_ids = HashMap::new();
    for (i, sc) in m.scenes.iter().enumerate() {
        let p = format!("scenes[{i}]");
        s.id(&mut scene_ids, &sc.id, format!("{p}.id"), "scene");
        if sc.aspect_ratio.is_some() && sc.overrides.aspect_ratio.is_some() {
            s.add(
                &sc.id.referenced,
                format!("{p}.overrides.aspect_ratio"),
                "aspect_ratio is set on the scene and in overrides; use one".into(),
            );
        }
        check_settings(
            &mut s,
            &sc.overrides,
            &sc.id.referenced,
            &format!("{p}.overrides"),
        );
        if let Some(pr) = &sc.profile {
            if !profile_ids.contains_key(&pr.value) {
                s.add(
                    &pr.referenced,
                    format!("{p}.profile"),
                    format!("unknown profile {:?}", pr.value),
                );
            }
        }
        for (j, a) in sc.assets.iter().enumerate() {
            if !asset_ids.contains_key(&a.value) {
                s.add(
                    &a.referenced,
                    format!("{p}.assets[{j}]"),
                    format!("unknown asset {:?}", a.value),
                );
            }
        }
        for (aid, vid) in &sc.variants {
            let path = format!("{p}.variants.{aid}");
            let at = &sc.id.referenced;
            match m.assets.iter().find(|a| &a.id.value == aid) {
                None => s.add(at, path, format!("unknown asset {aid:?}")),
                Some(_) if !sc.assets.iter().any(|a| &a.value == aid) => s.add(
                    at,
                    path,
                    format!("asset {aid:?} has a variant selected but is not used by the scene"),
                ),
                Some(a) if !a.variants.iter().any(|v| &v.id.value == vid) => {
                    s.add(at, path, format!("asset {aid:?} has no variant {vid:?}"))
                }
                Some(_) => {}
            }
        }
    }

    // Outputs.
    let mut output_ids = HashMap::new();
    for (i, o) in m.outputs.iter().enumerate() {
        s.id(&mut output_ids, &o.id, format!("outputs[{i}].id"), "output");
        s.rel_path(&o.dir, format!("outputs[{i}].dir"));
        if let Some(q) = o.quality {
            if !(0.0..=100.0).contains(&q) || o.format != OutputFormat::Webp {
                s.add(
                    &o.id.referenced,
                    format!("outputs[{i}].quality"),
                    "quality must be 0-100 and is only valid for format webp".into(),
                );
            }
        }
    }

    s.out.sort_by_key(|e| (e.line, e.column));
    s.out
}

fn check_settings(s: &mut Sink, st: &Settings, at: &Location, path: &str) {
    for (name, v) in [
        ("width", st.width),
        ("height", st.height),
        ("steps", st.steps),
        ("variants", st.variants),
    ] {
        if v == Some(0) {
            s.add(
                at,
                format!("{path}.{name}"),
                format!("{name} must be greater than 0"),
            );
        }
    }
    if let Some(r) = &st.aspect_ratio {
        if parse_ratio(r).is_none() {
            s.add(
                at,
                format!("{path}.aspect_ratio"),
                format!("invalid aspect_ratio {r:?} (expected W:H, e.g. 16:9)"),
            );
        }
    }
    if let Some(seed) = &st.seed {
        if seed.rule == SeedMode::Fixed && seed.value.is_none() {
            s.add(
                at,
                format!("{path}.seed"),
                "seed rule `fixed` needs a value".into(),
            );
        }
    }
}

/// `"16:9"` to `(16, 9)`; both parts must be positive.
pub fn parse_ratio(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.split_once(':')?;
    let (w, h): (u32, u32) = (w.parse().ok()?, h.parse().ok()?);
    (w > 0 && h > 0).then_some((w, h))
}

/// Cycles in the `uses` graph, each reported once at the asset where the walk closed.
#[allow(clippy::type_complexity)]
fn find_cycles(m: &Manifest) -> Vec<((Location, String), Vec<String>)> {
    let index: HashMap<&str, usize> = m
        .assets
        .iter()
        .enumerate()
        .map(|(i, a)| (a.id.value.as_str(), i))
        .collect();
    // 0 = unvisited, 1 = on stack, 2 = done
    let mut state = vec![0u8; m.assets.len()];
    let mut stack: Vec<usize> = Vec::new();
    let mut found = Vec::new();

    fn visit(
        i: usize,
        m: &Manifest,
        index: &HashMap<&str, usize>,
        state: &mut [u8],
        stack: &mut Vec<usize>,
        found: &mut Vec<((Location, String), Vec<String>)>,
    ) {
        state[i] = 1;
        stack.push(i);
        for (j, u) in m.assets[i].uses.iter().enumerate() {
            let Some(&t) = index.get(u.value.as_str()) else {
                continue;
            };
            if state[t] == 1 {
                let from = stack.iter().position(|&x| x == t).unwrap_or(0);
                let mut names: Vec<String> = stack[from..]
                    .iter()
                    .map(|&x| m.assets[x].id.value.clone())
                    .collect();
                names.push(m.assets[t].id.value.clone());
                found.push(((u.referenced, format!("assets[{i}].uses[{j}]")), names));
            } else if state[t] == 0 {
                visit(t, m, index, state, stack, found);
            }
        }
        stack.pop();
        state[i] = 2;
    }

    for i in 0..m.assets.len() {
        if state[i] == 0 {
            visit(i, m, &index, &mut state, &mut stack, &mut found);
        }
    }
    found
}
