//! Crops: cut and scale one master image into several fixed formats (`--crops`, `imgen crop`).
//!
//! - **Presets.** A preset is a target size in pixels (`og` = 1200×630). Built-in presets cover
//!   web/SEO formats and common platform formats; a preset file adds or replaces presets.
//! - **Profiles.** A profile is a named list of presets (`web-seo`, `linkedin`, `social`). Wherever
//!   a preset name is accepted, a profile name is too; it expands to its presets.
//! - **Cut, then scale.** The largest window with the preset's aspect ratio is cut from the master
//!   around the focus point, then scaled down (Lanczos3) to the preset size. Nothing is stretched.
//! - **No upscaling by default.** When the window is smaller than the preset, the crop is written
//!   at the window's size (same aspect ratio, fewer pixels) and a warning names the preset.
//!   `--crop-upscale` scales it up to the exact preset size instead.
//! - **Output.** WebP, named by a pattern (default `{name}-{preset}.webp`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use image::imageops::FilterType;
use image::DynamicImage;
use serde::Deserialize;

pub const DEFAULT_PATTERN: &str = "{name}-{preset}.webp";
pub const DEFAULT_QUALITY: f32 = 80.0;
/// File looked up in the working directory, then in `~/.imgen/`.
pub const PRESET_FILE: &str = "imgen.crops.yaml";
pub const PRESET_ENV: &str = "IMGEN_CROPS";

/// A target format.
#[derive(Debug, Clone, PartialEq)]
pub struct Preset {
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// Focus used for this preset when neither the request nor the `name@focus` form sets one.
    pub focus: Option<Focus>,
    pub description: String,
}

/// Where the crop window sits: the point (in percent of the master) the window is centred on, as
/// far as the master's edges allow.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Focus {
    /// 0 = left edge, 100 = right edge.
    pub x: f64,
    /// 0 = top edge, 100 = bottom edge.
    pub y: f64,
}

impl Focus {
    pub const CENTER: Focus = Focus { x: 50.0, y: 50.0 };

    /// `center`, `top`, `bottom`, `left`, `right`, `top-left`, … or `X:Y` in percent (`50:30`).
    pub fn parse(s: &str) -> Result<Focus> {
        let named = |x: f64, y: f64| Ok(Focus { x, y });
        match s.trim().to_ascii_lowercase().as_str() {
            "center" | "centre" | "middle" => named(50.0, 50.0),
            "top" => named(50.0, 0.0),
            "bottom" => named(50.0, 100.0),
            "left" => named(0.0, 50.0),
            "right" => named(100.0, 50.0),
            "top-left" => named(0.0, 0.0),
            "top-right" => named(100.0, 0.0),
            "bottom-left" => named(0.0, 100.0),
            "bottom-right" => named(100.0, 100.0),
            other => {
                let (x, y) = other.split_once(':').with_context(|| {
                    format!(
                        "invalid focus {s:?}: use center, top, bottom, left, right, top-left, \
                         top-right, bottom-left, bottom-right or X:Y in percent (e.g. 50:30)"
                    )
                })?;
                let pct = |v: &str| -> Result<f64> {
                    let n: f64 =
                        v.trim().trim_end_matches('%').parse().with_context(|| {
                            format!("invalid focus {s:?}: {v:?} is not a number")
                        })?;
                    if !(0.0..=100.0).contains(&n) {
                        bail!("invalid focus {s:?}: {n} is not between 0 and 100");
                    }
                    Ok(n)
                };
                Ok(Focus {
                    x: pct(x)?,
                    y: pct(y)?,
                })
            }
        }
    }
}

/// When the platform sizes were last checked against the platforms' own documentation
/// (sources: docs/guides/crops.md).
pub const SIZES_CHECKED: &str = "2026-12";

