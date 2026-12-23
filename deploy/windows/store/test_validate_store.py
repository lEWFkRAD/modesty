import sys
import unittest
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from validate_store import validate  # noqa: E402

STORE_DIR = Path(__file__).resolve().parent


class TestValidateStore(unittest.TestCase):
    def test_checked_in_inputs_are_valid(self):
        self.assertEqual(validate(STORE_DIR), [])

    def test_missing_asset_is_reported(self, ):
        import tempfile, shutil
        with tempfile.TemporaryDirectory() as tmp:
            dst = Path(tmp) / "store"
            shutil.copytree(STORE_DIR, dst, ignore=shutil.ignore_patterns("build", "__pycache__"))
            (dst / "Assets" / "StoreLogo.png").unlink()
            errors = validate(dst)
            self.assertTrue(any("StoreLogo.png" in e for e in errors), errors)

    def test_msixupload_must_contain_one_root_msix(self):
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            good = Path(tmp) / "good.msixupload"
            with zipfile.ZipFile(good, "w") as zf:
                zf.writestr("Modesty-1.0.0.0.msix", b"fake")
            self.assertEqual(validate(STORE_DIR, good), [])
            bad = Path(tmp) / "bad.msixupload"
            with zipfile.ZipFile(bad, "w") as zf:
                zf.writestr("nested/Modesty.msix", b"fake")
            errors = validate(STORE_DIR, bad)
            self.assertTrue(any(".msix" in e for e in errors), errors)

    def test_strict_mode_flags_unresolved_todos(self):
        errors = validate(STORE_DIR, strict=True)
        self.assertTrue(any("TODO" in e for e in errors), errors)


if __name__ == "__main__":
    unittest.main()
