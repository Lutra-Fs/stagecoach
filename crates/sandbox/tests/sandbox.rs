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
fn time_limit_infinite_loop() {
    let before = Instant::now();
    error(
        "while (true) {}",
        Limits {
            js_time: Duration::from_millis(30),
            ..Limits::default()
        },
        ErrorKind::TimeLimit,
    );
    assert!(before.elapsed() < Duration::from_secs(2));
}
#[test]
fn time_limit_infinite_promise_chain() {
    error(
        "while (true) { await Promise.resolve(); }",
        Limits {
            js_time: Duration::from_millis(30),
            ..Limits::default()
        },
        ErrorKind::TimeLimit,
    );
}
#[test]
fn memory_limit_huge_string() {
    error(
        "return 'x'.repeat(32 * 1024 * 1024);",
        Limits {
            memory_bytes: 1024 * 1024,
            ..Limits::default()
        },
        ErrorKind::JavaScript,
    );
}
#[test]
fn memory_limit_objects() {
    error(
        "let a = []; while(true) a.push({x: a.length});",
        Limits {
            memory_bytes: 1024 * 1024,
            ..Limits::default()
        },
        ErrorKind::JavaScript,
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
fn host_call_limit_is_sticky_and_blocks_further_callbacks() {
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
    let mut api = HostApi::new();
    api.insert(
        "call".into(),
        Rc::new(move |_| {
            seen.set(seen.get() + 1);
            Ok(Value::Null)
        }),
    );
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
fn argument_limit() {
    error(
        "try { await mail.search('1234'); } catch {} return 1;",
        Limits {
            argument_bytes: 5,
            ..Limits::default()
        },
        ErrorKind::ArgumentLimit,
    );
}
#[test]
fn host_result_limit() {
    error(
        "return await calendar.events();",
        Limits {
            host_result_bytes: 3,
            ..Limits::default()
        },
        ErrorKind::HostResultLimit,
    );
}
#[test]
fn host_error_size_limit() {
    error(
        "try { await mail.fail(); } catch {} return 1;",
        Limits {
            host_result_bytes: 3,
            ..Limits::default()
        },
        ErrorKind::HostResultLimit,
    );
}
#[test]
fn final_result_limit() {
    error(
        "return '1234';",
        Limits {
            final_result_bytes: 5,
            ..Limits::default()
        },
        ErrorKind::FinalResultLimit,
    );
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
fn unavailable_environment() {
    assert_eq!(value(run("return [typeof process, typeof require, typeof fetch, typeof XMLHttpRequest, typeof WebSocket, typeof setTimeout, typeof setInterval, typeof std, typeof os, typeof Date, typeof performance];")), json!(vec!["undefined"; 11]));
}
#[test]
fn dynamic_import_has_no_loader() {
    assert_eq!(
        value(run(
            "try { await import('file:///etc/passwd'); } catch { return 'blocked'; }"
        )),
        json!("blocked")
    );
}
#[test]
fn prototype_pollution_cannot_replace_or_extend_host_api() {
    assert_eq!(value(run("Object.prototype.evil = 1; let n = 0; try { mail.search = ()=>1; } catch {n++} try { Object.setPrototypeOf(mail, {}); } catch {n++} try { mail.extra=()=>1; } catch {n++} return [n, Object.getPrototypeOf(mail), typeof mail.evil, await mail.search(2)];")), json!([3, null, "undefined", 2]));
}
#[test]
fn throwing_getter_never_calls_host() {
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
    let mut host = HostApi::new();
    host.insert(
        "call".into(),
        Rc::new(move |_| {
            seen.set(seen.get() + 1);
            Ok(Value::Null)
        }),
    );
    let result = Sandbox::run(
        "try { await call({get value() {throw new Error('bad getter')}}); } catch (e) { return e.message; }",
        &host, Limits::default(),
    );
    assert_eq!(value(result), json!("bad getter"));
    assert_eq!(calls.get(), 0);
}

#[test]
fn looping_getter_is_interrupted() {
    error(
        "return await mail.search({get x() {while(true) {}}});",
        Limits {
            js_time: Duration::from_millis(30),
            ..Limits::default()
        },
        ErrorKind::TimeLimit,
    );
}
#[test]
fn prototype_changes_cannot_skip_result_limit() {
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
fn pending_promise_is_reported() {
    error(
        "await new Promise(()=>{}); return 1;",
        Limits::default(),
        ErrorKind::PendingPromise,
    );
}
#[test]
fn non_json_return_and_cycles_are_reported() {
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
    ] {
        let mut host = HostApi::new();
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
    let mut host = api();
    host.insert("mail".into(), Rc::new(Ok));
    assert!(matches!(
        Sandbox::run("return 1;", &host, Limits::default()),
        Outcome::Error {
            kind: ErrorKind::InvalidApi,
            ..
        }
    ));
}
#[test]
fn zero_limits_are_not_unlimited() {
    error(
        "return 1;",
        Limits {
            memory_bytes: 0,
            ..Limits::default()
        },
        ErrorKind::InvalidLimits,
    );
    error(
        "return 1;",
        Limits {
            stack_bytes: 0,
            ..Limits::default()
        },
        ErrorKind::InvalidLimits,
    );
    error(
        "return 1;",
        Limits {
            js_time: Duration::ZERO,
            ..Limits::default()
        },
        ErrorKind::TimeLimit,
    );
    error(
        "return 1;",
        Limits {
            wall_time: Duration::ZERO,
            ..Limits::default()
        },
        ErrorKind::TimeLimit,
    );
    error(
        "return await mail.search(null);",
        Limits {
            host_calls: 0,
            ..Limits::default()
        },
        ErrorKind::HostCallLimit,
    );
    error(
        "console.log(''); return 1;",
        Limits {
            output_bytes: 0,
            ..Limits::default()
        },
        ErrorKind::OutputLimit,
    );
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
fn global_inventory() {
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
}

#[test]
fn malformed_function_body_is_rejected() {
    error(
        "}); globalThis.escaped = 1; (async function(){",
        Limits::default(),
        ErrorKind::JavaScript,
    );
}
#[test]
fn tiny_memory_budget_fails_cleanly() {
    error(
        "return 1;",
        Limits {
            memory_bytes: 1,
            ..Limits::default()
        },
        ErrorKind::MemoryLimit,
    );
}

#[test]
fn malformed_source_cannot_call_host_during_compilation() {
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
    let mut host = HostApi::new();
    host.insert(
        "call".into(),
        Rc::new(move |_| {
            seen.set(seen.get() + 1);
            Ok(Value::Null)
        }),
    );
    assert!(matches!(
        Sandbox::run("}); call(); (async function(){", &host, Limits::default()),
        Outcome::Error { .. }
    ));
    assert_eq!(calls.get(), 0);
}
#[test]
fn caught_stack_guard_allows_continuation() {
    assert_eq!(
        value(run(
            "try { function f() {return f()+1}; f(); } catch(e) { if (!(e instanceof RangeError)) throw e; } return await mail.search(1);"
        )),
        json!(1)
    );
}
#[test]
fn lowest_supported_memory_budget_initialises() {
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
fn script_messages_cannot_impersonate_resource_or_serialization_errors() {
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
    }
}
#[test]
fn host_messages_cannot_impersonate_resource_errors() {
    for message in [
        "out of memory",
        "stack overflow",
        "Maximum call stack size exceeded",
        "not JSON serialisable",
    ] {
        let mut host = HostApi::new();
        host.insert("fail".into(), Rc::new(move |_| Err(message.into())));
        assert!(
            matches!(Sandbox::run("return await fail();", &host, Limits::default()),
            Outcome::Error {kind: ErrorKind::JavaScript, message: actual, ..} if actual == message)
        );
    }
}
#[test]
fn time_exhaustion_in_error_message_getter_is_sticky() {
    error("const e = new Error('x'); Object.defineProperty(e, 'message', {get(){while(true){}}}); throw e;",
        Limits {js_time: Duration::from_millis(30), ..Limits::default()}, ErrorKind::TimeLimit);
}

#[test]
fn caught_stack_overflow_preserves_other_limits() {
    let prefix = "try { function f() { return f()+1; } f(); } catch(e) { if (!(e instanceof RangeError)) throw e; } ";
    for (tail, limits, kind) in [
        (
            "while(true) {}",
            Limits {
                js_time: Duration::from_millis(30),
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
}

#[test]
fn engine_range_error_with_forged_stack_message_is_not_a_stack_limit() {
    error("try { new Array(-1); } catch(e) { e.message = 'Maximum call stack size exceeded'; throw e; }",
        Limits::default(), ErrorKind::JavaScript);
}

#[test]
fn dynamic_code_and_random_remain_inside_quickjs() {
    assert_eq!(value(run("return [eval('1+2'), Function('return 4')(), typeof Math.random, Function('return typeof process')()];")), json!([3, 4, "function", "undefined"]));
}

#[test]
fn slow_host_calls_do_not_consume_javascript_budget() {
    let mut host = HostApi::new();
    host.insert(
        "calendar.calendars".into(),
        Rc::new(|_| {
            std::thread::sleep(Duration::from_millis(2500));
            Ok(json!([]))
        }),
    );
    let before = Instant::now();
    assert_eq!(
        value(Sandbox::run(
            "await calendar.calendars(); return await calendar.calendars();",
            &host,
            Limits::default(),
        )),
        json!([])
    );
    assert!(before.elapsed() >= Duration::from_secs(5));
}

#[test]
fn endless_host_wait_loop_reaches_whole_run_deadline() {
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
    let mut host = HostApi::new();
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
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

#[test]
fn slow_host_errors_and_panics_do_not_consume_javascript_budget() {
    for panics in [false, true] {
        let mut host = HostApi::new();
        host.insert(
            "fail".into(),
            Rc::new(move |_| {
                std::thread::sleep(Duration::from_millis(1100));
                assert!(!panics, "injected host panic");
                Err("backend unavailable".into())
            }),
        );
        let outcome = Sandbox::run(
            "try { await fail(); } catch (e) { return e.message; }",
            &host,
            Limits::default(),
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
fn wall_limit_also_interrupts_javascript() {
    let outcome = Sandbox::run(
        "while (true) { await Promise.resolve(); }",
        &api(),
        Limits {
            wall_time: Duration::from_millis(30),
            ..Limits::default()
        },
    );
    assert!(
        matches!(outcome, Outcome::Error { kind: ErrorKind::TimeLimit, message, .. } if message.contains("Whole-run"))
    );
}
