//! Semantic assessment and review (QLT-002, QLT-003).
//!
//! An [`Assessor`] (a vision-language model behind a trait, or a stand-in) looks at a candidate
//! and says how well it fits the scene: a score per criterion, whether each expected figure is
//! visible, how unsure it is and why. The result is stored with the criteria and the assessor's
//! version. **An assessment is advice**: it never approves, selects, rejects or deletes anything,
//! and it is not treated as objective truth: a figure it cannot find is a warning, a figure it
//! is not sure about is marked uncertain.
//!
//! Ranking orders the candidates of a scene by weighted criteria. People decide: a manual
//! selection or approval always beats the ranking, and the ranking only ever makes a suggestion.
//! Assessing again replaces the stored assessment and never generates an image: nothing in this
//! module can reach a backend.
//!
//! Assessments and decisions live in `.imgen/review.json` next to the build state.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::cache::candidate_bytes;
use super::plan::Prepared;
use super::{BuildError, Workspace};
use crate::fsguard;
use crate::project::manifest::AssetKind;
use crate::project::Project;
use crate::security::redact;

pub const REVIEW_VERSION: u32 = 1;
pub const REVIEW_FILE: &str = "review.json";
const MAX_REVIEW_BYTES: u64 = 32 * 1024 * 1024;

/// Criteria of the reference test (scored 0 to 2). Others can be configured.
pub const DEFAULT_CRITERIA: [&str; 4] = ["text", "identity", "style", "defects"];
pub const MAX_SCORE: u8 = 2;
/// Above this a criterion counts as uncertain and the assessment says so.
pub const UNCERTAIN_ABOVE: f64 = 0.5;

// ---------------------------------------------------------------------------
// Assessor contract
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssessorId {
    pub name: String,
    /// Model and prompt version: part of the record, so a score can be traced to what made it.
    pub version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Seen {
    Yes,
    No,
    Unsure,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FigureFinding {
    pub asset: String,
    pub seen: Seen,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CriterionScore {
    pub criterion: String,
    /// 0 to [`MAX_SCORE`]; `None` when the assessor could not judge it.
    pub score: Option<u8>,
    /// 0 (sure) to 1 (guessing).
    pub uncertainty: f64,
    pub reason: String,
}

/// What the scene asks the assessor to check.
#[derive(Debug)]
pub struct AssessInput<'a> {
    pub scene: &'a str,
    pub prompt: &'a str,
    /// Figures that must be visible: id and description.
    pub figures: &'a [(String, String)],
    /// Descriptions of the style assets.
    pub style: &'a [String],
    pub criteria: &'a [String],
    pub image: &'a [u8],
    pub image_sha256: &'a str,
}

/// What an assessor returns. Anything it leaves out is recorded as not assessed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawAssessment {
    pub scores: Vec<CriterionScore>,
    pub figures: Vec<FigureFinding>,
}

#[derive(Debug, PartialEq)]
pub enum AssessError {
    /// The assessor could not run (model missing, worker down, ...).
    Failed(String),
    /// The assessor answered with something out of range.
    Invalid(String),
}

impl std::fmt::Display for AssessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AssessError::Failed(m) => write!(f, "assessment failed: {m}"),
            AssessError::Invalid(m) => write!(f, "assessor answered out of range: {m}"),
        }
    }
}

impl std::error::Error for AssessError {}

/// A replaceable reviewer. An implementation may call a local vision-language model through the
/// worker protocol (see `docs/reference/worker-protocol.md`, "Assessment"), but this module does
/// not require one.
pub trait Assessor {
    fn id(&self) -> AssessorId;
    fn assess(&self, input: &AssessInput) -> Result<RawAssessment, AssessError>;
}

/// An assessor that answers from a table keyed by the SHA-256 of the image. For tests and for
/// curated fixtures; an image it has no entry for gets no answer at all (everything uncertain).
#[derive(Debug, Default)]
pub struct ScriptedAssessor {
    pub version: String,
    answers: BTreeMap<String, RawAssessment>,
}

