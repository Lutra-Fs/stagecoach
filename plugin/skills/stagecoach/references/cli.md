# Matters on the Stagecoach host

Follow the [matter workflow](matters.md) to identify the intended matter and decide when to act. Run the commands as the service user. Each accepts `--config PATH` for the service's configuration file.

1. Read the briefing with `stagecoach matters --json`. Look in `user_action`, `waiting` and, when present, `frozen`. Use the row's `uid`. An open question includes its `id` and allowed `answers`.
2. Complete the requested matter with `stagecoach matters complete invoice-42 --json`. The command checks the live lists. A missing, closed, ambiguous or frozen to-do is refused. If a list is unreadable or the revision changed, refresh the lists and check the intended item again.
3. Record the user's choice with `stagecoach matters answer invoice-42 q-17 keep_open --json`. Substitute the current IDs and the exact offered answer. If the question changed or the answer is unavailable, read the briefing again and present the current choices.
4. Undo on request: the whole set with `stagecoach undo "$set_id" --json` (the set ID from the write receipt), one mail move with `stagecoach undo <move-id> --json` (`move:<id>` is accepted too), or one calendar or matter change with `stagecoach undo change:<id> --json`. Check the reversal's receipt before reporting what was restored.

With `--json`, inspect the receipt's calendar changes, pending items and `incomplete` flag before reporting success. Give the user the set ID. Without `--json`, complete and answer print the set ID alone.
