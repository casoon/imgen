//! Resource management for local inference (LOC-003): memory budget, the two target budget
//! profiles, and admission of jobs that do not fit.
//!
//! The numbers here are policy, not measurements. [`EstimateParams::default`] and the usable
//! fractions are conservative placeholders until the LOC-001 measurement harness
//! (`worker/measure.py`) has produced peak-memory values on real hardware; they are injectable
//! so tests and later calibration do not touch the logic.

use std::fmt;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::models::catalog::{CatalogError, ModelEntry};

pub const GIB: u64 = 1024 * 1024 * 1024;

/// Share of the total memory a job may use. Unified memory is shared with the system and other
/// apps; dedicated VRAM mostly is not. Placeholders, see the module docs.
pub const UNIFIED_USABLE_PERCENT: u64 = 75;
pub const VRAM_USABLE_PERCENT: u64 = 90;

/// Sides of an adjusted image are rounded down to a multiple of this.
const SIDE_STEP: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryKind {
    /// Apple Silicon: CPU and GPU share one pool.
    Unified,
    /// Dedicated GPU memory (NVIDIA).
    Vram,
}

/// Named memory sizes. Any other size: [`MemoryBudget::from_gib`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetProfile {
    /// 16 GB unified memory (Apple Silicon entry class).
    Unified16,
    Unified24,
    Unified32,
    Unified48,
    /// 8 GB VRAM (NVIDIA entry class).
    Vram8,
    Vram12,
    Vram16,
    Vram24,
}

impl BudgetProfile {
    /// The names `--memory-profile` accepts.
    pub const NAMES: [&'static str; 8] = [
        "unified16",
        "unified24",
        "unified32",
        "unified48",
        "vram8",
        "vram12",
        "vram16",
        "vram24",
    ];

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "unified16" => Self::Unified16,
            "unified24" => Self::Unified24,
            "unified32" => Self::Unified32,
            "unified48" => Self::Unified48,
            "vram8" => Self::Vram8,
            "vram12" => Self::Vram12,
            "vram16" => Self::Vram16,
            "vram24" => Self::Vram24,
            _ => return None,
        })
    }

    fn size(self) -> (u64, MemoryKind) {
        match self {
            Self::Unified16 => (16, MemoryKind::Unified),
            Self::Unified24 => (24, MemoryKind::Unified),
            Self::Unified32 => (32, MemoryKind::Unified),
            Self::Unified48 => (48, MemoryKind::Unified),
            Self::Vram8 => (8, MemoryKind::Vram),
            Self::Vram12 => (12, MemoryKind::Vram),
            Self::Vram16 => (16, MemoryKind::Vram),
            Self::Vram24 => (24, MemoryKind::Vram),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryBudget {
    pub total_bytes: u64,
    pub kind: MemoryKind,
    /// What a job (weights plus working memory) may use.
    pub usable_bytes: u64,
}

#[derive(Debug, PartialEq)]
pub enum BudgetError {
    Unsupported(String),
    Detect(String),
}

impl fmt::Display for BudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BudgetError::Unsupported(m) => write!(f, "cannot detect the memory budget: {m}"),
            BudgetError::Detect(m) => write!(f, "memory detection failed: {m}"),
        }
    }
}

impl std::error::Error for BudgetError {}

impl MemoryBudget {
    pub fn new(total_bytes: u64, kind: MemoryKind) -> Self {
        let pct = match kind {
            MemoryKind::Unified => UNIFIED_USABLE_PERCENT,
            MemoryKind::Vram => VRAM_USABLE_PERCENT,
        };
        Self {
            total_bytes,
            kind,
            usable_bytes: (u128::from(total_bytes) * u128::from(pct) / 100) as u64,
        }
    }

    pub fn profile(p: BudgetProfile) -> Self {
        let (g, kind) = p.size();
        Self::from_gib(g, kind)
    }