impl ScriptedAssessor {
    pub fn new(version: &str) -> Self {
        Self {
            version: version.to_string(),
            answers: BTreeMap::new(),
        }
    }

    pub fn answer(&mut self, image_sha256: &str, a: RawAssessment) {
        self.answers.insert(image_sha256.to_string(), a);
    }
}

impl Assessor for ScriptedAssessor {
    fn id(&self) -> AssessorId {
        AssessorId {
            name: "scripted".into(),
            version: self.version.clone(),
        }
    }

    fn assess(&self, input: &AssessInput) -> Result<RawAssessment, AssessError> {
        Ok(self
            .answers
            .get(input.image_sha256)
            .cloned()
            .unwrap_or_default())
    }
}

// ---------------------------------------------------------------------------
// Stored assessment
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assessment {
    pub assessor: AssessorId,
    pub criteria: Vec<String>,
    pub scores: Vec<CriterionScore>,
    pub figures: Vec<FigureFinding>,
    /// Missing or uncertain figures, uncertain criteria. Warnings, not verdicts.
    pub warnings: Vec<String>,
}

impl Assessment {
    pub fn has_missing_figure(&self) -> bool {
        self.figures.iter().any(|f| f.seen == Seen::No)
    }

    /// Mean uncertainty over all criteria; unassessed criteria count as fully uncertain.
    pub fn uncertainty(&self) -> f64 {
        if self.scores.is_empty() {
            return 1.0;
        }
        self.scores.iter().map(|s| s.uncertainty).sum::<f64>() / self.scores.len() as f64
    }
}

/// Run `assessor` on one image and build the record. Checks the answer's range; figures and
/// criteria the assessor did not cover become "not assessed" and uncertain, never a guess.
pub fn assess_image(
    assessor: &dyn Assessor,
    input: &AssessInput,
) -> Result<Assessment, AssessError> {
    let raw = assessor.assess(input)?;
    let mut warnings = Vec::new();

    for s in &raw.scores {
        if s.score.is_some_and(|v| v > MAX_SCORE) {
            return Err(AssessError::Invalid(format!(
                "{} scored above {MAX_SCORE}",
                s.criterion
            )));
        }
        if !(0.0..=1.0).contains(&s.uncertainty) {
            return Err(AssessError::Invalid(format!(
                "{}: uncertainty must be between 0 and 1",
                s.criterion
            )));
        }
    }

    let mut scores = Vec::new();
    for c in input.criteria {
        let s = raw
            .scores
            .iter()
            .find(|s| &s.criterion == c)
            .cloned()
            .unwrap_or(CriterionScore {
                criterion: c.clone(),
                score: None,
                uncertainty: 1.0,
                reason: "not assessed".into(),
            });
        if s.score.is_none() {
            warnings.push(format!("{c}: could not be judged"));
        } else if s.uncertainty > UNCERTAIN_ABOVE {
            warnings.push(format!("{c}: uncertain ({:.0}%)", s.uncertainty * 100.0));
        }
        scores.push(s);
    }

    let mut figures = Vec::new();
    for (id, _) in input.figures {
        let f = raw
            .figures
            .iter()
            .find(|f| &f.asset == id)
            .cloned()
            .unwrap_or(FigureFinding {
                asset: id.clone(),
                seen: Seen::Unsure,
                reason: "not assessed".into(),
            });
        match f.seen {
            Seen::Yes => {}
            Seen::No => warnings.push(format!("figure {id}: not found in the image")),
            Seen::Unsure => warnings.push(format!("figure {id}: uncertain whether it is shown")),
        }
        figures.push(f);
    }

    Ok(Assessment {
        assessor: assessor.id(),
        criteria: input.criteria.to_vec(),
        scores,
        figures,
        warnings: warnings.iter().map(|w| redact(w)).collect(),
    })
}

