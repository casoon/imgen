# imgen

CLI tool to generate images via the [Replicate API](https://replicate.com/). Works with any image generation model on Replicate.

**Status:** in active development. Single prompts, JSON batches and projects run against the
Replicate API; the local backend is experimental: MFLUX on Apple Silicon has run with FLUX.2 klein 4B,
the diffusers engine for NVIDIA has not yet run on real hardware.

**Website and documentation:** [casoon.github.io/imgen](https://casoon.github.io/imgen/)

Default model: [black-forest-labs/flux-1.1-pro](https://replicate.com/black-forest-labs/flux-1.1-pro)

## Supported models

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
pin a release, replace `latest/download` with `download/v0.5.0`.

Official binaries come only from the GitHub releases of `casoon/imgen`, built there by the
release workflow, never on a developer machine. To verify a download by hand, check the hash and
the signed build provenance:

```bash
shasum -a 256 -c imgen-aarch64-apple-darwin.tar.gz.sha256
gh attestation verify imgen-aarch64-apple-darwin.tar.gz --repo casoon/imgen
```

### From source

```bash
cargo install --git https://github.com/casoon/imgen
```

Or from a checkout:

```bash
cargo install --path .
```

imgen is not on crates.io — the crate named `imgen` there is a different project.

## Setup

Set your Replicate API token:

```bash
export REPLICATE_API_TOKEN="r8_your_token_here"
```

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

### All options

```
Usage: imgen [OPTIONS] [PROMPT]

Arguments:
  [PROMPT]  Text prompt for image generation

Options:
      --prompt-file <FILE>  JSON file with jobs
      --model <MODEL>       Replicate model (owner/name) [default: black-forest-labs/flux-1.1-pro]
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
(blocked, pending or unresolved scenes). A cloud backend only runs with `--backend replicate` or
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
- Each image generation times out after 120 seconds of polling (poll interval: 2 seconds).

## JSON schema

### Defaults (optional)

| Field    | Type   | Description                                       |
|----------|--------|---------------------------------------------------|
| `model`  | string | Replicate model for all jobs                      |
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
| `model`  | string | no       | Replicate model (overrides default)               |
| `webp`   | f32    | no       | Convert to WebP with this quality (overrides default) |

### Priority

Per-job value > `defaults` section > CLI flags (`--model`, `--width`, `--height`, `--webp`)

## License

MIT
