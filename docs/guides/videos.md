---
title: Videos
description: Make short MP4 clips from a prompt and optional start and end images with Gemini (Omni Flash) or Higgsfield, with a cost estimate first.
order: 8
---

`imgen video` makes a short clip, 3 to 15 seconds for most models, from a prompt and optionally a
start image and an end image. The result is an MP4 file, written as the provider delivers it.

```sh
imgen video "A lighthouse in a storm, waves crashing" --out storm.mp4
imgen video "Slow orbit around the Earth" --image earth.png --out earth.mp4 \
  --provider higgsfield --duration 8 --resolution 1080p
```

## Providers

| Provider | Models | Needs |
| --- | --- | --- |
| `gemini` (default) | `gemini-omni-1.2-flash` | `GEMINI_API_KEY` |
| `higgsfield` | `bytedance/seedance-2.5/image-to-video` (default), `kling-video/o3/first-last-frame`, `bytedance/seedance-2.5/reference-to-video` | `HF_API_KEY_ID`, `HF_API_KEY_SECRET` |

See [API token](../../getting-started/api-token/) for the keys. Choosing the provider is the
explicit consent to send the prompt and images to it.

- **Gemini:** prompt only, or with a start image and optionally an end image (then 3 to 10
  seconds). Aspect ratio 16:9 or 9:16, resolution 360p, 720p, 1080p or 4k (1080p and 4k are
  upscaled), 3 to 15 seconds. **Gemini clips always have sound**; `--audio` has no effect.
- **Seedance image-to-video:** needs a start image, optionally an end image; 4 to 30 seconds,
  480p, 720p or 1080p. The clip keeps the ratio of the start image. The prompt is optional.
- **Kling O3 first-last-frame:** needs a start image and a prompt, optionally an end image; 3 to
  15 seconds, 16:9, 9:16 or 1:1. `--resolution` maps to Kling's mode: 720p is `std`, 1080p `pro`
  (the default), 4k is `4k`.
- **Seedance reference-to-video:** 1 to 30 reference images (`--image`, repeatable), no end
  image; 4 to 30 seconds, ratios 16:9, 4:3, 1:1, 3:4, 9:16 and 21:9.

Higgsfield clips have no sound unless you pass `--audio`. The defaults are 5 seconds, 16:9 and
720p (Kling: 1080p). Limits are checked before anything is sent.

## Cost

imgen prints an estimate before it starts. If it is over 1 USD, or if stdin is not a terminal,
the run only starts with `--yes`.

- **Gemini:** seconds times the price of the resolution, from a table in imgen: 360p $0.023/s,
  720p $0.07/s, 1080p $0.104/s, 4k $0.209/s (Google's pricing page, 2026-12-16). Eight seconds at
  720p is about $0.56. Check Google's current prices; there is no free tier.
- **Higgsfield:** the price comes from Higgsfield's estimate endpoint for the exact request.

`--estimate` prints the estimate and stops. For Gemini this needs no network; for Higgsfield
the images are uploaded and the estimate is requested, but nothing is generated.

## Start and end images

`--image` is the first frame, `--last-image` the last. The files are sent to the provider (Gemini
as part of the request; Higgsfield uploads them to its storage first and the clip request refers
to the returned address). Do not use photos that must not leave your machine. Higgsfield keeps
files for about seven days after a request.

## Output

- The MP4 bytes are written unchanged after checking that they are an MP4. Nothing is converted.
- An existing file is not overwritten without `--force`.
- Gemini returns the video in one long call (up to ten minutes); Higgsfield is polled for up to
  15 minutes.

## Batch

```sh
imgen video --batch clips/clips.json --provider higgsfield --estimate
imgen video --batch clips/clips.json --provider higgsfield --out-dir out --yes
```

The file has `clips` and optional defaults in `gemeinsam`; a single clip object works too (its
name is the name of the directory the file is in).

```json
{
  "clips": [
    {"name": "impact", "endpunkt": "kling-video/o3/first-last-frame",
     "referenz": "refs/a.png", "endbild": "refs/b.png", "prompt": "…", "dauer_s": 8},
    {"name": "dust", "referenz": "refs/c.png", "prompt": "…", "dauer_s": 10}
  ],
  "gemeinsam": {"aufloesung": "1080p", "seitenverhaeltnis": "16:9", "ton": false}
}
```

| Field | Meaning |
| --- | --- |
| `name` | Output file name: `<out-dir>/<name>.mp4` (default: the directory of the JSON file) |
| `endpunkt` | Model |
| `referenz` | Start image (a list of images for reference-to-video), relative to the JSON file |
| `endbild` | End image |
| `prompt`, `dauer_s`, `aufloesung`, `seitenverhaeltnis`, `ton` | Prompt, seconds, resolution, aspect ratio, sound |

A clip's own value wins over `gemeinsam`; command line options (`--model`, `--duration`, …) fill
what both leave out. Other keys are ignored. The estimate is the sum over all clips with one
`--yes` for the total. Clips run one after the other; a failed clip does not stop the others,
and the exit code is non-zero when any failed. Batch runs default to `--provider higgsfield`.
