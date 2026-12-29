use super::*;
use async_imap::{types::Flag, Client};
use futures_util::TryStreamExt;
pub(super) use stagecoach_mail::parse_message as parse;
use std::collections::{BTreeMap, BTreeSet};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::{
    rustls::{pki_types::ServerName, ClientConfig, RootCertStore},
    TlsConnector,
};

#[derive(Default, Serialize, Deserialize, Clone, PartialEq, Eq)]
struct Cursor {
    uidvalidity: u32,
    #[serde(default)]
    last_uid: u32,
    #[serde(default)]
    unseen: BTreeSet<u32>,
    known_uids: BTreeMap<u32, Option<MailKey>>,
    flagged: BTreeSet<u32>,
    // Keep identities from the old namespace until the new one is complete,
    // even if backpressure forces us to reconnect midway through the reset.
    #[serde(default)]
    displaced: BTreeSet<MailKey>,
}

/// Files, SQLite and MIME parsing run off the runtime's two worker threads; only the IMAP
/// stream is driven from them.
async fn offload<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    spawn_blocking(f)
        .await
        .map_err(|_| anyhow::anyhow!("watch worker stopped"))?
}

/// One fetched row, copied out of the stream so a blocking worker can parse it.
struct Fetched {
    uid: u32,
    bytes: Vec<u8>,
    seen: bool,
    flagged: bool,
}

/// Header peeks of one chunk: mail whose verdict is already final is known at once, the
/// rest need their bodies. One blocking hop answers a whole chunk.
#[derive(Default)]
struct Peeks {
    judged: Vec<(u32, MailKey)>,
    need_body: Vec<u32>,
}

fn peeked(store: &dyn Store, folder: &str, fetched: Vec<Fetched>) -> Result<Peeks> {
    let mut peeks = Peeks::default();
    for row in fetched {
        let Ok(peek) = parse(&row.bytes, folder, row.uid, row.seen, row.flagged) else {
            peeks.need_body.push(row.uid);
            continue;
        };
        if store
            .verdict(&peek.envelope.key)?
            .is_some_and(|v| matches!(v.body, VerdictBody::Judged { .. }))
        {
            peeks.judged.push((row.uid, peek.envelope.key));
        } else {
            peeks.need_body.push(row.uid);
        }
    }
    Ok(peeks)
}

pub(super) struct MailFeeder {
    pub cfg: Arc<Config>,
    pub core: Arc<Core>,
    pub sent: bool,
    pub tx: Sender,
    pub judge: mpsc::Sender<Box<Message>>,
}

