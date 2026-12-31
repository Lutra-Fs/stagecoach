mod common;
mod support;
use serde_json::{json, Value};
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::{
    auth::{AuthError, SubjectVerification, TokenVerifier, Verification},
    core::Core,
    server::router,
};
use stagecoach_store::SqliteStore;
use std::sync::Arc;
use support::*;
struct Owner;
impl TokenVerifier for Owner {
    fn verify<'a>(&'a self, t: &'a str) -> Verification<'a> {
        Box::pin(async move {
            if t == "owner" || t == "other" {
                Ok(())
            } else {
                Err(AuthError)
            }
        })
    }
    fn subject<'a>(&'a self, t: &'a str) -> SubjectVerification<'a> {
        Box::pin(async move {
            self.verify(t).await?;
            Ok(t.into())
        })
    }
}
async fn start() -> (
    String,
    Arc<FakeMail>,
    Arc<Core>,
    tokio::task::JoinHandle<()>,
) {
    start_with_messages(vec![message(1)]).await
}
async fn start_with_messages(
    messages: Vec<stagecoach_types::Message>,
) -> (
    String,
    Arc<FakeMail>,
    Arc<Core>,
    tokio::task::JoinHandle<()>,
) {
    let mail = Arc::new(FakeMail::new(messages));
    let core = Arc::new(
        Core::new(
            Mail(mail.clone()),
            SqliteStore::in_memory().unwrap(),
            vec![],
        )
        .with_calendar(Box::new(calendar()), "UTC".into()),
    );
    let app = router(
        common::config("https://auth.example/jwks".into()),
        core.clone(),
        Arc::new(Owner),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, mail, core, task)
}
async fn modern(url: &str, method: &str, mut params: Value, caps: Value, subject: &str) -> Value {
    params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":caps});
    let mut req = reqwest::Client::new()
        .post(url)
        .header("host", "mail.example")
        .bearer_auth(subject)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2026-07-28")
        .header("Mcp-Method", method);
    if let Some(name) = params["name"].as_str().or(params["uri"].as_str()) {
        req = req.header("Mcp-Name", name);
    }
    let r = req
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    assert!(r.headers().get("Mcp-Session-Id").is_none());
    let text = r.text().await.unwrap();
    serde_json::from_str(&text).unwrap_or_else(|_| panic!("{text}"))
}
#[tokio::test]
async fn modern_discovery_cache_headers_stateless_and_errors_are_tool_results() {
    let (url, _, _, task) = start().await;
    let d = modern(&url, "server/discover", json!({}), json!({}), "owner").await;
    assert!(d["result"]["capabilities"]["tools"].is_object(), "{d}");
    let a = modern(&url, "tools/list", json!({}), json!({}), "owner").await;
    let b = modern(&url, "tools/list", json!({}), json!({}), "owner").await;
    assert_eq!(a, b);
    assert_eq!(a["result"]["tools"].as_array().unwrap().len(), 11);
    let act = a["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "act")
        .unwrap();
    let variants = act["inputSchema"]["oneOf"].as_array().unwrap();
    let event = variants
        .iter()
        .find(|v| v["properties"]["action"]["const"] == "event")
        .unwrap();
    assert!(event["required"]
        .as_array()
        .unwrap()
        .iter()
        .any(|field| field == "start"));
    assert!(event["properties"].get("calendar").is_none());
    assert!(event["properties"].get("attendees").is_none());
    assert_eq!(a["result"]["cacheScope"], "public");
    assert_eq!(a["result"]["ttlMs"], 3600000);
    let r = modern(&url, "resources/list", json!({}), json!({}), "owner").await;
    let resources = r["result"]["resources"].as_array().unwrap();
    let card = resources
        .iter()
        .find(|entry| entry["uri"] == stagecoach_mcp::registry::CARD_URI)
        .unwrap();
    // MCP Apps 2026-01-26 resource metadata: no origin to connect to or load from (the card's
    // own CSP says the same), and a border wherever the host draws one.
    assert_eq!(card["mimeType"], stagecoach_mcp::registry::APP_MIME);
    assert_eq!(
        card["_meta"]["ui"],
        json!({"csp": {"connectDomains": [], "resourceDomains": []}, "prefersBorder": true})
    );
    let r = modern(
        &url,
        "tools/call",
        json!({"name":"act","arguments":{"action":"undo","move_ids":[]}}),
        json!({}),
        "owner",
    )
    .await;
    assert_eq!(r["result"]["isError"], true);
    assert!(r["error"].is_null());
    let r = modern(
        &url,
        "tools/call",
        json!({"name":"status","arguments":{}}),
        json!({}),
        "owner",
    )
    .await;
    let status = &r["result"]["structuredContent"];
    assert_eq!(status["inbox_total"], 1);
    // The one fixture mail has no verdict: it is freshly arrived, not a decision to make.
    assert_eq!(status["needs_you"], 0);
    assert_eq!(status["decisions"]["todos"], 0);
    assert_eq!(status["groups"]["pending_classification"]["total"], 1);
    assert!(r.to_string().len() < 20000);
    task.abort();
}
#[tokio::test]
async fn an_outstanding_form_can_decline_a_pending_item_after_set_closure() {
    let (url, mail, core, task) = start().await;
    let owner = ctx();
    let original = core.send(draft(), &owner).unwrap();
    let mut request = json!({"name":"changes","arguments":{"set_id":owner.set_id,"pending_id":original["pending_id"]}});
    let caps = json!({"elicitation":{"form":{}}});
    let prompt = modern(&url, "tools/call", request.clone(), caps.clone(), "owner").await;
    assert_eq!(prompt["result"]["resultType"], "input_required");

    let later = core.send(draft(), &owner).unwrap();
    let id = later["pending_id"].as_str().unwrap();
    let token = core.confirmation_preview("owner", id).unwrap().1;
    mail.fail_send();
    core.apply(
        json!({"pending_id":id,"card_token":token,"action":"confirm"}),
        &owner,
    )
    .unwrap();
    // A CLI undo stops at the uncertain later send while closing the set, leaving the
    // earlier pending item un-discarded so the outstanding form decline path is exercised.
    let mut cli_undo = stagecoach_mcp::core::Ctx::for_cli();
    cli_undo.subject = owner.subject.clone();
    let undo = core
        .act(
            stagecoach_mcp::registry::ActInput::Undo {
                set_id: owner.set_id.clone(),
            },
            &cli_undo,
        )
        .unwrap();
    assert_eq!(undo["incomplete"], true);
    let closed = modern(&url, "tools/call", request.clone(), caps.clone(), "owner").await;
    assert_eq!(
        closed["result"]["structuredContent"]["items"]["items"][0]["confirmation_available"],
        false
    );
    request["requestState"] = prompt["result"]["requestState"].clone();
    request["inputResponses"] = json!({"confirm":{"action":"accept","content":{"confirm":true}}});
    assert_eq!(
        modern(&url, "tools/call", request.clone(), caps.clone(), "owner").await["result"]
            ["isError"],
        true
    );
    request["inputResponses"] = json!({"confirm":{"action":"decline"}});
    let result = modern(&url, "tools/call", request, caps, "owner").await;
    assert_eq!(
        result["result"]["structuredContent"]["items"]["items"][0]["state"],
        "discarded"
    );
    task.abort();
}

#[tokio::test]
async fn mrtr_is_content_subject_and_set_bound_and_single_use() {
    let (url, mail, core, task) = start().await;
    let x = ctx();
    let p = core.send(draft(), &x).unwrap();
    let params = json!({"name":"changes","arguments":{"set_id":x.set_id}});
    let caps = json!({"elicitation":{"form":{}}});
    let r = modern(&url, "tools/call", params.clone(), caps.clone(), "owner").await;
    assert_eq!(r["result"]["resultType"], "input_required", "{r}");
    assert!(r["result"]["inputRequests"]["confirm"]["params"]["message"]
        .as_str()
        .unwrap()
        .contains("Exact body"));
    assert!(mail.sent().is_empty());
    let mut retry = params.clone();
    retry["requestState"] = r["result"]["requestState"].clone();
    retry["inputResponses"] = json!({"confirm":{"action":"accept","content":{"confirm":true}}});
    let other = modern(&url, "tools/call", retry.clone(), caps.clone(), "other").await;
    assert_eq!(other["result"]["isError"], true);
    assert!(mail.sent().is_empty());
    let mut wrong = retry.clone();
    wrong["arguments"]["set_id"] = json!("wrong");
    assert_eq!(
        modern(&url, "tools/call", wrong, caps.clone(), "owner").await["result"]["isError"],
        true
    );
    let accepted = modern(&url, "tools/call", retry.clone(), caps.clone(), "owner").await;
    assert_eq!(
        accepted["result"]["structuredContent"]["items"]["items"][0]["state"], "confirmed",
        "{accepted}"
    );
    assert_eq!(mail.sent().len(), 1);
    let replay = modern(&url, "tools/call", retry, caps.clone(), "owner").await;
    assert_eq!(replay["result"]["isError"], true);
    assert_eq!(mail.sent().len(), 1);
    assert!(p["pending_id"].is_string());
    let x = ctx();
    let pending = core.send(draft(), &x).unwrap();
    let id = pending["pending_id"].as_str().unwrap();
    let mut stale = json!({"name":"changes","arguments":{"set_id":x.set_id}});
    let prompt = modern(&url, "tools/call", stale.clone(), caps.clone(), "owner").await;
    assert_eq!(prompt["result"]["resultType"], "input_required");
    stale["requestState"] = prompt["result"]["requestState"].clone();
    stale["inputResponses"] = json!({"confirm":{"action":"accept","content":{"confirm":true}}});
    let token = core.confirmation_preview("owner", id).unwrap().1;
    let replacement = core
        .apply(
            json!({"pending_id":id,"card_token":token,"action":"edit","body":"Replacement body"}),
            &x,
        )
        .unwrap();
    assert_ne!(replacement["pending_id"], pending["pending_id"]);
    let rejected = modern(&url, "tools/call", stale, caps, "owner").await;
    assert_eq!(rejected["result"]["isError"], true);
    assert_eq!(mail.sent().len(), 1);
    assert!(core
        .confirmation_preview("owner", replacement["pending_id"].as_str().unwrap())
        .is_ok());
    task.abort();
}
#[tokio::test]
async fn apps_tokens_are_only_metadata_and_capabilities_are_per_request() {
    let (url, mail, core, task) = start().await;
    let x = ctx();
    let p = core.send(draft(), &x).unwrap();
    let args = json!({"name":"changes","arguments":{"set_id":x.set_id}});
    let caps = json!({"extensions":{"io.modelcontextprotocol/ui":{}}});
    let r = modern(&url, "tools/call", args.clone(), caps, "owner").await;
    let id = p["pending_id"].as_str().unwrap();
    let token = r["result"]["_meta"]["card_tokens"][id].as_str().unwrap();
    assert!(!r["result"]["structuredContent"].to_string().contains(token));
    assert!(!r["result"]["content"].to_string().contains(token));
    let no_apps = modern(&url, "tools/call", args, json!({}), "owner").await;
    assert!(no_apps["result"]["_meta"].is_null());
    let applied = modern(
        &url,
        "tools/call",
        json!({"name":"apply","arguments":{"pending_id":id,"card_token":token,"action":"confirm"}}),
        json!({}),
        "owner",
    )
    .await;
    assert_eq!(
        applied["result"]["structuredContent"]["items"]["items"][0]["state"],
        "confirmed"
    );
    assert_eq!(mail.sent().len(), 1);
    task.abort();
}
fn first_sse_message(body: &str, version: &str, id: i64) -> Value {
    let data = body
        .lines()
        .take_while(|line| !line.is_empty())
        .find_map(|line| line.strip_prefix("data:"))
        .expect("first SSE event must have a data field");
    assert!(
        !data.trim().is_empty(),
        "{version} request {id}: empty first SSE event"
    );
    let message: Value = serde_json::from_str(data).unwrap();
    assert_eq!(message["jsonrpc"], "2.0");
    assert_eq!(message["id"], id);
    message
}

#[tokio::test]
async fn legacy_versions_initialize_and_reuse_transport_sessions() {
    for version in ["2025-11-25", "2025-06-18"] {
        let (url, _, _, task) = start().await;
        let client = reqwest::Client::new();
        let base = || {
            client
                .post(&url)
                .header("host", "mail.example")
                .bearer_auth("owner")
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", version)
        };
        let response=base().json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":version,"capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}})).send().await.unwrap();
        assert!(response.status().is_success());
        let session = response.headers()["Mcp-Session-Id"]
            .to_str()
            .unwrap()
            .to_owned();
        let body = response.text().await.unwrap();
        let message = first_sse_message(&body, version, 1);
        assert_eq!(message["result"]["protocolVersion"], version);
        let response = base()
            .header("Mcp-Session-Id", &session)
            .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        let response = base()
            .header("Mcp-Session-Id", &session)
            .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        let message = first_sse_message(&response.text().await.unwrap(), version, 2);
        assert!(message["result"]["tools"].is_array(), "{message}");
        let response=base().header("Mcp-Session-Id",&session).json(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"status","arguments":{}}})).send().await.unwrap();
        assert!(response.status().is_success());
        let body = response.text().await.unwrap();
        assert!(body.contains("structuredContent"), "{body}");
        task.abort();
    }
}
struct LegacyClient {
    accept: bool,
    prompts: Arc<std::sync::Mutex<Vec<String>>>,
}
impl rmcp::ClientHandler for LegacyClient {
    fn get_info(&self) -> rmcp::model::ClientConfig {
        serde_json::from_value(json!({"protocolVersion":"2025-11-25","capabilities":{"elicitation":{"form":{}}},"clientInfo":{"name":"legacy-fixture","version":"1"}})).unwrap()
    }
    async fn create_elicitation(
        &self,
        p: rmcp::model::ElicitRequestParams,
        _: rmcp::service::RequestContext<rmcp::RoleClient>,
    ) -> Result<rmcp::model::ElicitResult, rmcp::ErrorData> {
        use rmcp::model::*;
        if let ElicitRequestParams::FormElicitationParams { message, .. } = p {
            self.prompts.lock().unwrap().push(message);
        }
        Ok(if self.accept {
            ElicitResult::new(ElicitationAction::Accept).with_content(json!({"confirm":true}))
        } else {
            ElicitResult::new(ElicitationAction::Decline)
        })
    }
}
#[tokio::test]
async fn legacy_elicitation_confirms_or_discards_without_mrtr() {
    use rmcp::{
        transport::{
            streamable_http_client::StreamableHttpClientTransportConfig,
            StreamableHttpClientTransport,
        },
        ServiceExt,
    };
    for accept in [false, true] {
        let (url, mail, core, task) = start().await;
        let x = ctx();
        core.send(draft(), &x).unwrap();
        let prompts = Arc::new(std::sync::Mutex::new(vec![]));
        let mut headers = std::collections::HashMap::new();
        headers.insert(
            axum::http::header::HOST,
            axum::http::HeaderValue::from_static("mail.example"),
        );
        let transport = StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(url)
                .auth_header("owner")
                .custom_headers(headers),
        );
        let client = LegacyClient {
            accept,
            prompts: prompts.clone(),
        }
        .serve(transport)
        .await
        .unwrap();
        let params =
            serde_json::from_value(json!({"name":"changes","arguments":{"set_id":x.set_id}}))
                .unwrap();
        let r = tokio::time::timeout(std::time::Duration::from_secs(10), client.call_tool(params))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            r.structured_content.unwrap()["items"]["items"][0]["state"],
            if accept { "confirmed" } else { "discarded" }
        );
        assert_eq!(mail.sent().len(), usize::from(accept));
        assert_eq!(prompts.lock().unwrap().len(), 1);
        assert!(prompts.lock().unwrap()[0].contains("Exact body"));
        client.cancel().await.unwrap();
        task.abort();
    }
}

