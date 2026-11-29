use super::*;

/// Cache successful reads by message key. Only the current page participates in intake.
pub fn read_sent(
    store: &dyn Store,
    backend: &dyn MailBackend,
    dry: bool,
) -> Result<(Vec<Message>, usize)> {
    let mut headers = vec![];
    let (envelopes, mut unreadable) = backend
        .recent_sent(stagecoach_types::SENT_PAGE_SIZE)
        .map_err(fail)?;
    for env in envelopes
        .into_iter()
        .take(stagecoach_types::SENT_PAGE_SIZE)
        .rev()
    {
        let header = if let Some(cached) = store.sent_header(&env.key).map_err(fail)? {
            cached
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
                store.cache_sent_header(&message).map_err(fail)?;
            }
            message
        };
        headers.push(header);
    }
    Ok((headers, unreadable))
}
