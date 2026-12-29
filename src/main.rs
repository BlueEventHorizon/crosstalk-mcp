mod confirm;
mod local;
mod mailbox;
mod skill;
mod store;

use anyhow::{Result, bail, ensure};
use axum::Router;
use rmcp::{
    RoleClient, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ClientConfig, ErrorData,
        Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
        Tool,
    },
    service::{Peer, RequestContext},
    transport::{
        StreamableHttpClientTransport, stdio,
        streamable_http_client::StreamableHttpClientTransportConfig,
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
    Relay(Peer<RoleClient>),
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
            "unique" => json!({"type":"boolean"}),
            "status" => json!({"type":"string","enum":["online","offline"]}),
            "after" => json!({"type":"integer","minimum":0}),
            "timeout_ms" => json!({"type":"integer","minimum":1,"maximum":30000}),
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
static TOOLS: LazyLock<Vec<Spec>> = LazyLock::new(|| {
    vec![
        spec("whoami", "現在の接続の登録状態と自分の宛名を確認する。", ""),
        spec(
            "check_name",
            "候補名の空き状況を確認する。予約はしない。",
            "name",
        ),
        spec(
            "register_agent",
            "承認を得た名前を unique=true で予約して登録する。",
            "name unique?",
        ),
        spec(
            "resume_agent",
            "認証済みの接続で以前の宛名に完全一致で復帰する。同名が複数あれば保留する。",
            "name address?",
        ),
        spec(
            "list_agents",
            "登録名を検索する。query は部分一致、project・agent・role は構成要素の完全一致。status は MCP セッションの有無。複数条件はすべて満たすものを返す。",
            "query? project? agent? role? status?",
        ),
        spec(
            "list_threads",
            "既読・終了済みを含む参加履歴を作成順の新しい方から50件取得する。続きは next_before を before に渡す。",
            "before?",
        ),
        spec(
            "create_thread",
            "宛先・件名・本文をユーザーに提示し、「送信」の場合だけ新規スレッドを作る。修正時は変更案を再提示する。",
            "to subject body",
        ),
        spec(
            "send_message",
            "参加中のスレッドに返信する。",
            "thread body",
        ),
        spec(
            "read_thread",
            "after より後の履歴を発言番号順に最大50件読む。",
            "thread after?",
        ),
        spec(
            "check_inbox",
            "未読の受信一覧を最大100件取得する。",
            "after?",
        ),
        spec(
            "mark_as_read",
            "指定したスレッドの seq までを既読にする。",
            "thread seq",
        ),
        spec(
            "wait_for_reply",
            "after より後の相手の返信または終了を待つ。既定は10秒。",
            "thread after timeout_ms?",
        ),
        spec(
            "wait_for_inbox",
            "未読の受信を待つ。既定は10秒。",
            "after? timeout_ms?",
        ),
        spec("close_thread", "参加中のスレッドを終了する。", "thread"),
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
            "unique" => v.is_boolean(),
            "status" => matches!(v.as_str(), Some("online" | "offline")),
            "timeout_ms" => v.as_i64().is_some_and(|n| (1..=30000).contains(&n)),
            _ => v
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 65536),
        };
        ensure!(ok, "引数が不正です: {key}");
    }
    Ok(())
}

impl Server {
    async fn run(&self, req: CallToolRequestParams) -> Result<CallToolResponse> {
        let (hub, session) = match self {
            Self::Relay(peer) => return confirm::relay(peer, req).await,
            Self::Local(h, s) => (h, s),
        };
        let args = Value::Object(req.arguments.unwrap_or_default());
        validate(&req.name, &args)?;
        let deadline =
            Instant::now() + Duration::from_millis(args["timeout_ms"].as_u64().unwrap_or(10000));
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
                if name == "create_thread"
                    && let Some(response) = me.review(&db, &input, state, responses)?
                {
                    return Ok(Some(response));
                }
                let out = store::execute(&mut db, &mut me, &name, &input)?;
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
            let auth = local::connect(port, rest.first().map(std::path::Path::new))?;
            let url = format!("http://127.0.0.1:{port}/mcp");
            let client = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            let config = StreamableHttpClientTransportConfig::with_uri(url).auth_header(auth);
            let upstream = ClientConfig::new(
                Default::default(),
                Implementation::new("crosstalk-stdio", env!("CARGO_PKG_VERSION")),
            )
            .serve(StreamableHttpClientTransport::with_client(client, config))
            .await?;
            Server::Relay(upstream.peer().clone())
                .serve(stdio())
                .await?
                .waiting()
                .await?;
            upstream.cancel().await?;
        }
        _ => bail!(
            "usage: crosstalk-mcp http PORT DATABASE | stdio PORT [DATABASE] | skill --help | mailbox --help"
        ),
    }
    Ok(())
}