    /// A budget of `gib` GiB of the given kind (`--memory-gib`).
    pub fn from_gib(gib: u64, kind: MemoryKind) -> Self {
        Self::new(gib * GIB, kind)
    }

    /// Detect the memory of this machine: unified memory on macOS (`sysctl -n hw.memsize`),
    /// the VRAM of the largest NVIDIA GPU on Windows and Linux (`nvidia-smi`). Fixed programs,
    /// no shell. Elsewhere: pass a [`BudgetProfile`] or `--memory-gib` instead.
    pub fn detect() -> Result<Self, BudgetError> {
        Self::detect_with(std::env::consts::OS, &run_program)
    }

    /// [`detect`](Self::detect) for another `os` and with an injectable program runner
    /// (`program`, `args` -> stdout), so nothing depends on the real hardware.
    pub fn detect_with(os: &str, run: &RunProgram) -> Result<Self, BudgetError> {
        match os {
            "macos" => {
                let out =
                    run("/usr/sbin/sysctl", &["-n", "hw.memsize"]).map_err(BudgetError::Detect)?;
                Ok(Self::new(parse_memsize(&out)?, MemoryKind::Unified))
            }
            "windows" | "linux" => {
                let out = run("nvidia-smi", &NVIDIA_SMI_ARGS).map_err(|e| {
                    BudgetError::Detect(format!(
                        "nvidia-smi is not available ({e}); without an NVIDIA GPU or driver \
                         the memory cannot be detected"
                    ))
                })?;
                Ok(Self::new(parse_nvidia_smi(&out)?, MemoryKind::Vram))
            }
            other => Err(BudgetError::Unsupported(format!(
                "automatic detection exists for macOS, Windows and Linux (NVIDIA), not {other}"
            ))),
        }
    }
}

/// Runs a fixed program with arguments and returns its stdout.
pub type RunProgram<'a> = dyn Fn(&str, &[&str]) -> Result<String, String> + 'a;

const NVIDIA_SMI_ARGS: [&str; 2] = ["--query-gpu=memory.total", "--format=csv,noheader,nounits"];

