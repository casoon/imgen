---
title: Local prototype runbook
description: Steps to run the MLX prototype and the 12-scene reference test on an Apple Silicon Mac and record load time, run time, peak memory, resolution and model version.
order: 8
---

This is the hardware part of ticket LOC-001. Nothing on this page has been run yet: no timings,
memory figures, model names or licenses are recorded here. The prototype tooling is
`worker/imgen_worker.py` (the worker, protocol in [Local worker](../worker-protocol/)) and
`worker/measure.py` (the measurement harness). Results go into a report file per run; copy the
numbers into the project plan only from those files.

## What the run has to show

1. A 16:9 image is generated locally.
2. A scene guided by reference images is generated locally.
3. Load time, run time, peak memory, resolution and model version are recorded (JSON report).
4. The 12-scene reference test is run and scored.
5. The tested MFLUX version and the license status of engine and models are fixed.

## Prerequisites

- Apple Silicon Mac. Reference machine: M4 with 48 GB unified memory. For the entry class, repeat
  with a 16 GB machine or note that it was not tested.
- Python 3.10 or newer and a virtual environment: `python3 -m venv .venv-mlx && . .venv-mlx/bin/activate`.
- `pip install mflux`, then note the exact version: `pip show mflux`. Do not run anything else
  from the package than what is listed here.
- Model weights are downloaded by you, deliberately, from the source named in the model's own
  documentation. imgen does not download them in this step. Record the model's name, revision or
  commit, quantization and license text location.

## Prepared catalogs

Two catalogs in `catalogs/` cover the two runs. Revision, file sizes and SHA-256 hashes come from
the Hugging Face API at the pinned commit; both repositories are public (not gated) and
Apache-2.0. Size limits marked conservative below are not from the model documentation.

