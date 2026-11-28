use stagecoach_calendula::{CommandRunner, ProcessRunner};
use std::{
    io::ErrorKind,
    path::Path,
    time::{Duration, Instant},
};

fn shell(script: &str, timeout: Duration) -> std::io::Result<stagecoach_calendula::CommandOutput> {
    ProcessRunner.run(Path::new("/bin/sh"), &["-c".into(), script.into()], timeout)
}

#[test]
fn captures_both_streams_and_exit_status() {
    let output = shell(
        "printf result; printf diagnostic >&2; exit 7",
        Duration::from_secs(2),
    )
    .unwrap();
    assert!(!output.success);
    assert_eq!(output.stdout, b"result");
    assert_eq!(output.stderr, b"diagnostic");
}

#[test]
fn stdin_is_closed() {
    let output = shell("cat", Duration::from_secs(2)).unwrap();
    assert!(output.success);
    assert!(output.stdout.is_empty());
}

#[test]
fn arguments_are_not_interpreted_by_a_shell() {
    let arg = "$(exit 1); literal 'quoted' --option";
    let output = ProcessRunner
        .run(
            Path::new("/usr/bin/printf"),
            &["%s".into(), arg.into()],
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(output.success);
    assert_eq!(output.stdout, arg.as_bytes());
}

#[test]
fn missing_binary_is_sanitized() {
    let error = ProcessRunner
        .run(
            Path::new("/nonexistent/private-calendar-name"),
            &[],
            Duration::from_secs(1),
        )
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotFound);
    assert!(!error.to_string().contains("private-calendar-name"));
}

#[test]
fn zero_timeout_does_not_launch() {
    let error = ProcessRunner
        .run(Path::new("/nonexistent"), &[], Duration::ZERO)
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
}

#[test]
fn timeout_includes_inherited_pipes_after_parent_exits() {
    let start = Instant::now();
    let error = shell("sleep 10 & exit 0", Duration::from_millis(100)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn drains_stdout_and_stderr_concurrently() {
    let output = shell(
        "head -c 262144 /dev/zero & head -c 262144 /dev/zero >&2; wait",
        Duration::from_secs(3),
    )
    .unwrap();
    assert!(output.success);
    assert_eq!(output.stdout.len(), 262144);
    assert_eq!(output.stderr.len(), 262144);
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
        assert!(output.success);
        assert_eq!(output.stdout.len() + output.stderr.len(), LIMIT);
        let start = Instant::now();
        let error = shell(
            &format!("head -c {} /dev/zero {redirect}; sleep 10", LIMIT + 1),
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Other);
        assert!(error.to_string().contains("16 MiB"));
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}

#[test]
fn timeout_kills_a_running_command() {
    let start = Instant::now();
    let error = shell("sleep 10", Duration::from_millis(100)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn exit_two_remains_a_command_result() {
    let output = shell("exit 2", Duration::from_secs(2)).unwrap();
    assert!(!output.success);
}
