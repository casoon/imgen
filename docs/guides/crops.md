---
title: Crops
description: Cut one master image into several fixed formats (16:9, Open Graph, Pinterest, LinkedIn, …) as WebP.
order: 6
---

One motif often has to exist in several formats: a 16:9, 4:3 and 1:1 image for Google, an Open
Graph image, a Pinterest pin, a LinkedIn banner. Instead of generating each format, generate one
large master and let imgen cut the formats out of it.

```sh
# while generating
imgen "Fresh orange juice on a wooden table" --width 2048 --height 2048 \
  --out rezepte/orangensaft.png --crops web-seo,pin

# from an image that already exists
imgen crop master.png --crops 16x9,4x3,1x1,og,pin --crop-dir public/images
```

Each crop is written as WebP and named `{name}-{preset}.webp`: `orangensaft-16x9.webp`,
`orangensaft-og.webp`, `orangensaft-pin.webp`, …

## Plan the master

- **Square, at least 2048×2048 px.** A square master serves wide and tall formats alike. Most
  presets are at most 1600 px wide or 1500 px tall, so a 2048 px master fills them without
  upscaling.
- **Main subject in the middle, with margin.** Wide formats (`og`, banners, covers) keep a
  horizontal band, tall ones (`pin`, stories) a vertical band. What lies at the edges of the master
  is cut off in one of them. Prompt for a centred subject with space around it.

## How a crop is made

1. The largest window with the preset's aspect ratio is placed in the master, centred on the
   **focus** as far as the edges allow.
2. The window is scaled down to the preset size (Lanczos3). Nothing is stretched or distorted.
3. The result is encoded as WebP with `--crop-quality` (default 80).

**A master too small for a preset** is not scaled up. The crop is written at the window's size
(same aspect ratio, fewer pixels) and imgen prints a warning naming the preset and both sizes.
With `--crop-upscale` the window is scaled up to the exact preset size instead.

The master is never changed and never overwritten; a crop whose name would be the master's is
refused.

## Focus

`--focus` sets where the window sits. It matters most for extreme formats such as
`linkedin-banner` (4:1) or `x-header` (3:1), which keep only a thin band of a square master.

| Value | Window centred on |
| --- | --- |
| `center` (default) | the middle |
| `top`, `bottom`, `left`, `right` | the middle of that edge |
| `top-left`, `top-right`, `bottom-left`, `bottom-right` | that corner |
| `X:Y` | X percent from the left, Y percent from the top (`50:30`) |

A focus for a single item goes after `@`; it wins over `--focus`:

```sh
imgen crop master.png --crops og,pin,linkedin-banner@50:30,x-header@top
```

`name@focus` on a profile applies to all its presets (`linkedin@top`).

## Presets

Web and SEO:

| Preset | Size | Use |
| --- | --- | --- |
| `16x9` | 1600×900 | Google Recipe/Article image, 16:9 |
| `4x3` | 1600×1200 | Google Recipe/Article image, 4:3 |
| `1x1` | 1200×1200 | Google Recipe/Article image, 1:1 |
| `og` | 1200×630 | Open Graph / link preview |
| `pin` | 1000×1500 | Pinterest standard pin, 2:3 |

Platforms, checked against the platforms' own documentation in December 2026. Platforms change
these sizes; when one differs from what you need, replace it in a preset file (below).

