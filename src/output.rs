use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Write the image bytes to `out`, converting to WebP locally when the provider
/// could not deliver it. Returns the final path.
pub fn save_image(
    bytes: &[u8],
    out: &Path,
    webp_quality: Option<f32>,
    native_output_format: bool,
) -> Result<PathBuf> {
    // If the model handles output_format natively, the API already returns the
    // right format — no local conversion needed.
    let needs_local_webp = webp_quality.is_some() && !native_output_format;
    let server_side_webp = webp_quality.is_some() && native_output_format;

    // When local WebP conversion is needed, write to a temporary .png first
    // so the conversion produces a distinct output file.
    let download_path = if needs_local_webp && out.extension().is_some_and(|e| e == "webp") {
        out.with_extension("png")
    } else if server_side_webp && out.extension().is_some_and(|e| e != "webp") {
        // API delivers WebP — ensure the file extension matches the actual format.
        out.with_extension("webp")
    } else {
        out.to_path_buf()
    };

    write_bytes(&download_path, bytes)?;

    if needs_local_webp {
        let quality = webp_quality.unwrap();
        eprintln!("Converting to WebP (quality {quality})…");
        let webp_path = convert_to_webp(&download_path, quality)?;
        eprintln!("Saved to {}", webp_path.display());
        Ok(webp_path)
    } else {
        eprintln!("Saved to {}", download_path.display());
        Ok(download_path)
    }
}

fn write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if parent != std::path::Path::new("") {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create directory {}", parent.display()))?;
        }
    }

    std::fs::write(path, bytes)
        .with_context(|| format!("Failed to write image to {}", path.display()))?;

    Ok(())
}

fn convert_to_webp(src_path: &Path, quality: f32) -> Result<PathBuf> {
    let img = image::ImageReader::open(src_path)
        .with_context(|| format!("Failed to open {} for WebP conversion", src_path.display()))?
        .with_guessed_format()
        .context("Failed to guess image format")?
        .decode()
        .with_context(|| format!("Failed to decode {}", src_path.display()))?;

    let encoder =
        webp::Encoder::from_image(&img).map_err(|e| anyhow::anyhow!("WebP encoder error: {e}"))?;

    let webp_data = encoder.encode(quality);

    let webp_path = src_path.with_extension("webp");
    std::fs::write(&webp_path, &*webp_data)
        .with_context(|| format!("Failed to write {}", webp_path.display()))?;

    // Remove the original file if it differs from the output path.
    if webp_path != src_path {
        std::fs::remove_file(src_path)
            .with_context(|| format!("Failed to remove {}", src_path.display()))?;
    }

    Ok(webp_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("imgen-out-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn png_bytes() -> Vec<u8> {
        let img = image::RgbImage::from_pixel(4, 4, image::Rgb([200, 10, 10]));
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
        buf.into_inner()
    }

    #[test]
    fn plain_png_is_written_as_is() {
        let dir = tmp("png");
        let out = dir.join("sub/a.png");
        let saved = save_image(b"raw", &out, None, true).unwrap();
        assert_eq!(saved, out);
        assert_eq!(std::fs::read(&out).unwrap(), b"raw");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_webp_forces_webp_extension() {
        let dir = tmp("native");
        let saved = save_image(b"raw", &dir.join("a.png"), Some(80.0), true).unwrap();
        assert_eq!(saved, dir.join("a.webp"));
        assert!(!dir.join("a.png").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn local_webp_conversion_replaces_original() {
        let dir = tmp("local");
        let saved = save_image(&png_bytes(), &dir.join("a.png"), Some(80.0), false).unwrap();
        assert_eq!(saved, dir.join("a.webp"));
        assert!(saved.exists() && !dir.join("a.png").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn local_webp_with_webp_target_uses_temp_png() {
        let dir = tmp("local-webp");
        let saved = save_image(&png_bytes(), &dir.join("a.webp"), Some(80.0), false).unwrap();
        assert_eq!(saved, dir.join("a.webp"));
        assert!(!dir.join("a.png").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