/// (name, width, height, description)
const BUILT_IN: &[(&str, u32, u32, &str)] = &[
    // Web / SEO
    ("16x9", 1600, 900, "16:9, e.g. Google Recipe/Article image"),
    ("4x3", 1600, 1200, "4:3, e.g. Google Recipe/Article image"),
    ("1x1", 1200, 1200, "1:1, e.g. Google Recipe/Article image"),
    ("og", 1200, 630, "Open Graph / link preview"),
    ("pin", 1000, 1500, "Pinterest standard pin (2:3)"),
    // Platforms. Sources and how far each size is official: docs/guides/crops.md.
    (
        "linkedin-post",
        1200,
        627,
        "LinkedIn post / link image, landscape 1.91:1",
    ),
    ("linkedin-square", 1200, 1200, "LinkedIn post, square"),
    (
        "linkedin-portrait",
        1080,
        1350,
        "LinkedIn post, portrait 4:5",
    ),
    ("linkedin-cover", 1512, 256, "LinkedIn company page cover"),
    (
        "linkedin-banner",
        1584,
        396,
        "LinkedIn profile background (banner)",
    ),
    ("facebook-link", 1200, 630, "Facebook link / share image"),
    ("facebook-square", 1440, 1440, "Facebook feed, square"),
    (
        "facebook-portrait",
        1440,
        1800,
        "Facebook feed, portrait 4:5",
    ),
    ("facebook-story", 1440, 2560, "Facebook story 9:16"),
    (
        "facebook-cover",
        1702,
        630,
        "Facebook page cover (twice the 851×315 display size)",
    ),
    ("instagram-square", 1080, 1080, "Instagram post, square"),
    (
        "instagram-portrait",
        1080,
        1350,
        "Instagram post, portrait 4:5",
    ),
    (
        "instagram-portrait-3x4",
        1080,
        1440,
        "Instagram post, portrait 3:4",
    ),
    (
        "instagram-landscape",
        1080,
        566,
        "Instagram post, landscape 1.91:1",
    ),
    ("instagram-story", 1080, 1920, "Instagram story / reel 9:16"),
    ("gbp-post", 1200, 900, "Google Business Profile post 4:3"),
    ("gbp-cover", 1080, 608, "Google Business Profile cover 16:9"),
    ("gbp-logo", 720, 720, "Google Business Profile logo"),
    ("x-post", 1200, 628, "X post image 1.91:1"),
    ("x-square", 1200, 1200, "X post image, square"),
    ("x-header", 1500, 500, "X profile header 3:1"),
    ("youtube-thumbnail", 1280, 720, "YouTube thumbnail 16:9"),
];

/// (name, presets, description)
const BUILT_IN_PROFILES: &[(&str, &[&str], &str)] = &[
    (
        "web-seo",
        &["og", "16x9", "4x3", "1x1"],
        "Open Graph plus Google's three image ratios",
    ),
    (
        "recipe",
        &["16x9", "4x3", "1x1"],
        "Google Recipe structured data images",
    ),
    (
        "linkedin",
        &[
            "linkedin-post",
            "linkedin-square",
            "linkedin-portrait",
            "linkedin-cover",
            "linkedin-banner",
        ],
        "all LinkedIn formats",
    ),
    (
        "facebook",
        &[
            "facebook-link",
            "facebook-square",
            "facebook-portrait",
            "facebook-story",
            "facebook-cover",
        ],
        "all Facebook formats",
    ),
    (
        "instagram",
        &[
            "instagram-square",
            "instagram-portrait",
            "instagram-portrait-3x4",
            "instagram-landscape",
            "instagram-story",
        ],
        "all Instagram formats",
    ),
    (
        "google-business",
        &["gbp-post", "gbp-cover", "gbp-logo"],
        "all Google Business Profile formats",
    ),
    ("x", &["x-post", "x-square", "x-header"], "all X formats"),
    ("pinterest", &["pin"], "Pinterest standard pin"),
    ("youtube", &["youtube-thumbnail"], "YouTube thumbnail"),
    (
        "social",
        &[
            "og",
            "linkedin-post",
            "linkedin-square",
            "facebook-portrait",
            "instagram-portrait",
            "instagram-story",
            "x-post",
            "pin",
        ],
        "the usual post formats of the big networks (no covers or banners)",
    ),
];

