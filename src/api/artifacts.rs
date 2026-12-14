use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{Error, ErrorKind};
use crate::build::quality::MAX_OUTPUT_BYTES;
use crate::build::Workspace;
use crate::fsguard::{self, PathError};
use crate::project::Project;

/// A built image that the project's lockfile knows.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Artifact {
    pub scene: String,
    /// Project-relative path, `/`-separated.
    pub path: String,
    pub sha256: String,
    pub approved: bool,
}

fn open(project: &Path) -> Result<Workspace, Error> {
    let project = Project::load(project).map_err(anyhow::Error::from)?;
    Ok(Workspace::peek(&project).map_err(anyhow::Error::from)?)
}

/// The selected output of every built scene. Only what the lockfile registered is listed.
pub fn artifacts(project: &Path) -> Result<Vec<Artifact>, Error> {
    let ws = open(project)?;
    Ok(ws
        .lock
        .scenes
        .iter()
        .map(|(scene, l)| Artifact {
            scene: scene.clone(),
            path: l.output.path.clone(),
            sha256: l.output.check.sha256.clone(),
            approved: l.approved,
        })
        .collect())
}

/// The file of a registered artifact. `rel` must be exactly the path of a listed artifact: a
/// path that is not registered, uses `..`, is absolute or reaches the file through a symbolic
/// link is refused (`NotFound` for unregistered paths, `InvalidRequest` for malformed ones).
pub fn artifact_file(project: &Path, rel: &str) -> Result<PathBuf, Error> {
    fsguard::validate_relative(rel).map_err(|e| {
        Error::new(
            ErrorKind::InvalidRequest,
            format!("invalid artifact path: {e}"),
        )
    })?;
    let ws = open(project)?;
    if !ws.lock.scenes.values().any(|l| l.output.path == rel) {
        return Err(Error::new(ErrorKind::NotFound, "no such artifact"));
    }
    fsguard::resolve_file(&ws.root, rel, MAX_OUTPUT_BYTES).map_err(|e| match e {
        PathError::Missing => Error::new(ErrorKind::NotFound, "the artifact file is missing"),
        e => Error::new(
            ErrorKind::InvalidRequest,
            format!("artifact not served: {e}"),
        ),
    })
}
