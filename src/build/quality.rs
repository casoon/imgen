//! Technical output validation (QLT-001): decodability, format, dimensions, size and hash.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::fingerprint::sha256_hex;

/// An output larger than this is rejected before it is decoded.
pub const MAX_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Png,
    Webp,
}

impl Kind {
    pub fn ext(self) -> &'static str {
        match self {
            Kind::Png => "png",
            Kind::Webp => "webp",
        }
    }

    fn image_format(self) -> image::ImageFormat {
        match self {
            Kind::Png => image::ImageFormat::Png,
            Kind::Webp => image::ImageFormat::WebP,
        }
    }
}

/// How strictly the pixel size must match the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dimensions {
    /// Local backends: exactly the requested size.
    Exact { width: u32, height: u32 },
    /// Providers that choose the size from an aspect ratio: same ratio within 2 percent.
    Aspect { width: u32, height: u32 },
}

#[derive(Debug, Clone, Copy)]
pub struct Expectation {
    pub kind: Kind,
    pub dimensions: Dimensions,
    pub max_bytes: u64,
}

/// The result of a passed check; stored with the candidate and in the lockfile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualityReport {
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, PartialEq)]
pub enum QualityError {
    Empty,
    TooLarge {
        size: u64,
        limit: u64,
    },
    WrongFormat {
        expected: &'static str,
        found: String,
    },
    Undecodable(String),
    WrongDimensions {
        expected: String,
        found: (u32, u32),
    },
}

impl fmt::Display for QualityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QualityError::Empty => f.write_str("output is empty"),
            QualityError::TooLarge { size, limit } => {
                write!(f, "output is {size} bytes, the limit is {limit}")
            }
            QualityError::WrongFormat { expected, found } => {
                write!(f, "output is {found}, expected {expected}")
            }
            QualityError::Undecodable(m) => write!(f, "output cannot be decoded: {m}"),
            QualityError::WrongDimensions { expected, found } => {
                write!(f, "output is {}x{}, expected {expected}", found.0, found.1)
            }
        }
    }
}

impl std::error::Error for QualityError {}

/// Decode `bytes` completely and compare format and size with `expect`.
pub fn validate_image(bytes: &[u8], expect: &Expectation) -> Result<QualityReport, QualityError> {
    if bytes.is_empty() {
        return Err(QualityError::Empty);
    }
    if bytes.len() as u64 > expect.max_bytes {
        return Err(QualityError::TooLarge {
            size: bytes.len() as u64,
            limit: expect.max_bytes,
        });
    }
    let want = expect.kind.image_format();
    match image::guess_format(bytes) {
        Ok(f) if f == want => {}
        Ok(f) => {
            return Err(QualityError::WrongFormat {
                expected: expect.kind.ext(),
                found: format!("{f:?}").to_ascii_lowercase(),
            })
        }
        Err(_) => {
            return Err(QualityError::WrongFormat {
                expected: expect.kind.ext(),
                found: "not a recognised image".into(),
            })
        }
    }
    let img = image::load_from_memory_with_format(bytes, want)
        .map_err(|e| QualityError::Undecodable(e.to_string()))?;
    let (w, h) = (img.width(), img.height());
    let ok = match expect.dimensions {
        Dimensions::Exact { width, height } => (w, h) == (width, height),
        Dimensions::Aspect { width, height } => {
            let a = f64::from(w) / f64::from(h);
            let b = f64::from(width) / f64::from(height);
            ((a - b) / b).abs() <= 0.02
        }
    };
    if !ok {
        let expected = match expect.dimensions {
            Dimensions::Exact { width, height } => format!("{width}x{height}"),
            Dimensions::Aspect { width, height } => format!("aspect ratio of {width}x{height}"),
        };
        return Err(QualityError::WrongDimensions {
            expected,
            found: (w, h),
        });
    }
    Ok(QualityReport {
        format: expect.kind.ext().to_string(),
        width: w,
        height: h,
        bytes: bytes.len() as u64,
        sha256: sha256_hex(bytes),
    })
}

#[cfg(test)]
pub mod testutil {
    use std::io::Cursor;

    /// A valid PNG whose pixels depend on `seed`, so different seeds give different hashes.
    pub fn png(width: u32, height: u32, seed: u8) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(width, height, image::Rgb([seed, 40, 90]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::png;
    use super::*;

    fn exact(w: u32, h: u32) -> Expectation {
        Expectation {
            kind: Kind::Png,
            dimensions: Dimensions::Exact {
                width: w,
                height: h,
            },
            max_bytes: MAX_OUTPUT_BYTES,
        }
    }

    #[test]
    fn valid_png_passes_and_reports_hash_and_size() {
        let bytes = png(8, 4, 1);
        let r = validate_image(&bytes, &exact(8, 4)).unwrap();
        assert_eq!((r.width, r.height, r.format.as_str()), (8, 4, "png"));
        assert_eq!(r.bytes, bytes.len() as u64);
        assert_eq!(r.sha256, sha256_hex(&bytes));
    }

    #[test]
    fn broken_outputs_are_rejected_with_a_reason() {
        let good = png(8, 4, 1);
        assert_eq!(validate_image(&[], &exact(8, 4)), Err(QualityError::Empty));
        // Truncated: the header is fine, the pixel data is not.
        let cut = &good[..good.len() - 12];
        assert!(matches!(
            validate_image(cut, &exact(8, 4)),
            Err(QualityError::Undecodable(_))
        ));
        assert!(matches!(
            validate_image(b"mock-image-bytes", &exact(8, 4)),
            Err(QualityError::WrongFormat { .. })
        ));
        assert!(matches!(
            validate_image(&good, &exact(16, 4)),
            Err(QualityError::WrongDimensions { .. })
        ));
        let small = Expectation {
            max_bytes: 10,
            ..exact(8, 4)
        };
        assert!(matches!(
            validate_image(&good, &small),
            Err(QualityError::TooLarge { .. })
        ));
        let webp = Expectation {
            kind: Kind::Webp,
            ..exact(8, 4)
        };
        let e = validate_image(&good, &webp).unwrap_err();
        assert!(e.to_string().contains("expected webp"), "{e}");
    }

    #[test]
    fn aspect_rule_accepts_provider_chosen_sizes() {
        let bytes = png(160, 90, 1);
        let rule = |w, h| Expectation {
            dimensions: Dimensions::Aspect {
                width: w,
                height: h,
            },
            ..exact(0, 0)
        };
        assert!(validate_image(&bytes, &rule(1024, 576)).is_ok());
        assert!(validate_image(&bytes, &rule(1024, 1024)).is_err());
    }
}
