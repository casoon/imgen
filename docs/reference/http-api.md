---
title: Local HTTP API
description: Versioned endpoints for capabilities, jobs, status, cancel and artifacts; loopback by default, bearer token for external binding.
order: 10
---

`imgen serve` runs a small HTTP/1.1 API over the same job manager as the [library](../library/).
It is behind the Cargo feature `http-api` (off by default, so the standard binary stays small):

```bash
cargo install --git https://github.com/casoon/imgen --features http-api
imgen serve --project my-project                       # http://127.0.0.1:8750, loopback only
IMGEN_API_TOKEN=... imgen serve --project my-project --bind 0.0.0.0:8750
```

`--project DIR` (repeatable) registers the projects clients may work on; `--catalog`, the local
backend options, `--benchmarks`, `--prices` and `--hardware` are set here and apply to all of them.
Clients name a project by its manifest id and never send file paths.

## Endpoints

All bodies are JSON (`Content-Type: application/json`, at most 64 KiB) except artifact downloads.

| Method and path | Body | Answer |
| --- | --- | --- |
| `GET /v1/capabilities` | | API version, backends, project ids, models |
| `GET /v1/projects` | | registered project ids |
| `POST /v1/plan` | job description | `{plan, cost_estimate}`; nothing runs |
| `POST /v1/jobs` | job description | `202` with the job status and `Location: /v1/jobs/{id}` |
| `GET /v1/jobs`, `GET /v1/jobs/{id}` | | status, progress lines, result or error |
| `POST /v1/jobs/{id}/cancel` | | status with `cancel_requested: true` |
| `GET /v1/projects/{id}/artifacts` | | the registered artifacts (scene, path, SHA-256, approved) |
| `GET /v1/projects/{id}/artifacts/{path}` | | the file |

Job description (unknown fields are refused): `project`, `backend` (`local` or `cloud`; required
unless `dry_run`), `scene`, `force`, `dry_run`, `max_cost_usd`, `retry_unclear`.

Job status: `id`, `project`, `backend`, `dry_run`, `state` (`running`, `succeeded`, `incomplete`,
`failed`, `cancelled`), `cancel_requested`, `cost_estimate` (`{known, usd, seconds}`), `notices`,
`events`, `result` (the document `imgen apply --json` prints) and `error`.

Errors: `{"error": {"code", "message"}}`. `400 invalid_request`, `401 unauthorized`,
`403 cloud_not_allowed` or `forbidden`, `404 not_found`, `405`, `409 busy` or `stale_plan`, `413`,
`415`, `422 project_invalid` or `catalog_invalid`, `502 backend_error`, `500 internal_error`.

## Safety

- **Loopback by default.** An address that is not loopback is only accepted with
  `IMGEN_API_TOKEN` of at least 16 characters; otherwise `imgen serve` refuses to start.
- **Auth.** With a token every request needs `Authorization: Bearer <token>`. The token is read
  from the environment, compared in constant time and never logged or put into a response.
  Without a token (loopback only) a request needs a loopback `Host` header and no `Origin`
  header, so a web page cannot reach the API through the browser or DNS rebinding. Use a token
  as soon as other local users or a proxy are involved; the API has no TLS.
- **Artifacts only from registered paths.** A file is served only when the project's lockfile
  lists it. `..`, absolute paths, backslashes, control characters, escaped slashes and symbolic
  links are refused (`400`, or `404` for a path that is not registered).
- **No implicit cloud.** `backend: "cloud"` is the explicit approval; a manifest's `allow_cloud`
  does not start a job over the API. Cloud jobs carry the notice `cloud_egress`.
- **Limits.** Header read timeout 10 s, 64 connections, one request per connection, artifacts up
  to 64 MiB.

Why `hyper`: it is already compiled into the binary through `reqwest`, so the feature adds code
for the server side only, and request parsing, header and size limits come from a maintained
implementation instead of hand-written HTTP.
