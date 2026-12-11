use stagecoach_notify::{Backend, Config, Notifier};
use stagecoach_types::Notify;
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    thread,
    time::{Duration, Instant},
};
fn config(dir: &tempfile::TempDir, backend: Backend) -> Config {
    Config {
        backend,
        state_file: dir.path().join("state.json"),
        timeout_seconds: 1,
        ..Config::default()
    }
}
fn server(status: u16, delay: bool) -> (String, thread::JoinHandle<(String, serde_json::Value)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut bytes = Vec::new();
        let mut byte = [0];
        while !bytes.ends_with(b"\r\n\r\n") {
            socket.read_exact(&mut byte).unwrap();
            bytes.push(byte[0]);
        }
        let header = String::from_utf8(bytes).unwrap();
        let len: usize = header
            .lines()
            .find_map(|l| {
                l.to_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse().unwrap())
            })
            .unwrap();
        let mut body = vec![0; len];
        socket.read_exact(&mut body).unwrap();
        if delay {
            thread::sleep(Duration::from_millis(1400));
        }
        let _ = write!(
            socket,
            "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        (header, serde_json::from_slice(&body).unwrap())
    });
    (url, worker)
}
/// Poll `/proc` until the process is gone or, under a container PID 1 that never reaps
/// orphans, a zombie — either way it can no longer run.
fn terminated(pid: i32, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat"));
        if stat
            .as_ref()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            || stat.as_ref().is_ok_and(|s| {
                s.rsplit_once(')')
                    .is_some_and(|(_, fields)| fields.trim_start().starts_with('Z'))
            })
        {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}
#[test]
fn webhook_and_discord_backends_post_their_payload_to_their_endpoint() {
    type Make = fn(String) -> Backend;
    let webhook = |url| Backend::Webhook { url };
    let discord = |url: String| Backend::DiscordLocal {
        base: format!("{url}/"),
        channel_id: "123".into(),
    };
    for (make, request_line, title, text, body) in [
        (
            webhook as Make,
            "POST / HTTP/1.1",
            "outage",
            "body\nwith quotes: \"",
            serde_json::json!({"title":"outage", "body":"body\nwith quotes: \""}),
        ),
        (
            discord as Make,
            "POST /api/discord/channels/123/send HTTP/1.1",
            "title",
            "body",
            serde_json::json!({"message":"title\nbody"}),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (url, worker) = server(200, false);
        let cfg = config(&dir, make(url));
        Notifier::new(cfg.clone()).notify(title, text);
        let (header, posted) = worker.join().unwrap();
        assert!(header.starts_with(request_line), "{header}");
        assert_eq!(posted, body);
        if matches!(cfg.backend, Backend::Webhook { .. }) {
            // The same title stays rate-limited across a fresh process: the persisted
            // state file is the record, so a changed body under the same title sends nothing.
            let before = fs::read(&cfg.state_file).unwrap();
            Notifier::new(cfg.clone()).notify("outage", "changed body");
            assert_eq!(before, fs::read(&cfg.state_file).unwrap());
        }
    }
}
#[test]
fn http_failures_and_timeout_do_not_escape() {
    for (status, delay) in [(500, false), (200, true)] {
        let dir = tempfile::tempdir().unwrap();
        let (url, worker) = server(status, delay);
        let start = Instant::now();
        Notifier::new(config(&dir, Backend::Webhook { url })).notify("failure", "body");
        assert!(start.elapsed() < Duration::from_millis(1300));
        worker.join().unwrap();
    }
}
#[test]
fn expires_old_entries_and_keeps_distinct_titles() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir, Backend::Stderr);
    fs::write(&cfg.state_file, r#"{"old":1}"#).unwrap();
    let notify = Notifier::new(cfg.clone());
    notify.notify("one", "body");
    notify.notify("two", "body");
    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(&cfg.state_file).unwrap()).unwrap();
    assert!(state.get("old").is_none());
    assert!(state.get("one").is_some());
    assert!(state.get("two").is_some());
}
#[test]
fn broken_state_and_lock_contention_return_without_panicking() {
    use fs2::FileExt;
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir, Backend::Stderr);
    fs::write(&cfg.state_file, "broken").unwrap();
    Notifier::new(cfg.clone()).notify("one", "body");
    assert_eq!(fs::read_to_string(&cfg.state_file).unwrap(), "broken");
    let lock = fs::File::create(dir.path().join("state.json.lock")).unwrap();
    lock.lock_exclusive().unwrap();
    let start = Instant::now();
    Notifier::new(cfg).notify("one", "body");
    assert!(start.elapsed() < Duration::from_millis(100));
}
#[test]
fn command_backend_passes_literal_arguments_and_its_deadline_stops_the_whole_group() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("capture");
    let output = dir.path().join("args");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$1\" \"$2\" > '{}'\n",
            output.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let command = |script: &Path| {
        config(
            &dir,
            Backend::Command {
                program: script.into(),
            },
        )
    };
    Notifier::new(command(&script)).notify("$(false)", "a; b");
    assert_eq!(fs::read_to_string(&output).unwrap(), "$(false)\na; b\n");
    // The deadline stops the whole owned process group, not only the program: the
    // script forks a descendant that would write a marker after the deadline, and
    // records both PIDs so the check proves the descendant started, then was gone as
    // soon as the notification returned — well before it could ever write the marker.
    let marker = dir.path().join("escaped");
    let pids = dir.path().join("pids");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n(sleep 2; touch '{}') &\nprintf '%s %s' \"$$\" \"$!\" > '{}'\nwait\n",
            marker.display(),
            pids.display()
        ),
    )
    .unwrap();
    let start = Instant::now();
    Notifier::new(command(&script)).notify("timeout", "body");
    assert!(start.elapsed() < Duration::from_secs(2));
    let started: Vec<i32> = fs::read_to_string(&pids)
        .unwrap()
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect();
    assert_eq!(
        started.len(),
        2,
        "the program ran and forked its descendant"
    );
    for pid in started {
        assert!(
            terminated(pid, Duration::from_millis(300)),
            "process {pid} survived the command deadline"
        );
    }
    assert!(
        !marker.exists(),
        "notification descendant survived its command deadline"
    );
    // A missing program is reported, never propagated.
    fs::write(&script, "#!/bin/sh\nexec sleep 10\n").unwrap();
    let start = Instant::now();
    Notifier::new(command(&script)).notify("timeout", "body");
    assert!(start.elapsed() < Duration::from_secs(2));
    Notifier::new(command(&dir.path().join("missing"))).notify("missing", "body");
}

#[test]
fn config_selects_backends_defaults_and_rejects_unknown_fields() {
    for input in [
        r#"{}"#,
        r#"{"backend":"stderr"}"#,
        r#"{"backend":"command","program":"notify"}"#,
        r#"{"backend":"webhook","url":"http://localhost"}"#,
        r#"{"backend":"discord_local","base":"http://localhost","channel_id":"123"}"#,
    ] {
        assert!(serde_json::from_str::<Config>(input).is_ok(), "{input}");
    }
    let cfg: Config = serde_json::from_str(r#"{"backend":"stderr"}"#).unwrap();
    assert_eq!(cfg.window_seconds, 21600);
    assert_eq!(cfg.timeout_seconds, 5);
    for input in [
        r#"{"backend":"unknown"}"#,
        // A typo outside the selected backend, and a field of another backend, are refused too.
        r#"{"windw_seconds":5}"#,
        r#"{"backend":"stderr","url":"http://127.0.0.1:1"}"#,
        r#"{"backend":"webhook","url":"http://127.0.0.1:1","typo":true}"#,
    ] {
        assert!(serde_json::from_str::<Config>(input).is_err(), "{input}");
    }
}
