use serde_json::{json, Value};
use stagecoach_sandbox::{ErrorKind, HostApi, Limits, Outcome, Sandbox};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

fn api() -> HostApi {
    let mut api = HostApi::new();
    api.insert("mail.search".into(), Rc::new(Ok));
    api.insert(
        "calendar.events".into(),
        Rc::new(|_| Ok(json!([{"id": 7}]))),
    );
    api.insert(
        "mail.fail".into(),
        Rc::new(|_| Err("backend unavailable".into())),
    );
    api
}
fn run(source: &str) -> Outcome {
    Sandbox::run(source, &api(), Limits::default())
}
fn value(outcome: Outcome) -> Value {
    match outcome {
        Outcome::Success { result, .. } => result,
        other => panic!("{other:?}"),
    }
}
fn error(source: &str, limits: Limits, expected: ErrorKind) {
    match Sandbox::run(source, &api(), limits) {
        Outcome::Error { kind, message, .. } => assert_eq!(kind, expected, "{source}: {message}"),
        other => panic!("Expected {expected:?}, got {other:?}"),
    }
}
/// A host with one counting entry per name, each answering `reply`.
fn counting_host(
    reply: impl Fn() -> Result<Value, String> + 'static,
) -> (HostApi, Rc<Cell<usize>>) {
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
    let mut host = HostApi::new();
    host.insert(
        "call".into(),
        Rc::new(move |_| {
            seen.set(seen.get() + 1);
            reply()
        }),
    );
    (host, calls)
}
const JS_SPIN: Duration = Duration::from_millis(30);
fn js_time(source: &str, kind: ErrorKind) {
    let before = Instant::now();
    error(
        source,
        Limits {
            js_time: JS_SPIN,
            ..Limits::default()
        },
        kind,
    );
    assert!(before.elapsed() < Duration::from_secs(2), "{source}");
}
#[test]
fn json_round_trip_nested_async_functions_and_console() {
    assert_eq!(run("console.log('hello', {a: 2}); return {mail: await mail.search({text: 'é', a: [null, true]}), events: await calendar.events()};"), Outcome::Success {
        result: json!({"mail": {"text": "é", "a": [null, true]}, "events": [{"id": 7}]}),
        output: vec!["hello {\"a\":2}".into()],
    });
}
#[test]
fn host_errors_are_catchable() {
    assert_eq!(
        value(run(
            "try { await mail.fail({}); } catch (e) { return e.message; }"
        )),
        json!("backend unavailable")
    );
}
#[test]
fn javascript_time_limit_interrupts_scripts_wherever_they_spin() {
    // Synchronous loops, microtask chains, getters that run while the host call's
    // arguments are read, and getters the runtime itself touches when reporting an
    // error are all JavaScript time.
    for source in [
        "while (true) {}",
        "while (true) { await Promise.resolve(); }",
        "return await mail.search({get x() {while(true) {}}});",
        "const e = new Error('x'); Object.defineProperty(e, 'message', {get(){while(true){}}}); throw e;",
    ] {
        js_time(source, ErrorKind::TimeLimit);
    }
}
#[test]
fn memory_limit() {
    // A huge string allocation and an ever-growing object array are both refusals.
    for source in [
        "return 'x'.repeat(32 * 1024 * 1024);",
        "let a = []; while(true) a.push({x: a.length});",
    ] {
        error(
            source,
            Limits {
                memory_bytes: 1024 * 1024,
                ..Limits::default()
            },
            ErrorKind::JavaScript,
        );
    }
}
#[test]
fn memory_budget_below_the_floor_fails_cleanly_and_at_the_floor_initialises() {
    error(
        "return 1;",
        Limits {
            memory_bytes: 1,
            ..Limits::default()
        },
        ErrorKind::MemoryLimit,
    );
    assert_eq!(
        value(Sandbox::run(
            "return 1;",
            &api(),
            Limits {
                memory_bytes: 512 * 1024,
                ..Limits::default()
            }
        )),
        json!(1)
    );
}
#[test]
fn native_stack_guard_stops_recursion_without_trusting_its_message() {
    error(
        "function f() { return f() + 1; } return f();",
        Limits {
            stack_bytes: 64 * 1024,
            ..Limits::default()
        },
        ErrorKind::JavaScript,
    );
}
#[test]
fn caught_stack_overflow_preserves_other_limits_and_allows_continuation() {
    // Once caught, a stack overflow is an ordinary RangeError: the run goes on under
    // every other limit, and a later host call still succeeds.
    let prefix = "try { function f() { return f()+1; } f(); } catch(e) { if (!(e instanceof RangeError)) throw e; } ";
    for (tail, limits, kind) in [
        (
            "while(true) {}",
            Limits {
                js_time: JS_SPIN,
                ..Limits::default()
            },
            ErrorKind::TimeLimit,
        ),
        (
            "return 'x'.repeat(32*1024*1024);",
            Limits {
                memory_bytes: 1024 * 1024,
                ..Limits::default()
            },
            ErrorKind::JavaScript,
        ),
        (
            "return await mail.search(null);",
            Limits {
                host_calls: 0,
                ..Limits::default()
            },
            ErrorKind::HostCallLimit,
        ),
        (
            "return await mail.search('large');",
            Limits {
                argument_bytes: 1,
                ..Limits::default()
            },
            ErrorKind::ArgumentLimit,
        ),
        (
            "return await mail.search('large');",
            Limits {
                host_result_bytes: 1,
                ..Limits::default()
            },
            ErrorKind::HostResultLimit,
        ),
        (
            "return 'large';",
            Limits {
                final_result_bytes: 1,
                ..Limits::default()
            },
            ErrorKind::FinalResultLimit,
        ),
        (
            "console.log('large'); return null;",
            Limits {
                output_bytes: 1,
                ..Limits::default()
            },
            ErrorKind::OutputLimit,
        ),
    ] {
        error(&format!("{prefix}{tail}"), limits, kind);
    }
    assert_eq!(
        value(run(&format!("{prefix}return await mail.search(1);"))),
        json!(1)
    );
}
#[test]
fn host_call_limit_is_sticky_and_blocks_further_callbacks() {
    let (api, calls) = counting_host(|| Ok(Value::Null));
    let result = Sandbox::run(
        "for (let i=0;i<10;i++) { try { await call(); } catch {} } return 1;",
        &api,
        Limits {
            host_calls: 2,
            ..Limits::default()
        },
    );
    assert!(
        matches!(
            result,
            Outcome::Error {
                kind: ErrorKind::HostCallLimit,
                ..
            }
        ),
        "{result:?}"
    );
    assert_eq!(calls.get(), 2);
}
#[test]
fn byte_limits_fail_closed_even_when_caught() {
    // Each limit has its own error kind, and catching the host error does not rescue
    // the run: the oversized result or error still ends it.
    for (source, limit, kind) in [
        (
            "try { await mail.search('1234'); } catch {} return 1;",
            Limits {
                argument_bytes: 5,
                ..Limits::default()
            },
            ErrorKind::ArgumentLimit,
        ),
        (
            "return await calendar.events();",
            Limits {
                host_result_bytes: 3,
                ..Limits::default()
            },
            ErrorKind::HostResultLimit,
        ),
        (
            "try { await mail.fail(); } catch {} return 1;",
            Limits {
                host_result_bytes: 3,
                ..Limits::default()
            },
            ErrorKind::HostResultLimit,
        ),
        (
            "return '1234';",
            Limits {
                final_result_bytes: 5,
                ..Limits::default()
            },
            ErrorKind::FinalResultLimit,
        ),
    ] {
        error(source, limit, kind);
    }
}
#[test]
fn output_limit_retains_only_bounded_lines() {
    assert!(
        matches!(Sandbox::run("console.log('é'); console.log('x'); return 1;", &api(), Limits { output_bytes: 4, ..Limits::default() }), Outcome::Error { kind: ErrorKind::OutputLimit, output, .. } if output == vec!["é"])
    );
}
#[test]
fn exact_byte_boundaries() {
    let result = Sandbox::run(
        "console.log('é'); return await mail.search('é');",
        &api(),
        Limits {
            argument_bytes: 4,
            host_result_bytes: 4,
            final_result_bytes: 4,
            output_bytes: 3,
            host_calls: 1,
            ..Limits::default()
        },
    );
    assert_eq!(value(result), json!("é"));
}
#[test]
fn global_inventory_exposes_no_host_node_or_clock_capabilities() {
    let globals = value(run("return Object.getOwnPropertyNames(globalThis).sort();"));
    assert_eq!(
        globals,
        json!([
            "AggregateError",
            "Array",
            "AsyncDisposableStack",
            "BigInt",
            "Boolean",
            "DisposableStack",
            "Error",
            "EvalError",
            "Function",
            "Infinity",
            "InternalError",
            "Iterator",
            "JSON",
            "Math",
            "NaN",
            "Number",
            "Object",
            "Promise",
            "RangeError",
            "ReferenceError",
            "Reflect",
            "String",
            "SuppressedError",
            "Symbol",
            "SyntaxError",
            "TypeError",
            "URIError",
            "calendar",
            "console",
            "decodeURI",
            "decodeURIComponent",
            "encodeURI",
            "encodeURIComponent",
            "escape",
            "eval",
            "globalThis",
            "isFinite",
            "isNaN",
            "mail",
            "parseFloat",
            "parseInt",
            "queueMicrotask",
            "undefined",
            "unescape"
        ])
    );
    assert_eq!(value(run("return [typeof process, typeof require, typeof fetch, typeof XMLHttpRequest, typeof WebSocket, typeof setTimeout, typeof setInterval, typeof std, typeof os, typeof Date, typeof performance];")), json!(vec!["undefined"; 11]));
}
#[test]
fn dynamic_import_has_no_loader_and_dynamic_code_stays_inside_quickjs() {
    assert_eq!(
        value(run(
            "try { await import('file:///etc/passwd'); } catch { return 'blocked'; }"
        )),
        json!("blocked")
    );
    assert_eq!(value(run("return [eval('1+2'), Function('return 4')(), typeof Math.random, Function('return typeof process')()];")), json!([3, 4, "function", "undefined"]));
}
#[test]
fn prototype_changes_cannot_touch_the_host_api_or_skip_the_result_limit() {
    assert_eq!(value(run("Object.prototype.evil = 1; let n = 0; try { mail.search = ()=>1; } catch {n++} try { Object.setPrototypeOf(mail, {}); } catch {n++} try { mail.extra=()=>1; } catch {n++} return [n, Object.getPrototypeOf(mail), typeof mail.evil, await mail.search(2)];")), json!([3, null, "undefined", 2]));
    error(
        "Promise.prototype.then = function() {return Promise.resolve('1')}; return '1234';",
        Limits {
            final_result_bytes: 5,
            ..Limits::default()
        },
        ErrorKind::FinalResultLimit,
    );
}
#[test]
fn throwing_getters_and_malformed_source_never_reach_the_host() {
    let (host, calls) = counting_host(|| Ok(Value::Null));
    let result = Sandbox::run(
        "try { await call({get value() {throw new Error('bad getter')}}); } catch (e) { return e.message; }",
        &host, Limits::default(),
    );
    assert_eq!(value(result), json!("bad getter"));
    assert_eq!(calls.get(), 0);
    // Source that does not compile cannot have called anything while compiling.
    assert!(matches!(
        Sandbox::run("}); call(); (async function(){", &host, Limits::default()),
        Outcome::Error {
            kind: ErrorKind::JavaScript,
            ..
        }
    ));
    assert_eq!(calls.get(), 0);
}
#[test]
fn fresh_runtime_and_deterministic_result() {
    assert_eq!(
        value(run(
            "globalThis.secret = 1; Object.prototype.secret = 2; return 3;"
        )),
        json!(3)
    );
    for _ in 0..3 {
        assert_eq!(
            value(run(
                "return [typeof secret, typeof ({}).secret, [1,2,3].map(x=>x*2)];"
            )),
            json!(["undefined", "undefined", [2, 4, 6]])
        );
    }
}
#[test]
fn pending_promises_and_unusable_results_are_reported() {
    error(
        "await new Promise(()=>{}); return 1;",
        Limits::default(),
        ErrorKind::PendingPromise,
    );
    error(
        "return undefined;",
        Limits::default(),
        ErrorKind::NonJsonResult,
    );
    error(
        "let x={};x.x=x;return x;",
        Limits::default(),
        ErrorKind::JavaScript,
    );
}
#[test]
fn api_names_are_validated() {
    for name in [
        "mail.__proto__.x",
        "mail.constructor",
        "bad-name",
        "",
        "Object.x",
        "console.x",
        "mail",
    ] {
        // `mail` beside the fixture's `mail.search` is a conflict, like a malformed name.
        let mut host = if name == "mail" {
            api()
        } else {
            HostApi::new()
        };
        host.insert(name.into(), Rc::new(Ok));
        assert!(
            matches!(
                Sandbox::run("return 1;", &host, Limits::default()),
                Outcome::Error {
                    kind: ErrorKind::InvalidApi,
                    ..
                }
            ),
            "{name}"
        );
    }
}
#[test]
fn zero_limits_are_not_unlimited() {
    for (source, limit, kind) in [
        (
            "return 1;",
            Limits {
                memory_bytes: 0,
                ..Limits::default()
            },
            ErrorKind::InvalidLimits,
        ),
        (
            "return 1;",
            Limits {
                stack_bytes: 0,
                ..Limits::default()
            },
            ErrorKind::InvalidLimits,
        ),
        (
            "return 1;",
            Limits {
                js_time: Duration::ZERO,
                ..Limits::default()
            },
            ErrorKind::TimeLimit,
        ),
        (
            "return 1;",
            Limits {
                wall_time: Duration::ZERO,
                ..Limits::default()
            },
            ErrorKind::TimeLimit,
        ),
        (
            "return await mail.search(null);",
            Limits {
                host_calls: 0,
                ..Limits::default()
            },
            ErrorKind::HostCallLimit,
        ),
        (
            "console.log(''); return 1;",
            Limits {
                output_bytes: 0,
                ..Limits::default()
            },
            ErrorKind::OutputLimit,
        ),
    ] {
        error(source, limit, kind);
    }
}
#[test]
fn trusted_host_panic_is_reported() {
    let mut host = HostApi::new();
    host.insert("panic".into(), Rc::new(|_| panic!("fake callback panic")));
    assert!(matches!(
        Sandbox::run("return await panic();", &host, Limits::default()),
        Outcome::Error {
            kind: ErrorKind::HostPanic,
            ..
        }
    ));
}
#[test]
fn callback_overrun_blocks_all_further_dispatch() {
    for reply in [Ok(Value::Null), Err("fake service failure".to_owned())] {
        let calls = Rc::new(Cell::new(0));
        let seen = calls.clone();
        let mut host = HostApi::new();
        host.insert(
            "slow".into(),
            Rc::new(move |_| {
                seen.set(seen.get() + 1);
                std::thread::sleep(Duration::from_millis(100));
                reply.clone()
            }),
        );
        let after = Rc::new(Cell::new(0));
        let seen = after.clone();
        host.insert(
            "after".into(),
            Rc::new(move |_| {
                seen.set(seen.get() + 1);
                Ok(Value::Null)
            }),
        );
        assert!(matches!(
            Sandbox::run(
                "try { await slow(); } catch {} return await after();",
                &host,
                Limits {
                    wall_time: Duration::from_millis(50),
                    ..Limits::default()
                }
            ),
            Outcome::Error {
                kind: ErrorKind::TimeLimit,
                ..
            }
        ));
        assert_eq!(calls.get(), 1);
        assert_eq!(after.get(), 0);
    }
}
#[test]
fn messages_cannot_impersonate_resource_or_serialization_errors() {
    // A script (or a real engine error whose message the script rewrote) that throws the
    // text of a resource error, and a host that returns it, both stay ordinary
    // JavaScript errors with their message intact — never a stack, memory or
    // serialization verdict.
    for message in [
        "out of memory: backend unavailable",
        "stack overflow",
        "Maximum call stack size exceeded",
        "not JSON serialisable",
    ] {
        let literal = serde_json::to_string(message).unwrap();
        for source in [
            format!("throw new Error({literal});"),
            format!("throw {literal};"),
            format!("throw new RangeError({literal});"),
        ] {
            error(&source, Limits::default(), ErrorKind::JavaScript);
        }
        let mut host = HostApi::new();
        host.insert("fail".into(), Rc::new(move |_| Err(message.into())));
        assert!(
            matches!(Sandbox::run("return await fail();", &host, Limits::default()),
            Outcome::Error {kind: ErrorKind::JavaScript, message: actual, ..} if actual == message)
        );
    }
    error("try { new Array(-1); } catch(e) { e.message = 'Maximum call stack size exceeded'; throw e; }",
        Limits::default(), ErrorKind::JavaScript);
}
#[test]
fn slow_host_calls_errors_and_panics_do_not_consume_javascript_budget() {
    // Each host call outlasts the explicit JavaScript budget several times over: the
    // run still succeeds (or reports the host's own error), so host time is not JS time.
    const HOST_DELAY: Duration = Duration::from_millis(800);
    let limits = Limits {
        js_time: Duration::from_millis(500),
        ..Limits::default()
    };
    let (host, calls) = counting_host(|| {
        std::thread::sleep(HOST_DELAY);
        Ok(json!([]))
    });
    let before = Instant::now();
    assert_eq!(
        value(Sandbox::run(
            "await call(); return await call();",
            &host,
            limits,
        )),
        json!([])
    );
    assert_eq!(calls.get(), 2);
    assert!(before.elapsed() >= 2 * HOST_DELAY);
    for panics in [false, true] {
        let (host, _) = counting_host(move || {
            std::thread::sleep(HOST_DELAY);
            assert!(!panics, "injected host panic");
            Err("backend unavailable".into())
        });
        let outcome = Sandbox::run(
            "try { await call(); } catch (e) { return e.message; }",
            &host,
            limits,
        );
        if panics {
            assert!(matches!(
                outcome,
                Outcome::Error {
                    kind: ErrorKind::HostPanic,
                    ..
                }
            ));
        } else {
            assert_eq!(value(outcome), json!("backend unavailable"));
        }
    }
}
#[test]
fn whole_run_deadline_interrupts_scripts_and_host_waits() {
    let before = Instant::now();
    let outcome = Sandbox::run(
        "while (true) { await Promise.resolve(); }",
        &api(),
        Limits {
            wall_time: JS_SPIN,
            ..Limits::default()
        },
    );
    assert!(
        matches!(outcome, Outcome::Error { kind: ErrorKind::TimeLimit, message, .. } if message.contains("Whole-run"))
    );
    assert!(before.elapsed() < Duration::from_secs(2));
    let mut host = HostApi::new();
    host.insert(
        "wait".into(),
        Rc::new(|_| {
            std::thread::sleep(Duration::from_millis(20));
            Ok(Value::Null)
        }),
    );
    let before = Instant::now();
    let outcome = Sandbox::run(
        "while (true) { await wait(); }",
        &host,
        Limits {
            wall_time: Duration::from_millis(100),
            ..Limits::default()
        },
    );
    assert!(
        matches!(outcome, Outcome::Error { kind: ErrorKind::TimeLimit, message, .. } if message.contains("Whole-run"))
    );
    assert!(before.elapsed() < Duration::from_secs(2));
}
#[test]
fn host_wait_does_not_reset_javascript_budget() {
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
    let mut host = HostApi::new();
    host.insert(
        "wait".into(),
        Rc::new(move |_| {
            seen.set(seen.get() + 1);
            std::thread::sleep(Duration::from_millis(2));
            Ok(Value::Null)
        }),
    );
    let outcome = Sandbox::run(
        "while (true) { for (let i = 0; i < 100000; i++) {} await wait(); }",
        &host,
        Limits {
            js_time: Duration::from_millis(250),
            wall_time: Duration::from_secs(3),
            host_calls: 10000,
            ..Limits::default()
        },
    );
    assert!(
        matches!(&outcome, Outcome::Error { kind: ErrorKind::TimeLimit, message, .. } if message.contains("JavaScript")),
        "{outcome:?}"
    );
    assert!(calls.get() > 1, "budget must span multiple JS segments");
}
