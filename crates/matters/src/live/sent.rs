use super::*;

/// Cache successful reads by message key. Only the current page participates in intake.
pub fn read_sent(
    store: &dyn Store,
    backend: &dyn MailBackend,
    dry: bool,
) -> Result<(Vec<Message>, usize)> {
    let mut headers = vec![];
    let (envelopes, mut unreadable) = backend.recent_sent(60).map_err(fail)?;
    for env in envelopes.into_iter().take(60).rev() {
        let key = format!("matters.sent.header.{}", env.key.0);
        let header = if let Some(raw) = store.get_setting(&key).map_err(fail)? {
            serde_json::from_str(&raw).map_err(fail)?
        } else {
            let mut message = match backend.read(&env.at) {
                Ok(m) if m.envelope.key == env.key && m.envelope.at == env.at => m,
                Err(stagecoach_types::BackendError::Service(e)) => return Err(e),
                _ => {
                    unreadable += 1;
                    continue;
                }
            };
            message.body_text.clear();
            message.attachments.clear();
            if !dry {
                store
                    .put_setting(&key, &serde_json::to_string(&message).map_err(fail)?)
                    .map_err(fail)?;
            }
            message
        };
        headers.push(header);
    }
    Ok((headers, unreadable))
}
