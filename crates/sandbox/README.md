# stagecoach-sandbox

Synchronous, fresh-per-call QuickJS execution. Only `rquickjs`, `serde`, and
`serde_json` are direct dependencies. No stagecoach types or mailbox knowledge.

```rust
use stagecoach_sandbox::{HostApi, Limits, Sandbox};
use std::rc::Rc;
let mut host = HostApi::new();
host.insert("mail.search".into(), Rc::new(|argument| Ok(argument)));
let outcome = Sandbox::run(
    "console.log('searching'); return await mail.search({query: 'invoice'});",
    &host,
    Limits::default(),
);
```

`HostApi` is an ordered table of `Rc<dyn Fn(Value) -> Result<Value, String>>`.
Functions accept one JSON argument (zero arguments means `null`). More than one
argument is rejected. Dotted paths install nested, frozen, null-prototype
namespaces. Functions are frozen and have null prototypes. Invalid names,
prototype-related names, path collisions, and existing global collisions fail
before user code runs. Callbacks are synchronous; JS wrappers return promises.
Callback error strings become catchable `Error` messages. Host panics are
reported as `HostPanic` (normal Rust panic hooks still run).

The source is a strict async function body with an explicit JSON-serialisable
return value. JSON uses standard `JSON.stringify` semantics: object properties
with undefined/function/symbol values are omitted; those array entries become
null; NaN/Infinity become null; `toJSON` and getters run inside QuickJS limits.
A top-level undefined/function/symbol return fails; cycles and BigInt fail.
The Rust JSON parser accepts nesting through its normal depth limit of 128.

`console.log` joins string arguments and JSON-encoded other arguments with spaces.
Output is a vector of complete lines, including on failure. One UTF-8 newline
byte per line counts toward the output budget; the rejected line is not retained.

## Limits and trust boundary

- `js_time`: execution budget (default 1 second), measured as elapsed time minus
  time inside host callbacks. Setup, JSON conversion and diagnostic extraction
  also count. This is an elapsed execution budget, not OS thread CPU accounting.
  Interrupt checks and checks between jobs/calls stop loops and promise chains.
- `wall_time`: whole-run elapsed limit (default 120 seconds), including callbacks.
  No new callback starts after either deadline. A callback overrun ends the run
  with `TimeLimit` when control returns. Native host code is not preempted.
- `memory_bytes`: QuickJS's own `set_memory_limit` (default 16 MiB). Minimum
  supported budget is 512 KiB; lower budgets return `MemoryLimit` before context
  creation. Rust/host memory is not covered. Native allocation errors report
  `MemoryLimit`; ordinary JS allocation exceptions report `JavaScript` and can be
  caught by scripts. There is no custom allocator or sticky allocation tracking.
- `stack_bytes`: QuickJS native stack guard. Exhaustion throws an ordinary,
  catchable RangeError. A script may catch it and continue, including calling the
  host, still bound by time, memory, host-call count and all size limits.
  Configure this below the calling thread's stack capacity, leaving room for Rust.
  **Integration decision:** uncaught exhaustion returns
  `JavaScript`. The requested `StackLimit` classification cannot be authenticated
  through the unpatched engine API; see below.
- `host_calls`: count of dispatched callbacks; subsequent calls are blocked.
- `argument_bytes`, `host_result_bytes`, `final_result_bytes`: UTF-8 encoded JSON
  sizes. Host error messages also use `host_result_bytes`. Results are serialized
  into a bounded Rust writer. JS serialization is additionally memory/time bound.
- `output_bytes`: total captured log bytes as described above.

Bridge and time violations are sticky: catching a JS exception cannot turn the
run into Success. Diagnostics are capped at 2,048 Unicode characters. Reading an
exception message can execute a getter, which is still subject to the deadlines.
Stack exceptions and JS allocation exceptions have no trusted classification
signal, so they remain `JavaScript` errors; exception text is not used to classify
resource failures. `StackLimit` is reserved and is not emitted.
Memory and stack zero values are invalid, not unlimited. Other zero budgets permit
no usage of that resource.

**Callbacks are trusted capabilities.** Their I/O and Rust allocations must have
caller-enforced limits. An in-process synchronous `Fn` cannot safely be preempted;
a callback exceeding the deadline is reported after it returns. It can perform
effects after that deadline; `TimeLimit` does not imply that late effects did not
occur or that any effects were rolled back. A callback that never returns prevents
`run` from returning. This is the approved trusted-callback contract; the caller
must configure its own I/O deadlines. No process isolation or background worker
is used.

Callbacks must not re-enter this runtime. Script execution stops when its final
promise settles. Detached jobs are discarded with the runtime; no jobs survive a
run. An awaited promise with no runnable jobs produces `PendingPromise`. Host
state and effects deliberately survive: a fresh JS runtime is not a host rollback.

## Exact globals

With rquickjs 0.14 and the selected base/Eval/Json/Promise intrinsics, these own
global property names exist (the inventory is regression-tested):

```
AggregateError Array AsyncDisposableStack BigInt Boolean DisposableStack Error
EvalError Function Infinity InternalError Iterator JSON Math NaN Number Object
Promise RangeError ReferenceError Reflect String SuppressedError Symbol SyntaxError
TypeError URIError console decodeURI decodeURIComponent encodeURI encodeURIComponent
escape eval globalThis isFinite isNaN parseFloat parseInt queueMicrotask undefined
unescape
```

In addition there are the caller-supplied root namespaces (e.g. `mail`, `calendar`).
`Function`, `eval`, generator constructors and `Math.random` remain available.
Dynamic code has the same capabilities and resource limits as the original script.
`queueMicrotask` only enqueues jobs in this runtime; it is not an external timer.

No Date, performance clock, filesystem, environment, process, require, fetch,
networking, WebAssembly, timer, module loader, std/os, or worker facilities are
installed. Dynamic imports reject. No filesystem paths are resolved.

The bootstrap compiles before installing host capabilities and verifies the
compiled function's source against the requested body. The script has no lexical
access to the bootstrap or its raw Rust callbacks. Each call gets a fresh runtime;
global and prototype changes do not survive it.

## TypeScript declarations

`declarations(&[Declaration { name, input, output, description }])` emits sorted
ambient namespaces and Promise-returning functions. It supports objects, required
vs optional properties, arrays, primitive enums/types/constants, local references,
`oneOf`/`anyOf` unions and nullable type arrays. External references and unsupported
composition become `unknown`; recursion is bounded. Open object schemas get an unknown-valued index signature. Descriptions
use line comments; property names are JSON quoted. Invalid or reserved declaration
names and path conflicts return an error. `tests/fixtures/api.d.ts` is the snapshot.

## Validation

`CARGO_BUILD_JOBS=1 cargo test -p stagecoach-sandbox`

Tests use only fake callbacks and in-memory data, including deadline, allocation,
stack, bridge and logging limits; malicious getters and dynamic code;
prototype changes; function-body injection; imports; promise loops; fresh state;
byte-exact JSON boundaries; declaration snapshots; and the documented caught-stack
continuation. No real mailbox, calendar, or network service is contacted.
