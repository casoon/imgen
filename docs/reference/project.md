---
title: Project manifest
description: The imgen.yaml project format, visual resources, scene and profile resolution, reference order, license checks and file safety.
order: 5
---

A project describes visual resources (figures, places, objects, styles) and scenes in one versioned
YAML file. `imgen validate` checks it before anything is generated, `imgen plan` and
`imgen apply` build it (see [CLI reference](../cli/) and [Build engine](../build/)). Batch mode
with `--prompt-file` is unchanged. The JSON schema is
[`schema/project.schema.json`](https://github.com/casoon/imgen/blob/master/schema/project.schema.json);
imgen additionally checks ids, references and cycles, which a schema cannot.

## Manifest

```yaml
schema_version: 1

project:
  id: niflheim
  default_profile: draft
  allow_unclear_rights: false   # let unclear commercial rights pass commercial scenes

defaults:                       # project default: lowest priority
  steps: 20
  seed: { rule: per_scene }

backend:
  allow_cloud: false            # project approval for backends that use an external service
  max_cost_usd: 5.00            # optional spending limit of one plan (backends that charge)

routing:                        # only used by scenes whose model is `auto`
  locality: any                 # any | local_only
  prefer: [fastest, cheapest]   # fastest | cheapest | lightest, in priority order

profiles:
  - id: draft
    model: fixture/with-references
    width: 1024
    height: 576
    variants: 2                 # candidates per scene

assets:
  - id: elin
    kind: figure                # figure | object | place | style
    description: Elin, a young cartographer with a red scarf
    references:
      - path: refs/elin-front.png   # relative to the project directory
        priority: 10                # lower comes first within a role
    uses: [amulet]              # other assets this one builds on
    variants:                   # visual states; the base asset stays as it is
      - id: winter
        description: wears a heavy fur coat    # text that reaches the prompt
        references: [{ path: refs/elin-winter.png }]
    provenance: { source: "https://example.org/elin", author: A. Writer, revision: r3 }
    rights: { license: CC-BY-4.0, commercial_use: allowed }

scenes:
  - id: forest-edge
    prompt: Elin stands at the edge of a pine forest at dusk
    assets: [elin, hall]
    variants: { elin: winter }  # chosen variant per asset
    composition: low angle
    aspect_ratio: "16:9"
    profile: draft
    overrides: { steps: 30 }

outputs:
  - { id: web, dir: output/web, format: webp, quality: 85 }
```

A complete example lives in `fixtures/project/valid/`.

- **Schema version.** `schema_version` is checked first. A missing or different value is rejected
  with the supported version, before any other field is read.
- **Errors carry a location.** Every error names the file, line, column and the path in the
  document, for example `imgen.yaml:8:9: assets[1].id: duplicate asset id "elin" (first defined at line 5)`.
  Unknown fields, duplicate ids (assets, scenes, profiles, outputs; variants per asset), unknown
  asset, profile or variant references and `uses` cycles (`a -> b -> c -> a`) are all reported
  in one pass.
- **Ids** use letters, digits, `.`, `_`, `-`, start with a letter or digit and have at most 64
  characters.
- **Paths** are relative to the project directory (see [File safety](#file-safety)).
- **Visual resources.** An asset can be used by any number of scenes. Variants add references
  and text for a scene without changing the base asset, see [State variants](#state-variants).
- **Limits.** A manifest larger than 1 MiB is rejected; YAML parsing runs with the parser's
  built-in resource budget.

## State variants

A variant is an explicit visual state of an asset: clothing, an injury, an age, a season. A
scene picks one per asset (`variants: { elin: winter }`); other scenes keep using the base asset
or choose another state.

- **What a state changes in that scene.** Its `references` follow the base references of the
  asset in the [reference order](#reference-order), and its `description` is appended to the
  prompt as `elin (winter): wears a heavy fur coat`. A state with only a description adds no
  reference.
- **Fingerprints differ.** The chosen state (asset, variant id, description) is part of the
  scene's fingerprint, so a scene with another state, or none, is a different build. A change
  of state shows up in the plan as `state changed (elin -> elin winter)` and rebuilds that scene
  only.
- **Base resources stay.** A state never edits the asset; other scenes, and the reference files
  of the base asset, are not affected. A scene that chooses no state keeps the fingerprint it
  had before states existed.

## Scenes and profiles

Each setting is taken from the first layer that has it: **scene** (`overrides`, `aspect_ratio`),
then **profile** (`profile`, or `project.default_profile`), then **`defaults`**. Settings are
`model`, `aspect_ratio`, `width`, `height`, `steps`, `seed`, `variants` and `commercial`.

`model: auto` asks for [routing](../build/#routing): the plan picks the model from the catalog
by capability (references, size, license, memory, backend, `routing.locality`), ordered by
`routing.prefer` and measured values, and shows why. Without a qualifying model the scene is
blocked. A scene with required references never gets a text-to-image-only model.

Seed rules: `fixed` with a `value`, or `per_scene`, which derives a stable seed from the scene id
(`value` acts as a salt). Without any rule, `per_scene` with salt 0 applies.

The resolved configuration lists the layer of every setting and is deterministic; with a catalog
`imgen validate --json` prints it.

A size is never changed. The scene is rejected, with a hint, when

- width and height do not match a declared `aspect_ratio`,
- the model's size limits (`min_side`, `max_side`, `max_pixels`) are exceeded,
- the model lists aspect ratios and the scene's ratio is not among them (`custom` allows any).

## Reference order

The reference images of a scene are ordered by role (`figure`, `object`, `place`, `style`), then
priority (lower first, default 100), then the order of the scene's `assets` list, then the order
in the manifest (base references before the chosen variant's). A reference's `role` defaults to
the asset's kind. The list is checked against the model's `max_references`; when it is too long
the scene is rejected and the message names the references that would not fit. Nothing is
dropped silently. PNG, JPEG and WebP are accepted; the file's first bytes must match its
extension.

## Licenses and provenance

Models carry `license.commercial_use` (`allowed`, `restricted`, `forbidden`; absent means
unknown) and `license.restrictions` in the catalog; assets carry the same under `rights`.

- Unknown or uncleared rights are listed by `imgen validate` for every scene.
- A scene with `commercial: true` is **blocked** when its model or one of its assets is unknown
  or restricted. `allow_unclear_rights: true` lets those pass; `forbidden` always blocks.
- The provenance record of a scene (model id, revision, license, source; asset source, author,
  revision, license, relative reference paths) contains no private absolute paths: local paths in
  free-text fields are replaced by `[local path removed]`. `imgen export` carries the record into
the storyboard, see [Export](../build/#export).

## File safety

- Paths must be relative: no leading `/`, no `..`, `.` or empty segments, no backslash, colon or
  control character.
- Files are resolved without following symbolic links (any component), must be regular files and
  must stay below the size limit (64 MiB per reference image).
- Worker processes are started with a program and separate arguments, never through a shell;
  shell interpreters are refused as programs. Shell metacharacters in prompts, ids or file names
  are plain data.
- Cleanup deletes only artifacts registered for the project, only regular files, never through a
  symbolic link.

## Commands

```text
imgen init [DIR] [--model ID]
imgen validate [PROJECT] [--catalog FILE] [--json]
```

`init` writes an example manifest with two scenes, a model catalog entry for the default model and
a `.imgen/` line in `.gitignore` (commit `imgen.lock`, not `.imgen/`). It never overwrites.

`PROJECT` is a directory containing `imgen.yaml` or the manifest file (default: current
directory). Without `--catalog` the structure, ids, references and files are checked. With
`--catalog` scenes are also resolved against the model catalog, references are composed and
licenses are checked. `--json` prints the resolved configuration on stdout; messages go to
stderr. Exit code `1` on any problem. `plan`, `apply`, `generate` and `status` are described in
the [CLI reference](../cli/#subcommands).
