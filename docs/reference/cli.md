---
title: CLI reference
description: Arguments, defaults, environment, exit codes and time limits of the imgen binary.
order: 1
---

This page is the command line. The same functions are available as a Rust library
([Rust library](../library/)), as a local [HTTP API](../http-api/) (`imgen serve`, Cargo feature
`http-api`) and as an [MCP server](../mcp/) (`imgen mcp`, Cargo feature `mcp`); both servers are
left out of the standard binary. imgen is not published on crates.io, so there are no docs.rs
pages. The source is split into a few modules, see
[Inventory and architecture](../architecture/), in the
[repository](https://github.com/casoon/imgen).

## Usage

Captured from `imgen --help` (version 0.7.0):

```text
CLI tool to generate images via the Replicate API

Usage: imgen [OPTIONS] [PROMPT]
       imgen <COMMAND>

Commands:
  models    Manage local models (list, info, pull, verify, remove)
  init      Create an example project (manifest, model catalog entry, .gitignore line)
  validate  Validate a project manifest (structure, references, models, licenses)
  plan      Show what a build would create, update or skip, without running anything
  apply     Build what the plan says is needed
  generate  Build one scene
  status    Show built scenes and unfinished jobs
  review    Compare the candidates of each scene (assessments, ranking, decisions)
  select    Make a candidate the scene's image; optionally approve it
  approve   Approve the scene's current image, or take the approval back
  reject    Reject a candidate; it drops out of the ranking
  export    Export the selected images (optionally resized) with a storyboard manifest
  convert   Convert a JSON batch (--prompt-file) into a project manifest
  crop      Cut preset formats (16x9, og, pin, linkedin, …) out of an existing image
  help      Print this message or the help of the given subcommand(s)

Arguments:
  [PROMPT]
          Text prompt for image generation (ignored when --prompt-file is used)

Options:
      --prompt-file <FILE>
          JSON file containing an array of jobs

      --provider <PROVIDER>
          Cloud provider for prompt and batch jobs (token: REPLICATE_API_TOKEN, GEMINI_API_KEY, HF_API_KEY_ID + HF_API_KEY_SECRET, FAL_KEY, SEGMIND_API_KEY)
          
          [default: replicate]
          [possible values: replicate, gemini, higgsfield, fal, segmind]

      --model <MODEL>
          Model: "owner/name" on Replicate, model id on Gemini, endpoint id on Higgsfield and fal.ai, model slug on Segmind [default: black-forest-labs/flux-1.1-pro, gemini-nano-banana-3, higgsfield-ai/soul/v2/standard, fal-ai/flux/dev, flux-1.1-pro]

      --image <PATH>
          Input photo(s) the model edits or uses as reference (repeatable; Gemini only). Without --width/--height the result keeps the first photo's aspect ratio, at most 2048 px

      --width <WIDTH>
          Output width in pixels [default: 1024]

      --height <HEIGHT>
          Output height in pixels [default: 768]

      --out <OUT>
          Output file path (only used for single-prompt mode)
          
          [default: output.png]

      --webp [<WEBP>]
          Convert output to WebP with given quality (0-100). Omit value for default 80

  -h, --help
          Print help (see a summary with '-h')

  -V, --version
          Print version

Crops:
      --crops <PRESETS>
          Cut these presets or profiles out of the image, comma-separated (e.g. 16x9,4x3,1x1,og,pin or web-seo,linkedin). `name@focus` sets the focus for one item (x-header@top, og@50:30). List them with `imgen crop --list`.
          
          Planning several crops: generate a square master of at least 2048×2048 px with the main subject in the middle and some margin around it, so that wide formats (banners, covers) and tall ones (pins, stories) can all be cut from it.

      --focus <FOCUS>
          Focus of the crop window: center, top, bottom, left, right, top-left, … or X:Y in percent [default: center]

      --crop-dir <DIR>
          Folder for the crops [default: the master's folder]

      --crop-name <NAME>
          Replaces {name} in the file name pattern [default: the master's file stem]

      --crop-pattern <PATTERN>
          File name pattern; placeholders {name}, {preset}, {width}, {height}
          
          [default: {name}-{preset}.webp]

      --crop-quality <Q>
          WebP quality of the crops (0-100)
          
          [default: 80]

      --crop-upscale
          Scale a crop up to the preset size when the master is too small for it (default: write it smaller, same aspect ratio, with a warning)

      --crop-presets <FILE>
          Preset file (YAML or JSON) [default: $IMGEN_CROPS, ./imgen.crops.yaml, ~/.imgen/crops.yaml]
```

`--prompt-file` also accepts an object with `defaults` and `jobs`, see
[Prompt file format](../prompt-file/).

## Options

| Option | Default | Purpose |
| --- | --- | --- |
| `[PROMPT]` | – | Prompt for a single image. Required unless `--prompt-file` is given. |
| `--prompt-file <FILE>` | – | Run the jobs from a JSON file. |
| `--provider <PROVIDER>` | `replicate` | Cloud provider for prompt and batch jobs: `replicate`, `gemini`, `higgsfield`, `fal` or `segmind`. A job's own `provider` in a prompt file wins. |
| `--model <MODEL>` | the provider's default | Model: `owner/name` on Replicate (`black-forest-labs/flux-1.1-pro`), a model id on Gemini (`gemini-nano-banana-3`), an endpoint id on Higgsfield (`higgsfield-ai/soul/v2/standard`) and fal.ai (`fal-ai/flux/dev`), a slug on Segmind (`flux-1.1-pro`). In a batch it applies only to jobs of the `--provider` provider. See [Choosing a model](../../guides/models/). |
| `--image <PATH>` | – | Input photo the model edits or uses as reference; repeatable (up to 14). Gemini only: other providers refuse it. The photo is uploaded to Google. Without `--width`/`--height` the result keeps the first photo's aspect ratio, with the longer edge at most 2048 px. See [Edit your own photo with Gemini](../../guides/edit-photos/). |
| `--width <WIDTH>` | `1024` | Requested width in pixels. |
| `--height <HEIGHT>` | `768` | Requested height in pixels. |
| `--out <OUT>` | `output.png` | Output path in single-prompt mode. |
| `--webp [<WEBP>]` | off; `80` without a value | Save as WebP with this quality. |
| `--crops <PRESETS>` | – | Cut these presets/profiles out of each generated image as WebP. With `--focus`, `--crop-dir`, `--crop-name`, `--crop-pattern`, `--crop-quality`, `--crop-upscale`, `--crop-presets`; see [Crops](../../guides/crops/). |

## Subcommands

`imgen models` manages local models: `list`, `info`, `pull`, `verify`, `remove`. See
[Model catalog and store](../models/).

The project commands work on a manifest (`imgen.yaml`, see [Project manifest](../project/)) and
the build engine (see [Build engine](../build/)). `PROJECT` is a directory containing
`imgen.yaml` or the manifest file; it defaults to the current directory.

| Command | Purpose |
| --- | --- |
| `imgen init [DIR] [--model ID]` | Writes an example `imgen.yaml`, a model catalog entry (`imgen.catalog.json`, only for the default model) and adds `.imgen/` to `.gitignore`. Refuses to overwrite. |
| `imgen validate [PROJECT] [--catalog FILE] [--json]` | Checks structure, ids, references and files; with a catalog also resolves scenes, composes references and checks licenses. |
| `imgen plan [PROJECT] [--force SCENE]… [--json]` | Classifies every scene as create, update, unchanged, missing, blocked or orphan with reasons. Starts nothing, writes nothing, needs no token. |
| `imgen apply [PROJECT] [--force SCENE]… [--dry-run] [--retry-unclear] [--json]` | Runs the planned jobs. Without changes it runs 0 jobs. `--dry-run` prints the plan and stops. |
| `imgen generate SCENE [PROJECT] [--force] [--dry-run] [--retry-unclear] [--json]` | Builds one scene; other scenes are left alone. `--force` regenerates it regardless of the cache. |
| `imgen status [PROJECT] [--json]` | Shows built scenes (from `imgen.lock`) and unfinished or failed jobs (from `.imgen/`). Offline. |
| `imgen review [PROJECT] [--scene SCENE] [--weight CRITERION=N]… [--json]` | Compares the candidates of each scene: assessments, ranking, decisions and notes. Starts nothing; assessments and the ranking are advice. |
| `imgen select SCENE CANDIDATE [PROJECT] [--approve] [--note TEXT]` | Makes a candidate (start of its SHA-256 from `review`) the scene's image; with `--approve` it stays until you select another. A manual choice beats the ranking. |
| `imgen approve SCENE [PROJECT] [--release] [--note TEXT]` | Approves the scene's current image, or takes the approval back. |
| `imgen reject SCENE CANDIDATE [PROJECT] [--note TEXT]` | Rejects a candidate; it drops out of the ranking. Deletes nothing. |
| `imgen export --out DIR [PROJECT] [--size WxH] [--format png\|webp] [--quality N] [--scene SCENE]… [--approved-only] [--json]` | Exports the selected images as `<scene>.<ext>` with `storyboard.json`; optional deterministic resize and re-encoding as derived files. Originals stay. Exit `3` when scenes were skipped. See [Export](../build/#export). |
| `imgen crop MASTER --crops LIST [--focus F] [--crop-dir DIR] [--crop-name N] [--crop-pattern P] [--crop-quality Q] [--crop-upscale] [--crop-presets FILE]` | Cuts presets (`16x9`, `og`, `pin`, …) and profiles (`web-seo`, `linkedin`, …) out of an existing image as `{name}-{preset}.webp`. `imgen crop --list` shows all presets and profiles. See [Crops](../../guides/crops/). |
| `imgen layers IMAGE --out-dir DIR [--subjects LIST] [--size 1K\|2K\|4K] [--webp] [--force]` | Splits an image into an opaque background and transparent object layers (`layer-NN-<name>.png\|webp`, `layers.json`) with Nano Banana 3 on Gemini; needs `GEMINI_API_KEY`. The image is uploaded to Google and each layer is billed as one image. `--subjects` names 1 to 6 objects (comma-separated), `--webp` writes lossless WebP with alpha. Refuses to overwrite earlier layers without `--force`. See [Layers](../../guides/layers/). |
| `imgen video [PROMPT] --out FILE [--provider gemini\|higgsfield] [--model ID] [--duration S] [--aspect R] [--resolution RES] [--image FILE]… [--last-image FILE] [--audio] [--estimate] [--yes] [--force]` | Makes an MP4 clip from a prompt and optional start/end images with Gemini (`gemini-omni-1.2-flash`, default) or Higgsfield (Seedance 2.5, Kling O3); needs `GEMINI_API_KEY` or `HF_API_KEY_ID` and `HF_API_KEY_SECRET`. Prints a cost estimate first; over 1 USD, or without a terminal, it only starts with `--yes`; `--estimate` stops after the estimate. The images are uploaded to the provider. `--batch FILE [--out-dir DIR]` makes the clips of a video-lab JSON file (`clips[]` + `gemeinsam`). Gemini clips always have sound, Higgsfield clips only with `--audio`. Refuses to overwrite a file without `--force`. See [Videos](../../guides/videos/). |
| `imgen convert BATCH [--out FILE]` | Converts a JSON batch to a manifest, see [Prompt file format](../prompt-file/#convert-a-batch-to-a-project). |

`plan`, `apply` and `generate` also take:

- `--catalog FILE`: the model catalog. Default: `$IMGEN_CATALOG`, then `imgen.catalog.json` in the
  project directory, then `~/.imgen/catalog.json`.
- `--backend local|replicate`: choose the backend for this run. `replicate` is the cloud backend
  and choosing it is the explicit provider choice; without `--backend` the cloud backend is
  blocked (the plan says so) unless the manifest sets `backend.allow_cloud: true`. `local` runs
  on this machine through a worker and needs no consent, see [Local backend](#local-backend).
- `--json`: one JSON document on stdout. Progress, events and notes go to stderr, so the output
  can be piped.

- `--benchmarks FILE`, `--prices FILE`, `--hardware LABEL`, `--max-cost USD`: measured run times,
  the price list, the label measurements are looked up under and a spending limit for cloud
  jobs. See [Estimates and budget](../build/#estimates-and-budget). Unknown values stay
  unknown.

Only submitting needs `REPLICATE_API_TOKEN`; `plan`, `status`, `validate` and an `apply` with
nothing to run do not.

Because these are subcommands, a prompt that consists of exactly one of the words `models`,
`init`, `validate`, `plan`, `apply`, `generate`, `status`, `review`, `select`, `approve`, `reject`,
`export`, `layers`, `video` or `convert` is read as the subcommand.
Any other prompt, including these words inside a longer prompt, works as before.

### Local backend

`--backend local` runs jobs in a persistent worker process (see
[Local worker](../worker-protocol/)) and needs a catalog whose models have the backend
`local-worker`, installed with `imgen models pull`.

| Option | Meaning |
| --- | --- |
| `--worker FILE` | The worker script (`worker/imgen_worker.py`), or `$IMGEN_WORKER`. Required to run jobs, not to plan. |
| `--python PROGRAM` | Interpreter for the script, or `$IMGEN_PYTHON`; default `python3`. |
| `--engine mflux\|diffusers\|fake` | Engine inside the worker; default `mflux`. Routing only offers catalog models for that engine. `diffusers` runs on an NVIDIA GPU with torch and diffusers, see [Windows and Linux with NVIDIA](../../guides/windows-nvidia/). `fake` writes flat grey images for tests and accepts every catalog entry. |
| `--engine-params FILE` | JSON object: model id to engine parameters passed to the worker. |
| `--models-dir DIR` | Model store, or `$IMGEN_MODELS_DIR`, default `~/.imgen/models`. |
| `--memory-profile NAME` | Memory budget by name: `unified16`, `unified24`, `unified32`, `unified48` (Apple Silicon, shared memory) or `vram8`, `vram12`, `vram16`, `vram24` (dedicated GPU memory). Default: detected, see below. |
| `--memory-gib N` `--memory-kind unified\|vram` | Any other size, in GiB; both flags together. Not combinable with `--memory-profile`. |
| `--allow-downscale` | Explicit consent that a job which does not fit the budget runs smaller (same aspect ratio). Without it such a job is refused with the numbers. |

**Memory budget.** A job may use 75 % of unified memory or 90 % of VRAM (placeholders until
measured values exist). Without a flag imgen detects the memory: unified memory on macOS
(`sysctl -n hw.memsize`); on Windows and Linux the VRAM of the largest NVIDIA GPU
(`nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits`). Both programs run without
a shell. If `nvidia-smi` is missing or fails, or the system is another one, imgen stops and asks
for `--memory-profile` or `--memory-gib` with `--memory-kind`.

**Platform and engine.** Routing excludes a catalog model whose `platforms` do not list the host
(`macos-arm64`, `linux-x86_64`, `windows-x86_64`, `linux-arm64`, from the OS and CPU of the
binary) or whose `engine` is not the selected `--engine`; the plan says why (`not for
windows-x86_64`, `needs engine diffusers`). See [Model catalog](../models/).

The local backend is not used unless `--backend local` says so, and a cloud backend is not used
unless `--backend replicate` or the manifest says so: choosing one never enables the other.
The worker is stopped in order at the end of the run.

## Environment

| Variable | Purpose |
| --- | --- |
| `REPLICATE_API_TOKEN` | Replicate API token: required for `--provider replicate` (the default) and for projects built with `--backend replicate`, see [API token](../../getting-started/api-token/). Not needed for `imgen models`. |
| `GEMINI_API_KEY` | Google AI Studio key, required for `--provider gemini`. |
| `HF_API_KEY_ID`, `HF_API_KEY_SECRET` | Higgsfield API key id and secret, required for `--provider higgsfield`. |
| `FAL_KEY` | fal.ai API key, required for `--provider fal`. |
| `SEGMIND_API_KEY` | Segmind API key, required for `--provider segmind`. |
| `IMGEN_CATALOG` | Model catalog file for `imgen models` and the project commands (default `~/.imgen/catalog.json`; the project commands then use `imgen.catalog.json` in the project directory if there is one). |
| `IMGEN_MODELS_DIR` | Model store directory for `imgen models` and `--backend local` (default `~/.imgen/models`). |
| `IMGEN_WORKER`, `IMGEN_PYTHON` | Worker script and interpreter for `--backend local`. |
| `IMGEN_BENCHMARKS`, `IMGEN_PRICES` | Measurements and price list for the estimates. |

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Done: every image was saved, or (project commands) nothing is left to do. |
| `1` | Error: missing token or prompt, invalid prompt file or project, model lookup failed, at least one job failed. |
| `2` | Usage error (unknown option or subcommand, missing argument). |
| `3` | Project commands only: finished, but work remains: a scene is blocked (also by a budget or without a qualifying model), a job is still pending at the provider, its state is unknown (see `--retry-unclear`) or it was cancelled; `export`: a scene was skipped. |

Without a prompt and without `--prompt-file`:

```text
$ imgen
Error: Either a prompt argument or --prompt-file is required
```

## Time limits

| Limit | Value |
| --- | --- |
| Single HTTP request | 30 seconds |
| Polling interval | 2 seconds |
| Waiting for one image | 120 seconds, then the job fails |
| Retries on HTTP 429 | 5, delay from `Retry-After`, fallback 10 seconds |
