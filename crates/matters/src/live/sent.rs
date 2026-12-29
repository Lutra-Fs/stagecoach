use super::*;

const READ_WAVE_SIZE: usize = 16;

/// Cache successful reads by message key. Only the current page participates in intake.
pub fn read_sent(
    store: &dyn Store,
    backend: &dyn MailBackend,
    dry: bool,
) -> Result<(Vec<Message>, usize)> {
    let (envelopes, mut unreadable) = backend
        .recent_sent(stagecoach_types::SENT_PAGE_SIZE)
        .map_err(fail)?;
    let page: Vec<_> = envelopes
        .into_iter()
        .take(stagecoach_types::SENT_PAGE_SIZE)
        .rev()
        .collect();
    let mut slots: Vec<Option<Message>> = vec![None; page.len()];
    let mut misses = Vec::new();
    for (idx, env) in page.into_iter().enumerate() {
        if let Some(cached) = store.sent_header(&env.key).map_err(fail)? {
            slots[idx] = Some(cached);
        } else {
            misses.push((idx, env));
        }
    }
    for wave in misses.chunks(READ_WAVE_SIZE) {
        let locations: Vec<_> = wave.iter().map(|(_, env)| env.at.clone()).collect();
        let reads = match backend.read_headers_batch(&locations[0].folder, &locations) {
            Ok(rows) => rows.into_iter().map(Ok).collect::<Vec<_>>(),
            Err(stagecoach_types::BackendError::PartialHeaders(rows)) => rows.0,
            Err(stagecoach_types::BackendError::Service(e)) => return Err(e),
            Err(_) => {
                unreadable += wave.len();
                continue;
            }
        };
        if reads.len() != wave.len() {
            return Err("incomplete mail read batch".into());
        }
        let mut to_cache = Vec::new();
        for ((idx, env), result) in wave.iter().zip(reads) {
            let mut message = match result {
                Ok(m) if m.envelope.key == env.key && m.envelope.at == env.at => m,
                Err(stagecoach_types::BackendError::Service(e)) => {
                    if !dry && !to_cache.is_empty() {
                        store.cache_sent_headers(&to_cache).map_err(fail)?;
                    }
                    return Err(e);
                }
                _ => {
                    unreadable += 1;
                    continue;
                }
            };
            message.body_text.clear();
            message.attachments.clear();
            if !dry {
                to_cache.push(message.clone());
            }
            slots[*idx] = Some(message);
        }
        if !dry && !to_cache.is_empty() {
            store.cache_sent_headers(&to_cache).map_err(fail)?;
        }
    }
    Ok((slots.into_iter().flatten().collect(), unreadable))
}
