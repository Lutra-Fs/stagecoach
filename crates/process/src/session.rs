use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{mpsc, Mutex},
    thread,
    time::{Duration, Instant},
};

const INITIAL_BACKOFF: Duration = Duration::from_secs(30);
const MAX_BACKOFF: Duration = Duration::from_secs(300);
const EXIT_STATUS_POLL_LIMIT: Duration = Duration::from_millis(20);
const EARLY_EXIT_PERMANENT_THRESHOLD: u32 = 2;

/// One serialized REPL per backend. After a transient transport failure, subsequent
/// calls fall back to one-shot processes during exponential cooldown before retrying
/// the REPL; the failed operation itself is never replayed.
pub struct JsonSession {
    state: Mutex<State>,
    initial_backoff: Duration,
    max_backoff: Duration,
}

impl Default for JsonSession {
    fn default() -> Self {
        Self::with_backoff(INITIAL_BACKOFF, MAX_BACKOFF)
    }
}

#[derive(Default)]
enum FallbackState {
    #[default]
    Active,
    Cooldown {
        until: Instant,
        failures: u32,
    },
    Permanent,
}

#[derive(Default)]
struct State {
    session: Option<Session>,
    binary: Option<PathBuf>,
    globals: Vec<String>,
    fallback: FallbackState,
    ever_succeeded: bool,
    consecutive_early_exits: u32,
}

impl State {
    fn next_failure_count(&self) -> u32 {
        match self.fallback {
            FallbackState::Cooldown { failures, .. } => failures.saturating_add(1),
            FallbackState::Active | FallbackState::Permanent => 1,
        }
    }
}

enum RunError {
    EarlyNonZeroExit,
    Transient,
}

struct Session {
    child: Child,
    input: mpsc::Sender<String>,
    written: mpsc::Receiver<std::io::Result<()>>,
    output: mpsc::Receiver<std::io::Result<Vec<u8>>>,
}

fn transport_error() -> std::io::Error {
    std::io::Error::other(
        "CLI session ended, stalled or returned invalid output; inspect state before retrying",
    )
}

