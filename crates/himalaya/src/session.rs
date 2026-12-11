use crate::{CommandOutput, CommandRunner, ProcessRunner};
use stagecoach_types::BackendError;
use std::{path::Path, time::Duration};
#[derive(Clone, Default)]
pub struct SessionRunner(std::sync::Arc<stagecoach_process::JsonSession>);

impl CommandRunner for SessionRunner {
    fn run(
        &self,
        binary: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<CommandOutput, BackendError> {
        match self
            .0
            .run(binary, args, timeout, 64 * 1024 * 1024)
            .map_err(|e| BackendError::Service(e.to_string()))?
        {
            Some((success, stdout)) => Ok(CommandOutput {
                exit_code: Some(i32::from(!success)),
                stdout,
                stderr: vec![],
            }),
            None => ProcessRunner.run(binary, args, timeout),
        }
    }
}
