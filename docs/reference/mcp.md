---
title: MCP server
description: Tools for model query, plan, generate, job status and cancel over MCP stdio; no implicit cloud use, machine-readable errors and costs.
order: 11
---

`imgen mcp` serves five tools to an MCP client (JSON-RPC 2.0, one message per line on stdin and
stdout). It is behind the Cargo feature `mcp` (off by default; no extra dependency):

```bash
cargo install --git https://github.com/casoon/imgen --features mcp
imgen mcp --project my-project            # speaks MCP on stdin/stdout
```

Client configuration (the client starts the process):

```json
{ "mcpServers": { "imgen": { "command": "imgen", "args": ["mcp", "--project", "/path/to/my-project"] } } }
```

`--project DIR` is repeatable and registers the projects the tools may use; `--catalog`, the
local backend options (`--worker`, `--engine`, `--models-dir`, `--memory-profile`, ...),
`--benchmarks`, `--prices` and `--hardware` apply to all of them. Tools never take file paths.

## Protocol

Implemented by hand on `serde_json`: `initialize` (2025-11-25 and 2025-06-18),
`server/discover` and the per-request `_meta` version of 2026-07-28, `ping`, `tools/list` and
`tools/call`. Notifications are ignored; batches are refused. No MCP crate: the surface is five
tools, and the available SDK crates bring a macro and schema stack that is larger than the
server. Logs go to stderr; stdout carries only protocol messages.

## Tools

| Tool | Input | Result (`structuredContent`) |
| --- | --- | --- |
| `imgen_models` | none | `catalog_revision`, `models` (capabilities, limits, license, backend), `projects` |
| `imgen_plan` | `project`, `backend`, `scene`, `force`, `max_cost_usd` | `plan`, `cost_estimate`; nothing runs |
| `imgen_generate` | `project`, `backend`, `scene`, `force`, `dry_run`, `max_cost_usd`, `retry_unclear` | the job status; returns at once |
| `imgen_job_status` | `job_id` | the job status |
| `imgen_cancel` | `job_id` | the job status with `cancel_requested: true` |

Every input is an object with `additionalProperties: false`; the schemas are in `tools/list`
(`inputSchema`, `outputSchema`). The job status has the shape of the
[HTTP API](../http-api/): `state`, `cost_estimate`, `notices`, `events`, `result`, `error`.

## No implicit cloud use

`imgen_generate` needs `backend` (`"local"` or `"cloud"`); without it only `dry_run` is
accepted. A manifest's `allow_cloud` does not stand in for it. `"cloud"` sends prompts and
reference images to the provider, which charges per job: the tool description tells the model to
use it only on the user's request, and the job status carries the notice `cloud_egress`.

## Errors and costs

- A failed tool call is a result with `isError: true` and
  `structuredContent: {"error": {"code", "message"}}`, so the model can read it and correct the
  call. Codes: `invalid_request`, `not_found`, `project_invalid`, `catalog_invalid`,
  `cloud_not_allowed`, `backend_error`, `stale_plan`, `busy`, `internal_error`.
- Protocol problems (invalid JSON, unknown method or tool, unsupported protocol version) are
  JSON-RPC errors.
- Costs: `cost_estimate: {"known": bool, "usd": number|null, "seconds": number|null}`. An unknown
  cost is `known: false` and `usd: null`, never a guess, and adds the notice `cost_unknown`. Set
  `max_cost_usd` to have scenes with unknown or too high cost blocked before anything is sent.