// ---------------------------------------------------------------------------
// Review store: assessments and manual decisions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredAssessment {
    pub scene: String,
    pub fingerprint: String,
    /// SHA-256 of the assessed image.
    pub candidate: String,
    pub assessment: Assessment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    /// Made the scene's image; not approved.
    Selected,
    /// Made the scene's image and approved it.
    Approved,
    /// Not wanted. Nothing is deleted; the candidate stays in the cache.
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub seq: u64,
    pub scene: String,
    pub fingerprint: String,
    pub candidate: String,
    pub kind: DecisionKind,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewStore {
    pub review_version: u32,
    pub assessments: Vec<StoredAssessment>,
    pub decisions: Vec<Decision>,
}

impl Default for ReviewStore {
    fn default() -> Self {
        Self {
            review_version: REVIEW_VERSION,
            assessments: Vec::new(),
            decisions: Vec::new(),
        }
    }
}

impl ReviewStore {
    pub fn load(root: &std::path::Path) -> Result<Self, BuildError> {
        let dir = root.join(super::state::STATE_DIR);
        let path = match fsguard::resolve_file(&dir, REVIEW_FILE, MAX_REVIEW_BYTES) {
            Ok(p) => p,
            Err(fsguard::PathError::Missing) => return Ok(Self::default()),
            Err(e) => return Err(BuildError::Io(format!("review file: {e}"))),
        };
        let bytes = fsguard::read_limited(&path, MAX_REVIEW_BYTES)
            .map_err(|e| BuildError::Io(format!("review file: {e}")))?;
        let s: Self = serde_json::from_slice(&bytes)
            .map_err(|e| BuildError::Io(format!("review file is invalid: {e}")))?;
        if s.review_version != REVIEW_VERSION {
            return Err(BuildError::Io(format!(
                "unsupported review file version {}",
                s.review_version
            )));
        }
        Ok(s)
    }

    pub fn save(&self, root: &std::path::Path) -> Result<(), BuildError> {
        let dir = fsguard::ensure_dir(root, super::state::STATE_DIR)
            .map_err(|e| BuildError::Io(e.to_string()))?;
        let mut text = serde_json::to_string_pretty(self).expect("review store serializes");
        text.push('\n');
        fsguard::write_atomic(&dir.join(REVIEW_FILE), text.as_bytes())
            .map_err(|e| BuildError::Io(format!("cannot write the review file: {}", e.kind())))
    }

    /// Store an assessment. The same assessor (name and version) on the same image replaces its
    /// earlier record, so assessing again never piles up.
    pub fn record(&mut self, scene: &str, fingerprint: &str, candidate: &str, a: Assessment) {
        self.assessments.retain(|s| {
            !(s.scene == scene
                && s.fingerprint == fingerprint
                && s.candidate == candidate
                && s.assessment.assessor == a.assessor)
        });
        self.assessments.push(StoredAssessment {
            scene: scene.into(),
            fingerprint: fingerprint.into(),
            candidate: candidate.into(),
            assessment: a,
        });
    }

    pub fn decide(
        &mut self,
        scene: &str,
        fingerprint: &str,
        candidate: &str,
        kind: DecisionKind,
        note: Option<String>,
    ) {
        let seq = self
            .decisions
            .iter()
            .map(|d| d.seq)
            .max()
            .map_or(0, |s| s + 1);
        self.decisions.push(Decision {
            seq,
            scene: scene.into(),
            fingerprint: fingerprint.into(),
            candidate: candidate.into(),
            kind,
            note: note.map(|n| redact(&n)),
        });
    }

    /// The newest assessment of this image.
    fn assessment(&self, scene: &str, fingerprint: &str, sha: &str) -> Option<&Assessment> {
        self.assessments
            .iter()
            .rev()
            .find(|s| s.scene == scene && s.fingerprint == fingerprint && s.candidate == sha)
            .map(|s| &s.assessment)
    }

    fn decisions_of<'a>(
        &'a self,
        scene: &'a str,
        fingerprint: &'a str,
    ) -> impl Iterator<Item = &'a Decision> {
        self.decisions
            .iter()
            .filter(move |d| d.scene == scene && d.fingerprint == fingerprint)
    }
}

