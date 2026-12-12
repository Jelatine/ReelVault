import tempfile
import unittest
from pathlib import Path

from release_version import verify


class VersionTests(unittest.TestCase):
    def test_only_matching_releases_and_main_preview(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "reelvault").mkdir()
            (root / "pyproject.toml").write_text('[project]\nversion="1.2.3"')
            module = root / "reelvault/__init__.py"
            module.write_text('__version__ = "1.2.3"')
            self.assertEqual(verify(root, "refs/heads/main"), "1.2.3")
            self.assertEqual(verify(root, "refs/tags/v1.2.3"), "1.2.3")
            self.assertEqual(verify(root, "refs/tags/v1.2.3-rc.1"), "1.2.3-rc.1")
            for ref in (
                "refs/heads/dev",
                "refs/tags/v1.2.4",
                "refs/tags/v1.2.3-bad/name",
            ):
                with self.assertRaises(ValueError):
                    verify(root, ref)
            module.write_text('__version__ = "1.2.4"')
            with self.assertRaises(ValueError):
                verify(root, "refs/tags/v1.2.3")
