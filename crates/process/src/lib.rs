//! Shared one-shot transport for the mail and calendar CLI adapters.
use std::{
    io::{self, Read},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const MAX_STREAM_BYTES: u64 = 16 * 1024 * 1024;

/// Run a command with bounded output and a deadline. An error from the adapter
/// also terminates the process group, including helpers with detached pipes.
pub fn run_bounded<T, E>(
    binary: &Path,
    args: &[String],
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
    let child = Command::new(binary)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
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
    let readers: Vec<Box<dyn Read + Send>> = vec![
        Box::new(child.stdout.take().unwrap()),
        Box::new(child.stderr.take().unwrap()),
    ];
    let mut handles = Vec::new();
    for (index, reader) in readers.into_iter().enumerate() {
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
    let mut streams = [None, None];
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