/// Presets and profiles: the built-in ones, extended or replaced by a preset file.
#[derive(Debug, Clone)]
pub struct Registry {
    pub presets: BTreeMap<String, Preset>,
    pub profiles: BTreeMap<String, (Vec<String>, String)>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetFile {
    #[serde(default)]
    presets: BTreeMap<String, PresetEntry>,
    #[serde(default)]
    profiles: BTreeMap<String, ProfileEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetEntry {
    width: u32,
    height: u32,
    #[serde(default)]
    focus: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ProfileEntry {
    List(Vec<String>),
    Full {
        presets: Vec<String>,
        #[serde(default)]
        description: Option<String>,
    },
}

fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl Registry {
    pub fn built_in() -> Self {
        let presets = BUILT_IN
            .iter()
            .map(|&(name, width, height, description)| {
                let p = Preset {
                    name: name.into(),
                    width,
                    height,
                    focus: None,
                    description: description.into(),
                };
                (name.to_string(), p)
            })
            .collect();
        let profiles = BUILT_IN_PROFILES
            .iter()
            .map(|&(name, list, d)| {
                let list = list.iter().map(|s| s.to_string()).collect();
                (name.to_string(), (list, d.to_string()))
            })
            .collect();
        Registry { presets, profiles }
    }

    /// Add the presets and profiles of a preset file (YAML or JSON); same names replace.
    pub fn extend_from_str(&mut self, text: &str, file: &str) -> Result<()> {
        let parsed: PresetFile = if file.ends_with(".json") {
            serde_json::from_str(text).with_context(|| format!("invalid preset file {file}"))?
        } else {
            serde_saphyr::from_str(text).with_context(|| format!("invalid preset file {file}"))?
        };
        for (name, e) in parsed.presets {
            if !valid_name(&name) {
                bail!("{file}: invalid preset name {name:?} (letters, digits, '-', '_', '.')");
            }
            if e.width == 0 || e.height == 0 || e.width > 16384 || e.height > 16384 {
                bail!("{file}: preset {name}: width and height must be 1 to 16384");
            }
            let focus = e
                .focus
                .as_deref()
                .map(Focus::parse)
                .transpose()
                .with_context(|| format!("{file}: preset {name}"))?;
            let description = e.description.unwrap_or_else(|| format!("from {file}"));
            let p = Preset {
                name: name.clone(),
                width: e.width,
                height: e.height,
                focus,
                description,
            };
            self.presets.insert(name, p);
        }
        for (name, e) in parsed.profiles {
            if !valid_name(&name) {
                bail!("{file}: invalid profile name {name:?} (letters, digits, '-', '_', '.')");
            }
            let (list, d) = match e {
                ProfileEntry::List(l) => (l, None),
                ProfileEntry::Full {
                    presets,
                    description,
                } => (presets, description),
            };
            if list.is_empty() {
                bail!("{file}: profile {name} lists no presets");
            }
            self.profiles
                .insert(name, (list, d.unwrap_or_else(|| format!("from {file}"))));
        }
        // Every profile must resolve, also the built-in ones a file may have broken.
        for name in self.profiles.keys() {
            self.expand(name, &mut Vec::new(), &mut Vec::new())
                .with_context(|| format!("{file}: profile {name}"))?;
        }
        Ok(())
    }

    /// Built-in presets plus the preset file: `explicit`, else `$IMGEN_CROPS`, else
    /// `./imgen.crops.yaml`, else `~/.imgen/crops.yaml`. A missing default file is no error.
    pub fn load(explicit: Option<&Path>) -> Result<Self> {
        let mut reg = Self::built_in();
        let path = match explicit {
            Some(p) => Some(p.to_path_buf()),
            None => default_file(),
        };
        if let Some(path) = path {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("Failed to read preset file {}", path.display()))?;
            reg.extend_from_str(&text, &path.display().to_string())?;
        }
        Ok(reg)
    }

    fn expand(&self, name: &str, stack: &mut Vec<String>, out: &mut Vec<String>) -> Result<()> {
        if self.presets.contains_key(name) {
            if !out.iter().any(|o| o == name) {
                out.push(name.to_string());
            }
            return Ok(());
        }
        let Some((list, _)) = self.profiles.get(name) else {
            bail!("unknown crop preset or profile {name:?} (see `imgen crop --list`)");
        };
        if stack.iter().any(|s| s == name) {
            bail!("profile {name} includes itself");
        }
        stack.push(name.to_string());
        for item in list {
            self.expand(item, stack, out)?;
        }
        stack.pop();
        Ok(())
    }

    /// Turn `--crops` items (`og`, `linkedin`, `x-header@top`, `og@50:30`) into crop specs, in
    /// order, without duplicates. A focus after `@` applies to every preset of that item.
    pub fn resolve(&self, items: &[String]) -> Result<Vec<CropSpec>> {
        let mut specs: Vec<CropSpec> = Vec::new();
        for item in items.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let (name, focus) = match item.split_once('@') {
                Some((n, f)) => (n, Some(Focus::parse(f)?)),
                None => (item, None),
            };
            let mut names = Vec::new();
            self.expand(name, &mut Vec::new(), &mut names)?;
            for n in names {
                let preset = self.presets[&n].clone();
                let focus = focus.or(preset.focus);
                match specs.iter_mut().find(|s| s.preset.name == n) {
                    // A later, explicit focus wins over an earlier implicit one.
                    Some(s) => s.focus = focus.or(s.focus),
                    None => specs.push(CropSpec { preset, focus }),
                }
            }
        }
        if specs.is_empty() {
            bail!("no crop presets given");
        }
        Ok(specs)
    }
}

fn default_file() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os(PRESET_ENV).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(v));
    }
    let local = PathBuf::from(PRESET_FILE);
    if local.is_file() {
        return Some(local);
    }
    let home = PathBuf::from(std::env::var_os("HOME")?).join(".imgen/crops.yaml");
    home.is_file().then_some(home)
}

