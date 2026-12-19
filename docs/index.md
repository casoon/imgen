---
title: Overview
description: What imgen does, what it needs, and how this documentation is organised.
order: 0
---

**Status:** in active development. Single prompts and JSON batches run against Replicate, Gemini,
Higgsfield, fal.ai or Segmind; projects run against the Replicate API; the local backend is experimental: MFLUX on Apple Silicon has run with FLUX.2 klein 4B,
the diffusers engine for NVIDIA has not yet run on real hardware.

imgen is a command-line tool that generates images through the
[Replicate API](https://replicate.com/), Google's Gemini API, Higgsfield, fal.ai or Segmind (`--provider`). You pass a
prompt, it creates a job, waits for the result and saves the image to disk. A JSON prompt file runs many jobs in one go.

## What it does

- Works with any Replicate model that takes a `prompt` and returns an image URL. The default is
  `black-forest-labs/flux-1.1-pro`.
- Reads each model's input schema from the API and decides how to send the requested size: exact
  pixels, the closest allowed aspect ratio, or plain `width` and `height`.
- Saves PNG or WebP. Models with server-side format selection deliver WebP directly; for all others
  imgen converts locally.
- Retries rate-limited requests and gives up on a single image after 120 seconds.

## What it needs

An account with the provider you use and its credentials in the environment: `REPLICATE_API_TOKEN`
(default), `GEMINI_API_KEY` or `HF_API_KEY_ID` and `HF_API_KEY_SECRET`; see
[API token](getting-started/api-token/). The provider bills each job to that account. imgen talks
only to the provider's API and downloads the image from the URL the API returns (Gemini returns the
image in the response).

## How the docs are organised

- **Getting started:** [installation](getting-started/installation/),
  [API token](getting-started/api-token/) and a [quickstart](getting-started/quickstart/).
- **Guides:** [choosing a model](guides/models/), [automatic schema detection](guides/schema-detection/),
  [batch mode](guides/batch-mode/), [WebP output](guides/webp/), [crops](guides/crops/) and [layers](guides/layers/).
- **Reference:** [CLI options](reference/cli/) and the [prompt file format](reference/prompt-file/).