#[tokio::test]
async fn oversized_pending_set_can_confirm_one_item_and_discard_the_other() {
    let (url, mail, core, task) = start().await;
    let x = ctx();
    let r=stagecoach_mcp::run::execute(core.clone(),"for(let i=0;i<2;i++) await mail.send({to:'a@example.test',subject:'large',body:'x'.repeat(30000)}); return 2;",&x,false);
    assert_eq!(r.result.unwrap(), 2);
    assert!(!r.incomplete);
    let summary = modern(
        &url,
        "tools/call",
        json!({"name":"changes","arguments":{"set_id":x.set_id}}),
        json!({}),
        "owner",
    )
    .await;
    let refs = summary["result"]["structuredContent"]["items"]["items"]
        .as_array()
        .unwrap();
    assert_eq!(refs.len(), 2);
    assert!(summary["result"]["structuredContent"].to_string().len() < 24000);
    for row in refs {
        let detail = modern(&url,"tools/call",json!({"name":"changes","arguments":{"set_id":x.set_id,"pending_id":row["pending_id"]}}),json!({}),"owner").await;
        let item = &detail["result"]["structuredContent"]["items"]["items"][0];
        assert!(item["body"].as_str().unwrap().len() < 30000);
        assert!(item["body_next"].is_object());
    }
    assert!(mail.sent().is_empty());
    let args = json!({"name":"changes","arguments":{"set_id":x.set_id,"pending_id":refs[0]["pending_id"]}});
    let shown = modern(
        &url,
        "tools/call",
        args,
        json!({"extensions":{"io.modelcontextprotocol/ui":{}}}),
        "owner",
    )
    .await;
    let id = refs[0]["pending_id"].as_str().unwrap();
    let token = &shown["result"]["_meta"]["card_tokens"][id];
    assert!(token.is_string());
    assert_eq!(shown["result"]["structuredContent"]["truncated"], true);
    assert!(
        shown["result"]["structuredContent"]["items"]["items"][0]["body"]
            .as_str()
            .unwrap()
            .len()
            < 30000
    );
    assert_eq!(
        shown["result"]["structuredContent"]["next"]["tool"],
        "changes"
    );
    let result = modern(
        &url,
        "tools/call",
        json!({"name":"apply","arguments":{"pending_id":id,"card_token":token,"action":"confirm"}}),
        json!({}),
        "owner",
    )
    .await;
    assert_eq!(
        result["result"]["structuredContent"]["items"]["items"][0]["state"],
        "confirmed"
    );
    let mut args = json!({"name":"changes","arguments":{"set_id":x.set_id,"pending_id":refs[1]["pending_id"]}});
    let caps = json!({"elicitation":{"form":{}}});
    let required = modern(&url, "tools/call", args.clone(), caps.clone(), "owner").await;
    assert_eq!(required["result"]["resultType"], "input_required");
    args["requestState"] = required["result"]["requestState"].clone();
    args["inputResponses"] = json!({"confirm":{"action":"decline"}});
    let result = modern(&url, "tools/call", args, caps, "owner").await;
    assert_eq!(
        result["result"]["structuredContent"]["items"]["items"][0]["state"],
        "discarded"
    );
    assert_eq!(mail.sent().len(), 1);
    task.abort();
}

