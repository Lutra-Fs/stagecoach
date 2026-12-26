use std::{io, path::Path, time::Duration};

/// Raw CLI output; callers must never expose private stderr in public errors.
#[derive(Debug)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Transport errors are mapped to sanitized calendar errors by the adapter.
pub trait CommandRunner {
    fn run(&self, binary: &Path, args: &[String], timeout: Duration) -> io::Result<CommandOutput>;
}

#[derive(Default)]
pub struct ProcessRunner;

impl CommandRunner for ProcessRunner {
    fn run(&self, binary: &Path, args: &[String], timeout: Duration) -> io::Result<CommandOutput> {
        stagecoach_process::run_bounded(
            std::process::Command::new(binary).args(args),
            stagecoach_process::OutputMode::Capture,
            timeout,
            |result| {
                let output =
                    result.map_err(|e| io::Error::new(e.kind(), format!("calendula: {e}")))?;
                Ok(CommandOutput {
                    success: output.status.success(),
                    stdout: output.stdout,
                    stderr: output.stderr,
                })
            },
        )
    }
}

#[derive(Clone, Default)]
pub struct SessionRunner(std::sync::Arc<stagecoach_process::JsonSession>);
impl CommandRunner for SessionRunner {
    fn run(&self, binary: &Path, args: &[String], timeout: Duration) -> io::Result<CommandOutput> {
        let mut command = args.iter().skip_while(|a| a.starts_with("--"));
        let family = command.next().map(String::as_str);
        let verb = command.next().map(String::as_str);
        let is_caldav_list = matches!((family, verb), (Some("caldav"), Some("list")));
        if (matches!(family, Some("calendar" | "item" | "event")) || is_caldav_list)
            && !args
                .iter()
                .any(|a| matches!(a.as_str(), "-" | "-i" | "--interactive"))
        {
            let start = std::time::Instant::now();
            let result = self.0.run(binary, args, timeout, 16 * 1024 * 1024);
            let remaining = timeout.saturating_sub(start.elapsed());
            match result {
                Ok(Some((success, stdout)))
                    if success || !is_caldav_list || remaining.is_zero() =>
                {
                    return Ok(CommandOutput {
                        success,
                        stdout,
                        stderr: vec![],
                    })
                }
                Err(e) if !matches!(verb, Some("list" | "read")) || remaining.is_zero() => {
                    return Err(e)
                }
                _ if remaining.is_zero() => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "calendula: timed out",
                    ))
                }
                _ => return ProcessRunner.run(binary, args, remaining),
            }
        }
        ProcessRunner.run(binary, args, timeout)
    }
}
