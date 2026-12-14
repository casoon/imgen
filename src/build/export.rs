//! Export and upscaling (EXT-001): copies the selected image of each built scene to a directory
//! under a stable name, optionally in another format or at another size, and writes a storyboard
//! manifest with the scene ids.
//!
//! - **Originals stay as they are.** Export only reads `imgen.lock` and the selected image. The
//!   image is checked against the hash in the lockfile first; one that was changed outside imgen
//!   is not exported.
//! - **Derived artifacts.** A resized or re-encoded file is a derived artifact. Resizing is a
//!   plain deterministic filter (Lanczos3), not an AI upscaler, and refuses to change the aspect
//!   ratio: nothing is cropped or stretched.
//! - **Export fingerprint.** SHA-256 over the source (scene fingerprint, image hash) and the
//!   transformation (format, quality, size, filter). The same source and parameters always give
//!   the same fingerprint.
//! - **Provenance without private paths.** The manifest carries the scene's provenance record
//!   (see [`crate::license::provenance`]), which holds project-relative paths only.
//! - **No overwriting of foreign files.** A target that exists is only replaced when the earlier
//!   storyboard in the same directory lists it and the file is still unchanged.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::fingerprint::{canonical_json, sha256_hex};
use super::quality::MAX_OUTPUT_BYTES;
use super::{BuildError, Workspace};
use crate::fsguard;
use crate::project::Project;
use crate::security::redact;

pub const EXPORT_VERSION: u32 = 1;
pub const STORYBOARD_FILE: &str = "storyboard.json";
const DEFAULT_WEBP_QUALITY: f32 = 80.0;
/// Aspect ratios closer than this count as equal (one percent).
const ASPECT_TOLERANCE: f64 = 0.01;
const FILTER: &str = "lanczos3";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Png,
    Webp,
}

