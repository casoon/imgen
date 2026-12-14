//! Runtime state of a project (BLD-003, JOB-001, BLD-004): candidate index, job queue,
//! registered artifacts and the history of selections.
//!
//! The state is one JSON file, `.imgen/state.json`. A change is a [`Store::transaction`]: the
//! closure edits a copy, the copy is written to a temporary file and renamed over the state, and
//! only then does it replace the in-memory state. A crash or a failed write leaves the previous
//! state untouched. An advisory lock on `.imgen/state.lock` keeps a second process out; the
//! operating system releases it when the holder dies, so a crash never leaves a stale lock.
//!
//! Why not SQLite: `rusqlite` needs its `bundled` feature to build without a system library,
//! which compiles C code for every release target, for a state of a few hundred small records
//! with a single writer. If concurrent writers appear (HTTP API, API-002), this module is the
//! one place to swap.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::quality::QualityReport;
use crate::fsguard::{self, PathError};
use crate::security::redact;

pub const STATE_DIR: &str = ".imgen";
const STATE_FILE: &str = "state.json";
const GUARD_FILE: &str = "state.lock";
const STATE_VERSION: u32 = 1;
const MAX_STATE_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub enum StateError {
    /// Another process holds the project.
    Busy,
    ReadOnly,
    Invalid(String),
    UnsupportedVersion(u32),
    Io(String),
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StateError::Busy => f.write_str("another imgen process is using this project"),
            StateError::ReadOnly => f.write_str("the project state was opened read-only"),
            StateError::Invalid(m) => write!(f, "state file is invalid: {m}"),
            StateError::UnsupportedVersion(v) => {
                write!(
                    f,
                    "state_version {v} is not supported (supported: {STATE_VERSION})"
                )
            }
            StateError::Io(m) => write!(f, "state I/O error: {m}"),
        }
    }
}

impl std::error::Error for StateError {}

impl From<PathError> for StateError {
    fn from(e: PathError) -> Self {
        StateError::Io(e.to_string())
    }
}

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

/// One generation of one candidate. The key is `candidate_key(fingerprint, index, take)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRecord {
    pub key: String,
    pub fingerprint: String,
    pub index: u32,
    pub take: u32,
    /// The scene that asked for it first (for display; the job is keyed by content).
    pub scene: String,
    pub state: JobState,
    pub attempts: u32,
    /// The request was (or may have been) sent to the backend.
    pub submit_started: bool,
    pub provider_job_id: Option<String>,
    pub poll_hint: Option<String>,
    pub output_url: Option<String>,
    /// The provider state cannot be determined; an external job is not repeated blindly.
    pub unclear: bool,
    pub error: Option<String>,
}

/// A generated image in the content-addressed candidate store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateRecord {
    pub key: String,
    pub fingerprint: String,
    pub index: u32,
    pub take: u32,
    /// Created by a forced regeneration.
    pub forced: bool,
    /// Project-relative path of the blob.
    pub blob: String,
    pub check: QualityReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryKind {
    Generated,
    Forced,
    Built,
    Selected,
    Approved,
    Unapproved,
    Quarantined,
    Resumed,
    Cancelled,
    Superseded,
    Cleaned,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryEvent {
    pub seq: u64,
    /// Unix seconds; only in the state, never in the lockfile.
    pub at: u64,
    pub kind: HistoryKind,
    pub scene: String,
    /// SHA-256 of the image concerned.
    pub candidate: Option<String>,
    /// SHA-256 of the image it replaced.
    pub previous: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub state_version: u32,
    pub next_seq: u64,
    pub candidates: Vec<CandidateRecord>,
    pub jobs: Vec<JobRecord>,
    /// Project-relative paths imgen created; cleanup is limited to these.
    pub artifacts: BTreeSet<String>,
    pub history: Vec<HistoryEvent>,
}

impl State {
    pub fn job(&self, key: &str) -> Option<&JobRecord> {
        self.jobs.iter().find(|j| j.key == key)
    }

    pub fn job_mut(&mut self, key: &str) -> Option<&mut JobRecord> {
        self.jobs.iter_mut().find(|j| j.key == key)
    }

    /// The newest candidate for this generation and index.
    pub fn candidate(&self, fingerprint: &str, index: u32) -> Option<&CandidateRecord> {
        self.candidates
            .iter()
            .filter(|c| c.fingerprint == fingerprint && c.index == index)
            .max_by_key(|c| c.take)
    }

    pub fn candidate_by_sha(&self, fingerprint: &str, sha: &str) -> Vec<&CandidateRecord> {
        self.candidates
            .iter()
            .filter(|c| c.fingerprint == fingerprint && c.check.sha256.starts_with(sha))
            .collect()
    }

    /// Highest take used for this generation and index, by candidates or jobs.
    pub fn latest_take(&self, fingerprint: &str, index: u32) -> Option<u32> {
        let c = self
            .candidates
            .iter()
            .filter(|c| c.fingerprint == fingerprint && c.index == index)
            .map(|c| c.take);
        let j = self
            .jobs
            .iter()
            .filter(|j| j.fingerprint == fingerprint && j.index == index)
            .map(|j| j.take);
        c.chain(j).max()
    }

    pub fn log(
        &mut self,
        kind: HistoryKind,
        scene: &str,
        candidate: Option<&str>,
        previous: Option<&str>,
        detail: impl Into<String>,
    ) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.history.push(HistoryEvent {
            seq,
            at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            kind,
            scene: scene.to_string(),
            candidate: candidate.map(str::to_string),
            previous: previous.map(str::to_string),
            detail: redact(&detail.into()),
        });
    }
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Store {
    dir: PathBuf,
    state: State,
    /// Held while the store is writable; dropping the store releases the lock.
    guard: Option<File>,
}

impl Drop for Store {
    fn drop(&mut self) {
        // Unlock explicitly instead of relying on the close: a child process forked elsewhere in
        // this process (a worker, `sysctl`, `nvidia-smi`) shares the open file description until
        // it execs, and with it the lock, so a plain close can leave the project `Busy` for a
        // moment.
        if let Some(guard) = &self.guard {
            let _ = guard.unlock();
        }
    }
}

fn read_state(dir: &Path) -> Result<State, StateError> {
    let path = match fsguard::resolve_file(dir, STATE_FILE, MAX_STATE_BYTES) {
        Ok(p) => p,
        Err(PathError::Missing) => {
            return Ok(State {
                state_version: STATE_VERSION,
                ..State::default()
            })
        }
        Err(e) => return Err(e.into()),
    };
    let bytes = fsguard::read_limited(&path, MAX_STATE_BYTES)?;
    let v: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| StateError::Invalid(e.to_string()))?;
    if let Some(n) = v.get("state_version").and_then(|n| n.as_u64()) {
        if n != u64::from(STATE_VERSION) {
            return Err(StateError::UnsupportedVersion(n as u32));
        }
    }
    serde_json::from_value(v).map_err(|e| StateError::Invalid(e.to_string()))
}

