//! Benchmarks and cost estimates (RTE-002).
//!
//! Two small versioned JSON files feed the plan:
//!
//! - **Measurements** per hardware, model, quantization and resolution (run time, optionally
//!   load time and peak memory). They are recorded by whoever measured them; imgen ships none.
//!   A run time is only estimated from measurements that match all four keys exactly. There is
//!   no interpolation between resolutions and no default: without a match the value is unknown.
//! - **Prices** per image and model, with a version label. The file in `fixtures/pricing/` holds
//!   example numbers only and says so (`"example": true`); real prices belong to the provider.
//!
//! Unknown stays unknown (`None`). A budget never guesses either: see [`Estimator::max_cost_usd`].

// Writing measurements is a library function for now (tools and the measurement harness record
// them); the commands only read.

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::fsguard;

pub const BENCHMARK_VERSION: u32 = 1;
pub const PRICES_VERSION: u32 = 1;

/// Upper bound for both files; they are small by design.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub enum EstimateError {
    Read(String),
    Invalid(String),
    Unsupported {
        what: &'static str,
        found: u32,
    },
    #[allow(dead_code)] // only recording measurements writes; no command does yet
    Write(String),
}

impl fmt::Display for EstimateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EstimateError::Read(m) | EstimateError::Write(m) => f.write_str(m),
            EstimateError::Invalid(m) => write!(f, "invalid file: {m}"),
            EstimateError::Unsupported { what, found } => {
                write!(f, "unsupported {what} version {found}")
            }
        }
    }
}

impl std::error::Error for EstimateError {}

// ---------------------------------------------------------------------------
// Measurements
// ---------------------------------------------------------------------------

/// One measured generation. `seconds` is the run time of one image after the model was loaded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measurement {
    /// Free label of the machine, e.g. `macos-aarch64-48gb`; compared as text.
    pub hardware: String,
    pub model: String,
    #[serde(default)]
    pub quantization: Option<String>,
    pub width: u32,
    pub height: u32,
    pub seconds: f64,
    #[serde(default)]
    pub load_seconds: Option<f64>,
    #[serde(default)]
    pub peak_bytes: Option<u64>,
}

impl Measurement {
    fn validate(&self) -> Result<(), EstimateError> {
        let bad = |m: &str| {
            Err(EstimateError::Invalid(format!(
                "{} {}x{}: {m}",
                self.model, self.width, self.height
            )))
        };
        if self.hardware.trim().is_empty() || self.model.trim().is_empty() {
            return bad("hardware and model must not be empty");
        }
        if self.width == 0 || self.height == 0 {
            return bad("resolution must not be zero");
        }
        if !(self.seconds.is_finite() && self.seconds > 0.0) {
            return bad("seconds must be a positive number");
        }
        if self
            .load_seconds
            .is_some_and(|s| !(s.is_finite() && s >= 0.0))
        {
            return bad("load_seconds must not be negative");
        }
        Ok(())
    }

    fn matches(&self, hardware: &str, model: &str, quant: Option<&str>, w: u32, h: u32) -> bool {
        self.hardware == hardware
            && self.model == model
            && self.quantization.as_deref() == quant
            && (self.width, self.height) == (w, h)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Benchmarks {
    pub benchmark_version: u32,
    pub measurements: Vec<Measurement>,
}

impl Default for Benchmarks {
    fn default() -> Self {
        Self {
            benchmark_version: BENCHMARK_VERSION,
            measurements: Vec::new(),
        }
    }
}

impl Benchmarks {
    pub fn parse(text: &str) -> Result<Self, EstimateError> {
        let b: Benchmarks =
            serde_json::from_str(text).map_err(|e| EstimateError::Invalid(e.to_string()))?;
        if b.benchmark_version != BENCHMARK_VERSION {
            return Err(EstimateError::Unsupported {
                what: "benchmark",
                found: b.benchmark_version,
            });
        }
        b.measurements.iter().try_for_each(Measurement::validate)?;
        Ok(b)
    }

    pub fn load(path: &Path) -> Result<Self, EstimateError> {
        Self::parse(&read_text(path)?)
    }

    /// Like [`load`](Self::load), but a file that does not exist yet is an empty set.
    #[allow(dead_code)] // recording measurements has no command yet
    pub fn load_or_default(path: &Path) -> Result<Self, EstimateError> {
        match path.try_exists() {
            Ok(true) => Self::load(path),
            _ => Ok(Self::default()),
        }
    }

    /// Append a measurement (validated). Measurements are never merged or averaged on write.
    #[allow(dead_code)] // recording measurements has no command yet
    pub fn record(&mut self, m: Measurement) -> Result<(), EstimateError> {
        m.validate()?;
        self.measurements.push(m);
        Ok(())
    }

    #[allow(dead_code)] // recording measurements has no command yet
    pub fn to_text(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).expect("benchmarks serialize");
        text.push('\n');
        text
    }

    #[allow(dead_code)] // recording measurements has no command yet
    pub fn save(&self, path: &Path) -> Result<(), EstimateError> {
        fsguard::write_atomic(path, self.to_text().as_bytes()).map_err(|e| {
            EstimateError::Write(format!("cannot write {}: {}", path.display(), e.kind()))
        })
    }

    fn matching<'a>(
        &'a self,
        hardware: &'a str,
        model: &'a str,
        quant: Option<&'a str>,
        w: u32,
        h: u32,
    ) -> impl Iterator<Item = &'a Measurement> {
        self.measurements
            .iter()
            .filter(move |m| m.matches(hardware, model, quant, w, h))
    }

    /// Mean run time of one image over all exact matches; `None` without a match.
    pub fn seconds(
        &self,
        hardware: &str,
        model: &str,
        quant: Option<&str>,
        w: u32,
        h: u32,
    ) -> Option<f64> {
        let v: Vec<f64> = self
            .matching(hardware, model, quant, w, h)
            .map(|m| m.seconds)
            .collect();
        (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
    }

    /// Largest measured peak memory over all exact matches that recorded one.
    pub fn peak_bytes(
        &self,
        hardware: &str,
        model: &str,
        quant: Option<&str>,
        w: u32,
        h: u32,
    ) -> Option<u64> {
        self.matching(hardware, model, quant, w, h)
            .filter_map(|m| m.peak_bytes)
            .max()
    }
}

