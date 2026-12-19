# imgen

imgen is a command-line tool for images and short videos. It generates images from a text prompt,
edits your own photo with a prompt, splits a photo into a background and transparent object layers,
and makes short MP4 clips from a prompt or a start image. It also crops one master image into many
formats and builds image series from a YAML manifest. Generation runs at a cloud provider (Replicate,
Google Gemini, Higgsfield, fal.ai or Segmind, chosen with `--provider`) or, for projects, with local models (experimental); images
are saved as PNG or WebP.

**Website and documentation:** [casoon.github.io/imgen](https://casoon.github.io/imgen/)

**Status:** in active development. Single prompts and JSON batches run against Replicate, Gemini,
Higgsfield, fal.ai or Segmind (one batch can mix them). Projects run against Replicate or the local backend, which is
experimental: MFLUX on Apple Silicon has run with FLUX.2 klein 4B, the diffusers engine for NVIDIA
has not yet run on real hardware.

## What it does

- **Generate images:** `imgen "A sunset over the ocean" --out sunset.png`, or a JSON
  prompt file with shared defaults. Default provider: Replicate, default model
  [black-forest-labs/flux-1.1-pro](https://replicate.com/black-forest-labs/flux-1.1-pro).
  Providers: `--provider replicate|gemini|higgsfield|fal|segmind`. Each needs an account and its own key in
  the environment (see [Setup](#setup)); on macOS imgen also reads the key from the keychain when
  the variable is unset.
- **Edit your own photo:** `--image foto.jpg` lets Gemini change your own photo (summer to winter,
  then and now) and keep the scene; the photo is uploaded to Google.
- **Layers:** `imgen layers` splits a photo into a background and transparent object layers for
  parallax effects, with Nano Banana 3 on Gemini.
- **Videos:** `imgen video` makes short MP4 clips from a prompt or a start image with Gemini or
  Higgsfield, after showing a cost estimate.
- **Crops:** one master image, many formats (Open Graph, Pinterest, 16:9 and more).
- **Projects:** a YAML manifest of scenes that is planned, built, reviewed and exported like
  software; only what changed is generated again.
- **Local models, library, HTTP API and MCP server** for the project workflow.

The site explains the first steps for beginners; the sections below list the details.

## Supported models

### Replicate (`--provider replicate`, default)

Any Replicate model that takes a `prompt` and outputs an image URL works. The model version and input schema are resolved automatically via the API.

| Model | Description | Speed | Text in images |
|-------|-------------|-------|----------------|
| `black-forest-labs/flux-1.1-pro` | FLUX Pro -- best quality (default) | ~4s | poor |
| `black-forest-labs/flux-1.1-pro-ultra` | FLUX Ultra -- highest resolution | ~6s | poor |
| `black-forest-labs/flux-schnell` | FLUX Schnell -- fast & cheap | ~1s | poor |
| `black-forest-labs/flux-dev` | FLUX Dev -- open-source variant | ~10s | poor |
| `ideogram-ai/ideogram-v3-quality` | Ideogram v3 -- best for text in images | ~10s | excellent |
| `stability-ai/sdxl` | Stable Diffusion XL | ~5s | poor |
| `stability-ai/stable-diffusion-3` | Stable Diffusion 3 | ~5s | moderate |

Aspect ratios are handled transparently. imgen reads each model's OpenAPI schema from the API and determines whether it uses `aspect_ratio` or raw `width`/`height` parameters:

- **`custom` supported** (e.g. FLUX Pro): exact pixel dimensions are sent as-is.
- **Fixed ratios only** (e.g. `16:9`, `3:4`, `1:1`): the closest matching ratio is selected automatically from the model's allowed values.
- **No `aspect_ratio` parameter**: `width` and `height` are passed directly.

### Gemini (`--provider gemini`)

Models are a fixed list, default `gemini-nano-banana-3`:

| Model | Size tiers |
|-------|------------|
| `gemini-nano-banana-3` (default) | 1K, 2K, 4K, 8K |
| `gemini-nano-banana-2.1` | 1K, 2K, 4K |
| `gemini-3.1-flash-image` | 1K, 2K, 4K |
| `gemini-3-pro-image` | 1K, 2K, 4K |
| `gemini-3.1-flash-lite-image` | 1K, 2K |
| `gemini-2.5-flash-image` | fixed size |

`--width` and `--height` select the closest allowed aspect ratio, and the longer side selects the
smallest size tier that covers it (capped at the model's largest). The image has the pixel size
Gemini delivers for that ratio and tier, not exactly `--width` x `--height`. Gemini always returns
PNG; WebP is converted locally. The call is synchronous with a 300-second HTTP timeout. Reference
images are not supported.

### Higgsfield (`--provider higgsfield`)

Models are a fixed list of endpoint ids, default `higgsfield-ai/soul/v2/standard`:

| Model | Resolution (longer side up to 1024 / above) |
|-------|---------------------------------------------|
| `higgsfield-ai/soul/v2/standard` (default) | 720p / 1080p |
| `recraft/v4.1/pro/text-to-image` | 2k / 2k |
| `xai/grok-imagine-image-2.0` | 1k / 2k |
| `z-image/turbo` | 1k / 2k |

As with Gemini, the closest allowed aspect ratio and the resolution tier are chosen from
`--width` and `--height`, so the pixel size is what Higgsfield delivers for them. Results that are
not PNG are converted to PNG, and WebP is converted locally. Reference images are not supported.

### fal.ai (`--provider fal`) and Segmind (`--provider segmind`)

fal.ai takes any endpoint id (default `fal-ai/flux/dev`), Segmind any model slug (default
`flux-1.1-pro`). The FLUX models of both get the exact size, seed and steps; other models only the
prompt, size and seed. Details and size limits:
[Choosing a model](https://casoon.github.io/imgen/docs/guides/models/).

## Installation

### Installer (macOS, Linux, Windows)

macOS or Linux (arm64 and x86_64):

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/casoon/imgen/releases/latest/download/imgen-installer.sh | sh
```

Windows (x64 and arm64), in PowerShell:

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/casoon/imgen/releases/latest/download/imgen-installer.ps1 | iex"
```

Both installers verify the SHA-256 checksum and put `imgen` into `~/.local/bin` (or
`$XDG_BIN_HOME`), adding that directory to `PATH` if it is missing. Set
`IMGEN_UNMANAGED_INSTALL=<dir>` to install into another directory without touching `PATH`. To
pin a release, replace `latest/download` with `download/v0.7.0`.

Official binaries come only from the GitHub releases of `casoon/imgen`, built there by the
release workflow, never on a developer machine. Every release file, the installers included, carries
a signed build provenance attestation, and each release has a CycloneDX SBOM (`imgen.cdx.xml`). To
verify a download by hand, check the hash and the attestation:

```bash
shasum -a 256 -c imgen-aarch64-apple-darwin.tar.gz.sha256
gh attestation verify imgen-aarch64-apple-darwin.tar.gz --repo casoon/imgen
```

### From crates.io or source

```bash
cargo install imgen-cli
```

The crate is called `imgen-cli` (the name `imgen` on crates.io belongs to another project); the
command it installs is `imgen`. From the latest source:

```bash
cargo install --git https://github.com/casoon/imgen
```

Or from a checkout:

```bash
cargo install --path .
```

imgen is not on crates.io — the crate named `imgen` there is a different project.

## Setup

Set the credentials of the provider you use. Each provider reads its own environment variables;
only the ones of the providers a run actually uses are needed.

```bash
# Replicate (default)
export REPLICATE_API_TOKEN="r8_your_token_here"

# Gemini (--provider gemini): AI Studio key
export GEMINI_API_KEY="your_ai_studio_key"

# Higgsfield (--provider higgsfield): key id and secret from console.higgsfield.ai
export HF_API_KEY_ID="your_key_id"
export HF_API_KEY_SECRET="your_key_secret"

# fal.ai (--provider fal)
export FAL_KEY="your_fal_key"

# Segmind (--provider segmind)
export SEGMIND_API_KEY="SG_your_key"
```

- **Gemini:** image output has no free tier; it needs the paid Gemini API tier. Google AI Pro and
  Ultra subscribers get monthly Google Cloud credits that can pay for it after a one-time $5
  prepayment, see [Google AI plans](https://ai.google.dev/gemini-api/docs/google-ai-plans).
- **Higgsfield:** the API has its own prepaid USD balance, separate from the website plans.

## Usage

### Single image

```bash
imgen "A sunset over the ocean" --out sunset.png
```

With custom dimensions:

```bash
imgen "A cat in space" --width 1920 --height 1080 --out cat.png
```

### Different model

```bash
imgen "A cat in space" --model stability-ai/sdxl --out cat.png
```

### Different provider

```bash
imgen "A cat in space" --provider gemini --out cat.png
imgen "A cat in space" --provider higgsfield --model z-image/turbo --out cat.png
imgen "A cat in space" --provider fal --model fal-ai/flux/schnell --out cat.png
imgen "A cat in space" --provider segmind --out cat.png
```

`--provider replicate|gemini|higgsfield|fal|segmind` (default `replicate`) applies to single prompts and
batches. Without `--model`, each provider uses its own default model.

### Batch mode

The prompt file supports two formats:

**Simple array** (all defaults from CLI):

```json
[
  { "prompt": "A mountain landscape", "out": "images/mountain.png" },
  { "prompt": "A cityscape at night", "out": "images/city.png" }
]
```

**Object with defaults** (shared settings for all jobs):

```json
{
  "defaults": {
    "model": "black-forest-labs/flux-schnell",
    "width": 1024,
    "height": 1024,
    "webp": 80
  },
  "jobs": [
    {
      "prompt": "A mountain landscape at sunset",
      "out": "images/mountain.png"
    },
    {
      "prompt": "A futuristic cityscape with neon lights",
      "out": "images/city.png",
      "width": 1920,
      "height": 1080
    },
    {
      "prompt": "A coffee shop interior",
      "out": "images/coffee.png",
      "model": "stability-ai/sdxl"
    }
  ]
}
```

Values in individual jobs override the defaults. Defaults override CLI flags.

**Several providers in one batch:** `provider` is set per job or in `defaults`. A model id belongs
to one provider, so `--model` applies only to jobs of the `--provider` provider; every other job
takes its own `model` or its provider's default. Each provider used needs its credentials.

```json
{
  "defaults": { "provider": "gemini", "webp": 80 },
  "jobs": [
    { "prompt": "A mountain landscape", "out": "images/mountain.png" },
    { "prompt": "A harbour at dawn", "out": "images/harbour.png", "model": "gemini-3-pro-image" },
    { "prompt": "A coffee shop interior", "out": "images/coffee.png", "provider": "replicate" },
    { "prompt": "A neon street", "out": "images/neon.png", "provider": "higgsfield", "model": "z-image/turbo" }
  ]
}
```

Run:

```bash
imgen --prompt-file prompts.json
```

Batch mode features:
- Progress is printed as `[1/5]`, `[2/5]`, … so you can track the current job.
- Output directories are created automatically if they don't exist.
- A failing job does **not** abort the remaining jobs -- all jobs run, and errors are reported at the end.

### WebP conversion

Convert output to WebP (default quality 80):

```bash
imgen "A sunset" --out sunset.webp --webp
```

With custom quality (0-100):

```bash
imgen "A sunset" --out sunset.webp --webp 60
```

The output file always gets a `.webp` extension regardless of the `--out` value. For example, `--out sunset.png --webp` produces `sunset.webp`.

Models that support server-side format selection (e.g. `flux-1.1-pro`) deliver the WebP directly from the API -- no local conversion needed. For all other models, imgen converts locally using the `webp` crate and replaces the original file. Works in batch mode too (via `defaults` or per-job `webp` field).

### Crops (one master, many formats)

Cut several formats out of one image instead of generating each one. Crops are WebP, named
`{name}-{preset}.webp`:

```bash
# while generating: a square master plus Open Graph, Google's 16:9/4:3/1:1 and a Pinterest pin
imgen "Fresh orange juice on a wooden table" --width 2048 --height 2048 \
  --out img/orangensaft.png --crops web-seo,pin

# from an existing image, with the focus moved up for a wide banner
imgen crop master.png --crops 16x9,4x3,1x1,og,pin,linkedin-banner@top --crop-dir public/images
```

- **Presets:** `16x9` (1600×900), `4x3` (1600×1200), `1x1` (1200×1200), `og` (1200×630),
  `pin` (1000×1500), plus LinkedIn, Facebook, Instagram, Google Business Profile, X and YouTube
  formats. **Profiles** such as `web-seo`, `recipe`, `linkedin` or `social` expand to several
  presets and go straight into `--crops`. `imgen crop --list` shows them all.
- **Focus:** `--focus center|top|bottom|left|right|top-left|…|X:Y` (percent), or per item
  `name@focus`.
- **Master too small** for a preset: the crop keeps the aspect ratio at the size the master
  allows, and imgen warns. `--crop-upscale` scales it to the exact size instead.
- **Plan the master:** square, at least 2048×2048 px, main subject in the middle with margin, so
  wide and tall formats can both be cut from it.
- Own presets and profiles: `imgen.crops.yaml` (or `--crop-presets`, `$IMGEN_CROPS`,
  `~/.imgen/crops.yaml`). Batch jobs take `crops` and `focus`.

Crops are available for single images, batches and `imgen crop`; the HTTP API and MCP server
(which work on project manifests) do not offer them yet. Details:
[Crops](https://casoon.github.io/imgen/docs/guides/crops/).

### Layers (split a photo into parallax layers)

`imgen layers` splits an existing image into an opaque background and transparent object layers
with Nano Banana 3 on Gemini (`GEMINI_API_KEY`). The photo is uploaded to Google and each layer is
billed as one image (about $0.05 at 2K):

```bash
imgen layers photo.jpg --out-dir public/parallax --subjects "person, bike" --webp
```

Details: [Layers](https://casoon.github.io/imgen/docs/guides/layers/).

### All options

```
Usage: imgen [OPTIONS] [PROMPT]

Arguments:
  [PROMPT]  Text prompt for image generation

Options:
      --prompt-file <FILE>  JSON file with jobs
      --provider <PROVIDER> Cloud provider: replicate, gemini, higgsfield, fal, segmind [default: replicate]
      --model <MODEL>       Model for the provider [default: the provider's default model]
      --width <WIDTH>       Output width in pixels [default: 1024]
      --height <HEIGHT>     Output height in pixels [default: 768]
      --out <OUT>           Output file path [default: output.png]
      --webp [<QUALITY>]    Convert to WebP (default quality: 80)
  -h, --help                Print help
  -V, --version             Print version
```

### Local models

`imgen models list|info|pull|verify|remove` manages models described by a versioned catalog
(`--catalog FILE`, `--store DIR`). Downloads are resumable and checked by SHA-256; nothing is sent
to a cloud service unless you choose one. See
[Model catalog and store](docs/reference/models.md).

### Projects

A project is a versioned YAML manifest (`imgen.yaml`: visual resources, scenes, profiles) that is
built like software: only what changed is generated again.

```bash
imgen init my-project                         # example manifest, model catalog entry, .gitignore line
imgen validate my-project                     # ids, references, cycles, files, licenses
imgen plan my-project --backend replicate     # what would run; nothing is sent
imgen apply my-project --backend replicate    # build; a second apply runs 0 jobs
imgen generate harbor my-project --force      # build one scene again
imgen status my-project                       # built scenes, unfinished jobs
imgen apply my-project --backend local --worker worker/imgen_worker.py   # on this machine
imgen review my-project                       # candidates, assessments, ranking
imgen select harbor ab12cd34 my-project --approve   # your choice beats the ranking
imgen export my-project --out dist --size 1920x1080 # selected images + storyboard.json
```

`--json` prints one JSON document on stdout (progress goes to stderr), `--dry-run` shows the plan
and stops. Exit codes: `0` done, `1` error or failed job, `2` usage, `3` finished with work left
(blocked, pending or unresolved scenes). Projects run with Replicate or the local backend only. A cloud backend only runs with `--backend replicate` or
`backend.allow_cloud: true` in the manifest; `--backend local` uses the persistent worker and
never sends anything out (`--allow-downscale` is the explicit consent to shrink a job that does
not fit the memory budget). A scene with `model: auto` gets its model by capability (a scene
with required references never gets a text-to-image-only model) and the plan says why. Run times
and cloud costs come from your own measurements and price list and are shown as unknown when
nothing backs them; `--max-cost` blocks cloud jobs before anything is sent. Scenes can choose
state variants (clothing, season, injury) without changing the base asset. See [Project manifest](docs/reference/project.md),
[Build engine](docs/reference/build.md) and [CLI reference](docs/reference/cli.md).

An existing JSON batch keeps working with `--prompt-file`. `imgen convert batch.json` turns it
into a project manifest without loss, or says what it cannot hold.

### Library, HTTP API and MCP

The crate is a Rust library with a thin binary: `imgen::api` plans and applies a project without
a command line (`cargo run --example library` shows it with a fake backend, no network). Two
front ends are left out of the standard binary and enabled with Cargo features:

```bash
cargo install --git https://github.com/casoon/imgen --features http-api,mcp
imgen serve --project my-project   # local HTTP API on 127.0.0.1:8750 (/v1/...), token for other addresses
imgen mcp --project my-project     # MCP tools over stdio: models, plan, generate, job status, cancel
```

Both only work on projects you register with `--project`, serve artifacts only from the project's
lockfile and never use a cloud backend unless the request names `cloud` explicitly. See
[Rust library](docs/reference/library.md), [HTTP API](docs/reference/http-api.md) and
[MCP server](docs/reference/mcp.md).

### Rate limiting & timeouts

imgen handles Replicate API rate limits automatically:

- On HTTP `429 Too Many Requests`, the `Retry-After` header is respected (fallback: 10 seconds).
- Up to 5 retries per request before giving up.
- Each image generation on Replicate times out after 120 seconds of polling (poll interval: 2 seconds). Higgsfield, fal.ai and Segmind poll for up to 300 seconds; Gemini answers in one request with a 300-second HTTP timeout.

## JSON schema

### Defaults (optional)

| Field    | Type   | Description                                       |
|----------|--------|---------------------------------------------------|
| `provider` | string | `replicate`, `gemini`, `higgsfield`, `fal` or `segmind` for all jobs |
| `model`  | string | Model for all jobs                                |
| `width`  | u32    | Default width for all jobs                        |
| `height` | u32    | Default height for all jobs                       |
| `webp`   | f32    | Convert all jobs to WebP with this quality (0-100)|

### Jobs

| Field    | Type   | Required | Description                                       |
|----------|--------|----------|---------------------------------------------------|
| `prompt` | string | yes      | Text prompt for image generation                  |
| `out`    | string | yes      | Output file path                                  |
| `width`  | u32    | no       | Image width (overrides default)                   |
| `height` | u32    | no       | Image height (overrides default)                  |
| `provider` | string | no     | `replicate`, `gemini` or `higgsfield` (overrides default) |
| `model`  | string | no       | Model (overrides default)                         |
| `webp`   | f32    | no       | Convert to WebP with this quality (overrides default) |

### Priority

Per-job value > `defaults` section > CLI flags (`--provider`, `--model`, `--width`, `--height`, `--webp`)

`--model` applies only to jobs whose provider equals `--provider`; other jobs fall back to their provider's default model.

## License

MIT
