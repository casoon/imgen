---
title: Choosing a model
description: Pick the provider with --provider and the model with --model, per job in a prompt file, or keep the FLUX Pro default.
order: 1
---

## Set the provider

`--provider replicate|gemini|higgsfield|fal|segmind` chooses the cloud provider for prompt and batch jobs; the
default is `replicate`. Each provider has its own credentials, see
[API token](../../getting-started/api-token/), and its own default model. In a prompt file,
`provider` can be set per job or in `defaults`.

```sh
imgen "A cat in space" --provider gemini --out cat.png
```

## Set the model

On Replicate, models are addressed as `owner/name`, exactly as in the Replicate URL:

```sh
imgen "A cat in space" --model stability-ai/sdxl --out cat.png
```

Without `--model`, imgen uses the provider's default: `black-forest-labs/flux-1.1-pro` on Replicate,
`gemini-nano-banana-3` on Gemini, `higgsfield-ai/soul/v2/standard` on Higgsfield, `fal-ai/flux/dev`
on fal.ai, `flux-1.1-pro` on Segmind. In a prompt file,
set `model` in `defaults` or on a single job; see [Batch mode](../batch-mode/). In a batch,
`--model` applies only to jobs whose provider equals `--provider`.

imgen always runs the model's **latest published version**. It looks the version up once per model
and run, so a batch with ten jobs on the same model makes a single lookup.

## Which models work on Replicate

Any Replicate model that accepts a `prompt` input and returns an image URL (or a list whose first
entry is an image URL). The size and format inputs are detected per model, see
[Automatic schema detection](../schema-detection/).

The README lists these as tested starting points:

| Model | Notes |
| --- | --- |
| `black-forest-labs/flux-1.1-pro` | Default. Accepts exact pixel sizes, delivers WebP server-side. |
| `black-forest-labs/flux-1.1-pro-ultra` | Highest resolution of the FLUX family. |
| `black-forest-labs/flux-schnell` | Fast and cheap, good for drafts. |
| `black-forest-labs/flux-dev` | Open-source FLUX variant. |
| `ideogram-ai/ideogram-v3-quality` | The best choice when the image must contain legible text. |
| `stability-ai/sdxl` | Stable Diffusion XL. |
| `stability-ai/stable-diffusion-3` | Stable Diffusion 3, moderate text rendering. |

Prices and speed are set by Replicate and change over time; check the model page before large
batches.

## Gemini models

A fixed list; any other id is refused before a request is sent.

| Model | Size tiers |
| --- | --- |
| `gemini-nano-banana-3` | 1K, 2K, 4K, 8K. Default. |
| `gemini-nano-banana-2.1` | 1K, 2K, 4K. |
| `gemini-3.1-flash-image` | 1K, 2K, 4K. |
| `gemini-3-pro-image` | 1K, 2K, 4K. |
| `gemini-3.1-flash-lite-image` | 1K, 2K. |
| `gemini-2.5-flash-image` | No size tier. |

imgen picks the allowed aspect ratio closest to `--width` and `--height` and the smallest size
tier whose pixel edge covers the longer side (capped at the model's largest tier). The image
has the size Gemini delivers for that ratio and tier, not exactly `--width` x `--height`. The
provider always returns PNG; WebP is converted locally. Gemini answers in a single request
with a 300-second HTTP timeout. Reference images are not supported.

## Higgsfield models

A fixed list of endpoint ids:

| Model | Resolution (longer side up to 1024 / above) |
| --- | --- |
| `higgsfield-ai/soul/v2/standard` | `720p` / `1080p`. Default. |
| `recraft/v4.1/pro/text-to-image` | `2k` / `2k` |
| `xai/grok-imagine-image-2.0` | `1k` / `2k` |
| `z-image/turbo` | `1k` / `2k` |

As with Gemini, imgen sends the closest allowed aspect ratio of the model and the resolution tier
for the longer side, so the pixel size is what Higgsfield delivers for them. A download that is not PNG is
converted to PNG; WebP is converted locally. Reference images are not supported. Higgsfield jobs
are polled for up to 300 seconds.

## fal.ai models

Any fal.ai endpoint id works, as in the fal.ai URL (`fal-ai/flux/dev`, the default). For
`fal-ai/flux/dev`, `fal-ai/flux/schnell` and `fal-ai/flux-pro/v1.1` imgen sends the exact
`--width` x `--height`, PNG output, `--seed` and (not on FLUX Pro) the step count. Other endpoints
get only the prompt, the size and the seed. Reference images are not supported. Jobs are polled for
up to 300 seconds.

## Segmind models

Models are Segmind slugs (`flux-1.1-pro`, the default). For `flux-1.1-pro` the size is rounded to a
multiple of 16 and must lie between 256 and 1440 px per side; `flux-schnell` takes 128 to 2048 px
and 1 to 8 steps. Other slugs get only the prompt, width, height and seed. A download that is not
PNG is converted to PNG; WebP is converted locally. Reference images are not supported. Jobs are
polled for up to 300 seconds.

## Projects

`plan` and `apply` (projects, `imgen.yaml`) run with Replicate or the local backend only;
`imgen convert` refuses a batch with a job on another provider.

## When a model fails to resolve

A typo in the name, a private model or a model without a published version stops the run before
any image is generated. The error names the model and repeats the API response, for example
`Failed to resolve model owner/name: 404 Not Found …`.
