---
title: Inventory and architecture
description: What imgen ships today, what must stay compatible, and how the source is split into modules.
order: 3
---

This page records the state of imgen after the move from one source file to modules (ticket
ARC-001) and the decisions behind the split (ARC-002, ARC-003). The user-facing contract did not
change.

## Inventory

| Area | State |
| --- | --- |
| Binary | `imgen`, Rust edition 2021, version 0.7.0 |
| License | MIT, see `LICENSE` |
| Provider | Replicate, Gemini, Higgsfield, fal.ai or Segmind for prompts and batches (`--provider`, default Replicate), credentials from `REPLICATE_API_TOKEN`, `GEMINI_API_KEY`, `HF_API_KEY_ID` and `HF_API_KEY_SECRET`, `FAL_KEY`, `SEGMIND_API_KEY`; projects use Replicate or the local backend |
| CLI | one positional prompt plus `--prompt-file`, `--provider`, `--model`, `--width`, `--height`, `--out`, `--webp`; see the [CLI reference](../cli/) |
| Batch format | JSON array of jobs, or `{ "defaults": {...}, "jobs": [...] }`; see the [prompt file format](../prompt-file/) |
| Dependencies | `clap` (feature `cli`, default), `reqwest` (rustls), `tokio`, `serde`, `serde_json`, `anyhow`, `image`, `webp`, `sha2`, `serde-saphyr`; feature `http-api` adds `hyper`, `hyper-util`, `http-body-util` (already in the tree through `reqwest`) |
| Release | a pushed `v*` tag builds six targets with dist (macOS, Linux and Windows, arm64 and x86_64) and publishes archives, checksums, signed build provenance and installers for shell and PowerShell on GitHub Releases; not published on crates.io |
| Docs site | `pages.yml` builds this documentation on pushes to `master` |

## Baseline before the split

Run on the single-file version (`src/main.rs`, 690 lines, no tests):

| Check | Result |
| --- | --- |
| `cargo fmt --check` | failed: seven formatting diffs in `src/main.rs` |
| `cargo clippy` | one warning: `too_many_arguments` on `generate_image` (8 of 7) |
| `cargo test` | passed, 0 tests |

After the split all three are clean. Behaviour before the split is pinned by characterization
tests for the prompt file parser and the precedence of CLI flags, `defaults` and job values.

## Compatibility matrix

| Surface | Kept as is | Notes |
| --- | --- | --- |
| Arguments, defaults, `--help` text | yes | `examples/help.txt` matches byte for byte |
| Prompt file: array and object form | yes | unknown job fields are still ignored silently (characterized by a test) |
| Precedence job, `defaults`, CLI flag, built-in | yes | |
| Environment | extended | `REPLICATE_API_TOKEN` stays the default; `GEMINI_API_KEY`, `HF_API_KEY_ID`/`HF_API_KEY_SECRET`, `FAL_KEY` and `SEGMIND_API_KEY` are read only for their provider |
| Exit codes | yes | `0` all saved, `1` otherwise |
| Provider request for a given job | yes | fixture test, see `fixtures/replicate-requests.json` |
| Progress lines on stderr | yes | |
| Error wording | mostly | API and job errors keep their text; transport errors no longer carry an `anyhow` cause chain |

## Module structure

