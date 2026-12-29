//! Fresh, synchronous QuickJS runtimes with a JSON-only host bridge.
//! `js_time` excludes host callback time; `wall_time` bounds the whole run. No new host
//! callback starts after the deadline; a callback overrun yields `TimeLimit` when
//! control returns. Callbacks are trusted synchronous code and must bound their
//! own I/O. They cannot be preempted, and `TimeLimit` does not imply rollback.
//!
//! Stack exhaustion is a catchable RangeError. A script may catch it and continue,
//! subject to all other limits. The exact set of global names is pinned by the inventory
//! test in `tests/sandbox.rs`.
//!
//! ```
//! use stagecoach_sandbox::{HostApi, Limits, Outcome, Sandbox};
//! use std::rc::Rc;
//!
//! let mut host = HostApi::new();
//! host.insert("mail.search".into(), Rc::new(|argument| Ok(argument)));
//! let outcome = Sandbox::run(
//!     "console.log('searching'); return await mail.search({query: 'invoice'});",
//!     &host,
//!     Limits::default(),
//! );
//! assert_eq!(
//!     outcome,
//!     Outcome::Success { result: serde_json::json!({"query": "invoice"}), output: vec!["searching".into()] }
//! );
//! ```
mod declarations;
mod runtime;
pub use declarations::{declarations, typescript_type, Declaration};
pub use runtime::Sandbox;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};

pub type HostFunction = std::rc::Rc<dyn Fn(Value) -> Result<Value, String>>;
pub type HostApi = BTreeMap<String, HostFunction>;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// JavaScript execution budget, excluding time inside trusted host callbacks.
    pub js_time: Duration,
    /// Whole-run deadline, not preemption of trusted callbacks.
    pub wall_time: Duration,
    pub memory_bytes: usize,
    /// Native stack guard; its RangeError may be caught by the script.
    pub stack_bytes: usize,
    pub host_calls: usize,
    pub argument_bytes: usize,
    pub host_result_bytes: usize,
    pub final_result_bytes: usize,
    /// Total UTF-8 bytes, including one newline per console.log call.
    pub output_bytes: usize,
}

impl Default for Limits {
    /// The code-mode budget: generous enough to aggregate a whole mailbox in one run
    /// (hundreds of folder reads, 16 MiB host results) while every axis stays bounded.
    fn default() -> Self {
        Self {
            js_time: Duration::from_secs(5),
            wall_time: Duration::from_secs(120),
            memory_bytes: 16 * 1024 * 1024,
            stack_bytes: 256 * 1024,
            host_calls: 300,
            argument_bytes: 64 * 1024,
            host_result_bytes: 16 * 1024 * 1024,
            final_result_bytes: 16 * 1024 * 1024,
            output_bytes: 64 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorKind {
    TimeLimit,
    MemoryLimit,
    /// Reserved until an authenticated QuickJS exhaustion hook is available.
    /// Native stack exceptions currently remain JavaScript errors.
    StackLimit,
    HostCallLimit,
    ArgumentLimit,
    HostResultLimit,
    FinalResultLimit,
    OutputLimit,
    InvalidApi,
    InvalidLimits,
    JavaScript,
    NonJsonResult,
    PendingPromise,
    HostPanic,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
    Success {
        result: Value,
        output: Vec<String>,
    },
    Error {
        kind: ErrorKind,
        message: String,
        output: Vec<String>,
    },
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|part| {
            let mut chars = part.chars();
            matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
                && !matches!(part, "__proto__" | "prototype" | "constructor")
        })
}