/// One preset to cut, with the focus the request gave it (if any).
#[derive(Debug, Clone, PartialEq)]
pub struct CropSpec {
    pub preset: Preset,
    pub focus: Option<Focus>,
}

/// The window cut from the master.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// The largest window with the aspect ratio `tw:th` inside a `sw×sh` master, centred on the
/// focus as far as the edges allow.
pub fn window(sw: u32, sh: u32, tw: u32, th: u32, focus: Focus) -> Window {
    let (sw64, sh64, tw64, th64) = (sw as u64, sh as u64, tw as u64, th as u64);
    // Compare sw/sh with tw/th without floating point.
    let (width, height) = if sw64 * th64 > tw64 * sh64 {
        // Master is wider: keep the full height.
        let w = ((sh64 * tw64 + th64 / 2) / th64).clamp(1, sw64) as u32;
        (w, sh)
    } else {
        let h = ((sw64 * th64 + tw64 / 2) / tw64).clamp(1, sh64) as u32;
        (sw, h)
    };
    let place = |size: u32, win: u32, pct: f64| -> u32 {
        let centre = size as f64 * pct / 100.0;
        let start = (centre - win as f64 / 2.0).round();
        start.clamp(0.0, (size - win) as f64) as u32
    };
    Window {
        x: place(sw, width, focus.x),
        y: place(sh, height, focus.y),
        width,
        height,
    }
}

/// What one crop produced.
#[derive(Debug, Clone, PartialEq)]
pub struct CropResult {
    pub preset: String,
    pub path: PathBuf,
    pub window: Window,
    pub width: u32,
    pub height: u32,
    /// The window was smaller than the preset; see `upscaled`.
    pub too_small: bool,
    /// Scaled up to the preset size (only with `upscale`).
    pub upscaled: bool,
}

/// How to write the crops.
#[derive(Debug, Clone, PartialEq)]
pub struct CropRun {
    /// Folder for the crops; `None` = the master's folder.
    pub dir: Option<PathBuf>,
    /// Replaces `{name}`; `None` = the master's file stem.
    pub name: Option<String>,
    pub pattern: String,
    pub quality: f32,
    /// Focus for presets that have none of their own.
    pub focus: Focus,
    pub upscale: bool,
}

impl Default for CropRun {
    fn default() -> Self {
        CropRun {
            dir: None,
            name: None,
            pattern: DEFAULT_PATTERN.into(),
            quality: DEFAULT_QUALITY,
            focus: Focus::CENTER,
            upscale: false,
        }
    }
}

fn file_name(pattern: &str, name: &str, p: &Preset) -> Result<String> {
    let f = pattern
        .replace("{name}", name)
        .replace("{preset}", &p.name)
        .replace("{width}", &p.width.to_string())
        .replace("{height}", &p.height.to_string());
    if f.contains(['/', '\\']) || f.contains('{') || f.is_empty() || f == "." || f == ".." {
        bail!(
            "crop file name pattern {pattern:?} must give a plain file name and may only use \
             {{name}}, {{preset}}, {{width}} and {{height}}"
        );
    }
    Ok(if f.to_ascii_lowercase().ends_with(".webp") {
        f
    } else {
        format!("{f}.webp")
    })
}

/// Cut one preset out of a decoded master.
pub fn crop_image(
    img: &DynamicImage,
    preset: &Preset,
    focus: Focus,
    upscale: bool,
) -> (DynamicImage, Window, bool) {
    let w = window(
        img.width(),
        img.height(),
        preset.width,
        preset.height,
        focus,
    );
    let cut = img.crop_imm(w.x, w.y, w.width, w.height);
    let too_small = w.width < preset.width || w.height < preset.height;
    let exact = (w.width, w.height) == (preset.width, preset.height);
    let out = if exact || (too_small && !upscale) {
        cut
    } else {
        cut.resize_exact(preset.width, preset.height, FilterType::Lanczos3)
    };
    (out, w, too_small)
}

