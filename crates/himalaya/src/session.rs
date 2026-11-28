use crate::{CommandOutput, CommandRunner, ProcessRunner};
use stagecoach_types::BackendError;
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
pub struct SessionRunner {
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

fn transport_error() -> BackendError {
    BackendError::Service("himalaya session ended, stalled or returned interleaved output; reconcile any move before retrying; subsequent calls use one-shot processes".into())
}

impl Session {
    fn start(binary: &Path, globals: &[String]) -> Result<Self, BackendError> {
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
                let result = reader
                    .by_ref()
                    .take(64 * 1024 * 1024 + 1)
                    .read_until(b'\n', &mut line);
                match result {
                    Ok(0) => break,
                    Ok(_) if line.len() <= 64 * 1024 * 1024 && line.ends_with(b"\n") => {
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

    fn run(&mut self, args: &[String], timeout: Duration) -> Result<CommandOutput, BackendError> {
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
        let value: serde_json::Value =
            serde_json::from_slice(&stdout).map_err(|_| transport_error())?;
        if !value.is_object() || self.output.try_recv().is_ok() {
            return Err(transport_error());
        }
        Ok(CommandOutput {
            exit_code: Some(i32::from(value.get("error").is_some())),
            stdout,
            stderr: vec![],
        })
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
impl CommandRunner for SessionRunner {
    fn run(
        &self,
        binary: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<CommandOutput, BackendError> {
        let split = args
            .iter()
            .position(|a| !a.starts_with("--"))
            .ok_or_else(transport_error)?;
        let (globals, command) = args.split_at(split);
        let mut state = self.state.lock().map_err(|_| transport_error())?;
        // Newlines cannot be represented within the line-oriented REPL grammar.
        if state.fallback || args.iter().any(|a| a.contains(['\n', '\r', '\0'])) {
            return ProcessRunner.run(binary, args, timeout);
        }
        if state
            .session
            .as_ref()
            .is_some_and(|s| s.binary != binary || s.globals != globals)
        {
            state.session = None;
        }
        if state.session.is_none() {
            match Session::start(binary, globals) {
                Ok(session) => state.session = Some(session),
                Err(_) => {
                    state.fallback = true;
                    return ProcessRunner.run(binary, args, timeout);
                }
            }
        }
        let result = state.session.as_mut().unwrap().run(command, timeout);
        if result.is_err() {
            state.session = None;
            state.fallback = true;
        }
        result
    }
}
