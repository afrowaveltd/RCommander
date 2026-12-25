"""Offline test of the packaging path using tiny synthetic release archives."""
import hashlib
import json
import runpy
import tempfile
import unittest
import zipfile
from pathlib import Path

prepare = runpy.run_path(str(Path(__file__).with_name("prepare-windows-ai.py")))["prepare"]


class WindowsBundle(unittest.TestCase):
    def test_pins_manifest_and_layout(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = root / "cpu.zip"
            with zipfile.ZipFile(archive, "w") as z:
                z.writestr("bin/llama-server.exe", b"fixture")
                z.writestr("bin/llama.dll", b"library")
                z.writestr("bin/other.exe", b"skip")
                z.writestr("bin/LICENSE-demo", b"notice")
            (root / "LICENSE").write_text("MIT")
            with self.assertRaises(ValueError):
                prepare(root, "cpu", archive, "0" * 64)
            self.assertFalse((root / "bundle").exists())
            prepare(root, "cpu", archive, hashlib.sha256(archive.read_bytes()).hexdigest())
            entry, = json.loads((root / "catalog.json").read_text())["entries"]
            manifest, = (root / "bundle/runtimes/llama.cpp").glob("*/.rc-runtime-package.json")
            package = json.loads(manifest.read_text())
            self.assertEqual(package, entry["package"])
            self.assertIn("LICENSE-demo", package["notices"])
            files = {f["path"] for f in package["files"]}
            self.assertIn("llama.dll", files)
            self.assertNotIn("other.exe", files)
            self.assertTrue(set(package["notices"]) <= files)
            for item in package["files"]:
                data = (manifest.parent / item["path"]).read_bytes()
                self.assertEqual(hashlib.sha256(data).hexdigest(), item["sha256"])


if __name__ == "__main__":
    unittest.main()
