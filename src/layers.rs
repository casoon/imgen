//! `imgen layers`: split an existing image into layers with Nano Banana 3 (Gemini).
//!
//! The model returns full-canvas layers in order: an opaque, reconstructed background first, then
//! one transparent layer per object. The layers are written as `layer-NN[-name].png|webp` with a
//! `layers.json` that lists them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use reqwest::Client;

use crate::backend::gemini::{decompose_aspect_ratio, GeminiBackend, DEFAULT_MODEL};
use crate::backend::Locality;
use crate::security::{ensure_egress, missing_secret, redact, secrets, CloudConsent, SecretStore};

const MAX_SUBJECTS: usize = 6;
const MANIFEST: &str = "layers.json";

/// Split an image into a background and transparent object layers (Gemini, Nano Banana 3).
#[derive(Debug, clap::Args)]
pub struct LayersArgs {
    /// The image to split (PNG, JPEG, WebP, …). It is uploaded to Google Gemini.
    #[arg(value_name = "IMAGE")]
    pub image: PathBuf,

    /// Directory for the layers and layers.json (created if missing).
    #[arg(long, value_name = "DIR")]
    pub out_dir: PathBuf,

    /// Objects to split off, comma-separated (1 to 6), e.g. "person, bike". Without it the model
    /// picks 3 to 6 objects.
    #[arg(long, value_name = "LIST")]
    pub subjects: Option<String>,

    /// Resolution tier of the layers: 1K, 2K or 4K.
    #[arg(long, default_value = "2K", value_parser = parse_size, value_name = "SIZE")]
    pub size: String,

    /// Write the layers as lossless WebP (alpha is kept) instead of PNG.
    #[arg(long)]
    pub webp: bool,

    /// Overwrite existing layer files and layers.json in the output directory.
    #[arg(long)]
    pub force: bool,
}

fn parse_size(s: &str) -> Result<String, String> {
    match s.trim().to_ascii_uppercase().as_str() {
        size @ ("1K" | "2K" | "4K") => Ok(size.to_string()),
        _ => Err(format!("invalid size {s:?}: use 1K, 2K or 4K")),
    }
}

/// `"person, bike"` → `["person", "bike"]`; 1 to 6 entries, none empty.
fn parse_subjects(list: &str) -> Result<Vec<String>> {
    let subjects: Vec<String> = list.split(',').map(|s| s.trim().to_string()).collect();
    if subjects.iter().any(String::is_empty) {
        bail!("--subjects has an empty entry: {list:?}");
    }
    if subjects.len() > MAX_SUBJECTS {
        bail!(
            "--subjects names {} objects, at most {MAX_SUBJECTS} are supported",
            subjects.len()
        );
    }
    Ok(subjects)
}

fn build_prompt(subjects: &[String]) -> String {
    const KEEP: &str = "keeping every element at its EXACT original pixel coordinates and scale \
                        (do not re-center, enlarge, or crop any layer)";
    if subjects.is_empty() {
        return format!(
            "Decompose this image into separate full-canvas registered layers, {KEEP}: first the \
             clean, fully inpainted background with the main objects removed, then 3 to 6 layers, \
             one per main object, each isolated on a transparent background. Return them back to \
             front."
        );
    }
    let mut parts = vec![
        "(1) the clean, fully inpainted background with all listed objects \
                          removed"
            .to_string(),
    ];
    parts.extend(
        subjects
            .iter()
            .enumerate()
            .map(|(i, s)| format!("({}) {s} isolated on a transparent background", i + 2)),
    );
    format!(
        "Decompose this image into {} separate full-canvas registered layers, {KEEP}: {}. Return \
         the layers in this order.",
        subjects.len() + 1,
        parts.join(", ")
    )
}

/// Lowercase, runs of non-alphanumerics become one `-`, trimmed.
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// The subject a layer shows: layer 0 is the background, layers 1.. follow `subjects`.
fn layer_name(index: usize, subjects: &[String]) -> Option<String> {
    match index {
        0 => Some("background".into()),
        i => subjects.get(i - 1).cloned(),
    }
}

