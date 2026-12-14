---
title: Local worker and resources
description: The persistent inference worker, its JSON-lines protocol (version 1), crash handling, the memory budget and what happens to jobs that do not fit.
order: 7
---

Local inference runs in one long-lived worker process. imgen (Rust) controls it; the worker holds
the model weights. The Rust side is `local::backend::LocalBackend`, an `ImageBackend` with
`Locality::Local`; the reference worker is `worker/imgen_worker.py`. Which models and engine
versions actually run on hardware is recorded in [Local prototype](../local-prototype/); this page
describes the contract only.

## Process rules

- The worker starts through `fsguard::worker_command`: program and arguments as separate values,
  never a shell. Shell interpreters are refused as program, on every host and in every spelling:
  `/bin/sh`, `bash`, `CMD.EXE`, `C:\Windows\System32\cmd.exe`, `powershell.exe`, `pwsh.exe`, and
  batch files (`.bat`, `.cmd`, which Windows runs through `cmd.exe`). Interpreters such as
  `python`, `python.exe` and the `py` launcher are fine, so `--python` works on Windows
  (`--python py` or `--python C:\path\to\venv\Scripts\python.exe`).
- Working directory is the project root. Output paths are project-relative.
- stdin and stdout carry the protocol, one JSON object per line. Logs go to stderr; imgen keeps
  the last lines (redacted) and adds them to a crash error. The reference worker moves file
  descriptor 1 to stderr after opening the protocol channel, so engine output cannot corrupt it.
- Closing stdin ends the worker. Dropping the handle kills and reaps the process: no zombie.

## Protocol version 1

Every message has `v` (protocol version) and `id` (chosen by the host, repeated in the answer).

Request:

```json
{"v":1,"id":3,"op":"generate","job_id":"local-1-2","prompt":"...","width":1280,"height":720,
 "seed":7,"steps":null,"references":["refs/a.png"],"output":".imgen/worker/local-1-2.png"}
```

Answer: `{"v":1,"id":3,"ok":true,"result":{...}}` or
`{"v":1,"id":3,"ok":false,"error":{"code":"...","message":"..."}}`. An error answer leaves the
worker running.

| `op` | Request fields | `result` |
| --- | --- | --- |
| `handshake` | none | `protocol`, `worker_version`, `pid`, `engine`, `engine_version`, `engine_license`, `engine_available` |
| `health` | none | `model`, `load_count`, `jobs_done`, `peak_rss_bytes`, optional `peak_vram_bytes` |
| `load_model` | `model`, `revision`, `path`, `params` | `load_seconds`, `peak_rss_bytes`, optional `peak_vram_bytes` |
| `generate` | `job_id`, `prompt`, `width`, `height`, `seed`, `steps`, `references`, `output` | `output`, `width`, `height`, `run_seconds`, `peak_rss_bytes`, optional `peak_vram_bytes` |
| `shutdown` | none | `{}`, then the worker exits with status 0 |

- **Handshake** is the first request. A worker that reports another `protocol` is stopped and the
  job fails. `engine_available` is `false` when the engine package is not installed;
  `engine_version` and `engine_license` come from the package metadata and are reported, not
  interpreted.
