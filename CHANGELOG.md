# Changelog

All notable changes to this project are documented in this file. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- **CLI:** `--provider fal` runs prompt and batch jobs on fal.ai (default `fal-ai/flux/dev`, key in
  `FAL_KEY`), `--provider segmind` on Segmind (default `flux-1.1-pro`, key in `SEGMIND_API_KEY`).
  Details: [Choosing a model](https://casoon.github.io/imgen/docs/guides/models/).

### Changed

- **Pages:** the project site uses the current shared theme (0.30.3).
- **Site:** the start page opens with one ship's-deck photo, split with `imgen layers` into sky, sea
  and ship; the layers shift against each other as you scroll or move the mouse. It replaces the
  four lighthouse tiles.

## [0.7.0] - 2026-12-16

### Added

- **CLI:** `--image` passes your own photo to Gemini, which edits it as the prompt describes and
  keeps the rest of the scene (summer to winter, then and now). The result keeps the photo's aspect
  ratio unless `--width`/`--height` are set. Details:
  [Edit your own photo with Gemini](https://casoon.github.io/imgen/docs/guides/edit-photos/).
- **Install:** imgen is published on crates.io as `imgen-cli` (`cargo install imgen-cli`); the
  command stays `imgen`. Details:
  [Installation](https://casoon.github.io/imgen/docs/getting-started/installation/).

### Changed

- **Release:** the installers carry a signed build provenance attestation like the archives; each
  release adds a CycloneDX SBOM, and the binaries embed their dependency list for `cargo audit bin`.
  crates.io is published after the GitHub release exists.

### Fixed

- **Install:** `install.sh` honours `IMGEN_INSTALL_DIR` (or `INSTALL_DIR`) again and installs into
  that directory; `IMGEN_VERSION` pins a release like `VERSION`.

## [0.6.0] - 2026-12-16

### Added

- **Layers:** `imgen layers` splits a photo into an opaque background and transparent object
  layers with Nano Banana 3 (Gemini), e.g. for parallax. Details:
  [Layers](https://casoon.github.io/imgen/docs/guides/layers/).
- **Providers:** `--provider gemini` generates with Google's Gemini image models (Nano Banana 3 by
  default, key in `GEMINI_API_KEY`), `--provider higgsfield` with Higgsfield's API
  (`HF_API_KEY_ID`, `HF_API_KEY_SECRET`). Prompt files take `provider` per job or in `defaults`,
  so one batch can mix providers. Details: [Models](https://casoon.github.io/imgen/docs/guides/models/).
- **Security:** On macOS, API keys are read from the keychain when the environment variable is
  not set (service name = variable name, e.g. `GEMINI_API_KEY`). Details:
  [macOS keychain](https://casoon.github.io/imgen/docs/getting-started/api-token/#macos-keychain).

- **Video:** `imgen video` makes short MP4 clips from a prompt and optional start and end
  images with Gemini (Omni Flash) or Higgsfield (Seedance 2.5, Kling O3), shows a cost estimate
  first and can run a video-lab clip list (`--batch`). Details:
  [Videos](https://casoon.github.io/imgen/docs/guides/videos/).
### Changed

- **CLI:** `--model` has no fixed default any more; without it each provider uses its own
  default model (Replicate keeps `black-forest-labs/flux-1.1-pro`).
- **Security:** Google API keys (`AIza…`) are redacted from error output like the other tokens.

### Fixed

- **Providers:** a rate limit with a long `Retry-After` (a used-up daily quota) ends the job with
  the provider's message instead of waiting for hours.

## [0.5.0] - 2026-12-15

### Added

- **Crops:** `--crops` cuts several formats out of each generated image and `imgen crop` out of
  an existing one, as WebP. Built-in presets for web/SEO and common platform formats, profiles
  such as `web-seo` or `linkedin`, own presets in `imgen.crops.yaml`, adjustable focus.
  Details: [Crops](https://casoon.github.io/imgen/docs/guides/crops/).

## [0.4.3] - 2026-12-15

### Changed

- **Install:** releases are built with dist and ship an installer for macOS and Linux
  (`imgen-installer.sh`) and one for Windows (`imgen-installer.ps1`). New are Windows binaries
  (x64 and arm64); Linux binaries are now static (musl). The installers verify the checksum and
  install into `~/.local/bin` instead of `/usr/local/bin`; `IMGEN_UNMANAGED_INSTALL` replaces
  `IMGEN_INSTALL_DIR`. Archives now hold a folder with the binary, README, LICENSE and
  CHANGELOG. The old `install.sh` URL keeps working and runs the new installer.
  Details: [Installation](https://casoon.github.io/imgen/docs/getting-started/installation/).

## [0.4.2] - 2026-12-15

### Added

- **Examples:** `examples/local-gallery`, a six-scene project built on a Mac with `--backend local` and FLUX.2 klein 4B (q8), including a scene with a reference image; the images are on the start page and in the [showcase](https://casoon.github.io/imgen/showcase/).

### Fixed

- **Local backend:** a scene with reference images now builds when the project is given as a relative path (`imgen apply examples/local-gallery --backend local`); the worker could not find the reference before.

## [0.4.1] - 2026-12-15

### Fixed

- **Build:** `--force` on a scene whose job failed for good starts a new attempt; before, the
  failed job was reported again and nothing was generated.
- **Local backend:** a relative `--worker` or `--python` path is resolved against the current
  directory; the worker runs in the project directory and could not find the script.
- **Local backend:** FLUX.2 klein generates without reference images. The MFLUX engine parameters
  take an optional `edit_class` for jobs with references; the shipped klein entries use
  `Flux2Klein` and `Flux2KleinEdit`.
- **Install:** `install.sh` finds the latest release through the `releases/latest` redirect instead
  of the GitHub API, which refused the lookup once 60 anonymous requests per hour were used up.

## [0.4.0] - 2026-12-15

### Breaking

- **CLI:** a prompt that is exactly one of the subcommand words (`models`, `validate`, `init`,
  `plan`, `apply`, `generate`, `status`, `convert`, `review`, `select`, `approve`, `reject`,
  `export`) is read as the subcommand; the same words inside a longer prompt work as before.
- **CLI:** a prompt file whose jobs or `defaults` carry a field imgen does not know is refused
  before any request, with every unknown field named; before, such fields were ignored silently.
  Remove or rename them to run the file again.

### Added

- **Local:** a `diffusers` engine in the worker for Windows and Linux with an NVIDIA GPU (CUDA,
  optional CPU offload and bitsandbytes 4/8-bit). The worker reports the GPU peak as the optional
  `peak_vram_bytes` and answers GPU out-of-memory as `out_of_memory`, which imgen reports as a
  resource limit. See [Windows and NVIDIA](https://casoon.github.io/imgen/docs/guides/windows-nvidia/);
  not yet run on hardware.
- **Local:** memory profiles `unified24`, `unified32`, `unified48`, `vram12`, `vram16`, `vram24`
  and `--memory-gib N --memory-kind unified|vram`; on Windows and Linux the memory of the largest
  NVIDIA GPU is read with `nvidia-smi`.
- **Models:** catalog entries can name their `engine` (`mflux`, `diffusers`), `platforms` and a
  `memory` requirement (measured or vendor figure). Routing and explicitly named models skip
  entries for another platform or engine, with the reason in the plan.
- **Models:** one prepared catalog, `catalogs/local.catalog.json`: FLUX.2 klein 4B (q4, q8, bf16),
  Z-Image-Turbo and Qwen-Image-Edit-2511 for MFLUX on Apple Silicon, and FLUX.2 klein 4B and
  Z-Image-Turbo for diffusers on NVIDIA, with engine parameter files per engine. All are public
  Apache-2.0 repositories with pinned revisions and hashes; none has been run on hardware yet.
- **Models:** `imgen models` with `list`, `info`, `pull`, `verify` and `remove`, backed by a
  versioned model catalog (id, revision, backend, quantization, capabilities, size limits,
  license, source). Downloads are resumable and checked by size and SHA-256; an interrupted
  download never counts as installed, `verify` works offline and `remove` only deletes models
  imgen installed. See [Model catalog and store](https://casoon.github.io/imgen/docs/reference/models/).
- **Projects:** `imgen validate` checks a versioned YAML project manifest (`imgen.yaml`) with a
  JSON schema (`schema/project.schema.json`): visual resources (figures, places, objects,
  styles with variants, provenance and rights), scenes, profiles, outputs and backend rules.
  Unknown fields, duplicate ids, missing references and cycles are reported with file, line and
  path; scenes resolve with the priority scene, profile, default and are never silently resized;
  reference images are ordered by role and priority and rejected, not dropped, when a model
  takes fewer. See [Project manifest](https://casoon.github.io/imgen/docs/reference/project/).
- **Licenses:** model and asset rights are tracked; unknown status is shown and commercial
  scenes are blocked for unclear models and assets by default. The provenance record contains no
  private absolute paths.
- **Security:** project files must be relative, regular, non-symlink files below a size limit;
  workers start without a shell; cleanup only removes registered project artifacts.
- **Security:** a cloud backend only runs after an explicit provider choice or project approval,
  and errors are redacted so API tokens do not show up in output.

- **Local:** a persistent inference worker (`worker/imgen_worker.py`) behind a local
  `ImageBackend`: versioned JSON-lines protocol over stdin/stdout with handshake, health check,
  timeouts and ordered shutdown; weights load once per worker, a model change replaces the worker
  without leaving a process behind, and a crashed worker fails its job and is restarted on the
  next one. See [Local worker and resources](https://casoon.github.io/imgen/docs/reference/worker-protocol/).
- **Local:** memory budget with profiles for 16 GB unified memory and 8 GB VRAM (or detected with
  `sysctl` on macOS), parallelism of one, and admission of jobs that do not fit: refused with the
  reason, or shrunk only when the caller explicitly agrees. The estimate constants are unmeasured
  placeholders until hardware measurements exist.
- **Local:** prototype tooling for MLX/MFLUX (`worker/measure.py`, runbook
  [Local prototype](https://casoon.github.io/imgen/docs/reference/local-prototype/)); not yet run on
  hardware.
- **Security:** worker output files are registered as project artifacts before they are written,
  so cleanup covers them and still touches nothing else.

- **Build:** fingerprints over the resolved request, reference bytes, model revision, backend
  version and parameters, and a portable, deterministic `imgen.lock` without timestamps, absolute
  paths or credentials. A plan classifies scenes as create, update, unchanged, missing, blocked
  or orphan without side effects; apply runs only planned jobs, writes outputs atomically, keeps
  transactional state in `.imgen/` and rejects a stale plan.
- **Build:** a content-addressed candidate cache with reuse of identical requests, approved
  images that stay until explicitly replaced, traceable forced regeneration and candidate
  switching, a persisted job queue with bounded retries, cancel and resume, no blind repeat of
  external jobs with unknown state, and technical output validation with quarantine. See
  [Build engine](https://casoon.github.io/imgen/docs/reference/build/).

- **CLI:** project commands `imgen init`, `plan`, `apply`, `generate` and `status`. `plan` shows
  what would run without sending anything, `apply` runs only the planned jobs (a second `apply`
  runs none), `generate` builds one scene, `status` lists built scenes and unfinished jobs.
  `--json` prints one JSON document on stdout with progress on stderr, `--dry-run` stops after the
  plan. Exit codes are documented: `0` done, `1` error, `2` usage, `3` finished with work left.
  See [CLI reference](https://casoon.github.io/imgen/docs/reference/cli/).
- **CLI:** `imgen convert batch.json` turns a JSON batch into a project manifest without loss, or
  refuses and names the job that does not fit. Batch runs stay supported and unchanged.
- **Backend:** the request carries optional `seed` and `steps`; the Replicate adapter sends them
  only when the model schema has the input.

- **Projects:** state variants: a scene chooses a visual state per asset (clothing, injury, age,
  season); its references and description go into that scene's request and fingerprint while the
  base asset and other scenes stay as they were. See
  [State variants](https://casoon.github.io/imgen/docs/reference/project/#state-variants).
- **CLI:** `--backend local` runs `plan`, `apply` and `generate` on the local worker (`--worker`,
  `--python`, `--engine`, `--engine-params`, `--models-dir`, `--memory-profile`); the worker is
  stopped in order at the end of the run and its files are registered as artifacts.
  `--allow-downscale` is the explicit consent to run a job that does not fit the memory budget
  smaller. Choosing the local backend never enables a cloud backend and vice versa.
- **Routing:** `model: auto` picks the model from the catalog by capability (references, size,
  aspect ratio, license, installed, memory budget, backend, `routing.locality`), ordered by
  `routing.prefer` (`fastest`, `cheapest`, `lightest`) and measured values. A scene with required
  references never gets a text-to-image-only model; the plan shows why a model was chosen and why
  the others were not, and a scene without a qualifying model is blocked. See
  [Routing](https://casoon.github.io/imgen/docs/reference/build/#routing).
- **Estimates:** a benchmark file (measurements per hardware, model, quantization and resolution)
  and a versioned price list feed the plan; anything without a matching measurement or price
  stays unknown. `--max-cost` or `backend.max_cost_usd` blocks cloud jobs that would exceed the
  limit, or whose cost is unknown, before anything is sent. The example price list contains
  made-up numbers and says so. See
  [Estimates and budget](https://casoon.github.io/imgen/docs/reference/build/#estimates-and-budget).
- **Quality:** a replaceable assessor (`Assessor` trait) records scores, expected figures,
  uncertainty, reasons, criteria and assessor version per candidate. A missing figure is a
  warning and an unsure or absent answer is marked uncertain; an assessment never approves or
  selects anything and creates no image. The worker protocol documents an optional `assess`
  extension.
- **CLI:** `imgen review`, `select`, `approve` and `reject` compare candidates by configurable
  criteria and weights and record manual decisions with notes. A manual choice beats the
  ranking, which only makes a suggestion; assessing again generates nothing.
- **CLI:** `imgen export` writes the selected images as `<scene>.<ext>` with a
  `storyboard.json` (scene ids in manifest order, export fingerprint over source and
  transformation, provenance without private paths); optional deterministic resize
  (`--size 1920x1080`) and re-encoding produce derived files, originals stay untouched. See
  [Export](https://casoon.github.io/imgen/docs/reference/build/#export).

- **Library:** the crate is now a library with a thin `imgen` binary. `imgen::api` offers `plan`,
  `apply`, jobs with status and cancel, artifacts and the model list without a command line;
  `imgen::backend` is the trait for your own backend. Errors carry stable codes, a cancel flag
  stops a run after the poll in progress, and a progress callback receives each event. The
  example `cargo run --example library` plans and applies a fixture project with an in-process
  fake backend (no network). See [Rust library](https://casoon.github.io/imgen/docs/reference/library/).
- **HTTP API:** `imgen serve` (Cargo feature `http-api`, off by default) offers `/v1/capabilities`,
  `/v1/plan`, `/v1/jobs` (start, status, cancel) and `/v1/projects/{id}/artifacts`. It listens on
  loopback; any other address needs `IMGEN_API_TOKEN` and then every request a bearer token.
  Artifacts are only served when the lockfile lists them, `..` and symbolic links are refused,
  and a job needs an explicit `backend` (`local` or `cloud`). See
  [Local HTTP API](https://casoon.github.io/imgen/docs/reference/http-api/).
- **MCP:** `imgen mcp` (Cargo feature `mcp`, off by default) serves the tools `imgen_models`,
  `imgen_plan`, `imgen_generate`, `imgen_job_status` and `imgen_cancel` over stdio. Cloud
  generation only with an explicit `backend: "cloud"`; failures are results with a stable error
  code, and every plan and job carries `cost_estimate` (unknown is `known: false`). See
  [MCP server](https://casoon.github.io/imgen/docs/reference/mcp/).
- **CI:** a `CI` workflow runs `cargo fmt --check`, clippy with `-D warnings` and the tests
  (`--locked`) on every pull request against `master` and on pushes to `master`.

### Changed

- **Release:** each archive gets its own `.sha256` next to `SHA256SUMS` and a signed build
  provenance attestation; the README shows how to verify a download.
- **CLI:** the `REPLICATE_API_TOKEN` error no longer prints the `Caused by` line.
- **Internals:** `clap` is an optional dependency of the default feature `cli`; building the
  library with `default-features = false` pulls in no argument parser. The `imgen` command line,
  its output and its exit codes are unchanged.
- **Build:** `apply` plans again with the options of the run (estimates, budget, routing), so a
  plan made with them is not rejected as stale. Selecting a candidate no longer depends on cloud
  consent, because it sends nothing.
- **Release:** the published release binaries are built with the new `dist` profile (thin LTO,
  one codegen unit) and are about 17 percent smaller; `cargo build --release` and
  `cargo install` keep the Cargo defaults and stay fast.
- **Worker:** the `fake` test engine now writes a flat image of the requested size instead of
  1x1 pixel.
- **Internals:** the source is split into modules. Replicate now sits behind a backend contract
  (typed request, result, capabilities, errors and job status; asynchronous trait). The command
  line, the prompt file format and the requests sent to Replicate are unchanged. See
  [Inventory and architecture](https://casoon.github.io/imgen/docs/reference/architecture/).
- **Pages:** the start page presents the build system with real `plan`, `models` and budget
  output and a flow diagram, has a German version, and the site uses the current shared theme
  (0.28.0).
- **Pages:** the start page shows the `imgen plan` and `--max-cost` outputs as colored terminal
  scenes (castwright), with narrow variants for phones, on the English and German pages.
- **Pages:** the start page lists the real local catalog as a terminal scene and describes local
  inference on Mac (MFLUX) and on Windows or Linux with NVIDIA (diffusers), with the memory
  classes; both are still marked as not yet run on hardware.
- **Pages:** the footer links the matching CASOON service page.
- **Docs:** README and docs no longer call imgen feature-complete; the status says what runs and
  that the local backend is experimental.
- **Docs:** the [batch mode guide](https://casoon.github.io/imgen/docs/guides/batch-mode/) shows how
  a batch run proceeds as a diagram.
- **Site:** the footer follows the page language instead of always showing German text, and the
  start page now carries a release teaser and an FAQ (theme 0.11.1).

## [0.3.1] - 2026-02-24

### Fixed

- With `--webp` and a model that delivers WebP server-side (e.g. `flux-1.1-pro`), the file was
  saved with the original extension. The output path now always ends in `.webp`.

## [0.3.0] - 2026-02-24

### Changed

- When a model supports `output_format`, imgen requests PNG or WebP (with `output_quality`)
  directly from the API instead of re-encoding locally.

### Fixed

- `aspect_ratio` values referenced via `$ref` (inside `allOf`) are now resolved. Before, FLUX Pro
  images came out 1:1 regardless of the requested dimensions.

## [0.2.2] - 2026-02-24

### Fixed

- An output path ending in `.webp` no longer overwrites and deletes the downloaded image; the
  download goes to a temporary `.png` first.
- The downloaded image format is detected from its content instead of the file extension.

## [0.2.1] - 2026-02-24

### Fixed

- HTTP 429 responses are retried up to 5 times, waiting for the `Retry-After` header
  (fallback: 10 seconds).

## [0.2.0] - 2026-02-23

### Added

- `webp` quality in prompt files, both in `defaults` and per job. Priority: job, then
  `defaults`, then the `--webp` flag.

## [0.1.0] - 2026-02-23

### Added

- CLI for generating images with any Replicate model; default `black-forest-labs/flux-1.1-pro`.
- Automatic schema detection for `aspect_ratio` handling.
- Single prompts and batch mode via JSON prompt files with shared defaults.
- `--webp` flag with optional quality (default 80).
- Prebuilt release binaries for macOS and Linux (x86_64 and arm64) and a Homebrew formula.

### Changed

- TLS via rustls instead of OpenSSL, so the Linux arm64 build cross-compiles.