impl ExportFormat {
    pub fn ext(self) -> &'static str {
        match self {
            ExportFormat::Png => "png",
            ExportFormat::Webp => "webp",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub out_dir: PathBuf,
    /// `None` keeps the format of the source image.
    pub format: Option<ExportFormat>,
    /// WebP quality 0 to 100 (default 80).
    pub quality: Option<f32>,
    /// Target size; must have the source's aspect ratio.
    pub size: Option<(u32, u32)>,
    /// Empty means every built scene.
    pub scenes: Vec<String>,
    pub approved_only: bool,
}

/// What was done to the source image.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transform {
    pub format: ExportFormat,
    /// Only for WebP.
    pub quality: Option<f32>,
    pub width: u32,
    pub height: u32,
    /// `lanczos3` when the image was resized, else `None`.
    pub filter: Option<String>,
    /// Resized to more pixels than the source.
    pub upscaled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportedScene {
    pub scene: String,
    /// Position in the manifest, so a storyboard keeps its order.
    pub order: usize,
    /// File name inside the export directory.
    pub file: String,
    pub sha256: String,
    pub bytes: u64,
    pub approved: bool,
    pub export_fingerprint: String,
    pub source_fingerprint: String,
    pub source_sha256: String,
    pub source_width: u32,
    pub source_height: u32,
    pub transform: Transform,
    pub provenance: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Skipped {
    pub scene: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Storyboard {
    pub export_version: u32,
    pub project: String,
    pub scenes: Vec<ExportedScene>,
    pub skipped: Vec<Skipped>,
}

fn fingerprint(source_fp: &str, source_sha: &str, t: &Transform) -> String {
    let v = json!({
        "export_version": EXPORT_VERSION,
        "source": { "fingerprint": source_fp, "sha256": source_sha },
        "transform": {
            "format": t.format,
            "quality": t.quality.map(|q| q.to_string()),
            "width": t.width,
            "height": t.height,
            "filter": t.filter,
        },
    });
    sha256_hex(canonical_json(&v).as_bytes())
}

fn err(m: impl Into<String>) -> BuildError {
    BuildError::Request(m.into())
}

fn same_aspect(a: (u32, u32), b: (u32, u32)) -> bool {
    let (ra, rb) = (
        f64::from(a.0) / f64::from(a.1),
        f64::from(b.0) / f64::from(b.1),
    );
    ((ra - rb) / ra).abs() <= ASPECT_TOLERANCE
}

fn encode(img: &image::DynamicImage, t: &Transform) -> Result<Vec<u8>, String> {
    match t.format {
        ExportFormat::Png => {
            let mut out = Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png)
                .map_err(|e| format!("cannot encode PNG: {e}"))?;
            Ok(out.into_inner())
        }
        ExportFormat::Webp => {
            let enc = webp::Encoder::from_image(img).map_err(|e| format!("WebP encoder: {e}"))?;
            Ok(enc
                .encode(t.quality.unwrap_or(DEFAULT_WEBP_QUALITY))
                .to_vec())
        }
    }
}

/// The earlier storyboard of this directory, if any: which files imgen put there.
fn previous(out_dir: &Path) -> Option<Storyboard> {
    let p = fsguard::resolve_file(out_dir, STORYBOARD_FILE, 64 * 1024 * 1024).ok()?;
    serde_json::from_slice(&fsguard::read_limited(&p, 64 * 1024 * 1024).ok()?).ok()
}

/// Export the selected images. A scene that cannot be exported is listed under `skipped` with
/// the reason; the others are still exported. The storyboard is written last.
pub fn export(
    ws: &Workspace,
    project: &Project,
    o: &ExportOptions,
) -> Result<Storyboard, BuildError> {
    if let Some(q) = o.quality {
        if !(0.0..=100.0).contains(&q) {
            return Err(err("quality must be between 0 and 100"));
        }
    }
    if o.size.is_some_and(|(w, h)| w == 0 || h == 0) {
        return Err(err("the size must not be zero"));
    }
    let known: Vec<&str> = project
        .manifest
        .scenes
        .iter()
        .map(|s| s.id.value.as_str())
        .collect();
    for s in &o.scenes {
        if !known.contains(&s.as_str()) {
            return Err(err(format!(
                "unknown scene {s:?}; the project has: {}",
                known.join(", ")
            )));
        }
    }
    std::fs::create_dir_all(&o.out_dir)
        .map_err(|e| BuildError::Io(format!("cannot create the export directory: {}", e.kind())))?;
    let out_dir = std::fs::canonicalize(&o.out_dir)
        .map_err(|e| BuildError::Io(format!("cannot use the export directory: {}", e.kind())))?;
    let root = std::fs::canonicalize(&ws.root).map_err(|e| BuildError::Io(e.kind().to_string()))?;
    if out_dir.starts_with(root.join(super::state::STATE_DIR)) {
        return Err(err("the export directory must not be inside .imgen"));
    }
    let earlier = previous(&out_dir);

    let mut scenes = Vec::new();
    let mut skipped = Vec::new();
    for (order, id) in known.iter().enumerate() {
        if !o.scenes.is_empty() && !o.scenes.iter().any(|s| s == id) {
            continue;
        }
        let skip = |reason: String| Skipped {
            scene: id.to_string(),
            reason,
        };
        let Some(l) = ws.lock.scenes.get(*id) else {
            skipped.push(skip("not built yet".into()));
            continue;
        };
        if o.approved_only && !l.approved {
            skipped.push(skip("not approved".into()));
            continue;
        }

        // The original: read only, and only if it is still what the lockfile says.
        let bytes = match fsguard::resolve_file(&ws.root, &l.output.path, MAX_OUTPUT_BYTES)
            .and_then(|p| fsguard::read_limited(&p, MAX_OUTPUT_BYTES))
        {
            Ok(b) => b,
            Err(e) => {
                skipped.push(skip(format!("{}: {e}", l.output.path)));
                continue;
            }
        };
        if sha256_hex(&bytes) != l.output.check.sha256 {
            skipped.push(skip(format!(
                "{} was changed outside imgen; not exported",
                l.output.path
            )));
            continue;
        }
        let source_format = if l.output.check.format.eq_ignore_ascii_case("webp") {
            ExportFormat::Webp
        } else {
            ExportFormat::Png
        };
        let (sw, sh) = (l.output.check.width, l.output.check.height);
        let target = o.size.unwrap_or((sw, sh));
        if !same_aspect((sw, sh), target) {
            skipped.push(skip(format!(
                "{}x{} does not have the aspect ratio of the {sw}x{sh} image; export does not crop or stretch",
                target.0, target.1
            )));
            continue;
        }
        let resize = target != (sw, sh);
        let format = o.format.unwrap_or(source_format);
        let t = Transform {
            format,
            quality: (format == ExportFormat::Webp)
                .then(|| o.quality.unwrap_or(DEFAULT_WEBP_QUALITY)),
            width: target.0,
            height: target.1,
            filter: resize.then(|| FILTER.to_string()),
            upscaled: u64::from(target.0) * u64::from(target.1) > u64::from(sw) * u64::from(sh),
        };

        // Same format and size: the original bytes, unchanged. Otherwise a derived artifact.
        let out_bytes = if !resize && format == source_format {
            bytes
        } else {
            let img = match image::load_from_memory(&bytes) {
                Ok(i) => i,
                Err(e) => {
                    skipped.push(skip(format!("cannot decode the image: {e}")));
                    continue;
                }
            };
            let img = if resize {
                img.resize_exact(target.0, target.1, image::imageops::FilterType::Lanczos3)
            } else {
                img
            };
            match encode(&img, &t) {
                Ok(b) => b,
                Err(e) => {
                    skipped.push(skip(e));
                    continue;
                }
            }
        };

        let file = format!("{id}.{}", format.ext());
        let target_path = out_dir.join(&file);
        // Never write over an original, and never over a file imgen did not export.
        if target_path == root.join(&l.output.path) {
            skipped.push(skip(format!(
                "{file} would overwrite the original {}; choose another directory",
                l.output.path
            )));
            continue;
        }
        if target_path.symlink_metadata().is_ok() {
            let ours = earlier.as_ref().is_some_and(|b| {
                b.scenes.iter().any(|s| {
                    s.file == file
                        && std::fs::read(&target_path).is_ok_and(|cur| sha256_hex(&cur) == s.sha256)
                })
            });
            if !ours {
                skipped.push(skip(format!(
                    "{file} exists and was not exported by imgen (or was changed); it is not overwritten"
                )));
                continue;
            }
        }
        fsguard::write_atomic(&target_path, &out_bytes)
            .map_err(|e| BuildError::Io(format!("cannot write {file}: {}", e.kind())))?;

        scenes.push(ExportedScene {
            scene: id.to_string(),
            order,
            file,
            sha256: sha256_hex(&out_bytes),
            bytes: out_bytes.len() as u64,
            approved: l.approved,
            export_fingerprint: fingerprint(&l.fingerprint, &l.output.check.sha256, &t),
            source_fingerprint: l.fingerprint.clone(),
            source_sha256: l.output.check.sha256.clone(),
            source_width: sw,
            source_height: sh,
            transform: t,
            provenance: l.provenance.clone(),
        });
    }

    // Earlier exports in this directory stay listed (so their files stay ours), in manifest order.
    if let Some(b) = earlier {
        for e in b.scenes {
            let done = scenes.iter().any(|s: &ExportedScene| s.scene == e.scene);
            if !done && known.contains(&e.scene.as_str()) && out_dir.join(&e.file).is_file() {
                scenes.push(e);
            }
        }
        scenes.sort_by_key(|s| s.order);
    }
    let board = Storyboard {
        export_version: EXPORT_VERSION,
        project: project.manifest.project.id.value.clone(),
        scenes,
        skipped,
    };
    let mut text = redact(&serde_json::to_string_pretty(&board).expect("storyboard serializes"));
    text.push('\n');
    fsguard::write_atomic(&out_dir.join(STORYBOARD_FILE), text.as_bytes())
        .map_err(|e| BuildError::Io(format!("cannot write the storyboard: {}", e.kind())))?;
    Ok(board)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(w: u32) -> Transform {
        Transform {
            format: ExportFormat::Png,
            quality: None,
            width: w,
            height: 1,
            filter: None,
            upscaled: false,
        }
    }

    #[test]
    fn fingerprint_covers_source_and_every_transform_parameter() {
        let base = fingerprint("fp", "sha", &t(1));
        assert_eq!(base, fingerprint("fp", "sha", &t(1)));
        assert_ne!(base, fingerprint("fp2", "sha", &t(1)));
        assert_ne!(base, fingerprint("fp", "sha2", &t(1)));
        assert_ne!(base, fingerprint("fp", "sha", &t(2)));
        let mut webp = t(1);
        webp.format = ExportFormat::Webp;
        webp.quality = Some(80.0);
        assert_ne!(base, fingerprint("fp", "sha", &webp));
        let mut q = webp.clone();
        q.quality = Some(70.0);
        assert_ne!(
            fingerprint("fp", "sha", &webp),
            fingerprint("fp", "sha", &q)
        );
        let mut f = t(1);
        f.filter = Some(FILTER.into());
        assert_ne!(base, fingerprint("fp", "sha", &f));
    }
}
