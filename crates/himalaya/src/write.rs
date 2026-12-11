//! Write support for the new CLI. No write is ever retried here.
use super::{CommandRunner, Himalaya};
use serde_json::Value;
use stagecoach_types::{BackendError, MailBackend, MailComposition, MailKey, SavedDraft};

fn uncertain() -> BackendError {
    BackendError::Service("himalaya write outcome is uncertain; inspect Drafts/Sent and the service before taking further action; do not retry automatically".into())
}

impl<R: CommandRunner> Himalaya<R> {
    fn composition_args(&self, mail: &MailComposition) -> Result<Vec<String>, BackendError> {
        if mail.to.trim().is_empty()
            || mail.to.contains(['\r', '\n', '\0'])
            || mail.subject.contains(['\r', '\n', '\0'])
            || mail.body.contains('\0')
            || mail.to.len() > 998
            || mail.subject.len() > 998
            || mail.body.len() > 65536
            || mail.reply_key.is_some() != mail.reply_folder.is_some()
        {
            return Err(BackendError::Other("invalid mail composition; supply recipients, single-line headers and a body of at most 65536 bytes".into()));
        }
        let mut args = vec!["message".into()];
        let reply = match (&mail.reply_key, &mail.reply_folder) {
            (Some(key), Some(folder)) => {
                if key.trim().is_empty()
                    || folder.trim().is_empty()
                    || key.contains('\0')
                    || folder.contains('\0')
                {
                    return Err(BackendError::Other(
                        "reply needs a durable key and source folder".into(),
                    ));
                }
                let at = self.find(folder, &MailKey(key.clone()))?.ok_or_else(|| {
                    BackendError::NotFound("reply source is missing; refresh its location".into())
                })?;
                args.extend([
                    "reply".into(),
                    format!("--mailbox={}", at.folder),
                    "--posting-style=none".into(),
                ]);
                Some(at.id)
            }
            _ => {
                args.push("compose".into());
                None
            }
        };
        args.extend([
            format!("--to={}", mail.to),
            format!("--subject={}", mail.subject),
            format!("--body={}", mail.body),
            "--signature=".into(),
        ]);
        if let Some(id) = reply {
            args.extend(["--".into(), id]);
        }
        Ok(args)
    }