// ---------------------------------------------------------------------------
// Assessing a scene
// ---------------------------------------------------------------------------

/// Assess every candidate of the scene's current inputs and store the results. Reads the
/// cache and writes the review file; it has no backend, so it cannot generate an image.
pub fn assess_scene(
    ws: &Workspace,
    project: &Project,
    p: &Prepared,
    assessor: &dyn Assessor,
    criteria: &[String],
    store: &mut ReviewStore,
) -> Result<usize, BuildError> {
    let mut figures = Vec::new();
    let mut style = Vec::new();
    for id in &p.scene.assets {
        if let Some(a) = project.asset(id) {
            match a.kind {
                AssetKind::Figure => figures.push((id.clone(), a.description.clone())),
                AssetKind::Style => style.push(a.description.clone()),
                _ => {}
            }
        }
    }
    let mut done = 0;
    let mut seen = Vec::new();
    for c in super::cache::candidates(ws, p) {
        if seen.contains(&c.sha256) {
            continue;
        }
        seen.push(c.sha256.clone());
        let bytes = candidate_bytes(ws, &p.fingerprint, &c.sha256)?;
        let input = AssessInput {
            scene: &p.scene.id,
            prompt: &p.request.prompt,
            figures: &figures,
            style: &style,
            criteria,
            image: &bytes,
            image_sha256: &c.sha256,
        };
        let a = assess_image(assessor, &input)
            .map_err(|e| BuildError::Request(format!("candidate {}: {e}", &c.sha256[..12])))?;
        store.record(&p.scene.id, &p.fingerprint, &c.sha256, a);
        done += 1;
    }
    Ok(done)
}

// ---------------------------------------------------------------------------
// Ranking and review
// ---------------------------------------------------------------------------

/// Weight per criterion for the ranking. A criterion that is not listed counts with weight 1;
/// weight 0 leaves it out.
#[derive(Debug, Clone, Default)]
pub struct Weights(pub BTreeMap<String, f64>);

impl Weights {
    /// `criterion=weight` pairs, e.g. `identity=2`.
    pub fn parse(pairs: &[String]) -> Result<Self, String> {
        let mut m = BTreeMap::new();
        for p in pairs {
            let (k, v) = p
                .split_once('=')
                .ok_or_else(|| format!("expected CRITERION=WEIGHT, got {p:?}"))?;
            let w: f64 = v
                .parse()
                .map_err(|_| format!("weight of {k} is not a number: {v:?}"))?;
            if !(w.is_finite() && w >= 0.0) {
                return Err(format!("weight of {k} must be at least 0"));
            }
            m.insert(k.to_string(), w);
        }
        Ok(Self(m))
    }

