---
title: Layers
description: Split a photo into a background and transparent object layers for parallax effects, with Nano Banana 3 on Gemini.
order: 7
---

`imgen layers` splits an existing image into layers: an opaque, reconstructed background and one
transparent layer per object. Stacked at the same position, the layers give the original image
again; moved against each other at different speeds, they give a parallax effect.

```sh
imgen layers photo.jpg --out-dir public/parallax --subjects "person, bike" --webp
```

This writes `layer-00-background.webp`, `layer-01-person.webp`, `layer-02-bike.webp` and
`layers.json` into `public/parallax/`. The paths are printed on stdout, one per line.

## What happens

- The image is sent to **Google Gemini** (Nano Banana 3, `gemini-nano-banana-3`); it leaves your
  machine. The key comes from `GEMINI_API_KEY`, see [API token](../../getting-started/api-token/).
- Each returned layer is billed as **one image**: about $0.05 per layer at 2K, so a background
  plus three objects is roughly $0.20. 4K costs more, 1K less; check Google's current prices.
- The call takes a few minutes. Layers are only supported by this model, so there is no `--model`.
- Every layer is a full-canvas image: objects keep their original position and scale, so the
  layers register on top of each other without further work.

## Choose the objects

`--subjects "person, bike"` names 1 to 6 objects, comma-separated. The result then has the
background plus one layer per name, in that order. Without `--subjects` the model decides and
returns the background plus 3 to 6 object layers; the files are named `layer-NN.png`.

imgen warns when the number of layers differs from what was asked for, or when a layer's size
differs from the background's. Models sometimes merge or skip objects; run it again or adjust the
list.

## Output

- `layer-00-background.png`, `layer-01-<name>.png`, … (`.webp` with `--webp`, lossless, alpha
  kept). The name is the subject, lowercased.
- `layers.json` lists source, model, size and for each layer its index, file, name (`null` when
  unnamed), width and height.
- Existing `layer-*.png|webp` or `layers.json` in the output directory are not overwritten
  without `--force`.
- `--size 1K|2K|4K` (default `2K`) sets the resolution tier.

## Use the layers for parallax

Stack the files as absolutely positioned images of equal size and move them by different amounts,
the background least:

```html
<div class="parallax">
  <img src="layer-00-background.webp" alt="">
  <img src="layer-01-person.webp" alt="" data-depth="0.4">
  <img src="layer-02-bike.webp" alt="" data-depth="0.8">
</div>
```

Check each layer before use: the reconstructed background behind an object is invented by the
model, so look at the edges where objects were removed.
