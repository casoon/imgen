---
title: Build engine
description: Fingerprints and the lockfile, plan without side effects, apply with transactional state, candidate cache, resumable jobs and output validation.
order: 6
---

imgen builds images like a build system builds artifacts: a scene is rebuilt only when what it
depends on has changed. This page describes the application layer (`src/build/`). The
`imgen plan`, `apply`, `generate` and `status` call it, see the
[CLI reference](../cli/#subcommands); the functions are tested with the mock backend.

## Fingerprint and lockfile

The **fingerprint** of a scene is the SHA-256 of the canonical JSON of these inputs:

- the composed prompt (prompt plus composition), width, height, output format and quality,
- seed and steps,
- model id, revision, backend and quantization from the catalog,
- backend name and backend version (`ImageBackend::version`, default `"1"`; an adapter bumps it
  when it produces something different for the same request),
- every reference in composed order: asset, role, variant, media type and the **SHA-256 of the
  file content**,
- the **states** the scene chose for its assets (asset, variant id, variant description); the
  field is left out while a scene chooses none, so scenes without states keep their fingerprint.

Reference paths, timestamps, absolute paths, YAML formatting, comments, key order, asset
descriptions and the scene id are not part of it. A chosen state variant is (see
[state variants](../project/#state-variants)); the base asset is never modified. Changing the bytes of a reference changes the
fingerprint of exactly the scenes that use it. Two scenes with identical inputs share one
fingerprint and therefore one set of candidates.

`imgen.lock` (next to `imgen.yaml`, meant to be committed) records per scene: the fingerprint
with the inputs it was computed from, the provenance record, the candidates of that generation,
the selected output with its path, size, dimensions and SHA-256 (the technical check result) and
whether the selection is approved. It is deterministic JSON: fixed field order, sorted scene ids,
no timestamps, no absolute paths. The text is passed through `security::redact` before it is
written, so a credential that ended up in a manifest field never reaches the lockfile.

## Plan

`plan` reads the manifest, the reference files, the lockfile and the state. It runs no inference,
writes no file and deletes nothing (`Workspace::peek` does not even create `.imgen/`).

| Status | Meaning |
| --- | --- |
| `create` | the scene was never built |
| `update` | inputs changed, more candidates were requested, or regeneration is forced |
| `unchanged` | fingerprint and output file match the lockfile |
| `missing` | fingerprint matches but the output file is gone; restored from the cache when possible |
| `blocked` | cannot run; the reasons come from the catalog (unknown model, size), the license check, the reference composer, the backend rules (backend name, allowed backends, cloud consent), or a file that is not ours |
| `orphan` | in the lockfile, no longer in the manifest; reported, never deleted |

Every entry lists its reasons (for an update: what changed, for example `references changed:
elin (figure)` or `state changed (elin -> elin winter)`), the jobs it needs and an estimate (see
[Estimates and budget](#estimates-and-budget)). A scene with `model: auto` also carries the
[routing decision](#routing). A file in an
output location that imgen did not create, or an output that was edited since it was built, makes
the scene `blocked`: it is never overwritten.

The plan has a fingerprint over what apply would do (statuses, scene fingerprints, job keys).

## Routing

A scene (or profile, or default) whose model is `auto` gets its model from the catalog by
capability instead of a fixed id (`src/route.rs`). Choosing happens in the plan, with the backend
of the run, so the plan shows the result and the model becomes part of the fingerprint.

**Filter.** A catalog model qualifies only if all of these hold; otherwise it is listed under
`rejected` with every reason:

- it belongs to the chosen backend, and `routing.locality: local_only` does not forbid that
  backend (a cloud backend) for the project,
- it can take the scene's **required references**: a model with `max_references: 0`
  (text-to-image only) never qualifies for a scene that has references, and a model that takes
  fewer than the scene needs does not either,
- size and aspect ratio are within its limits,
- its license fits the scene (a `commercial` scene rejects unclear or restricted models, see
  [licenses](../project/#licenses-and-provenance)),
- for the local backend: it is installed in the model store and the job fits the memory budget
  (with `--allow-downscale` a model that fits only smaller qualifies, and the reason says so).

**Sort.** The qualifying models are ordered by the project's `routing.prefer` list, in priority
order: `fastest` (measured run time), `cheapest` (local is free, cloud from the price list),
`lightest` (measured peak memory, else the memory estimate; local only). A model without the
value comes after those that have it; what stays equal keeps catalog order. Without `prefer` the
first qualifying model in catalog order wins. The plan lists why the chosen model won (for
example `fastest: measured 12 s per image`, or `no measurement for it`) and why each other model
was rejected.

**No candidate** blocks the scene with one reason line per catalog model; nothing is guessed and
no job is created. `imgen validate` routes without a backend (capabilities, size and license
only).

## Estimates and budget

Run time and cost are **unknown** (`unknown` in text, `null` in JSON) unless a source knows them.
Nothing is interpolated or defaulted.

- **Run time** comes from measurements in `imgen.benchmarks.json` (or `--benchmarks`,
  `$IMGEN_BENCHMARKS`). Measurements are keyed by **hardware label**, model, quantization and
  resolution; an estimate uses only exact matches (mean of their run times). Another resolution,
  quantization or machine is unknown. The label for a local run is `--hardware` or
  `<os>-<arch>-<memory>gb` (for example `macos-aarch64-48gb`); for a cloud backend it is the
  backend name.
- **Cloud cost** comes from a versioned price list, `imgen.prices.json` (or `--prices`,
  `$IMGEN_PRICES`): a price per image and model. A model without a price is unknown. A local
  backend costs nothing. A price list marked `"example": true` adds a note to the plan.
- **Budget.** `--max-cost USD` (or `backend.max_cost_usd` in the manifest) limits the cost of one
  plan for backends that charge. The plan adds the scenes in manifest order; a scene that would
  go over the limit is `blocked` with the amounts, and so is a scene whose cost is **unknown**,
  because it cannot be checked. Blocked scenes have no jobs, so apply sends nothing for them.

```json
{
  "benchmark_version": 1,
  "measurements": [
    { "hardware": "macos-aarch64-48gb", "model": "owner/name", "quantization": "q4",
      "width": 1024, "height": 576, "seconds": 0.0, "load_seconds": null, "peak_bytes": null }
  ]
}
```

`seconds` is the run time of one image after loading (a measured value, `worker/measure.py`
records it; the numbers above are placeholders for the format only). `fixtures/pricing/` holds an
example price list with made-up numbers, marked as such. The library reads and writes both files
(`src/estimate.rs`); imgen ships no measurements and no real prices.

## Apply

`apply` plans again and refuses (`StalePlan`) when the result differs from the plan it was given,
so a plan made before a change is never executed after it. It then runs only the planned jobs,
one persisted job per candidate. Each scene is finished in a fixed order: register the artifact
in the state, write the image atomically (temporary file in the same directory, sync, rename),
write the lockfile last. A crash or a failed job leaves the previous output and lockfile intact;
the next plan converges. A second apply without changes plans zero jobs.

Images are written only to project-relative paths inside directories that are not symbolic links.
The first entry of `outputs` decides directory, format and quality (`output/` and PNG without
one); the file is `<dir>/<scene id>.<format>`.

### State

Runtime state is `.imgen/state.json`: job records, candidate index, artifact registry and the
history of selections. Add `.imgen/` to the project's `.gitignore`. Every change is a
transaction: the new state is written to a temporary file and renamed over the old one, so
readers and a crash see the old or the new state. An advisory lock on `.imgen/state.lock` keeps a
second process out and is released by the operating system if the holder dies.

**Why not SQLite.** `rusqlite` needs its `bundled` feature to build without a system library,
which compiles C code on all four release targets, for a few hundred small records with a single
writer. A file with atomic replace gives the same all-or-nothing behaviour here without a new
dependency. `state.rs` is the only module that knows the format; it is the place to swap if the
HTTP API needs concurrent writers.

The artifact registry is persisted in the state. `Workspace::clean` deletes only registered
artifacts, only regular files, never through a symbolic link, and refuses everything else.

## Candidates and selection

Generated images are validated and stored as content-addressed blobs
(`.imgen/candidates/<aa>/<sha256>.<ext>`). The **generation fingerprint** (scene fingerprint,
candidate index, take) says what was asked; the **selection** (which candidate is the scene's
image, approved or not) is kept separately in the lockfile.

- A candidate that exists for the same fingerprint is reused: no job, also after the output or
  the lockfile was deleted.
- Without approval a changed scene is rebuilt and candidate 0 becomes the image. An **approved**
  image stays until `select_candidate` replaces it; new candidates are generated and wait.
- `select_candidate(scene, sha256 prefix, approve)` and `set_approved` change the selection (the
  commands `imgen select` and `imgen approve`); each is a history event with the previous and
  the new hash. Only candidates of the scene's current inputs can be selected.
- **Force**: a scene in `PlanOptions::force` gets new candidates (take + 1) even though the cache
  has them. Old takes stay in the store; the history records `forced`.

Candidates of a scene differ only through the backend: the provider-neutral request has no seed
field yet, so identical candidates are possible until the backends take the seed from the
fingerprint inputs.

## Assessment, review and ranking

`src/build/review.rs`. An **assessor** is a replaceable reviewer behind the `Assessor` trait, for
example a local vision-language model. For each candidate it returns a score per criterion (0 to
2, as in the reference test: `text`, `identity`, `style`, `defects`; others can be configured),
whether each figure the scene lists is visible (`yes`, `no`, `unsure`), an uncertainty per
criterion and a reason. imgen stores that with the criteria list and the assessor's name and
version in `.imgen/review.json`.

- **Advice, not truth.** A figure that is not found becomes a *warning*; one the assessor is not
  sure about, or that it did not report, is marked *uncertain*; a criterion it could not judge is
  `null`, not zero. An assessment never selects, approves, rejects or deletes anything.
- **No images are made.** Assessing reads the cache and writes the review file; the functions
  have no backend. Assessing again replaces the record of the same assessor and version.
- **Ranking.** `imgen review` orders the candidates by the weighted mean of the judged criteria
  (`--weight identity=2`, `0` leaves a criterion out). A candidate with a missing figure ranks
  behind those without one, ties go to lower uncertainty, then build order. Unassessed candidates
  are listed unranked, rejected ones last.
- **People decide.** `imgen select` (optionally `--approve`), `imgen approve` (`--release`) and
  `imgen reject` record a decision with an optional note. A manual selection or approval beats
  the ranking: the review shows the chosen image as manual and the best-ranked candidate only as
  a *suggestion*, which nothing applies. A later `apply` keeps the choice. Rejecting deletes
  nothing.

The review file is plain JSON (`review_version`, `assessments`, `decisions`); a tool that runs a
model of its own can write assessments into it. Running a model from imgen is not built in;
see the extension sketched in [Local worker](../worker-protocol/#assessment-extension).

## Export

`imgen export --out DIR` copies the selected image of each built scene (`--scene`, repeatable;
`--approved-only`) to `DIR/<scene id>.<ext>` and writes `DIR/storyboard.json`.

- **Originals are never touched.** Export reads `imgen.lock` and the selected image only, and
  checks it against the hash in the lockfile first; an image that was edited outside imgen is
  skipped. It refuses to write over an original and over files it did not export itself (it
  knows its own files from the earlier storyboard in the directory).
- **Format and size.** Without options a file is a byte-for-byte copy. `--format png|webp`
  (`--quality`) re-encodes. `--size 1920x1080` resizes with a plain deterministic filter
  (Lanczos3); it is not an AI upscaler, and it refuses a size whose aspect ratio differs from
  the image instead of cropping or stretching. A resized or re-encoded file is a derived
  artifact.
- **Storyboard.** In manifest order: scene id, file, hash, size, `approved`, the source (scene
  fingerprint, image hash, size), the transformation, the provenance record and an **export
  fingerprint**: SHA-256 over the source and the transformation parameters (format, quality,
  size, filter), so the same source and parameters always give the same fingerprint. Scenes that
  could not be exported are listed under `skipped` with the reason. No timestamps, no absolute
  paths.
- **Provenance without private paths.** The record is the scene's `provenance` from the lockfile:
  model and asset sources, authors, revisions and licenses, with project-relative reference
  paths. Absolute local paths in free-text fields were replaced by `[local path removed]` when
  the lockfile was written.

## Jobs and resume

Job states: `queued`, `running`, `succeeded`, `failed`, `cancelled`. The record is written
before the request is sent and updated with the provider job id (and poll hint) as soon as it
exists, so after a restart the job is polled, not submitted again. A finished provider job whose
download failed is fetched again without a new job.

- **Retries** are bounded (`max_attempts`, default 3) per job. An exhausted job is reported
  and not retried by later runs until `Workspace::retry_job` resets it. Rate limits and
  provider-reported failures are retried; rejected requests (4xx, unsupported feature, no
  consent) fail at once.
- **Unclear state.** If the request may have reached an external provider but no job id is known
  (transport error, 5xx, interrupted submit), the job is marked `unclear` and **not submitted
  again**: that could be charged twice. The same applies when a restart cannot get the status of
  a known provider job; it stays `running` and is polled again later. `allow_unclear_retry`
  overrides this explicitly. Local backends have nothing to be charged, so they retry.
- **Timeout** while polling leaves the job running; `resume` (or the next apply) continues it.
- **Cancel**: set the flag in `ApplyOptions::cancel` or call `Workspace::cancel_pending`. Jobs
  become `cancelled`; a cancelled job is never continued, the next apply starts a new take. The
  backend contract has no remote cancel, so an external job may still finish at the provider.
  Open jobs for inputs that changed meanwhile are cancelled as superseded.

## Technical validation

Before an output enters the cache it is decoded completely and checked for format (PNG or WebP as
requested), dimensions, size (256 MiB limit) and hash. Local backends must return the requested
size; backends that choose the size from an aspect ratio may deviate by 2 percent in ratio. A
defective output is copied to `.imgen/quarantine/<sha256>.bad`, recorded in the history, the
attempt counts as failed and the scene is not marked built. A valid one is registered with its
check result (format, width, height, bytes, SHA-256) in the candidate record and the lockfile.

The output format must be delivered by the backend as requested; the local WebP conversion of
the single-prompt mode is not part of this path yet.
