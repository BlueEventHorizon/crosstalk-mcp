//! stdio 接続を維持したまま、停止した常駐サーバーとの接続を張り直す。
use crate::{confirm, local};
use anyhow::{Context, Result, bail, ensure};
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, CallToolResponse, ClientConfig, Implementation},
    service::{RunningService, ServiceError},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tokio::sync::Mutex;

type Upstream = RunningService<RoleClient, ClientConfig>;

struct Link {
    auth: String,
    service: Upstream,
}

#[derive(Default)]
struct State {
    link: Option<Arc<Link>>,
    // 正常な登録・復帰で確定した宛名と UUID だけを中継の生存中に保持する。
    mailbox: Option<(String, String)>,
}

// Codex は同じ stdio を複数の会話で共有する。threadId は会話の振り分けにのみ使う。
type Conversation = Arc<Mutex<State>>;

#[derive(Default)]
enum Sessions {
    #[default]
    Empty,
    Single(Conversation),
    Shared(HashMap<String, Conversation>),
}

impl Sessions {
    fn select(&mut self, id: Option<&Value>) -> Result<Conversation> {
        match id {
            Some(value) => {
                let id = value
                    .as_str()
                    .context("threadId は文字列で指定してください")?;
                ensure!(
                    !id.is_empty() && id.trim() == id && !id.chars().any(char::is_control),
                    "threadId が不正です"
                );
                if matches!(self, Self::Empty) {
                    *self = Self::Shared(HashMap::new());
                }
                let Self::Shared(sessions) = self else {
                    bail!("threadId のない接続と混在できません。MCP を再接続してください");
                };
                Ok(sessions.entry(id.to_owned()).or_default().clone())
            }
            None => {
                if matches!(self, Self::Empty) {
                    *self = Self::Single(Conversation::default());
                }
                let Self::Single(session) = self else {
                    bail!("共有接続で threadId が欠落しています");
                };
                Ok(session.clone())
            }
        }
    }
}

pub struct Relay {
    port: u16,
    db: Option<PathBuf>,
    sessions: Mutex<Sessions>,
}

impl Relay {
    pub async fn start(port: u16, db: Option<PathBuf>) -> Result<Self> {
        let relay = Self {
            port,
            db,
            sessions: Mutex::default(),
        };
        // 起動時に保存先と稼働状態を確認し、上流の MCP セッションは会話の初回操作で作る。
        relay.auth().await?;
        Ok(relay)
    }

    async fn auth(&self) -> Result<String> {
        let (port, db) = (self.port, self.db.clone());
        tokio::task::spawn_blocking(move || local::connect(port, db.as_deref())).await?
    }

    async fn ensure_link(&self, state: &mut State) -> Result<Arc<Link>> {
        let port = self.port;
        let auth = self.auth().await?;
        if state
            .link
            .as_ref()
            .is_none_or(|link| link.auth != auth || link.service.is_closed())
        {
            let client = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            let config = StreamableHttpClientTransportConfig::with_uri(format!(
                "http://127.0.0.1:{port}/mcp"
            ))
            // SDK による未確認の再送を避け、復帰は中継側で制御する。
            .reinit_on_expired_session(false)
            .auth_header(&auth);
            let service = ClientConfig::new(
                Default::default(),
                Implementation::new("crosstalk-stdio", env!("CARGO_PKG_VERSION")),
            )
            .serve(StreamableHttpClientTransport::with_client(client, config))
            .await?;
            if let Some((name, address)) = &state.mailbox {
                let req = CallToolRequestParams::new("resume_agent").with_arguments(
                    json!({"name":name,"address":address})
                        .as_object()
                        .unwrap()
                        .clone(),
                );
                let result = service.peer().call_tool(req).await?;
                if result.is_error == Some(true)
                    || result
                        .structured_content
                        .as_ref()
                        .and_then(|v| v["address"].as_str())
                        != Some(address.as_str())
                {
                    state.mailbox = None;
                    state.link = None;
                    bail!("元のメールボックスに復帰できません。登録状況を確認してください");
                }
            }
            state.link = Some(Arc::new(Link { auth, service }));
        }
        Ok(state.link.as_ref().unwrap().clone())
    }

    pub async fn call(
        &self,
        req: CallToolRequestParams,
        thread_id: Option<&Value>,
    ) -> Result<CallToolResponse> {
        let session = self.sessions.lock().await.select(thread_id)?;
        let mut state = session.lock().await;
        let name = req.name.as_ref();
        let binding = matches!(name, "register_agent" | "resume_agent");
        let link = self.ensure_link(&mut state).await?;
        let peer = link.service.peer().clone();
        // 返信待ちの間も別の呼び出しが再接続できるようにする。
        let mut guard = if binding || name == "whoami" {
            Some(state)
        } else {
            drop(state);
            None
        };
        match confirm::relay(&peer, req.clone()).await {
            Ok(response) => {
                if let Some(state) = guard.as_mut()
                    && let CallToolResponse::Complete(result) = &response
                    && result.is_error != Some(true)
                    && let Some(value) = &result.structured_content
                {
                    if value["registered"] == false {
                        state.mailbox = None;
                    } else if let Some(address) = value["address"].as_str() {
                        let label = value["name"]
                            .as_str()
                            .or_else(|| req.arguments.as_ref()?.get("name")?.as_str())
                            .context("宛名がありません")?;
                        state.mailbox = Some((label.to_owned(), address.to_owned()));
                    }
                }
                Ok(response)
            }
            Err(e)
                if matches!(
                    e.downcast_ref::<ServiceError>(),
                    Some(ServiceError::TransportSend(_) | ServiceError::TransportClosed)
                ) =>
            {
                let mut state = match guard {
                    Some(s) => s,
                    None => session.lock().await,
                };
                if state.link.as_ref().is_some_and(|l| Arc::ptr_eq(l, &link)) {
                    state.link = None;
                }
                let link = self.ensure_link(&mut state).await.context(
                    "再接続できません。直前の操作の結果は不明です。自動再送していません",
                )?;
                if matches!(
                    name,
                    "whoami"
                        | "list_agents"
                        | "list_approvals"
                        | "list_threads"
                        | "check_name"
                        | "read_thread"
                        | "check_inbox"
                ) {
                    return confirm::relay(link.service.peer(), req).await;
                }
                bail!(
                    "再接続しました。直前の操作の結果は不明です。自動再送していません。履歴または登録状況を確認してください"
                )
            }
            Err(e) => Err(e),
        }
    }

    pub async fn close(&self) -> Result<()> {
        let sessions = std::mem::take(&mut *self.sessions.lock().await);
        let mut tasks = tokio::task::JoinSet::new();
        let all: Vec<_> = match sessions {
            Sessions::Empty => return Ok(()),
            Sessions::Single(session) => vec![session],
            Sessions::Shared(map) => map.into_values().collect(),
        };
        for session in all {
            tasks.spawn(async move {
                if let Some(link) = session.lock().await.link.take()
                    && let Ok(link) = Arc::try_unwrap(link)
                {
                    link.service.cancel().await?;
                }
                Ok::<_, anyhow::Error>(())
            });
        }
        let mut result = Ok(());
        while let Some(task) = tasks.join_next().await {
            result = result.and(task?);
        }
        result
    }
}
