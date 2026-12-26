use crate::command::command;
use stagecoach_cli::config::Config;
use std::{
    fs,
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn config(address: SocketAddr) -> String {
    format!(
        r#"
database = "state.db"
allow_writes = false
[himalaya]
binary = "/nonexistent/mailbox-must-not-be-contacted"
[mcp]
listen = "{address}"
public_base_url = "http://{address}"
issuer = "http://{address}"
jwks_url = "http://{address}/unused-jwks"
resource = "http://{address}/mcp"
allowed_hosts = ["{address}"]
allowed_subjects = ["owner"]
[calendar]
home = "http://127.0.0.1:9/dav/"
secret_file = "unused-caldav.secret"
timezone = "UTC"
"#
    )
}

fn get(address: SocketAddr, path: &str) -> String {
    let mut socket = TcpStream::connect_timeout(&address, Duration::from_secs(2)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        socket,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut result = String::new();
    socket.read_to_string(&mut result).unwrap();
    result
}

/// `serve` validates its configuration before creating the database: MCP must be configured
/// for a non-public listener with a non-empty allowed subject, unknown fields are refused, and
/// the calendar program, timezone and fields must be valid. Shipped defaults and relative paths
/// resolve without contacting either service.
#[test]
fn serve_requires_valid_configuration_before_creating_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for text in [
        "database = 'state.db'".to_owned(),
        config("0.0.0.0:8123".parse().unwrap()),
    ] {
        fs::write(&path, &text).unwrap();
        let output = command(dir.path(), &["serve", "--config", "config.toml"]);
        assert!(!output.status.success(), "{text}");
        assert!(!dir.path().join("state.db").exists());
        assert!(String::from_utf8_lossy(&output.stderr).contains("mcp"));
    }
    fs::write(
        &path,
        config("127.0.0.1:8123".parse().unwrap()) + "unknown = true\n",
    )
    .unwrap();
    assert!(!command(dir.path(), &["serve", "--config", "config.toml"])
        .status
        .success());
    assert!(Config::load(Some(&path)).is_err());
    assert!(!dir.path().join("state.db").exists());
    let base = config("127.0.0.1:8123".parse().unwrap());
    for line in ["", "allowed_subjects = []", "allowed_subjects = [\"\"]"] {
        fs::write(&path, base.replace("allowed_subjects = [\"owner\"]", line)).unwrap();
        let output = command(dir.path(), &["serve", "--config", "config.toml"]);
        assert!(!output.status.success(), "{line}");
        assert!(!dir.path().join("state.db").exists());
        assert!(String::from_utf8_lossy(&output.stderr).contains("allowed_subjects"));
    }
    fs::write(
        &path,
        "[calendar]\nhome = 'https://caldav.example.test/dav/'\nsecret_file = './caldav.secret'\ntimezone = 'Australia/Sydney'\n",
    )
    .unwrap();
    let loaded = Config::load(Some(&path)).unwrap();
    assert_eq!(
        Config::default().himalaya.binary,
        std::path::PathBuf::from("/opt/stagecoach/tools/bin/himalaya")
    );
    let calendar = loaded.calendar.unwrap();
    assert_eq!(calendar.secret_file, dir.path().join("./caldav.secret"));
    assert_eq!(calendar.backend().timezone, "Australia/Sydney");
    for text in [
        "[calendar]\n",
        "[calendar]\nhome='https://caldav.example.test/dav/'\nsecret_file='s'\ntimezone='Unknown/Place'",
        "[calendar]\nhome='http://remote.example.test/dav/'\nsecret_file='s'\ntimezone='UTC'",
        "[calendar]\nhome='https://caldav.example.test/dav'\nsecret_file='s'\ntimezone='UTC'",
        "[calendar]\nhome='https://caldav.example.test/dav/'\nsecret_file='s'\ntimezone='UTC'\ntimeout_seconds=0",
        "[calendar]\nhome='https://caldav.example.test/dav/'\nsecret_file='s'\ntimezone='UTC'\nunknown=true",
    ] {
        fs::write(&path, text).unwrap();
        let output = command(dir.path(), &["serve", "--config", "config.toml"]);
        assert!(
            !output.status.success() && Config::load(Some(&path)).is_err(),
            "{text}"
        );
        assert!(!dir.path().join("state.db").exists());
    }
    assert!(!dir.path().join("stagecoach.sqlite3").exists());
}

#[test]
fn serve_starts_with_shared_config_enforces_auth_and_stops_on_sigterm() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let path = dir.path().join("stagecoach.toml");
    fs::write(&path, config(address)).unwrap();
    let loaded = Config::load(Some(&path)).unwrap();
    assert_eq!(loaded.database, dir.path().join("state.db"));
    assert!(loaded.classifier.is_none());
    assert!(!loaded.allow_writes);
    let mut child = Server(
        Command::new(env!("CARGO_BIN_EXE_stagecoach"))
            .current_dir(dir.path())
            .args(["serve", "--config", "stagecoach.toml"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let start = Instant::now();
    while TcpStream::connect_timeout(&address, Duration::from_millis(50)).is_err() {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "serve exited during startup"
        );
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "serve startup timed out"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(loaded.database.exists());
    let metadata = get(address, "/.well-known/oauth-protected-resource/mcp");
    assert!(metadata.starts_with("HTTP/1.1 200"), "{metadata}");
    assert!(metadata.contains(&format!("http://{address}/mcp")));
    let protected = get(address, "/mcp");
    assert!(protected.starts_with("HTTP/1.1 401"), "{protected}");
    assert!(protected.contains("resource_metadata="));
    assert!(Command::new("kill")
        .args(["-TERM", &child.0.id().to_string()])
        .status()
        .unwrap()
        .success());
    let start = Instant::now();
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "SIGTERM did not stop serve"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
