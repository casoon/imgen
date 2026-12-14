"""Tests of the diffusers engine without a GPU and without diffusers or torch: both packages are
replaced by small fakes. Run: python3 -m unittest discover -s worker -p "test_*.py"
"""
import io
import json
import os
import sys
import tempfile
import types
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import imgen_worker as w  # noqa: E402

GOOD = {
    "pipeline": "diffusers:FakePipeline",
    "torch_dtype": "bfloat16",
    "offload": None,
    "quantization": None,
    "kwargs": {},
    "path_kwarg": "pretrained_model_name_or_path",
}


class OutOfMemoryError(RuntimeError):
    pass


OutOfMemoryError.__module__ = "torch.cuda"  # looks like torch.cuda.OutOfMemoryError


class FakeImage:
    def save(self, path):
        w.write_png(path, 2, 2)


class DiffusionPipeline:
    pass


class FakePipeline(DiffusionPipeline):
    instances = []
    load_error = None
    call_error = None

    @classmethod
    def from_pretrained(cls, **kw):
        if cls.load_error:
            raise cls.load_error
        p = cls()
        p.load_kwargs = kw
        p.calls = []
        p.offload = None
        cls.instances.append(p)
        return p

    def enable_model_cpu_offload(self):
        self.offload = "model"

    def enable_sequential_cpu_offload(self):
        self.offload = "sequential"

    def to(self, device):
        self.offload = f"to:{device}"

    def __call__(self, **kw):
        self.calls.append(kw)
        if FakePipeline.call_error:
            raise FakePipeline.call_error
        return types.SimpleNamespace(images=[FakeImage()])


class FakeTorch:
    bfloat16 = "bf16"
    float16 = "fp16"
    version = types.SimpleNamespace(cuda="12.8")
    __version__ = "2.9.0"

    def __init__(self, cuda=True):
        self.cuda = types.SimpleNamespace(
            is_available=lambda: cuda,
            max_memory_allocated=lambda: 4242,
            empty_cache=lambda: None,
        )

    class Generator:
        def __init__(self, device):
            self.device = device
            self.seed = None

        def manual_seed(self, s):
            self.seed = s
            return self


def fake_diffusers():
    m = types.ModuleType("diffusers")
    m.DiffusionPipeline = DiffusionPipeline
    m.FakePipeline = FakePipeline
    m.load_image = lambda *a: None  # a function, not a pipeline
    m.NotAPipeline = type("NotAPipeline", (), {})
    m.__version__ = "0.43.0"
    return m


def engine(cuda=True):
    FakePipeline.instances = []
    FakePipeline.load_error = None
    FakePipeline.call_error = None
    return w.DiffusersEngine(torch_module=FakeTorch(cuda), diffusers_module=fake_diffusers())


class Params(unittest.TestCase):
    def code(self, params):
        with self.assertRaises(w.EngineError) as c:
            w.parse_diffusers_params(params)
        return c.exception.code

    def test_contract_example_is_accepted(self):
        p = w.parse_diffusers_params(GOOD)
        self.assertEqual((p["class"], p["offload"], p["image_kwarg"]), ("FakePipeline", None, "image"))
        q = dict(GOOD, offload="model", quantization={"backend": "bitsandbytes", "bits": 4})
        self.assertEqual(w.parse_diffusers_params(q)["quantization"]["bits"], 4)

    def test_only_diffusers_module(self):
        for ref in ["os:system", "torch:Tensor", "diffusers.pipelines.x:Y", "transformers:Z"]:
            self.assertEqual(self.code(dict(GOOD, pipeline=ref)), "pipeline_not_allowed", ref)
        for ref in ["FakePipeline", "diffusers:", "diffusers:a.b", "diffusers:Fake;x", None, 3]:
            self.assertEqual(self.code(dict(GOOD, pipeline=ref)), "bad_params", ref)

    def test_malformed_params(self):
        for bad in [
            dict(GOOD, torch_dtype="float32"),
            dict(GOOD, torch_dtype=None),
            dict(GOOD, offload="disk"),
            dict(GOOD, quantization={"backend": "bitsandbytes", "bits": 2}),
            dict(GOOD, quantization={"backend": "gguf", "bits": 4}),
            dict(GOOD, quantization={"backend": "bitsandbytes", "bits": True}),
            dict(GOOD, kwargs={"trust_remote_code": True}),
            dict(GOOD, kwargs={"local_files_only": False}),
            dict(GOOD, kwargs={"custom_pipeline": "x"}),
            dict(GOOD, kwargs={"a-b": 1}),
            dict(GOOD, path_kwarg="x; y"),
            dict(GOOD, extra=1),
            "text",
            None,
        ]:
            self.assertEqual(self.code(bad), "bad_params", bad)


