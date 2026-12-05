# Stagecoach

Keep real mail, calendar data, and credentials outside the repository; use fakes, synthetic fixtures, and local stubs in tests.

Checks:
- `python3 tools/check-architecture.py && sh tools/check-public.sh`
- `cargo test --workspace --locked && cargo fmt --all -- --check`
- Web/cards: `npm run build --prefix web && npm test --prefix web`
- Wire types: `cargo run --quiet --locked -p stagecoach-mcp --example card_types > web/src/wire.d.ts`