    pub(super) fn write_save_draft(
        &self,
        mail: &MailComposition,
    ) -> Result<SavedDraft, BackendError> {
        let mut args = self.composition_args(mail)?;
        // Insert before the positional reply ID, which may itself begin with a dash.
        let pos = args.iter().position(|s| s == "--").unwrap_or(args.len());
        args.insert(pos, "--save=drafts".into());
        let v = self.write_call(&args)?;
        if v["saved"] != true || v["sent"] != false || v["queued"] != false {
            return Err(uncertain());
        }
        let id = v["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(uncertain)?;
        // Never guess the newest message. Identify the returned UID and then verify key uniqueness.
        let rows = self.list("drafts", usize::MAX).map_err(|_| uncertain())?;
        let mut matches = rows.iter().filter(|e| e.at.id == id);
        let row = matches.next().ok_or_else(uncertain)?;
        if matches.next().is_some() || rows.iter().filter(|e| e.key == row.key).count() != 1 {
            return Err(uncertain());
        }
        Ok(SavedDraft {
            key: row.key.clone(),
            folder: "drafts".into(),
        })
    }

    pub(super) fn write_delete_draft(&self, draft: &SavedDraft) -> Result<(), BackendError> {
        if draft.folder != "drafts" || draft.key.0.trim().is_empty() {
            return Err(BackendError::Other(
                "draft identity is not from this backend; refresh the saved draft".into(),
            ));
        }
        let Some(at) = self.find(&draft.folder, &draft.key)? else {
            return Ok(());
        };
        // Explicit move never permanently deletes, even if aliases were misconfigured.
        let v = self.write_call(&[
            "message".into(),
            "move".into(),
            format!("--from={}", at.folder),
            "--to=trash".into(),
            "--".into(),
            at.id,
        ])?;
        if v["count"] != 1
            || v["queued"] != false
            || v["errors"].as_array().is_none_or(|e| !e.is_empty())
        {
            return Err(uncertain());
        }
        if self
            .find(&draft.folder, &draft.key)
            .map_err(|_| uncertain())?
            .is_some()
        {
            return Err(uncertain());
        }
        Ok(())
    }

    pub(super) fn write_send(&self, mail: &MailComposition) -> Result<(), BackendError> {
        let mut args = self.composition_args(mail)?;
        let pos = args.iter().position(|s| s == "--").unwrap_or(args.len());
        args.insert(pos, "--send".into());
        // Pinning IMAP disables SMTP in Himalaya. Auto enables both, but must
        // resolve storage to the same IMAP account used for durable identities.
        let capabilities = self.auto_json(&["account".into(), "capability".into()])?;
        let rows = capabilities["capabilities"]
            .as_array()
            .ok_or_else(uncertain)?;
        for (name, backend) in [
            ("message.read", "imap"),
            ("message.add", "imap"),
            ("submit", "smtp"),
        ] {
            if !rows.iter().any(|r| {
                r["name"] == name
                    && r["backend"] == backend
                    && matches!(r["level"].as_str(), Some("full" | "server"))
            }) {
                return Err(BackendError::Other("sending requires an account whose auto storage is IMAP and submission is SMTP; configure a dedicated IMAP/SMTP account".into()));
            }
        }
        let v = self.auto_json(&args).map_err(|_| uncertain())?;
        if v["sent"] != true || v["queued"] != false {
            return Err(uncertain());
        }
        Ok(())
    }

    fn auto_json(&self, args: &[String]) -> Result<Value, BackendError> {
        if self.config.timeout.is_zero() {
            return Err(BackendError::Other(
                "configure a positive himalaya timeout".into(),
            ));
        }
        let mut argv = vec![
            "--json".into(),
            "--log-level=off".into(),
            "--backend=auto".into(),
        ];
        if let Some(account) = &self.config.account {
            argv.push(format!("--account={account}"));
        }
        argv.extend_from_slice(args);
        let out = self
            .runner
            .run(&self.config.binary, &argv, self.config.timeout)
            .map_err(|_| uncertain())?;
        if out.exit_code != Some(0) {
            return Err(uncertain());
        }
        let v: Value = serde_json::from_slice(&out.stdout).map_err(|_| uncertain())?;
        if v.get("error").is_some() {
            return Err(uncertain());
        }
        Ok(v)
    }

    fn write_call(&self, args: &[String]) -> Result<Value, BackendError> {
        // Suppress runner diagnostics which may contain bodies or unsafe retry advice.
        self.call(&args.iter().map(String::as_str).collect::<Vec<_>>())
            .map_err(|_| uncertain())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CommandOutput, Config};
    use std::{cell::RefCell, collections::VecDeque, path::Path, time::Duration};
    struct Fake {
        calls: RefCell<Vec<Vec<String>>>,
        outputs: RefCell<VecDeque<Result<CommandOutput, BackendError>>>,
    }
    impl CommandRunner for Fake {
        fn run(
            &self,
            _: &Path,
            args: &[String],
            _: Duration,
        ) -> Result<CommandOutput, BackendError> {
            self.calls.borrow_mut().push(args.to_vec());
            self.outputs
                .borrow_mut()
                .pop_front()
                .expect("unexpected command")
        }
    }
    fn backend(outputs: &[&str]) -> Himalaya<Fake> {
        Himalaya::with_runner(
            Config {
                account: Some("test".into()),
                ..Config::default()
            },
            Fake {
                calls: RefCell::new(vec![]),
                outputs: RefCell::new(
                    outputs
                        .iter()
                        .map(|s| {
                            Ok(CommandOutput {
                                exit_code: Some(0),
                                stdout: s.as_bytes().to_vec(),
                                stderr: vec![],
                            })
                        })
                        .collect(),
                ),
            },
        )
    }
    fn mail() -> MailComposition {
        MailComposition {
            to: "a@example.org".into(),
            subject: "-subject $(never)".into(),
            body: "--body\nEdited 日本語".into(),
            reply_key: None,
            reply_folder: None,
        }
    }
    const CAP: &str = r#"{"capabilities":[{"name":"message.read","backend":"imap","level":"full"},{"name":"message.add","backend":"imap","level":"full"},{"name":"submit","backend":"smtp","level":"full"}]}"#;
    const ROWS: &str = include_str!("../tests/fixtures/envelopes.json");
    #[test]
    fn save_returns_verified_identity_and_undo_resolves_again() {
        let b = backend(&[
            r#"{"id":"101","saved":true,"sent":false,"queued":false}"#,
            ROWS,
            ROWS,
            r#"{"count":1,"queued":false,"errors":[]}"#,
            r#"{"envelopes":[],"errors":[],"nextPage":null,"total":0}"#,
        ]);
        let d = b.save_draft(&mail()).unwrap();
        assert_eq!(d.key.0, "garden-0@example.org");
        b.delete_draft(&d).unwrap();
        let calls = b.runner.calls.borrow();
        assert!(calls[0].contains(&"--save=drafts".into()));
        assert!(!calls[0].contains(&"--send".into()));
        assert!(calls[3].contains(&"--to=trash".into()));
        assert_eq!(calls[3].last().unwrap(), "101");
    }
    #[test]
    fn send_passes_exact_content_as_single_arguments_without_signature() {
        let b = backend(&[
            CAP,
            r#"{"id":null,"saved":false,"sent":true,"queued":false}"#,
        ]);
        b.send(&mail()).unwrap();
        let calls = b.runner.calls.borrow();
        assert_eq!(calls.len(), 2);
        for arg in [
            "--send".to_string(),
            "--signature=".into(),
            format!("--body={}", mail().body),
            format!("--subject={}", mail().subject),
            "--account=test".into(),
            "--backend=auto".into(),
        ] {
            assert!(calls[1].contains(&arg));
        }
    }
    #[test]
    fn reply_resolves_key_and_disables_added_quote() {
        let b = backend(&[ROWS, CAP, r#"{"sent":true,"queued":false}"#]);
        let mut m = mail();
        m.reply_key = Some("garden-0@example.org".into());
        m.reply_folder = Some("Inbox".into());
        b.send(&m).unwrap();
        let calls = b.runner.calls.borrow();
        assert!(calls[2].contains(&"reply".into()));
        assert!(calls[2].contains(&"--posting-style=none".into()));
        assert_eq!(&calls[2][calls[2].len() - 2..], ["--", "101"]);
    }
    #[test]
    fn backend_mismatch_or_a_missing_reply_never_submits() {
        // A `--backend=auto` capability probe that does not cover the write, and a
        // reply whose key is gone: one preflight command, the original error, no send.
        let empty = r#"{"envelopes":[],"errors":[],"nextPage":null,"total":0}"#;
        for (preflight, mail, mismatch) in [
            (CAP.replace("imap", "jmap"), mail(), true),
            (CAP.replace("smtp", "imap"), mail(), true),
            ("{\"capabilities\":[]}".to_owned(), mail(), true),
            (
                empty.to_owned(),
                MailComposition {
                    reply_key: Some("gone".into()),
                    reply_folder: Some("Inbox".into()),
                    ..mail()
                },
                false,
            ),
        ] {
            let b = backend(&[&preflight]);
            let error = b.send(&mail).unwrap_err();
            if mismatch {
                assert!(matches!(error, BackendError::Other(_)), "{preflight}");
            } else {
                assert!(matches!(error, BackendError::NotFound(_)), "{preflight}");
            }
            let calls = b.runner.calls.borrow();
            assert_eq!(calls.len(), 1, "{preflight}");
            if mismatch {
                assert!(calls[0].contains(&"--backend=auto".into()));
                assert!(!calls[0].contains(&"--send".into()));
            }
        }
    }

    #[test]
    fn invalid_compositions_do_not_invoke_cli() {
        let b = backend(&[]);
        for m in [
            MailComposition {
                to: "a\nBcc: b".into(),
                ..mail()
            },
            MailComposition {
                body: "a\0b".into(),
                ..mail()
            },
            MailComposition {
                reply_folder: Some("Inbox".into()),
                ..mail()
            },
        ] {
            assert!(b.send(&m).is_err());
            assert!(b.save_draft(&m).is_err());
        }
        assert!(b.runner.calls.borrow().is_empty());
    }
    #[test]
    fn malformed_queued_and_partial_receipts_are_uncertain_without_retry() {
        for output in [
            "",
            "garbage",
            "null",
            r#"{"sent":true,"queued":true}"#,
            r#"{"error":"sent but copy failed"}"#,
            r#"{"sent":false,"queued":false}"#,
        ] {
            let b = backend(&[CAP, output]);
            assert!(matches!(b.send(&mail()), Err(BackendError::Service(_))));
            assert_eq!(b.runner.calls.borrow().len(), 2);
        }
    }
    #[test]
    fn runner_failure_is_scrubbed_and_never_retried() {
        let b = backend(&[CAP]);
        b.runner
            .outputs
            .borrow_mut()
            .push_back(Err(BackendError::Other("secret body; retry".into())));
        let e = b.send(&mail()).unwrap_err();
        assert!(matches!(e, BackendError::Service(_)));
        assert!(!e.to_string().contains("secret"));
        assert_eq!(b.runner.calls.borrow().len(), 2);
    }
    #[test]
    fn saved_but_unidentifiable_is_uncertain() {
        for receipt in [
            r#"{"id":null,"saved":true,"sent":false,"queued":false}"#,
            r#"{"id":"missing","saved":true,"sent":false,"queued":false}"#,
        ] {
            let b = backend(&[receipt, ROWS]);
            assert!(matches!(
                b.save_draft(&mail()),
                Err(BackendError::Service(_))
            ));
            assert_eq!(
                b.runner
                    .calls
                    .borrow()
                    .iter()
                    .filter(|c| c.contains(&"--save=drafts".into()))
                    .count(),
                1
            );
        }
    }
    #[test]
    fn absent_draft_is_already_undone_and_wrong_folder_is_rejected() {
        let b = backend(&[r#"{"envelopes":[],"errors":[],"nextPage":null,"total":0}"#]);
        let mut d = SavedDraft {
            key: MailKey("gone".into()),
            folder: "drafts".into(),
        };
        b.delete_draft(&d).unwrap();
        d.folder = "trash".into();
        assert!(b.delete_draft(&d).is_err());
        assert_eq!(b.runner.calls.borrow().len(), 1);
    }
}
