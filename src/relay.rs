//! stdio 接続を維持したまま、停止した常駐サーバーとの接続を張り直す。
use crate::{confirm, local};
use anyhow::{Context, Result, bail};
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, CallToolResponse, ClientConfig, Implementation},
    service::{RunningService, ServiceError},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::json;
use std::{path::PathBuf, sync::Arc};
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

pub struct Relay {
    port: u16,
    db: Option<PathBuf>,
    state: Mutex<State>,
}

impl Relay {
    pub async fn start(port: u16, db: Option<PathBuf>) -> Result<Self> {
        let relay = Self {
            port,
            db,
            state: Mutex::default(),
        };
        relay.ensure_link(&mut *relay.state.lock().await).await?;
        Ok(relay)
    }

    async fn ensure_link(&self, state: &mut State) -> Result<Arc<Link>> {
        let (port, db) = (self.port, self.db.clone());
        // 起動ロックの待機やプロセス生成は Tokio のワーカー外で行う。
        let auth =
            tokio::task::spawn_blocking(move || local::connect(port, db.as_deref())).await??;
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

    pub async fn call(&self, req: CallToolRequestParams) -> Result<CallToolResponse> {
        let mut state = self.state.lock().await;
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
                    None => self.state.lock().await,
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
        if let Some(link) = self.state.lock().await.link.take()
            && let Ok(link) = Arc::try_unwrap(link)
        {
            link.service.cancel().await?;
        }
        Ok(())
    }
}