| Preset | Size | Status | Source |
| --- | --- | --- | --- |
| `linkedin-post` | 1200×627 | official (link image, 1.91:1) | [LinkedIn](https://www.linkedin.com/help/linkedin/answer/a521928) |
| `linkedin-square` | 1200×1200 | official (ad spec) | [LinkedIn](https://www.linkedin.com/help/lms/answer/a426534) |
| `linkedin-portrait` | 1080×1350 | ratio 4:5 official, size common | [LinkedIn](https://www.linkedin.com/help/lms/answer/a426534) |
| `linkedin-cover` | 1512×256 | official (company page cover) | [LinkedIn](https://www.linkedin.com/help/linkedin/answer/a563309) |
| `linkedin-banner` | 1584×396 | official (profile background) | [LinkedIn](https://www.linkedin.com/help/linkedin/answer/a566232) |
| `facebook-link` | 1200×630 | official | [Meta for developers](https://developers.facebook.com/docs/sharing/webmasters/images/) |
| `facebook-square` | 1440×1440 | 1:1 at Meta's current 1440 px width | [Meta ads guide](https://www.facebook.com/business/ads-guide/update/image) |
| `facebook-portrait` | 1440×1800 | official (4:5) | [Meta ads guide](https://www.facebook.com/business/ads-guide/update/image) |
| `facebook-story` | 1440×2560 | official (9:16) | [Meta ads guide](https://www.facebook.com/business/ads-guide/update/image/facebook-story) |
| `facebook-cover` | 1702×630 | twice the official 851×315 display size | [Facebook Help](https://www.facebook.com/help/125379114252045) |
| `instagram-square` | 1080×1080 | official | [Instagram Help](https://help.instagram.com/1631821640426723) |
| `instagram-portrait` | 1080×1350 | official (4:5, also for scheduling tools and the API) | [Instagram Help](https://help.instagram.com/1631821640426723) |
| `instagram-portrait-3x4` | 1080×1440 | 3:4, the tallest the app allows | [Instagram Help](https://help.instagram.com/1631821640426723) |
| `instagram-landscape` | 1080×566 | official (1.91:1) | [Instagram Help](https://help.instagram.com/1631821640426723) |
| `instagram-story` | 1080×1920 | 9:16; Meta's ads guide also takes 1440×2560 | [Meta ads guide](https://www.facebook.com/business/ads-guide/update/image/facebook-story) |
| `gbp-post` | 1200×900 | no official size; 4:3 as commonly advised | [Google Business Profile](https://support.google.com/business/answer/6103862) |
| `gbp-cover` | 1080×608 | no official size; 16:9 as commonly advised | [Google Business Profile](https://support.google.com/business/answer/6103862) |
| `gbp-logo` | 720×720 | official (recommended size for all photos) | [Google Business Profile](https://support.google.com/business/answer/6103862) |
| `x-post` | 1200×628 | official (ad spec, 1.91:1) | [X](https://help.x.com/en/business-and-advertising/creative-ad-specifications) |
| `x-square` | 1200×1200 | official (ad spec) | [X](https://help.x.com/en/business-and-advertising/creative-ad-specifications) |
| `x-header` | 1500×500 | official; about 60 px may be hidden top and bottom | [X](https://help.x.com/en/managing-your-account/how-to-customize-your-profile) |
| `youtube-thumbnail` | 1280×720 | valid; YouTube recommends up to 3840×2160 | [YouTube](https://support.google.com/youtube/answer/72431) |

Google's Recipe structured data asks for the ratios 16:9, 4:3 and 1:1 and at least 50,000 pixels
per image ([Google Search Central](https://developers.google.com/search/docs/appearance/structured-data/recipe));
`16x9`, `4x3` and `1x1` meet both.

## Profiles

A profile is a named list of presets. Wherever a preset name is accepted, a profile is too; the
list is expanded in order and duplicates are dropped.

| Profile | Presets |
| --- | --- |
| `web-seo` | `og`, `16x9`, `4x3`, `1x1` |
| `recipe` | `16x9`, `4x3`, `1x1` |
| `linkedin` | `linkedin-post`, `linkedin-square`, `linkedin-portrait`, `linkedin-cover`, `linkedin-banner` |
| `facebook` | `facebook-link`, `facebook-square`, `facebook-portrait`, `facebook-story`, `facebook-cover` |
| `instagram` | `instagram-square`, `instagram-portrait`, `instagram-portrait-3x4`, `instagram-landscape`, `instagram-story` |
| `google-business` | `gbp-post`, `gbp-cover`, `gbp-logo` |
| `x` | `x-post`, `x-square`, `x-header` |
| `pinterest` | `pin` |
| `youtube` | `youtube-thumbnail` |
| `social` | `og`, `linkedin-post`, `linkedin-square`, `facebook-portrait`, `instagram-portrait`, `instagram-story`, `x-post`, `pin` |

Profiles go straight into `--crops` (`--crops web-seo,linkedin`); there is no separate profile
flag, because a profile in a project manifest is something else (model and size of a scene).

`imgen crop --list` prints all presets and profiles, including those from your preset file.

## Your own presets

A preset file adds presets and profiles or replaces built-in ones of the same name. It is YAML,
or JSON when the name ends in `.json`. imgen reads the first of:

1. `--crop-presets FILE`,
2. `$IMGEN_CROPS`,
3. `imgen.crops.yaml` in the working directory,
4. `~/.imgen/crops.yaml`.

```yaml
presets:
  hero:
    width: 2400
    height: 1000
    focus: "50:40"          # optional: the preset's own default focus
    description: Blog hero  # optional, shown by --list
  og:                       # replaces the built-in og
    width: 1200
    height: 628

profiles:
  blog: [hero, og, pin]
  everything:
    presets: [blog, web-seo, social]
    description: all formats of a blog post
```

Names use letters, digits, `-`, `_` and `.`; width and height are 1 to 16384. Unknown fields,
unknown presets in a profile and profiles that include themselves are refused.

Focus precedence per crop: `name@focus`, then the job's `focus` (batch), then the preset's own
`focus`, then `--focus`, then `center`.

## Options

| Option | Default | Purpose |
| --- | --- | --- |
| `--crops LIST` | – | Presets and profiles, comma-separated; `name@focus` per item. |
| `--focus FOCUS` | `center` | Focus for every crop without one of its own. |
| `--crop-dir DIR` | the master's folder | Where the crops go; created if missing. |
| `--crop-name NAME` | the master's file stem | Replaces `{name}`; single image only. |
| `--crop-pattern PATTERN` | `{name}-{preset}.webp` | File name; also `{width}`, `{height}`. `.webp` is appended if missing. |
| `--crop-quality Q` | `80` | WebP quality 0–100. |
| `--crop-upscale` | off | Scale crops up to the preset size when the master is too small. |
| `--crop-presets FILE` | see above | Preset file. |

## In a batch

A job and `defaults` take `crops` (a list or a comma-separated string) and `focus`. A job's
`crops` replaces the one from `defaults` and `--crops`; `"crops": []` turns them off for that job.

```json
{
  "defaults": { "width": 2048, "height": 2048, "webp": 90, "crops": ["web-seo", "pin"] },
  "jobs": [
    { "prompt": "Orange juice", "out": "img/orangensaft.png" },
    { "prompt": "Beetroot shot", "out": "img/rote-bete-shot.png", "focus": "50:40" },
    { "prompt": "Banner", "out": "img/banner.png", "crops": "linkedin-banner@top" }
  ]
}
```

Crop names and options of all jobs are checked before the first image is generated, so a typo
costs nothing. A crop that fails counts as a failed job; the other jobs still run.

## Not (yet) in projects, HTTP API and MCP

Crops belong to single images and batches. The HTTP API and the MCP server work on project
manifests and take no per-image generation parameters, so they do not offer crops; neither does
`imgen convert`, which refuses a batch with `crops`. To crop images of a project, run
`imgen crop` on the exported files.
