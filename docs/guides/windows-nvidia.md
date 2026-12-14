---
title: Windows and Linux with NVIDIA
description: Run imgen locally on an NVIDIA GPU with the diffusers engine, the Python environment it needs, how to start the worker and what to watch for. Not yet run on hardware.
order: 5
---

> **Status: not yet run on hardware.** The diffusers engine is tested with stand-ins for torch and
> diffusers, not on a GPU. Nothing here is a measured result; the VRAM figures in the catalog are
> estimates until someone measures them (see [Measuring](#measuring)).

imgen runs local models through a Python worker (see [Local worker and
resources](../../reference/worker-protocol/)). On Apple Silicon that is MFLUX. On Windows and Linux
with an NVIDIA GPU the worker uses the `diffusers` engine on top of PyTorch with CUDA. Models for
this engine are catalog entries with `"engine": "diffusers"` and `platforms` that name Windows or
Linux; imgen refuses a model on the wrong platform or engine before it starts a worker.

## What you need

- An NVIDIA GPU and a current driver. The PyTorch wheels bring their own CUDA runtime, so you do
  not install the CUDA toolkit; the driver must be new enough for the CUDA version of the wheel
  (check the PyTorch install page for the combination).
- Python 3.10 or newer (64-bit), in its own virtual environment.
- Disk space for the PyTorch wheels (several GB) and the model weights.

## Python environment

PowerShell on Windows:

```powershell
py -3 -m venv C:\imgen-venv
C:\imgen-venv\Scripts\python.exe -m pip install --upgrade pip
# torch: take the index URL for your CUDA version from pytorch.org (cu128 is an example)
C:\imgen-venv\Scripts\python.exe -m pip install torch --index-url https://download.pytorch.org/whl/cu128
C:\imgen-venv\Scripts\python.exe -m pip install diffusers transformers accelerate safetensors
# only for catalog entries with 4-bit or 8-bit quantization:
C:\imgen-venv\Scripts\python.exe -m pip install bitsandbytes
```

On Linux use `python3 -m venv ~/imgen-venv` and `~/imgen-venv/bin/python`. The `cu128` index is
an example, not a recommendation: pick the one that matches your driver. A plain
`pip install torch` from PyPI may give a CPU-only build on Windows, which the worker reports as
`cuda_missing`.

Check the environment before imgen does:

```powershell
C:\imgen-venv\Scripts\python.exe -c "import torch, diffusers; print(torch.__version__, torch.version.cuda, torch.cuda.is_available(), diffusers.__version__)"
```

The last-but-one value must be `True`. Some newer pipelines (FLUX.2 klein among them) were first
documented with a diffusers install from the Git repository; check that your diffusers release
contains the pipeline class the catalog entry names, otherwise the worker answers
`pipeline_missing`.

## Start imgen with the worker

Point `--python` at the interpreter of the environment and `--worker` at `worker/imgen_worker.py`:

```powershell
imgen models pull black-forest-labs/FLUX.2-klein-4B
imgen apply --backend local --engine diffusers `
  --python C:\imgen-venv\Scripts\python.exe --worker .\worker\imgen_worker.py `
  --catalog .\imgen.catalog.json --engine-params .\imgen.engine-params.json `
  --memory-gib 12 --memory-kind vram
```

`--python`, `--worker` and `--models-dir` can also be set with `IMGEN_PYTHON`, `IMGEN_WORKER` and
`IMGEN_MODELS_DIR`; the file names for `--catalog` and `--engine-params` above are placeholders for your own. imgen starts the interpreter directly, never through a
shell, so `--python` takes `python.exe`, a full path or the `py` launcher, but not `cmd`,
`powershell` or a `.bat` file. Without `--memory-gib`/`--memory-profile` imgen reads the VRAM of the
NVIDIA GPU; set it explicitly if detection does not match what you want to allow.

The engine parameters of a model (pipeline class, dtype, offload, quantization) come from the
catalog's engine-params file; the format is in [Local worker and
resources](../../reference/worker-protocol/#the-diffusers-engine).

## Things to know

- **VRAM and RAM are two budgets.** `offload: "model"` keeps only the active component (text
  encoder, transformer, VAE) on the GPU and the rest in system RAM, so a model larger than your
  VRAM can run, but it needs the weights in RAM and every step moves data over PCIe: it is slower.
  `offload: "sequential"` saves the most VRAM and is very slow. Without offload the whole pipeline
  must fit into VRAM.
- **Quantization trades quality for memory.** 4-bit NF4 and 8-bit via bitsandbytes shrink the
  transformer and text encoder; the effect on quality and on a given GPU generation is not
  measured here.
- **Out of memory is an answer, not a crash.** When CUDA runs out of memory during a job the
  worker reports `out_of_memory`, imgen turns it into a resource-limit error and the worker stays
  up. Try a smaller size (`--allow-downscale`) or a model with more offload.
- **The first load is slow.** Weights are read from disk once per worker, and the first start
  imports torch, which can take several seconds on a cold disk.
- **No network from the worker.** Weights come from the imgen model store only; run
  `imgen models pull` first. The worker sets `local_files_only=True` and never `trust_remote_code`.
- **Hugging Face cache on Windows** keeps copies instead of symlinks unless Developer Mode is on.
  imgen's model store is not that cache, but tools you use to download weights may be.
- **Antivirus and long paths:** keep the environment and the model store on short paths; a
  virtual environment deep in a profile folder can hit path-length limits.

## Measuring

`worker/measure.py` drives the worker like imgen does and records load time, run time, resident
memory and, for this engine, the GPU peak (`worker_peak_vram_bytes`, from
`torch.cuda.max_memory_allocated()`; it does not include the CUDA context or the allocator's
cache, so `nvidia-smi` will show more):

```powershell
C:\imgen-venv\Scripts\python.exe worker\measure.py --engine diffusers `
  --model black-forest-labs/FLUX.2-klein-4B --revision REV --model-path D:\models\flux2-klein `
  --params params.json --prompt "a lighthouse at dusk" --width 1024 --height 576 `
  --out-dir out --report report.json
```

Run it once per GPU class you care about and put the numbers into the catalog's `memory` field as
`measured`. The opt-in hardware test (`cargo test hardware_diffusers -- --ignored --nocapture`
with `IMGEN_HW_PARAMS`, `IMGEN_HW_MODEL_DIR` and `IMGEN_HW_PYTHON`) checks the whole path from
handshake to a 1024x576 image and the reported VRAM peak.
