use crate::{valid_name, ErrorKind, HostApi, Limits, Outcome};
use rquickjs::{context::intrinsic, Context, Ctx, Exception, Function, Promise, Runtime};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    io::{self, Write},
    panic::{catch_unwind, AssertUnwindSafe},
    rc::Rc,
    time::{Duration, Instant},
};

pub struct Sandbox;

struct Clock {
    started: Instant,
    host_time: Cell<Duration>,
}
impl Clock {
    fn exceeded(&self, limits: Limits) -> Option<&'static str> {
        let elapsed = self.started.elapsed();
        if elapsed >= limits.wall_time {
            Some("Whole-run deadline exceeded; shorten the run or increase wall_time")
        } else if elapsed.saturating_sub(self.host_time.get()) >= limits.js_time {
            Some("JavaScript deadline exceeded; shorten the script or increase js_time")
        } else {
            None
        }
    }
}

#[derive(Default)]
struct State {
    failure: Option<(ErrorKind, String)>,
    output: Vec<String>,
    output_bytes: usize,
    calls: usize,
}
impl State {
    fn fail(&mut self, kind: ErrorKind, message: &str) {
        if self.failure.is_none() {
            self.failure = Some((kind, message.into()));
        }
    }
}

impl Sandbox {
    pub fn run(source: &str, host: &HostApi, limits: Limits) -> Outcome {
        let clock = Rc::new(Clock {
            started: Instant::now(),
            host_time: Cell::new(Duration::ZERO),
        });
        let state = Rc::new(RefCell::new(State::default()));
        let result = execute(source, host, limits, clock.clone(), state.clone());
        let mut state = state.borrow_mut();
        if let Some(message) = clock.exceeded(limits) {
            state.fail(ErrorKind::TimeLimit, message);
        }
        let output = std::mem::take(&mut state.output);
        if let Some((kind, message)) = state.failure.take() {
            return Outcome::Error {
                kind,
                message,
                output,
            };
        }
        match result {
            Ok(result) => Outcome::Success { result, output },
            Err((kind, message)) => Outcome::Error {
                kind,
                message,
                output,
            },
        }
    }
}

