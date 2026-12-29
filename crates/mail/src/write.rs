//! Build the exact approved content. No write is retried on a lost acknowledgement.
use super::{
    identity, imap, BackendError, MailBackend, MailClient, MailComposition, MailKey, Result,
    SavedDraft,
};
use lettre::{
    message::{header::ContentType, Mailboxes},
    transport::smtp::authentication::Credentials,
    Message, SmtpTransport, Transport,
};

fn invalid() -> BackendError {
    BackendError::Other("invalid mail composition or address".into())
}
fn uncertain() -> BackendError {
    BackendError::Service(
        "mail write outcome uncertain, inspect the mailbox before taking further action".into(),
    )
}
impl MailClient {
    fn build(&self, mail: &MailComposition, user: &str) -> Result<(Message, MailKey)> {
        if mail.to.trim().is_empty()
            || mail.to.contains(['\r', '\n', '\0'])
            || mail.subject.contains(['\r', '\n', '\0'])
            || mail.body.contains('\0')
            || mail.to.len() > 998
            || mail.subject.len() > 998
            || mail.body.len() > 65536
            || mail.reply_folder.is_some() != mail.reply_key.is_some()
        {
            return Err(invalid());
        }
        let sender: lettre::Address = user.parse().map_err(|_| invalid())?;
        let key = MailKey(format!(
            "{:032x}@{}",
            rand::random::<u128>(),
            sender.domain()
        ));
        let mut builder = Message::builder()
            .from(sender.into())
            .subject(&mail.subject)
            .message_id(Some(format!("<{}>", key.0)))
            .header(ContentType::TEXT_PLAIN);
        for address in mail.to.parse::<Mailboxes>().map_err(|_| invalid())? {
            builder = builder.to(address)
        }
        if let (Some(raw), Some(folder)) = (&mail.reply_key, &mail.reply_folder) {
            let parent = MailKey(identity::message_id(raw).ok_or_else(invalid)?);
            let at = self
                .find(folder, &parent)?
                .ok_or_else(|| BackendError::NotFound("reply source absent".into()))?;
            let original = self.read(&at)?;
            if original.envelope.key != parent {
                return Err(BackendError::Other("reply source changed".into()));
            }
            let mut refs = original.references;
            if refs.is_empty() && original.in_reply_to.len() == 1 {
                refs = original.in_reply_to
            }
            builder = builder.in_reply_to(format!("<{}>", parent.0));
            refs.push(parent);
            builder = builder.references(
                refs.iter()
                    .map(|k| format!("<{}>", k.0))
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
        Ok((builder.body(mail.body.clone()).map_err(|_| invalid())?, key))
    }
    pub(super) fn save(&self, mail: &MailComposition) -> Result<SavedDraft> {
        let (user, _) = self.config.credentials()?;
        let (message, key) = self.build(mail, &user)?;
        let folder = self.config.drafts.clone();
        self.session(false, |s| s.append(&folder, &message.formatted()))
            .map_err(|_| uncertain())?;
        Ok(SavedDraft { folder, key })
    }
    pub(super) fn remove(&self, draft: &SavedDraft) -> Result<()> {
        if draft.folder != self.config.drafts || draft.key.0.trim().is_empty() {
            return Err(invalid());
        }
        // Keep resolution and mutation in the same selected UID namespace.
        self.session(false, |session| {
            let count = session.open(&draft.folder, true)?;
            let (rows, _) = session.page(&draft.folder, "ALL", usize::MAX, false, count)?;
            let mut matches = rows.iter().filter(|e| e.key == draft.key);
            let Some(row) = matches.next() else {
                return Ok(());
            };
            if matches.next().is_some() {
                return Err(BackendError::Other("ambiguous draft identity".into()));
            }
            session
                .move_ids(&[imap::uid(&row.at.id)?], &self.config.trash)
                .map_err(|_| uncertain())
        })
    }
    pub(super) fn submit(&self, mail: &MailComposition) -> Result<()> {
        let cfg = &self.config;
        let host = cfg
            .smtp_host
            .as_deref()
            .ok_or_else(|| BackendError::Service("configure mail.smtp_host to send".into()))?;
        let (user, pass) = cfg.credentials()?;
        let (message, _) = self.build(mail, &user)?;
        let transport = if cfg.smtp_port == 587 {
            SmtpTransport::starttls_relay(host)
        } else {
            SmtpTransport::relay(host)
        }
        .map_err(|_| BackendError::Service("invalid SMTP TLS configuration".into()))?;
        #[cfg(feature = "testing")]
        let transport = if host == "127.0.0.1" {
            SmtpTransport::builder_dangerous(host)
        } else {
            transport
        };
        transport
            .port(cfg.smtp_port)
            .timeout(Some(cfg.timeout()))
            .credentials(Credentials::new(user, pass))
            .build()
            .send(&message)
            .map_err(|_| uncertain())?;
        Ok(())
    }
}
