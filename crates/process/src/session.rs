use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{mpsc, Mutex},
    thread,
    time::{Duration, Instant},
};

/// One serialized REPL per backend. After transport failure, subsequent calls use
/// one-shot processes; the failed operation itself is never replayed.
#[derive(Default)]
pub struct JsonSession {
    state: Mutex<State>,
}
#[derive(Default)]
struct State {
    session: Option<Session>,
    fallback: bool,
}
struct Session {
    child: Child,
    binary: PathBuf,
    globals: Vec<String>,
    input: mpsc::Sender<String>,
    written: mpsc::Receiver<std::io::Result<()>>,
    output: mpsc::Receiver<std::io::Result<Vec<u8>>>,
}

fn transport_error() -> std::io::Error {
    std::io::Error::other(
        "CLI session ended, stalled or returned invalid output; inspect state before retrying",
    )
}

impl Session {
    fn start(binary: &Path, globals: &[String], limit: u64) -> Result<Self, std::io::Error> {
        let mut child = Command::new(binary)
            .args(globals)
            .arg("repl")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|_| transport_error())?;
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let (input, lines) = mpsc::channel::<String>();
        let (sent, written) = mpsc::channel();
        thread::spawn(move || {
            for line in lines {
                let result = stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush());
                let failed = result.is_err();
                if sent.send(result).is_err() || failed {
                    break;
                }
            }
        });
        let (send, output) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                // Refuse runaway output without allocating indefinitely.
                let result = reader.by_ref().take(limit + 1).read_until(b'\n', &mut line);
                match result {
                    Ok(0) => break,
                    Ok(_) if line.len() as u64 <= limit && line.ends_with(b"\n") => {
                        if send.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    _ => {
                        let _ = send.send(Err(std::io::Error::other("invalid REPL framing")));
                        break;
                    }
                }
            }
        });
        thread::spawn(move || {
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
        Ok(Self {
            child,
            binary: binary.into(),
            globals: globals.into(),
            input,
            written,
            output,
        })
    }

    fn run(&mut self, args: &[String], timeout: Duration) -> std::io::Result<(bool, Vec<u8>)> {
        if self
            .child
            .try_wait()
            .map_err(|_| transport_error())?
            .is_some()
            || !matches!(self.output.try_recv(), Err(mpsc::TryRecvError::Empty))
        {
            return Err(transport_error());
        }
        let start = Instant::now();
        // The REPL tokenizes shell words but never invokes a shell.
        let line = args
            .iter()
            .map(|s| format!("'{}'", s.replace('\'', "'\\''")))
            .collect::<Vec<_>>()
            .join(" ")
            + "\n";
        self.input.send(line).map_err(|_| transport_error())?;
        self.written
            .recv_timeout(timeout)
            .map_err(|_| transport_error())?
            .map_err(|_| transport_error())?;
        let stdout = self
            .output
            .recv_timeout(timeout.saturating_sub(start.elapsed()))
            .map_err(|_| transport_error())?
            .map_err(|_| transport_error())?;
        #[derive(serde::Deserialize)]
        struct Status {
            #[serde(default, deserialize_with = "present")]
            error: bool,
        }
        fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
            <serde::de::IgnoredAny as serde::Deserialize>::deserialize(d).map(|_| true)
        }
        if stdout.iter().find(|c| !c.is_ascii_whitespace()) != Some(&b'{') {
            return Err(transport_error());
        }
        let status: Status = serde_json::from_slice(&stdout).map_err(|_| transport_error())?;
        if self.output.try_recv().is_ok() {
            return Err(transport_error());
        }
        Ok((!status.error, stdout))
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl JsonSession {
    /// None selects one-shot before submission. An error after submission is final.
    pub fn run(
        &self,
        binary: &Path,
        args: &[String],
        timeout: Duration,
        limit: u64,
    ) -> std::io::Result<Option<(bool, Vec<u8>)>> {
        let split = args
            .iter()
            .position(|a| !a.starts_with("--"))
            .ok_or_else(transport_error)?;
        let (globals, command) = args.split_at(split);
        let mut state = self.state.lock().map_err(|_| transport_error())?;
        if state.fallback || args.iter().any(|a| a.contains(['\n', '\r', '\0'])) {
            return Ok(None);
        }
        if state
            .session
            .as_ref()
            .is_some_and(|s| s.binary != binary || s.globals != globals)
        {
            state.session = None;
        }
        if state.session.is_none() {
            match Session::start(binary, globals, limit) {
                Ok(session) => state.session = Some(session),
                Err(_) => {
                    state.fallback = true;
                    return Ok(None);
                }
            }
        }
        let result = state.session.as_mut().unwrap().run(command, timeout);
        if result.is_err() {
            state.session = None;
            state.fallback = true;
        }
        result.map(Some)
    }
}
