//! Declarative projects (PRJ-001..PRJ-004): manifest, visual resources, scene and profile
//! resolution, and the reference composer.

pub mod build_cmd;
#[cfg(feature = "cli")]
pub mod cmd;
pub mod compose;
#[cfg(feature = "cli")]
pub mod export_cmd;
pub mod manifest;
pub mod resolve;
#[cfg(feature = "cli")]
pub mod review_cmd;

use std::path::{Path, PathBuf};

use crate::fsguard::{self, MAX_MANIFEST_BYTES, MAX_REFERENCE_BYTES};
use manifest::{Asset, Id, Manifest, ProjectError, ProjectErrors};

pub const MANIFEST_NAME: &str = "imgen.yaml";

/// Model of the example project and of the single-prompt CLI.
pub const DEFAULT_MODEL: &str = "black-forest-labs/flux-1.1-pro";

/// A loaded, structurally valid project. Paths in the manifest are relative to `root`.
#[derive(Debug)]
pub struct Project {
    pub root: PathBuf,
    /// Manifest path as shown in error messages.
    pub file: String,
    pub manifest: Manifest,
}

impl Project {
    /// `path` is the manifest file or a project directory containing `imgen.yaml`.
    pub fn load(path: &Path) -> Result<Self, ProjectErrors> {
        let file = path.display().to_string();
        let fail = |message: String| {
            ProjectErrors(vec![ProjectError {
                file: file.clone(),
                line: None,
                column: None,
                path: String::new(),
                message,
            }])
        };
        let manifest_path = if path.is_dir() {
            path.join(MANIFEST_NAME)
        } else {
            path.to_path_buf()
        };
        let root = manifest_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf();
        let name = manifest_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| fail("invalid manifest path".into()))?;
        let file = manifest_path.display().to_string();
        let checked = fsguard::resolve_file(&root, name, MAX_MANIFEST_BYTES).map_err(|e| {
            ProjectErrors(vec![ProjectError {
                file: file.clone(),
                line: None,
                column: None,
                path: String::new(),
                message: format!("cannot use manifest: {e}"),
            }])
        })?;
        let bytes = fsguard::read_limited(&checked, MAX_MANIFEST_BYTES)
            .map_err(|e| fail(format!("cannot read manifest: {e}")))?;
        let text = String::from_utf8(bytes).map_err(|_| fail("manifest is not UTF-8".into()))?;
        let manifest = manifest::parse(&text, &file)?;
        Ok(Self {
            root,
            file,
            manifest,
        })
    }

    pub fn asset(&self, id: &str) -> Option<&Asset> {
        self.manifest.assets.iter().find(|a| a.id.value == id)
    }

    fn error_at(&self, id: &Id, path: String, message: String) -> ProjectError {
        ProjectError {
            file: self.file.clone(),
            line: Some(id.referenced.line()),
            column: Some(id.referenced.column()),
            path,
            message,
        }
    }

    /// Every reference image must exist as a regular file inside the project (no symlinks) and
    /// stay below the size limit. Runs before generation.
    pub fn check_files(&self) -> Vec<ProjectError> {
        let mut out = Vec::new();
        for (i, a) in self.manifest.assets.iter().enumerate() {
            let lists = std::iter::once((format!("assets[{i}].references"), &a.references)).chain(
                a.variants.iter().enumerate().map(|(j, v)| {
                    (
                        format!("assets[{i}].variants[{j}].references"),
                        &v.references,
                    )
                }),
            );
            for (base, refs) in lists {
                for (k, r) in refs.iter().enumerate() {
                    if let Err(e) =
                        fsguard::resolve_file(&self.root, &r.path.value, MAX_REFERENCE_BYTES)
                    {
                        out.push(self.error_at(
                            &r.path,
                            format!("{base}[{k}].path"),
                            format!("reference {:?}: {e}", r.path.value),
                        ));
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
pub mod testutil {
    use std::path::PathBuf;

    pub fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures/project")
            .join(name)
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::fixture;
    use super::*;

    fn errors(name: &str) -> Vec<ProjectError> {
        Project::load(&fixture("invalid").join(name)).unwrap_err().0
    }

    #[test]
    fn valid_fixture_loads_and_resources_are_shared_between_scenes() {
        let p = Project::load(&fixture("valid")).unwrap();
        assert_eq!(p.manifest.assets.len(), 5);
        assert!(p.check_files().is_empty());
        let users = |id: &str| {
            p.manifest
                .scenes
                .iter()
                .filter(|s| s.assets.iter().any(|a| a.value == id))
                .count()
        };
        assert_eq!(users("elin"), 3, "one resource, several scenes");
        assert_eq!(p.manifest.assets[0].variants[0].id.value, "winter");
        // A manifest file path works like its directory.
        assert!(Project::load(&fixture("valid").join("imgen.yaml")).is_ok());
    }

    #[test]
    fn unknown_fields_are_located() {
        let e = &errors("unknown-field.yaml")[0];
        assert!(e.message.contains("colour"), "{e}");
        assert_eq!(e.line, Some(4), "{e}");
        assert!(e.to_string().contains("unknown-field.yaml:4"), "{e}");
    }

    #[test]
    fn duplicate_ids_are_located_with_path() {
        let e = &errors("duplicate-id.yaml")[0];
        assert_eq!(e.path, "assets[1].id");
        assert_eq!(e.line, Some(8));
        assert!(e.message.contains("duplicate asset id \"elin\""), "{e}");
        assert!(e.message.contains("first defined at line 5"), "{e}");
    }

    #[test]
    fn schema_version_is_checked_explicitly_and_first() {
        let e = &errors("future-version.yaml")[0];
        assert_eq!(e.path, "schema_version");
        assert_eq!(e.line, Some(1));
        assert!(e.message.contains("unsupported schema_version 2"), "{e}");
        assert!(e.message.contains("supported: 1"), "{e}");
        assert!(errors("no-version.yaml")[0]
            .message
            .contains("missing schema_version"));
    }

    #[test]
    fn missing_references_are_all_reported() {
        let es = errors("missing-reference.yaml");
        let paths: Vec<&str> = es.iter().map(|e| e.path.as_str()).collect();
        assert!(paths.contains(&"assets[0].uses[0]"), "{paths:?}");
        assert!(paths.contains(&"scenes[0].assets[1]"), "{paths:?}");
        assert!(paths.contains(&"scenes[0].profile"), "{paths:?}");
        assert!(es.iter().all(|e| e.line.is_some()));
    }

    #[test]
    fn cycles_are_detected() {
        let es = errors("cycle.yaml");
        assert_eq!(es.len(), 1);
        assert!(es[0].message.contains("a -> b -> c -> a"), "{}", es[0]);
        assert!(es[0].line.is_some());
    }

    #[test]
    fn traversal_and_absolute_paths_are_rejected_at_load() {
        let es = errors("traversal.yaml");
        let paths: Vec<&str> = es.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "assets[0].references[0].path",
                "assets[0].references[1].path",
                "assets[0].references[2].path",
                "outputs[0].dir"
            ]
        );
    }

    #[test]
    fn missing_and_oversized_reference_files_are_reported_before_generation() {
        let mut p = Project::load(&fixture("valid")).unwrap();
        p.manifest.assets[0].references[0].path.value = "refs/gone.png".into();
        let es = p.check_files();
        assert_eq!(es.len(), 1);
        assert_eq!(es[0].path, "assets[0].references[0].path");
        assert!(es[0].message.contains("file not found"), "{}", es[0]);
    }

    #[test]
    fn shell_metacharacters_in_manifest_values_are_plain_data() {
        let p = Project::load(&fixture("shell-meta")).unwrap();
        assert!(p.manifest.scenes[0].prompt.contains("touch pwned"));
        assert!(
            p.check_files().is_empty(),
            "odd file name resolves as a file"
        );
        assert!(!fixture("shell-meta").join("pwned").exists());
    }

    #[test]
    fn oversized_manifest_is_rejected_before_parsing() {
        let big = format!("schema_version: 1\n# {}\n", "x".repeat(2 * 1024 * 1024));
        let e = manifest::parse(&big, "big.yaml").unwrap_err();
        assert!(e.0[0].message.contains("larger than"));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_manifest_and_reference_are_rejected() {
        use crate::models::testutil::TempDir;
        let t = TempDir::new();
        let real = fixture("valid");
        std::os::unix::fs::symlink(real.join("imgen.yaml"), t.path().join("imgen.yaml")).unwrap();
        let e = Project::load(t.path()).unwrap_err();
        assert!(e.to_string().contains("symbolic links"), "{e}");

        let mut p = Project::load(&real).unwrap();
        p.root = t.path().to_path_buf();
        std::os::unix::fs::symlink(real.join("refs"), t.path().join("refs")).unwrap();
        assert!(p
            .check_files()
            .iter()
            .all(|e| e.message.contains("symbolic")));
        assert!(!p.check_files().is_empty());
    }
}

#[cfg(test)]
mod schema_tests {
    /// The schema file stays in step with the document model: same top-level fields, closed
    /// objects, same schema version.
    #[test]
    fn schema_matches_the_document_model() {
        let text = include_str!("../../schema/project.schema.json");
        let v: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            v["properties"]["schema_version"]["const"],
            super::manifest::SCHEMA_VERSION
        );
        let mut keys: Vec<&str> = v["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "assets",
                "backend",
                "defaults",
                "outputs",
                "profiles",
                "project",
                "routing",
                "scenes",
                "schema_version"
            ]
        );
        assert_eq!(v["additionalProperties"], false);
        let closed = text.matches("\"additionalProperties\": false").count();
        let objects = text.matches("\"type\": \"object\"").count();
        // Every object except the open `variants` map in scenes is closed.
        assert_eq!(closed + 1, objects);
    }
}