class Handshake(unittest.TestCase):
    def test_available_with_cuda_and_reports_versions(self):
        e = engine()
        self.assertTrue(e.available)
        self.assertIn("diffusers", e.version)
        self.assertIn("torch 2.9.0 (CUDA 12.8)", e.version)

    def test_not_available_without_cuda(self):
        self.assertFalse(engine(cuda=False).available)

    def test_not_available_when_packages_are_missing(self):
        real = w.importlib.util.find_spec
        w.importlib.util.find_spec = lambda name: None
        try:
            e = w.DiffusersEngine()
        finally:
            w.importlib.util.find_spec = real
        self.assertFalse(e.available)
        with self.assertRaises(w.EngineError) as c:
            e.load("m", "r", "/x", GOOD)
        self.assertEqual(c.exception.code, "engine_missing")


class Loading(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)

    def load(self, e, params=GOOD, path=None):
        return e.load("m", "r", self.dir.name if path is None else path, params)

    def code(self, e, **kw):
        with self.assertRaises(w.EngineError) as c:
            self.load(e, **kw)
        return c.exception.code

    def test_loads_from_the_local_path_only(self):
        e = engine()
        self.load(e)
        kw = FakePipeline.instances[0].load_kwargs
        self.assertEqual(kw["pretrained_model_name_or_path"], self.dir.name)
        self.assertIs(kw["local_files_only"], True)
        self.assertEqual(kw["torch_dtype"], "bf16")
        self.assertNotIn("trust_remote_code", kw)
        self.assertEqual(FakePipeline.instances[0].offload, "to:cuda")
        self.assertEqual((e.model, e.load_count), ("m", 1))

    def test_offload_modes(self):
        for mode, want in [("model", "model"), ("sequential", "sequential"), (None, "to:cuda")]:
            e = engine()
            self.load(e, dict(GOOD, offload=mode))
            self.assertEqual(FakePipeline.instances[0].offload, want)

    def test_custom_path_kwarg_and_extra_kwargs(self):
        e = engine()
        self.load(e, dict(GOOD, path_kwarg="model_path", kwargs={"variant": "fp16"}))
        kw = FakePipeline.instances[0].load_kwargs
        self.assertEqual((kw["model_path"], kw["variant"]), (self.dir.name, "fp16"))

    def test_quantization_builds_a_pipeline_config(self):
        made = {}

        class Cfg:
            def __init__(self, **kw):
                made.update(kw)

        e = engine()
        e._import = lambda n: types.SimpleNamespace(PipelineQuantizationConfig=Cfg)
        self.load(e, dict(GOOD, quantization={"backend": "bitsandbytes", "bits": 4}))
        self.assertEqual(made["quant_backend"], "bitsandbytes_4bit")
        self.assertEqual(made["quant_kwargs"]["bnb_4bit_quant_type"], "nf4")
        self.assertEqual(made["quant_kwargs"]["bnb_4bit_compute_dtype"], "bf16")
        self.assertEqual(made["components_to_quantize"], ["transformer", "text_encoder"])
        self.assertIsInstance(FakePipeline.instances[0].load_kwargs["quantization_config"], Cfg)
        made.clear()
        self.load(engine(), GOOD)  # no quantization: no config
        self.assertNotIn("quantization_config", FakePipeline.instances[0].load_kwargs)
        e = engine()
        e._import = lambda n: types.SimpleNamespace(PipelineQuantizationConfig=Cfg)
        self.load(e, dict(GOOD, quantization={"backend": "bitsandbytes", "bits": 8, "components": ["transformer"]}))
        self.assertEqual(made["quant_kwargs"], {"load_in_8bit": True})
        self.assertEqual(made["components_to_quantize"], ["transformer"])

    def test_quantization_without_bitsandbytes(self):
        e = engine()

        def no_import(name):
            raise ImportError(name)

        e._import = no_import
        self.assertEqual(
            self.code(e, params=dict(GOOD, quantization={"backend": "bitsandbytes", "bits": 4})),
            "engine_missing",
        )

    def test_errors_have_their_own_codes(self):
        self.assertEqual(self.code(engine(cuda=False)), "cuda_missing")
        self.assertEqual(self.code(engine(), path="/does/not/exist"), "model_files_missing")
        self.assertEqual(self.code(engine(), path=os.path.join(self.dir.name, "x")), "model_files_missing")
        self.assertEqual(self.code(engine(), params=dict(GOOD, pipeline="diffusers:load_image")), "pipeline_not_allowed")
        self.assertEqual(self.code(engine(), params=dict(GOOD, pipeline="diffusers:NotAPipeline")), "pipeline_not_allowed")
        self.assertEqual(self.code(engine(), params=dict(GOOD, pipeline="diffusers:Missing")), "pipeline_missing")
        self.assertEqual(self.code(engine(), params=dict(GOOD, pipeline="os:system")), "pipeline_not_allowed")
        e = engine()
        FakePipeline.load_error = FileNotFoundError("model_index.json")
        self.assertEqual(self.code(e), "model_files_missing")
        FakePipeline.load_error = OutOfMemoryError("CUDA out of memory")
        self.assertEqual(self.code(e), "out_of_memory")
        self.assertIsNone(e.model, "a failed load leaves no model")


