---
title: API token
description: imgen authenticates with credentials from environment variables - REPLICATE_API_TOKEN, GEMINI_API_KEY, HF_API_KEY_ID and HF_API_KEY_SECRET, FAL_KEY or SEGMIND_API_KEY, depending on the provider.
order: 2
---

The default provider is Replicate; `--provider gemini`, `higgsfield`, `fal` and `segmind` use the
other sections below. Only the credentials of the providers a run uses are needed.

## Create a token

Sign in at [replicate.com](https://replicate.com/) and create a token under
[Account → API tokens](https://replicate.com/account/api-tokens). Tokens start with `r8_`.

Replicate bills every prediction to the account that owns the token. Check the price on the
model page before large batches.

## Set it

imgen reads the token from the environment (on macOS also from the keychain, see below). There is no flag and no config file.

```sh
export REPLICATE_API_TOKEN="r8_your_token_here"
```

Add the line to your shell profile to keep it across sessions, or use a per-project tool such as
direnv. imgen does not load `.env` files itself.

## macOS keychain

On macOS imgen also looks in the keychain when the environment variable is missing. The service
name is the variable name:

```sh
security add-generic-password -a "$USER" -s GEMINI_API_KEY -w
```

`-w` as the last option makes `security` prompt for the value instead of taking it on the command
line. The same works for `REPLICATE_API_TOKEN`, `HF_API_KEY_ID` and `HF_API_KEY_SECRET`. The
environment variable wins when it is set; the keychain lookup exists on macOS only.
`IMGEN_API_TOKEN` for `imgen serve` is read from the environment only.

## Gemini

`--provider gemini` reads an AI Studio key from `GEMINI_API_KEY`:

```sh
export GEMINI_API_KEY="your_ai_studio_key"
```

Image output has no free tier: it needs the paid Gemini API tier. Google AI Pro and Ultra
subscribers get monthly Google Cloud credits that can pay for it after a one-time $5 prepayment,
see [Google AI plans](https://ai.google.dev/gemini-api/docs/google-ai-plans).

## Higgsfield

`--provider higgsfield` reads a key id and a secret from `HF_API_KEY_ID` and `HF_API_KEY_SECRET`.
Create them at [console.higgsfield.ai](https://console.higgsfield.ai/):

```sh
export HF_API_KEY_ID="your_key_id"
export HF_API_KEY_SECRET="your_key_secret"
```

The API bills a prepaid USD balance of its own, separate from the plans of the Higgsfield website.

## fal.ai

`--provider fal` reads the key from `FAL_KEY`. Create it at
[fal.ai/dashboard/keys](https://fal.ai/dashboard/keys):

```sh
export FAL_KEY="your_fal_key"
```

## Segmind

`--provider segmind` reads the key from `SEGMIND_API_KEY` (it starts with `SG_`). Create it in the
[Segmind console](https://www.segmind.com/console/api-keys):

```sh
export SEGMIND_API_KEY="SG_your_key"
```

## When it is missing

The check runs before anything else, so no request is sent. Without a provider flag it is the Replicate token:

```text
$ imgen "A sunset over the ocean"
Error: REPLICATE_API_TOKEN is not set (environment or macOS keychain)
```

On other systems the message reads `Environment variable REPLICATE_API_TOKEN is not set`.

The exit code is 1. The other providers name their own variable the same way
(`GEMINI_API_KEY`, `HF_API_KEY_ID`, `HF_API_KEY_SECRET`).

## What the token is used for

With Replicate, two kinds of requests carry the token: the model lookup that reads the input schema
([Automatic schema detection](../../guides/schema-detection/)) and the prediction itself, including
polling for the result. An invalid token therefore fails at the model lookup, before any image is
generated.

Continue with the [Quickstart](../quickstart/).