- **`peak_vram_bytes`** is optional and additive: a worker whose engine runs on a CUDA device
  reports `torch.cuda.max_memory_allocated()` since the worker started (memory allocated by
  PyTorch; not the CUDA context, not the allocator's cache). Other engines leave the field out.
  Hosts that do not know it ignore it; protocol version 1 is unchanged. The host parses it into
  `HealthInfo`, `LoadInfo` and `GenerateInfo`; `worker/measure.py` records it as
  `worker_peak_vram_bytes`.
- **Health** is how a caller (or a test) checks that weights were loaded once: `load_count` counts
  loads since the worker started.
- **`load_model`** is sent once per worker, right after start. A second `load_model` on a worker
  that holds a model answers `model_already_loaded`. `path` is the installed model directory from
  the model store; `params` is opaque, engine-specific data from the catalog.
- **`generate`** writes a PNG to `output` (a relative `.png` path without `..`) through a
  temporary `<name>.part.png` and an atomic rename, and answers with the size it used. The host
  checks that output path and size match the request.
- Error codes the reference worker uses: `unsupported_protocol`, `unknown_op`, `no_model`,
  `model_already_loaded`, `engine_missing`, `bad_params`, `bad_output_path`, `reference_missing`,
  `internal`, plus engine errors. The diffusers engine adds `cuda_missing`, `out_of_memory`,
  `model_files_missing`, `pipeline_not_allowed`, `pipeline_missing`. The host maps
  `out_of_memory` to a resource-limit error (`BackendError::ResourceLimit`), every other error
  answer to a failed job.

## Engines

| Engine | Package | Runs on |
| --- | --- | --- |
| `mflux` | `mflux` | Apple Silicon (MLX), Linux with MLX CUDA |
| `diffusers` | `diffusers` + `torch` with CUDA | Windows and Linux with an NVIDIA GPU |
| `fake` | none | test double of the host's tests |

The catalog names the engine of an entry (`engine`) and the platforms it runs on (`platforms`).
Routing filters on both. The explicit model path (`--model <id>`, a job that names a model; no
routing) checks the same two things before a worker starts and refuses a mismatch with the
reasons, so a Windows host never starts MFLUX for a macOS-only entry.

### The diffusers engine

`engine_available` is `true` only when `torch` and `diffusers` can be imported and
`torch.cuda.is_available()`. `engine_version` reads like
`diffusers 0.43.0; torch 2.9.0 (CUDA 12.8)`; `engine_license` is the diffusers package license.

Parameters (`params` of `load_model`, from the catalog's engine-params file, per model id):

```json
{"<model id>": {"pipeline": "diffusers:<PipelineClass>", "torch_dtype": "bfloat16",
  "offload": null, "quantization": null, "kwargs": {},
  "path_kwarg": "pretrained_model_name_or_path"}}
```

| Key | Values | Meaning |
| --- | --- | --- |
| `pipeline` | `diffusers:<Class>` | Required. The module must be exactly `diffusers`; the class must derive from `DiffusionPipeline`. Nothing else is imported. |
| `torch_dtype` | `bfloat16`, `float16` | Required. |
| `offload` | `null`, `"model"`, `"sequential"` | `null`: `.to("cuda")`; `"model"`: `enable_model_cpu_offload()`; `"sequential"`: `enable_sequential_cpu_offload()` (very slow, least VRAM). |
| `quantization` | `null` or `{"backend":"bitsandbytes","bits":4\|8}` | Built as `PipelineQuantizationConfig` (`bitsandbytes_4bit` with NF4 and the `torch_dtype` as compute dtype, or `bitsandbytes_8bit`). Optional `"components"` (list of pipeline component names) overrides the default `["transformer","text_encoder"]`, for example `["transformer","text_encoder_2"]` for FLUX.1. |
| `kwargs` | object | Extra arguments for `from_pretrained`, for example `{"variant":"fp16"}`. May not set `trust_remote_code`, `local_files_only`, `custom_pipeline`, `token`, `revision`, `cache_dir`, `torch_dtype`, `dtype`, `quantization_config`, `device_map` or other network and code-loading options. |
| `path_kwarg` | name, default `pretrained_model_name_or_path` | Argument that receives the model directory. |
| `image_kwarg` | name, default `image` | Argument of the pipeline call that receives the reference images. |

Unknown keys are `bad_params`. Loading is `<Class>.from_pretrained(<path>, torch_dtype=...,
local_files_only=True, **kwargs)`: only the model directory from the imgen store is read; the
worker never uses the network and never sets `trust_remote_code`. `torch_dtype` is passed under
that name, which current diffusers still accepts (deprecated in favour of `dtype`, removal
announced for 1.0.0).

`generate` calls the pipeline with `prompt`, `width`, `height`, `num_inference_steps` (only when
`steps` is given) and `generator=torch.Generator("cpu").manual_seed(seed)` (a random seed when
none is given). References are opened with Pillow, converted to RGB and passed as a list under
`image_kwarg` (`image`, which `Flux2KleinPipeline.__call__` takes as `image: list[PIL.Image] |
PIL.Image | None`); a pipeline with another argument name needs `image_kwarg`.

Failures keep the worker running unless noted: `cuda_missing` (torch sees no CUDA device),
`engine_missing` (torch or diffusers, or bitsandbytes for a quantized entry, not installed),
`model_files_missing` (model directory absent or unreadable), `pipeline_not_allowed` (module
other than `diffusers`, or not a pipeline class), `pipeline_missing` (installed diffusers lacks
the class), `out_of_memory` (`torch.cuda.OutOfMemoryError` or `MemoryError`, in load or generate;
a failed load leaves no model). After an `out_of_memory` in `generate` the model stays loaded and
the CUDA cache is emptied; the host's answer is a resource-limit error, not a worker restart.
An `out_of_memory` in `load_model` ends the worker through the host like any failed load.

## Timeouts, crashes, restart

Every request has a deadline (`Timeouts`: handshake 30 s, health 10 s, load and generate 600 s,
shutdown grace 10 s; all configurable). Failures map to typed backend errors:

| Situation | Worker | Job result |
| --- | --- | --- |
| error answer | keeps running | `JobFailed` |
| no answer in time | killed and reaped | `Timeout` |
| process ends or closes its pipes | reaped | `JobFailed` with exit status and log tail |
| garbled or mismatched answer, wrong protocol | killed and reaped | `InvalidResponse` |

After a crash or timeout the next job starts a new worker and loads the model again. Nothing is
retried silently; whether a failed job is repeated is the build engine's decision.

## Model change and shutdown

Weights are loaded once per worker. A job for another model ends the running worker in order
(`shutdown`, grace period, kill, reap) before a new one starts, because only the end of the process
reliably returns the model's memory. `LocalBackend::shutdown` does the same at the end of a run.

## Parallelism

One worker, one job at a time: concurrent calls wait for each other. The default and, for now, the
only setting is a parallelism of one.

## Memory budget and job admission

Before any worker starts, a job is checked against a memory budget (`local::resources`).

| Profile | Total | Usable by a job |
| --- | --- | --- |
| `Unified16` (Apple Silicon entry class) | 16 GiB unified | 75 % |
| `Vram8` (NVIDIA entry class) | 8 GiB VRAM | 90 % |
| detected | `sysctl -n hw.memsize` on macOS | 75 % |

Estimate: weights (sum of the catalog file sizes) + fixed overhead + pixels x (1 + references) x
bytes per pixel. **The usable shares, the fixed overhead (1 GiB) and the bytes per pixel (2 KiB)
are unmeasured placeholders**, not results. They are injectable (`EstimateParams`) and are replaced
by values from the measurement harness once real peak memory is known.

A job that does not fit is refused with the reason, the numbers and the largest size that would
fit. It is only adjusted when the caller chose `AdjustPolicy::AllowDownscale`: the image is
shrunk with the same aspect ratio, sides rounded down to a multiple of 16, and never below the
model's `min_side`. A model whose weights alone exceed the budget is refused whatever the size.
There is no command-line flag for this yet; the local backend is not selectable from the CLI.

## Worker artifacts

Each output path and its temporary file are registered in the project's `ArtifactRegistry` before
the worker writes them, so a crash cannot leave files that cleanup would not know. The owner takes
them with `LocalBackend::registered_artifacts` into the build state's artifact set; cleanup then
removes only those paths.

## Assessment extension

*Not implemented; a proposal for a worker that can also review images.* The semantic review
(`build::review::Assessor`, see [Build engine](../build/#assessment-review-and-ranking)) is a trait
so that a vision-language model can sit behind it. A worker would offer it as one more operation of
protocol version 1. A worker that does not know it answers `unknown_op`, which the host treats as
"no assessor available", so existing hosts and workers keep working:

```json
{"v":1,"id":7,"op":"assess","image":".imgen/candidates/ab/ab12....png",
 "prompt":"...","figures":[{"id":"elin","description":"..."}],"style":["..."],
 "criteria":["text","identity","style","defects"]}
```

```json
{"v":1,"id":7,"ok":true,"result":{"assessor":{"name":"...","version":"..."},
 "scores":[{"criterion":"text","score":2,"uncertainty":0.2,"reason":"..."}],
 "figures":[{"asset":"elin","seen":"yes","reason":"..."}]}}
```

The image path is project-relative and must pass the same checks as other paths. The host
validates the answer (scores 0 to 2, uncertainty 0 to 1); a missing criterion or figure is
recorded as not assessed, never as a good score. The operation reads an image and produces no
image, so it cannot change what a build made.
