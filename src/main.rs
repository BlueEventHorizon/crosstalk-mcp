mod approval;
mod confirm;
mod local;
mod mailbox;
mod relay;
mod skill;
mod store;

use anyhow::{Result, bail, ensure};
use axum::Router;
use rmcp::{
    RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ErrorData, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
    transport::{
        stdio,
        streamable_http_server::{
            StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
        },
    },
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, sync::watch, time::Instant};

struct Hub {
    db: Mutex<Connection>,
    presence: store::Presence,
    changes: watch::Sender<()>,
}

enum Server {
    Local(Arc<Hub>, Arc<Mutex<store::Session>>),
    Relay(Arc<relay::Relay>),
}

struct Spec {
    tool: Tool,
    fields: &'static str,
}
fn spec(name: &'static str, description: &'static str, fields: &'static str) -> Spec {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for field in fields.split_whitespace() {
        let key = field.trim_end_matches('?');
        if field == key {
            required.push(key)
        }
        let schema = match key {
            "thread" | "seq" => json!({"type":"integer","minimum":1}),
            "before" => json!({"type":"integer","minimum":1}),
            "approved_only" => json!({"type":"boolean"}),
            "mode" => json!({"type":"string","enum":["register","resume"]}),
            "status" => json!({"type":"string","enum":["online","offline"]}),
            "after" => json!({"type":"integer","minimum":0}),
            "wait_seconds" => json!({"type":"integer","minimum":1,"maximum":MAX_WAIT_SECONDS}),
            _ => json!({"type":"string","minLength":1}),
        };
        properties.insert(key.to_string(), schema);
    }
    let schema = json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
    Spec {
        tool: Tool::new(name, description, schema.as_object().unwrap().clone()),
        fields,
    }
}
const MAX_WAIT_SECONDS: u64 = 86_400;
static TOOLS: LazyLock<Vec<Spec>> = LazyLock::new(|| {
    vec![
        spec("whoami", "現在の接続の登録状態と自分の宛名を確認する。", ""),
        spec(
            "open_mailbox",
            "mode=register はユーザー承認済みの宛名を新規予約。resume は既存の宛名に復帰。以前の address が分かれば復帰時に併記する。",
            "mode name address?",
        ),
        spec(
            "list_agents",
            "宛名を検索する。query は部分一致、project・agent・role は構成要素、name は完全一致で空き状況 available も返す。approved_only=true で通信許可のある相手だけを表示。",
            "query? project? agent? role? status? name? approved_only?",
        ),
        spec(
            "list_threads",
            "既読・終了済みを含む参加履歴を新しい順に50件取得する。続きは next_before を before に渡す。",
            "before?",
        ),
        spec(
            "send_message",
            "宛先・件名・本文の全文を事前表示する。新規は to と subject、返信は thread のみで宛先を指定。どちらも body が必須。通信許可がなければ確認する。",
            "to? subject? thread? body",
        ),
        spec(
            "check_inbox",
            "未読を最大100件取得する。通常は即時、wait_seconds 指定時だけ新着を待つ。",
            "after? wait_seconds?",
        ),
        spec(
            "read_thread",
            "通常は after より後の履歴を発言番号順に最大50件取得する。wait_seconds 指定時は after 必須で、相手の返信または終了を待つ。",
            "thread after? wait_seconds?",
        ),
        spec(
            "mark_as_read",
            "指定したスレッドの seq までを既読にする。",
            "thread seq",
        ),
        spec("close_thread", "参加中のスレッドを終了する。", "thread"),
        spec(
            "revoke_approval",
            "ユーザーの指示で指定した相手との通信許可を取り消す。address は相手の UUID。",
            "address",
        ),
    ]
});

fn validate(name: &str, args: &Value) -> Result<()> {
    let Some(spec) = TOOLS.iter().find(|s| s.tool.name == name) else {
        bail!("不明な操作です")
    };
    for key in args.as_object().unwrap().keys() {
        ensure!(
            spec.fields
                .split_whitespace()
                .any(|f| f.trim_end_matches('?') == key),
            "未定義の引数です"
        );
    }
    for field in spec.fields.split_whitespace() {
        let key = field.trim_end_matches('?');
        if key != field && args.get(key).is_none() {
            continue;
        }
        let v = &args[key];
        let ok = match key {
            "after" => v.as_i64().is_some_and(|n| n >= 0),
            "seq" | "thread" | "before" => v.as_i64().is_some_and(|n| n > 0),
            "approved_only" => v.is_boolean(),
            "mode" => matches!(v.as_str(), Some("register" | "resume")),
            "status" => matches!(v.as_str(), Some("online" | "offline")),
            "wait_seconds" => v
                .as_u64()
                .is_some_and(|n| (1..=MAX_WAIT_SECONDS).contains(&n)),
            _ => v
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 65536),
        };
        ensure!(ok, "引数が不正です: {key}");
    }
    match name {
        "open_mailbox" if args["mode"] == "register" => ensure!(
            args.get("address").is_none(),
            "新規登録に address は指定できません"
        ),
        "send_message" => ensure!(
            matches!(
                (args.get("to"), args.get("subject"), args.get("thread")),
                (Some(_), Some(_), None) | (None, None, Some(_))
            ),
            "新規は to と subject、返信は thread のみを指定してください"
        ),
        "read_thread" if args.get("wait_seconds").is_some() => {
            ensure!(args.get("after").is_some(), "返信待ちには after が必要です")
        }
        _ => {}
    }
    Ok(())
}

