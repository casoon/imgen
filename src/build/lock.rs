//! The portable lockfile `imgen.lock` (BLD-001): per scene the fingerprint with its inputs, the
//! provenance, the candidates and the selected output with its hash and check result.
//!
//! The lockfile is meant to be committed. It holds no timestamps, no absolute paths and no
//! credentials (the text is passed through `security::redact` before it is written). Runtime
//! state (jobs, cache index, history) lives in `.imgen/state.json`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::fingerprint::LockInputs;
use super::quality::QualityReport;
use crate::fsguard;
use crate::security::redact;

pub const LOCK_VERSION: u32 = 1;
pub const LOCK_NAME: &str = "imgen.lock";
const MAX_LOCK_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lockfile {
    pub lock_version: u32,
    pub project: String,
    pub scenes: BTreeMap<String, LockEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockEntry {
    /// Fingerprint of the inputs the selected output was generated from.
    pub fingerprint: String,
    /// The selection was approved by a person: it stays until explicitly replaced.
    pub approved: bool,
    /// Candidates of that generation (lowest index first).
    pub candidates: Vec<LockCandidate>,
    pub output: LockOutput,
    pub inputs: LockInputs,
    pub provenance: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockCandidate {
    pub index: u32,
    pub take: u32,
    pub sha256: String,
    pub bytes: u64,
}

/// The selected image as written to the project, with its technical check result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockOutput {
    /// Project-relative path.
    pub path: String,
    pub check: QualityReport,
}

#[derive(Debug, PartialEq)]
pub enum LockError {
    Unreadable(String),
    Invalid(String),
    UnsupportedVersion(u32),
    Write(String),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LockError::Unreadable(m) => write!(f, "cannot read {LOCK_NAME}: {m}"),
            LockError::Invalid(m) => write!(f, "{LOCK_NAME} is invalid: {m}"),
            LockError::UnsupportedVersion(v) => write!(
                f,
                "{LOCK_NAME} has lock_version {v}, supported: {LOCK_VERSION}"
            ),
            LockError::Write(m) => write!(f, "cannot write {LOCK_NAME}: {m}"),
        }
    }
}

impl std::error::Error for LockError {}

impl Lockfile {
    pub fn new(project: &str) -> Self {
        Self {
            lock_version: LOCK_VERSION,
            project: project.to_string(),
            scenes: BTreeMap::new(),
        }
    }

    /// `None` when the project has no lockfile yet.
    pub fn load(root: &Path) -> Result<Option<Self>, LockError> {
        let path = match fsguard::resolve_file(root, LOCK_NAME, MAX_LOCK_BYTES) {
            Ok(p) => p,
            Err(fsguard::PathError::Missing) => return Ok(None),
            Err(e) => return Err(LockError::Unreadable(e.to_string())),
        };
        let bytes = fsguard::read_limited(&path, MAX_LOCK_BYTES)
            .map_err(|e| LockError::Unreadable(e.to_string()))?;
        let v: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| LockError::Invalid(e.to_string()))?;
        if let Some(n) = v.get("lock_version").and_then(|n| n.as_u64()) {
            if n != u64::from(LOCK_VERSION) {
                return Err(LockError::UnsupportedVersion(n as u32));
            }
        }
        serde_json::from_value(v)
            .map(Some)
            .map_err(|e| LockError::Invalid(e.to_string()))
    }

    /// Deterministic text: fixed field order, sorted scene ids, two-space indent, trailing
    /// newline, credentials redacted.
    pub fn to_text(&self) -> String {
        let mut s = serde_json::to_string_pretty(self).expect("lockfile serializes");
        s.push('\n');
        redact(&s)
    }

    pub fn save(&self, root: &Path) -> Result<(), LockError> {
        fsguard::write_atomic(&root.join(LOCK_NAME), self.to_text().as_bytes())
            .map_err(|e| LockError::Write(e.kind().to_string()))
    }
}
