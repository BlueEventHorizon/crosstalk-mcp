use rmcp::{
    ClientHandler, ClientLifecycleMode, ClientServiceExt, RoleClient, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, ClientCapabilities, ClientConfig,
        ElicitRequestParams, ElicitResult, ElicitationAction, ErrorData, ProtocolVersion,
    },
    service::{Peer, RunningService},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
};

const BIN: &str = env!("CARGO_BIN_EXE_crosstalk-mcp");
struct Fixture;
impl ClientHandler for Fixture {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(
            ClientCapabilities::builder().enable_elicitation().build(),
            rmcp::model::Implementation::new("test", "1"),
        )
    }
    async fn create_elicitation(
        &self,
        req: ElicitRequestParams,
        _: rmcp::service::RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        let ElicitRequestParams::FormElicitationParams { message, .. } = req else {
            panic!()
        };
        assert!(message.contains("24時間"));
        Ok(ElicitResult::new(ElicitationAction::Accept).with_content(json!({"decision":"送信"})))
    }
}
type Client = RunningService<RoleClient, Fixture>;
async fn server(path: &Path) -> (Child, String) {
    let mut child = Command::new(BIN)
        .env("HOME", std::fs::canonicalize(".temp").unwrap())
        .args(["http", "0"])
        .arg(path)
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut line)
        .await
        .unwrap();
    assert!(line.starts_with("http://127.0.0.1:"), "{line}");
    (child, line.trim().to_owned())
}
async fn http(url: &str) -> Client {
    let port = url.rsplit(':').next().unwrap().split('/').next().unwrap();
    let record: Value = serde_json::from_slice(
        &std::fs::read(format!(".temp/.crosstalk-mcp/{port}.json")).unwrap(),
    )
    .unwrap();
    let config = StreamableHttpClientTransportConfig::with_uri(url.to_owned())
        .auth_header(record["bearer"].as_str().unwrap());
    Fixture
        .serve(StreamableHttpClientTransport::from_config(config))
        .await
        .unwrap()
}
fn answer(req: CallToolRequestParams, state: String, decision: &str) -> CallToolRequestParams {
    req.with_request_state(state).with_input_responses(
        [(
            "review".into(),
            json!({"action":"accept","content":{"decision":decision}}),
        )]
        .into(),
    )
}
async fn preview_message(client: &Peer<RoleClient>, req: &CallToolRequestParams) -> String {
    preview_for(client, req, &req.arguments.as_ref().unwrap()["to"]).await
}
async fn preview_for(client: &Peer<RoleClient>, req: &CallToolRequestParams, to: &Value) -> String {
    let CallToolResponse::InputRequired(form) = client.call_tool_once(req.clone()).await.unwrap()
    else {
        panic!("確認要求が必要です")
    };
    let form_json = serde_json::to_value(&form).unwrap();
    let msg = form_json["inputRequests"]["review"]["params"]["message"]
        .as_str()
        .unwrap();
    let to = to.as_str().unwrap();
    assert!(msg.ends_with(&format!(
        "宛先：Claude Code（{to}）\n件名：設計\n本文：\n依頼\n補足"
    )));
    form.request_state.unwrap()
}
async fn call(client: &Peer<RoleClient>, name: &'static str, args: Value) -> Value {
    let req = CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    let r = match client.call_tool_once(req.clone()).await.unwrap() {
        CallToolResponse::InputRequired(form) => {
            assert_eq!(name, "send_message");
            client
                .call_tool(answer(req, form.request_state.unwrap(), "送信"))
                .await
                .unwrap()
        }
        CallToolResponse::Complete(r) => r,
        _ => panic!("未対応の応答"),
    };
    let v = r.structured_content.expect("構造化応答");
    assert_eq!(
        r.is_error.unwrap_or_default(),
        v.get("error").is_some(),
        "{name}"
    );
    v
}
#[tokio::test]
async fn round_trip() {
    tokio::time::timeout(Duration::from_secs(25), scenario())
        .await
        .expect("試験時間超過");
}
async fn stdio_client(url: &str) -> (Child, Client) {
    let port = url.rsplit(':').next().unwrap().split('/').next().unwrap();
    let mut relay = Command::new(BIN)
        .env("HOME", std::fs::canonicalize(".temp").unwrap())
        .args(["stdio", port])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let a = Fixture
        .serve_with_lifecycle(
            (relay.stdout.take().unwrap(), relay.stdin.take().unwrap()),
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .unwrap();
    (relay, a)
}
async fn scenario() {
    std::fs::create_dir_all(".temp").unwrap();
    let db = Path::new(".temp").join(format!("{}.sqlite", uuid::Uuid::new_v4()));
    let (mut hub, url) = server(&db).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for method in [
        reqwest::Method::GET,
        reqwest::Method::POST,
        reqwest::Method::DELETE,
    ] {
        for wrong in [false, true] {
            let mut req = client.request(method.clone(), &url);
            if wrong {
                req = req.bearer_auth("wrong");
            }
            assert_eq!(req.send().await.unwrap().status(), 401);
        }
    }
    let (mut relay, a) = stdio_client(&url).await;
    let b = http(&url).await;
    let c = http(&url).await;
    let mut names: Vec<_> = a
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "check_inbox",
            "close_thread",
            "list_agents",
            "list_threads",
            "mark_as_read",
            "open_mailbox",
            "read_thread",
            "revoke_approval",
            "send_message",
            "whoami"
        ]
    );
    assert_eq!(
        call(&a, "whoami", json!({})).await,
        json!({"registered":false})
    );
    assert_eq!(
        a.call_tool(scoped(json!("unexpected"), "whoami", json!({})))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );
    assert!(call(&a, "list_threads", json!({})).await["error"].is_string());
    let x = http(&url).await;
    let y = http(&url).await;
    let candidate = json!({"mode":"register","name":"repo@codex#1"});
    for args in [
        json!({"mode":"resume","name":"repo@codex#1"}),
        json!({"name":"repo@codex#1"}),
        json!({"mode":"register","name":"repo@codex#1","address":"other"}),
        json!({"mode":"auto","name":"repo@codex#1"}),
    ] {
        assert!(call(&x, "open_mailbox", args).await["error"].is_string());
    }
    assert_eq!(call(&x, "whoami", json!({})).await["registered"], false);
    assert!(call(&x, "list_agents", json!({"approved_only":true})).await["error"].is_string());
    assert_eq!(
        call(&x, "list_agents", json!({"name":"repo@codex#1"})).await["available"],
        true
    );
    let (p, q) = tokio::join!(
        call(&x, "open_mailbox", candidate.clone()),
        call(&y, "open_mailbox", candidate)
    );
    assert_ne!(p["address"].is_string(), q["address"].is_string());
    let loser = if p["address"].is_string() { &y } else { &x };
    assert_eq!(call(loser, "whoami", json!({})).await["registered"], false);
    assert!(
        call(
            loser,
            "open_mailbox",
            json!({"mode":"register","name":"repo@codex#1"})
        )
        .await["error"]
            .is_string()
    );
    assert!(
        call(
            loser,
            "open_mailbox",
            json!({"mode":"register","name":"repo@codex#2"})
        )
        .await["address"]
            .is_string()
    );
    let filter = json!({"project":"REPO","agent":"codex","query":"#1","status":"online"});
    let preview = call(&a, "list_agents", filter.clone()).await;
    assert_eq!(
        preview,
        json!({"agents":[{"name":"repo@codex#1","status":"online"}]})
    );
    assert!(call(&a, "list_agents", json!({"status":"invalid"})).await["error"].is_string());
    x.cancel().await.unwrap();
    y.cancel().await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let result = call(
                &a,
                "list_agents",
                json!({"project":"repo","status":"offline"}),
            )
            .await;
            if result["agents"].as_array().unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("MCP セッション終了後もオンラインです");
    let register = |client: &'static str| json!({"mode":"register","name":client});
    let first = call(&a, "open_mailbox", register("Codex")).await;
    let second = call(&b, "open_mailbox", register("Claude Code")).await;
    let third = call(&c, "open_mailbox", register("Claude Code#2")).await;
    assert!(
        first.get("token").is_none()
            && second["address"].is_string()
            && third["address"].is_string()
    );
    assert_ne!(second["address"], third["address"]);
    let agents = call(&a, "list_agents", json!({})).await;
    assert_eq!(agents["agents"].as_array().unwrap().len(), 5);
    let exact = call(&a, "list_agents", json!({"name":"Claude Code"})).await;
    assert_eq!(exact["available"], false);
    assert_eq!(exact["agents"].as_array().unwrap().len(), 1);
    let filtered = call(
        &a,
        "list_agents",
        json!({"name":"Claude Code","status":"offline"}),
    )
    .await;
    assert_eq!(filtered, json!({"agents":[],"available":false}));
    for args in [
        json!({"body":"未指定"}),
        json!({"to":second["address"],"body":"件名なし"}),
        json!({"thread":1,"to":second["address"],"subject":"混在","body":"禁止"}),
        json!({"thread":1,"subject":"混在","body":"禁止"}),
    ] {
        assert!(call(&a, "send_message", args).await["error"].is_string());
    }
    assert_eq!(
        call(&a, "list_threads", json!({})).await["threads"],
        json!([])
    );
    let mine = call(
        &b,
        "list_agents",
        json!({"agent":"codex","status":"online"}),
    )
    .await;
    assert_eq!(
        mine["agents"],
        json!([{"name":"Codex","address":first["address"],"status":"online","is_self":false}])
    );
    assert_eq!(
        call(&a, "list_agents", json!({"query":"Claude","role":"tester"})).await["agents"],
        json!([])
    );
    assert!(!agents.to_string().contains("token"));
    let draft = CallToolRequestParams::new("send_message").with_arguments(
        json!({"to":second["address"],"subject":"設計","body":"依頼\n補足"})
            .as_object()
            .unwrap()
            .clone(),
    );
    for (decision, status) in [("修正", "revise"), ("キャンセル", "cancelled")] {
        let state = preview_message(&a, &draft).await;
        let request = answer(draft.clone(), state, decision);
        let result = a.call_tool_once(request.clone()).await.unwrap();
        let CallToolResponse::Complete(result) = result else {
            panic!()
        };
        assert_eq!(
            result.structured_content.unwrap(),
            json!({"sent":false,"status":status})
        );
        assert!(a.call_tool(request).await.unwrap().is_error.unwrap());
    }
    let state = preview_message(&a, &draft).await;
    let request = answer(draft.clone(), state, "送信");
    assert!(
        c.call_tool(request.clone())
            .await
            .unwrap()
            .is_error
            .unwrap()
    );
    for (key, value) in [
        ("to", third["address"].clone()),
        ("subject", json!("別件")),
        ("body", json!("変更")),
    ] {
        let state = preview_message(&a, &draft).await;
        let original = answer(draft.clone(), state, "送信");
        let mut altered = original.clone();
        altered
            .arguments
            .as_mut()
            .unwrap()
            .insert(key.into(), value);
        assert!(a.call_tool(altered).await.unwrap().is_error.unwrap());
        assert!(a.call_tool(original).await.unwrap().is_error.unwrap());
    }
    assert!(a.call_tool(request).await.unwrap().is_error.unwrap());
    for action in ["decline", "cancel"] {
        let state = preview_message(&a, &draft).await;
        let rejected = draft
            .clone()
            .with_request_state(state)
            .with_input_responses(
                [(
                    "review".into(),
                    json!({"action":action,"content":{"decision":"送信"}}),
                )]
                .into(),
            );
        assert_eq!(
            a.call_tool(rejected)
                .await
                .unwrap()
                .structured_content
                .unwrap()["sent"],
            false
        );
    }
    assert_eq!(
        call(&b, "list_threads", json!({})).await["threads"],
        json!([])
    );
    let (inbox, created) = tokio::join!(
        call(&b, "check_inbox", json!({"wait_seconds":3600})),
        async {
            tokio::time::sleep(Duration::from_millis(60)).await;
            call(
                &a,
                "send_message",
                json!({"to":second["address"],"subject":"設計","body":"依頼"}),
            )
            .await
        }
    );
    let t = created["thread"].as_i64().expect("作成");
    assert_eq!(inbox["items"][0]["thread"], t);
    for (name, args) in [
        (
            "send_message",
            json!({"thread":t,"body":"偽装","sender":second["address"]}),
        ),
        (
            "read_thread",
            json!({"thread":t,"after":0,"wait_seconds":86401}),
        ),
        ("check_inbox", json!({"wait_seconds":0})),
        ("check_inbox", json!({"wait_seconds":1.5})),
        ("read_thread", json!({"thread":t,"wait_seconds":1})),
        ("open_mailbox", json!({"mode":"register","name":"二重登録"})),
    ] {
        assert!(call(&a, name, args).await["error"].is_string());
    }
    let params = CallToolRequestParams::new("read_thread").with_arguments(
        json!({"thread":t,"after":created["seq"],"wait_seconds":3600})
            .as_object()
            .unwrap()
            .clone(),
    );
    let pending = a
        .send_request_with_option(
            rmcp::model::ClientRequest::CallToolRequest(rmcp::model::Request::new(params)),
            Default::default(),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let me = tokio::time::timeout(Duration::from_secs(3), call(&a, "whoami", json!({})))
        .await
        .expect("返信待ちと同じ接続で登録状態を取得できる");
    assert_eq!(me["address"], first["address"]);
    pending.cancel(None).await.unwrap();
    assert_eq!(call(&c, "check_inbox", json!({})).await["items"], json!([]));
    for name in ["read_thread", "send_message", "close_thread"] {
        let mut args = json!({"thread":t});
        if name == "send_message" {
            args["body"] = json!("無権限");
        }
        assert!(call(&c, name, args).await["error"].is_string());
    }
    let (reply, sent) = tokio::join!(
        call(
            &a,
            "read_thread",
            json!({"thread":t,"after":created["seq"],"wait_seconds":3600})
        ),
        async {
            tokio::time::sleep(Duration::from_millis(60)).await;
            call(&b, "send_message", json!({"thread":t,"body":"質問"})).await
        }
    );
    assert_eq!(reply["messages"][0]["body"], "質問");
    assert_eq!(reply["messages"][0]["seq"], sent["seq"]);
    let extra = call(&a, "send_message", json!({"thread":t,"body":"補足"})).await;
    assert_eq!(
        call(&b, "mark_as_read", json!({"thread":t,"seq":created["seq"]})).await["ok"],
        true
    );
    let unread = call(&b, "check_inbox", json!({})).await;
    assert_eq!(unread["items"].as_array().unwrap().len(), 1);
    assert_eq!(unread["items"][0]["seq"], extra["seq"]);
    assert_eq!(
        call(
            &a,
            "read_thread",
            json!({"thread":t,"after":sent["seq"],"wait_seconds":1})
        )
        .await["timeout"],
        true
    );
    let result = call(&b, "send_message", json!({"thread":t,"body":"結果"})).await;
    assert_eq!(
        call(
            &a,
            "read_thread",
            json!({"thread":t,"after":extra["seq"],"wait_seconds":3600})
        )
        .await["messages"][0]["body"],
        "結果"
    );
    assert_eq!(
        call(&a, "close_thread", json!({"thread":t})).await["closed"],
        true
    );
    assert_eq!(
        call(
            &b,
            "read_thread",
            json!({"thread":t,"after":result["seq"],"wait_seconds":3600})
        )
        .await["closed"],
        true
    );
    assert!(
        call(&b, "send_message", json!({"thread":t,"body":"終了後"})).await["error"].is_string()
    );
    let other = call(
        &b,
        "send_message",
        json!({"to":first["address"],"subject":"別件","body":"別件"}),
    )
    .await;
    assert_ne!(other["thread"], t);
    assert_eq!(
        call(&a, "check_inbox", json!({})).await["items"][2]["thread"],
        other["thread"]
    );
    a.cancel().await.unwrap();
    b.cancel().await.unwrap();
    c.cancel().await.unwrap();
    relay.kill().await.unwrap();
    hub.kill().await.unwrap();
    let (mut hub, url) = server(&db).await;
    let resumed = http(&url).await;
    assert_eq!(
        call(&resumed, "list_agents", json!({"status":"online"})).await["agents"],
        json!([])
    );
    assert!(
        call(
            &resumed,
            "open_mailbox",
            json!({"mode":"resume","token":"invalid"})
        )
        .await["error"]
            .is_string()
    );
    let restored = call(
        &resumed,
        "open_mailbox",
        json!({"mode":"resume","name":"Codex"}),
    )
    .await;
    assert_eq!(restored["address"], first["address"]);
    assert_eq!(restored, json!({"address":first["address"]}));
    assert_eq!(
        call(&resumed, "list_agents", json!({"status":"online"})).await["agents"][0]["is_self"],
        true
    );
    let me = call(&resumed, "whoami", json!({})).await;
    assert_eq!(
        me,
        json!({"registered":true,"name":"Codex","address":first["address"]})
    );
    let list = call(&resumed, "list_threads", json!({})).await;
    assert_eq!(list["threads"].as_array().unwrap().len(), 2);
    assert_eq!(list["threads"][1]["closed"], true);
    assert_eq!(list["threads"][1]["peer"]["address"], second["address"]);
    assert_eq!(list["threads"][1]["thread"], t);
    let history = call(&resumed, "read_thread", json!({"thread":t})).await;
    assert_eq!(history["closed"], true);
    assert_eq!(history["messages"].as_array().unwrap().len(), 4);
    resumed.cancel().await.unwrap();
    hub.kill().await.unwrap();
    std::fs::remove_file(db).unwrap();
}

