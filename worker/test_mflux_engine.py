"""Tests of the MFLUX engine without MLX and without mflux: the package is replaced by a small
fake. Run: python3 -m unittest discover -s worker -p "test_*.py"
"""
import importlib.machinery
import os
import sys
import tempfile
import types
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import imgen_worker as w  # noqa: E402

CALLS = []


class FakeImage:
    def save(self, path):
        w.write_png(path, 2, 2)


class _Model:
    def __init__(self, model_config=None, **kwargs):
        CALLS.append(("init", type(self).__name__, kwargs))

    def generate_image(self, **kwargs):
        CALLS.append(("generate", type(self).__name__, sorted(kwargs)))
        return FakeImage()


class Txt2Img(_Model):
    pass


class Edit(_Model):
    pass


class ModelConfig:
    @staticmethod
    def fake_config():
        return "config"


def install_fake_mflux():
    variants = types.ModuleType("mflux.fake")
    variants.Txt2Img = Txt2Img
    variants.Edit = Edit
    config = types.ModuleType("mflux.models.common.config")
    config.ModelConfig = ModelConfig
    root = types.ModuleType("mflux")
    root.__spec__ = importlib.machinery.ModuleSpec("mflux", None)
    sys.modules["mflux"] = root
    sys.modules["mflux.fake"] = variants
    sys.modules["mflux.models.common.config"] = config


PARAMS = {
    "class": "mflux.fake:Txt2Img",
    "edit_class": "mflux.fake:Edit",
    "model_config": "fake_config",
    "kwargs": {},
    "path_kwarg": "model_path",
}


class MfluxEngineTest(unittest.TestCase):
    def setUp(self):
        install_fake_mflux()
        CALLS.clear()
        self.engine = w.MfluxEngine()
        self.engine.available = True
        self.dir = tempfile.mkdtemp()

    def req(self, references):
        return {
            "output": os.path.join(self.dir, "out.png"),
            "seed": 1,
            "prompt": "a fox",
            "width": 64,
            "height": 64,
            "steps": 4,
            "references": references,
        }

    def test_text_to_image_and_references_use_their_own_class(self):
        self.engine.load("m", "r", "/models/m", PARAMS)
        self.engine.generate(self.req([]))
        self.engine.generate(self.req(["/refs/a.png"]))
        self.engine.generate(self.req([]))
        used = [(c[0], c[1]) for c in CALLS]
        self.assertEqual(used, [
            ("init", "Txt2Img"), ("generate", "Txt2Img"),
            ("init", "Edit"), ("generate", "Edit"),
            ("init", "Txt2Img"), ("generate", "Txt2Img"),
        ])
        self.assertEqual(CALLS[0][2], {"model_path": "/models/m"})
        self.assertIn("image_paths", CALLS[3][2])
        self.assertEqual(self.engine.load_count, 1)

    def test_without_edit_class_one_class_serves_both(self):
        params = dict(PARAMS)
        del params["edit_class"]
        self.engine.load("m", "r", None, params)
        self.engine.generate(self.req(["/refs/a.png"]))
        self.assertEqual([c[1] for c in CALLS], ["Txt2Img", "Txt2Img"])

    def test_edit_class_outside_mflux_is_refused(self):
        params = dict(PARAMS, edit_class="os:system")
        with self.assertRaises(w.EngineError) as ctx:
            self.engine.load("m", "r", None, params)
        self.assertEqual(ctx.exception.code, "bad_params")


if __name__ == "__main__":
    unittest.main()
