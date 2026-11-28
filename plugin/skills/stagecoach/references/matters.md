# Working with matters

A matter is a mail-linked to-do. Read `agenda` for the day's context. For a search across configured lists, use `calendar.items({})` inside `query`. Follow continuations or filter inside the query so a partial page cannot hide a second match.

Use the to-do's current list to explain whose turn it is. An action list means the user has a step to take. A waiting list means someone else owes a response. Give the recorded next step, any due or follow-up date, and the linked mail that explains it. Read that mail when its meaning matters. If list ownership is unclear, ask.

## Answer a question

Present the current question and its offered choices. When the user chooses, call `act` with the matter UID, the question ID and the exact value from `question.answers`. For example, if the user chooses an offered `keep_open`, substitute the live IDs in these arguments.

```json
{"action":"answer_matter","uid":"<matter.uid>","question_id":"<question.id>","answer":"keep_open"}
```

If the question has changed, read it again and ask about the current choices.

## Complete or undo

Complete a matter only when the user says it is done. Find exactly one matching open to-do. If none or several match, ask the user to identify it, using the title, list or due date to distinguish candidates. A reply in a thread alone never establishes completion.

On a single completable match, call `act` with values from the current to-do row.

```json
{"action":"complete_todo","calendar":"<row.calendar>","id":"<row.id>","expected_revision":"<row.revision>"}
```

A revision conflict calls for a fresh read and a check that the user's decision still applies. After an answer or a completion, verify the outcome in `changes({set_id})` and give the user the set ID. On an undo request, call `act` with the reported set ID and verify the result.

```json
{"action":"undo","set_id":"<set_id>"}
```