impl Server {
    async fn run(
        &self,
        req: CallToolRequestParams,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse> {
        let (hub, session) = match self {
            Self::Relay(relay) => return relay.call(req, ctx.meta.get("threadId")).await,
            Self::Local(h, s) => (h, s),
        };
        let args = Value::Object(req.arguments.unwrap_or_default());
        validate(&req.name, &args)?;
        let deadline =
            Instant::now() + Duration::from_secs(args["wait_seconds"].as_u64().unwrap_or(0));
        // 購読後に保存済みの発言を確認し、確認と待機の隙間での通知漏れを防ぐ。
        let mut changes = hub.changes.subscribe();
        loop {
            let (h, s, name, input) =
                (hub.clone(), session.clone(), req.name.clone(), args.clone());
            let state = req.request_state.clone();
            let responses = req.input_responses.clone();
            let result = tokio::task::spawn_blocking(move || -> Result<_> {
                let mut db =
                    h.db.lock()
                        .map_err(|_| anyhow::anyhow!("保存処理を利用できません"))?;
                let mut me = s
                    .lock()
                    .map_err(|_| anyhow::anyhow!("接続を利用できません"))?;
                // 確認の要否と発言保存の間に、別接続からの取り消しを割り込ませない。
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                if name == "send_message"
                    && let Some(response) = me.review(&tx, &input, state, responses)?
                {
                    return Ok(Some(response));
                }
                let out = store::execute_transaction(tx, &mut me, &name, &input)?;
                if matches!(out, store::Outcome::Changed(_)) {
                    h.changes.send_replace(());
                }
                Ok(match out {
                    store::Outcome::Changed(v) | store::Outcome::Ready(v) => {
                        Some(CallToolResult::structured(v).into())
                    }
                    store::Outcome::Pending => None,
                })
            })
            .await??;
            if let Some(response) = result {
                return Ok(response);
            }
            if Instant::now() >= deadline
                || tokio::time::timeout_at(deadline, changes.changed())
                    .await
                    .is_err()
            {
                return Ok(CallToolResult::structured(json!({"timeout":true})).into());
            }
        }
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder().enable_tools().build();
        capabilities.experimental = Some([(confirm::META.into(), Default::default())].into());
        ServerConfig::new(capabilities).with_server_info(Implementation::new(
            "crosstalk-mcp",
            env!("CARGO_PKG_VERSION"),
        ))
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            TOOLS.iter().map(|t| t.tool.clone()).collect(),
        ))
    }
    fn get_tool(&self, name: &str) -> Option<Tool> {
        TOOLS
            .iter()
            .find(|t| t.tool.name == name)
            .map(|t| t.tool.clone())
    }
    async fn call_tool(
        &self,
        req: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let result = tokio::select! {
            r=self.dispatch(req,&ctx)=>r,
            _=ctx.ct.cancelled()=>Err(anyhow::anyhow!("キャンセルされました")),
        };
        Ok(result.unwrap_or_else(|e| {
            CallToolResult::structured_error(json!({"error":e.to_string()})).into()
        }))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [mode, rest @ ..] if mode == "mailbox" => mailbox::run(rest)?,
        [mode, rest @ ..] if mode == "skill" => skill::run(rest)?,
        [mode, port, path] if mode == "http" => {
            let listener = TcpListener::bind(("127.0.0.1", port.parse::<u16>()?)).await?;
            let db = local::database(path.as_ref())?;
            store::init(&db)?;
            let hub = Arc::new(Hub {
                db: Mutex::new(db),
                presence: Default::default(),
                changes: watch::channel(()).0,
            });
            let config = StreamableHttpServerConfig::default()
                .enforce_origin_validation()
                .with_max_request_body_bytes(512 * 1024);
            let service: StreamableHttpService<Server, LocalSessionManager> =
                StreamableHttpService::new(
                    move || {
                        Ok(Server::Local(
                            hub.clone(),
                            Arc::new(Mutex::new(store::Session::new(hub.presence.clone()))),
                        ))
                    },
                    Default::default(),
                    config,
                );
            let (_lease, auth) = local::publish(listener.local_addr()?.port(), path.as_ref())?;
            let app = Router::new().route_service("/mcp", service).layer(
                axum::middleware::from_fn_with_state(auth, local::authenticate),
            );
            eprintln!("http://{}/mcp", listener.local_addr()?);
            axum::serve(listener, app).await?;
        }
        [mode, port, rest @ ..] if mode == "stdio" && rest.len() <= 1 => {
            let port = port.parse::<u16>()?;
            let relay = Arc::new(relay::Relay::start(port, rest.first().map(Into::into)).await?);
            Server::Relay(relay.clone())
                .serve(stdio())
                .await?
                .waiting()
                .await?;
            relay.close().await?;
        }
        _ => bail!(
            "usage: crosstalk-mcp http PORT DATABASE | stdio PORT [DATABASE] | skill --help | mailbox --help"
        ),
    }
    Ok(())
}
