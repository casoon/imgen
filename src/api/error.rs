use std::fmt;

use serde::Serialize;

use crate::backend::BackendError;
use crate::build::BuildError;
use crate::models::catalog::CatalogError;
use crate::project::manifest::ProjectErrors;
use crate::security::redact;

/// What went wrong, in a form a program can branch on. [`ErrorKind::code`] is the stable
/// spelling used by the HTTP API and the MCP tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// The request itself is wrong: an unknown scene, a missing or malformed parameter.
    InvalidRequest,
    /// A project, job or artifact that does not exist (or is not registered).
    NotFound,
    /// The manifest is invalid or unreadable.
    Project,
    /// The model catalog is invalid, missing or lacks the model.
    Catalog,
    /// The work would send data to a cloud provider that nobody approved. Nothing was sent.
    CloudNotAllowed,
    /// The backend failed or refused (unsupported feature, resource limit, provider error).
    Backend,
    /// The plan no longer matches the project; plan again.
    StalePlan,
    /// A run for the same project is already going.
    Busy,
    /// Everything else (I/O, state files, bugs).
    Internal,
}

impl ErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            ErrorKind::InvalidRequest => "invalid_request",
            ErrorKind::NotFound => "not_found",
            ErrorKind::Project => "project_invalid",
            ErrorKind::Catalog => "catalog_invalid",
            ErrorKind::CloudNotAllowed => "cloud_not_allowed",
            ErrorKind::Backend => "backend_error",
            ErrorKind::StalePlan => "stale_plan",
            ErrorKind::Busy => "busy",
            ErrorKind::Internal => "internal_error",
        }
    }
}

/// The error of every function in [`crate::api`]. The message is redacted: it never contains a
/// credential, even when the provider echoed one.
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl AsRef<str>) -> Self {
        Self {
            kind,
            message: redact(message.as_ref()),
        }
    }

    /// `{"code": ..., "message": ...}`, the error body of the servers.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "code": self.kind.code(), "message": self.message })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        let kind = e
            .chain()
            .find_map(|c| {
                if c.is::<ProjectErrors>() {
                    Some(ErrorKind::Project)
                } else if c.is::<CatalogError>() {
                    Some(ErrorKind::Catalog)
                } else if let Some(b) = c.downcast_ref::<BuildError>() {
                    Some(match b {
                        BuildError::StalePlan { .. } => ErrorKind::StalePlan,
                        BuildError::Request(_) => ErrorKind::InvalidRequest,
                        _ => ErrorKind::Internal,
                    })
                } else {
                    c.downcast_ref::<BackendError>().map(|b| match b {
                        BackendError::EgressDenied(_) => ErrorKind::CloudNotAllowed,
                        _ => ErrorKind::Backend,
                    })
                }
            })
            .unwrap_or(ErrorKind::Internal);
        Error::new(kind, format!("{e:#}"))
    }
}
