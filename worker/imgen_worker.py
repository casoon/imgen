#!/usr/bin/env python3
"""imgen local worker (protocol 1, see docs/reference/worker-protocol.md).

Reads one JSON request per line from stdin, answers one JSON line per request on stdout.
All logs go to stderr. stdout is reserved for the protocol: file descriptor 1 is redirected to
stderr after the protocol channel has been duplicated, so engine prints cannot corrupt it.

Engines:
  mflux  the real engine; used only when the `mflux` package is installed.
  diffusers  Hugging Face diffusers on a CUDA device (Windows/Linux with NVIDIA); used only when
             torch with CUDA and diffusers are installed.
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


def peak_vram_bytes(engine):
    """GPU peak of the engine, as a one-key dict that is merged into a result (empty when the
    engine has no CUDA device, so the field stays absent)."""
    fn = getattr(engine, "peak_vram_bytes", None)
    value = fn() if fn else None
    return {} if value is None else {"peak_vram_bytes": value}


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
        if prompt == "__oom__":
            raise EngineError("out_of_memory", "simulated GPU out of memory")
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
        self._spec = None
        self._impls = {}

    def load(self, model, revision, path, params):
        if not self.available:
            raise EngineError("engine_missing", "the mflux package is not installed")
        params = params or {}
        cls_ref = params.get("class")  # "mflux.models.<family>:<ClassName>"
        edit_ref = params.get("edit_class")  # optional class for jobs with reference images
        cfg_name = params.get("model_config")  # name of a ModelConfig classmethod
        if not isinstance(cls_ref, str) or not isinstance(cfg_name, str):
            raise EngineError("bad_params", "params need `class` and `model_config`")
        if edit_ref is not None and not isinstance(edit_ref, str):
            raise EngineError("bad_params", "`edit_class` must be mflux.<module>:<Class>")
        for ref in (cls_ref, edit_ref):
            if ref is None:
                continue
            module_name, _, cls_name = ref.partition(":")
            if not module_name.startswith("mflux.") or not ID_RE.match(cls_name):
                raise EngineError("bad_params", "`class` must be mflux.<module>:<Class>")
        if not ID_RE.match(cfg_name):
            raise EngineError("bad_params", "`model_config` must be a plain name")
        kwargs = dict(params.get("kwargs") or {})
        path_kwarg = params.get("path_kwarg")
        if path_kwarg and path:
            kwargs[path_kwarg] = path
        t = time.monotonic()
        model_config_cls = importlib.import_module("mflux.models.common.config").ModelConfig
        self._spec = (cls_ref, edit_ref, getattr(model_config_cls, cfg_name), kwargs)
        self._impls = {}
        self._get_impl(edit=False)
        self.model = model
        self.load_count += 1
        return time.monotonic() - t

    def _get_impl(self, edit):
        """The text-to-image class, or with references the `edit_class` (MFLUX splits some
        families, e.g. FLUX.2 klein, into one class per mode). Only one is kept in memory."""
        cls_ref, edit_ref, config, kwargs = self._spec
        ref = edit_ref if edit and edit_ref else cls_ref
        if ref not in self._impls:
            self._impls.clear()
            module_name, _, cls_name = ref.partition(":")
            cls = getattr(importlib.import_module(module_name), cls_name)
            self._impls[ref] = cls(model_config=config(), **kwargs)
        return self._impls[ref]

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
        image = self._get_impl(edit=bool(req["references"])).generate_image(**kwargs)
        image.save(tmp_path(out))
        os.replace(tmp_path(out), out)

    def close(self):
        self._impls = {}
        self._spec = None
        self.model = None


# kwargs the catalog must not set: they would reach the network, run repository code or bypass
# the checks of this engine.
FORBIDDEN_KWARGS = frozenset({
    "trust_remote_code", "local_files_only", "custom_pipeline", "custom_revision", "token",
    "use_auth_token", "proxies", "mirror", "force_download", "resume_download", "revision",
    "cache_dir", "torch_dtype", "dtype", "quantization_config", "device_map",
})
PARAM_KEYS = frozenset({"pipeline", "torch_dtype", "offload", "quantization", "kwargs", "path_kwarg",
                        "image_kwarg"})
DTYPES = ("bfloat16", "float16")
OFFLOADS = (None, "model", "sequential")
QUANT_COMPONENTS_DEFAULT = ["transformer", "text_encoder"]


def package_license(name):
    try:
        meta = importlib.metadata.metadata(name)
    except importlib.metadata.PackageNotFoundError:
        return None
    return meta.get("License-Expression") or meta.get("License")


def package_version(name):
    try:
        return importlib.metadata.version(name)
    except importlib.metadata.PackageNotFoundError:
        return None


def is_out_of_memory(exc):
    """torch.cuda.OutOfMemoryError (found by name, so this needs no torch import) or MemoryError."""
    return isinstance(exc, MemoryError) or any(
        c.__name__ == "OutOfMemoryError" and c.__module__.split(".")[0] == "torch"
        for c in type(exc).__mro__
    )


def parse_diffusers_params(params):
    """Validate the catalog's engine params; returns a normalised dict. Raises EngineError
    `bad_params` (malformed) or `pipeline_not_allowed` (a class outside the `diffusers` module)."""
    if not isinstance(params, dict):
        raise EngineError("bad_params", "params must be an object")
    unknown = sorted(set(params) - PARAM_KEYS)
    if unknown:
        raise EngineError("bad_params", f"unknown params: {', '.join(map(str, unknown))}")
    ref = params.get("pipeline")
    if not isinstance(ref, str):
        raise EngineError("bad_params", "params need `pipeline` as diffusers:<PipelineClass>")
    module_name, sep, cls_name = ref.partition(":")
    if not sep or not ID_RE.match(cls_name) or not module_name:
        raise EngineError("bad_params", "`pipeline` must be diffusers:<PipelineClass>")
    if module_name != "diffusers":
        raise EngineError("pipeline_not_allowed", "only classes of the diffusers module are allowed")
    dtype = params.get("torch_dtype")
    if dtype not in DTYPES:
        raise EngineError("bad_params", "`torch_dtype` must be bfloat16 or float16")
    offload = params.get("offload")
    if offload not in OFFLOADS:
        raise EngineError("bad_params", "`offload` must be null, \"model\" or \"sequential\"")
    quant = params.get("quantization")
    if quant is not None:
        if (
            not isinstance(quant, dict)
            or quant.get("backend") != "bitsandbytes"
            or quant.get("bits") not in (4, 8)
            or isinstance(quant.get("bits"), bool)
            or set(quant) - {"backend", "bits", "components"}
        ):
            raise EngineError("bad_params", "`quantization` must be {backend: bitsandbytes, bits: 4|8}")
        comps = quant.get("components", QUANT_COMPONENTS_DEFAULT)
        if not isinstance(comps, list) or not comps or not all(
            isinstance(c, str) and ID_RE.match(c) for c in comps
        ):
            raise EngineError("bad_params", "`quantization.components` must be a list of component names")
    kwargs = params.get("kwargs") or {}
    if not isinstance(kwargs, dict) or not all(isinstance(k, str) and ID_RE.match(k) for k in kwargs):
        raise EngineError("bad_params", "`kwargs` must be an object with plain names")
    bad = sorted(set(kwargs) & FORBIDDEN_KWARGS)
    if bad:
        raise EngineError("bad_params", f"`kwargs` may not set: {', '.join(bad)}")
    path_kwarg = params.get("path_kwarg") or "pretrained_model_name_or_path"
    image_kwarg = params.get("image_kwarg") or "image"
    for key, val in (("path_kwarg", path_kwarg), ("image_kwarg", image_kwarg)):
        if not isinstance(val, str) or not ID_RE.match(val):
            raise EngineError("bad_params", f"`{key}` must be a plain name")
    if path_kwarg in kwargs or path_kwarg in FORBIDDEN_KWARGS:
        raise EngineError("bad_params", "`path_kwarg` collides with another argument")
    return {
        "class": cls_name,
        "torch_dtype": dtype,
        "offload": offload,
        "quantization": quant,
        "kwargs": dict(kwargs),
        "path_kwarg": path_kwarg,
        "image_kwarg": image_kwarg,
    }


class DiffusersEngine:
    """Hugging Face diffusers on a CUDA device. Which pipeline class, dtype, offload mode and
    quantization to use comes from the catalog (`params`); only classes of the `diffusers`
    module that derive from `DiffusionPipeline` can be loaded, nothing is imported from the
    catalog, `trust_remote_code` is never set and weights are read from the local model
    directory only (`local_files_only=True`).

    `torch_module` and `diffusers_module` exist for tests: they replace the real packages."""

    name = "diffusers"

    def __init__(self, torch_module=None, diffusers_module=None):
        self._torch = torch_module
        self._diffusers = diffusers_module
        self._import = importlib.import_module  # tests replace it
        self.model = None
        self.load_count = 0
        self._pipe = None
        self._params = None
        self.version = None
        self.license = None
        self.available = False
        injected = torch_module is not None and diffusers_module is not None
        if not injected:
            if importlib.util.find_spec("torch") is None or importlib.util.find_spec("diffusers") is None:
                self.version = self._version_text(None)
                return
            try:
                self._torch = importlib.import_module("torch")
            except Exception as e:  # a broken install must not stop the handshake
                log(f"torch cannot be imported: {type(e).__name__}: {e}")
                return
        self.available = bool(self._torch.cuda.is_available())
        self.version = self._version_text(self._torch)
        self.license = package_license("diffusers")

    def _version_text(self, torch):
        parts = []
        dv = package_version("diffusers") or getattr(self._diffusers, "__version__", None)
        if dv:
            parts.append(f"diffusers {dv}")
        tv = getattr(torch, "__version__", None) or package_version("torch")
        if tv:
            cuda = getattr(getattr(torch, "version", None), "cuda", None)
            parts.append(f"torch {tv}" + (f" (CUDA {cuda})" if cuda else " (no CUDA build)"))
        return "; ".join(parts) or None

    def _require_cuda(self):
        if self._torch is None or self._diffusers is None:
            try:
                self._torch = self._torch or importlib.import_module("torch")
                self._diffusers = self._diffusers or importlib.import_module("diffusers")
            except ImportError:
                raise EngineError("engine_missing", "torch and diffusers are not installed")
        if not self._torch.cuda.is_available():
            raise EngineError("cuda_missing", "no CUDA device is available to torch")

    def peak_vram_bytes(self):
        t = self._torch
        if t is None or not t.cuda.is_available():
            return None
        return int(t.cuda.max_memory_allocated())

    def _empty_cache(self):
        try:
            import gc

            gc.collect()
            self._torch.cuda.empty_cache()
        except Exception:
            pass

    def _free_cuda(self):
        self._pipe = None
        self._empty_cache()

    def load(self, model, revision, path, params):
        spec = parse_diffusers_params(params)
        self._require_cuda()
        if not isinstance(path, str) or not os.path.isdir(path):
            raise EngineError("model_files_missing", "the installed model directory does not exist")
        cls = getattr(self._diffusers, spec["class"], None)
        base = getattr(self._diffusers, "DiffusionPipeline", None)
        if cls is None:
            raise EngineError("pipeline_missing", f"diffusers has no class {spec['class']}")
        if not isinstance(cls, type) or base is None or not issubclass(cls, base):
            raise EngineError("pipeline_not_allowed", f"{spec['class']} is not a diffusers pipeline")
        torch = self._torch
        kwargs = dict(spec["kwargs"])
        kwargs[spec["path_kwarg"]] = path
        kwargs["torch_dtype"] = getattr(torch, spec["torch_dtype"])
        kwargs["local_files_only"] = True
        quant = spec["quantization"]
        if quant:
            try:
                from_quant = self._import("diffusers.quantizers").PipelineQuantizationConfig
                self._import("bitsandbytes")
            except ImportError:
                raise EngineError("engine_missing", "quantization needs bitsandbytes and a diffusers with PipelineQuantizationConfig")
            if quant["bits"] == 4:
                backend, qkw = "bitsandbytes_4bit", {
                    "load_in_4bit": True,
                    "bnb_4bit_quant_type": "nf4",
                    "bnb_4bit_compute_dtype": kwargs["torch_dtype"],
                }
            else:
                backend, qkw = "bitsandbytes_8bit", {"load_in_8bit": True}
            kwargs["quantization_config"] = from_quant(
                quant_backend=backend,
                quant_kwargs=qkw,
                components_to_quantize=quant.get("components", QUANT_COMPONENTS_DEFAULT),
            )
        t = time.monotonic()
        try:
            pipe = cls.from_pretrained(**kwargs)
            if spec["offload"] == "model":
                pipe.enable_model_cpu_offload()
            elif spec["offload"] == "sequential":
                pipe.enable_sequential_cpu_offload()
            else:
                pipe.to("cuda")
        except EngineError:
            raise
        except Exception as e:
            self._free_cuda()
            if is_out_of_memory(e):
                raise EngineError("out_of_memory", "not enough memory to load the model")
            if isinstance(e, OSError):
                log(f"load failed: {type(e).__name__}: {e}")
                raise EngineError("model_files_missing", f"the model files cannot be loaded ({type(e).__name__})")
            raise
        self._pipe = pipe
        self._params = spec
        self.model = model
        self.load_count += 1
        return time.monotonic() - t

    def generate(self, req):
        if self._pipe is None:
            raise EngineError("no_model", "load_model has not been called")
        torch = self._torch
        spec = self._params
        out = req["output"]
        seed = req["seed"] if req.get("seed") is not None else random.randrange(2**31)
        kwargs = dict(
            prompt=req["prompt"],
            width=req["width"],
            height=req["height"],
            generator=torch.Generator("cpu").manual_seed(seed),
        )
        if req.get("steps") is not None:
            kwargs["num_inference_steps"] = req["steps"]
        refs = []
        try:
            if req["references"]:
                from PIL import Image  # a dependency of diffusers

                for r in req["references"]:
                    with Image.open(r) as im:
                        refs.append(im.convert("RGB"))
                kwargs[spec["image_kwarg"]] = refs
            image = self._pipe(**kwargs).images[0]
            image.save(tmp_path(out))
            os.replace(tmp_path(out), out)
        except Exception as e:
            if is_out_of_memory(e):
                self._empty_cache()
                raise EngineError("out_of_memory", "not enough GPU memory for this job; try a smaller size")
            raise

    def close(self):
        self._free_cuda()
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
                **peak_vram_bytes(self.engine),
            }
        if op == "load_model":
            if self.engine.model is not None:
                raise EngineError("model_already_loaded", "this worker already holds a model")
            secs = self.engine.load(
                req["model"], req["revision"], req.get("path"), req.get("params")
            )
            return {"load_seconds": secs, "peak_rss_bytes": peak_rss_bytes(),
                    **peak_vram_bytes(self.engine)}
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
                **peak_vram_bytes(self.engine),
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
    ap.add_argument("--engine", choices=["mflux", "diffusers", "fake"], default="mflux")
    ap.add_argument("--fake-protocol", type=int, help="test hook, fake engine only")
    args = ap.parse_args()
    if args.fake_protocol is not None and args.engine != "fake":
        ap.error("--fake-protocol is only for the fake engine")

    proto = os.fdopen(os.dup(1), "w", buffering=1, encoding="utf-8")
    os.dup2(2, 1)
    sys.stdout = sys.stderr

    engine = {"fake": FakeEngine, "diffusers": DiffusersEngine}.get(args.engine, MfluxEngine)()
    log(f"started: engine={engine.name} available={engine.available} version={engine.version}")
    return Worker(engine, proto, args.fake_protocol).serve(sys.stdin)


if __name__ == "__main__":
    sys.exit(main())