fn file_name(index: usize, name: Option<&str>, webp: bool) -> String {
    let ext = if webp { "webp" } else { "png" };
    match name.map(slug).filter(|s| !s.is_empty()) {
        Some(s) => format!("layer-{index:02}-{s}.{ext}"),
        None => format!("layer-{index:02}.{ext}"),
    }
}

fn is_layer_file(name: &str) -> bool {
    name == MANIFEST
        || (name.starts_with("layer-") && (name.ends_with(".png") || name.ends_with(".webp")))
}

/// Refuse to write over a previous result unless `force`.
fn check_overwrite(dir: &Path, force: bool) -> Result<()> {
    if force || !dir.is_dir() {
        return Ok(());
    }
    for entry in
        std::fs::read_dir(dir).with_context(|| format!("Failed to read {}", dir.display()))?
    {
        let name = entry?.file_name();
        if is_layer_file(&name.to_string_lossy()) {
            bail!(
                "{} already holds {}; use --force to overwrite",
                dir.display(),
                name.to_string_lossy()
            );
        }
    }
    Ok(())
}

/// The bytes to upload and their MIME type: JPEG, PNG and WebP as they are, anything else as PNG.
pub(crate) fn prepare_input(bytes: Vec<u8>) -> Result<(Vec<u8>, &'static str, u32, u32)> {
    let mime = match image::guess_format(&bytes) {
        Ok(image::ImageFormat::Jpeg) => Some("image/jpeg"),
        Ok(image::ImageFormat::Png) => Some("image/png"),
        Ok(image::ImageFormat::WebP) => Some("image/webp"),
        _ => None,
    };
    if let Some(mime) = mime {
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()?
            .into_dimensions()
            .context("Failed to read the image size")?;
        return Ok((bytes, mime, w, h));
    }
    let img = image::load_from_memory(&bytes).context("Failed to decode the image")?;
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .context("Failed to re-encode the image as PNG")?;
    Ok((png, "image/png", img.width(), img.height()))
}

/// Lossless WebP of a PNG, alpha kept.
fn png_to_webp(png: &[u8]) -> Result<Vec<u8>> {
    let rgba = image::load_from_memory(png)?.to_rgba8();
    let encoder = webp::Encoder::from_rgba(rgba.as_raw(), rgba.width(), rgba.height());
    Ok(encoder.encode_lossless().to_vec())
}

/// Write the layers and `layers.json`; returns the layer paths. Warnings go to `warn`.
fn write_layers(
    args: &LayersArgs,
    subjects: &[String],
    layers: &[Vec<u8>],
    warn: &mut dyn FnMut(String),
) -> Result<Vec<PathBuf>> {
    let expected = if subjects.is_empty() {
        None
    } else {
        Some(subjects.len() + 1)
    };
    if let Some(n) = expected.filter(|n| *n != layers.len()) {
        warn(format!(
            "Warning: asked for {n} layers, the model returned {}",
            layers.len()
        ));
    }

    std::fs::create_dir_all(&args.out_dir)
        .with_context(|| format!("Failed to create {}", args.out_dir.display()))?;

    let mut paths = Vec::new();
    let mut entries = Vec::new();
    let mut first_size = None;
    for (i, png) in layers.iter().enumerate() {
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(png))
            .with_guessed_format()?
            .into_dimensions()
            .with_context(|| format!("Layer {i} is not a valid image"))?;
        let first = *first_size.get_or_insert((w, h));
        if (w, h) != first {
            warn(format!(
                "Warning: layer {i} is {w}×{h}, layer 0 is {}×{}",
                first.0, first.1
            ));
        }

        let name = layer_name(i, subjects);
        let file = file_name(i, name.as_deref(), args.webp);
        let bytes = if args.webp {
            png_to_webp(png).with_context(|| format!("Failed to convert layer {i} to WebP"))?
        } else {
            png.clone()
        };
        let path = args.out_dir.join(&file);
        std::fs::write(&path, bytes)
            .with_context(|| format!("Failed to write {}", path.display()))?;
        entries.push(serde_json::json!({
            "index": i, "file": file, "name": name, "width": w, "height": h,
        }));
        paths.push(path);
    }

    let manifest = serde_json::json!({
        "source": args.image.to_string_lossy(),
        "model": DEFAULT_MODEL,
        "image_size": args.size,
        "layers": entries,
    });
    let path = args.out_dir.join(MANIFEST);
    std::fs::write(&path, serde_json::to_string_pretty(&manifest)? + "\n")
        .with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(paths)
}