fn run_program(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {}", e.kind()))?;
    if !out.status.success() {
        return Err(format!("{program} exited with {}", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Parse the output of `sysctl -n hw.memsize` (bytes, one number).
pub fn parse_memsize(text: &str) -> Result<u64, BudgetError> {
    match text.trim().parse::<u64>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(BudgetError::Detect(format!(
            "unexpected sysctl output {:?}",
            text.trim()
        ))),
    }
}

/// Parse `nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits`: one line per GPU,
/// MiB. The largest GPU counts, since a job runs on one device.
pub fn parse_nvidia_smi(text: &str) -> Result<u64, BudgetError> {
    let mut best = 0u64;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match line.parse::<u64>() {
            Ok(mib) => best = best.max(mib),
            Err(_) => {
                return Err(BudgetError::Detect(format!(
                    "unexpected nvidia-smi output {line:?}"
                )))
            }
        }
    }
    if best == 0 {
        return Err(BudgetError::Detect("nvidia-smi reported no GPU".into()));
    }
    Ok(best * 1024 * 1024)
}

/// How much memory a job is assumed to need beyond the model weights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EstimateParams {
    /// Working memory per output pixel; every reference image counts as one more image.
    pub bytes_per_pixel: u64,
    /// Constant overhead of runtime and activations.
    pub fixed_bytes: u64,
}

impl Default for EstimateParams {
    /// Unmeasured placeholders (2 KiB per pixel, 1 GiB fixed). Replace with values derived from
    /// the `peak_rss_bytes` the measurement harness records.
    fn default() -> Self {
        Self {
            bytes_per_pixel: 2048,
            fixed_bytes: GIB,
        }
    }
}

pub fn weights_bytes(entry: &ModelEntry) -> u64 {
    entry.files.iter().map(|f| f.size).sum()
}

/// Memory a job needs independent of the image size: the catalog's measured or vendor figure
/// when it has one, else weights plus fixed overhead.
pub fn base_bytes(entry: &ModelEntry, p: &EstimateParams) -> u64 {
    match &entry.memory {
        Some(m) => m.peak_bytes,
        None => weights_bytes(entry) + p.fixed_bytes,
    }
}

/// With `entry.memory` the peak is the whole need (it does not grow with the size); otherwise
/// weights plus overhead plus working memory per pixel. The memory `kind` is not compared with
/// the budget: `platforms` already keeps entries off hosts they do not run on.
pub fn estimate_bytes(
    entry: &ModelEntry,
    width: u32,
    height: u32,
    references: usize,
    p: &EstimateParams,
) -> u64 {
    if entry.memory.is_some() {
        return base_bytes(entry, p);
    }
    let px = u64::from(width) * u64::from(height) * (1 + references as u64);
    base_bytes(entry, p) + px * p.bytes_per_pixel
}

/// What to do with a job that does not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdjustPolicy {
    /// Refuse with the reason.
    #[default]
    Reject,
    /// The user agreed to a smaller output: shrink the image (same aspect, sides rounded down
    /// to a multiple of 16) until it fits. Never applied without this explicit choice.
    AllowDownscale,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admission {
    pub width: u32,
    pub height: u32,
    /// `true` when the size differs from the request.
    pub adjusted: bool,
    pub needed_bytes: u64,
    pub budget_bytes: u64,
}

#[derive(Debug, PartialEq)]
pub enum AdmissionError {
    #[allow(dead_code)] // reserved: admission does not look models up itself yet
    Catalog(CatalogError),
    /// Weights plus fixed overhead alone exceed the budget; no smaller image helps.
    ModelTooLarge {
        model: String,
        needed_bytes: u64,
        budget_bytes: u64,
    },
    TooLarge {
        model: String,
        width: u32,
        height: u32,
        needed_bytes: u64,
        budget_bytes: u64,
        /// The largest size that fits, if there is one within the model's limits.
        fits_at: Option<(u32, u32)>,
    },
}

fn gib(b: u64) -> String {
    format!("{:.1} GiB", b as f64 / GIB as f64)
}

impl fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AdmissionError::Catalog(e) => e.fmt(f),
            AdmissionError::ModelTooLarge {
                model,
                needed_bytes,
                budget_bytes,
            } => write!(
                f,
                "{model} needs about {} for weights and runtime alone, the budget is {}; \
                 no image size can fit",
                gib(*needed_bytes),
                gib(*budget_bytes)
            ),
            AdmissionError::TooLarge {
                model,
                width,
                height,
                needed_bytes,
                budget_bytes,
                fits_at,
            } => {
                write!(
                    f,
                    "{width}x{height} with {model} needs about {}, the budget is {}",
                    gib(*needed_bytes),
                    gib(*budget_bytes)
                )?;
                match fits_at {
                    Some((w, h)) => write!(f, "; {w}x{h} would fit (allow adjusting to use it)"),
                    None => f.write_str("; no size within the model's limits fits"),
                }
            }
        }
    }
}

impl std::error::Error for AdmissionError {}