    fn of(&self, criterion: &str) -> f64 {
        self.0.get(criterion).copied().unwrap_or(1.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReviewedCandidate {
    pub index: u32,
    pub take: u32,
    pub sha256: String,
    /// Position among the ranked candidates (1 is best); `None` when not ranked.
    pub rank: Option<usize>,
    /// Weighted mean of the judged criteria, 0 to 1; `None` without an assessment.
    pub score: Option<f64>,
    pub uncertainty: Option<f64>,
    pub warnings: Vec<String>,
    /// This is the scene's current image.
    pub current: bool,
    pub rejected: bool,
    pub note: Option<String>,
    pub assessor: Option<AssessorId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChoiceSource {
    /// A person selected or approved it.
    Manual,
    /// Nobody chose; the build's own first image is current.
    Default,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Review {
    pub scene: String,
    pub candidates: Vec<ReviewedCandidate>,
    /// The person's choice, which beats the ranking.
    pub manual: Option<String>,
    /// The image the scene uses now and where that choice came from.
    pub choice: Option<String>,
    pub choice_source: ChoiceSource,
    /// Best ranked candidate that is not rejected. A suggestion only: nothing applies it.
    pub suggestion: Option<String>,
}

/// Compare the candidates of the scene's current inputs.
pub fn review_scene(
    ws: &Workspace,
    p: &Prepared,
    store: &ReviewStore,
    weights: &Weights,
) -> Review {
    let scene = p.scene.id.as_str();
    let fp = p.fingerprint.as_str();
    let views = super::cache::candidates(ws, p);

    // Newest decision per image; the newest Selected/Approved that is not rejected afterwards
    // is the manual choice.
    let mut latest: BTreeMap<&str, &Decision> = BTreeMap::new();
    for d in store.decisions_of(scene, fp) {
        latest.insert(d.candidate.as_str(), d);
    }
    let manual = store
        .decisions_of(scene, fp)
        .filter(|d| matches!(d.kind, DecisionKind::Selected | DecisionKind::Approved))
        .filter(|d| latest.get(d.candidate.as_str()).map(|l| l.seq) == Some(d.seq))
        .filter(|d| views.iter().any(|v| v.sha256 == d.candidate))
        .max_by_key(|d| d.seq)
        .map(|d| d.candidate.clone())
        // An approval made through the build functions directly counts as manual too.
        .or_else(|| {
            ws.lock
                .scenes
                .get(scene)
                .filter(|l| l.fingerprint == fp && l.approved)
                .map(|l| l.output.check.sha256.clone())
        });

    let mut out: Vec<ReviewedCandidate> = Vec::new();
    for v in &views {
        if out.iter().any(|c| c.sha256 == v.sha256) {
            continue;
        }
        let a = store.assessment(scene, fp, &v.sha256);
        let (score, uncertainty) = match a {
            Some(a) => (weighted(a, weights), Some(a.uncertainty())),
            None => (None, None),
        };
        let d = latest.get(v.sha256.as_str());
        out.push(ReviewedCandidate {
            index: v.index,
            take: v.take,
            sha256: v.sha256.clone(),
            rank: None,
            score,
            uncertainty,
            warnings: a.map(|a| a.warnings.clone()).unwrap_or_default(),
            current: v.selected,
            rejected: d.is_some_and(|d| d.kind == DecisionKind::Rejected),
            note: store
                .decisions_of(scene, fp)
                .filter(|x| x.candidate == v.sha256)
                .filter_map(|x| x.note.clone())
                .last(),
            assessor: a.map(|a| a.assessor.clone()),
        });
    }

    // Ranked: assessed and not rejected. A missing figure sorts behind candidates without one,
    // then higher score, then lower uncertainty, then the build order.
    let missing = |c: &ReviewedCandidate| {
        store
            .assessment(scene, fp, &c.sha256)
            .is_some_and(Assessment::has_missing_figure)
    };
    let mut order: Vec<usize> = (0..out.len())
        .filter(|&i| !out[i].rejected && out[i].score.is_some())
        .collect();
    order.sort_by(|&a, &b| {
        missing(&out[a])
            .cmp(&missing(&out[b]))
            .then(
                out[b]
                    .score
                    .partial_cmp(&out[a].score)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
            .then(
                out[a]
                    .uncertainty
                    .partial_cmp(&out[b].uncertainty)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
            .then((out[a].index, out[a].take).cmp(&(out[b].index, out[b].take)))
    });
    for (n, &i) in order.iter().enumerate() {
        out[i].rank = Some(n + 1);
    }
    let suggestion = order.first().map(|&i| out[i].sha256.clone());
    // Display: ranked first, then the rest in build order, rejected last.
    out.sort_by_key(|c| (c.rejected, c.rank.unwrap_or(usize::MAX), c.index, c.take));

    let current = views.iter().find(|v| v.selected).map(|v| v.sha256.clone());
    let (choice, choice_source) = match &manual {
        Some(m) => (Some(m.clone()), ChoiceSource::Manual),
        None => (current, ChoiceSource::Default),
    };
    Review {
        scene: scene.to_string(),
        candidates: out,
        manual,
        choice,
        choice_source,
        suggestion,
    }
}

/// Weighted mean of the judged criteria as a share of the maximum; `None` when nothing was judged.
fn weighted(a: &Assessment, w: &Weights) -> Option<f64> {
    let (mut sum, mut total) = (0.0, 0.0);
    for s in &a.scores {
        let weight = w.of(&s.criterion);
        if let (Some(v), true) = (s.score, weight > 0.0) {
            sum += weight * f64::from(v) / f64::from(MAX_SCORE);
            total += weight;
        }
    }
    (total > 0.0).then(|| sum / total)
}

// ---------------------------------------------------------------------------
// Manual decisions
// ---------------------------------------------------------------------------

/// Where a decision applies: the project, its catalog and how the run was planned.
pub struct Context<'a> {
    pub project: &'a Project,
    pub catalog: &'a crate::models::catalog::Catalog,
    pub info: &'a super::BackendInfo,
    pub plan: &'a super::plan::PlanOptions,
}

/// Make a candidate the scene's image (and, with `approve`, keep it until the next explicit
/// choice). The decision is recorded and outranks any ranking.
pub fn select(
    ws: &mut Workspace,
    cx: &Context,
    scene: &str,
    sha: &str,
    approve: bool,
    note: Option<String>,
    store: &mut ReviewStore,
) -> Result<String, BuildError> {
    let p = super::cache::prepare_one(cx.project, cx.catalog, cx.info, cx.plan, scene)?;
    let full = super::cache::select_candidate_with(
        ws, cx.project, cx.catalog, cx.info, cx.plan, scene, sha, approve,
    )?;
    let kind = if approve {
        DecisionKind::Approved
    } else {
        DecisionKind::Selected
    };
    store.decide(scene, &p.fingerprint, &full, kind, note);
    store.save(&ws.root)?;
    Ok(full)
}

/// Approve the scene's current image, or take the approval back (`release`).
pub fn approve_current(
    ws: &mut Workspace,
    cx: &Context,
    scene: &str,
    release: bool,
    note: Option<String>,
    store: &mut ReviewStore,
) -> Result<String, BuildError> {
    let p = super::cache::prepare_one(cx.project, cx.catalog, cx.info, cx.plan, scene)?;
    super::cache::set_approved(ws, scene, !release)?;
    let sha = ws
        .lock
        .scenes
        .get(scene)
        .map(|l| l.output.check.sha256.clone())
        .ok_or_else(|| BuildError::Request(format!("scene {scene} has no built image")))?;
    let kind = if release {
        DecisionKind::Selected
    } else {
        DecisionKind::Approved
    };
    store.decide(scene, &p.fingerprint, &sha, kind, note);
    store.save(&ws.root)?;
    Ok(sha)
}

/// Reject a candidate. Nothing is deleted or replaced; a rejected candidate drops out of the
/// ranking and out of the suggestion.
pub fn reject(
    ws: &Workspace,
    cx: &Context,
    scene: &str,
    sha: &str,
    note: Option<String>,
    store: &mut ReviewStore,
) -> Result<String, BuildError> {
    let p = super::cache::prepare_one(cx.project, cx.catalog, cx.info, cx.plan, scene)?;
    let rec = super::cache::resolve_candidate(ws, &p, scene, sha)?;
    let full = rec.check.sha256;
    store.decide(scene, &p.fingerprint, &full, DecisionKind::Rejected, note);
    store.save(&ws.root)?;
    Ok(full)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::fingerprint::sha256_hex;
    use crate::build::quality::testutil::png;

    fn criteria() -> Vec<String> {
        DEFAULT_CRITERIA.iter().map(|s| s.to_string()).collect()
    }

    fn scores(v: u8, unc: f64) -> Vec<CriterionScore> {
        criteria()
            .into_iter()
            .map(|c| CriterionScore {
                criterion: c,
                score: Some(v),
                uncertainty: unc,
                reason: "stand-in".into(),
            })
            .collect()
    }

    /// QLT-002 AK-01: in the curated fixtures a missing figure is a warning, an unsure or absent
    /// answer is marked uncertain, and a clean case raises nothing.
    #[test]
    fn missing_figures_in_curated_fixtures_warn_or_are_marked_uncertain() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../fixtures/review/curated.json")).unwrap();
        let figures = vec![
            ("elin".to_string(), "Elin".to_string()),
            ("bjorn".to_string(), "Bjorn".to_string()),
        ];
        let mut assessor = ScriptedAssessor::new("curated-1");
        let mut cases = Vec::new();
        for c in fixture["cases"].as_array().unwrap() {
            let image = png(1, 1, c["seed"].as_u64().unwrap() as u8);
            let sha = sha256_hex(&image);
            if let Some(seen) = c["seen"].as_object() {
                let findings = seen
                    .iter()
                    .map(|(k, v)| FigureFinding {
                        asset: k.clone(),
                        seen: serde_json::from_value(v.clone()).unwrap(),
                        reason: "curated".into(),
                    })
                    .collect();
                assessor.answer(
                    &sha,
                    RawAssessment {
                        scores: scores(2, 0.1),
                        figures: findings,
                    },
                );
            }
            cases.push((
                c["name"].as_str().unwrap().to_string(),
                c["expect"].as_str().unwrap().to_string(),
                image,
                sha,
            ));
        }
        for (name, expect, image, sha) in cases {
            let input = AssessInput {
                scene: "s",
                prompt: "Elin and Bjorn",
                figures: &figures,
                style: &[],
                criteria: &criteria(),
                image: &image,
                image_sha256: &sha,
            };
            let a = assess_image(&assessor, &input).unwrap();
            let w = a.warnings.join(" | ");
            match expect.as_str() {
                "clean" => assert!(a.warnings.is_empty(), "{name}: {w}"),
                "warning" => {
                    assert!(w.contains("figure bjorn: not found"), "{name}: {w}");
                    assert!(a.has_missing_figure());
                }
                _ => assert!(w.contains("uncertain"), "{name}: {w}"),
            }
        }
    }

    #[test]
    fn unassessed_criteria_are_not_judged_and_out_of_range_answers_are_refused() {
        let image = png(1, 1, 5);
        let sha = sha256_hex(&image);
        let mut a = ScriptedAssessor::new("v1");
        a.answer(
            &sha,
            RawAssessment {
                scores: vec![CriterionScore {
                    criterion: "text".into(),
                    score: Some(2),
                    uncertainty: 0.9,
                    reason: "r".into(),
                }],
                figures: vec![],
            },
        );
        let c = criteria();
        let input = AssessInput {
            scene: "s",
            prompt: "p",
            figures: &[],
            style: &[],
            criteria: &c,
            image: &image,
            image_sha256: &sha,
        };
        let r = assess_image(&a, &input).unwrap();
        assert_eq!(r.scores.len(), 4);
        assert_eq!(
            r.scores[1].score, None,
            "identity was not assessed, not guessed"
        );
        assert!(r.warnings.iter().any(|w| w.contains("text: uncertain")));
        assert!(r
            .warnings
            .iter()
            .any(|w| w.contains("identity: could not be judged")));

        let mut bad = ScriptedAssessor::new("v2");
        bad.answer(
            &sha,
            RawAssessment {
                scores: scores(3, 0.0),
                figures: vec![],
            },
        );
        assert!(matches!(
            assess_image(&bad, &input),
            Err(AssessError::Invalid(_))
        ));
    }

    #[test]
    fn weights_parse_and_change_the_score() {
        let w = Weights::parse(&["identity=3".into(), "defects=0".into()]).unwrap();
        let mut sc = scores(1, 0.0);
        sc[1].score = Some(2); // identity
        let a = Assessment {
            assessor: AssessorId {
                name: "x".into(),
                version: "1".into(),
            },
            criteria: criteria(),
            scores: sc,
            figures: vec![],
            warnings: vec![],
        };
        // (1*0.5 + 3*1.0 + 1*0.5) / (1+3+1) = 0.8, defects left out.
        assert!((weighted(&a, &w).unwrap() - 0.8).abs() < 1e-9);
        assert!(Weights::parse(&["nope".into()]).is_err());
        assert!(Weights::parse(&["a=-1".into()]).is_err());
    }
}
