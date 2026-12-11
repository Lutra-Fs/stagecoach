use stagecoach_himalaya::{CommandOutput, CommandRunner, ProcessRunner};
use stagecoach_types::BackendError;
use std::{
    path::Path,
    time::{Duration, Instant},
};

fn shell(script: &str, timeout: Duration) -> Result<CommandOutput, BackendError> {
    ProcessRunner.run(Path::new("/bin/sh"), &["-c".into(), script.into()], timeout)
}

#[test]
fn stream_cap_accepts_boundary_and_rejects_one_byte_over() {
    const LIMIT: usize = 16 * 1024 * 1024;
    for redirect in ["", ">&2"] {
        let output = shell(
            &format!("head -c {LIMIT} /dev/zero {redirect}"),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(output.exit_code, Some(0));
        assert_eq!(output.stdout.len() + output.stderr.len(), LIMIT);
        let start = Instant::now();
        let result = shell(
            &format!("head -c {} /dev/zero {redirect}; sleep 10", LIMIT + 1),
            Duration::from_secs(5),
        );
        assert!(
            matches!(result, Err(BackendError::Service(ref message)) if message.contains("16 MiB"))
        );
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
#[test]
fn timeout_includes_inherited_pipes_after_parent_exits() {
    let start = Instant::now();
    let result = shell("sleep 10 & exit 0", Duration::from_millis(100));
    assert!(
        matches!(result, Err(BackendError::Service(ref message)) if message.contains("timed out"))
    );
    assert!(start.elapsed() < Duration::from_secs(2));
}
#[test]
fn missing_binary_or_zero_timeout_is_refused_before_spawning() {
    // Both are service failures with a fixed diagnostic; neither reaches exec.
    assert!(matches!(
        ProcessRunner.run(
            Path::new("/nonexistent/stagecoach-test"),
            &[],
            Duration::from_secs(1)
        ),
        Err(BackendError::Service(_))
    ));
    let result = ProcessRunner.run(Path::new("/nonexistent"), &[], Duration::ZERO);
    assert!(
        matches!(result, Err(BackendError::Service(ref message)) if message.contains("positive"))
    );
}
#[test]
fn refused_command_terminates_detached_output_helper() {
    let path = std::env::temp_dir().join(format!(
        "stagecoach-himalaya-refused-{}.pid",
        std::process::id()
    ));
    // Exit 2 is the CLI refusing its command line: an error for the caller, not a
    // service outage, and the helper it already detached must not outlive it.
    let result = ProcessRunner.run(
        Path::new("/bin/sh"),
        &[
            "-c".into(),
            "sleep 30 >/dev/null 2>&1 & printf '%s' \"$!\" > \"$1\"; exit 2".into(),
            "fixture".into(),
            path.to_str().unwrap().into(),
        ],
        Duration::from_secs(2),
    );
    let pid = std::fs::read_to_string(&path)
        .unwrap()
        .parse::<i32>()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    // Clean up the fake helper even if the regression assertion fails.
    struct Helper(i32);
    impl Drop for Helper {
        fn drop(&mut self) {
            unsafe {
                libc::kill(self.0, libc::SIGKILL);
            }
        }
    }
    let _helper = Helper(pid);
    assert!(matches!(result, Err(BackendError::Other(_))));
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
        // Container PID 1 may leave a terminated orphan as a zombie.
        if stat
            .as_ref()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            || stat.as_ref().is_ok_and(|s| {
                s.rsplit_once(')')
                    .is_some_and(|(_, fields)| fields.trim_start().starts_with('Z'))
            })
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "helper survived refused command cleanup"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
