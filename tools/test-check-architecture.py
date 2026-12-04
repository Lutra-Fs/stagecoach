"""Unit tests for tools/check-architecture.py invariant scanners."""
import importlib.util
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("check_architecture", ROOT / "tools/check-architecture.py")
ARCH = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ARCH)


class ArchitectureInvariantTests(unittest.TestCase):
    def test_sync_core_rejects_async_syntax_and_ignores_comments_or_strings(self):
        clean = '''
            // async fn commented_out() { x.await; }
            /* async { y.await } */
            pub fn ok() -> &'static str { "async fn in string .await" }
            #[cfg(test)]
            mod tests { async fn test_helper() {} }
        '''
        self.assertEqual(ARCH.check_source_invariants("stagecoach-sync", "crates/sync/src/a.rs", clean), [])
        for bad in [
            "pub async fn fetch() {}",
            "pub fn run() { let _ = async { 1 }; }",
            "pub fn run() { let _ = foo().await; }",
        ]:
            errs = ARCH.check_source_invariants("stagecoach-sync", "crates/sync/src/a.rs", bad)
            self.assertTrue(errs, f"expected violation for: {bad}")
        # Async is allowed at the cli/mcp application boundary.
        self.assertEqual(
            ARCH.check_source_invariants("stagecoach-mcp", "crates/mcp/src/a.rs", "pub async fn ok() {}"),
            [],
        )

    def test_store_rejects_implicit_transactions_but_allows_immediate_helper(self):
        good = "let tx = write_transaction(&mut db)?; let ro = db.transaction_with_behavior(TransactionBehavior::Deferred)?;"
        self.assertEqual(ARCH.check_source_invariants("stagecoach-store", "crates/store/src/lib.rs", good), [])
        for bad in ["let tx = db.transaction()?;", "let tx = db.unchecked_transaction()?; "]:
            errs = ARCH.check_source_invariants("stagecoach-store", "crates/store/src/lib.rs", bad)
            self.assertTrue(errs, f"expected violation for: {bad}")

    def test_matters_forbids_calendar_delete(self):
        good = "// never call calendar.delete()\npub fn cancel() { calendar.update(&todo, rev, false); }"
        self.assertEqual(ARCH.check_source_invariants("stagecoach-matters", "crates/matters/src/live.rs", good), [])
        errs = ARCH.check_source_invariants("stagecoach-matters", "crates/matters/src/live.rs", "calendar.delete(cal, id, rev);")
        self.assertTrue(errs)
        errs_sync = ARCH.check_source_invariants("stagecoach-sync", "crates/sync/src/matters.rs", "cal.delete(c, id, rev);")
        self.assertTrue(errs_sync)

    def test_himalaya_forbids_seen_flag_in_production_source(self):
        good = '// Never pass "--seen"\npub fn args() -> [&str; 1] { ["--json"] }'
        self.assertEqual(ARCH.check_source_invariants("stagecoach-himalaya", "crates/himalaya/src/lib.rs", good), [])
        errs = ARCH.check_source_invariants("stagecoach-himalaya", "crates/himalaya/src/lib.rs", 'args.push("--seen");')
        self.assertTrue(errs)

    def test_current_repo_passes(self):
        self.assertEqual(ARCH.check_repo(ROOT), [])


if __name__ == "__main__":
    unittest.main()
