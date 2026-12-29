//! Synthetic loopback IMAP server shared with the CLI integration tests.
use stagecoach_mail::{Config, MailClient};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    thread,
};
#[derive(Default)]
pub struct State {
    pub mail: BTreeMap<u32, (String, String)>,
    pub calls: Vec<String>,
    pub fail_read: bool,
    pub disconnect_once: bool,
    pub reject_search: bool,
    pub omit: bool,
    pub oversized: bool,
    pub large: bool,
    pub no_move: bool,
    pub disconnect_append: bool,
}
pub struct Imap {
    dir: tempfile::TempDir,
    pub config: Config,
    state: Arc<Mutex<State>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for Imap {
    fn drop(&mut self) {
        let _ = TcpStream::connect(("127.0.0.1", self.config.imap_port));
        self.worker.take().unwrap().join().unwrap();
    }
}
impl Imap {
    pub fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let secret_file = dir.path().join("mail.secret");
        std::fs::write(&secret_file, "owner@example.test\nfixture\n").unwrap();
        std::fs::set_permissions(&secret_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = Config {
            imap_host: "127.0.0.1".into(),
            imap_port: listener.local_addr().unwrap().port(),
            secret_file,
            ..Default::default()
        };
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::downgrade(&state);
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                let Some(state) = shared.upgrade() else { break };
                let mut stream = stream.unwrap();
                if stream.write_all(b"* OK ready\r\n").is_err() {
                    break;
                }
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut folder = String::new();
                let mut used = false;
                loop {
                    let mut line = String::new();
                    if !matches!(reader.read_line(&mut line), Ok(1..)) {
                        break;
                    }
                    used = true;
                    let (tag, cmd) = line.trim_end().split_once(' ').unwrap();
                    let mut s = state.lock().unwrap();
                    s.calls.push(cmd.to_owned());
                    if std::mem::take(&mut s.disconnect_once) {
                        break;
                    }
                    if s.reject_search && cmd.starts_with("UID SEARCH HEADER") {
                        stream
                            .write_all(format!("{tag} BAD unsupported\r\n").as_bytes())
                            .unwrap();
                        continue;
                    }
                    let mut out = String::new();
                    if cmd.starts_with("LOGIN ") {
                        assert_eq!(cmd, "LOGIN \"owner@example.test\" \"fixture\"")
                    } else if cmd.starts_with("EXAMINE ") || cmd.starts_with("SELECT ") {
                        folder = cmd.split_once(' ').unwrap().1.trim_matches('"').into();
                        let count = s.mail.values().filter(|(f, _)| f == &folder).count();
                        out = format!("* {count} EXISTS\r\n");
                    } else if cmd.starts_with("UID SEARCH ") {
                        out = "* SEARCH".into();
                        for (id, (f, _)) in &s.mail {
                            let matches = cmd
                                .strip_prefix("UID SEARCH HEADER Message-ID ")
                                .is_none_or(|query| {
                                    s.mail[id].1.lines().any(|line| {
                                        line.to_ascii_lowercase().starts_with("message-id:")
                                            && line.to_ascii_lowercase().contains(
                                                &query.trim_matches('"').to_ascii_lowercase(),
                                            )
                                    })
                                });
                            if f == &folder && matches {
                                out.push_str(&format!(" {id}"))
                            }
                        }
                        out.push_str("\r\n");
                    } else if let Some(args) = cmd.strip_prefix("UID FETCH ") {
                        let headers = args.contains("HEADER");
                        if !args.contains("HEADER.FIELDS") && s.fail_read {
                            break;
                        }

                        for id in args.split_whitespace().next().unwrap().split(',') {
                            let Some((f, raw)) = s.mail.get(&id.parse::<u32>().unwrap()) else {
                                continue;
                            };
                            if f != &folder || s.omit {
                                continue;
                            }
                            if args.contains("RFC822.SIZE") {
                                let size = if s.large { 20_000_000 } else { raw.len() };
                                out.push_str(&format!(
                                    "* {id} FETCH (UID {id} RFC822.SIZE {size})\r\n"
                                ));
                                continue;
                            }
                            if args.contains("BODYSTRUCTURE") {
                                out.push_str(&format!("* {id} FETCH (UID {id} BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"BASE64\" 8 1)(\"APPLICATION\" \"PDF\" NIL NIL NIL \"BASE64\" 19000000 NIL (\"ATTACHMENT\" (\"FILENAME\" \"invoice.pdf\"))) \"MIXED\"))\r\n"));
                                continue;
                            }
                            let section = args
                                .split_once("BODY.PEEK[")
                                .unwrap()
                                .1
                                .strip_suffix("])")
                                .unwrap();
                            let data = if section == "1" {
                                "Ym9keQ==".into()
                            } else if headers {
                                raw.split_once("\r\n\r\n")
                                    .map(|(h, _)| format!("{h}\r\n\r\n"))
                                    .unwrap_or(raw.clone())
                            } else {
                                raw.clone()
                            };
                            let size = if s.oversized { 20_000_000 } else { data.len() };
                            out.push_str(&format!("* {id} FETCH (UID {id} FLAGS (\\Seen) BODY[{section}] {{{size}}}\r\n{data})\r\n"));
                        }
                    } else if cmd == "LIST \"\" \"*\"" {
                        out = "* LIST (\\Noselect) \"/\" Group\r\n".into();
                        for name in [
                            "INBOX", "Archive", "Trash", "Sent", "Drafts", "Finance", "A&-B",
                        ] {
                            out.push_str(&format!("* LIST () \"/\" \"{name}\"\r\n"))
                        }
                    } else if cmd == "CAPABILITY" {
                        out = format!(
                            "* CAPABILITY IMAP4rev1 UIDPLUS{}\r\n",
                            if s.no_move { "" } else { " MOVE" }
                        )
                    } else if cmd.starts_with("UID MOVE ") || cmd.starts_with("UID COPY ") {
                        let mut args = cmd.split_whitespace().skip(2);
                        let ids = args.next().unwrap();
                        let dest = args.next().unwrap().trim_matches('"');
                        for id in ids.split(',') {
                            let item = s.mail.get_mut(&id.parse::<u32>().unwrap()).unwrap();
                            assert_eq!(item.0, folder);
                            item.0 = dest.into();
                        }
                    } else if cmd.starts_with("APPEND ") {
                        let size = cmd
                            .split_whitespace()
                            .last()
                            .unwrap()
                            .trim_matches(['{', '}'])
                            .parse::<usize>()
                            .unwrap();
                        stream.write_all(b"+ ready\r\n").unwrap();
                        let mut buf = vec![0; size + 2];
                        reader.read_exact(&mut buf).unwrap();
                        buf.truncate(size);
                        let next = s.mail.keys().last().copied().unwrap_or(0) + 1;
                        s.mail
                            .insert(next, ("Drafts".into(), String::from_utf8(buf).unwrap()));
                        if s.disconnect_append {
                            break;
                        }
                    } else {
                        assert!(
                            cmd.starts_with("UID STORE ") || cmd.starts_with("UID EXPUNGE "),
                            "{cmd}"
                        )
                    }
                    out.push_str(&format!("{tag} OK done\r\n"));
                    if stream.write_all(out.as_bytes()).is_err() {
                        break;
                    }
                }
                if !used {
                    break;
                }
            }
        });
        Self {
            dir,
            config,
            state,
            worker: Some(worker),
        }
    }
    pub fn path(&self) -> &Path {
        self.dir.path()
    }
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
    pub fn backend(&self) -> MailClient {
        MailClient::new(self.config.clone())
    }
    pub fn add(&self, id: u32, folder: &str, key: &str) {
        let raw = format!(
            "Message-ID: <{key}@example.test>\r\n\
            Date: Sun, 15 Nov 2026 00:00:00 +0000\r\n\
            From: Sender <sender@example.test>\r\n\
            Subject: promotion\r\n\r\nbody"
        );
        self.state().mail.insert(id, (folder.into(), raw));
    }
}
