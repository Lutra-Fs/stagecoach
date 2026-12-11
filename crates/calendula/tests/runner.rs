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
fn captures_streams_and_exit_status_passes_arguments_literally_and_closes_stdin() {
    // Exit 7 keeps both streams; exit 2 is still a command result for the caller to
    // classify, never an error of the runner (no Himalaya-style exit-2 mapping here).
    for (script, success) in [
        ("printf result; printf diagnostic >&2; exit 7", false),
        ("exit 2", false),
        ("cat", true),
    ] {
        let output = shell(script, Duration::from_secs(2)).unwrap();
        assert_eq!(output.success, success, "{script}");
        match script {
            s if s.starts_with("printf") => {
                assert_eq!(output.stdout, b"result");
                assert_eq!(output.stderr, b"diagnostic");
            }
            // `cat` sees EOF at once: stdin is closed, nothing is inherited.
            "cat" => assert!(output.stdout.is_empty()),
            _ => {}
        }
    }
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
fn invalid_launches_are_refused_before_spawning() {
    // A missing binary is a sanitized NotFound; a zero timeout is invalid input. Neither
    // reaches exec, and the private path never surfaces in the error.
    let error = ProcessRunner
        .run(
            Path::new("/nonexistent/private-calendar-name"),
            &[],
            Duration::from_secs(1),
        )
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotFound);
    assert!(!error.to_string().contains("private-calendar-name"));
    let error = ProcessRunner
        .run(Path::new("/nonexistent"), &[], Duration::ZERO)
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
}
#[test]
fn the_deadline_covers_a_running_parent_and_the_pipes_a_dead_parent_left_behind() {
    for script in ["sleep 10", "sleep 10 & exit 0"] {
        let start = Instant::now();
        let error = shell(script, Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut, "{script}");
        assert!(start.elapsed() < Duration::from_secs(3), "{script}");
    }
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
