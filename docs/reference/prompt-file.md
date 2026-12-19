---
title: Prompt file format
description: Fields, types and precedence for the JSON file passed to --prompt-file.
order: 2
---

A prompt file is either a JSON array of jobs or an object with optional `defaults` and a
required `jobs` array. Anything else is rejected before a request is sent.

## Jobs

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `prompt` | string | yes | Text prompt for the image. |
| `out` | string | yes | Output path. Missing directories are created. |
| `width` | integer | no | Width in pixels. |
| `height` | integer | no | Height in pixels. |
| `provider` | string | no | `replicate`, `gemini`, `higgsfield`, `fal` or `segmind`. |
| `model` | string | no | Model of the job's provider: `owner/name` on Replicate, a model id on Gemini, an endpoint id on Higgsfield and fal.ai, a slug on Segmind. |
| `webp` | number | no | Save as WebP with this quality (0–100). |
| `crops` | array or string | no | Crop presets/profiles cut from the image (`["og", "pin"]` or `"og,pin"`); `[]` turns `--crops` off for this job. See [Crops](../../guides/crops/#in-a-batch). |
| `focus` | string | no | Focus of this job's crops (`top`, `50:30`, …). |

Fields not listed here are refused: imgen stops before sending any request and names every
unknown field (`job 2 (out/b.png): unknown field "guidance"`), so a provider parameter or a typo
is never dropped without a trace. imgen does not forward unknown fields to the provider.

## Defaults

Only in the object form. Same meaning as on a job.

| Field | Type |
| --- | --- |
| `provider` | string |
| `model` | string |
| `width` | integer |
| `height` | integer |
| `webp` | number |
| `crops` | array or string |
| `focus` | string |

## Precedence

Per job, each value is taken from the first place that sets it:

1. the job itself,
2. `defaults`,
3. the CLI flag (`--provider`, `--model`, `--width`, `--height`, `--webp`, `--crops`, `--focus`),
4. the built-in default (`replicate`, 1024, 768, no WebP).

The **model** follows the provider of the job: the job's or `defaults`' `model`, then `--model`
only if the job's provider equals `--provider`, then the provider's default model
(`black-forest-labs/flux-1.1-pro` on Replicate, `gemini-nano-banana-3` on Gemini,
`higgsfield-ai/soul/v2/standard` on Higgsfield, `fal-ai/flux/dev` on fal.ai, `flux-1.1-pro` on
Segmind). A model id belongs to one provider, so
`--model` never reaches a job that runs on another one.

Jobs of several providers can share one batch; each provider used needs its credentials
(`REPLICATE_API_TOKEN`, `GEMINI_API_KEY`, `HF_API_KEY_ID` and `HF_API_KEY_SECRET`, `FAL_KEY`,
`SEGMIND_API_KEY`).

`--out` and the positional prompt are ignored when `--prompt-file` is given.

## Example

The repository ships this file as `prompts.example.json`:

```json
{
  "defaults": {
    "model": "black-forest-labs/flux-1.1-pro",
    "width": 1024,
    "height": 768,
    "webp": 80
  },
  "jobs": [
    {
      "prompt": "A serene mountain landscape at sunset with golden light filtering through the clouds",
      "out": "output/mountain_sunset.png"
    },
    {
      "prompt": "A futuristic cityscape with neon lights and flying cars, cyberpunk aesthetic",
      "out": "output/neon_city.png",
      "width": 1920,
      "height": 1080
    },
    {
      "prompt": "A cozy coffee shop interior with warm lighting and rain on the windows",
      "out": "output/coffee_shop.png",
      "model": "black-forest-labs/flux-schnell"
    },
    {
      "prompt": "Portrait of a calico cat sitting on a stack of old books, oil painting style",
      "out": "output/cat_portrait.png",
      "width": 768,
      "height": 1024
    },
    {
      "prompt": "Aerial view of a coral reef with crystal clear turquoise water, photorealistic",
      "out": "output/coral_reef.png"
    }
  ]
}
```

Because `webp` is set in `defaults`, all five images are saved as `.webp`.

A job can also choose its provider:

```json
{
  "defaults": { "provider": "gemini" },
  "jobs": [
    { "prompt": "A harbour at dawn", "out": "output/harbour.png" },
    { "prompt": "A neon street", "out": "output/neon.png", "provider": "higgsfield", "model": "z-image/turbo" }
  ]
}
```

## Convert a batch to a project

```text
imgen convert BATCH [--out FILE]
```

writes the batch as a project manifest (default `imgen.yaml`, never overwritten). Batch mode is
not deprecated and keeps working unchanged; convert when you want plan/apply, caching and
references. Each job becomes a scene named after its output file; `defaults` and the built-in
defaults become the manifest `defaults`, and a scene overrides only what differs.

The conversion is lossless or it refuses and names the job. A manifest cannot hold:

- a job with a provider other than Replicate,
- unknown job fields,
- jobs writing to different folders, or with different `webp` settings,
- output files outside a folder, or two jobs with the same file name,
- an output without `webp` that does not end in `.png`.

The converted project is built by plan/apply, not by the batch runner: it needs a model catalog
that lists the models, seeds are derived per scene, and `--backend replicate` (or
`backend.allow_cloud`) is needed to run it. Output paths are relative to the manifest's directory.
