---
title: Model catalog and store
description: The versioned model catalog, the imgen models commands, integrity checks and the local-first rules.
order: 4
---

The model catalog lists which models imgen knows, what each can do and where its files come from.
`imgen models` installs and checks those files locally. Image generation through Replicate does
not use the catalog.

## Catalog file

A JSON file with an explicit schema version (currently `1`). Unknown fields, duplicate ids, unsafe
ids or file paths (`..`, absolute paths) and malformed hashes are rejected when the file is loaded.

| Field | Meaning |
| --- | --- |
| `schema_version`, `catalog_revision` | Format version and a label for this catalog state. |
| `id` | `owner/name`, unique. |
| `revision` | Pinned model revision; an install of another revision does not count. |
| `backend`, `quantization` | Adapter that runs the model and the quantization, if any. |
| `capabilities` | `max_references`, `aspect_ratios`, named `features`. |
| `limits` | `min_side`, `max_side`, optional `max_pixels`. |
| `license`, `source` | SPDX identifier (optional URL, `commercial_use`, `restrictions`) and base download URL. A missing `commercial_use` means unknown; see [Project manifest](../project/#licenses-and-provenance). |
| `files` | `path`, `sha256` (lowercase hex), `size`, optional `url` per file. |
| `fixture` | `true` marks test data; such entries can never be pulled. |

`Catalog::check_job` rejects a job before it starts when the model is unknown, a required
capability is missing (more reference images than supported, an unlisted feature) or the size is
outside the limits. A sample catalog with two fixture entries lives in
`fixtures/models/catalog.fixture.json`; it needs no GPU. imgen ships no catalog of real models.

## Commands

```text
imgen models [--catalog FILE] [--store DIR] list
imgen models info <ID>
imgen models pull <ID>
imgen models verify [ID]
imgen models remove <ID>
```

- `list` and `info` show catalog data and the install state (`installed`, `incomplete download`,
  `not installed`).
- `pull` is the only command that uses the network. It accepts `https://` sources only, sends no
  credentials, resumes an interrupted download, checks size and SHA-256 of every file and then
  moves the finished directory into place. A model that is already installed and verified is not
  downloaded again.
- `verify` re-checks the installed files against the catalog, offline. Without an id it checks
  every installed model; it exits with `1` if one fails.
- `remove` deletes an installed model and any partial download of it.

## Store layout

```text
<store>/<owner>__<name>/<revision>/       installed; contains .imgen-model.json
<store>/.partial/<owner>__<name>__<revision>/   download in progress
```

A model counts as installed only when the revision directory carries imgen's marker file, which
is created after all files passed their checks. An interrupted download therefore never looks
installed. `remove` and `pull` only touch directories with that marker; any other directory at the
same place is reported and left alone.

## Local-first and secrets

- Nothing is sent to an external service by default. A cloud backend runs only when a provider was
  chosen explicitly (using the Replicate CLI is that choice) or the project approves it.
- Secrets come from the environment (`REPLICATE_API_TOKEN`). The secret store is a trait, so an OS
  keychain can be added later without touching the callers.
- Error output, debug output and future state files are redacted: `Bearer` values and tokens with
  well-known prefixes (`r8_`, `hf_`, `sk-`, `ghp_`) are replaced by `[REDACTED]`.
