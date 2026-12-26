use super::*;
use async_imap::{types::Flag, Client};
use futures_util::TryStreamExt;
pub(super) use stagecoach_himalaya::parse_message as parse;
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

#[derive(Default, Serialize, Deserialize)]
struct Cursor {
    uidvalidity: u32,
    known_uids: BTreeMap<u32, Option<MailKey>>,
    flagged: BTreeSet<u32>,
    // Keep identities from the old namespace until the new one is complete,
    // even if backpressure forces us to reconnect midway through the reset.
    #[serde(default)]
    displaced: BTreeSet<MailKey>,
}

pub(super) struct MailFeeder {
    pub cfg: Arc<Config>,
    pub core: Arc<Core>,
    pub sent: bool,
    pub tx: Sender,
}

impl MailFeeder {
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
        let (user, password) = secret(&cfg.secret_file)?;
        let key = format!("watch.imap.{}.{}", cfg.imap_host, folder);
        let (mut session, validity) = timeout(io_timeout, async {
            let mut client = Client::new(stream);
            client.read_response().await?.context("no greeting")?;
            let mut session = client
                .login(user, password)
                .await
                .map_err(|_| anyhow::anyhow!("login refused"))?;
            let mailbox = session
                .examine(stagecoach_himalaya::encode_mailbox(folder)?)
                .await?;
            Ok::<_, anyhow::Error>((
                session,
                mailbox.uid_validity.context("missing UIDVALIDITY")?,
            ))
        })
        .await??;
        let mut cursor = load::<Cursor>(self.core.store(), &key)?;
        let unsolicited = session.unsolicited_responses.clone();
        loop {
            // The next search covers updates already received. Anything later,
            // including during IDLE setup, must trigger another comparison.
            while unsolicited.try_recv().is_ok() {}
            let remote = timeout(io_timeout, session.uid_search("ALL")).await??;
            let flagged = timeout(io_timeout, session.uid_search("FLAGGED")).await??;
            let reset = cursor.uidvalidity != validity;
            let mut next = Cursor {
                uidvalidity: validity,
                flagged: flagged.into_iter().collect(),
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
                let mut missing = vec![];
                for (&uid, k) in &cursor.known_uids {
                    if let Some(k) = k {
                        if remote.contains(&uid) && self.core.store().verdict(k)?.is_none() {
                            missing.push(uid)
                        }
                    }
                }
                for uid in missing {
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
                        next.known_uids.insert(uid, k.clone());
                    } else if !self.sent {
                        if let Some(k) = k {
                            emit(&self.tx, DomainEvent::MailMovedOrDeleted(k.clone())).await?;
                        }
                    }
                }
            }
            // Sent history is evidence, never replay the entire account on first use.
            if self.sent && reset && added.len() > SENT_PAGE_SIZE {
                for uid in added.drain(SENT_PAGE_SIZE..) {
                    next.known_uids.insert(uid, None);
                }
            }
            // For Inbox, peek lightweight headers first so already-judged mail never
            // downloads full bodies and attachments on cold start.
            let mut need_body = Vec::new();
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
                            "(UID FLAGS BODY.PEEK[HEADER.FIELDS (Message-ID Date From Subject)])",
                        ),
                    )
                    .await??;
                    while let Some(row) = timeout(io_timeout, rows.try_next()).await?? {
                        let Some(uid) = row.uid.filter(|u| chunk.contains(u)) else {
                            continue;
                        };
                        let Some(bytes) = row.header().or_else(|| row.body()) else {
                            need_body.push(uid);
                            continue;
                        };
                        if let Ok(peek) = parse(
                            bytes,
                            folder,
                            uid,
                            row.flags().any(|f| f == Flag::Seen),
                            next.flagged.contains(&uid),
                        ) {
                            let mail_key = peek.envelope.key;
                            if self
                                .core
                                .store()
                                .verdict(&mail_key)?
                                .is_some_and(|v| matches!(v.body, VerdictBody::Judged { .. }))
                            {
                                next.known_uids.insert(uid, Some(mail_key));
                                continue;
                            }
                        }
                        need_body.push(uid);
                    }
                }
            }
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
                    let m = parse(
                        bytes,
                        folder,
                        uid,
                        row.flags().any(|f| f == Flag::Seen),
                        next.flagged.contains(&uid),
                    )?;
                    let mail_key = m.envelope.key.clone();
                    let accepted = emit(
                        &self.tx,
                        if self.sent {
                            DomainEvent::SentMailObserved(Box::new(m))
                        } else {
                            DomainEvent::MailArrived(Box::new(m))
                        },
                    )
                    .await;
                    if accepted.is_err() {
                        // A saturated judge queue must not replay every earlier
                        // chunk on reconnect. Never checkpoint the refused UID.
                        save(self.core.store(), &key, &next)?;
                        accepted?;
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
            save(self.core.store(), &key, &next)?;
            cursor = next;
            if cursor.known_uids.len() != remote.len() {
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
            } else if matches!(cmd, "UID SEARCH ALL" | "UID SEARCH FLAGGED") {
                reply = format!("* SEARCH {uid}\r\n");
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
        cfg.mail = Some(stagecoach_himalaya::Config {
            imap_host: "localhost".into(),
            imap_port: 993,
            secret_file: file.path().into(),
            ..Default::default()
        });
        let (tx, mut rx): (Sender, _) = mpsc::channel(8);
        let mut feeder = MailFeeder {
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
                    DomainEvent::MailArrived(m) => {
                        assert!(m.envelope.flagged);
                        format!("new {}", m.envelope.key.0)
                    }
                    DomainEvent::MailMovedOrDeleted(k) => format!("gone {}", k.0),
                    DomainEvent::SentMailObserved(m) => format!("sent {}", m.envelope.key.0),
                    _ => panic!(),
                });
                ack.send(true).unwrap();
            }
            events
        });
        for (sent, uid, wake) in [(false, 1, true), (false, 2, false), (true, 3, false)] {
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
        drop(feeder);
        assert_eq!(
            consumer.await.unwrap(),
            ["new m1@x", "gone m1@x", "new m2@x", "sent m3@x"]
        );
    }
}
