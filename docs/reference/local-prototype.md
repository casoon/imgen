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

One catalog, `catalogs/local.catalog.json`, holds every prepared model, because routing
(`model: auto`) chooses only within a single catalog. Each entry names its `engine` and
`platforms`, so a host sees only the entries it can run. Two engine parameter files sit next to it,
keyed by model id: `catalogs/mflux.engine-params.json` and `catalogs/diffusers.engine-params.json`;
they replace the hand-written `params.json` of step 2 when you run through `imgen apply`.

Revision, file sizes and SHA-256 hashes come from the Hugging Face API at the pinned commit. All
repositories are public (not gated) and Apache-2.0. Sizes are the download in GB (10^9) summed over
the listed files. Reference counts and size limits marked "conservative" are not from the model
documentation. No runtime memory has been measured; where a figure exists it is the vendor's and is
stored as `memory` in the entry, otherwise imgen estimates from the file sizes.

| Class | Model (catalog id) | Engine | Download | Source of the figures |
| --- | --- | --- | --- | --- |
| Mac, 16 GB | `mflux-community/flux2-klein-4b-mflux-q4` | mflux | 4.6 GB | Tree API; up to 4 references (provider's API reference). Weights fit the 12 GiB budget. |
| Mac, 24 to 32 GB | `mflux-community/flux2-klein-4b-mflux-q8` | mflux | 8.6 GB | Tree API; the card's "17.1 GB" for q8 is wrong, the listed files sum to 8.6 GB. |
| Mac, 48 GB and up | `black-forest-labs/FLUX.2-klein-4B` (bf16) | mflux | 16.0 GB | Tree API; MFLUX loads the Diffusers-layout files through `model_path` (not yet verified). |
| Mac, optional | `mflux-community/z-image-turbo-mflux-q8` | mflux | 11.0 GB | Tree API; text-to-image only; MFLUX `ZImageTurbo` and `z_image_turbo` (MFLUX docs). Size limits conservative. |
| Mac, 48 GB and up, optional | `mflux-community/qwen-image-edit-2511-mflux-q4` | mflux | 29.0 GB | Tree API; MFLUX `QwenImageEdit` with `qwen_image_edit_2511` (MFLUX docs). Needs at least one reference. 3 references and the size limits are conservative (the 2509 card names 1 to 3 images as best). |
| NVIDIA, 16 GB and up | `black-forest-labs/FLUX.2-klein-4B-diffusers` | diffusers | 16.0 GB | Tree API; same repository and revision as the bf16 entry above, Diffusers layout with `model_index.json` and `scheduler/`. Memory: about 13 GB VRAM, vendor figure (model card). |
| NVIDIA, 24 GB and up, optional | `Tongyi-MAI/Z-Image-Turbo` | diffusers | 32.8 GB | Tree API; text-to-image only; the weights are stored in fp32 and loaded as bf16. Memory: 16 GB VRAM, vendor figure (model card, "fits comfortably within 16G VRAM"). |

The bf16 Mac entry and the NVIDIA FLUX.2 klein entry use the same Hugging Face repository but need
different file sets, so they have different ids; the suffix `-diffusers` is imgen's, not the
repository's. Left out: Qwen-Image-Edit-2511 for NVIDIA (the repository is public and
Apache-2.0, but no GPU memory need is documented) and an 8 GB NVIDIA entry (no measurement).

Catalog order is quality first within a model family, because without `routing.prefer` the first
qualifying entry wins: klein bf16, q8, q4, then Z-Image, then Qwen-Image-Edit. A host therefore gets
the largest klein that fits its memory budget. Z-Image and Qwen-Image-Edit come after klein and are
reached by naming the model. Qwen-Image-Edit cannot generate without a reference image. On a Mac
with 16 GB, `routing.prefer: [lightest]` pins the choice to q4; without it the size estimate admits
q8 for 1024x576.

```sh
imgen models --catalog catalogs/local.catalog.json pull mflux-community/flux2-klein-4b-mflux-q4
imgen models --catalog catalogs/local.catalog.json pull black-forest-labs/FLUX.2-klein-4B-diffusers
```

A project then runs with the local backend, for example on a Mac:

```sh
imgen apply --backend local --worker worker/imgen_worker.py --engine mflux \
  --catalog catalogs/local.catalog.json \
  --engine-params catalogs/mflux.engine-params.json
```

On Windows or Linux with an NVIDIA GPU, use `--engine diffusers` and
`--engine-params catalogs/diffusers.engine-params.json`. The diffusers parameters are
`pipeline` (`diffusers:<Class>`), `torch_dtype`, `offload` (`null`, `model` or `sequential`),
`quantization`, `kwargs` and `path_kwarg`. FLUX.2 klein uses `model` offload; Z-Image-Turbo runs
without offload.

Verified on an M4 Pro with 48 GB and MFLUX 0.24.0 (2026-12-15): `pull` of
`mflux-community/flux2-klein-4b-mflux-q8` completes and verifies, MFLUX loads the pre-quantized
directory without a quantize setting, and `imgen apply --backend local` builds text-to-image and
reference scenes at 1024x576 with 4 steps. Not yet verified: the other pre-quantized directories
(klein q4, Z-Image, Qwen), that the Qwen-Image-Edit-2511 repository works with
`qwen_image_edit_2511` (its card names `--base-model qwen-image-edit`), and whether MFLUX needs the
78-byte `manifest.json` of the Qwen repository (it is listed to be safe).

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
{"class": "mflux.models.<family>:<ClassName>", "edit_class": null,
 "model_config": "<ModelConfig method name>", "kwargs": {}, "path_kwarg": null}
```

`class` generates from text. `edit_class` is optional and is used for jobs with reference images;
some MFLUX families split the two modes into separate classes (FLUX.2 klein: `Flux2Klein` and
`Flux2KleinEdit`, which fails without a reference). Only one of the two is kept in memory.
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