impl MailFeeder {
    async fn load_cursor(&self, key: &str) -> Result<Cursor> {
        let core = self.core.clone();
        let key = key.to_owned();
        offload(move || load::<Cursor>(core.store(), &key)).await
    }
    async fn save_cursor(&self, key: &str, cursor: &Cursor) -> Result<()> {
        let core = self.core.clone();
        let key = key.to_owned();
        let cursor = cursor.clone();
        offload(move || save(core.store(), &key, &cursor)).await
    }
    /// Uids whose mail was accepted into the queue but never published, for restart recovery.
    async fn unjudged(&self, known: Vec<(u32, MailKey)>) -> Result<Vec<u32>> {
        let core = self.core.clone();
        offload(move || {
            let mut missing = Vec::new();
            for (uid, key) in known {
                if core.store().verdict(&key)?.is_none() {
                    missing.push(uid)
                }
            }
            Ok(missing)
        })
        .await
    }
    pub async fn run(self) {
        let cfg = self.cfg.mail.as_ref().unwrap();
        let io_timeout = Duration::from_secs(cfg.timeout_seconds);
        let tls = TlsConnector::from(Arc::new(
            ClientConfig::builder()
                .with_root_certificates(RootCertStore::from_iter(
                    webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
                ))
                .with_no_client_auth(),
        ));
        let mut delay = 1;
        let mut recovering = true;
        loop {
            let start = tokio::time::Instant::now();
            let connect = async {
                let socket = TcpStream::connect((cfg.imap_host.as_str(), cfg.imap_port)).await?;
                tls.connect(ServerName::try_from(cfg.imap_host.clone()).unwrap(), socket)
                    .await
            };
            if let Ok(Ok(stream)) = timeout(io_timeout, connect).await {
                let _ = self.session(stream, &mut recovering).await;
            }
            if start.elapsed() > io_timeout {
                delay = 1
            }
            eprintln!("watch: IMAP disconnected, retrying");
            tokio::time::sleep(Duration::from_millis(
                delay * 1000 + rand::random::<u64>() % 1000,
            ))
            .await;
            delay = (delay * 2).min(300);
        }
    }
    async fn session<T: AsyncRead + AsyncWrite + Unpin + std::fmt::Debug + Send>(
        &self,
        stream: T,
        recovering: &mut bool,
    ) -> Result<()> {
        let cfg = self.cfg.mail.as_ref().unwrap();
        let io_timeout = Duration::from_secs(cfg.timeout_seconds);
        let folder = if self.sent { cfg.sent.as_str() } else { INBOX };
        let secret_file = cfg.secret_file.clone();
        let (user, password) = offload(move || Ok(secret(&secret_file)?)).await?;
        let key = format!("watch.imap.{}.{}", cfg.imap_host, folder);
        let (mut session, validity) = timeout(io_timeout, async {
            let mut client = Client::new(stream);
            client.read_response().await?.context("no greeting")?;
            let mut session = client
                .login(user, password)
                .await
                .map_err(|_| anyhow::anyhow!("login refused"))?;
            let mailbox = session
                .examine(stagecoach_mail::encode_mailbox(folder)?)
                .await?;
            Ok::<_, anyhow::Error>((
                session,
                mailbox.uid_validity.context("missing UIDVALIDITY")?,
            ))
        })
        .await??;
        let mut cursor = self.load_cursor(&key).await?;
        let unsolicited = session.unsolicited_responses.clone();
        loop {
            // The next search covers updates already received. Anything later,
            // including during IDLE setup, must trigger another comparison.
            while unsolicited.try_recv().is_ok() {}
            let reset = cursor.uidvalidity != validity;
            let last_uid = if self.sent && !reset {
                cursor.last_uid.max(
                    cursor
                        .known_uids
                        .keys()
                        .next_back()
                        .copied()
                        .unwrap_or_default(),
                )
            } else {
                0
            };
            let criteria = if self.sent {
                format!("UID {}:*", last_uid.saturating_add(1))
            } else {
                "ALL".into()
            };
            let mut remote = timeout(io_timeout, session.uid_search(criteria)).await??;
            // IMAP ranges are symmetric: n:* can include the last UID below n.
            if self.sent {
                remote.retain(|uid| *uid > last_uid);
            }
            let unseen = if self.sent {
                BTreeSet::new()
            } else {
                timeout(io_timeout, session.uid_search("UNSEEN"))
                    .await??
                    .into_iter()
                    .collect()
            };
            // Sent is evidence, never filed: no FLAGGED search there.
            let flagged = if self.sent {
                BTreeSet::new()
            } else {
                timeout(io_timeout, session.uid_search("FLAGGED"))
                    .await??
                    .into_iter()
                    .collect()
            };

            // The cursor is written back only when it no longer matches its saved form.
            let saved = cursor.clone();
            let mut next = Cursor {
                uidvalidity: validity,
                unseen,
                last_uid,
                flagged,
                ..Default::default()
            };
            next.displaced = std::mem::take(&mut cursor.displaced);
            if reset && !self.sent {
                next.displaced
                    .extend(cursor.known_uids.values().flatten().cloned());
            }
            // Classification is asynchronous. On daemon restart, recover mail
            // that was accepted into the queue but never published.
            if *recovering && !self.sent && !reset {
                let known: Vec<_> = cursor
                    .known_uids
                    .iter()
                    .filter_map(|(&uid, key)| {
                        key.as_ref()
                            .filter(|_| remote.contains(&uid))
                            .map(|key| (uid, key.clone()))
                    })
                    .collect();
                for uid in self.unjudged(known).await? {
                    cursor.known_uids.remove(&uid);
                }
            }
            *recovering = false;
            let mut added: Vec<_> = remote
                .iter()
                .copied()
                .filter(|u| reset || !cursor.known_uids.contains_key(u))
                .collect();
            added.sort_unstable_by(|a, b| b.cmp(a));
            if !reset {
                for (&uid, k) in &cursor.known_uids {
                    if remote.contains(&uid) {
                        if let Some(key) = k {
                            if (cursor.unseen.contains(&uid) && !next.unseen.contains(&uid))
                                || (cursor.flagged.contains(&uid) && !next.flagged.contains(&uid))
                            {
                                emit(&self.tx, DomainEvent::MailFlagsChanged(key.clone())).await?;
                            }
                        }
                        next.known_uids.insert(uid, k.clone());
                    } else if !self.sent {
                        if let Some(k) = k {
                            emit(&self.tx, DomainEvent::MailMovedOrDeleted(k.clone())).await?;
                        }
                    }
                }
            }
            // Sent history is evidence, never replay the entire account on first use.
            if self.sent && reset {
                added.truncate(SENT_PAGE_SIZE);
            }
            let expected = if self.sent { added.len() } else { remote.len() };
            // For Inbox, peek lightweight headers first so already-judged mail never
            // downloads full bodies and attachments on cold start.
            let mut need_body = Vec::new();
            let mut large = BTreeSet::new();
            if self.sent {
                need_body = added;
            } else {
                for chunk in added.chunks(64) {
                    let ids = chunk
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(",");
                    let mut rows = timeout(
                        io_timeout,
                        session.uid_fetch(
                            ids,
                            "(UID FLAGS RFC822.SIZE BODY.PEEK[HEADER.FIELDS (Message-ID Date From Subject)])",
                        ),
                    )
                    .await??;
                    let mut fetched = Vec::new();
                    while let Some(row) = timeout(io_timeout, rows.try_next()).await?? {
                        let Some(uid) = row.uid.filter(|u| chunk.contains(u)) else {
                            continue;
                        };
                        if row
                            .size
                            .is_some_and(|n| n as usize > stagecoach_mail::MAX_MESSAGE)
                        {
                            large.insert(uid);
                        }
                        let Some(bytes) = row.header().or_else(|| row.body()) else {
                            need_body.push(uid);
                            continue;
                        };
                        fetched.push(Fetched {
                            uid,
                            bytes: bytes.to_vec(),
                            seen: row.flags().any(|f| f == Flag::Seen),
                            flagged: next.flagged.contains(&uid),
                        });
                    }
                    // One blocking hop answers every peek of the chunk.
                    let at = folder.to_owned();
                    let peeks = if fetched.is_empty() {
                        Peeks::default()
                    } else {
                        let core = self.core.clone();
                        offload(move || peeked(core.store(), &at, fetched)).await?
                    };
                    need_body.extend(peeks.need_body);
                    for (uid, mail_key) in peeks.judged {
                        next.known_uids.insert(uid, Some(mail_key));
                    }
                }
            }
            for &uid in need_body.iter().filter(|uid| large.contains(uid)) {
                let config = cfg.clone();
                let m = offload(move || {
                    Ok(stagecoach_mail::MailClient::new(config).read(&Location {
                        folder: INBOX.into(),
                        id: uid.to_string(),
                    })?)
                })
                .await?;
                next.known_uids.insert(uid, Some(m.envelope.key.clone()));
                self.judge
                    .send(Box::new(m))
                    .await
                    .map_err(|_| anyhow::anyhow!("judge stopped"))?;
            }
            need_body.retain(|uid| !large.contains(uid));
            for chunk in need_body.chunks(16) {
                let ids = chunk
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                let query = if self.sent {
                    "(UID FLAGS BODY.PEEK[HEADER])"
                } else {
                    "(UID FLAGS BODY.PEEK[])"
                };
                let mut rows = timeout(io_timeout, session.uid_fetch(ids, query)).await??;
                while let Some(row) = timeout(io_timeout, rows.try_next()).await?? {
                    let Some(uid) = row.uid.filter(|u| chunk.contains(u)) else {
                        continue;
                    };
                    let Some(bytes) = row.body().or_else(|| row.header()) else {
                        continue;
                    };
                    let fetched = Fetched {
                        uid,
                        bytes: bytes.to_vec(),
                        seen: row.flags().any(|f| f == Flag::Seen),
                        flagged: next.flagged.contains(&uid),
                    };
                    let at = folder.to_owned();
                    let m = offload(move || {
                        Ok(parse(
                            &fetched.bytes,
                            &at,
                            fetched.uid,
                            fetched.seen,
                            fetched.flagged,
                        )?)
                    })
                    .await?;
                    let mail_key = m.envelope.key.clone();
                    if self.sent {
                        emit(&self.tx, DomainEvent::SentMailObserved(Box::new(m))).await?;
                    } else {
                        self.judge
                            .send(Box::new(m))
                            .await
                            .map_err(|_| anyhow::anyhow!("judge stopped"))?;
                    }
                    next.known_uids.insert(uid, Some(mail_key));
                }
            }
            if !next.displaced.is_empty() && next.known_uids.len() == remote.len() {
                let present: BTreeSet<_> = next.known_uids.values().flatten().collect();
                for gone in next.displaced.iter().filter(|k| !present.contains(k)) {
                    emit(&self.tx, DomainEvent::MailMovedOrDeleted(gone.clone())).await?;
                }
                next.displaced.clear();
            }
            let complete = next.known_uids.len() == expected;
            if self.sent {
                if complete {
                    next.last_uid = remote.iter().copied().max().unwrap_or(last_uid);
                }
                next.known_uids.clear();
            }
            // Every IDLE timeout without a mailbox change lands here with the same cursor.
            if (!self.sent || complete) && next != saved {
                self.save_cursor(&key, &next).await?;
            }
            if !self.sent || complete {
                cursor = next;
            }
            if !complete {
                // A UID vanished during FETCH. A new search disambiguates it.
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            let mut idle = session.idle();
            timeout(io_timeout, idle.init()).await??;
            {
                let (wait, _interrupt) = idle.wait_with_timeout(Duration::from_secs(720));
                tokio::select! {
                    result=wait=>{result?;},
                    _=unsolicited.recv()=>{}
                }
            }
            session = timeout(io_timeout, idle.done()).await??;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::tests::{config, credentials};
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };
    #[test]
    fn mime_inline_image_is_not_an_unread_attachment() {
        let m=parse(b"From: Example <a@example.test>\r\nMessage-ID: <id@example.test>\r\nReferences: <a@x> <b@x>\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\ncheck\r\n--b\r\nContent-Type: image/png\r\nContent-Disposition: inline; filename=logo.png\r\n\r\nimage\r\n--b--\r\n",INBOX,1,false,false).unwrap();
        assert_eq!(m.envelope.key.0, "id@example.test");
        assert_eq!(m.references.len(), 2);
        assert!(m.body_text.contains("check"));
        assert!(!m.has_unread_attachments());
    }
    async fn stub(listener: TcpListener, sent: bool, uid: u32, wake: bool) {
        let (socket, _) = listener.accept().await.unwrap();
        let (r, mut w) = socket.into_split();
        let mut lines = BufReader::new(r).lines();
        w.write_all(b"* OK ready\r\n").await.unwrap();
        let mut idle = String::new();
        let mut woke = false;
        while let Some(line) = lines.next_line().await.unwrap() {
            if line == "DONE" {
                w.write_all(format!("{idle} OK done\r\n").as_bytes())
                    .await
                    .unwrap();
                woke = true;
                continue;
            }
            let (tag, cmd) = line.split_once(' ').unwrap();
            let mut reply = String::new();
            if cmd.starts_with("LOGIN ") {
            } else if cmd.starts_with("EXAMINE ") {
                reply = "* 1 EXISTS\r\n* OK [UIDVALIDITY 42] stable\r\n".into();
            } else if cmd == "UID SEARCH ALL"
                || cmd == "UID SEARCH FLAGGED"
                || cmd == "UID SEARCH UNSEEN"
                || cmd.starts_with("UID SEARCH UID ")
            {
                // Sent is evidence, never filed: its feeder must not ask for flags.
                assert!(
                    cmd.starts_with("UID SEARCH UID ") || !sent,
                    "FLAGGED search on Sent"
                );
                if sent {
                    assert_eq!(
                        cmd,
                        if woke {
                            "UID SEARCH UID 4:*"
                        } else {
                            "UID SEARCH UID 1:*"
                        }
                    );
                }
                reply = if woke && !sent && cmd != "UID SEARCH ALL" {
                    "* SEARCH\r\n".into()
                } else {
                    format!("* SEARCH {uid}\r\n")
                };
            } else if cmd.starts_with("UID FETCH ") {
                assert!(!woke && cmd.contains("BODY.PEEK["));
                let data = format!("Message-ID: <m{uid}@x>\r\nSubject: Check\r\n\r\n");
                let part = if sent || cmd.contains("HEADER") {
                    "HEADER"
                } else {
                    ""
                };
                reply = format!(
                    "* 1 FETCH (UID {uid} FLAGS (\\Flagged) BODY[{part}] {{{}}}\r\n{data})\r\n",
                    data.len()
                );
            } else if cmd == "IDLE" {
                w.write_all(b"+ idling\r\n").await.unwrap();
                if !wake || woke {
                    return;
                }
                idle = tag.into();
                w.write_all(b"* 1 EXISTS\r\n").await.unwrap();
                continue;
            } else {
                panic!("unexpected command")
            }
            reply.push_str(&format!("{tag} OK complete\r\n"));
            w.write_all(reply.as_bytes()).await.unwrap();
        }
    }
    #[tokio::test]
    async fn idle_disconnect_then_catch_up_by_uid() {
        let file = credentials();
        let mut cfg = config();
        cfg.mail = Some(stagecoach_mail::Config {
            imap_host: "localhost".into(),
            imap_port: 993,
            secret_file: file.path().into(),
            ..Default::default()
        });
        let (tx, mut rx): (Sender, _) = mpsc::channel(8);
        let (judge, mut judged) = mpsc::channel(32);
        let mut feeder = MailFeeder {
            judge,
            cfg: Arc::new(cfg),
            core: Arc::new(Core::new(
                stagecoach_journal::testing::FakeMail::default(),
                stagecoach_store::SqliteStore::in_memory().unwrap(),
                vec![],
            )),
            sent: false,
            tx,
        };
        let consumer = tokio::spawn(async move {
            let mut events = vec![];
            while let Some((e, ack)) = rx.recv().await {
                events.push(match e {
                    DomainEvent::MailFlagsChanged(k) => format!("flags {}", k.0),
                    DomainEvent::MailMovedOrDeleted(k) => format!("gone {}", k.0),
                    DomainEvent::SentMailObserved(m) => format!("sent {}", m.envelope.key.0),
                    _ => panic!(),
                });
                ack.send(true).unwrap();
            }
            events
        });
        for (sent, uid, wake) in [(false, 1, true), (false, 2, false), (true, 3, true)] {
            feeder.sent = sent;
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(stub(listener, sent, uid, wake));
            let stream = TcpStream::connect(addr).await.unwrap();
            assert!(
                timeout(Duration::from_secs(5), feeder.session(stream, &mut false))
                    .await
                    .unwrap()
                    .is_err()
            );
            server.await.unwrap();
        }
        let first = judged.recv().await.unwrap();
        assert!(first.envelope.flagged);
        assert_eq!(first.envelope.key.0, "m1@x");
        assert_eq!(judged.recv().await.unwrap().envelope.key.0, "m2@x");
        let cursor = feeder
            .load_cursor("watch.imap.localhost.Sent")
            .await
            .unwrap();
        assert_eq!(cursor.last_uid, 3);
        assert!(cursor.known_uids.is_empty());
        drop(feeder);
        assert_eq!(
            consumer.await.unwrap(),
            ["flags m1@x", "gone m1@x", "sent m3@x"]
        );
    }
}
