//! Shared bounded transport for synchronous external commands.
use std::{
    io::{self, Read},
    os::unix::process::CommandExt,
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const MAX_STREAM_BYTES: u64 = 16 * 1024 * 1024;

/// Choose whether callers need bounded captured output or deliberately discard it.
#[derive(Clone, Copy)]
pub enum OutputMode {
    Capture,
    Discard,
}

/// Run a command with bounded output and a deadline. An error from the adapter
/// also terminates the process group, including helpers with detached pipes.
pub fn run_bounded<T, E>(
    command: &mut Command,
    mode: OutputMode,
    timeout: Duration,
    finish: impl FnOnce(io::Result<Output>) -> Result<T, E>,
) -> Result<T, E> {
    if timeout.is_zero() {
        return finish(Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "command timeout must be positive",
        )));
    }
    let start = Instant::now();
    let stream = || match mode {
        OutputMode::Capture => Stdio::piped(),
        OutputMode::Discard => Stdio::null(),
    };
    let child = command
        .stdin(Stdio::null())
        .stdout(stream())
        .stderr(stream())
        .process_group(0)
        .spawn()
        .map_err(|e| {
            io::Error::new(
                e.kind(),
                "cannot start command; check binary path and permissions",
            )
        });
    let mut child = match child {
        Ok(child) => child,
        Err(error) => return finish(Err(error)),
    };
    let pid = child.id() as i32;
    let (tx, rx) = mpsc::channel();
    let readers: [Option<Box<dyn Read + Send>>; 2] = [
        child
            .stdout
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    ];
    let mut streams = [None, None];
    let mut handles = Vec::new();
    for (index, reader) in readers.into_iter().enumerate() {
        let Some(reader) = reader else {
            streams[index] = Some(Vec::new());
            continue;
        };
        let tx = tx.clone();
        handles.push(thread::spawn(move || {
            let mut bytes = Vec::new();
            let result = reader
                .take(MAX_STREAM_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| {
                    io::Error::other("cannot read command output; inspect state before retrying")
                })
                .and_then(|_| {
                    if bytes.len() as u64 > MAX_STREAM_BYTES {
                        Err(io::Error::other(
                            "command output exceeds 16 MiB; narrow the request",
                        ))
                    } else {
                        Ok(bytes)
                    }
                });
            let _ = tx.send((index, result));
        }));
    }
    drop(tx);
    let result = 'wait: loop {
        for (index, result) in rx.try_iter() {
            match result {
                Ok(bytes) => streams[index] = Some(bytes),
                Err(error) => break 'wait Err(error),
            }
        }
        match child.try_wait() {
            Ok(Some(status)) if streams.iter().all(Option::is_some) => {
                break Ok(Output {
                    status,
                    stdout: streams[0].take().unwrap(),
                    stderr: streams[1].take().unwrap(),
                });
            }
            Err(_) => {
                break Err(io::Error::other(
                    "cannot wait for command; inspect state before retrying",
                ))
            }
            _ => {}
        }
        if start.elapsed() >= timeout {
            break Err(io::Error::new(io::ErrorKind::TimedOut,
                    "command timed out; inspect state before retrying because a write may have completed"));
        }
        thread::sleep(Duration::from_millis(5));
    };
    let result = finish(result);
    if result.is_err() {
        // Credential helpers can inherit pipes; kill the entire owned process group.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    // Readers may belong to escaped descendants; do not block past the deadline joining them.
    for handle in handles {
        if handle.is_finished() {
            let _ = handle.join();
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_literal_arguments_and_explicit_environment() {
        let output = run_bounded(
            Command::new("sh")
                .args([
                    "-c",
                    "printf '%s' \"$PROCESS_FIXTURE:$1\"",
                    "fixture",
                    "$(false)",
                ])
                .env("PROCESS_FIXTURE", "value"),
            OutputMode::Capture,
            Duration::from_secs(2),
            |output| output,
        )
        .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"value:$(false)");
    }

    #[test]
    fn discarded_output_has_no_capture_limit() {
        let output = run_bounded(
            Command::new("sh").args([
                "-c",
                "head -c 18000000 /dev/zero; head -c 18000000 /dev/zero >&2",
            ]),
            OutputMode::Discard,
            Duration::from_secs(3),
            |output| output,
        )
        .unwrap();
        assert!(output.status.success());
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
    }
}

mod session;
pub use session::JsonSession;