type Failure = (ErrorKind, String);
fn execute(
    source: &str,
    host: &HostApi,
    limits: Limits,
    clock: Rc<Clock>,
    state: Rc<RefCell<State>>,
) -> Result<Value, Failure> {
    if limits.memory_bytes == 0 || limits.stack_bytes == 0 {
        return Err((
            ErrorKind::InvalidLimits,
            "memory_bytes and stack_bytes must be positive".into(),
        ));
    }
    for name in host.keys() {
        if !valid_name(name)
            || host
                .keys()
                .any(|other| other.starts_with(&format!("{name}.")))
        {
            return Err((
                ErrorKind::InvalidApi,
                format!("Invalid or conflicting host name: {name}"),
            ));
        }
    }
    // QuickJS cannot safely construct a runtime with an arbitrarily tiny budget.
    if limits.memory_bytes < 512 * 1024 {
        return Err((
            ErrorKind::MemoryLimit,
            "QuickJS needs at least 512 KiB to initialise safely".into(),
        ));
    }
    let runtime = Runtime::new().map_err(|_| {
        (
            ErrorKind::MemoryLimit,
            "Cannot allocate QuickJS runtime".into(),
        )
    })?;
    runtime.set_memory_limit(limits.memory_bytes);
    runtime.set_max_stack_size(limits.stack_bytes);
    let interrupted = state.clone();
    let interrupt_clock = clock.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        let mut state = interrupted.borrow_mut();
        if let Some(message) = interrupt_clock.exceeded(limits) {
            state.fail(ErrorKind::TimeLimit, message);
        }
        state.failure.is_some()
    })));
    let context = Context::builder()
        .with::<intrinsic::Eval>()
        .with::<intrinsic::Json>()
        .with::<intrinsic::Promise>()
        .build(&runtime)
        .map_err(|_| {
            (
                ErrorKind::MemoryLimit,
                "Cannot initialise QuickJS context; increase memory_bytes".into(),
            )
        })?;
    context.with(|ctx| {
        let result: rquickjs::Result<Value> = (|| {
            let call_state = state.clone();
            let callbacks = host.clone();
            let callback_clock = clock.clone();
            let dispatch = Function::new(ctx.clone(), move |ctx: Ctx<'_>, name: String, argument: String| -> rquickjs::Result<String> {
                let fail = |kind, message: &str| {
                    call_state.borrow_mut().fail(kind, message);
                    Exception::throw_message(&ctx, message)
                };
                if call_state.borrow().failure.is_some() {
                    return Err(Exception::throw_message(&ctx, "Sandbox already exceeded a limit"));
                }
                if let Some(message) = callback_clock.exceeded(limits) {
                    return Err(fail(ErrorKind::TimeLimit, message));
                }
                if call_state.borrow().calls >= limits.host_calls {
                    return Err(fail(ErrorKind::HostCallLimit, "Host call limit exceeded; reduce the number of calls"));
                }
                if argument.len() > limits.argument_bytes {
                    return Err(fail(ErrorKind::ArgumentLimit, "Host argument exceeds argument_bytes"));
                }
                let value = serde_json::from_str(&argument).map_err(|_| Exception::throw_message(&ctx, "Host argument is not supported JSON (maximum nesting depth 128)"))?;
                call_state.borrow_mut().calls += 1;
                let callback = callbacks.get(&name).ok_or_else(|| Exception::throw_message(&ctx, "Unknown host function"))?;
                // Parsing the argument also consumes time; check immediately before dispatch.
                if let Some(message) = callback_clock.exceeded(limits) {
                    return Err(fail(ErrorKind::TimeLimit, message));
                }
                let host_started = Instant::now();
                let value = catch_unwind(AssertUnwindSafe(|| callback(value)));
                callback_clock.host_time.set(callback_clock.host_time.get() + host_started.elapsed());
                if let Some(message) = callback_clock.exceeded(limits) {
                    return Err(fail(ErrorKind::TimeLimit, message));
                }
                let value = value.map_err(|_| fail(ErrorKind::HostPanic, "Host callback panicked; fix the host implementation"))?;
                match value {
                    Ok(value) => bounded_json(&value, limits.host_result_bytes)
                        .map_err(|_| fail(ErrorKind::HostResultLimit, "Host result exceeds host_result_bytes")),
                    Err(message) => {
                        if message.len() > limits.host_result_bytes {
                            return Err(fail(ErrorKind::HostResultLimit, "Host error exceeds host_result_bytes"));
                        }
                        Err(Exception::throw_message(&ctx, &message))
                    }
                }
            })?;
            let log_state = state.clone();
            let log = Function::new(ctx.clone(), move |ctx: Ctx<'_>, line: String| -> rquickjs::Result<()> {
                let mut state = log_state.borrow_mut();
                let bytes = line.len().saturating_add(1);
                if bytes > limits.output_bytes.saturating_sub(state.output_bytes) {
                    state.fail(ErrorKind::OutputLimit, "Console output exceeds output_bytes; log less data");
                    return Err(Exception::throw_message(&ctx, "Console output limit exceeded"));
                }
                state.output_bytes += bytes;
                state.output.push(line);
                Ok(())
            })?;
            let finish_state = state.clone();
            let finish = Function::new(ctx.clone(), move |ctx: Ctx<'_>, json: Option<String>| -> rquickjs::Result<String> {
                let Some(json) = json else {
                    finish_state.borrow_mut().fail(ErrorKind::NonJsonResult, "Return value is not JSON serialisable");
                    return Err(Exception::throw_message(&ctx, "Return value is not JSON serialisable"));
                };
                if json.len() > limits.final_result_bytes {
                    finish_state.borrow_mut().fail(ErrorKind::FinalResultLimit, "Return value exceeds final_result_bytes");
                    return Err(Exception::throw_message(&ctx, "Final result limit exceeded"));
                }
                Ok(json)
            })?;
            let bootstrap: Function = ctx.eval(include_str!("bootstrap.js"))?;
            // Global collisions are rejected before evaluating any user code.
            for name in host.keys() {
                let root = name.split('.').next().unwrap();
                if root == "console" || ctx.globals().contains_key(root)? {
                    state.borrow_mut().fail(ErrorKind::InvalidApi, "Host namespace collides with a JavaScript global");
                    return Err(Exception::throw_message(&ctx, "Invalid host namespace"));
                }
            }
            let names: Vec<String> = host.keys().cloned().collect();
            let promise: Promise = bootstrap.call((dispatch, log, finish, source, names))?;
            loop {
                if let Some(message) = clock.exceeded(limits) {
                    state.borrow_mut().fail(ErrorKind::TimeLimit, message);
                    return Err(Exception::throw_message(&ctx, message));
                }
                if state.borrow().failure.is_some() {
                    return Err(Exception::throw_message(&ctx, "Sandbox limit exceeded"));
                }
                if let Some(result) = promise.result::<String>() {
                    let json = result?;
                    return serde_json::from_str(&json).map_err(|_| {
                        state.borrow_mut().fail(ErrorKind::NonJsonResult, "Return supported JSON with nesting depth at most 128");
                        Exception::throw_message(&ctx, "Invalid final JSON")
                    });
                }
                if !ctx.execute_pending_job() {
                    state.borrow_mut().fail(ErrorKind::PendingPromise, "Script awaits a promise that cannot resolve; no external event loop exists");
                    return Err(Exception::throw_message(&ctx, "Unresolved promise"));
                }
            }
        })();
        // Reading a diagnostic can execute a user-defined message getter.
        result.map_err(|error| js_failure(&ctx, error))
    })
}

fn js_failure(ctx: &Ctx<'_>, error: rquickjs::Error) -> Failure {
    if matches!(error, rquickjs::Error::Allocation) {
        return (
            ErrorKind::MemoryLimit,
            "QuickJS allocation failed; increase memory_bytes".into(),
        );
    }
    let value = ctx.catch();
    let message = value
        .as_exception()
        .and_then(|e| e.message())
        .or_else(|| value.as_string().and_then(|s| s.to_string().ok()))
        .unwrap_or_else(|| error.to_string());
    // Messages are untrusted, including messages returned by host callbacks.
    // Only native allocation errors and sticky bridge state identify limits.
    (ErrorKind::JavaScript, message.chars().take(2048).collect())
}

struct LimitedWriter {
    bytes: Vec<u8>,
    limit: usize,
}
impl Write for LimitedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(io::Error::other("JSON size limit exceeded"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn bounded_json(value: &Value, limit: usize) -> Result<String, serde_json::Error> {
    let mut writer = LimitedWriter {
        bytes: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut writer, value)?;
    Ok(String::from_utf8(writer.bytes).expect("serde_json emits UTF-8"))
}