class Generating(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.e = engine()
        self.e.load("m", "r", self.dir.name, GOOD)
        self.out = os.path.join(self.dir.name, "o.png")

    def req(self, **kw):
        r = {"prompt": "p", "width": 64, "height": 32, "seed": 5, "steps": None,
             "references": [], "output": self.out}
        r.update(kw)
        return r

    def test_maps_seed_steps_size_and_writes_atomically(self):
        self.e.generate(self.req(steps=4))
        call = FakePipeline.instances[0].calls[0]
        self.assertEqual((call["width"], call["height"], call["num_inference_steps"]), (64, 32, 4))
        self.assertEqual((call["generator"].device, call["generator"].seed), ("cpu", 5))
        self.assertTrue(os.path.isfile(self.out))
        self.assertFalse(os.path.exists(w.tmp_path(self.out)))
        self.e.generate(self.req())
        self.assertNotIn("num_inference_steps", FakePipeline.instances[0].calls[1])

    def test_references_use_the_image_kwarg(self):
        class Img:
            def __enter__(self):
                return self

            def __exit__(self, *a):
                return False

            def convert(self, mode):
                return ("rgb", mode)

        pil = types.ModuleType("PIL")
        pil.Image = types.SimpleNamespace(open=lambda p: Img())
        saved = {k: sys.modules.get(k) for k in ("PIL", "PIL.Image")}
        sys.modules["PIL"], sys.modules["PIL.Image"] = pil, pil.Image
        self.addCleanup(lambda: [sys.modules.pop(k, None) if v is None else sys.modules.__setitem__(k, v)
                                 for k, v in saved.items()])
        ref = os.path.join(self.dir.name, "r.png")
        open(ref, "wb").close()
        self.e.generate(self.req(references=[ref, ref]))
        refs = FakePipeline.instances[0].calls[0]["image"]
        self.assertEqual(len(refs), 2)
        e = engine()
        e.load("m", "r", self.dir.name, dict(GOOD, image_kwarg="image_reference"))
        e.generate(self.req(references=[ref]))
        self.assertIn("image_reference", FakePipeline.instances[0].calls[0])

    def test_oom_is_out_of_memory_and_the_engine_stays_usable(self):
        FakePipeline.call_error = OutOfMemoryError("CUDA out of memory. Tried to allocate")
        with self.assertRaises(w.EngineError) as c:
            self.e.generate(self.req())
        self.assertEqual(c.exception.code, "out_of_memory")
        self.assertNotIn("allocate", c.exception.message)
        self.assertEqual(self.e.model, "m")
        FakePipeline.call_error = None
        self.e.generate(self.req())
        self.assertTrue(os.path.isfile(self.out))

    def test_other_errors_are_not_mislabelled(self):
        FakePipeline.call_error = ValueError("shape")
        with self.assertRaises(ValueError):
            self.e.generate(self.req())

    def test_peak_vram_is_reported_additively(self):
        self.assertEqual(w.peak_vram_bytes(self.e), {"peak_vram_bytes": 4242})
        self.assertEqual(w.peak_vram_bytes(w.FakeEngine()), {})
        self.assertEqual(w.peak_vram_bytes(engine(cuda=False)), {})


class OverProtocol(unittest.TestCase):
    def test_oom_answer_keeps_the_worker_running(self):
        with tempfile.TemporaryDirectory() as d:
            e = engine()
            out = io.StringIO()
            wk = w.Worker(e, out)
            reqs = [
                {"v": 1, "id": 1, "op": "handshake"},
                {"v": 1, "id": 2, "op": "load_model", "model": "m", "revision": "r", "path": d, "params": GOOD},
                {"v": 1, "id": 3, "op": "generate", "job_id": "j", "prompt": "p", "width": 64, "height": 32,
                 "seed": 1, "steps": None, "references": [], "output": "o.png"},
                {"v": 1, "id": 4, "op": "health"},
            ]
            FakePipeline.call_error = OutOfMemoryError("CUDA out of memory")
            cwd = os.getcwd()
            os.chdir(d)
            try:
                wk.serve([json.dumps(r) for r in reqs])
            finally:
                os.chdir(cwd)
            a = [json.loads(line) for line in out.getvalue().splitlines()]
            self.assertTrue(a[0]["result"]["engine_available"])
            self.assertEqual(a[0]["result"]["engine"], "diffusers")
            self.assertEqual(a[1]["result"]["peak_vram_bytes"], 4242)
            self.assertEqual(a[2]["error"]["code"], "out_of_memory")
            self.assertTrue(a[3]["ok"])
            self.assertEqual(a[3]["result"]["model"], "m")
            self.assertEqual(a[3]["result"]["peak_vram_bytes"], 4242)


if __name__ == "__main__":
    unittest.main()
