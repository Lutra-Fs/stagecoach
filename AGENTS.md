# Stagecoach

Keep real mail, calendar data, and credentials outside the repository; use fakes, synthetic fixtures, and local stubs in tests.

Hooks are the gate (`prek install -t pre-commit -t pre-push` once per clone): a commit checks what changed (fmt, architecture, private markers, card build); a push runs `tools/gate.sh`, the mirror of CI. Run `sh tools/gate.sh` yourself before asking for review.
