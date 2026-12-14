//! Candidate store and selection (BLD-004). Candidates are content-addressed blobs under
//! `.imgen/candidates/`; the generation fingerprint (what was asked) is kept apart from the
//! selection (which candidate is the scene's image, and whether a person approved it).
//!
//! Identical requests share candidates, so an unchanged scene, or another scene with identical
//! inputs, costs no job. An approved image stays until [`select_candidate`] replaces it.

use std::collections::BTreeMap;

use super::fingerprint::sha256_hex;
use super::lock::{LockCandidate, LockEntry, LockOutput};
use super::plan::{prepare_scene_with, PlanOptions, Prep, Prepared};
use super::quality::MAX_OUTPUT_BYTES;
use super::state::{CandidateRecord, HistoryKind};
use super::{BackendInfo, BuildError, Workspace};
use crate::fsguard::{self};
use crate::models::catalog::Catalog;
use crate::project::Project;
use crate::security::CloudConsent;

/// One candidate of a scene's current inputs, for review.
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateView {
    pub index: u32,
    pub take: u32,
    pub sha256: String,
    pub forced: bool,
    /// This is the image currently selected for the scene.
    pub selected: bool,
}

/// Candidates generated for the scene's current fingerprint, newest take last.
pub fn candidates(ws: &Workspace, p: &Prepared) -> Vec<CandidateView> {
    let selected = ws
        .lock
        .scenes
        .get(&p.scene.id)
        .filter(|l| l.fingerprint == p.fingerprint)
        .map(|l| l.output.check.sha256.clone());
    let mut out: Vec<CandidateView> = ws
        .state()
        .candidates
        .iter()
        .filter(|c| c.fingerprint == p.fingerprint)
        .map(|c| CandidateView {
            index: c.index,
            take: c.take,
            sha256: c.check.sha256.clone(),
            forced: c.forced,
            selected: selected.as_deref() == Some(c.check.sha256.as_str()),
        })
        .collect();
    out.sort_by_key(|c| (c.index, c.take));
    out
}

fn read_blob(ws: &Workspace, rec: &CandidateRecord) -> Result<Vec<u8>, BuildError> {
    let path = fsguard::resolve_file(&ws.root, &rec.blob, MAX_OUTPUT_BYTES).map_err(|e| {
        BuildError::Io(format!(
            "candidate {} is not in the cache: {e}",
            &rec.check.sha256[..12]
        ))
    })?;
    let bytes = fsguard::read_limited(&path, MAX_OUTPUT_BYTES)
        .map_err(|e| BuildError::Io(e.to_string()))?;
    if sha256_hex(&bytes) != rec.check.sha256 {
        return Err(BuildError::Io(format!(
            "candidate {} in the cache is corrupt (hash mismatch)",
            &rec.check.sha256[..12]
        )));
    }
    Ok(bytes)
}

/// The bytes of a cached candidate of this generation, checked against its hash.
pub fn candidate_bytes(
    ws: &Workspace,
    fingerprint: &str,
    sha: &str,
) -> Result<Vec<u8>, BuildError> {
    let rec = ws
        .state()
        .candidate_by_sha(fingerprint, sha)
        .into_iter()
        .next()
        .ok_or_else(|| BuildError::Request(format!("no candidate {sha} in the cache")))?;
    read_blob(ws, rec)
}

/// Write `rec` as the scene's image and record it in the lockfile. Order: register the
/// artifact, write the file atomically, write the lockfile last, so a crash in between leaves a
/// state the next plan converges from.
pub(crate) fn materialize(
    ws: &mut Workspace,
    p: &Prepared,
    rec: &CandidateRecord,
    approved: bool,
    kind: HistoryKind,
    detail: String,
) -> Result<(), BuildError> {
    let bytes = read_blob(ws, rec)?;
    let previous = ws
        .lock
        .scenes
        .get(&p.scene.id)
        .map(|l| l.output.check.sha256.clone());
    let scene = p.scene.id.clone();
    let out_path = p.output_path.clone();
    let sha = rec.check.sha256.clone();
    ws.commit(|s| {
        s.artifacts.insert(out_path.clone());
        s.log(kind, &scene, Some(&sha), previous.as_deref(), detail);
    })?;
    let parent = out_path.rsplit_once('/').map_or("", |(d, _)| d);
    if !parent.is_empty() {
        fsguard::ensure_dir(&ws.root, parent).map_err(|e| BuildError::Io(e.to_string()))?;
    }
    fsguard::write_atomic(&ws.root.join(&out_path), &bytes)
        .map_err(|e| BuildError::Io(format!("cannot write {out_path}: {}", e.kind())))?;

    let mut by_index: BTreeMap<u32, LockCandidate> = BTreeMap::new();
    if let Some(old) = ws
        .lock
        .scenes
        .get(&scene)
        .filter(|l| l.fingerprint == p.fingerprint)
    {
        for c in &old.candidates {
            by_index.insert(c.index, c.clone());
        }
    }
    for i in 0..p.variants {
        let c = if i == rec.index {
            Some(rec)
        } else {
            ws.state().candidate(&p.fingerprint, i)
        };
        if let Some(c) = c {
            by_index.insert(
                i,
                LockCandidate {
                    index: i,
                    take: c.take,
                    sha256: c.check.sha256.clone(),
                    bytes: c.check.bytes,
                },
            );
        }
    }
    ws.lock.scenes.insert(
        scene,
        LockEntry {
            fingerprint: p.fingerprint.clone(),
            approved,
            candidates: by_index.into_values().collect(),
            output: LockOutput {
                path: out_path,
                check: rec.check.clone(),
            },
            inputs: p.inputs.clone(),
            provenance: p.provenance.clone(),
        },
    );
    ws.save_lock()
}