#[tokio::test]
async fn direct_uncertain_writes_are_errors_with_actionable_summaries() {
    let (url, mail, core, task) = start().await;
    mail.script(stagecoach_journal::testing::MoveFault::ServiceAfter);
    let moved = modern(&url, "tools/call", json!({"name":"act","arguments":{"action":"archive","keys":["1@fixture"],"folder":"Inbox"}}), json!({}), "owner").await;
    let x = ctx();
    let pending = core.send(draft(), &x).unwrap();
    let id = pending["pending_id"].as_str().unwrap();
    let token = core.confirmation_preview("owner", id).unwrap().1;
    mail.fail_send();
    let sent = modern(
        &url,
        "tools/call",
        json!({"name":"apply","arguments":{"pending_id":id,"card_token":token,"action":"confirm"}}),
        json!({}),
        "owner",
    )
    .await;
    assert_eq!(
        sent["result"]["structuredContent"]["items"]["items"][0]["state"],
        "unverified"
    );
    for response in [moved, sent] {
        let result = &response["result"];
        assert_eq!(result["isError"], true, "{response}");
        assert_eq!(result["structuredContent"]["incomplete"], true);
        assert!(result["structuredContent"]["set_id"].is_string());
        let summary = result["content"][0]["text"].as_str().unwrap();
        assert!(summary.contains("Incomplete outcome"));
        assert!(summary.contains("Inspect changes before retrying"));
    }
    task.abort();
    // uncertain run is an http tool error even when script returns.
    {
        let (url, mail, _, task) = start().await;
        mail.script(stagecoach_journal::testing::MoveFault::ServiceAfter);
        let r=modern(&url,"tools/call",json!({"name":"run","arguments":{"source":"await mail.act({action:'archive',keys:['1@fixture'],folder:'Inbox'}); return 'done';"}}),json!({}),"owner").await;
        assert_eq!(r["result"]["isError"], true);
        assert_eq!(r["result"]["structuredContent"]["result"], "done");
        assert_eq!(r["result"]["structuredContent"]["ok"], false);
        task.abort();
    }
}

