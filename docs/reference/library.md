---
title: Rust library
description: "Plan and apply a project from Rust code without a command line: options, errors, cancellation, progress, jobs and Cargo features."
order: 9
---

The crate `imgen` is a library with a thin binary on top. The library parses no command line; the
`imgen` binary, the [HTTP API](../http-api/) and the [MCP server](../mcp/) are front ends over the
same functions. The library is not published on crates.io; use it from a path or git dependency.

```toml
imgen = { git = "https://github.com/casoon/imgen", default-features = false }
```

`default-features = false` leaves out `clap`, which only the binary needs.

## Cargo features

| Feature | Default | What it adds | Dependencies |
| --- | --- | --- | --- |
| `cli` | yes | the `imgen` binary and its argument parsing | `clap` |
| `http-api` | no | `imgen serve`, module `imgen::http` | `hyper`, `hyper-util`, `http-body-util` (already in the tree through `reqwest`) |
| `mcp` | no | `imgen mcp`, module `imgen::mcp` | none |

```bash
cargo install --git https://github.com/casoon/imgen --features http-api,mcp
```

## Public surface

Small on purpose; everything else is internal and may change.

- `imgen::api`: `Options`, `BackendChoice`, `plan`, `apply`, `ApplyRequest`, `Outcome`, `models`,
  `artifacts`, `artifact_file`, `Error`/`ErrorKind`, the `Executor` trait and `api::jobs` (job
  manager used by the servers).
- `imgen::backend`: the `ImageBackend` trait and its request, result, capability and error types,
  and the Replicate adapter. Implement the trait to bring your own backend.

```rust
let opts = Options::new("my-project");                    // directory or manifest
let rt = Runtime { open: Box::new(|_mode| Ok(my_backend())), poll, retry_delay };
let plan = api::plan(&opts, &rt, &[])?;                   // nothing is written or sent
let outcome = api::apply(&opts, &rt, ApplyRequest::default()).await?;
```

`cargo run --example library` runs exactly this against a fixture project with an in-process fake
backend: no network, no worker (`examples/library.rs`, built and run by `tests/library_example.rs`).

`Runtime` opens the backend per `Mode`: `Plan` needs no credentials, `Submit` is only opened when
a job will really be sent. `BackendChoice` says which backend a front end wants: `Manifest` (the
default; cloud only with `backend.allow_cloud: true`), `Local(LocalOptions)` or `Cloud` (choosing
it is the approval to send data to the provider).

## Errors

Every function returns `api::Error`: an `ErrorKind` to branch on and a redacted message (no token
survives, even when a provider echoed it).

| `ErrorKind` | `code()` | Meaning |
| --- | --- | --- |
| `InvalidRequest` | `invalid_request` | unknown scene, bad or missing parameter |
| `NotFound` | `not_found` | unknown project, job or artifact |
| `Project` | `project_invalid` | manifest invalid or unreadable |
| `Catalog` | `catalog_invalid` | catalog invalid or lacks the model |
| `CloudNotAllowed` | `cloud_not_allowed` | would send data to a provider nobody approved; nothing was sent |
| `Backend` | `backend_error` | backend failed or refused |
| `StalePlan` | `stale_plan` | the project changed since the plan; plan again |
| `Busy` | `busy` | a job for the project is already running (job manager) |
| `Internal` | `internal_error` | everything else |

A job that fails *inside* a run is not an `Err`: `apply` returns an `Outcome` whose report holds a
`SceneOutcome::Failed` per scene and `exit_code` 1. `Err` means nothing was started or the project
state could not be written. `exit_code` follows the CLI: `0` done, `1` a job failed, `3` finished
with work left.

## Cancellation

Set the flag in `ApplyRequest::cancel` (`Arc<AtomicBool>`). The run stops after the poll in
progress, marks the running job cancelled and reports `SceneOutcome::Cancelled` (exit code 3). A
job that was already submitted to a provider may still finish and be charged: the backend
contract has no remote cancel. The next `apply` continues from the persisted state.

## Progress

`ApplyRequest::progress` is a callback that receives one redacted, human-readable line per event
(job submitted, candidate stored, scene written, retries) from the thread that runs the build.
The same lines end up in `ApplyReport::events`. They are for people and logs; do not parse them.
For structured state use the job manager's status.

## Jobs

`api::jobs::JobManager` runs builds on their own threads and keeps their status in memory: start
(`submit`), `status`, `cancel`, `list`. It is what the HTTP API and the MCP server use, and it
enforces their shared policy:

- A project is named by its manifest id and must be registered (`Registry::register`); requests
  never carry file paths.
- Starting a build needs an explicit backend (`local` or `cloud`); only a dry run may omit it.
- One running job per project.
- Every status carries `cost_estimate` (`known`, `usd`, `seconds`; unknown is `known: false`) and
  `notices` (`cloud_egress`, `cost_unknown`).

Jobs live in the process. The build state itself is persisted in the project as always, so a
restarted server continues where the last run stopped.