/// Decide whether a job fits the budget. `entry` must already have passed `Catalog::check_job`.
pub fn admit(
    entry: &ModelEntry,
    width: u32,
    height: u32,
    references: usize,
    budget: &MemoryBudget,
    params: &EstimateParams,
    policy: AdjustPolicy,
) -> Result<Admission, AdmissionError> {
    let needed = estimate_bytes(entry, width, height, references, params);
    let usable = budget.usable_bytes;
    if needed <= usable {
        return Ok(Admission {
            width,
            height,
            adjusted: false,
            needed_bytes: needed,
            budget_bytes: usable,
        });
    }

    let base = base_bytes(entry, params);
    if base >= usable {
        return Err(AdmissionError::ModelTooLarge {
            model: entry.id.clone(),
            needed_bytes: base,
            budget_bytes: usable,
        });
    }
    let per_px = params.bytes_per_pixel.max(1) * (1 + references as u64);
    let max_px = (usable - base) / per_px;
    let scale = (max_px as f64 / (f64::from(width) * f64::from(height))).sqrt();
    let shrink = |v: u32| ((f64::from(v) * scale) as u32 / SIDE_STEP) * SIDE_STEP;
    let (w, h) = (shrink(width), shrink(height));
    let min = entry.limits.min_side;
    let fits_at = (w >= min && h >= min && w > 0 && h > 0).then_some((w, h));

    match (policy, fits_at) {
        (AdjustPolicy::AllowDownscale, Some((w, h))) => Ok(Admission {
            width: w,
            height: h,
            adjusted: true,
            needed_bytes: estimate_bytes(entry, w, h, references, params),
            budget_bytes: usable,
        }),
        _ => Err(AdmissionError::TooLarge {
            model: entry.id.clone(),
            width,
            height,
            needed_bytes: needed,
            budget_bytes: usable,
            fits_at,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::catalog::Catalog;

    fn entry(weights_gib: u64, min_side: u32) -> ModelEntry {
        let json = format!(
            r#"{{"schema_version":1,"catalog_revision":"t","models":[{{
              "id":"fixture/m","revision":"r","backend":"mock",
              "capabilities":{{"max_references":2}},
              "limits":{{"min_side":{min_side},"max_side":4096}},
              "license":{{"spdx":"LicenseRef-fixture"}},
              "source":{{"url":"https://example.invalid/m"}},
              "files":[{{"path":"w.bin","sha256":"{}","size":{}}}],
              "fixture":true}}]}}"#,
            "0".repeat(64),
            weights_gib * GIB
        );
        Catalog::parse(&json).unwrap().models.remove(0)
    }

    fn admit_with(
        e: &ModelEntry,
        w: u32,
        h: u32,
        p: BudgetProfile,
        policy: AdjustPolicy,
    ) -> Result<Admission, AdmissionError> {
        admit(
            e,
            w,
            h,
            0,
            &MemoryBudget::profile(p),
            &EstimateParams::default(),
            policy,
        )
    }

    #[test]
    fn profiles_are_the_two_entry_classes() {
        let u = MemoryBudget::profile(BudgetProfile::Unified16);
        assert_eq!((u.total_bytes, u.kind), (16 * GIB, MemoryKind::Unified));
        assert_eq!(u.usable_bytes, 12 * GIB);
        let v = MemoryBudget::profile(BudgetProfile::Vram8);
        assert_eq!((v.total_bytes, v.kind), (8 * GIB, MemoryKind::Vram));
        assert!(v.usable_bytes < 8 * GIB && v.usable_bytes > 7 * GIB);
    }

    #[test]
    fn sysctl_output_is_parsed_strictly() {
        assert_eq!(parse_memsize("51539607552\n").unwrap(), 48 * GIB);
        assert!(parse_memsize("").is_err());
        assert!(parse_memsize("0").is_err());
        assert!(parse_memsize("48 GB").is_err());
    }

    #[test]
    fn fitting_job_is_unchanged() {
        let a = admit_with(
            &entry(6, 512),
            1024,
            1024,
            BudgetProfile::Unified16,
            AdjustPolicy::Reject,
        )
        .unwrap();
        assert_eq!((a.width, a.height, a.adjusted), (1024, 1024, false));
    }

    #[test]
    fn oversized_job_is_rejected_with_reason_and_suggestion() {
        let err = admit_with(
            &entry(6, 512),
            2048,
            2048,
            BudgetProfile::Unified16,
            AdjustPolicy::Reject,
        )
        .unwrap_err();
        let AdmissionError::TooLarge { fits_at, .. } = &err else {
            panic!("{err:?}")
        };
        let (w, h) = fits_at.expect("a smaller size fits");
        assert!(w < 2048 && w % 16 == 0 && w == h);
        let text = err.to_string();
        assert!(
            text.contains("2048x2048") && text.contains("would fit"),
            "{text}"
        );
    }

    #[test]
    fn adjusting_needs_explicit_consent_and_keeps_aspect() {
        let e = entry(6, 512);
        let a = admit_with(
            &e,
            3200,
            1800,
            BudgetProfile::Unified16,
            AdjustPolicy::AllowDownscale,
        )
        .unwrap();
        assert!(a.adjusted && a.width < 3200 && a.height < 1800);
        assert!(a.needed_bytes <= a.budget_bytes);
        let ratio = f64::from(a.width) / f64::from(a.height);
        assert!((ratio - 16.0 / 9.0).abs() < 0.05, "{ratio}");
        assert!(admit_with(
            &e,
            3200,
            1800,
            BudgetProfile::Unified16,
            AdjustPolicy::Reject
        )
        .is_err());
    }

    #[test]
    fn model_that_does_not_fit_cannot_be_rescued_by_resizing() {
        let err = admit_with(
            &entry(11, 256),
            512,
            512,
            BudgetProfile::Unified16,
            AdjustPolicy::AllowDownscale,
        )
        .unwrap_err();
        assert!(
            matches!(err, AdmissionError::ModelTooLarge { .. }),
            "{err:?}"
        );
    }

    #[test]
    fn eight_gb_vram_profile_rejects_what_would_shrink_below_the_model_minimum() {
        let e = entry(6, 512);
        let err = admit_with(
            &e,
            1024,
            1024,
            BudgetProfile::Vram8,
            AdjustPolicy::AllowDownscale,
        )
        .unwrap_err();
        assert!(
            matches!(err, AdmissionError::TooLarge { fits_at: None, .. }),
            "{err:?}"
        );
        // A model with a lower minimum can be shrunk to fit the same card.
        let small = entry(6, 256);
        let a = admit_with(
            &small,
            1024,
            1024,
            BudgetProfile::Vram8,
            AdjustPolicy::AllowDownscale,
        )
        .unwrap();
        assert!(a.adjusted && a.width >= 256);
    }

    #[test]
    fn references_count_as_additional_images() {
        let e = entry(6, 512);
        let b = MemoryBudget::profile(BudgetProfile::Unified16);
        let p = EstimateParams::default();
        let none = estimate_bytes(&e, 768, 768, 0, &p);
        let two = estimate_bytes(&e, 768, 768, 2, &p);
        assert_eq!(two - none, 2 * 768 * 768 * p.bytes_per_pixel);
        assert!(admit(&e, 768, 768, 2, &b, &p, AdjustPolicy::Reject).is_ok());
        assert!(admit(&e, 1024, 1024, 2, &b, &p, AdjustPolicy::Reject).is_err());
    }

    #[test]
    fn named_profiles_and_generic_sizes_agree() {
        for name in BudgetProfile::NAMES {
            let p = BudgetProfile::from_name(name).unwrap();
            let (g, kind) = p.size();
            assert_eq!(
                MemoryBudget::profile(p),
                MemoryBudget::from_gib(g, kind),
                "{name}"
            );
            assert!(name.ends_with(&g.to_string()));
            assert_eq!(name.starts_with("vram"), kind == MemoryKind::Vram);
        }
        let u48 = MemoryBudget::profile(BudgetProfile::Unified48);
        assert_eq!(u48.usable_bytes, 36 * GIB);
        assert_eq!(
            MemoryBudget::from_gib(96, MemoryKind::Unified).usable_bytes,
            72 * GIB
        );
        assert!(BudgetProfile::from_name("unified17").is_none());
    }

    #[test]
    fn nvidia_smi_output_is_parsed_with_several_gpus() {
        assert_eq!(parse_nvidia_smi("8192\n").unwrap(), 8 * 1024 * 1024 * 1024);
        // The largest GPU counts, whatever the order.
        assert_eq!(parse_nvidia_smi("8192\n24576\n12288\n").unwrap(), 24 * GIB);
        assert_eq!(parse_nvidia_smi("  8192 \r\n\r\n").unwrap(), 8 * GIB);
        assert!(parse_nvidia_smi("").is_err());
        assert!(parse_nvidia_smi("0\n").is_err());
        assert!(parse_nvidia_smi("8192 MiB\n").is_err());
        assert!(parse_nvidia_smi("No devices were found").is_err());
    }

    #[test]
    fn detection_is_injectable_and_does_not_need_the_real_hardware() {
        use std::cell::RefCell;
        let calls = RefCell::new(Vec::new());
        let fake = |out: &'static str| {
            let calls = &calls;
            move |prog: &str, args: &[&str]| -> Result<String, String> {
                calls
                    .borrow_mut()
                    .push(format!("{prog} {}", args.join(" ")));
                Ok(out.to_string())
            }
        };
        let b = MemoryBudget::detect_with("macos", &fake("34359738368\n")).unwrap();
        assert_eq!((b.total_bytes, b.kind), (32 * GIB, MemoryKind::Unified));
        for os in ["windows", "linux"] {
            let b = MemoryBudget::detect_with(os, &fake("8188\n24564\n")).unwrap();
            assert_eq!(
                (b.total_bytes, b.kind),
                (24564 * 1024 * 1024, MemoryKind::Vram)
            );
        }
        let c = calls.borrow();
        assert_eq!(c[0], "/usr/sbin/sysctl -n hw.memsize");
        assert_eq!(
            c[1],
            "nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits"
        );

        // No nvidia-smi: a clear error, no panic, no silent default.
        let missing =
            |_: &str, _: &[&str]| -> Result<String, String> { Err("nvidia-smi: NotFound".into()) };
        let e = MemoryBudget::detect_with("windows", &missing).unwrap_err();
        assert!(matches!(e, BudgetError::Detect(_)));
        assert!(e.to_string().contains("nvidia-smi is not available"), "{e}");
        // A system without a detection route.
        let e = MemoryBudget::detect_with("freebsd", &missing).unwrap_err();
        assert!(matches!(e, BudgetError::Unsupported(_)));
    }

    #[test]
    fn a_catalog_memory_peak_replaces_weights_plus_overhead() {
        use crate::models::catalog::{MemoryRequirement, MemorySource};
        let mut e = entry(20, 512); // 20 GiB of files: never fits 16 GB unified by size
        let p = EstimateParams::default();
        assert!(admit_with(
            &e,
            1024,
            1024,
            BudgetProfile::Unified16,
            AdjustPolicy::Reject
        )
        .is_err());
        e.memory = Some(MemoryRequirement {
            peak_bytes: 5 * GIB,
            kind: MemoryKind::Unified,
            source: MemorySource::Measured,
            note: None,
        });
        assert_eq!(
            estimate_bytes(&e, 1024, 1024, 2, &p),
            5 * GIB,
            "size independent"
        );
        let a = admit_with(
            &e,
            2048,
            2048,
            BudgetProfile::Unified16,
            AdjustPolicy::Reject,
        )
        .unwrap();
        assert_eq!(a.needed_bytes, 5 * GIB);
        // A peak above the budget cannot be rescued by resizing.
        e.memory.as_mut().unwrap().peak_bytes = 13 * GIB;
        let err = admit_with(
            &e,
            512,
            512,
            BudgetProfile::Unified16,
            AdjustPolicy::AllowDownscale,
        )
        .unwrap_err();
        assert!(
            matches!(err, AdmissionError::ModelTooLarge { .. }),
            "{err:?}"
        );
    }
}