#[tokio::test]
async fn rejected_confirmations_are_actionable_errors_for_apply_and_elicitation() {
    use rmcp::{
        transport::{
            streamable_http_client::StreamableHttpClientTransportConfig,
            StreamableHttpClientTransport,
        },
        ServiceExt,
    };
    for route in ["apply", "mrtr", "legacy"] {
        let (url, _, core, task) = start().await;
        let original = core
            .calendar_write(
                serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(
                    json!({"event":event()}),
                )
                .unwrap()
                .into(),
                &ctx(),
            )
            .map(stagecoach_mcp::registry::CallResult::Calendar)
            .unwrap()
            .into_value()
            .unwrap()["mutation"]["event"]
            .clone();
        let mut invitation = original.clone();
        invitation["attendees"] = json!([{"address":"mailto:guest@example.test","status":null}]);
        let x = ctx();
        let pending = core
            .calendar_write(
                serde_json::from_value::<stagecoach_mcp::calendar::UpdateInput>(
                    json!({"event":invitation,"expected_revision":original["revision"]}),
                )
                .unwrap()
                .into(),
                &x,
            )
            .map(stagecoach_mcp::registry::CallResult::Calendar)
            .unwrap()
            .into_value()
            .unwrap();
        let id = pending["pending_id"].as_str().unwrap();
        let token = core.confirmation_preview("owner", id).unwrap().1;
        let mut later = original.clone();
        later["title"] = json!("Later edit");
        core.calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::UpdateInput>(
                json!({"event":later,"expected_revision":original["revision"]}),
            )
            .unwrap()
            .into(),
            &ctx(),
        )
        .map(stagecoach_mcp::registry::CallResult::Calendar)
        .unwrap()
        .into_value()
        .unwrap();
        let apply = json!({"name":"apply","arguments":{"pending_id":id,"card_token":token,"action":"confirm"}});
        let mut params = json!({"name":"changes","arguments":{"set_id":x.set_id}});
        let result = if route == "apply" {
            modern(&url, "tools/call", apply.clone(), json!({}), "owner").await["result"].clone()
        } else if route == "mrtr" {
            let caps = json!({"elicitation":{"form":{}}});
            let required = modern(&url, "tools/call", params.clone(), caps.clone(), "owner").await;
            params["requestState"] = required["result"]["requestState"].clone();
            params["inputResponses"] =
                json!({"confirm":{"action":"accept","content":{"confirm":true}}});
            modern(&url, "tools/call", params, caps, "owner").await["result"].clone()
        } else {
            let mut headers = std::collections::HashMap::new();
            headers.insert(
                axum::http::header::HOST,
                axum::http::HeaderValue::from_static("mail.example"),
            );
            let transport = StreamableHttpClientTransport::from_config(
                StreamableHttpClientTransportConfig::with_uri(url.clone())
                    .auth_header("owner")
                    .custom_headers(headers),
            );
            let client = LegacyClient {
                accept: true,
                prompts: Default::default(),
            }
            .serve(transport)
            .await
            .unwrap();
            let result = client
                .call_tool(serde_json::from_value(params).unwrap())
                .await
                .unwrap();
            client.cancel().await.unwrap();
            serde_json::to_value(result).unwrap()
        };
        assert_eq!(result["isError"], true, "{route}: {result}");
        let row = &result["structuredContent"]["items"]["items"][0];
        assert_eq!(row["state"], "rejected");
        assert_eq!(row["incomplete"], false);
        let summary = result["content"][0]["text"].as_str().unwrap();
        assert!(summary.contains("Incomplete outcome"), "{summary}");
        assert!(row["result"]["error"]
            .as_str()
            .unwrap()
            .contains("revision conflict"));
        let replay = modern(&url, "tools/call", apply, json!({}), "owner").await;
        assert_eq!(replay["result"]["isError"], true);
        let reviewed = modern(
            &url,
            "tools/call",
            json!({"name":"changes","arguments":{"set_id":x.set_id}}),
            json!({}),
            "owner",
        )
        .await;
        assert_eq!(
            reviewed["result"]["structuredContent"]["items"]["items"][0]["state"],
            "rejected"
        );
        assert_eq!(reviewed["result"]["isError"], false);
        assert!(
            reviewed["result"]["structuredContent"]["items"]["items"][0]["result"]["error"]
                .is_null()
        );
        assert!(!reviewed["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("revision conflict"));
        // The reason exists only in the result of the call that produced it, which is `summary`.
        assert!(summary.contains("revision conflict"));
        let current = core
            .calendar_read(stagecoach_mcp::calendar::ReadRequest::Get(
                serde_json::from_value(json!({"calendar":"personal","id":original["id"]})).unwrap(),
            ))
            .unwrap()
            .into_value()
            .unwrap();
        assert_eq!(current["object"]["events"][0]["title"], "Later edit");
        task.abort();
    }
}

#[tokio::test]
async fn oversized_move_labels_preserve_bounded_outcomes_review_and_undo() {
    use stagecoach_types::{MailBackend, MailKey};
    // Cover ordinary long subjects, UTF-8 boundaries, and JSON escape expansion.
    for (text, size) in [("x", 60000), ("界", 3000), ("\u{0001}", 3000)] {
        let messages = (1..=20)
            .map(|n| {
                let mut m = message(n);
                m.envelope.subject = text.repeat(size);
                m.envelope.from_name = text.repeat(3000);
                m.envelope.from_addr = "sender@example.test".repeat(3000);
                m
            })
            .collect();
        let (url, mail, _, task) = start_with_messages(messages).await;
        let keys: Vec<_> = (1..=20).map(|n| format!("{n}@fixture")).collect();
        let moved = modern(
            &url,
            "tools/call",
            json!({"name":"act","arguments":{
                "action":"archive","keys":keys,"folder":"Inbox"
            }}),
            json!({}),
            "owner",
        )
        .await;
        let result = &moved["result"];
        assert_eq!(result["isError"], false, "{moved}");
        assert!(result.to_string().len() <= 50_000);
        let data = &result["structuredContent"];
        assert!(data.to_string().len() < 24_000);
        assert_eq!(data["changes"]["total"], 20);
        assert_eq!(data["incomplete"], false);
        let set_id = data["set_id"].as_str().unwrap();
        for row in data["changes"]["items"].as_array().unwrap() {
            assert_eq!(row["state"], "executed");
            assert!(row["undone_by"].is_null());
            assert!(row["label"].as_str().unwrap().ends_with('…'));
            assert!(row["label"].to_string().len() <= 512);
            assert!(mail
                .find("Archive", &MailKey(row["key"].as_str().unwrap().into()))
                .unwrap()
                .is_some());
        }
        let review_args = json!({"name":"changes","arguments":{"set_id":set_id}});
        let reviewed = modern(&url, "tools/call", review_args.clone(), json!({}), "owner").await;
        assert_eq!(reviewed["result"]["isError"], false);
        assert_eq!(
            reviewed["result"]["structuredContent"]["changes"],
            data["changes"]
        );
        assert!(reviewed["result"].to_string().len() <= 50_000);
        let undone = modern(
            &url,
            "tools/call",
            json!({"name":"act","arguments":{
                "action":"undo","set_id":set_id
            }}),
            json!({}),
            "owner",
        )
        .await;
        assert_eq!(undone["result"]["isError"], false, "{undone}");
        assert!(undone["result"].to_string().len() <= 50_000);
        assert_eq!(
            undone["result"]["structuredContent"]["changes"]["total"],
            20
        );
        for key in keys {
            assert!(mail.find("Inbox", &MailKey(key.clone())).unwrap().is_some());
            assert!(mail.find("Archive", &MailKey(key)).unwrap().is_none());
        }
        let reviewed = modern(&url, "tools/call", review_args, json!({}), "owner").await;
        assert_eq!(reviewed["result"]["isError"], false);
        assert!(reviewed["result"]["structuredContent"]["changes"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["undone_by"].is_number()));
        task.abort();
    }
    // undo rows keep the reversal link over the wire.
    {
        let (url, _, _, task) = start_with_messages(vec![message(1)]).await;
        let archive = modern(&url,"tools/call",json!({"name":"act","arguments":{"action":"archive","folder":"Inbox","keys":["1@fixture"]}}),json!({}),"owner").await;
        let archived = &archive["result"]["structuredContent"];
        let original = &archived["changes"]["items"][0];
        assert!(
            original.get("reverses").is_none(),
            "an archive is not a reversal"
        );
        let undo = modern(
            &url,
            "tools/call",
            json!({"name":"act","arguments":{"action":"undo","set_id":archived["set_id"]}}),
            json!({}),
            "owner",
        )
        .await;
        let undone = &undo["result"]["structuredContent"];
        let reversals: Vec<_> = undone["changes"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["reverses"].is_number() && r["state"] == "executed")
            .collect();
        assert_eq!(
            reversals.len(),
            1,
            "the archive was reversed once: {undone}"
        );
        assert_eq!(
            reversals[0]["reverses"], original["id"],
            "the reversal must name the move it reverses, or the card cannot pair them"
        );
        assert_eq!(reversals[0]["key"], original["key"]);
        assert_eq!(reversals[0]["to"], original["from"], "undo moves it back");
        task.abort();
    }
}

#[tokio::test]
async fn long_query_source_has_bounded_owner_continuations_on_the_wire() {
    let (url, _, _, task) = start().await;
    let mut args = json!({"source":format!("/*{}*/return 'x'.repeat(100000);","c".repeat(60000))});
    let mut collected = String::new();
    let mut calls = 0;
    loop {
        let response = modern(
            &url,
            "tools/call",
            json!({"name":"query","arguments":args}),
            json!({}),
            "owner",
        )
        .await;
        assert!(
            response.to_string().len() <= 50000,
            "wire bytes: {}",
            response.to_string().len()
        );
        assert_eq!(response["result"]["isError"], false, "{response}");
        let output = &response["result"]["structuredContent"];
        // The fragments (not the first-page preview) re-deliver the whole value.
        if let Some(text) = output.get("value").and_then(|v| v.as_str()) {
            collected.push_str(text);
        }
        calls += 1;
        assert!(calls < 10);
        if let Some(next) = output.get("next") {
            assert!(response["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(&format!("query({})", next["args"])));
            args = next["args"].clone();
        } else {
            assert_eq!(output["truncated"], false);
            break;
        }
    }
    // The fragments re-deliver the whole value; the count of original bytes is exact.
    assert_eq!(collected.matches('x').count(), 100_000);
    task.abort();
}

#[tokio::test]
async fn continued_changes_responses_carry_card_tokens_like_first_responses() {
    let (url, mail, core, task) = start().await;
    // Two pending drafts in two different sets: a token must never cross sets.
    let set_a = ctx();
    let a = core
        .send(
            json!({"to":"a@example.test","subject":"large","body":"x".repeat(40_000)}),
            &set_a,
        )
        .unwrap();
    let id_a = a["pending_id"].as_str().unwrap().to_owned();
    let set_b = ctx();
    let b = core
        .send(
            json!({"to":"b@example.test","subject":"other","body":"short"}),
            &set_b,
        )
        .unwrap();
    let id_b = b["pending_id"].as_str().unwrap().to_owned();
    let caps = json!({"extensions":{"io.modelcontextprotocol/ui":{}}});

    // The pending ids this response actually carries, in the shapes a response can take.
    let pending_ids_in = |sc: &serde_json::Value| -> Vec<String> {
        let mut ids: Vec<String> = sc["items"]["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["state"] == "pending")
            .filter_map(|r| r["pending_id"].as_str().map(str::to_owned))
            .collect();
        // A continuation page may carry one pending row or several packed together.
        for row in support::rows_of(sc) {
            if row["state"] == "pending" {
                if let Some(id) = row["pending_id"].as_str() {
                    ids.push(id.to_owned());
                }
            }
        }
        ids.sort();
        ids
    };
    let token_keys = |r: &serde_json::Value| -> Vec<String> {
        let mut keys: Vec<String> = r["result"]["_meta"]["card_tokens"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        keys
    };

    // First response of set A: only A's pending row is shown, so only A's token is attached.
    let first = modern(
        &url,
        "tools/call",
        json!({"name":"changes","arguments":{"set_id":set_a.set_id,"pending_id":id_a}}),
        caps.clone(),
        "owner",
    )
    .await;
    let sc = &first["result"]["structuredContent"];
    assert_eq!(
        pending_ids_in(sc),
        vec![id_a.clone()],
        "fixture: one pending row in set A"
    );
    assert_eq!(
        token_keys(&first),
        vec![id_a.clone()],
        "set B's token must not ride along: {first}"
    );
    let token_a = first["result"]["_meta"]["card_tokens"][id_a.clone()]
        .as_str()
        .expect("the first response carries the card token")
        .to_owned();
    assert!(
        !sc.to_string().contains(&token_a),
        "the token never enters the payload"
    );

    // Every continuation of the same screen obeys the same rule.
    let next = first["result"]["structuredContent"]["next"]
        .as_object()
        .expect("this set pages")
        .clone();
    let mut page = json!({"name":next["tool"], "arguments":next["args"]});
    let mut steps = 0;
    loop {
        let response = modern(&url, "tools/call", page, caps.clone(), "owner").await;
        let sc = &response["result"]["structuredContent"];
        assert_eq!(
            token_keys(&response),
            pending_ids_in(sc),
            "card_tokens must name exactly the pending rows present in this response: {response}"
        );
        assert!(
            !response["result"].to_string().contains(&id_b),
            "set B's pending row never appears on set A's screen"
        );
        let Some(n) = sc.get("next").and_then(|n| n.as_object()).cloned() else {
            break;
        };
        page = json!({"name":n["tool"], "arguments":n["args"]});
        steps += 1;
        assert!(steps < 10);
    }
    // The token still confirms exactly this pending row.
    let applied = modern(
        &url,
        "tools/call",
        json!({"name":"apply","arguments":{"pending_id":id_a.clone(),"card_token":token_a,"action":"discard"}}),
        json!({}),
        "owner",
    )
    .await;
    assert_eq!(
        applied["result"]["structuredContent"]["items"]["items"][0]["state"],
        "discarded"
    );
    assert_eq!(mail.sent().len(), 0);
    task.abort();
}

#[tokio::test]
async fn skills_discovery_and_resource_fallback_serve_the_packaged_bytes() {
    use rmcp::model::SkillResource;
    use std::{collections::BTreeSet, fs, path::Path, process::Command};

    let package = tempfile::tempdir().unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    assert!(Command::new(root.join("tools/build-plugin.sh"))
        .arg("https://fixture.invalid/mcp")
        .arg(package.path())
        .status()
        .unwrap()
        .success());
    let directory = package.path().join("skills/stagecoach");
    fn files(dir: &Path) -> BTreeSet<std::path::PathBuf> {
        let mut found = BTreeSet::new();
        for child in fs::read_dir(dir).unwrap() {
            let path = child.unwrap().path();
            if path.is_dir() {
                found.extend(files(&path));
            } else {
                found.insert(path);
            }
        }
        found
    }
    let (url, _, _, task) = start().await;
    let call = |method, args| modern(&url, method, args, json!({}), "owner");
    let discover = call("server/discover", json!({})).await;
    assert_eq!(
        discover["result"]["capabilities"]["extensions"]["io.modelcontextprotocol/skills"],
        json!({})
    );
    let listed = call("skills/list", json!({})).await;
    let skills = listed["result"]["skills"].as_array().unwrap();
    assert_eq!(skills.len(), 1);
    let skill = &skills[0];
    assert_eq!(skill["uri"], "skill://stagecoach/SKILL.md");
    assert_eq!(skill["frontmatter"]["name"], "stagecoach");
    let guide = fs::read_to_string(directory.join("SKILL.md")).unwrap();
    assert_eq!(
        guide.lines().find_map(|l| l.strip_prefix("description: ")),
        skill["frontmatter"]["description"].as_str()
    );
    let got = call("skills/get", json!({"uri":skill["uri"]})).await;
    assert_eq!(&got["result"]["skill"], skill);
    let fallback = call("resources/list", json!({})).await;
    let listed_uris: BTreeSet<_> = fallback["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["mimeType"] == "text/markdown")
        .map(|r| r["uri"].as_str().unwrap())
        .collect();
    let mut served = BTreeSet::new();
    let mut manifest_uris = BTreeSet::new();
    for entry in skill["resources"].as_array().unwrap() {
        let uri = entry["uri"].as_str().unwrap();
        manifest_uris.insert(uri);
        let path = directory.join(uri.strip_prefix("skill://stagecoach/").unwrap());
        let source = root
            .join("plugin/skills/stagecoach")
            .join(path.strip_prefix(&directory).unwrap());
        let expected = fs::read(&source).unwrap();
        assert_eq!(fs::read(&path).unwrap(), expected);
        served.insert(path);
        let read = call("resources/read", json!({"uri":uri})).await;
        let content = &read["result"]["contents"][0];
        assert_eq!(content["uri"], uri);
        assert_eq!(content["mimeType"], "text/markdown");
        assert_eq!(content["text"].as_str().unwrap().as_bytes(), expected);
        let descriptor: SkillResource = serde_json::from_value(entry.clone()).unwrap();
        descriptor.verify(&expected).unwrap();
    }
    assert_eq!(served, files(&directory));
    assert_eq!(manifest_uris, listed_uris);
    for (method, args) in [
        ("skills/get", json!({"uri":"skill://other/SKILL.md"})),
        ("skills/list", json!({"cursor":"unknown"})),
        (
            "resources/read",
            json!({"uri":"skill://stagecoach/absent.md"}),
        ),
    ] {
        let error = call(method, args).await;
        assert_eq!(error["error"]["code"], -32602, "{error}");
    }
    task.abort();
}

/// `send` is one call for a model whose user is ready to confirm now: on a host with cards it
/// opens on the exact message with its token; on a host without cards the person confirms
/// through elicitation, and nothing is sent until they do.
#[tokio::test]
async fn send_opens_its_card_or_asks_through_elicitation_and_never_sends_by_itself() {
    let (url, mail, _core, task) = start().await;
    let list = modern(&url, "tools/list", json!({}), json!({}), "owner").await;
    let tools = list["result"]["tools"].as_array().unwrap();
    let tool = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap().clone();
    let send = tool("send");
    assert_eq!(
        send["_meta"]["ui"]["resourceUri"],
        stagecoach_mcp::registry::CARD_URI
    );
    assert!(send.get("title").is_none(), "not an entry point");
    assert!(send["_meta"].get("openai/ui").is_none());
    assert_eq!(send["annotations"]["destructiveHint"], true);
    assert_eq!(send["annotations"]["readOnlyHint"], false);
    assert_eq!(send["inputSchema"]["required"], json!(["body"]));
    // The model may draft instead: reversible, and requesting no card.
    let save = tool("draft");
    assert_eq!(save["annotations"]["destructiveHint"], false);
    assert!(save.get("_meta").is_none());
    assert_eq!(save["inputSchema"], send["inputSchema"]);
    // A model mail read stays text: `read` requests no card.
    assert!(tool("read").get("_meta").is_none());
    assert_eq!(
        tool("changes")["_meta"]["ui"]["resourceUri"],
        stagecoach_mcp::registry::CARD_URI
    );

    // Apps host: one call returns the prepared item and its card token, nothing sent.
    let apps = json!({"extensions":{"io.modelcontextprotocol/ui":{}}});
    let r = modern(
        &url,
        "tools/call",
        json!({"name":"send","arguments":draft()}),
        apps,
        "owner",
    )
    .await;
    assert_eq!(r["result"]["isError"], false, "{r}");
    let sc = &r["result"]["structuredContent"];
    assert_eq!(sc["view"], "changes");
    let row = &sc["items"]["items"][0];
    assert_eq!(row["state"], "pending");
    assert_eq!(row["kind"], "mail");
    assert_eq!(row["body"], "Exact body");
    assert_eq!(row["inline_ok"], true);
    assert_eq!(
        sc["pending_next"],
        json!({"tool":"changes","args":{"set_id":row["set_id"],"pending_id":row["pending_id"]}})
    );
    let id = row["pending_id"].as_str().unwrap();
    let token = r["result"]["_meta"]["card_tokens"][id]
        .as_str()
        .expect("the card token rides along");
    assert!(!sc.to_string().contains(token));
    let text = r["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains(&format!(
            "changes({{set_id:\"{}\",pending_id:\"{id}\"}})",
            row["set_id"].as_str().unwrap()
        )),
        "{text}"
    );
    assert!(text.contains("cannot be given here"), "{text}");
    assert!(mail.sent().is_empty());

    // A host without cards: the same call asks the person. Declining discards; nothing is sent.
    let caps = json!({"elicitation":{"form":{}}});
    let ask = json!({"name":"send","arguments":draft()});
    let required = modern(&url, "tools/call", ask.clone(), caps.clone(), "owner").await;
    assert_eq!(
        required["result"]["resultType"], "input_required",
        "{required}"
    );
    assert!(
        required["result"]["inputRequests"]["confirm"]["params"]["message"]
            .as_str()
            .unwrap()
            .contains("Exact body")
    );
    let mut answer = ask.clone();
    answer["requestState"] = required["result"]["requestState"].clone();
    answer["inputResponses"] = json!({"confirm":{"action":"decline"}});
    let declined = modern(&url, "tools/call", answer, caps.clone(), "owner").await;
    let row = &declined["result"]["structuredContent"]["items"]["items"][0];
    let declined_id = row["pending_id"].as_str().unwrap();
    assert_eq!(row["state"], "discarded", "{declined}");
    assert_eq!(row["body"], "Exact body");
    assert!(mail.sent().is_empty());

    // Accepting sends exactly that message once; the answered request cannot be replayed.
    let required = modern(&url, "tools/call", ask.clone(), caps.clone(), "owner").await;
    assert_eq!(required["result"]["resultType"], "input_required");
    let mut accept = ask.clone();
    accept["requestState"] = required["result"]["requestState"].clone();
    accept["inputResponses"] = json!({"confirm":{"action":"accept","content":{"confirm":true}}});
    let sent = modern(&url, "tools/call", accept.clone(), caps.clone(), "owner").await;
    assert_eq!(sent["result"]["isError"], false, "{sent}");
    assert_eq!(
        sent["result"]["structuredContent"]["items"]["items"][0]["state"],
        "confirmed"
    );
    let sent_id = sent["result"]["structuredContent"]["items"]["items"][0]["pending_id"]
        .as_str()
        .unwrap();
    assert_eq!(mail.sent().len(), 1);
    assert_eq!(mail.sent()[0].body, "Exact body");
    assert_eq!(
        modern(&url, "tools/call", accept, caps.clone(), "owner").await["result"]["isError"],
        true
    );
    assert_eq!(mail.sent().len(), 1);
    // Another subject's answer is refused: the request is bound to its subject.
    let required = modern(&url, "tools/call", ask.clone(), caps.clone(), "owner").await;
    let mut wrong = ask.clone();
    wrong["requestState"] = required["result"]["requestState"].clone();
    wrong["inputResponses"] = json!({"confirm":{"action":"accept","content":{"confirm":true}}});
    assert_eq!(
        modern(&url, "tools/call", wrong, caps.clone(), "other").await["result"]["isError"],
        true
    );
    assert_eq!(mail.sent().len(), 1);
    // The two sends nobody answered are the person's decisions in `status`; the sent and the
    // discarded ones are not.
    let status = modern(
        &url,
        "tools/call",
        json!({"name":"status","arguments":{}}),
        json!({}),
        "owner",
    )
    .await;
    let sc = &status["result"]["structuredContent"];
    assert_eq!(sc["decisions"]["pending_confirmations"], 2);
    assert_eq!(sc["needs_you"], 2);
    let waiting: Vec<&str> = sc["pending"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["pending_id"].as_str().unwrap())
        .collect();
    assert!(waiting.contains(&id), "{waiting:?}");
    assert!(waiting.iter().all(|p| *p != sent_id && *p != declined_id));
    task.abort();
}