impl Session {
    fn start(binary: &Path, globals: &[String], limit: u64) -> Result<Self, std::io::Error> {
        let mut child = {
            let mut attempt = 0;
            loop {
                match Command::new(binary)
                    .args(globals)
                    .arg("repl")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .process_group(0)
                    .spawn()
                {
                    Ok(child) => break child,
                    Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && attempt < 3 => {
                        attempt += 1;
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let (input, lines) = mpsc::channel::<String>();
        let (sent, written) = mpsc::channel();
        thread::spawn(move || {
            for line in lines {
                let result = stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush());
                let failed = result.is_err();
                if sent.send(result).is_err() || failed {
                    break;
                }
            }
        });
        let (send, output) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                // Refuse runaway output without allocating indefinitely.
                let result = reader.by_ref().take(limit + 1).read_until(b'\n', &mut line);
                match result {
                    Ok(0) => break,
                    Ok(_) if line.len() as u64 <= limit && line.ends_with(b"\n") => {
                        if send.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    _ => {
                        let _ = send.send(Err(std::io::Error::other("invalid REPL framing")));
                        break;
                    }
                }
            }
        });
        thread::spawn(move || {
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
        Ok(Self {
            child,
            input,
            written,
            output,
        })
    }

    fn classify_exit_or_transient(&mut self, wait_limit: Duration) -> RunError {
        let deadline = Instant::now() + wait_limit;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    return if status.success() {
                        RunError::Transient
                    } else {
                        RunError::EarlyNonZeroExit
                    };
                }
                Err(_) => return RunError::Transient,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        return RunError::Transient;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    fn run(&mut self, args: &[String], timeout: Duration) -> Result<(bool, Vec<u8>), RunError> {
        let start = Instant::now();
        match self.child.try_wait() {
            Ok(Some(status)) => {
                return Err(if status.success() {
                    RunError::Transient
                } else {
                    RunError::EarlyNonZeroExit
                });
            }
            Err(_) => return Err(RunError::Transient),
            Ok(None) => {}
        }
        if !matches!(self.output.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            return Err(self.classify_exit_or_transient(timeout.min(EXIT_STATUS_POLL_LIMIT)));
        }
        // The REPL tokenizes shell words but never invokes a shell.
        let line = args
            .iter()
            .map(|s| format!("'{}'", s.replace('\'', "'\\''")))
            .collect::<Vec<_>>()
            .join(" ")
            + "\n";
        if self.input.send(line).is_err() {
            let wait = timeout
                .saturating_sub(start.elapsed())
                .min(EXIT_STATUS_POLL_LIMIT);
            return Err(self.classify_exit_or_transient(wait));
        }
        match self.written.recv_timeout(timeout) {
            Ok(Ok(())) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(RunError::Transient),
            Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let wait = timeout
                    .saturating_sub(start.elapsed())
                    .min(EXIT_STATUS_POLL_LIMIT);
                return Err(self.classify_exit_or_transient(wait));
            }
        }
        let stdout = match self
            .output
            .recv_timeout(timeout.saturating_sub(start.elapsed()))
        {
            Ok(Ok(stdout)) => stdout,
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(RunError::Transient),
            Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let wait = timeout
                    .saturating_sub(start.elapsed())
                    .min(EXIT_STATUS_POLL_LIMIT);
                return Err(self.classify_exit_or_transient(wait));
            }
        };
        #[derive(serde::Deserialize)]
        struct Status {
            #[serde(default, deserialize_with = "present")]
            error: bool,
        }
        fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
            <serde::de::IgnoredAny as serde::Deserialize>::deserialize(d).map(|_| true)
        }
        if stdout.iter().find(|c| !c.is_ascii_whitespace()) != Some(&b'{') {
            let wait = timeout
                .saturating_sub(start.elapsed())
                .min(EXIT_STATUS_POLL_LIMIT);
            return Err(self.classify_exit_or_transient(wait));
        }
        let Ok(status) = serde_json::from_slice::<Status>(&stdout) else {
            let wait = timeout
                .saturating_sub(start.elapsed())
                .min(EXIT_STATUS_POLL_LIMIT);
            return Err(self.classify_exit_or_transient(wait));
        };
        if self.output.try_recv().is_ok() {
            return Err(RunError::Transient);
        }
        Ok((!status.error, stdout))
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl JsonSession {
    fn with_backoff(initial: Duration, max: Duration) -> Self {
        Self {
            state: Mutex::new(State::default()),
            initial_backoff: initial,
            max_backoff: max.max(initial),
        }
    }

    fn backoff_for(&self, failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(31);
        self.initial_backoff
            .saturating_mul(1u32 << shift)
            .min(self.max_backoff)
    }

    /// None selects one-shot before submission. An error after submission is final.
    pub fn run(
        &self,
        binary: &Path,
        args: &[String],
        timeout: Duration,
        limit: u64,
    ) -> std::io::Result<Option<(bool, Vec<u8>)>> {
        let split = args
            .iter()
            .position(|a| !a.starts_with("--"))
            .ok_or_else(transport_error)?;
        let (globals, command) = args.split_at(split);
        if args.iter().any(|a| a.contains(['\n', '\r', '\0'])) {
            return Ok(None);
        }
        let mut state = self.state.lock().map_err(|_| transport_error())?;
        let target_changed = match state.binary.as_deref() {
            Some(current_binary) => current_binary != binary || state.globals != globals,
            None => true,
        };
        if target_changed {
            state.session = None;
            state.binary = Some(binary.to_path_buf());
            state.globals = globals.to_vec();
            state.fallback = FallbackState::Active;
            state.ever_succeeded = false;
            state.consecutive_early_exits = 0;
        }
        match state.fallback {
            FallbackState::Permanent => return Ok(None),
            FallbackState::Cooldown { until, .. } if Instant::now() < until => return Ok(None),
            FallbackState::Active | FallbackState::Cooldown { .. } => {}
        }
        if state.session.is_none() {
            match Session::start(binary, globals, limit) {
                Ok(session) => state.session = Some(session),
                Err(error) => {
                    state.consecutive_early_exits = 0;
                    if matches!(
                        error.kind(),
                        ErrorKind::NotFound | ErrorKind::PermissionDenied
                    ) {
                        state.fallback = FallbackState::Permanent;
                    } else {
                        let failures = state.next_failure_count();
                        state.fallback = FallbackState::Cooldown {
                            until: Instant::now() + self.backoff_for(failures),
                            failures,
                        };
                    }
                    return Ok(None);
                }
            }
        }
        match state.session.as_mut().unwrap().run(command, timeout) {
            Ok(output) => {
                state.ever_succeeded = true;
                state.consecutive_early_exits = 0;
                state.fallback = FallbackState::Active;
                Ok(Some(output))
            }
            Err(error) => {
                state.session = None;
                match error {
                    RunError::EarlyNonZeroExit if !state.ever_succeeded => {
                        state.consecutive_early_exits += 1;
                        if state.consecutive_early_exits >= EARLY_EXIT_PERMANENT_THRESHOLD {
                            state.fallback = FallbackState::Permanent;
                        } else {
                            let failures = state.next_failure_count();
                            state.fallback = FallbackState::Cooldown {
                                until: Instant::now() + self.backoff_for(failures),
                                failures,
                            };
                        }
                    }
                    RunError::EarlyNonZeroExit | RunError::Transient => {
                        state.consecutive_early_exits = 0;
                        let failures = state.next_failure_count();
                        state.fallback = FallbackState::Cooldown {
                            until: Instant::now() + self.backoff_for(failures),
                            failures,
                        };
                    }
                }
                Err(transport_error())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicU64, Ordering},
    };

    const LIMIT: u64 = 1024 * 1024;

    struct FakeBinary {
        path: PathBuf,
        log: PathBuf,
    }

    impl FakeBinary {
        fn new(body: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = format!(
                "stagecoach-session-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(format!("{id}.py"));
            let log = std::env::temp_dir().join(format!("{id}.log"));
            fs::write(
                &path,
                format!("#!/usr/bin/python3 -u\nimport json, os, shlex, sys, time\nLOG = {log:?}\n{body}\n"),
            )
            .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            Self { path, log }
        }

        fn spawns(&self) -> usize {
            fs::read_to_string(&self.log)
                .map(|s| s.lines().count())
                .unwrap_or(0)
        }
    }

    impl Drop for FakeBinary {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
            let _ = fs::remove_file(&self.log);
        }
    }

    fn cmd(globals: &[&str], command: &[&str]) -> Vec<String> {
        globals
            .iter()
            .chain(command.iter())
            .map(|s| (*s).to_owned())
            .collect()
    }

    fn parse_json(out: (bool, Vec<u8>)) -> serde_json::Value {
        assert!(out.0);
        serde_json::from_slice(&out.1).unwrap()
    }

    #[test]
    fn recovers_persistent_repl_after_cooldown_and_reuses_single_pid() {
        let fake = FakeBinary::new(
            r#"
with open(LOG, 'a') as f:
    f.write(f"{os.getpid()}\n")
for line in sys.stdin:
    args = shlex.split(line)
    if args[0] == 'crash':
        sys.exit(1)
    print(json.dumps({'pid': os.getpid(), 'cmd': args[0]}), flush=True)
"#,
        );
        let session =
            JsonSession::with_backoff(Duration::from_millis(100), Duration::from_millis(200));
        let ok = cmd(&["--json"], &["ping"]);
        let crash = cmd(&["--json"], &["crash"]);

        // Initial calls share one REPL process.
        let v1 = parse_json(
            session
                .run(&fake.path, &ok, Duration::from_secs(2), LIMIT)
                .unwrap()
                .unwrap(),
        );
        let v2 = parse_json(
            session
                .run(&fake.path, &ok, Duration::from_secs(2), LIMIT)
                .unwrap()
                .unwrap(),
        );
        assert_eq!(v1["pid"], v2["pid"]);
        assert_eq!(fake.spawns(), 1);

        // Simulated crash fails without replay and enters cooldown.
        assert!(session
            .run(&fake.path, &crash, Duration::from_secs(2), LIMIT)
            .is_err());
        assert!(session
            .run(&fake.path, &ok, Duration::from_secs(2), LIMIT)
            .unwrap()
            .is_none());
        assert_eq!(fake.spawns(), 1);

        // After cooldown expires, REPL restarts and subsequent calls reuse the new PID.
        thread::sleep(Duration::from_millis(125));
        let v3 = parse_json(
            session
                .run(&fake.path, &ok, Duration::from_secs(2), LIMIT)
                .unwrap()
                .unwrap(),
        );
        let v4 = parse_json(
            session
                .run(&fake.path, &ok, Duration::from_secs(2), LIMIT)
                .unwrap()
                .unwrap(),
        );
        let v5 = parse_json(
            session
                .run(&fake.path, &ok, Duration::from_secs(2), LIMIT)
                .unwrap()
                .unwrap(),
        );
        assert_ne!(v3["pid"], v1["pid"]);
        assert_eq!(v3["pid"], v4["pid"]);
        assert_eq!(v4["pid"], v5["pid"]);
        assert_eq!(fake.spawns(), 2);
    }

    #[test]
    fn backoff_doubles_caps_at_max_and_resets_after_recovery() {
        let session = JsonSession::with_backoff(Duration::from_secs(30), Duration::from_secs(300));
        assert_eq!(session.backoff_for(1), Duration::from_secs(30));
        assert_eq!(session.backoff_for(2), Duration::from_secs(60));
        assert_eq!(session.backoff_for(3), Duration::from_secs(120));
        assert_eq!(session.backoff_for(4), Duration::from_secs(240));
        assert_eq!(session.backoff_for(5), Duration::from_secs(300));
        assert_eq!(session.backoff_for(6), Duration::from_secs(300));
        assert_eq!(session.backoff_for(100), Duration::from_secs(300));

        // Exercise live exponential backoff doubling, capping, and reset on recovery.
        let fake = FakeBinary::new(
            r#"
with open(LOG, 'a') as f:
    f.write(f"{os.getpid()}\n")
for line in sys.stdin:
    args = shlex.split(line)
    if args[0] == 'hang':
        time.sleep(30)
    print(json.dumps({'ok': True}), flush=True)
"#,
        );
        let initial = Duration::from_millis(100);
        let max = Duration::from_millis(200);
        let session = JsonSession::with_backoff(initial, max);
        let hang = cmd(&["--json"], &["hang"]);
        let ok = cmd(&["--json"], &["ok"]);

        // Failure 1 -> 100ms cooldown.
        let before = Instant::now();
        assert!(session
            .run(&fake.path, &hang, Duration::from_millis(40), LIMIT)
            .is_err());
        let after = Instant::now();
        {
            let state = session.state.lock().unwrap();
            let FallbackState::Cooldown { until, failures } = state.fallback else {
                panic!("expected Cooldown after failure 1");
            };
            assert_eq!(failures, 1);
            assert!(until >= before + initial && until <= after + initial);
        }
        assert!(session
            .run(&fake.path, &ok, Duration::from_secs(1), LIMIT)
            .unwrap()
            .is_none());

        // After 100ms, Failure 2 -> 200ms cooldown (doubled).
        thread::sleep(Duration::from_millis(125));
        let before = Instant::now();
        assert!(session
            .run(&fake.path, &hang, Duration::from_millis(40), LIMIT)
            .is_err());
        let after = Instant::now();
        {
            let state = session.state.lock().unwrap();
            let FallbackState::Cooldown { until, failures } = state.fallback else {
                panic!("expected Cooldown after failure 2");
            };
            assert_eq!(failures, 2);
            assert!(until >= before + max && until <= after + max);
        }
        // Still in 200ms cooldown at 25ms.
        thread::sleep(Duration::from_millis(25));
        assert!(session
            .run(&fake.path, &ok, Duration::from_secs(1), LIMIT)
            .unwrap()
            .is_none());

        // After 200ms total, Failure 3 -> still capped at 200ms.
        thread::sleep(Duration::from_millis(200));
        let before = Instant::now();
        assert!(session
            .run(&fake.path, &hang, Duration::from_millis(40), LIMIT)
            .is_err());
        let after = Instant::now();
        {
            let state = session.state.lock().unwrap();
            let FallbackState::Cooldown { until, failures } = state.fallback else {
                panic!("expected Cooldown after failure 3");
            };
            assert_eq!(failures, 3);
            assert!(until >= before + max && until <= after + max);
        }

        // After 200ms cap, recovery resets state to Active and failures back to 1 on next error.
        thread::sleep(Duration::from_millis(225));
        assert!(session
            .run(&fake.path, &ok, Duration::from_secs(1), LIMIT)
            .unwrap()
            .is_some());
        {
            let state = session.state.lock().unwrap();
            assert!(matches!(state.fallback, FallbackState::Active));
            assert!(state.ever_succeeded);
        }
        let before = Instant::now();
        assert!(session
            .run(&fake.path, &hang, Duration::from_millis(40), LIMIT)
            .is_err());
        let after = Instant::now();
        {
            let state = session.state.lock().unwrap();
            let FallbackState::Cooldown { until, failures } = state.fallback else {
                panic!("expected Cooldown after post-recovery failure");
            };
            assert_eq!(failures, 1);
            assert!(until >= before + initial && until <= after + initial);
        }
    }

    #[test]
    fn unsupported_repl_enters_permanent_fallback_after_two_early_nonzero_exits() {
        let fake = FakeBinary::new(
            r#"
with open(LOG, 'a') as f:
    f.write("spawn\n")
sys.stderr.write("error: unrecognized subcommand 'repl'\n")
sys.exit(2)
"#,
        );
        let session =
            JsonSession::with_backoff(Duration::from_millis(100), Duration::from_millis(200));
        let args = cmd(&["--json"], &["list"]);

        // First attempt: early non-zero exit -> Cooldown (not Permanent yet).
        assert!(session
            .run(&fake.path, &args, Duration::from_secs(1), LIMIT)
            .is_err());
        assert_eq!(fake.spawns(), 1);
        assert!(session
            .run(&fake.path, &args, Duration::from_secs(1), LIMIT)
            .unwrap()
            .is_none());
        assert_eq!(fake.spawns(), 1);

        // Second attempt after cooldown: second consecutive early non-zero exit -> Permanent.
        thread::sleep(Duration::from_millis(125));
        assert!(session
            .run(&fake.path, &args, Duration::from_secs(1), LIMIT)
            .is_err());
        assert_eq!(fake.spawns(), 2);
        {
            let state = session.state.lock().unwrap();
            assert!(matches!(state.fallback, FallbackState::Permanent));
        }

        // Even after waiting past max backoff, Permanent never spawns again.
        thread::sleep(Duration::from_millis(225));
        assert!(session
            .run(&fake.path, &args, Duration::from_secs(1), LIMIT)
            .unwrap()
            .is_none());
        assert_eq!(fake.spawns(), 2);
    }

    #[test]
    fn initial_timeout_and_post_success_crashes_stay_in_cooldown_not_permanent() {
        let fake = FakeBinary::new(
            r#"
with open(LOG, 'a') as f:
    f.write("spawn\n")
for line in sys.stdin:
    args = shlex.split(line)
    if args[0] == 'hang':
        time.sleep(30)
    if args[0] == 'crash':
        sys.exit(1)
    print(json.dumps({'ok': True}), flush=True)
"#,
        );
        let session =
            JsonSession::with_backoff(Duration::from_millis(100), Duration::from_millis(200));
        let hang = cmd(&["--json"], &["hang"]);
        let crash = cmd(&["--json"], &["crash"]);
        let ok = cmd(&["--json"], &["ok"]);

        // Two initial timeouts must NOT trigger Permanent fallback.
        assert!(session
            .run(&fake.path, &hang, Duration::from_millis(40), LIMIT)
            .is_err());
        thread::sleep(Duration::from_millis(125));
        assert!(session
            .run(&fake.path, &hang, Duration::from_millis(40), LIMIT)
            .is_err());
        {
            let state = session.state.lock().unwrap();
            assert!(matches!(state.fallback, FallbackState::Cooldown { .. }));
        }

        // Recovery succeeds, setting ever_succeeded = true.
        thread::sleep(Duration::from_millis(225));
        assert!(session
            .run(&fake.path, &ok, Duration::from_secs(1), LIMIT)
            .unwrap()
            .is_some());

        // Two consecutive crashes after ever_succeeded must still stay in Cooldown and recover.
        assert!(session
            .run(&fake.path, &crash, Duration::from_secs(1), LIMIT)
            .is_err());
        thread::sleep(Duration::from_millis(125));
        assert!(session
            .run(&fake.path, &crash, Duration::from_secs(1), LIMIT)
            .is_err());
        {
            let state = session.state.lock().unwrap();
            assert!(matches!(state.fallback, FallbackState::Cooldown { .. }));
        }
        thread::sleep(Duration::from_millis(225));
        assert!(session
            .run(&fake.path, &ok, Duration::from_secs(1), LIMIT)
            .unwrap()
            .is_some());
    }

    #[test]
    fn spawn_not_found_and_permission_denied_enter_permanent_fallback() {
        let session =
            JsonSession::with_backoff(Duration::from_millis(100), Duration::from_millis(200));
        let args = cmd(&["--json"], &["list"]);
        let missing = std::env::temp_dir().join(format!(
            "stagecoach-does-not-exist-binary-{}",
            std::process::id()
        ));

        assert!(session
            .run(&missing, &args, Duration::from_secs(1), LIMIT)
            .unwrap()
            .is_none());
        {
            let state = session.state.lock().unwrap();
            assert!(matches!(state.fallback, FallbackState::Permanent));
        }

        let non_exec = FakeBinary::new("sys.exit(0)");
        fs::set_permissions(&non_exec.path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(session
            .run(&non_exec.path, &args, Duration::from_secs(1), LIMIT)
            .unwrap()
            .is_none());
        {
            let state = session.state.lock().unwrap();
            assert!(matches!(state.fallback, FallbackState::Permanent));
        }
    }

    #[test]
    fn binary_or_globals_change_resets_fallback_and_ever_succeeded() {
        let unsupported = FakeBinary::new("sys.exit(2)");
        let working = FakeBinary::new(
            r#"
for line in sys.stdin:
    print(json.dumps({'globals': sys.argv[1:-1], 'pid': os.getpid()}), flush=True)
"#,
        );
        let session =
            JsonSession::with_backoff(Duration::from_millis(100), Duration::from_secs(60));
        let args_a = cmd(&["--json", "--account=a"], &["list"]);
        let args_b = cmd(&["--json", "--account=b"], &["list"]);

        // Drive unsupported binary into Permanent fallback.
        assert!(session
            .run(&unsupported.path, &args_a, Duration::from_secs(1), LIMIT)
            .is_err());
        thread::sleep(Duration::from_millis(125));
        assert!(session
            .run(&unsupported.path, &args_a, Duration::from_secs(1), LIMIT)
            .is_err());
        {
            let state = session.state.lock().unwrap();
            assert!(matches!(state.fallback, FallbackState::Permanent));
        }

        // Switching binary resets Permanent -> Active and succeeds immediately.
        let v1 = parse_json(
            session
                .run(&working.path, &args_a, Duration::from_secs(2), LIMIT)
                .unwrap()
                .unwrap(),
        );
        assert_eq!(v1["globals"], serde_json::json!(["--json", "--account=a"]));

        // Switching globals resets ever_succeeded and starts a fresh session.
        let v2 = parse_json(
            session
                .run(&working.path, &args_b, Duration::from_secs(2), LIMIT)
                .unwrap()
                .unwrap(),
        );
        assert_eq!(v2["globals"], serde_json::json!(["--json", "--account=b"]));
        assert_ne!(v1["pid"], v2["pid"]);

        // Switching globals while in Permanent fallback also resets to Active.
        assert!(session
            .run(&unsupported.path, &args_a, Duration::from_secs(1), LIMIT)
            .is_err());
        thread::sleep(Duration::from_millis(125));
        assert!(session
            .run(&unsupported.path, &args_a, Duration::from_secs(1), LIMIT)
            .is_err());
        {
            let state = session.state.lock().unwrap();
            assert!(matches!(state.fallback, FallbackState::Permanent));
        }
        // New globals on same binary resets Permanent so it attempts again (and fails on attempt 1 -> Cooldown).
        assert!(session
            .run(&unsupported.path, &args_b, Duration::from_secs(1), LIMIT)
            .is_err());
        {
            let state = session.state.lock().unwrap();
            assert!(matches!(
                state.fallback,
                FallbackState::Cooldown { failures: 1, .. }
            ));
            assert!(!state.ever_succeeded);
        }
    }
}
