#!/usr/bin/env python3
"""imgen local worker (protocol 1, see docs/reference/worker-protocol.md).

Reads one JSON request per line from stdin, answers one JSON line per request on stdout.
All logs go to stderr. stdout is reserved for the protocol: file descriptor 1 is redirected to
stderr after the protocol channel has been duplicated, so engine prints cannot corrupt it.

Engines:
  mflux  the real engine; used only when the `mflux` package is installed.
  fake   test double for the host's tests; writes a minimal PNG, loads no weights.
"""
import argparse
import importlib
import importlib.metadata
import importlib.util
import json
import os
import random
import re
import sys
import time
import zlib

PROTOCOL = 1
WORKER_VERSION = "0.1.0"
ID_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")


def log(msg):
    print(f"[imgen-worker] {msg}", file=sys.stderr, flush=True)


def peak_rss_bytes():
    try:
        import resource
    except ImportError:  # not on Windows
        return None
    rss = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    return rss if sys.platform == "darwin" else rss * 1024  # macOS: bytes, Linux: KiB


class EngineError(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code
        self.message = message


def check_output_path(rel):
    parts = rel.split("/")
    ok = (
        rel
        and not os.path.isabs(rel)
        and "\\" not in rel
        and rel.endswith(".png")
        and all(p not in ("", ".", "..") for p in parts)
    )
    if not ok:
        raise EngineError("bad_output_path", "output must be a relative .png path without '..'")
    return rel


def check_references(refs):
    for r in refs:
        if not isinstance(r, str) or not os.path.isfile(r):
            raise EngineError("reference_missing", "a reference image does not exist")
    return refs


def tmp_path(out):
    return out[: -len(".png")] + ".part.png"


def write_png(path, width, height):
    """Valid flat grey PNG of the requested size (the test double does not render)."""

    def chunk(kind, data):
        body = kind + data
        return (
            len(data).to_bytes(4, "big")
            + body
            + (zlib.crc32(body) & 0xFFFFFFFF).to_bytes(4, "big")
        )

    ihdr = width.to_bytes(4, "big") + height.to_bytes(4, "big") + bytes([8, 0, 0, 0, 0])
    rows = (b"\x00" + b"\x80" * width) * height
    png = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(rows))
        + chunk(b"IEND", b"")
    )
    with open(path, "wb") as f:
        f.write(png)
        f.flush()
        os.fsync(f.fileno())


class FakeEngine:
    name = "fake"
    available = True
    version = "fake-1"
    license = None

    def __init__(self):
        self.model = None
        self.load_count = 0

    def load(self, model, revision, path, params):
        t = time.monotonic()
        self.model = model
        self.load_count += 1
        log(f"fake: loaded {model}@{revision}")
        return time.monotonic() - t

    def generate(self, req):
        prompt = req["prompt"]
        out = req["output"]
        if prompt == "__crash__":
            log("simulated crash")
            os._exit(3)
        if prompt == "__crash_partial__":
            write_png(tmp_path(out), 1, 1)
            log("simulated crash with a partial file")
            os._exit(3)
        if prompt == "__hang__":
            time.sleep(3600)
        if prompt == "__error__":
            raise EngineError("simulated_error", "simulated engine error")
        write_png(tmp_path(out), req["width"], req["height"])
        os.replace(tmp_path(out), out)

    def close(self):
        self.model = None


class MfluxEngine:
    """Calls MFLUX only when it is installed. Which class and model config to use is decided by
    the catalog (`params`), not by this script; only `mflux.*` modules may be imported."""

    name = "mflux"

    def __init__(self):
        self.available = importlib.util.find_spec("mflux") is not None
        self.version = None
        self.license = None
        if self.available:
            try:
                self.version = importlib.metadata.version("mflux")
                meta = importlib.metadata.metadata("mflux")
                self.license = meta.get("License-Expression") or meta.get("License")
            except importlib.metadata.PackageNotFoundError:
                pass
        self.model = None
        self.load_count = 0
        self._impl = None

    def load(self, model, revision, path, params):
        if not self.available:
            raise EngineError("engine_missing", "the mflux package is not installed")
        params = params or {}
        cls_ref = params.get("class")  # "mflux.models.<family>:<ClassName>"
        cfg_name = params.get("model_config")  # name of a ModelConfig classmethod
        if not isinstance(cls_ref, str) or not isinstance(cfg_name, str):
            raise EngineError("bad_params", "params need `class` and `model_config`")
        module_name, _, cls_name = cls_ref.partition(":")
        if not module_name.startswith("mflux.") or not ID_RE.match(cls_name):
            raise EngineError("bad_params", "`class` must be mflux.<module>:<Class>")
        if not ID_RE.match(cfg_name):
            raise EngineError("bad_params", "`model_config` must be a plain name")
        kwargs = dict(params.get("kwargs") or {})
        path_kwarg = params.get("path_kwarg")
        if path_kwarg and path:
            kwargs[path_kwarg] = path
        t = time.monotonic()
        cls = getattr(importlib.import_module(module_name), cls_name)
        model_config_cls = importlib.import_module("mflux.models.common.config").ModelConfig
        self._impl = cls(model_config=getattr(model_config_cls, cfg_name)(), **kwargs)
        self.model = model
        self.load_count += 1
        return time.monotonic() - t

    def generate(self, req):
        out = req["output"]
        kwargs = dict(
            seed=req["seed"] if req.get("seed") is not None else random.randrange(2**31),
            prompt=req["prompt"],
            width=req["width"],
            height=req["height"],
        )
        if req.get("steps") is not None:
            kwargs["num_inference_steps"] = req["steps"]
        if req["references"]:
            kwargs["image_paths"] = req["references"]
        image = self._impl.generate_image(**kwargs)
        image.save(tmp_path(out))
        os.replace(tmp_path(out), out)

    def close(self):
        self._impl = None
        self.model = None


