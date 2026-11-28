# Design rules (binding for every lane)

From *A Philosophy of Software Design* (Ousterhout), applied to this codebase.

1. **Deep modules.** A module's interface is much smaller than what it does. One size/paging module, one outcome
   type, one undo walk — not a helper per call site. If a fix needs a new flag or branch at several call sites, the
   module is shallow: change the module instead.
2. **Define errors out of existence.** Prefer an interface where the error cannot happen over handling it everywhere.
   "Too large" is not an error: return what fits plus how to get the rest. Undoing an already-undone item is a no-op,
   not a failure. Refuse only when continuing could harm mail or calendar data.
3. **Pull complexity downward.** Callers (the model, the card, `run` scripts) never decide whether a call succeeded by
   inspecting fields, never order undo steps, never compute budgets. The module does it once.
4. **Information hiding.** States are types (enums), not strings compared in several places. Wire formats are produced
   from the same types the code uses, so schemas cannot drift from output.
5. **Different layer, different abstraction.** Limits that protect the model's context apply only at the tool edge,
   never to calls made inside `query`/`run` (scripts aggregate; only their return value is bounded).
6. **No special cases for review findings.** When a review finds an edge case, first ask which general rule the
   design is missing; fix the rule and let the edge case disappear. A finding fixed by a new special case must say why
   no general fix exists.

## Long output: truncate and say how to read the rest

Every tool result that can be long follows one format, produced by one helper:

- Return as much as fits the tool's budget, cut at a valid boundary (UTF-8, whole list items, never inside an
  identifier such as a message key, set id or cursor).
- Mark it: `truncated: true`, plus `shown` and `total` (bytes or items) when known.
- Say exactly how to continue, as a ready-to-use call, in both `content` (for the model) and `structuredContent`
  (for the card), e.g. `next: {tool: "read", args: {key, folder, part: "6000"}}` and the text
  "Body truncated (6,000 of 48,211 bytes). Continue with read({key, folder, part: \"6000\"}); to analyse many messages,
  use query."
- Display text inside items (subjects, names, descriptions) is clipped with an ellipsis and keeps the item; one
  oversized item never hides the others, and a cursor always advances.
- `query`/`run` return values over the limit are truncated the same way with an instruction to aggregate inside the
  script, not rejected.
