"""Test the deployment backup gate with disposable Git history and a fake installation."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path


DEPLOY = Path(__file__).resolve().with_name("deploy.sh")


def git(root, *args):
    return subprocess.check_output(
        ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", *args],
        cwd=root,
        text=True,
    ).strip()


class BackupGate(unittest.TestCase):
    def test_change_detection(self):
        for path, old, new, needs_backup in [
            ("crates/store/src/schema.rs", "v1", "v2", True),
            ("crates/old/src/lib.rs", "", "ALTER TABLE data ADD COLUMN value TEXT", True),
            ("crates/old/src/lib.rs", "fn old_name() {}", "fn new_name() {}", False),
        ]:
            with self.subTest(path=path, needs_backup=needs_backup), tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                (root / "tools").mkdir()
                (root / "tools/deploy.sh").write_bytes(DEPLOY.read_bytes())
                changed = root / path
                changed.parent.mkdir(parents=True)
                changed.write_text(old)
                git(root, "init", "-q")
                git(root, "add", ".")
                git(root, "commit", "-qm", "before")
                live = git(root, "rev-parse", "HEAD")
                changed.write_text(new)
                git(root, "commit", "-qam", "after")

                prefix = root / "installation"
                (prefix / "bin").mkdir(parents=True)
                (prefix / "bin/stagecoach").symlink_to(f"stagecoach-{live}")
                # A full test disk stops the script before building or restarting anything.
                df = prefix / "bin/df"
                df.write_text("#!/bin/sh\necho 0\n")
                df.chmod(0o755)
                result = subprocess.run(
                    ["bash", "tools/deploy.sh"],
                    cwd=root,
                    env={
                        **os.environ,
                        "PATH": f"{prefix}/bin:{os.environ['PATH']}",
                        "STAGECOACH_PREFIX": str(prefix),
                        "STAGECOACH_MCP_URL": "unused",
                        "DB_BACKUP": "",
                    },
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(result.returncode, 1, result)
                expected = "changes the database schema" if needs_backup else "less than 3 GB"
                self.assertIn(expected, result.stdout, result)


if __name__ == "__main__":
    unittest.main()