// ---------------------------------------------------------------------------
// Prices
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub model: String,
    pub usd_per_image: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceTable {
    pub price_version: u32,
    /// Label of this price list (e.g. a date); shown with every estimate.
    pub revision: String,
    /// The numbers are examples, not a provider's prices. Estimates say so.
    #[serde(default)]
    pub example: bool,
    #[serde(default)]
    pub note: Option<String>,
    pub prices: Vec<Price>,
}

impl PriceTable {
    pub fn parse(text: &str) -> Result<Self, EstimateError> {
        let t: PriceTable =
            serde_json::from_str(text).map_err(|e| EstimateError::Invalid(e.to_string()))?;
        if t.price_version != PRICES_VERSION {
            return Err(EstimateError::Unsupported {
                what: "price",
                found: t.price_version,
            });
        }
        for p in &t.prices {
            if !(p.usd_per_image.is_finite() && p.usd_per_image >= 0.0) {
                return Err(EstimateError::Invalid(format!(
                    "{}: usd_per_image must not be negative",
                    p.model
                )));
            }
        }
        Ok(t)
    }

    pub fn load(path: &Path) -> Result<Self, EstimateError> {
        Self::parse(&read_text(path)?)
    }

    pub fn usd_per_image(&self, model: &str) -> Option<f64> {
        self.prices
            .iter()
            .find(|p| p.model == model)
            .map(|p| p.usd_per_image)
    }
}

fn read_text(path: &Path) -> Result<String, EstimateError> {
    let read_err = |e: std::io::Error| {
        EstimateError::Read(format!("cannot read {}: {}", path.display(), e.kind()))
    };
    let len = std::fs::metadata(path).map_err(read_err)?.len();
    if len > MAX_FILE_BYTES {
        return Err(EstimateError::Read(format!(
            "{} is too large",
            path.display()
        )));
    }
    let bytes = std::fs::read(path).map_err(read_err)?;
    String::from_utf8(bytes)
        .map_err(|_| EstimateError::Invalid(format!("{} is not UTF-8", path.display())))
}

// ---------------------------------------------------------------------------
// Estimator
// ---------------------------------------------------------------------------

/// What the plan knows about run time and price. Everything is optional; the empty default knows
/// nothing and every estimate stays unknown (local cost is zero by definition).
#[derive(Debug, Clone, Default)]
pub struct Estimator {
    /// Label that measurements for a local run are looked up under.
    pub hardware: String,
    pub benchmarks: Benchmarks,
    pub prices: Option<PriceTable>,
    /// Cloud spending limit of one plan, in USD. A cloud scene that would pass it, or whose cost
    /// is unknown, is blocked before anything is sent.
    pub max_cost_usd: Option<f64>,
}

impl Estimator {
    /// `hardware_key` is the label under which this backend's measurements are stored: the
    /// hardware label for a local backend, the backend name for a cloud one.
    pub fn seconds_per_job(
        &self,
        hardware_key: &str,
        model: &str,
        quant: Option<&str>,
        w: u32,
        h: u32,
    ) -> Option<f64> {
        self.benchmarks.seconds(hardware_key, model, quant, w, h)
    }

