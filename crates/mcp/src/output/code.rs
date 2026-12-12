use super::*;
use crate::registry::CallOutput;
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Error {
    pub kind: String,
    pub message: Clipped,
    pub next: Option<Next>,
}
pub(super) fn view(d: crate::run::RunOutput, scope: &str) -> Result<Outcome, FunctionError> {
    let ok = d.call_ok();
    let error = d
        .error
        .map(|e| {
            let message = Clipped::short(&e.message);
            let next = if message.was_cut() {
                Some(continuation::text(
                    scope,
                    "query",
                    serde_json::to_string(&e).map_err(|_| FunctionError::OperationFailed)?,
                    None,
                )?)
            } else {
                None
            };
            Ok::<_, FunctionError>(Error {
                kind: e.kind,
                message,
                next,
            })
        })
        .transpose()?;
    let result = d.result.unwrap_or(Value::Null);
    let whole = serde_json::to_string(&result).map_err(|_| FunctionError::OperationFailed)?;
    let preview = Clipped::make(&whole, CODE);
    let next = if preview.was_cut() {
        Some(continuation::text(scope, "query", whole, None)?)
    } else {
        None
    };
    let result = if preview.was_cut() {
        Value::String(preview.0)
    } else {
        result
    };
    let next = next.or_else(|| error.as_ref().and_then(|e| e.next.clone()));
    Ok(Outcome {
        ok,
        seq: 0,
        view: View::Code {
            set_id: d.set_id,
            error,
            result,
            // A prepared send or attendee write waits for the person: the run cannot confirm it.
            pending_next: d.pending.first().map(|p| {
                Next::call(
                    "changes",
                    serde_json::json!({"set_id": p.set_id, "pending_id": p.pending_id}),
                )
            }),
        },
        page: PageInfo::new(0, None, next),
    })
}