/// Cut every spec out of the master file and write the crops. Warnings go to `warn`.
pub fn run_crops(
    master: &Path,
    specs: &[CropSpec],
    opts: &CropRun,
    warn: &mut dyn FnMut(String),
) -> Result<Vec<CropResult>> {
    let img = image::ImageReader::open(master)
        .with_context(|| format!("Failed to open {}", master.display()))?
        .with_guessed_format()
        .context("Failed to guess image format")?
        .decode()
        .with_context(|| format!("Failed to decode {}", master.display()))?;
    let name = match &opts.name {
        Some(n) => n.clone(),
        None => master
            .file_stem()
            .and_then(|s| s.to_str())
            .context("the master's file name is not UTF-8; set --crop-name")?
            .to_string(),
    };
    let dir = match &opts.dir {
        Some(d) => d.clone(),
        None => master.parent().map(Path::to_path_buf).unwrap_or_default(),
    };
    if !dir.as_os_str().is_empty() {
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("Failed to create directory {}", dir.display()))?;
    }
    let master_canon = master.canonicalize().ok();

    let mut results = Vec::new();
    for spec in specs {
        let p = &spec.preset;
        let path = dir.join(file_name(&opts.pattern, &name, p)?);
        if master_canon.is_some() && path.canonicalize().ok() == master_canon {
            bail!(
                "crop {} would overwrite the master {}; choose another --crop-dir or pattern",
                p.name,
                master.display()
            );
        }
        let focus = spec.focus.unwrap_or(opts.focus);
        let (out, w, too_small) = crop_image(&img, p, focus, opts.upscale);
        if too_small {
            warn(format!(
                "warning: {} needs {}×{} but the master only has a {}×{} window for it; {}",
                p.name,
                p.width,
                p.height,
                w.width,
                w.height,
                if opts.upscale {
                    "scaled up (--crop-upscale)"
                } else {
                    "written at that size, not scaled up (use a larger master or --crop-upscale)"
                }
            ));
        }
        let rgba = DynamicImage::ImageRgba8(out.to_rgba8());
        let encoder = webp::Encoder::from_image(&rgba)
            .map_err(|e| anyhow::anyhow!("WebP encoder error: {e}"))?;
        let data = encoder.encode(opts.quality);
        std::fs::write(&path, &*data)
            .with_context(|| format!("Failed to write {}", path.display()))?;
        results.push(CropResult {
            preset: p.name.clone(),
            path,
            window: w,
            width: out.width(),
            height: out.height(),
            too_small,
            upscaled: too_small && opts.upscale,
        });
    }
    Ok(results)
}

// ---- command line ----

const CROPS_HELP: &str = "Cut these presets or profiles out of the image, comma-separated \
(e.g. 16x9,4x3,1x1,og,pin or web-seo,linkedin). `name@focus` sets the focus for one item \
(x-header@top, og@50:30). List them with `imgen crop --list`.\n\n\
Planning several crops: generate a square master of at least 2048×2048 px with the main subject \
in the middle and some margin around it, so that wide formats (banners, covers) and tall ones \
(pins, stories) can all be cut from it.";

/// Crop options shared by generation (`--crops`) and `imgen crop`.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct CropFlags {
    #[arg(long, value_delimiter = ',', value_name = "PRESETS", help_heading = "Crops",
          help = "Cut these presets/profiles out of the image (comma-separated); see --help",
          long_help = CROPS_HELP)]
    pub crops: Vec<String>,

    /// Focus of the crop window: center, top, bottom, left, right, top-left, … or X:Y in percent
    /// [default: center].
    #[arg(long, value_name = "FOCUS", help_heading = "Crops")]
    pub focus: Option<String>,

    /// Folder for the crops [default: the master's folder].
    #[arg(long, value_name = "DIR", help_heading = "Crops")]
    pub crop_dir: Option<PathBuf>,

    /// Replaces {name} in the file name pattern [default: the master's file stem].
    #[arg(long, value_name = "NAME", help_heading = "Crops")]
    pub crop_name: Option<String>,

    /// File name pattern; placeholders {name}, {preset}, {width}, {height}.
    #[arg(long, value_name = "PATTERN", default_value = DEFAULT_PATTERN, help_heading = "Crops")]
    pub crop_pattern: String,

    /// WebP quality of the crops (0-100).
    #[arg(long, value_name = "Q", default_value_t = DEFAULT_QUALITY, help_heading = "Crops")]
    pub crop_quality: f32,

    /// Scale a crop up to the preset size when the master is too small for it (default: write it
    /// smaller, same aspect ratio, with a warning).
    #[arg(long, help_heading = "Crops")]
    pub crop_upscale: bool,

    /// Preset file (YAML or JSON) [default: $IMGEN_CROPS, ./imgen.crops.yaml, ~/.imgen/crops.yaml].
    #[arg(long, value_name = "FILE", help_heading = "Crops")]
    pub crop_presets: Option<PathBuf>,
}

impl CropFlags {
    /// The write options; `focus` is the fallback for presets without a focus of their own.
    pub fn run_options(&self, focus: Option<&str>) -> Result<CropRun> {
        if !(0.0..=100.0).contains(&self.crop_quality) {
            bail!("--crop-quality must be between 0 and 100");
        }
        let focus = match focus.or(self.focus.as_deref()) {
            Some(f) => Focus::parse(f)?,
            None => Focus::CENTER,
        };
        // Checks the pattern once, before anything is generated.
        let probe = Preset {
            name: "p".into(),
            width: 1,
            height: 1,
            focus: None,
            description: String::new(),
        };
        file_name(&self.crop_pattern, "n", &probe)?;
        Ok(CropRun {
            dir: self.crop_dir.clone(),
            name: self.crop_name.clone(),
            pattern: self.crop_pattern.clone(),
            quality: self.crop_quality,
            focus,
            upscale: self.crop_upscale,
        })
    }
}

