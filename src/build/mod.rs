//! Build engine (BLD-001..BLD-004, JOB-001, QLT-001): fingerprints and the lockfile, a plan
//! without side effects, apply with transactional state, a content-addressed candidate store,
//! a resumable job queue and technical output validation.
//!
//! This is the application layer: no CLI parsing, no printing. `imgen plan`, `apply`, `generate`
//! and `status` (`project::build_cmd`) call these functions.

// Selecting and approving candidates, cleaning and cancelling have no command yet.
#![allow(dead_code)]

pub mod apply;
pub mod cache;
pub mod export;
pub mod fingerprint;
pub mod lock;
pub mod plan;
pub mod quality;
pub mod review;
pub mod state;

use std::fmt;
use std::path::PathBuf;

use crate::backend::{ImageBackend, Locality};
use crate::fsguard::{ArtifactRegistry, CleanupError};
use crate::project::Project;
use lock::{LockError, Lockfile};
use state::{HistoryKind, JobState, State, StateError, Store};

/// Who runs the jobs; part of the fingerprint (name, version) and of the egress check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendInfo {
    pub name: String,
    pub version: String,
    pub locality: Locality,
    /// The user agreed that outputs may be smaller than requested (same aspect ratio).
    pub may_adjust_size: bool,
}

impl BackendInfo {
    pub fn of<B: ImageBackend>(b: &B) -> Self {
        Self {
            name: b.name().to_string(),
            version: b.version().to_string(),
            locality: b.locality(),
            may_adjust_size: b.may_adjust_size(),
        }
    }
}

#[derive(Debug)]
pub enum BuildError {
    State(StateError),
    Lock(LockError),
    Cleanup(CleanupError),
    /// The plan was made from inputs that have changed since.
    StalePlan {
        planned: String,
        current: String,
    },
    Io(String),
    /// A request the build cannot serve (unknown scene, ambiguous candidate, ...).
    Request(String),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::State(e) => e.fmt(f),
            BuildError::Lock(e) => e.fmt(f),
            BuildError::Cleanup(e) => e.fmt(f),
            BuildError::StalePlan { planned, current } => write!(
                f,
                "the plan is stale: it was made for {}, the project is now at {}; run plan again",
                &planned[..12.min(planned.len())],
                &current[..12.min(current.len())]
            ),
            BuildError::Io(m) | BuildError::Request(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for BuildError {}

impl From<StateError> for BuildError {
    fn from(e: StateError) -> Self {
        BuildError::State(e)
    }
}
impl From<LockError> for BuildError {
    fn from(e: LockError) -> Self {
        BuildError::Lock(e)
    }
}
impl From<CleanupError> for BuildError {
    fn from(e: CleanupError) -> Self {
        BuildError::Cleanup(e)
    }
}

/// A project's lockfile and runtime state. `open` takes the project lock for writing, `peek`
/// reads without a lock and without touching the disk.
#[derive(Debug)]
pub struct Workspace {
    pub root: PathBuf,
    pub lock: Lockfile,
    store: Store,
}

impl Workspace {
    pub fn open(project: &Project) -> Result<Self, BuildError> {
        let store = Store::open(&project.root)?;
        Self::with_store(project, store)
    }

    pub fn peek(project: &Project) -> Result<Self, BuildError> {
        let store = Store::peek(&project.root)?;
        Self::with_store(project, store)
    }

    fn with_store(project: &Project, store: Store) -> Result<Self, BuildError> {
        let lock = Lockfile::load(&project.root)?
            .unwrap_or_else(|| Lockfile::new(&project.manifest.project.id.value));
        Ok(Self {
            root: project.root.clone(),
            lock,
            store,
        })
    }

    pub fn state(&self) -> &State {
        self.store.state()
    }

    pub fn commit<R>(&mut self, f: impl FnOnce(&mut State) -> R) -> Result<R, BuildError> {
        Ok(self.store.transaction(f)?)
    }

    pub fn save_lock(&self) -> Result<(), BuildError> {
        Ok(self.lock.save(&self.root)?)
    }

    /// The persisted artifact registry of this project.
    pub fn registry(&self) -> Result<ArtifactRegistry, BuildError> {
        Ok(ArtifactRegistry::with_entries(
            &self.root,
            self.state().artifacts.iter().cloned(),
        )?)
    }

    /// Delete registered artifacts. Anything not registered is refused and left alone.
    pub fn clean(&mut self, rels: &[String]) -> Result<usize, BuildError> {
        let mut reg = self.registry()?;
        let mut removed = Vec::new();
        for rel in rels {
            if reg.remove(rel)? {
                removed.push(rel.clone());
            }
        }
        let n = removed.len();
        self.commit(|s| {
            for rel in &removed {
                s.artifacts.remove(rel);
                s.log(HistoryKind::Cleaned, "", None, None, rel.clone());
            }
        })?;
        Ok(n)
    }

    /// Jobs that are not finished, oldest first.
    pub fn open_jobs(&self) -> Vec<&state::JobRecord> {
        self.state()
            .jobs
            .iter()
            .filter(|j| matches!(j.state, JobState::Queued | JobState::Running))
            .collect()
    }

    /// Mark every queued or running job as cancelled (the backend contract has no remote cancel;
    /// an external job may still finish on the provider side).
    pub fn cancel_pending(&mut self) -> Result<usize, BuildError> {
        let keys: Vec<String> = self.open_jobs().iter().map(|j| j.key.clone()).collect();
        self.commit(|s| {
            for k in &keys {
                if let Some(j) = s.job_mut(k) {
                    j.state = JobState::Cancelled;
                    let scene = j.scene.clone();
                    s.log(
                        HistoryKind::Cancelled,
                        &scene,
                        None,
                        None,
                        format!("job {}", &k[..12]),
                    );
                }
            }
        })?;
        Ok(keys.len())
    }

    /// Explicitly allow another round of attempts for a failed job (also for an unclear one:
    /// the caller accepts that an external provider may charge twice).
    pub fn retry_job(&mut self, key: &str) -> Result<(), BuildError> {
        if self.state().job(key).is_none() {
            return Err(BuildError::Request(format!("unknown job {key}")));
        }
        self.commit(|s| {
            if let Some(j) = s.job_mut(key) {
                j.state = JobState::Queued;
                j.attempts = 0;
                j.unclear = false;
                j.error = None;
            }
        })
    }
}

pub fn blob_rel(sha256: &str, ext: &str) -> String {
    format!(
        "{}/candidates/{}/{sha256}.{ext}",
        state::STATE_DIR,
        &sha256[..2]
    )
}

pub fn quarantine_rel(sha256: &str) -> String {
    format!("{}/quarantine/{sha256}.bad", state::STATE_DIR)
}

#[cfg(test)]
mod tests;
