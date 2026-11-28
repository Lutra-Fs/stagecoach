# Contributing to Stagecoach

Read README.md for setup and docs/design-rules.md before changing code. For web
or card-facing changes, also read docs/ui-principles.md.

Keep core crates synchronous. Share contracts through crates/types and declare
crate-specific dependencies in the crate that uses them. Use small modules and
plain functions. Errors should explain what failed and how the caller can recover.

Run cargo test --workspace --locked and the web suite described in the README.
Use fakes, synthetic fixtures and local stubs in tests. Keep real mail,
calendar data and credentials outside the repository.

If AGENTS.local.md exists, read it too.