    pub fn cost_per_job(&self, model: &str) -> Option<f64> {
        self.prices.as_ref()?.usd_per_image(model)
    }

    /// Text for the plan when prices are examples.
    pub fn price_note(&self) -> Option<String> {
        let p = self.prices.as_ref()?;
        p.example.then(|| {
            format!(
                "prices {} are examples, not a provider's real prices",
                p.revision
            )
        })
    }
}

/// `<os>-<arch>[-<memory>gb]`, e.g. `macos-aarch64-48gb`. The memory is only included where it
/// can be detected (macOS unified memory, NVIDIA VRAM); override the label whenever it does not fit the machine.
pub fn hardware_label() -> String {
    let mut s = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    if let Ok(b) = crate::local::resources::MemoryBudget::detect() {
        s.push_str(&format!(
            "-{}gb",
            b.total_bytes / crate::local::resources::GIB
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::testutil::TempDir;

    fn m(hw: &str, model: &str, q: Option<&str>, w: u32, h: u32, s: f64) -> Measurement {
        Measurement {
            hardware: hw.into(),
            model: model.into(),
            quantization: q.map(str::to_string),
            width: w,
            height: h,
            seconds: s,
            load_seconds: None,
            peak_bytes: None,
        }
    }

    #[test]
    fn measurements_round_trip_and_estimates_need_an_exact_match() {
        let dir = TempDir::new();
        let path = dir.path().join("benchmarks.json");
        assert_eq!(
            Benchmarks::load_or_default(&path).unwrap(),
            Benchmarks::default()
        );

        let mut b = Benchmarks::default();
        b.record(m("hw-a", "x/y", Some("q4"), 1024, 576, 10.0))
            .unwrap();
        b.record(m("hw-a", "x/y", Some("q4"), 1024, 576, 14.0))
            .unwrap();
        let mut with_peak = m("hw-a", "x/y", Some("q4"), 1024, 576, 12.0);
        with_peak.peak_bytes = Some(9);
        b.record(with_peak).unwrap();
        b.save(&path).unwrap();
        assert_eq!(Benchmarks::load(&path).unwrap(), b);

        assert_eq!(b.seconds("hw-a", "x/y", Some("q4"), 1024, 576), Some(12.0));
        assert_eq!(b.peak_bytes("hw-a", "x/y", Some("q4"), 1024, 576), Some(9));
        // Any differing key: unknown, never interpolated or borrowed.
        assert_eq!(b.seconds("hw-b", "x/y", Some("q4"), 1024, 576), None);
        assert_eq!(b.seconds("hw-a", "x/z", Some("q4"), 1024, 576), None);
        assert_eq!(b.seconds("hw-a", "x/y", Some("q8"), 1024, 576), None);
        assert_eq!(b.seconds("hw-a", "x/y", None, 1024, 576), None);
        assert_eq!(b.seconds("hw-a", "x/y", Some("q4"), 512, 288), None);
        assert_eq!(b.peak_bytes("hw-a", "x/y", Some("q4"), 512, 288), None);
    }

    #[test]
    fn invalid_measurements_and_versions_are_rejected() {
        let mut b = Benchmarks::default();
        for bad in [
            m("hw", "x/y", None, 1, 1, 0.0),
            m("hw", "x/y", None, 1, 1, f64::NAN),
            m("hw", "x/y", None, 0, 1, 1.0),
            m("", "x/y", None, 1, 1, 1.0),
        ] {
            assert!(b.record(bad).is_err());
        }
        assert!(b.measurements.is_empty());
        let e = Benchmarks::parse(r#"{"benchmark_version":2,"measurements":[]}"#).unwrap_err();
        assert_eq!(
            e,
            EstimateError::Unsupported {
                what: "benchmark",
                found: 2
            }
        );
        assert!(Benchmarks::parse(r#"{"benchmark_version":1,"measurements":[],"x":1}"#).is_err());
    }

    #[test]
    fn example_prices_are_marked_and_unknown_models_have_no_price() {
        let text = include_str!("../fixtures/pricing/prices.example.json");
        let t = PriceTable::parse(text).unwrap();
        assert!(
            t.example,
            "the shipped price file must say it holds examples"
        );
        assert!(t.usd_per_image("fixture/with-references").is_some());
        assert_eq!(t.usd_per_image("nobody/knows"), None);
        let e = Estimator {
            prices: Some(t),
            ..Estimator::default()
        };
        assert!(e.price_note().unwrap().contains("examples"));
        assert_eq!(e.cost_per_job("nobody/knows"), None);
        assert!(PriceTable::parse(
            r#"{"price_version":1,"revision":"r","prices":[{"model":"a/b","usd_per_image":-1}]}"#
        )
        .is_err());
    }
}
