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
