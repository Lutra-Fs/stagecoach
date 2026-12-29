"""Test the deployment backup gate with disposable Git history and a fake installation."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path


DEPLOY = Path(__file__).resolve().with_name("deploy.sh")


def clean_env():
    return {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}


def git(root, *args):
    return subprocess.check_output(
        [
            "git",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "-c",
            "core.hooksPath=/dev/null",
            *args,
        ],
        cwd=root,
        env=clean_env(),
        text=True,
    ).strip()


TABLES = "CREATE TABLE a(id INTEGER PRIMARY KEY, x TEXT);\nCREATE INDEX a_x ON a(x);\n"


class BackupGate(unittest.TestCase):
    # (path, content before, content after, whether a fresh backup is required). Only
    # executable DDL in production code counts: CREATE/ALTER/DROP TABLE or user_version.
    # Comments, test fixtures, #[cfg(test)] items and additive CREATE INDEX IF NOT EXISTS
    # statements do not change what a backup must protect.
    CASES = [
        ("crates/store/src/schema.rs", TABLES, TABLES.replace("x TEXT", "x TEXT, y TEXT"), True),
        ("crates/store/src/schema.rs", "PRAGMA user_version=2;\n", "PRAGMA user_version=3;\n", True),
        ("crates/store/src/schema.rs", TABLES, "DROP TABLE a;\n" + TABLES, True),
        ("crates/old/src/lib.rs", "", "ALTER TABLE data ADD COLUMN value TEXT", True),
        ("crates/old/src/lib.rs", "fn old_name() {}", "fn new_name() {}", False),
        # Comments mentioning DDL are not DDL.
        ("crates/store/src/schema.rs", TABLES, TABLES + "-- CREATE TABLE later(id);\n", False),
        ("crates/store/src/schema.rs", TABLES, "// DROP TABLE a;\n" + TABLES, False),
        # Additive indexes apply on every open, idempotently.
        (
            "crates/store/src/schema.rs",
            TABLES,
            TABLES + "CREATE INDEX IF NOT EXISTS a_y ON a(y);\n",
            False,
        ),
        ("crates/store/src/schema.rs", TABLES, TABLES.replace("CREATE INDEX a_x", "CREATE INDEX IF NOT EXISTS a_x"), False),
        # Test fixtures never reach a production database.
        ("crates/store/src/tests.rs", "", "CREATE TABLE fixture(id);\n", False),
        ("crates/old/tests/backend.rs", "", "CREATE TABLE fixture(id);\n", False),
        ("crates/old/src/testing.rs", "", "CREATE TABLE fixture(id);\n", False),
        (
            "crates/old/src/lib.rs",
            "fn production() {}\n",
            "fn production() {}\n#[cfg(test)]\nmod tests {\n"
            '    #[test]\n    fn fixture() {\n        let _ = "CREATE TABLE inner(id);";\n    }\n}\n',
            False,
        ),
        # A cfg(test) item added before production DDL still sees the DDL.
        (
            "crates/old/src/lib.rs",
            "fn production() {}\n",
            "#[cfg(test)]\nmod tests {\n    fn helper() {}\n}\nfn production() { \"DROP TABLE a;\" }\n",
            True,
        ),
    ]

    def test_change_detection(self):
        for path, old, new, needs_backup in self.CASES:
            with self.subTest(path=path, new=new, needs_backup=needs_backup), tempfile.TemporaryDirectory() as temp:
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
                        **clean_env(),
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
