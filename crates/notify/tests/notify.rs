use stagecoach_notify::{Backend, Config, Notifier};
use stagecoach_types::Notify;
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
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
#[test]
fn webhook_payload_and_persistent_title_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (url, worker) = server(200, false);
    let cfg = config(&dir, Backend::Webhook { url });
    Notifier::new(cfg.clone()).notify("outage", "body\nwith quotes: \"");
    let (header, body) = worker.join().unwrap();
    assert!(header.starts_with("POST / HTTP/1.1"));
    assert_eq!(
        body,
        serde_json::json!({"title":"outage", "body":"body\nwith quotes: \""})
    );
    let before = fs::read(&cfg.state_file).unwrap();
    Notifier::new(cfg.clone()).notify("outage", "changed body");
    assert_eq!(before, fs::read(&cfg.state_file).unwrap());
}
#[test]
fn discord_endpoint_and_payload() {
    let dir = tempfile::tempdir().unwrap();
    let (base, worker) = server(200, false);
    Notifier::new(config(
        &dir,
        Backend::DiscordLocal {
            base: format!("{base}/"),
            channel_id: "123".into(),
        },
    ))
    .notify("title", "body");
    let (header, body) = worker.join().unwrap();
    assert!(header.starts_with("POST /api/discord/channels/123/send HTTP/1.1"));
    assert_eq!(body, serde_json::json!({"message":"title\nbody"}));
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
fn command_receives_literal_arguments_and_times_out() {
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
    Notifier::new(config(
        &dir,
        Backend::Command {
            program: script.clone(),
        },
    ))
    .notify("$(false)", "a; b");
    assert_eq!(fs::read_to_string(output).unwrap(), "$(false)\na; b\n");
    fs::write(script.clone(), "#!/bin/sh\nexec sleep 10\n").unwrap();
    let start = Instant::now();
    Notifier::new(config(&dir, Backend::Command { program: script })).notify("timeout", "body");
    assert!(start.elapsed() < Duration::from_secs(2));
    Notifier::new(config(
        &dir,
        Backend::Command {
            program: dir.path().join("missing"),
        },
    ))
    .notify("missing", "body");
}

#[test]
fn config_selects_backends_and_defaults() {
    assert!(serde_json::from_str::<Config>(r#"{}"#).is_ok());
    let cfg: Config = serde_json::from_str(r#"{"backend":"stderr"}"#).unwrap();
    assert_eq!(cfg.window_seconds, 21600);
    assert_eq!(cfg.timeout_seconds, 5);
    for value in [
        r#"{"backend":"command","program":"notify"}"#,
        r#"{"backend":"webhook","url":"http://localhost"}"#,
        r#"{"backend":"discord_local","base":"http://localhost","channel_id":"123"}"#,
    ] {
        assert!(serde_json::from_str::<Config>(value).is_ok());
    }
    assert!(serde_json::from_str::<Config>(r#"{"backend":"unknown"}"#).is_err());
}

#[test]
fn config_rejects_unknown_fields_including_default_stderr() {
    for input in [
        r#"{"windw_seconds":5}"#,
        r#"{"backend":"stderr","url":"http://127.0.0.1:1"}"#,
        r#"{"backend":"webhook","url":"http://127.0.0.1:1","typo":true}"#,
    ] {
        assert!(serde_json::from_str::<Config>(input).is_err(), "{input}");
    }
}

#[test]
fn command_timeout_stops_descendants() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("notify");
    let marker = dir.path().join("escaped");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n(sleep 2; touch '{}') &\nwait\n",
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    Notifier::new(config(&dir, Backend::Command { program: script })).notify("timeout", "body");
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        !marker.exists(),
        "notification descendant survived its command deadline"
    );
}