/// Cut presets out of an existing image (e.g. a generated master).
#[derive(Debug, clap::Args)]
#[command(
    after_long_help = "Planning several crops: a square master of at least 2048×2048 px \
with the main subject in the middle and some margin works for wide and tall formats alike."
)]
pub struct CropArgs {
    /// The master image (PNG, JPEG, WebP, …).
    #[arg(value_name = "MASTER", required_unless_present = "list")]
    pub master: Option<PathBuf>,

    /// List the presets and profiles (built-in and from the preset file) and exit.
    #[arg(long)]
    pub list: bool,

    #[command(flatten)]
    pub flags: CropFlags,
}

/// Print what a crop run wrote; warnings go to stderr.
pub fn apply(master: &Path, specs: &[CropSpec], opts: &CropRun) -> Result<Vec<CropResult>> {
    let results = run_crops(master, specs, opts, &mut |w| eprintln!("{w}"))?;
    for r in &results {
        eprintln!(
            "Cropped {} → {} ({}×{})",
            r.preset,
            r.path.display(),
            r.width,
            r.height
        );
    }
    Ok(results)
}

pub fn list(reg: &Registry) -> String {
    let mut s = format!(
        "Presets (platform sizes checked {SIZES_CHECKED}; sources: \
         https://casoon.github.io/imgen/docs/guides/crops/):\n"
    );
    for p in reg.presets.values() {
        s.push_str(&format!(
            "  {:<24} {:>5}×{:<5} {}\n",
            p.name, p.width, p.height, p.description
        ));
    }
    s.push_str("\nProfiles:\n");
    for (name, (list, d)) in &reg.profiles {
        s.push_str(&format!(
            "  {name:<24} {}\n  {:<24} ({d})\n",
            list.join(", "),
            ""
        ));
    }
    s
}