#[tokio::test]
async fn manual_inbox_after_restart() {
    tokio::time::timeout(Duration::from_secs(15), async {
        std::fs::create_dir_all(".temp").unwrap();
        let db = Path::new(".temp").join(format!("{}.sqlite", uuid::Uuid::new_v4()));
        let (mut hub, url) = server(&db).await;
        let receiver = http(&url).await;
        let mailbox = call(
            &receiver,
            "open_mailbox",
            json!({"mode":"register","name":"repo@claude#1"}),
        )
        .await;
        assert_eq!(
            call(&receiver, "check_inbox", json!({})).await["items"],
            json!([])
        );
        receiver.cancel().await.unwrap();
        hub.kill().await.unwrap();

        let (mut hub, url) = server(&db).await;
        let sender = http(&url).await;
        let from = call(
            &sender,
            "open_mailbox",
            json!({"mode":"register","name":"repo@codex#1"}),
        )
        .await;
        let sent = call(
            &sender,
            "send_message",
            json!({"to":mailbox["address"],"subject":"確認","body":"切断中の依頼"}),
        )
        .await;
        assert!(sent["seq"].is_number());
        let receiver = http(&url).await;
        // 同じプロジェクトの Codex は復帰候補に含めない。検索だけでは登録されない。
        let candidates = call(
            &receiver,
            "list_agents",
            json!({"project":"repo","agent":"claude"}),
        )
        .await;
        assert_eq!(
            candidates["agents"],
            json!([{"name":"repo@claude#1","status":"offline"}])
        );
        assert_eq!(
            call(&receiver, "whoami", json!({})).await["registered"],
            false
        );
        let restored = call(
            &receiver,
            "open_mailbox",
            json!({"mode":"resume","name":"repo@claude#1"}),
        )
        .await;
        assert_eq!(restored["address"], mailbox["address"]);
        assert_eq!(
            call(&receiver, "whoami", json!({})).await["name"],
            candidates["agents"][0]["name"]
        );
        // 既存の接続を残したまま、別の接続から同じメールボックスに復帰する。
        let another = http(&url).await;
        let active = call(
            &another,
            "list_agents",
            json!({"project":"repo","agent":"claude"}),
        )
        .await;
        assert_eq!(
            active["agents"],
            json!([{"name":"repo@claude#1","status":"online"}])
        );
        let resumed = call(
            &another,
            "open_mailbox",
            json!({"mode":"resume","name":"repo@claude#1"}),
        )
        .await;
        assert_eq!(resumed["address"], mailbox["address"]);
        let unread = call(&receiver, "check_inbox", json!({})).await;
        assert_eq!(unread["items"].as_array().unwrap().len(), 1);
        let item = &unread["items"][0];
        assert_eq!(item["sender"], from["address"]);
        assert_eq!(item["seq"], sent["seq"]);
        let history = call(&receiver, "read_thread", json!({"thread":item["thread"]})).await;
        assert_eq!(history["messages"][0]["body"], "切断中の依頼");
        assert_eq!(
            call(&another, "read_thread", json!({"thread":item["thread"]})).await,
            history
        );
        assert_eq!(call(&another, "check_inbox", json!({})).await, unread);
        assert_eq!(call(&receiver, "check_inbox", json!({})).await, unread);
        assert_eq!(
            call(
                &receiver,
                "mark_as_read",
                json!({"thread":item["thread"],"seq":item["seq"]})
            )
            .await["ok"],
            true
        );
        assert_eq!(
            call(&receiver, "check_inbox", json!({})).await["items"],
            json!([])
        );
        assert_eq!(
            call(&sender, "check_inbox", json!({})).await["items"],
            json!([])
        );
        assert_eq!(
            call(&another, "check_inbox", json!({})).await["items"],
            json!([])
        );
        another.cancel().await.unwrap();
        assert_eq!(
            call(&receiver, "whoami", json!({})).await["address"],
            mailbox["address"]
        );
        receiver.cancel().await.unwrap();
        sender.cancel().await.unwrap();
        hub.kill().await.unwrap();
        std::fs::remove_file(db).unwrap();
    })
    .await
    .expect("新着確認の試験時間超過");
}