```text
src/
  main.rs               the binary: calls `app::main` (feature `cli`)
  lib.rs                the library: public `api` and `backend`, everything else private
  app.rs                command line: parsing, choosing the backend, running the command (feature `cli`)
  cli.rs                clap arguments (feature `cli`)
  api/
    mod.rs              Options, plan, apply, Outcome, models: no printing, no argument parsing
    error.rs            Error and ErrorKind with stable codes
    executor.rs         Executor trait, the real backends (Replicate, local)
    jobs.rs             Registry, JobManager: background jobs, status, cancel
    artifacts.rs        registered artifacts of a project
  http.rs               local HTTP API (feature `http-api`)
  mcp.rs                MCP server over stdio (feature `mcp`)
  batch.rs              prompt file schema, parsing, defaults merge
  output.rs             writing the image, local WebP conversion
  backend/
    mod.rs              contract: request, result, capabilities, errors, job status,
                        ImageBackend trait, run_job (validate, submit, poll, fetch)
    replicate.rs        Replicate adapter
    gemini.rs           Gemini adapter (synchronous, model table, ratio and size tier)
    higgsfield.rs       Higgsfield adapter (model table, ratio and resolution tier)
    mock.rs             in-memory backend for tests
  models/
    catalog.rs          versioned model catalog, pre-job checks
    store.rs            install, verify, remove; Fetcher trait and HTTPS fetcher
    cmd.rs              `imgen models` subcommands
  estimate.rs           benchmark file, price list, estimator (unknown stays unknown)
  route.rs              capability-based model routing for `model: auto`
  security.rs           cloud consent, secrets, redaction
  fsguard.rs            relative path and symlink checks, size limits, shell-free worker
                        command, registered-artifact cleanup
  local/
    protocol.rs         worker protocol v1: request and answer types
    worker.rs           one worker process: shell-free start, handshake, timeouts, crash, reap
    resources.rs        memory budget and profiles (16 GB unified, 8 GB VRAM), job admission
    backend.rs          LocalBackend (ImageBackend, Locality::Local), worker reuse per model
    cli.rs              `--backend local` options, budget and backend construction
  license.rs            model and asset rights, commercial check, provenance record
  build/
    fingerprint.rs      canonical inputs, SHA-256 fingerprint, candidate keys
    lock.rs             imgen.lock (portable, deterministic)
    state.rs            .imgen/state.json: transactions, project lock, jobs, history
    plan.rs             scene preparation and the plan (create/update/unchanged/missing/...)
    apply.rs            apply, resume, job state machine, retries, cancel
    cache.rs            candidate store, selection, approval
    quality.rs          technical output validation
    review.rs           assessor trait, stored assessments, ranking, manual decisions
    export.rs           export, resize, storyboard manifest
  project/
    manifest.rs         YAML document model, parsing with locations, id/reference/cycle checks
    resolve.rs          scene > profile > defaults, size and model checks
    compose.rs          reference order and limits, provider-neutral request
    cmd.rs              `imgen validate`
    build_cmd.rs        `init`, `plan`, `apply`, `generate`, `status`
    review_cmd.rs       `review`, `select`, `approve`, `reject`
    export_cmd.rs       `export`
worker/
  imgen_worker.py       reference worker (MFLUX engine, `fake` test engine)
  measure.py            measurement harness for the hardware prototype
schema/
  project.schema.json   JSON schema of the manifest
fixtures/
  replicate-requests.json   model schemas and expected provider inputs
  pricing/prices.example.json   example price list (made-up numbers, marked as such)
  review/curated.json       curated expectations for the assessment tests
```

Decisions:

- **Library plus thin binary.** `lib.rs` holds everything; `main.rs` only starts `app::main`.
  The library has no command-line parsing: `clap` is the optional dependency of the feature `cli`
  (the argument structs derive `clap::Args` only with it), and the stable surface is
  [`imgen::api`](../library/) and `imgen::backend`. `http-api` and `mcp` are further features, off
  by default, so the standard binary does not grow. The servers are front ends over
  `api::jobs::JobManager`.
- **Modules, not crates.** The code is small; a workspace would add release and versioning cost
  with no benefit yet. The backend module has no dependency on the CLI or the batch format and can
  move into its own crate later.
- **Native `async fn` in the trait.** No `async-trait` dependency. The trait is used through
  generics, not `dyn`; if dynamic dispatch is needed later, that is the point to revisit.
- **One polling loop.** `run_job` validates the request against the backend's capabilities,
  submits, polls until a terminal status or the timeout, and fetches the output. Adapters only
  implement the four provider calls, so every backend is polled and timed out the same way.
- **Validation before inference.** `validate_request` returns `BackendError::UnsupportedFeature`
  before `submit` is called, for example reference images on a backend that accepts none.
- **Secrets stay in the adapter.** The credentials live only in the adapter
  (`ReplicateBackend`, `GeminiBackend`, `HiggsfieldBackend`), which prints
  `<redacted>` in debug output. Requests, results, errors and status values carry no credentials,
  and the image download does not send the token.
- **Local first.** `ImageBackend::locality` says whether a backend is local or cloud (cloud unless
  stated otherwise). `run_job_with_consent` refuses a cloud backend before any request unless the
  user chose a provider or the project approved cloud use. Choosing the Replicate CLI counts as
  that choice, so existing usage is unchanged.
- **Downloads behind a trait.** The model store fetches through `Fetcher`; tests use an in-memory
  fetcher and never touch the network. The one extra dependency is `sha2` for the SHA-256 check.
- **Redaction at the edge.** Errors printed by the binary pass through `security::redact`.
- **YAML parser.** The manifest uses `serde-saphyr`: maintained, pure Rust, deserializes straight
  into the typed model (no intermediate tree), reports line and column, exposes spans for
  semantic errors (duplicate ids) and enforces parser budgets against hostile input.
  `serde_yaml` is archived, and `serde_yaml_ng` and `serde_norway` give no spans. Only the
  `deserialize` feature is enabled.
- **State without SQLite.** The runtime state is one JSON file replaced atomically under an
  advisory file lock; `rusqlite` would add compiled C code for four release targets for a
  single-writer state of a few hundred records. See [Build engine](../build/).
- **No shell, no symlinks.** Workers start through `fsguard::worker_command` (program plus
  arguments); project files are resolved by `fsguard::resolve_file`, which rejects symbolic links.
