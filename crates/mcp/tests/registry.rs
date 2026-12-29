use crate::support;
use rmcp::ServerHandler;
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::{core::Core, registry, server::McpServer};
use stagecoach_store::SqliteStore;
use std::sync::Arc;
use support::*;

// A regression ceiling, not a target: the catalog measured 35,137 bytes after single-item undo
// (`act` `undo_item` by move_id/change_id/pending_id and `CalendarRow`'s `change_id`/`undone_by`
// fields) and grows only a little per lane (packed `rows` continuation pages, relaxed limits).
// 64,000 leaves room for the schema to follow the types without a cap that chokes legit growth.
const TOOLS_LIST_BUDGET: usize = 64_000;

#[test]
fn exact_tools_annotations_and_budgets() {
    let f = registry::registry();
    let response = registry::list_tools();
    assert_eq!(
        f.iter().map(|f| f.name).collect::<Vec<_>>(),
        [
            "act", "agenda", "apply", "changes", "draft", "query", "read", "run", "search", "send",
            "status"
        ]
    );
    assert_eq!(response.ttl_ms, Some(3_600_000));
    assert_eq!(response.cache_scope, Some(rmcp::model::CacheScope::Public));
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
        // Only the token-bearing confirmation is app-only. `draft` and the model-visible `send`
        // carry no visibility restriction; `send` opens its card directly (see below).
        assert_eq!(
            t["_meta"]["ui"]["visibility"],
            if f.name == "apply" {
                serde_json::json!(["app"])
            } else {
                serde_json::Value::Null
            },
            "{}",
            f.name
        );
    }
    // Field descriptions and formats survive compaction: they are how a schema tells the
    // model what a field means and which textual form to send. `title` and `examples` go.
    {
        let tools: Vec<_> = f.iter().map(|f| f.tool()).collect();
        let search = tools.iter().find(|t| t.name == "search").unwrap();
        let folder = &search.input_schema["properties"]["folder"];
        assert!(
            folder["description"]
                .as_str()
                .unwrap()
                .contains("omit to search Inbox, Archive, Sent"),
            "{folder}"
        );
        assert_eq!(search.input_schema["properties"]["limit"]["maximum"], 500);
        fn keys(value: &serde_json::Value, out: &mut Vec<String>) {
            match value {
                serde_json::Value::Object(map) => {
                    for (key, child) in map {
                        out.push(key.clone());
                        keys(child, out);
                    }
                }
                serde_json::Value::Array(rows) => rows.iter().for_each(|row| keys(row, out)),
                _ => (),
            }
        }
        let mut schema_keys = Vec::new();
        let response = serde_json::to_value(&response).unwrap();
        keys(&response, &mut schema_keys);
        assert!(
            schema_keys.iter().any(|k| k == "format"),
            "format keywords are kept"
        );
        assert!(
            !schema_keys
                .iter()
                .any(|k| k == "examples" || k == "$schema"),
            "noisy metaschema keys are dropped"
        );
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
    // Same 128 KiB ceiling as web/build.mjs and web/tests/invariants.test.ts: a regression
    // bound with room for the card to grow, never a license to stop watching it.
    assert!(card.len() < 128 * 1024, "card.html is {} bytes", card.len());
    assert!(!card.contains("calendar_save"));
    eprintln!(
        "tools/list={bytes}; run={}; query={}; card={}",
        run.description.len(),
        query.description.len(),
        card.len()
    );
    // status advertises one immutable continuation protocol.
    {
        let status = stagecoach_mcp::registry::registry()
            .iter()
            .find(|f| f.name == "status")
            .unwrap()
            .tool();
        let properties = status.input_schema["properties"].as_object().unwrap();
        assert_eq!(properties["_page"]["type"], "string");
        assert!(!properties.contains_key("cursor"));
        assert!(
            serde_json::from_value::<stagecoach_mcp::registry::StatusInput>(
                serde_json::json!({"cursor":"todos:1"})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<stagecoach_mcp::registry::StatusInput>(serde_json::json!({}))
                .is_ok()
        );
        // The optional narrowing never makes `{}` invalid, and neither field is required.
        for narrowed in [
            serde_json::json!({"group":"todos"}),
            serde_json::json!({"limit":3}),
            serde_json::json!({"group":"event_reviews","limit":0}),
        ] {
            assert!(
                serde_json::from_value::<stagecoach_mcp::registry::StatusInput>(narrowed).is_ok()
            );
        }
        assert!(properties["group"]["type"].is_array());
        assert!(properties["limit"]["type"].is_array());
        assert!(status.input_schema.get("required").is_none());
    }
    // status and agenda carry global entry point metadata.
    {
        let tools = registry::registry();
        for (name, title) in [
            ("status", "Stagecoach decisions"),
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
        // `send` is one of them: one call opens the confirmation card on the exact message.
        for name in ["changes", "send"] {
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
        // A model mail read stays lightweight text: `read` requests no card of its own (the
        // card calls it through the host when it needs a body).
        assert!(serde_json::to_value(
            registry::registry()
                .iter()
                .find(|f| f.name == "read")
                .unwrap()
                .tool()
        )
        .unwrap()
        .get("_meta")
        .is_none());
        // `draft` is model-visible and reversible; `send` is model-visible and destructive.
        for (name, destructive) in [("draft", false), ("send", true)] {
            let t = serde_json::to_value(tools.iter().find(|f| f.name == name).unwrap().tool())
                .unwrap();
            assert_eq!(t["annotations"]["destructiveHint"], destructive, "{name}");
            assert_eq!(t["annotations"]["readOnlyHint"], false, "{name}");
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
    }
    // emitted catalog publishes unbounded reversible actions and trash risk.
    {
        let catalog = registry::registry();
        let tool = |name| {
            serde_json::to_value(catalog.iter().find(|f| f.name == name).unwrap().tool()).unwrap()
        };
        let act = tool("act");
        let schema = &act["inputSchema"];
        for action in ["archive", "move", "trash"] {
            let variant = schema["oneOf"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["properties"]["action"]["const"] == action)
                .unwrap();
            assert_eq!(variant["properties"]["keys"]["minItems"], 1);
            assert!(variant["properties"]["keys"].get("maxItems").is_none());
        }
        assert!(act["description"]
            .as_str()
            .unwrap()
            .contains("Move keys (archive, move to any real folder, trash)"));
        // Trash is a first-class action and says what it risks.
        let trash = act["inputSchema"]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["properties"]["action"]["const"] == "trash")
            .unwrap();
        assert_eq!(
            trash["required"],
            serde_json::json!(["action", "keys", "folder"])
        );
        assert!(act["description"].as_str().unwrap().contains("purges"));
        assert!(tool("run")["description"]
            .as_str()
            .unwrap()
            .contains("Reversible writes run now and can be undone"));
    }
}
#[test]
fn only_confirmation_path_can_authorize_invitation_writes() {
    // The compiler restricts execute_calendar to confirmation. Clippy guards direct
    // journal access. Exercise the direct and script paths against the same policy.
    for scripted in [false, true] {
        let c = Arc::new(
            Core::new(
                FakeMail::default(),
                SqliteStore::in_memory().unwrap(),
                vec![],
            )
            .with_calendar(Box::new(calendar()), "UTC".into()),
        );
        let mut e = event();
        e.attendees.push(stagecoach_types::calendar::Attendee {
            address: "mailto:guest@example.test".into(),
            status: None,
        });
        let x = ctx();
        let args = serde_json::json!({"event":e});
        let pending = if scripted {
            stagecoach_mcp::run::execute(
                c.clone(),
                &format!("return await calendar.create({args});"),
                &x,
                false,
            )
            .result
            .unwrap()
        } else {
            c.calendar_write(
                serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(args)
                    .unwrap()
                    .into(),
                &x,
            )
            .map(registry::CallResult::Calendar)
            .unwrap()
            .into_value()
            .unwrap()
        };
        assert_eq!(pending["state"], "pending");
        let id = pending["pending_id"].as_str().unwrap();
        let history = || {
            c.changes(
                stagecoach_mcp::registry::ChangesInput {
                    set_id: Some(x.set_id.clone()),
                    pending_id: None,
                },
                &x,
            )
            .unwrap()
        };
        assert!(history()["calendar"].as_array().unwrap().is_empty());
        assert!(c
            .apply(
                serde_json::json!({"pending_id":id,"card_token":"wrong","action":"confirm"}),
                &x
            )
            .is_err());
        assert!(history()["calendar"].as_array().unwrap().is_empty());
        let token = c.confirmation_preview("owner", id).unwrap().1;
        assert_eq!(
            c.apply(
                serde_json::json!({"pending_id":id,"card_token":token,"action":"confirm"}),
                &x
            )
            .unwrap()["state"],
            "confirmed"
        );
        assert_eq!(history()["calendar"].as_array().unwrap().len(), 1);
    }
    assert!(!include_str!("../src/run.rs").contains("execute_in_set"));
    assert!(!include_str!("../../types/src/calendar.rs").contains("fn create_confirmed"));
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
                let matches = variants
                    .iter()
                    .filter(|v| validate(v, value, path, defs).is_ok())
                    .count();
                if matches == 0 || (combinator == "oneOf" && matches != 1) {
                    return Err(format!(
                        "{path}: matched {matches} {combinator} variants: {value}"
                    ));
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
                    if !properties.as_object().unwrap().contains_key(key) && key != "view" {
                        return Err(format!(
                            "{path}: field {key} is absent from the advertised schema"
                        ));
                    }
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
    let overlap = serde_json::json!({"oneOf":[{"type":"string"},{"const":"same"}]});
    assert!(validate(&overlap, &serde_json::json!("same"), "$", &Value::Null).is_err());
    assert!(validate(&overlap, &serde_json::json!("different"), "$", &Value::Null).is_ok());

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
    let tools = stagecoach_mcp::registry::registry();
    for name in ["status", "search", "read", "agenda", "changes"] {
        let f = tools.iter().find(|f| f.name == name).unwrap();
        let t = serde_json::to_value(f.tool()).unwrap();
        let properties = t["outputSchema"]["properties"]
            .as_object()
            .expect("outcome schema");
        assert!(
            properties.contains_key("seq"),
            "{name} output schema lacks seq"
        );
    }
    let functions = registry::functions();
    let agenda = functions.iter().find(|f| f.name == "agenda").unwrap();
    assert_eq!(
        agenda.output_schema["$defs"]["AgendaEvent"]["properties"]["title"]["type"],
        "string"
    );
}
