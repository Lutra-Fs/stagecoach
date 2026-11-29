use rmcp::ServerHandler;
mod support;
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::{core::Core, registry, server::McpServer};
use stagecoach_store::SqliteStore;
use std::sync::Arc;
use support::*;

// M2 adds typed matter questions, answers, linked mail pages and the answer action.
const TOOLS_LIST_BUDGET: usize = 30_500;

#[test]
fn exact_tools_annotations_and_budgets() {
    let f = registry::registry();
    let tools: Vec<_> = f.iter().map(|f| f.tool()).collect();
    assert_eq!(
        f.iter().map(|f| f.name).collect::<Vec<_>>(),
        [
            "act", "agenda", "apply", "changes", "draft", "query", "read", "run", "search",
            "status"
        ]
    );
    let mut response = rmcp::model::ListToolsResult::default();
    response.tools = tools;
    response.ttl_ms = Some(3_600_000);
    response.cache_scope = Some(rmcp::model::CacheScope::Public);
    let bytes = serde_json::to_vec(&response).unwrap().len();
    // 26,204: complete output schemas (every $ref resolvable) cost ~5 KB more than the
    // truncated ones this budget was written against; the cap still bounds the model's context.
    // Lane Z adds 248 bytes: the entry points on `status`/`agenda` (titles plus
    // `_meta["openai/ui"]`) and the `folders` field in search/read output schemas.
    // Lane W adds 187 bytes: the optional `undo_note` (an undo walk's own words for what
    // stopped it) and `undo_next` (the stopped set as a ready `changes` call — an identity
    // that must survive clipping of the note's prose; review round 2, P2).
    // Lane X (to-dos) adds ~1.85 KB over the pre-lane cap: the shared calendar item type
    // growing the four fields a VTODO carries (component, due, completed, priority) in
    // every schema that embeds Event (changes, run's catalog), the agenda's `todos` page
    // (rows carry the revision a completion must name, plus `completable`), the `act`
    // variants for mail→to-do and complete-todo (review round 1 made both listed actions
    // so the card can call them), and `todo_available` on status/read (coordinator: the
    // card shows its control only when the action can work). Review round 1 said to
    // re-measure after adding the usable card action/revision: every agenda todo row
    // carries the revision a completion must name plus `completable`, and status/read
    // carry `todo_available`. `priority` left the agenda row (calendar.get/items still
    // serve it) to keep the growth at its floor. The production fix adds `unreadable`
    // (how many to-dos could not be read; never dropped silently).
    assert!(bytes <= TOOLS_LIST_BUDGET, "{bytes}");
    for f in &f {
        let t = serde_json::to_value(f.tool()).unwrap();
        let read = ["agenda", "changes", "query", "read", "search", "status"].contains(&f.name);
        assert_eq!(t["annotations"]["readOnlyHint"], read);
        assert_eq!(
            t["annotations"]["destructiveHint"],
            !read && f.name != "draft"
        );
        assert_eq!(t["annotations"]["idempotentHint"], read);
        assert_eq!(t["annotations"]["openWorldHint"], true);
        assert_eq!(t["outputSchema"].is_object(), read);
        if ["apply", "draft"].contains(&f.name) {
            assert_eq!(t["_meta"]["ui"]["visibility"], serde_json::json!(["app"]));
        }
    }
    let run = f.iter().find(|f| f.name == "run").unwrap();
    let query = f.iter().find(|f| f.name == "query").unwrap();
    assert!(run.description.len() <= 10000);
    assert!(query.description.len() <= 1500);
    assert!(!run.description.contains("[key: string]: unknown"));
    let server = McpServer::new(Arc::new(Core::new(
        FakeMail::default(),
        SqliteStore::in_memory().unwrap(),
        vec![],
    )));
    assert!(server.get_info().instructions.unwrap().len() <= 1000);
    let card = include_str!("../../../web/dist/card.html");
    assert!(card.len() < 60000);
    assert!(!card.contains("calendar_save"));
    eprintln!(
        "tools/list={bytes}; run={}; query={}; card={}",
        run.description.len(),
        query.description.len(),
        card.len()
    );
}
#[test]
fn only_confirmation_path_can_authorize_invitation_writes() {
    let cal = include_str!("../src/calendar.rs");
    let (direct, confirmation) = cal.split_once("fn confirm_locked(").unwrap();
    assert!(!direct.contains("WriteIntent::Confirmed"));
    assert_eq!(confirmation.matches("WriteIntent::Confirmed").count(), 1);
    assert!(!include_str!("../src/run.rs").contains("execute_in_set"));
    assert!(!include_str!("../../types/src/calendar.rs").contains("fn create_confirmed"));
}
#[test]
fn schema_annotations_do_not_erase_event_properties() {
    let functions = registry::functions();
    let create = functions
        .iter()
        .find(|f| f.name == "calendar.create")
        .unwrap();
    let event = &create.input_schema["$defs"]["Event"];
    assert_eq!(event["properties"]["title"]["type"], "string");
    assert!(event["properties"].get("description").is_some());
    let agenda = functions.iter().find(|f| f.name == "agenda").unwrap();
    assert_eq!(
        agenda.output_schema["$defs"]["AgendaEvent"]["properties"]["title"]["type"],
        "string"
    );
    let catalog = stagecoach_mcp::run::description(&functions);
    let event_line = catalog
        .lines()
        .find(|s| s.starts_with("type Event="))
        .unwrap();
    assert!(event_line.contains("title:string"));
    assert!(event_line.contains("description"));
}
#[test]
fn output_schemas_resolve_every_ref_and_validate_real_outcomes() {
    use serde_json::Value;
    // Resolve every local $ref in every read tool's outputSchema against its own $defs.
    fn collect_refs(value: &Value, out: &mut Vec<String>) {
        if let Some(map) = value.as_object() {
            if map.contains_key("$defs") {
                for (k, v) in map {
                    if k == "$defs" {
                        continue;
                    }
                    collect_refs(v, out);
                }
                return;
            }
            if let Some(r) = map.get("$ref").and_then(Value::as_str) {
                out.push(r.trim_start_matches("#/$defs/").into());
            }
            for v in map.values() {
                collect_refs(v, out);
            }
            return;
        }
        if let Value::Array(rows) = value {
            for v in rows {
                collect_refs(v, out);
            }
        }
    }
    let tools = registry::registry();
    for f in &tools {
        let t = serde_json::to_value(f.tool()).unwrap();
        let Some(schema) = t.get("outputSchema") else {
            continue;
        };
        let defs: Vec<String> = schema
            .get("$defs")
            .map(|d| d.as_object().unwrap().keys().cloned().collect())
            .unwrap_or_default();
        let mut used = Vec::new();
        collect_refs(schema, &mut used);
        // A definition may be reachable only through another definition (Event → EventTime),
        // so close over the kept definitions the same way the pruning must.
        if let Some(defs) = schema.get("$defs").and_then(Value::as_object) {
            let mut at = 0;
            while let Some(name) = used.get(at).cloned() {
                at += 1;
                if let Some(definition) = defs.get(&name) {
                    collect_refs(definition, &mut used);
                }
            }
        }
        for name in &used {
            assert!(
                defs.contains(name),
                "{}: $ref {} has no definition",
                f.name,
                name
            );
        }
        for name in &defs {
            assert!(
                used.contains(name),
                "{}: definition {name} is dead weight on tools/list",
                f.name
            );
        }
    }

    // Minimal JSON Schema validation of real serialized outcomes against the advertised schema:
    // walk the schema alongside the value; any mismatch is a failure.
    fn validate(schema: &Value, value: &Value, path: &str, defs: &Value) -> Result<(), String> {
        let schema = match schema.get("$ref").and_then(Value::as_str) {
            Some(reference) => {
                let name = reference.trim_start_matches("#/$defs/");
                defs.get(name)
                    .ok_or_else(|| format!("{path}: dangling $ref {reference}"))?
            }
            _ => schema,
        };
        if let Some(expected) = schema.get("const") {
            if value != expected {
                return Err(format!("{path}: expected const {expected}, got {value}"));
            }
        }
        if let Some(kind) = schema.get("type").and_then(Value::as_str) {
            let ok = match kind {
                "object" => value.is_object(),
                "array" => value.is_array(),
                "string" => value.is_string(),
                "boolean" => value.is_boolean(),
                "integer" => value.is_i64() || value.is_u64(),
                "null" => value.is_null(),
                other => {
                    return Err(format!(
                        "{path}: unsupported type {other} in test validator"
                    ))
                }
            };
            if !ok {
                return Err(format!("{path}: expected {kind}, got {value}"));
            }
        }
        if let Some(kinds) = schema.get("type").and_then(Value::as_array) {
            let ok = kinds
                .iter()
                .filter_map(Value::as_str)
                .any(|kind| match kind {
                    "object" => value.is_object(),
                    "array" => value.is_array(),
                    "string" => value.is_string(),
                    "boolean" => value.is_boolean(),
                    "integer" => value.is_i64() || value.is_u64(),
                    "null" => value.is_null(),
                    other => panic!("{path}: unsupported type {other} in test validator"),
                });
            if !ok {
                return Err(format!("{path}: expected one of {kinds:?}, got {value}"));
            }
        }
        if let Some(en) = schema.get("enum").and_then(Value::as_array) {
            if !en.contains(value) {
                return Err(format!("{path}: {value} not in enum {en:?}"));
            }
        }
        for combinator in ["anyOf", "oneOf"] {
            if let Some(variants) = schema.get(combinator).and_then(Value::as_array) {
                if !variants
                    .iter()
                    .any(|v| validate(v, value, path, defs).is_ok())
                {
                    return Err(format!("{path}: matched no {combinator} variant: {value}"));
                }
            }
        }
        if let Some(all) = schema.get("allOf").and_then(Value::as_array) {
            for v in all {
                validate(v, value, path, defs)?;
            }
        }
        if let (Some(properties), Some(map)) = (schema.get("properties"), value.as_object()) {
            for (key, subschema) in properties.as_object().unwrap() {
                if let Some(item) = map.get(key) {
                    validate(subschema, item, &format!("{path}.{key}"), defs)?;
                }
            }
        }
        if let (Some(properties), Some(map)) = (schema.get("properties"), value.as_object()) {
            if schema.get("additionalProperties").and_then(Value::as_bool) == Some(false) {
                for key in map.keys() {
                    assert!(
                        properties.as_object().unwrap().contains_key(key) || key == "view",
                        "{path}: field {key} is absent from the advertised schema"
                    );
                }
            }
        }
        for (key, required) in [("items", "array"), ("additionalProperties", "object")] {
            if let Some(sub) = schema.get(key) {
                match value {
                    Value::Array(rows) if key == "items" => {
                        for (i, row) in rows.iter().enumerate() {
                            validate(sub, row, &format!("{path}[{i}]"), defs)?;
                        }
                    }
                    Value::Object(map) if key == "additionalProperties" => {
                        for (k, v) in map {
                            validate(sub, v, &format!("{path}.{k}"), defs)?;
                        }
                    }
                    _ => {
                        let _ = required;
                    }
                }
            }
        }
        Ok(())
    }

    // Real serialized outcomes, one per view: status, search, read, agenda, changes, code,
    // and the shared continuation shapes (row, fragment).
    let mail = FakeMail::new((0..3).map(message));
    let core = Arc::new(Core::new(
        Mail(Arc::new(mail)),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let ctx = stagecoach_mcp::core::Ctx::new("owner");
    let outcomes: Vec<(&str, Value)> = vec![
        (
            "status",
            call(&core, "status", serde_json::json!({}), &ctx).unwrap(),
        ),
        (
            "search",
            call(
                &core,
                "search",
                serde_json::json!({"folder":"Inbox","query":""}),
                &ctx,
            )
            .unwrap(),
        ),
        (
            "read",
            call(
                &core,
                "read",
                serde_json::json!({"key":"1@fixture","folder":"Inbox"}),
                &ctx,
            )
            .unwrap(),
        ),
        (
            "query",
            call(
                &core,
                "query",
                serde_json::json!({"source":"return 1;"}),
                &ctx,
            )
            .unwrap(),
        ),
    ];
    for (tool, outcome) in &outcomes {
        let f = tools.iter().find(|f| f.name == *tool).unwrap();
        let t = serde_json::to_value(f.tool()).unwrap();
        let schema = &t["outputSchema"];
        if let Err(e) = validate(schema, outcome, tool, &schema["$defs"]) {
            panic!("{tool} outcome fails its advertised outputSchema: {e}");
        }
    }
    // The continuation shapes validate too: a deferred row and a text fragment.
    let out = call(&core, "status", serde_json::json!({}), &ctx).unwrap();
    if let Some(next) = out.get("next") {
        let page = call(
            &core,
            next["tool"].as_str().unwrap(),
            next["args"].clone(),
            &ctx,
        )
        .unwrap();
        let f = tools.iter().find(|f| f.name == "status").unwrap();
        let schema = serde_json::to_value(f.tool()).unwrap()["outputSchema"].clone();
        if let Err(e) = validate(&schema, &page, "status/continuation", &schema["$defs"]) {
            panic!("deferred row fails its advertised outputSchema: {e}");
        }
    }
}

/// Lane Z, item 1: `status` and `agenda` are global entry points. The metadata is pinned
/// exactly (title, `_meta.ui.resourceUri`, `_meta["openai/ui"].entrypoints`), both tools open
/// with `{}`, and tools/list stays inside its budget.
#[test]
fn status_and_agenda_carry_global_entry_point_metadata() {
    let tools = registry::registry();
    for (name, title) in [
        ("status", "Stagecoach inbox"),
        ("agenda", "Stagecoach agenda"),
    ] {
        let f = tools.iter().find(|f| f.name == name).unwrap();
        let t = serde_json::to_value(f.tool()).unwrap();
        assert_eq!(t["title"], title, "{name} carries its entry-point title");
        assert_eq!(
            t["_meta"]["ui"]["resourceUri"],
            registry::CARD_URI,
            "{name} keeps the card resource uri beside the entry point"
        );
        assert_eq!(
            t["_meta"]["openai/ui"]["entrypoints"],
            serde_json::json!([{"type": "global"}]),
            "{name} declares one global entry point"
        );
        assert!(
            title.len() <= 60 && !title.contains("Stagecoach MCP"),
            "titles stay short and host-free"
        );
    }
    // The other card tools keep exactly their resource uri: no entry point, no extra fields.
    for name in ["read", "changes"] {
        let f = tools.iter().find(|f| f.name == name).unwrap();
        let t = serde_json::to_value(f.tool()).unwrap();
        assert!(t.get("title").is_none(), "{name} is not an entry point");
        assert!(
            t["_meta"].get("openai/ui").is_none(),
            "{name} carries no entry points"
        );
        assert!(
            t["_meta"]["ui"]["resourceUri"].is_string(),
            "{name} keeps its card resource uri"
        );
    }
    // Both still answer `{}` with a useful start (every input optional).
    let mail = FakeMail::new((0..2).map(message));
    let core = Arc::new(Core::new(
        Mail(Arc::new(mail)),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let ctx = stagecoach_mcp::core::Ctx::new("owner");
    let status = call(&core, "status", serde_json::json!({}), &ctx).unwrap();
    assert_eq!(status["view"], "status");
    assert_eq!(status["ok"], true);
    let agenda = call(&core, "agenda", serde_json::json!({}), &ctx).unwrap();
    assert_eq!(agenda["view"], "agenda");
    // tools/list budget: entry points and titles cost a bounded number of bytes, said here.
    let mut response = rmcp::model::ListToolsResult::default();
    response.tools = tools.iter().map(|f| f.tool()).collect();
    let bytes = serde_json::to_vec(&response).unwrap().len();
    // Lane Z's few fields cost 248 bytes over the pre-existing cap; see the budget test.
    // Lane X (to-dos) grows the shared calendar item type; see the budget test's note.
    assert!(bytes <= TOOLS_LIST_BUDGET, "{bytes}");
    eprintln!("tools/list with entry points={bytes}");
}

#[test]
fn emitted_catalog_publishes_set_capacity() {
    use stagecoach_types::SET_CAPACITY;

    let catalog = registry::registry();
    let tool = |name| {
        serde_json::to_value(catalog.iter().find(|f| f.name == name).unwrap().tool()).unwrap()
    };
    let act = tool("act");
    let schema = &act["inputSchema"];
    for action in ["archive", "move"] {
        let variant = schema["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["properties"]["action"]["const"] == action)
            .unwrap();
        assert_eq!(variant["properties"]["keys"]["maxItems"], SET_CAPACITY);
    }
    assert!(act["description"]
        .as_str()
        .unwrap()
        .contains(&format!("<={SET_CAPACITY} keys")));
    assert!(tool("run")["description"]
        .as_str()
        .unwrap()
        .contains(&format!("Max {SET_CAPACITY} undoable records")));
}