#[tokio::test]
async fn mailbox_cleanup() {
    std::fs::create_dir_all(".temp").unwrap();
    let db = Path::new(".temp").join(format!("{}.sqlite", uuid::Uuid::new_v4()));
    let (mut hub, url) = server(&db).await;
    let a = http(&url).await;
    let b = http(&url).await;
    let name = json!({"mode":"register","name":"repo@claude#1"});
    let owner = call(&a, "open_mailbox", name.clone()).await;
    call(
        &b,
        "open_mailbox",
        json!({"mode":"register","name":"repo@codex#1"}),
    )
    .await;
    let request = json!({"to":owner["address"],"subject":"確認","body":"元の会話"});
    let sent = call(&b, "send_message", request.clone()).await;
    let thread = json!({"thread":sent["thread"]});
    let result = Command::new(BIN)
        .args(["mailbox", "list"])
        .arg(&db)
        .output()
        .await
        .unwrap();
    assert!(result.status.success());
    let rows = String::from_utf8(result.stdout).unwrap();
    assert!(!rows.contains("token"));
    assert!(!rows.contains("元の会話"));
    let target = rows
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["name"] == name["name"])
        .unwrap();
    assert_eq!(target["unread"], 1);
    let revision = target["revision"].as_str().unwrap();
    let remove = |confirm: bool| {
        let mut cmd = Command::new(BIN);
        cmd.args(["mailbox", "delete"]).arg(&db);
        if confirm {
            cmd.arg("--confirm");
        }
        cmd.arg(revision);
        cmd
    };
    assert!(!remove(false).output().await.unwrap().status.success());
    assert!(remove(true).output().await.unwrap().status.success());
    assert!(!remove(true).output().await.unwrap().status.success());
    assert!(call(&a, "read_thread", thread.clone()).await["error"].is_string());
    assert_eq!(call(&a, "whoami", json!({})).await["registered"], false);
    assert!(
        call(
            &a,
            "open_mailbox",
            json!({"mode":"resume","name":"repo@claude#1"})
        )
        .await["error"]
            .is_string()
    );
    assert!(call(&b, "send_message", request).await["error"].is_string());
    assert!(
        call(
            &b,
            "send_message",
            json!({"thread":sent["thread"],"body":"追加"})
        )
        .await["error"]
            .is_string()
    );
    assert_eq!(
        call(&b, "list_agents", json!({"agent":"claude"})).await["agents"],
        json!([])
    );
    let new_owner = call(&a, "open_mailbox", name).await;
    assert!(new_owner["address"].is_string());
    assert_ne!(new_owner["address"], owner["address"]);
    assert!(call(&a, "read_thread", thread.clone()).await["error"].is_string());
    let history = call(&b, "read_thread", thread).await;
    assert_eq!(history["closed"], true);
    assert_eq!(history["messages"][0]["body"], "元の会話");
    a.cancel().await.unwrap();
    b.cancel().await.unwrap();
    hub.kill().await.unwrap();
    let (mut hub, url) = server(&db).await;
    let session = http(&url).await;
    assert!(
        call(
            &session,
            "open_mailbox",
            json!({"mode":"resume","name":"repo@claude#1","address":owner["address"]})
        )
        .await["error"]
            .is_string()
    );
    assert_eq!(
        call(&session, "list_agents", json!({"agent":"claude"})).await["agents"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    session.cancel().await.unwrap();
    hub.kill().await.unwrap();
    std::fs::remove_file(db).unwrap();
}

#[tokio::test]
async fn concurrent_stdio_startup() {
    use std::os::unix::fs::MetadataExt;
    let home = std::env::current_dir()
        .unwrap()
        .join(".temp")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&home).unwrap();
    let db = home.join("shared.sqlite");
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
        .to_string();
    let relay = || {
        Command::new(BIN)
            .env("HOME", &home)
            .args(["stdio", &port])
            .arg(&db)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };
    let mut a = relay();
    let mut b = relay();
    let (left, right) = tokio::join!(
        Fixture.serve((a.stdout.take().unwrap(), a.stdin.take().unwrap())),
        Fixture.serve((b.stdout.take().unwrap(), b.stdin.take().unwrap()))
    );
    let left = left.unwrap();
    let right = right.unwrap();
    let file = home.join(format!(".crosstalk-mcp/{port}.json"));
    let record: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(record["database"], json!(db.canonicalize().unwrap()));
    // この試験専用の一時ホームで起動した常駐プロセスを後始末する。
    struct Cleanup(rustix::process::Pid);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = rustix::process::kill_process(self.0, rustix::process::Signal::TERM);
        }
    }
    let pid = record["pid"].as_i64().unwrap();
    assert!(pid > 1);
    let cleanup = Cleanup(rustix::process::Pid::from_raw(pid.try_into().unwrap()).unwrap());
    assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        file.parent().unwrap().metadata().unwrap().mode() & 0o777,
        0o700
    );
    let registered = call(
        &left,
        "open_mailbox",
        json!({"mode":"register","name":"test@codex#1"}),
    )
    .await;
    assert!(registered["address"].is_string());
    assert_eq!(
        call(
            &right,
            "open_mailbox",
            json!({"mode":"resume","name":"test@codex#1"})
        )
        .await,
        registered
    );
    let mut c = relay();
    let stale = Fixture
        .serve((c.stdout.take().unwrap(), c.stdin.take().unwrap()))
        .await
        .unwrap();
    let old = call(
        &stale,
        "open_mailbox",
        json!({"mode":"register","name":"old@claude#1"}),
    )
    .await;
    assert!(old["address"].is_string());
    // 旧登録を参照している中継を残し、同じ名前を別の登録で再利用する。
    let revision: String = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT revision FROM mailbox_state WHERE address=?",
            [old["address"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        Command::new(BIN)
            .args(["mailbox", "delete"])
            .arg(&db)
            .args(["--confirm", &revision])
            .output()
            .await
            .unwrap()
            .status
            .success()
    );
    let mut d = relay();
    let replacement = Fixture
        .serve((d.stdout.take().unwrap(), d.stdin.take().unwrap()))
        .await
        .unwrap();
    let new = call(
        &replacement,
        "open_mailbox",
        json!({"mode":"register","name":"old@claude#1"}),
    )
    .await;
    assert!(new["address"].is_string() && new["address"] != old["address"]);
    replacement.cancel().await.unwrap();
    d.wait().await.unwrap();
    // 中継を生かしたまま常駐プロセスだけを停止する。
    drop(cleanup);
    let lease = std::fs::File::open(&file).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while lease.try_lock_shared().is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("常駐サーバーの停止待ち");
    drop(lease);
    let (first, second) = tokio::join!(
        call(&left, "whoami", json!({})),
        call(&right, "whoami", json!({}))
    );
    let restarted: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let new_pid = restarted["pid"].as_i64().unwrap();
    assert!(new_pid > 1 && new_pid != pid);
    let cleanup = Cleanup(rustix::process::Pid::from_raw(new_pid.try_into().unwrap()).unwrap());
    for me in [first, second] {
        assert_eq!(me["address"], registered["address"], "{me}");
        assert_eq!(me["registered"], true);
    }
    assert_eq!(
        call(&left, "list_agents", json!({})).await["agents"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(
        call(&stale, "whoami", json!({})).await["error"]
            .as_str()
            .unwrap()
            .contains("復帰できません")
    );
    assert_eq!(
        call(&stale, "whoami", json!({})).await,
        json!({"registered":false})
    );
    stale.cancel().await.unwrap();
    c.wait().await.unwrap();
    let other = home.join("other.sqlite");
    std::fs::File::create(&other).unwrap();
    let conflict = Command::new(BIN)
        .env("HOME", &home)
        .args(["stdio", &port])
        .arg(&other)
        .output()
        .await
        .unwrap();
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("別のデータベース"));
    left.cancel().await.unwrap();
    right.cancel().await.unwrap();
    a.wait().await.unwrap();
    b.wait().await.unwrap();
    drop(cleanup);
    std::fs::remove_dir_all(home).unwrap();
}

fn scoped(id: Value, name: &'static str, args: Value) -> CallToolRequestParams {
    let mut req =
        CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    req.meta = Some(serde_json::from_value(json!({"threadId":id})).unwrap());
    req
}

#[tokio::test]
async fn shared_stdio_isolates_confirmations() {
    std::fs::create_dir_all(".temp").unwrap();
    let db = Path::new(".temp").join(format!("{}.sqlite", uuid::Uuid::new_v4()));
    let (mut hub, url) = server(&db).await;
    let observer = http(&url).await;
    let recipient = call(
        &observer,
        "open_mailbox",
        json!({"mode":"register","name":"Claude Code"}),
    )
    .await;
    let (mut child, shared) = stdio_client(&url).await;
    let register = |id: &str| {
        scoped(
            json!(id),
            "open_mailbox",
            json!({"mode":"register","name":id}),
        )
    };
    let (a, b) = tokio::join!(
        shared.call_tool(register("a")),
        shared.call_tool(register("b"))
    );
    let address = |r: rmcp::model::CallToolResult| {
        r.structured_content.unwrap()["address"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (a, b) = (address(a.unwrap()), address(b.unwrap()));
    assert_ne!(a, b);
    for id in [json!(""), json!(" "), json!(null), json!(5)] {
        assert_eq!(
            shared
                .call_tool(scoped(id, "whoami", json!({})))
                .await
                .unwrap()
                .is_error,
            Some(true)
        );
    }
    assert!(call(&shared, "whoami", json!({})).await["error"].is_string());
    let draft = |id: &str| {
        scoped(
            json!(id),
            "send_message",
            json!({"to":recipient["address"],"subject":"設計","body":"依頼\n補足"}),
        )
    };
    let first = preview_message(&shared, &draft("a")).await;
    let second = preview_message(&shared, &draft("b")).await;
    let wrong = answer(draft("b"), first.clone(), "送信");
    assert_eq!(shared.call_tool(wrong).await.unwrap().is_error, Some(true));
    assert_eq!(
        call(&observer, "list_threads", json!({})).await["threads"],
        json!([])
    );
    for (id, state) in [("a", first), ("b", second)] {
        let sent = shared
            .call_tool(answer(draft(id), state, "送信"))
            .await
            .unwrap();
        assert!(sent.structured_content.unwrap()["thread"].is_number());
    }
    let items = call(&observer, "check_inbox", json!({})).await;
    assert_eq!(items["items"][0]["sender"], a);
    assert_eq!(items["items"][1]["sender"], b);
    shared.cancel().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        assert!(child.wait().await.unwrap().success());
        loop {
            let offline = call(&observer, "list_agents", json!({"status":"offline"})).await;
            if offline["agents"].as_array().unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("中継終了時に各会話の接続が解放されていません");
    observer.cancel().await.unwrap();
    hub.kill().await.unwrap();
    std::fs::remove_file(db).unwrap();
}

#[tokio::test]
#[ignore = "実時間で旧制限の5分を超えてから回答する"]
async fn delayed_confirmation() {
    std::fs::create_dir_all(".temp").unwrap();
    let db = Path::new(".temp").join(format!("{}.sqlite", uuid::Uuid::new_v4()));
    let (mut hub, url) = server(&db).await;
    let (mut child, sender) = stdio_client(&url).await;
    let receiver = http(&url).await;
    let to = call(
        &receiver,
        "open_mailbox",
        json!({"mode":"register","name":"Claude Code"}),
    )
    .await;
    call(
        &sender,
        "open_mailbox",
        json!({"mode":"register","name":"Codex"}),
    )
    .await;
    let req = CallToolRequestParams::new("send_message").with_arguments(
        json!({"to":to["address"],"subject":"設計","body":"依頼\n補足"})
            .as_object()
            .unwrap()
            .clone(),
    );
    let token = preview_message(&sender, &req).await;
    tokio::time::sleep(Duration::from_secs(305)).await;
    assert_eq!(
        call(&receiver, "check_inbox", json!({})).await["items"],
        json!([])
    );
    assert_eq!(
        call(&receiver, "list_agents", json!({"approved_only":true})).await["agents"],
        json!([])
    );
    let sent = sender.call_tool(answer(req, token, "送信")).await.unwrap();
    assert!(sent.structured_content.unwrap()["seq"].is_number());
    assert_eq!(
        call(&receiver, "check_inbox", json!({})).await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    sender.cancel().await.unwrap();
    receiver.cancel().await.unwrap();
    child.kill().await.unwrap();
    hub.kill().await.unwrap();
    std::fs::remove_file(db).unwrap();
}

#[tokio::test]
async fn address_approval_lifecycle() {
    std::fs::create_dir_all(".temp").unwrap();
    let db = Path::new(".temp").join(format!("{}.sqlite", uuid::Uuid::new_v4()));
    let (mut hub, url) = server(&db).await;
    let (mut child, a) = stdio_client(&url).await;
    let b = http(&url).await;
    let sender = call(&a, "open_mailbox", json!({"mode":"register","name":"A"})).await;
    let recipient = call(
        &b,
        "open_mailbox",
        json!({"mode":"register","name":"Claude Code"}),
    )
    .await;
    let to = &recipient["address"];
    let new_thread = json!({"to":to,"subject":"設計","body":"依頼\n補足"});
    let created = call(&a, "send_message", new_thread.clone()).await;
    let first = created["thread"].as_i64().unwrap();
    let admin = rusqlite::Connection::open(&db).unwrap();
    let expire = |seconds: i64| {
        admin
            .execute("UPDATE approvals SET expires=unixepoch()+?", [seconds])
            .unwrap();
    };
    expire(60);
    let listed = call(&a, "list_agents", json!({"approved_only":true})).await;
    assert_eq!(listed["agents"][0]["address"], *to);
    let reverse = call(&b, "list_agents", json!({"approved_only":true})).await;
    assert_eq!(reverse["agents"][0]["address"], sender["address"]);
    assert_eq!(
        reverse["agents"][0]["expires_at"],
        listed["agents"][0]["expires_at"]
    );
    for (tool, args, field) in [
        ("send_message", json!({"thread":first,"body":"回答"}), "seq"),
        (
            "send_message",
            json!({"to":sender["address"],"subject":"別件","body":"質問"}),
            "thread",
        ),
    ] {
        expire(60);
        let request =
            CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone());
        let CallToolResponse::Complete(sent) = b.call_tool_once(request).await.unwrap() else {
            panic!("逆方向の送信で再確認された");
        };
        assert!(sent.structured_content.unwrap()[field].is_number());
        let left = call(&a, "list_agents", json!({"approved_only":true})).await;
        let right = call(&b, "list_agents", json!({"approved_only":true})).await;
        assert_eq!(
            left["agents"][0]["expires_at"],
            right["agents"][0]["expires_at"]
        );
        assert!(
            left["agents"][0]["expires_at"].as_i64().unwrap()
                >= listed["agents"][0]["expires_at"].as_i64().unwrap() + 86340
        );
    }
    expire(60);
    let req = CallToolRequestParams::new("send_message")
        .with_arguments(new_thread.as_object().unwrap().clone());
    let CallToolResponse::Complete(sent) = a.call_tool_once(req.clone()).await.unwrap() else {
        panic!("別スレッドで再確認された")
    };
    let second = sent.structured_content.unwrap()["thread"].as_i64().unwrap();
    assert_ne!(first, second);
    let renewed = call(&a, "list_agents", json!({"approved_only":true})).await;
    assert!(
        renewed["agents"][0]["expires_at"].as_i64().unwrap()
            >= listed["agents"][0]["expires_at"].as_i64().unwrap() + 86340
    );
    expire(0);
    assert_eq!(
        call(&a, "list_agents", json!({"approved_only":true})).await["agents"],
        json!([])
    );
    let reply = CallToolRequestParams::new("send_message").with_arguments(
        json!({"thread":first,"body":"依頼\n補足"})
            .as_object()
            .unwrap()
            .clone(),
    );
    let state = preview_for(&a, &reply, to).await;
    let cancelled = a
        .call_tool(answer(reply.clone(), state, "キャンセル"))
        .await
        .unwrap();
    assert_eq!(cancelled.structured_content.unwrap()["sent"], false);
    assert_eq!(
        call(&a, "list_agents", json!({"approved_only":true})).await["agents"],
        json!([])
    );
    let pending = preview_for(&a, &reply, to).await;
    let other = http(&url).await;
    assert_eq!(
        call(
            &other,
            "open_mailbox",
            json!({"mode":"resume","name":"A","address":sender["address"]})
        )
        .await["address"],
        sender["address"]
    );
    call(&other, "send_message", new_thread).await;
    assert_eq!(
        call(&b, "revoke_approval", json!({"address":sender["address"]})).await["revoked"],
        true
    );
    for client in [&a, &b] {
        assert_eq!(
            call(client, "list_agents", json!({"approved_only":true})).await["agents"],
            json!([])
        );
    }
    assert_eq!(
        a.call_tool(answer(reply.clone(), pending, "送信"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );
    let history = call(&a, "read_thread", json!({"thread":first})).await;
    assert_eq!(history["messages"].as_array().unwrap().len(), 2);
    assert_eq!(history["messages"][1]["body"], "回答");
    let state = preview_for(&a, &reply, to).await;
    assert!(
        a.call_tool(answer(reply, state, "送信"))
            .await
            .unwrap()
            .structured_content
            .unwrap()["seq"]
            .is_number()
    );
    assert_eq!(
        call(&a, "revoke_approval", json!({"address":to})).await["revoked"],
        true
    );
    let token = preview_message(&a, &req).await;
    admin
        .execute_batch(
            "CREATE TRIGGER fail_message BEFORE INSERT ON messages
                         BEGIN SELECT RAISE(ABORT,'test failure'); END;",
        )
        .unwrap();
    assert_eq!(
        a.call_tool(answer(req.clone(), token, "送信"))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );
    assert_eq!(
        call(&a, "list_agents", json!({"approved_only":true})).await["agents"],
        json!([])
    );
    admin.execute_batch("DROP TRIGGER fail_message").unwrap();
    let token = preview_message(&a, &req).await;
    assert!(
        a.call_tool(answer(req, token, "送信"))
            .await
            .unwrap()
            .structured_content
            .unwrap()["thread"]
            .is_number()
    );
    let revision: String = admin
        .query_row(
            "SELECT revision FROM mailbox_state WHERE address=?",
            [to.as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        Command::new(BIN)
            .args(["mailbox", "delete"])
            .arg(&db)
            .args(["--confirm", &revision])
            .output()
            .await
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        admin
            .query_row("SELECT count(*) FROM approvals", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    let replacement = http(&url).await;
    let new_recipient = call(
        &replacement,
        "open_mailbox",
        json!({"mode":"register","name":"Claude Code"}),
    )
    .await;
    assert!(new_recipient["address"].is_string());
    assert_ne!(new_recipient["address"], *to);
    let retry = CallToolRequestParams::new("send_message").with_arguments(
        json!({"to":new_recipient["address"],"subject":"設計","body":"依頼\n補足"})
            .as_object()
            .unwrap()
            .clone(),
    );
    preview_message(&a, &retry).await;
    replacement.cancel().await.unwrap();
    other.cancel().await.unwrap();
    a.cancel().await.unwrap();
    b.cancel().await.unwrap();
    child.kill().await.unwrap();
    hub.kill().await.unwrap();
    std::fs::remove_file(db).unwrap();
}