/// Make a candidate of the scene's current inputs the scene's image, replacing the selection
/// (also an approved one). `sha` is a prefix of the candidate's SHA-256. With `approve` the
/// choice is marked approved and stays until the next explicit selection.
pub fn select_candidate(
    ws: &mut Workspace,
    project: &Project,
    catalog: &Catalog,
    info: &BackendInfo,
    scene_id: &str,
    sha: &str,
    approve: bool,
) -> Result<String, BuildError> {
    select_candidate_with(
        ws,
        project,
        catalog,
        info,
        &PlanOptions::default(),
        scene_id,
        sha,
        approve,
    )
}

/// The scene prepared with the options of the run (routing may depend on them), or why it
/// cannot be.
pub fn prepare_one(
    project: &Project,
    catalog: &Catalog,
    info: &BackendInfo,
    opts: &PlanOptions,
    scene_id: &str,
) -> Result<Box<Prepared>, BuildError> {
    let i = project
        .manifest
        .scenes
        .iter()
        .position(|s| s.id.value == scene_id)
        .ok_or_else(|| BuildError::Request(format!("unknown scene {scene_id}")))?;
    // Selecting and reviewing need no backend consent; only report problems of the scene itself.
    match prepare_scene_with(
        project,
        catalog,
        info,
        CloudConsent::ProjectApproved,
        opts,
        i,
    ) {
        Prep::Ready(p) => Ok(p),
        Prep::Blocked { reasons, .. } => Err(BuildError::Request(format!(
            "scene {scene_id} is blocked: {}",
            reasons.join("; ")
        ))),
    }
}

/// The candidate of the scene's current inputs whose SHA-256 starts with `sha`.
pub fn resolve_candidate(
    ws: &Workspace,
    p: &Prepared,
    scene_id: &str,
    sha: &str,
) -> Result<CandidateRecord, BuildError> {
    let mut matches: Vec<&CandidateRecord> = ws.state().candidate_by_sha(&p.fingerprint, sha);
    matches.sort_by_key(|c| (c.check.sha256.clone(), std::cmp::Reverse(c.take)));
    matches.dedup_by_key(|c| c.check.sha256.clone());
    match matches.as_slice() {
        [] => Err(BuildError::Request(format!(
            "no candidate {sha} for the current inputs of scene {scene_id}"
        ))),
        [one] => Ok((*one).clone()),
        _ => Err(BuildError::Request(format!(
            "candidate prefix {sha} is ambiguous; use more characters"
        ))),
    }
}

/// Like [`select_candidate`], with the plan options of the run. Returns the full SHA-256 of the
/// candidate that is now the scene's image.
#[allow(clippy::too_many_arguments)]
pub fn select_candidate_with(
    ws: &mut Workspace,
    project: &Project,
    catalog: &Catalog,
    info: &BackendInfo,
    opts: &PlanOptions,
    scene_id: &str,
    sha: &str,
    approve: bool,
) -> Result<String, BuildError> {
    let p = prepare_one(project, catalog, info, opts, scene_id)?;
    let rec = resolve_candidate(ws, &p, scene_id, sha)?;
    let (kind, detail) = if approve {
        (
            HistoryKind::Approved,
            format!("approved candidate {} (take {})", rec.index, rec.take),
        )
    } else {
        (
            HistoryKind::Selected,
            format!("selected candidate {} (take {})", rec.index, rec.take),
        )
    };
    materialize(ws, &p, &rec, approve, kind, detail)?;
    Ok(rec.check.sha256)
}

/// Approve or release the approval of the scene's current image without changing it.
pub fn set_approved(ws: &mut Workspace, scene_id: &str, approved: bool) -> Result<(), BuildError> {
    let Some(entry) = ws.lock.scenes.get_mut(scene_id) else {
        return Err(BuildError::Request(format!(
            "scene {scene_id} has no built image to approve"
        )));
    };
    entry.approved = approved;
    let sha = entry.output.check.sha256.clone();
    let kind = if approved {
        HistoryKind::Approved
    } else {
        HistoryKind::Unapproved
    };
    ws.commit(|s| s.log(kind, scene_id, Some(&sha), None, "approval changed"))?;
    ws.save_lock()
}