pub fn run(args: &CropArgs) -> Result<()> {
    let reg = Registry::load(args.flags.crop_presets.as_deref())?;
    if args.list {
        print!("{}", list(&reg));
        return Ok(());
    }
    let master = args.master.as_deref().expect("clap requires MASTER");
    if args.flags.crops.is_empty() {
        bail!("--crops is required (e.g. --crops 16x9,4x3,1x1,og,pin); see `imgen crop --list`");
    }
    let specs = reg.resolve(&args.flags.crops)?;
    let opts = args.flags.run_options(None)?;
    apply(master, &specs, &opts)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::testutil::TempDir;

    fn preset(w: u32, h: u32) -> Preset {
        Preset {
            name: format!("{w}x{h}"),
            width: w,
            height: h,
            focus: None,
            description: String::new(),
        }
    }

    /// A master whose pixels encode their own position, so a crop shows where it was cut.
    fn master(dir: &Path, w: u32, h: u32) -> PathBuf {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, 0])
        });
        let path = dir.join("master.png");
        img.save(&path).unwrap();
        path
    }

    #[test]
    fn window_keeps_the_aspect_ratio_and_the_largest_size() {
        // Square master, wide target: full width, height from the ratio.
        let w = window(2048, 2048, 1200, 630, Focus::CENTER);
        assert_eq!((w.width, w.height), (2048, 1075));
        assert_eq!((w.x, w.y), (0, 487));
        // Square master, tall target: full height.
        let w = window(2048, 2048, 1000, 1500, Focus::CENTER);
        assert_eq!((w.width, w.height), (1365, 2048));
        assert_eq!(w.x, 342);
        // Same ratio: the whole master.
        let w = window(3200, 1800, 1600, 900, Focus::CENTER);
        assert_eq!(
            w,
            Window {
                x: 0,
                y: 0,
                width: 3200,
                height: 1800
            }
        );
        // Every built-in preset stays within one percent of its ratio on a 2048 master.
        for p in Registry::built_in().presets.values() {
            let w = window(2048, 2048, p.width, p.height, Focus::CENTER);
            let want = p.width as f64 / p.height as f64;
            let got = w.width as f64 / w.height as f64;
            assert!(
                (got / want - 1.0).abs() < 0.01,
                "{}: {got} vs {want}",
                p.name
            );
            assert!(
                w.x + w.width <= 2048 && w.y + w.height <= 2048,
                "{}",
                p.name
            );
        }
    }

    #[test]
    fn focus_moves_the_window_and_stops_at_the_edges() {
        // 3:1 out of a square: a 2000×667 window that can move vertically.
        let at = |f: &str| window(2000, 2000, 1500, 500, Focus::parse(f).unwrap());
        assert_eq!((at("top").width, at("top").height), (2000, 667));
        assert_eq!(at("top").y, 0);
        assert_eq!(at("bottom").y, 1333);
        assert_eq!(at("center").y, 667);
        assert_eq!(at("50:30").y, 267); // centred on y = 600
        assert_eq!(at("50:5").y, 0, "clamped at the top edge");
        assert_eq!(at("50:95").y, 1333, "clamped at the bottom edge");
        // On the free axis of a tall crop, x follows the focus.
        let w = window(2000, 1000, 500, 1000, Focus::parse("right").unwrap());
        assert_eq!(w.x, 1500);
        let w = window(2000, 1000, 500, 1000, Focus::parse("25:50").unwrap());
        assert_eq!(w.x, 250);
    }

    #[test]
    fn focus_parses_names_and_percentages_and_refuses_the_rest() {
        assert_eq!(Focus::parse("CENTER").unwrap(), Focus::CENTER);
        assert_eq!(Focus::parse("top-left").unwrap(), Focus { x: 0.0, y: 0.0 });
        assert_eq!(Focus::parse("30%:70%").unwrap(), Focus { x: 30.0, y: 70.0 });
        for bad in ["middle-ish", "50", "50:101", "-1:5", "a:b"] {
            assert!(Focus::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn profiles_expand_in_order_without_duplicates_and_keep_explicit_focus() {
        let reg = Registry::built_in();
        let specs = reg
            .resolve(&["og".into(), "web-seo".into(), "x-header@top".into()])
            .unwrap();
        let names: Vec<&str> = specs.iter().map(|s| s.preset.name.as_str()).collect();
        assert_eq!(names, ["og", "16x9", "4x3", "1x1", "x-header"]);
        assert_eq!(specs[4].focus, Some(Focus { x: 50.0, y: 0.0 }));
        assert_eq!(specs[0].focus, None);

        // A focus on a profile applies to all of its presets.
        let specs = reg.resolve(&["recipe@bottom".into()]).unwrap();
        assert!(specs
            .iter()
            .all(|s| s.focus == Some(Focus { x: 50.0, y: 100.0 })));

        let e = reg.resolve(&["og".into(), "nope".into()]).unwrap_err();
        assert!(e.to_string().contains("nope"), "{e}");
        assert!(reg.resolve(&[]).is_err());
        // Every built-in profile resolves.
        for name in reg.profiles.keys() {
            reg.resolve(std::slice::from_ref(name)).unwrap();
        }
    }

    #[test]
    fn requested_web_presets_have_their_sizes() {
        let reg = Registry::built_in();
        let size = |n: &str| (reg.presets[n].width, reg.presets[n].height);
        assert_eq!(size("16x9"), (1600, 900));
        assert_eq!(size("4x3"), (1600, 1200));
        assert_eq!(size("1x1"), (1200, 1200));
        assert_eq!(size("og"), (1200, 630));
        assert_eq!(size("pin"), (1000, 1500));
    }

    #[test]
    fn preset_file_adds_and_replaces_and_is_checked() {
        let mut reg = Registry::built_in();
        reg.extend_from_str(
            "presets:\n  hero: { width: 2400, height: 1000, focus: top }\n  og: { width: 1200, height: 628 }\n\
             profiles:\n  blog: [hero, og, pin]\n  all: { presets: [blog, recipe], description: x }\n",
            "imgen.crops.yaml",
        )
        .unwrap();
        assert_eq!(reg.presets["og"].height, 628);
        let specs = reg.resolve(&["all".into()]).unwrap();
        let names: Vec<&str> = specs.iter().map(|s| s.preset.name.as_str()).collect();
        assert_eq!(names, ["hero", "og", "pin", "16x9", "4x3", "1x1"]);
        assert_eq!(specs[0].focus, Some(Focus { x: 50.0, y: 0.0 }));

        let mut json = Registry::built_in();
        json.extend_from_str(r#"{"presets":{"sq":{"width":10,"height":10}}}"#, "c.json")
            .unwrap();
        assert!(json.presets.contains_key("sq"));

        for bad in [
            "presets:\n  bad/name: { width: 1, height: 1 }\n",
            "presets:\n  z: { width: 0, height: 1 }\n",
            "presets:\n  z: { width: 1, height: 1, colour: red }\n",
            "profiles:\n  loop: [loop]\n",
            "profiles:\n  p: [missing]\n",
            "profiles:\n  p: []\n",
        ] {
            assert!(
                Registry::built_in().extend_from_str(bad, "f.yaml").is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn crops_are_written_as_webp_in_size_and_named_by_the_pattern() {
        let dir = TempDir::new();
        let m = master(dir.path(), 2048, 2048);
        let reg = Registry::built_in();
        let specs = reg.resolve(&["og".into(), "pin".into()]).unwrap();
        let opts = CropRun {
            dir: Some(dir.path().join("out")),
            ..CropRun::default()
        };
        let mut warnings = Vec::new();
        let res = run_crops(&m, &specs, &opts, &mut |w| warnings.push(w)).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(res[0].path, dir.path().join("out/master-og.webp"));
        assert_eq!(res[1].path, dir.path().join("out/master-pin.webp"));
        for (r, (w, h)) in res.iter().zip([(1200, 630), (1000, 1500)]) {
            let img = image::open(&r.path).unwrap();
            assert_eq!((img.width(), img.height()), (w, h));
            assert_eq!(&std::fs::read(&r.path).unwrap()[8..12], b"WEBP");
            assert!(!r.too_small && !r.upscaled);
        }

        let opts = CropRun {
            name: Some("rezept".into()),
            pattern: "{name}_{width}x{height}".into(),
            ..CropRun::default()
        };
        let res = run_crops(&m, &specs[..1], &opts, &mut |_| {}).unwrap();
        assert_eq!(res[0].path, dir.path().join("rezept_1200x630.webp"));
    }

    #[test]
    fn focus_decides_which_part_of_the_master_ends_up_in_the_crop() {
        let dir = TempDir::new();
        let m = master(dir.path(), 1500, 1500);
        let reg = Registry::built_in();
        let mean_green = |focus: &str| {
            let specs = reg.resolve(&[format!("x-header@{focus}")]).unwrap();
            let opts = CropRun {
                name: Some(focus.replace(':', "_")),
                ..CropRun::default()
            };
            let r = run_crops(&m, &specs, &opts, &mut |_| {}).unwrap();
            let img = image::open(&r[0].path).unwrap().to_rgb8();
            img.pixels().map(|p| p.0[1] as u64).sum::<u64>() / img.pixels().len() as u64
        };
        // Green grows from top to bottom in the master.
        let (top, mid, bottom) = (
            mean_green("top"),
            mean_green("center"),
            mean_green("bottom"),
        );
        assert!(
            top < 50 && (100..160).contains(&mid) && bottom > 200,
            "{top} {mid} {bottom}"
        );
    }

    #[test]
    fn a_master_too_small_warns_and_is_not_scaled_up_unless_asked() {
        let dir = TempDir::new();
        let m = master(dir.path(), 1000, 1000);
        let reg = Registry::built_in();
        let specs = reg.resolve(&["16x9".into(), "x-header".into()]).unwrap();
        let mut warnings = Vec::new();
        let res = run_crops(&m, &specs, &CropRun::default(), &mut |w| warnings.push(w)).unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("16x9") && warnings[0].contains("1600×900"));
        // Written at the window's size, aspect ratio kept.
        assert_eq!((res[0].width, res[0].height), (1000, 563));
        assert_eq!((res[1].width, res[1].height), (1000, 333));
        assert!(res.iter().all(|r| r.too_small && !r.upscaled));

        let opts = CropRun {
            upscale: true,
            ..CropRun::default()
        };
        let res = run_crops(&m, &specs[..1], &opts, &mut |_| {}).unwrap();
        assert_eq!((res[0].width, res[0].height), (1600, 900));
        assert!(res[0].upscaled);
        let img = image::open(&res[0].path).unwrap();
        assert_eq!((img.width(), img.height()), (1600, 900));
    }

    #[test]
    fn crops_never_overwrite_the_master_and_patterns_stay_in_the_folder() {
        let dir = TempDir::new();
        let img = image::RgbImage::from_pixel(64, 64, image::Rgb([1, 2, 3]));
        let m = dir.path().join("a-og.webp");
        image::DynamicImage::ImageRgb8(img).save(&m).unwrap();
        let specs = Registry::built_in().resolve(&["og".into()]).unwrap();
        let opts = CropRun {
            name: Some("a".into()),
            ..CropRun::default()
        };
        let e = run_crops(&m, &specs, &opts, &mut |_| {}).unwrap_err();
        assert!(e.to_string().contains("overwrite the master"), "{e}");

        for bad in ["../{name}-{preset}", "{name}/{preset}", "{name}-{size}", ""] {
            assert!(file_name(bad, "n", &preset(1, 1)).is_err(), "{bad:?}");
        }
        assert_eq!(
            file_name("{preset}", "n", &preset(3, 2)).unwrap(),
            "3x2.webp"
        );
    }
}
