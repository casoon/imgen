---
title: Edit your own photo with Gemini
description: Change a photo with a prompt and keep the scene, for example summer to winter or a glacier then and now, with Nano Banana 3 on Gemini.
order: 9
---

`--image` hands your own photo to Gemini together with the prompt. The model edits the photo: the
landscape, framing and perspective stay, only what the prompt describes changes.

## Before and after

Same view, other season:

```sh
imgen --provider gemini "Same scene in deep winter, snow on the ground" \
  --image foto.jpg --out winter.png
```

Describe the change, not the whole picture. "Same scene, glacier as it looked 100 years ago,
larger and thicker" works better than a new scene description. Name what must stay the same if
the model changes too much.

## Details

- Only Gemini supports `--image`. With `--provider replicate` or `higgsfield` imgen stops before
  any request with an error about reference images.
- The option is repeatable, up to 14 photos. The first one decides the output size.
- Without `--width` and `--height` the result has the photo's aspect ratio, with the longer edge
  at most 2048 px (the 2K tier), so a camera photo does not end up in the more expensive 4K
  tier. Pass `--width` and `--height` to choose the size yourself.
- JPEG, PNG and WebP are sent as they are, other formats are converted to PNG first.
- The photo is uploaded to Google; imgen prints a line when it does. Do not use photos you may
  not send to Google.
- The cost is about that of one generated image of the same size. The photos themselves add no
  extra charge beyond input tokens.
- Needs `GEMINI_API_KEY`, see [Choosing a model](../models/).