pub async fn run(args: &LayersArgs) -> Result<()> {
    let subjects = match &args.subjects {
        Some(list) => parse_subjects(list)?,
        None => Vec::new(),
    };
    check_overwrite(&args.out_dir, args.force)?;
    let bytes = std::fs::read(&args.image)
        .with_context(|| format!("Failed to read {}", args.image.display()))?;
    let (input, mime, width, height) = prepare_input(bytes)?;

    ensure_egress("gemini", Locality::Cloud, CloudConsent::ExplicitProvider)?;
    let key = secrets()
        .get("GEMINI_API_KEY")
        .with_context(|| missing_secret("GEMINI_API_KEY"))?
        .expose()
        .to_string();
    let client = Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .context("Failed to build HTTP client")?;
    let backend = GeminiBackend::new(client, key);

    eprintln!(
        "Uploading {} to Google Gemini ({DEFAULT_MODEL}, {}). Each returned layer is billed as one \
         image. This can take a few minutes.",
        args.image.display(),
        args.size
    );
    let layers = backend
        .decompose(
            &input,
            mime,
            &build_prompt(&subjects),
            &decompose_aspect_ratio(width, height),
            &args.size,
        )
        .await
        .map_err(|e| anyhow::anyhow!(redact(&e.to_string())))?;

    let paths = write_layers(args, &subjects, &layers, &mut |w| eprintln!("{w}"))?;
    for p in paths {
        println!("{}", p.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::testutil::TempDir;

    fn png(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(px));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn args(dir: &Path, webp: bool, force: bool) -> LayersArgs {
        LayersArgs {
            image: PathBuf::from("photo.jpg"),
            out_dir: dir.to_path_buf(),
            subjects: None,
            size: "2K".into(),
            webp,
            force,
        }
    }

    #[test]
    fn subjects_are_trimmed_and_validated() {
        assert_eq!(parse_subjects("person, bike ").unwrap(), ["person", "bike"]);
        assert!(parse_subjects("person,,bike").is_err());
        assert!(parse_subjects("").is_err());
        assert!(parse_subjects(" ").is_err());
        assert!(parse_subjects("a,b,c,d,e,f").is_ok());
        assert!(parse_subjects("a,b,c,d,e,f,g").is_err());
    }

    #[test]
    fn size_is_case_insensitive_and_limited() {
        assert_eq!(parse_size("2k").unwrap(), "2K");
        assert_eq!(parse_size("4K").unwrap(), "4K");
        assert!(parse_size("8K").is_err());
        assert!(parse_size("big").is_err());
    }

    #[test]
    fn prompt_with_and_without_subjects() {
        let p = build_prompt(&["person".into(), "red bike".into()]);
        assert!(p.starts_with("Decompose this image into 3 separate full-canvas registered layers"));
        assert!(p.contains("EXACT original pixel coordinates"));
        assert!(p.contains("(1) the clean, fully inpainted background"));
        assert!(p.contains("(2) person isolated on a transparent background"));
        assert!(p.contains("(3) red bike isolated on a transparent background"));
        assert!(p.ends_with("Return the layers in this order."));

        let p = build_prompt(&[]);
        assert!(p.contains("3 to 6 layers"));
        assert!(p.ends_with("Return them back to front."));
    }

    #[test]
    fn file_names_and_slugs() {
        assert_eq!(slug("Red  Bike!"), "red-bike");
        assert_eq!(slug("--a/b--"), "a-b");
        assert_eq!(
            file_name(0, Some("background"), false),
            "layer-00-background.png"
        );
        assert_eq!(
            file_name(1, Some("Red Bike"), true),
            "layer-01-red-bike.webp"
        );
        assert_eq!(file_name(4, None, false), "layer-04.png");
        assert_eq!(file_name(2, Some("!!!"), false), "layer-02.png");
        let subjects = vec!["person".to_string()];
        assert_eq!(layer_name(0, &subjects).as_deref(), Some("background"));
        assert_eq!(layer_name(1, &subjects).as_deref(), Some("person"));
        assert_eq!(layer_name(2, &subjects), None);
    }

    #[test]
    fn input_mime_is_detected_and_other_formats_become_png() {
        let (bytes, mime, w, h) = prepare_input(png(3, 2, [1, 2, 3, 255])).unwrap();
        assert_eq!((mime, w, h), ("image/png", 3, 2));
        assert_eq!(&bytes[..4], b"\x89PNG");

        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::new(4, 4))
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let (bytes, mime, ..) = prepare_input(jpeg.clone()).unwrap();
        assert_eq!((mime, bytes), ("image/jpeg", jpeg));

        let mut bmp = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::new(5, 3))
            .write_to(&mut std::io::Cursor::new(&mut bmp), image::ImageFormat::Bmp)
            .unwrap();
        let (bytes, mime, w, h) = prepare_input(bmp).unwrap();
        assert_eq!((mime, w, h), ("image/png", 5, 3));
        assert_eq!(&bytes[..4], b"\x89PNG");
    }

    #[test]
    fn existing_layers_are_not_overwritten_without_force() {
        let dir = TempDir::new();
        assert!(check_overwrite(dir.path(), false).is_ok());
        std::fs::write(dir.path().join("notes.txt"), "x").unwrap();
        assert!(check_overwrite(dir.path(), false).is_ok());
        for name in ["layer-00-background.png", "layer-03.webp", "layers.json"] {
            let d = TempDir::new();
            std::fs::write(d.path().join(name), "x").unwrap();
            let e = check_overwrite(d.path(), false).unwrap_err();
            assert!(
                e.to_string().contains(name) && e.to_string().contains("--force"),
                "{e}"
            );
            assert!(check_overwrite(d.path(), true).is_ok());
        }
    }

    #[test]
    fn writes_layers_manifest_and_warns() {
        let dir = TempDir::new();
        let out = dir.path().join("nested");
        let mut a = args(&out, false, false);
        a.subjects = Some("person".into());
        let subjects = vec!["person".to_string()];
        let layers = vec![
            png(4, 3, [9, 9, 9, 255]),
            png(4, 3, [0, 0, 0, 0]),
            png(2, 2, [0, 0, 0, 0]),
        ];
        let mut warnings = Vec::new();
        let paths = write_layers(&a, &subjects, &layers, &mut |w| warnings.push(w)).unwrap();
        let names: Vec<_> = paths
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "layer-00-background.png",
                "layer-01-person.png",
                "layer-02.png"
            ]
        );
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("asked for 2") && warnings[0].contains("returned 3"));
        assert!(warnings[1].contains("layer 2"));

        let m: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(out.join("layers.json")).unwrap())
                .unwrap();
        assert_eq!(m["source"], "photo.jpg");
        assert_eq!(m["model"], "gemini-nano-banana-3");
        assert_eq!(m["image_size"], "2K");
        assert_eq!(m["layers"][0]["name"], "background");
        assert_eq!(m["layers"][1]["file"], "layer-01-person.png");
        assert_eq!(m["layers"][1]["width"], 4);
        assert!(m["layers"][2]["name"].is_null());
        assert_eq!(m["layers"][2]["height"], 2);
    }

    #[test]
    fn webp_keeps_transparency() {
        let dir = TempDir::new();
        let a = args(dir.path(), true, false);
        let layers = vec![png(4, 4, [10, 20, 30, 255]), png(4, 4, [200, 100, 50, 0])];
        let paths = write_layers(&a, &[], &layers, &mut |_| {}).unwrap();
        assert_eq!(paths[1].file_name().unwrap(), "layer-01.webp");
        let img = image::open(&paths[1]).unwrap().to_rgba8();
        assert_eq!(img.get_pixel(0, 0)[3], 0);
        let bg = image::open(&paths[0]).unwrap().to_rgba8();
        assert_eq!(bg.get_pixel(0, 0)[3], 255);
    }
}