impl Store {
    /// Open for writing and take the project lock. Creates `.imgen/`.
    pub fn open(root: &Path) -> Result<Self, StateError> {
        let dir = fsguard::ensure_dir(root, STATE_DIR)?;
        let guard = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(GUARD_FILE))
            .map_err(|e| StateError::Io(e.kind().to_string()))?;
        match guard.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(StateError::Busy),
            Err(TryLockError::Error(e)) => return Err(StateError::Io(e.kind().to_string())),
        }
        let state = read_state(&dir)?;
        Ok(Self {
            dir,
            state,
            guard: Some(guard),
        })
    }

    /// Read-only view without a lock and without touching the disk (for `plan`).
    pub fn peek(root: &Path) -> Result<Self, StateError> {
        let dir = root.join(STATE_DIR);
        let state = match fs::symlink_metadata(&dir) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                return Err(StateError::Io(format!("{STATE_DIR} is not a directory")))
            }
            Ok(_) => read_state(&dir)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State {
                state_version: STATE_VERSION,
                ..State::default()
            },
            Err(e) => return Err(StateError::Io(e.kind().to_string())),
        };
        Ok(Self {
            dir,
            state,
            guard: None,
        })
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn is_writable(&self) -> bool {
        self.guard.is_some()
    }

    /// Apply `f` to a copy of the state and commit it atomically. If the write fails the
    /// in-memory state is unchanged and the error is returned.
    pub fn transaction<R>(&mut self, f: impl FnOnce(&mut State) -> R) -> Result<R, StateError> {
        if self.guard.is_none() {
            return Err(StateError::ReadOnly);
        }
        let mut next = self.state.clone();
        let result = f(&mut next);
        next.state_version = STATE_VERSION;
        let mut text = serde_json::to_string_pretty(&next).expect("state serializes");
        text.push('\n');
        fsguard::write_atomic(&self.dir.join(STATE_FILE), redact(&text).as_bytes())
            .map_err(|e| StateError::Io(e.kind().to_string()))?;
        self.state = next;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::testutil::TempDir;

    #[test]
    fn transactions_persist_and_reload() {
        let t = TempDir::new();
        let mut s = Store::open(t.path()).unwrap();
        s.transaction(|st| st.log(HistoryKind::Built, "a", None, None, "x"))
            .unwrap();
        drop(s);
        let s = Store::open(t.path()).unwrap();
        assert_eq!(s.state().history.len(), 1);
        assert_eq!(s.state().history[0].seq, 0);
    }

    #[test]
    fn second_writer_is_refused_and_peek_never_writes() {
        let t = TempDir::new();
        let _a = Store::open(t.path()).unwrap();
        assert_eq!(Store::open(t.path()).unwrap_err(), StateError::Busy);
        let mut p = Store::peek(t.path()).unwrap();
        assert_eq!(p.transaction(|_| ()).unwrap_err(), StateError::ReadOnly);

        let fresh = TempDir::new();
        let p = Store::peek(fresh.path()).unwrap();
        assert!(p.state().jobs.is_empty());
        assert!(
            !fresh.path().join(STATE_DIR).exists(),
            "peek has no side effects"
        );
    }

    #[test]
    fn failed_write_leaves_the_previous_state() {
        let t = TempDir::new();
        let mut s = Store::open(t.path()).unwrap();
        s.transaction(|st| st.log(HistoryKind::Built, "a", None, None, "one"))
            .unwrap();
        // Make the state file unwritable: a directory is in the way of the rename.
        let file = t.path().join(STATE_DIR).join(STATE_FILE);
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        let err = s.transaction(|st| st.log(HistoryKind::Built, "a", None, None, "two"));
        assert!(err.is_err());
        assert_eq!(s.state().history.len(), 1, "memory is unchanged");
    }

    #[test]
    fn corrupt_and_future_state_files_are_rejected() {
        let t = TempDir::new();
        let dir = t.path().join(STATE_DIR);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(STATE_FILE), b"{ nope").unwrap();
        assert!(matches!(Store::peek(t.path()), Err(StateError::Invalid(_))));
        fs::write(dir.join(STATE_FILE), br#"{"state_version": 9}"#).unwrap();
        assert_eq!(
            Store::peek(t.path()).unwrap_err(),
            StateError::UnsupportedVersion(9)
        );
    }
}