| Catalog | Model | Use | Download | Notes |
| --- | --- | --- | --- | --- |
| `flux1-schnell.catalog.json` | `mflux-community/flux-1-schnell-mflux-q4` | 16:9 text-to-image | 9.6 GB | Community 4-bit conversion of FLUX.1-schnell for MFLUX; no reference images; sides 256 to 1024 (conservative). |
| `flux2-klein-4b.catalog.json` | `black-forest-labs/FLUX.2-klein-4B` | reference-guided scene | 16.0 GB | bf16; up to 4 references (from the provider's API reference); sides 64 to 2048, 4 MP. |

Each catalog has an engine parameter file next to it (`*.engine-params.json`, keyed by model id),
which replaces the hand-written `params.json` of step 2 when you run through `imgen apply`.

```sh
imgen models --catalog catalogs/flux1-schnell.catalog.json pull mflux-community/flux-1-schnell-mflux-q4
imgen models --catalog catalogs/flux2-klein-4b.catalog.json pull black-forest-labs/FLUX.2-klein-4B
```

A project then runs with the local backend, for example:

```sh
imgen apply --backend local --worker worker/imgen_worker.py --engine mflux \
  --catalog catalogs/flux2-klein-4b.catalog.json \
  --engine-params catalogs/flux2-klein-4b.engine-params.json
```

Not yet verified: that `pull` completes against the Hugging Face CDN, that MFLUX loads the
pre-quantized schnell directory without a quantize setting, and whether MFLUX needs the 78-byte
`manifest.json` of that repository (it is listed to be safe).

## 1. Check the worker sees MFLUX

```sh
python3 worker/imgen_worker.py --engine mflux <<< '{"v":1,"id":1,"op":"handshake"}'
```

Expected: one JSON line with `"engine_available":true`, `engine_version` and `engine_license`.
Copy both values into the report notes. If `engine_available` is `false`, the environment is not
ready and nothing else in this runbook applies.

## 2. Write the engine parameters

`params.json` tells the worker which MFLUX class and model configuration to use. These names come
from the MFLUX documentation of the model you picked, not from imgen; check them against the
installed version. Shape:

```json
{"class": "mflux.models.<family>:<ClassName>", "model_config": "<ModelConfig method name>",
 "kwargs": {}, "path_kwarg": null}
```

Only modules below `mflux.` can be loaded. `kwargs` are passed to the class constructor (for
example a quantization setting the documentation names); `path_kwarg` names the constructor
argument that receives a local model directory, if you pass `--model-path`.

## 3. One 16:9 image

```sh
python3 worker/measure.py --engine mflux --model <catalog id> --revision <revision> \
  --params params.json --prompt "<scene text>" --width 1280 --height 720 --seed 1 \
  --out-dir out/proto --report out/proto-16x9.json
```

Check `out/proto/job-c1.png` is 1280 x 720 and shows the scene. The report holds `load`
(`load_seconds`), per job `run_seconds`, `width`, `height`, `worker_peak_rss_bytes`, plus
`children_peak_rss_bytes`, `worker.engine_version`, `model.revision` and host memory.

## 4. A reference-guided scene

Put two or three reference images below the working directory (relative paths) and run:

```sh
python3 worker/measure.py --engine mflux --model <multi-reference model id> --revision <revision> \
  --params params-ref.json --prompt "<scene text naming the figure>" \
  --reference refs/figure-front.png --reference refs/place.png \
  --width 1280 --height 720 --seed 1 --out-dir out/proto-ref --report out/proto-ref.json
```

A model that takes no reference images makes the worker's engine fail; use the multi-reference
model of your choice here. Judge by eye whether the figure and place carry over.

## 5. 12-scene reference test (PLAN.md section 3)

Setup: 12 scenes, 2 figures, 2 places, 1 style; at least 4 scenes with both figures; 2 candidates
per scene. Write `jobs.json` (one entry per scene, with its references) and run:

```sh
python3 worker/measure.py --engine mflux --model <id> --revision <revision> --params params-ref.json \
  --job-file jobs.json --candidates 2 --out-dir out/ref12 --report out/ref12.json \
  --scoring-csv out/ref12-scoring.csv
```

The report must show `health_after.load_count` equal to 1: all 24 images came from one load.
Fill `out/ref12-scoring.csv` by hand with 0 to 2 for text match, identity, style and defects
(maximum 8 per candidate). Proposed threshold: at least 10 of 12 scenes with a candidate that has
at least 7 of 8 points and no criterion at 0. This is an empirical gate, not a quality promise.

## 6. Memory notes

`peak_rss_bytes` is resident memory of the worker process. GPU allocations in unified memory may be
only partly counted; quote the figures as lower bounds. For a cross-check, watch Activity Monitor
or run `sudo powermetrics --samplers gpu_power -i 1000` in a second terminal during a run (needs
your administrator password; run it yourself). Use the highest peak over a run to replace the
placeholder `EstimateParams` described in [Local worker](../worker-protocol/).

## 7. What to record before closing LOC-001

| Item | Where it comes from |
| --- | --- |
| MFLUX version and license string | handshake, `worker` in the report |
| Model name, revision, quantization, license and commercial-use status | model documentation, entered in the model catalog |
| Load time, run time, resolution per image | report `load`, `jobs` |
| Peak memory | report, with the lower-bound note |
| Reference test result | scoring sheet |
| Comparison with the existing cloud output for the same scenes | run the same prompts through Replicate and compare by eye |

Gate A (PLAN.md): choose the backend and reference model only after these results exist.

## Hardware-gated tests

The repository's normal test suite runs without a GPU and without model weights; the worker tests
use the `fake` engine. One test is hardware-gated and ignored by default,
`local::backend::tests::hardware_mflux_generates_a_16_9_image`. It has not been run. On the
prototype Mac, with the environment from this page:

```sh
IMGEN_HW_PARAMS=params.json cargo test hardware_ -- --ignored --nocapture
```

It generates one 1024 x 576 image through the real worker and checks the size. It does not replace
the report-based measurements above.