class Worker:
    def __init__(self, engine, proto, fake_protocol=None):
        self.engine = engine
        self.proto = proto
        self.jobs_done = 0
        self.advertised = fake_protocol if fake_protocol is not None else PROTOCOL

    def send(self, obj):
        self.proto.write(json.dumps(obj, separators=(",", ":")) + "\n")
        self.proto.flush()

    def handle(self, req):
        op = req.get("op")
        if op == "handshake":
            return {
                "protocol": self.advertised,
                "worker_version": WORKER_VERSION,
                "pid": os.getpid(),
                "engine": self.engine.name,
                "engine_version": self.engine.version,
                "engine_license": self.engine.license,
                "engine_available": self.engine.available,
            }
        if op == "health":
            return {
                "model": self.engine.model,
                "load_count": self.engine.load_count,
                "jobs_done": self.jobs_done,
                "peak_rss_bytes": peak_rss_bytes(),
            }
        if op == "load_model":
            if self.engine.model is not None:
                raise EngineError("model_already_loaded", "this worker already holds a model")
            secs = self.engine.load(
                req["model"], req["revision"], req.get("path"), req.get("params")
            )
            return {"load_seconds": secs, "peak_rss_bytes": peak_rss_bytes()}
        if op == "generate":
            if self.engine.model is None:
                raise EngineError("no_model", "load_model has not been called")
            check_output_path(req["output"])
            check_references(req.get("references") or [])
            t = time.monotonic()
            self.engine.generate(req)
            self.jobs_done += 1
            return {
                "output": req["output"],
                "width": req["width"],
                "height": req["height"],
                "run_seconds": time.monotonic() - t,
                "peak_rss_bytes": peak_rss_bytes(),
            }
        if op == "shutdown":
            return {}
        raise EngineError("unknown_op", f"unknown op {op!r}")

    def serve(self, stdin):
        for line in stdin:
            line = line.strip()
            if not line:
                continue
            rid = None
            try:
                req = json.loads(line)
                rid = req.get("id")
                if req.get("v") != PROTOCOL:
                    raise EngineError("unsupported_protocol", f"worker speaks protocol {PROTOCOL}")
                result = self.handle(req)
                self.send({"v": PROTOCOL, "id": rid, "ok": True, "result": result})
                if req.get("op") == "shutdown":
                    self.engine.close()
                    return 0
            except EngineError as e:
                self.send({"v": PROTOCOL, "id": rid, "ok": False,
                           "error": {"code": e.code, "message": e.message}})
            except Exception as e:  # keep the worker alive; the host sees a typed error
                log(f"internal error: {type(e).__name__}: {e}")
                self.send({"v": PROTOCOL, "id": rid, "ok": False,
                           "error": {"code": "internal", "message": type(e).__name__}})
        return 0  # stdin closed: the host is gone


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--engine", choices=["mflux", "fake"], default="mflux")
    ap.add_argument("--fake-protocol", type=int, help="test hook, fake engine only")
    args = ap.parse_args()
    if args.fake_protocol is not None and args.engine != "fake":
        ap.error("--fake-protocol is only for the fake engine")

    proto = os.fdopen(os.dup(1), "w", buffering=1, encoding="utf-8")
    os.dup2(2, 1)
    sys.stdout = sys.stderr

    engine = FakeEngine() if args.engine == "fake" else MfluxEngine()
    log(f"started: engine={engine.name} available={engine.available} version={engine.version}")
    return Worker(engine, proto, args.fake_protocol).serve(sys.stdin)


if __name__ == "__main__":
    sys.exit(main())
