use stagecoach_types::BackendError;
use std::{path::Path, time::Duration};

#[path = "subprocess.rs"]
mod subprocess;

pub struct CommandOutput {
    /// Process exit code, or the corresponding command status for a REPL reply.
    /// A process terminated by a signal has no exit code.
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub trait CommandRunner {
    fn run(
        &self,
        binary: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<CommandOutput, BackendError>;
}

#[derive(Default)]
pub struct ProcessRunner;

impl CommandRunner for ProcessRunner {
    fn run(
        &self,
        binary: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<CommandOutput, BackendError> {
        subprocess::run_bounded(binary, args, timeout, |result| {
            let output = result.map_err(|e| BackendError::Service(format!("himalaya: {e}")))?;
            if output.status.code() == Some(2) {
                return Err(BackendError::Other("himalaya refused the command line; install the documented version and check configuration".into()));
            }
            Ok(CommandOutput {
                exit_code: output.status.code(),
                stdout: output.stdout,
                stderr: output.stderr,
            })
        })
    }
}
