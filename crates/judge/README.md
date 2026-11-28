# stagecoach-judge

Blocking implementations of `stagecoach_types::Judge` and `Scorer`. The classifier makes no tool calls or mailbox changes. It uses a JSON schema when supported; an explicit HTTP 400 naming `response_format` or `json_schema` disables that field for this instance. The same strict local validation applies in both modes. Malformed HTTP response envelopes, gateway error objects and missing/non-text completion content are service failures and stop the run immediately. Only text returned inside a valid completion envelope enters the verdict-validation retry path. JSON text may have a Markdown code fence, but arbitrary surrounding prose is rejected.

`LlmJudge::new(JudgeConfig)` loads a UTF-8 policy file. Configuration can also be loaded with `LlmJudge::from_config_file`:

```json
{
  "base_url": "https://gateway.example/v1",
  "model": "your-model",
  "key_file": "/path/to/private/api-key",
  "policy_file": "skill/policy.md",
  "folders": ["Your configured record folder"],
  "reasoning_effort": null,
  "timeout_secs": 60,
  "body_chars": 8000,
  "owner_addresses": []
}
```

Paths are relative to the process working directory. API prefixes include `/v1` if the service requires it. Key files must be regular files owned by the effective user with no group/other permission bits (typically mode 0600); symlinks are refused. Keys are read before requests and reread once after HTTP 401. HTTP redirects are disabled. Error messages omit endpoint bodies, model output and key material.

The prompt includes at most 20 recent owner overrides derived from completed manual moves and undo of automatic moves, joined to prior verdicts. No corrections table or correction-limit setting is used. Attachment text is included as supplied. Any attachment without extracted text, including an image, sets `attachment_unread` and prevents automatic moves; classification still proceeds from the available evidence. Only the body is truncated, at Unicode character boundaries, with a marker; large attachment sets may still exceed the endpoint's context window, which is a mail error. The hash is lowercase SHA-256 of the JSON tuple `[policy_text, folders, class_list, owner_addresses]`; folder order and owner-address order are significant, so adding an owner address changes the hash and re-judges the inbox. `owner_addresses` (empty by default) names the mailbox owner. The comparison with the sender is local and case-insensitive: the model is told only `sender_is_owner=true`, outside the untrusted mail block, and the configured list is added to no request, error or log. (A mail's own sender and text are evidence and are sent as before.)

The output schema requires six keys: `kind`, `folder`, `content_class`, `suggest_delete`, `next_step`, `deadline`. `deadline` is a `YYYY-MM-DD` date, an RFC 3339 date-time with an explicit offset, or null; a missing key, or a floating or garbage value, is an invalid answer and follows the existing retry path. It is kept only when `kind` is `user_action`: any deadline supplied with another kind is dropped to null in that one validation step, not an error. Stored verdicts from before the field existed read unchanged (the key is `#[serde(default)]` and omitted when null).

`JevScorer::new(JevConfig)` uses the same key-file handling. Set model to `jev-latest`, body limit to 8000 and timeout to 10 seconds to match the reference defaults. The exact reference question and payload are preserved. Its `from` value is the envelope sender address. Missing body, service failure, malformed reply and out-of-range scores produce `Score::Failing`. Absence of a scorer is handled by the caller as `Score::Disabled`.

## Evaluation

```sh
CARGO_BUILD_JOBS=1 cargo run -p stagecoach-judge --example judge-eval -- config.json cases.jsonl predictions.jsonl
```

Each input line is `{"id":"unique-id","message":<stagecoach_types::Message>,"gold":{"kind":"user_action"}}`. Output lines include id, gold, model, policy hash, verdict or failure. Completed ids are skipped on resume; summaries include matching existing predictions. A service failure stops the run and is reported without saving a failed prediction, so it can be retried. Mail failures are persisted and skipped on resume. Delete their output lines to reevaluate them. Use a fresh output file after changing input evidence, model or policy. Changed gold/model/policy and malformed or duplicate rows are rejected; a partial trailing line must be repaired before resuming. Run only one evaluator per output file.

The report prints all 16 gold/predicted kind counts, missed user-action ids (including failures), failures and skipped count. Exit status is nonzero on failures. Predictions are flushed and synced after each case.

Tests use only synthetic messages, temporary key files, fake judges and loopback HTTP stubs. Live gateway evaluation is left to the coordinator.
