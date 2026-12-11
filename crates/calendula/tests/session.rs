use stagecoach_calendula::{CommandRunner, SessionRunner};
use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

#[test]
fn unified_commands_share_session_and_submitted_write_is_never_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("fixture");
    fs::write(
        &binary,
        r#"#!/bin/sh
case "$*" in
  *repl) n=0
    while read -r line; do
      case "$line" in
        *delete*) echo write >> "$0.calls"; exit 1 ;;
      esac
      n=$((n+1)); echo "{\"n\":$n}"
    done ;;
  *) echo "$*" >> "$0.calls"; echo '{"fallback":true}' ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let runner = SessionRunner::default();
    let call = |s: &str| {
        runner
            .run(
                &binary,
                &s.split_whitespace().map(String::from).collect::<Vec<_>>(),
                Duration::from_secs(3),
            )
            .map(|r| serde_json::from_slice::<serde_json::Value>(&r.stdout).unwrap())
    };
    assert_eq!(call("calendar list").unwrap()["n"], 1);
    assert_eq!(call("caldav list").unwrap()["fallback"], true);
    assert_eq!(call("item list").unwrap()["n"], 2);
    assert!(call("event delete").is_err());
    assert_eq!(call("item read").unwrap()["fallback"], true);
    assert_eq!(
        fs::read_to_string(binary.with_extension("calls")).unwrap(),
        "caldav list\nwrite\nitem read\n"
    );
}
