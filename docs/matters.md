# Matters: to-dos that follow mail

A matter is a to-do in the owner's CalDAV lists. The to-do is the state the owner sees and edits on the phone; Stagecoach keeps only what a to-do cannot carry.

## Where each fact lives

| Fact | Lives in |
|---|---|
| title, due, open/done/cancelled | the VTODO (SUMMARY, DUE, STATUS) |
| whose turn: owner's action or waiting on someone | the list it sits in: one of `[matters] action_lists` or `waiting_lists` |
| next step, short context | the VTODO DESCRIPTION, written by Stagecoach and preserved otherwise |
| linked mails, matter keys, open question, mem pointer | Stagecoach's database, keyed by the VTODO UID |

The database matter UID is the stable logical identity; the cached to-do UID identifies its current physical object. New and changed managed to-dos carry a final `Stagecoach-ID: m_<32 hex digits>` line in DESCRIPTION. This deterministic reference is derived from the existing matter UID (not a mail address); it is not a second primary key. No mail IDs are copied into the calendar. User text above the footer is preserved, and next-step views omit the footer.

Ordinary phone edits retain the existing binding even if the footer is removed. If a phone move changes UID, Stagecoach can recover the binding automatically: all configured lists must be readable, the old UID must also be absent from every outside list, exactly one non-cancelled configured object must carry the reference, and no other matter may own it. Duplicate references, foreign references on bound objects, and conflicting bindings defer the matter and are reported in sync plans, agenda messages and `calendar.items.binding_conflicts`. Cancelled historical transfer copies do not compete with the active binding. Recovery is scoped to configured lists; Stagecoach does not follow a new UID outside that scope or adopt unknown references into new matters.

Identity recovery observes phone state without writing it. It never confirms a pending write or grants undo rights. The footer is added on the next authorized matter create/update/transfer/restore; existing untouched to-dos retain their UID binding without a bulk calendar rewrite. Calendar events (VEVENT) are not automatically enrolled into the Matter lifecycle.

## Keys: how a new mail finds its matter

Linking is deterministic, precision first; a mail joins a matter only through a shared key, never by similarity.

- `mid:<id>` for the mail's Message-ID, In-Reply-To and every References entry (angle brackets stripped).
- Business identifiers found in subject and next step: `order:` `\d{3}-\d{7}-\d{7}`, `ticket:` `PTN \d{5,}`, `quote:` `QTEN\d{6,}`, `request:` `REQ\d{4}-\d{4,}`. New patterns are added from evidence.
- Survey reminders: `survey:<sender>:<deadline or open>` when the next step starts with "Decide whether to take part".

A key belongs to at most one matter; the first matter to claim a key keeps it.

## Rules when a mail is judged

The judge's `kind` decides what happens..

1. A platform mirror (the platform is the queue) never touches matters.
2. A mail already linked to a matter is skipped.
3. Mail that shares a key with an open matter is linked to it, and its new keys join the matter. Then the newest ask wins:
   - new `user_action` on a matter: the matter becomes the owner's action, with next step and due from the new mail (an unreadable due keeps the old one);
   - new `waiting` on an owner's-action matter: ask the owner "Is your step done? Then I'll move it to waiting." (never a silent move);
   - other kinds: linked as news only.
4. Mail that shares a key with a done matter reopens it, then rule 3 applies.
5. No shared key, kind `user_action` or `waiting`: create a matter. Title = subject (120 chars), next step, due for `user_action` only; a `waiting` matter gets a follow-up due one week out. Same-sender-domain open matters are named in the description as "possibly related", never merged.
6. Other kinds without a shared key: nothing.

A mail from the other side that quotes the owner, or a sent mail whose In-Reply-To names a matter key, means the owner replied: on an owner's-action matter that is a question ("You replied: is this step done?"), never a close; the sent mail's Message-ID joins the matter keys.

## Questions

A question is one open line per matter, shown on the card and in briefings with answer buttons. Answering applies the change through the normal undoable calendar write path. A new question replaces an unanswered one.

## Phone-side changes

Each sync reads the lists. A to-do completed on the phone closes its matter; a to-do that disappears raises the question "The to-do was deleted: not doing it, or deleted by mistake?". Moving a to-do between the two lists changes whose turn it is.

## Nowledge Mem

Mem holds the story (why, what was said, how it ended); the to-do holds the state. Every Mem write follows https://mem.nowledge.co/llms.txt: explicit agent id `stagecoach`, explicit space, `--unit-type event` or `decision`, importance 0.5–0.7, search before adding, a newer status of the same matter is `supersede`, a dependency is a Memory Link. Writes are rare: an outcome, or information the owner gives. A failed Mem write never undoes a state change.

## Write discipline

Decided 2026-11-26 after two review rounds on M2. These rules define whole classes of race out of existence; prefer them over new recovery machinery.

- **Stagecoach never deletes a to-do.** Moving a matter to the other list creates a new to-do there (new UID; the matter id is stable) and marks the old one CANCELLED with a conditional update. Undoing a create marks it CANCELLED. The owner's phone is the only deleter.
- **Every write is one conditional request.** A refused precondition is a fact, never an error state: the next sync replans from a fresh census. There is no multi-step intent to resume.
- **Matter changes form their own change set per sync**, separate from automatic mail moves, and appear in the Changes card. **Undo of a matter set is a forward correction**, never a backward replay of receipts: it reads the live objects (one census of the groups), computes the change that returns each matter to its state before the set, and applies it through the same validated intake write path as any other matter write (conditional, never a delete, a fresh UID for any new copy, refused and reported when the live state no longer allows it). Mail-move undo is unchanged.
- **One census per sync.** A second read of both lists happens only to confirm an absence before a deletion question.
- **A question records its premise** (turn, step, to-do revision). Any change to the premise withdraws it; a stale answer is refused.
- **Ambiguity defers, never blocks.** An input that matches more than one matter, or whose to-do is unresolved, waits with a question; every other input proceeds.
- **The configured lists are the scope.** `[matters] action_lists` (default: `[calendar] todo_list`) and `waiting_lists` (default: `[calendar] waiting_list`) name every list whose to-dos are matters. New matters go to `todo_list` / `waiting_list`; a phone move between any of the listed lists keeps the matter and sets whose turn it is. A matter whose to-do sits in any other list is frozen (read-only, reported, never a deletion) until the owner moves it back.
- **Sent replies: the newest 60 per sync**, each read once; a read failure is retried next sync, never recorded as permanent.
- **Mem is written by sync only.** An answer or close queues an outcome; sync delivers it with a timeout. An outcome undone after delivery gets a superseding "withdrawn" memory; Mem is history, never rewritten.
