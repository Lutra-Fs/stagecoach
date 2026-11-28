"""Offline regression tests for the public-tree scan."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


class PublicScan(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        tools = self.root / "tools"
        tools.mkdir()
        self.script = tools / "check-public.sh"
        shutil.copy2(Path(__file__).with_name(self.script.name), self.script)
        # Supply the same NUL-separated inventory as Git, including a deleted file.
        inventory = tools / "git"
        inventory.write_text("#!/bin/sh\nprintf 'sample file\\0missing\\0'\n")
        inventory.chmod(0o755)
        self.env = dict(os.environ, PATH=str(tools) + os.pathsep + os.environ["PATH"])

    def scan(self, content):
        (self.root / "sample file").write_text(content)
        return subprocess.run([self.script], env=self.env, capture_output=True, text=True)

    def test_reports_every_hit(self):
        # Construct synthetic hits so the scanner can also inspect this test.
        bad = ["Lu" + "TrA", "oracle" + "-arm", "/home/" + "ubuntu", "/mnt/" + "volume1",
               "B" + "o", "b" + "o-" + "admin", "b" + "o-" + "waiting", "al" + "ma",
               "western" + "sydney", "fast" + "mail", "somebody@" + "private.org",
               '"quoted user"@' + "outside.net", "a@" + "[192.0.2.1]"]
        result = self.scan(" ".join(bad))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(result.stdout.splitlines(), ["sample file:1: " + hit for hit in bad])

    def test_allows_synthetic_addresses_and_word_boundaries(self):
        result = self.scan("owner@example.org plus+alias@site.test a@lab.invalid Both elbow")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
