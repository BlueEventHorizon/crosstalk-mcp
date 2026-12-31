use crate::Server;
use crate::approval;
use crate::store::{Session, field};
use anyhow::{Context, Result, ensure};
use rmcp::{
    RoleClient, RoleServer,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ElicitRequest,
        ElicitRequestParams, InputRequest, InputRequests, InputRequiredResult, InputResponses,
        MetaObject, ProtocolVersion,
    },
    service::{Peer, RequestContext},
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub struct Draft {
    token: String,
    args: Value,
    recipient: String,
    generation: i64,
    created: Instant,
}

// 返信の宛先・件名はクライアントの申告を使わず、参加中のスレッドから取得する。
fn destination(db: &Connection, me: &str, args: &Value) -> Result<(String, String)> {
    if let Some(thread) = args["thread"].as_i64() {
        let (to, subject, closed): (String, String, bool) = db
            .query_row(
                "SELECT CASE WHEN a=?1 THEN b ELSE a END,subject,closed
             FROM threads WHERE id=?2 AND ?1 IN (a,b)",
                (me, thread),
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .context("参照可能なスレッドがありません")?;
        ensure!(!closed, "終了済みです");
        Ok((to, subject))
    } else {
        Ok((field(args, "to")?.into(), field(args, "subject")?.into()))
    }
}

impl Session {
    // 送信元は接続に固定。確認待ちの間は DB をロックしない。
    pub fn review(
        &mut self,
        db: &Connection,
        args: &Value,
        state: Option<String>,
        answers: Option<InputResponses>,
    ) -> Result<Option<CallToolResponse>> {
        let me = self
            .address
            .as_deref()
            .context("先に登録または復帰してください")?;
        if state.is_some() || answers.is_some() {
            let pending = self
                .pending
                .as_ref()
                .context("確認待ちの送信内容がありません")?;
            ensure!(
                state.as_ref() == Some(&pending.token),
                "送信内容の確認が無効です"
            );
            let draft = self.pending.take().unwrap();
            ensure!(
                draft.created.elapsed() < TTL
                    && draft.args == *args
                    && draft.recipient == destination(db, me, args)?.0
                    && draft.generation == approval::state(db, me, &draft.recipient)?.1,
                "送信内容を再確認してください"
            );
            let answer = answers.as_ref().and_then(|a| a.get("review"));
            let decision = answer
                .filter(|a| a["action"] == "accept")
                .and_then(|a| a["content"]["decision"].as_str());
            let status = match decision {
                Some("送信") => {
                    approval::renew(db, me, &draft.recipient)?;
                    return Ok(None);
                }
                Some("修正") => "revise",
                _ => "cancelled",
            };
            return Ok(Some(
                CallToolResult::structured(json!({"sent":false,"status":status})).into(),
            ));
        }
        let (to, subject) = destination(db, me, args)?;
        ensure!(to != me, "自分自身を宛先にできません");
        let name: String = db
            .query_row(
                "SELECT name FROM active_agents WHERE address=?",
                [&to],
                |row| row.get(0),
            )
            .optional()?
            .context("宛先がありません")?;
        let body = field(args, "body")?;
        let (active, generation) = approval::state(db, me, &to)?;
        self.pending = None;
        if active {
            approval::renew(db, me, &to)?;
            return Ok(None);
        }
        let mut requests = InputRequests::new();
        let params = ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: format!(
                "送信すると双方が新規スレッドの作成・返信を再確認なしで行えます。どちらが送信しても、その時点から24時間有効です。双方から取り消せます。\n宛先：{name}（{to}）\n件名：{subject}\n本文：\n{body}"
            ),
            requested_schema: serde_json::from_value(json!({
                "type":"object",
                "properties":{"decision":{
                    "type":"string","title":"送信内容の確認",
                    "enum":["キャンセル","修正","送信"]
                }},
                "required":["decision"]
            }))?,
        };
        requests.insert(
            "review".into(),
            InputRequest::Elicitation(ElicitRequest::new(params)),
        );
        let token = Uuid::new_v4().to_string();
        self.pending = Some(Draft {
            token: token.clone(),
            args: args.clone(),
            recipient: to,
            generation,
            created: Instant::now(),
        });
        Ok(Some(
            InputRequiredResult::new(Some(requests), Some(token)).into(),
        ))
    }
}

const TTL: Duration = Duration::from_secs(300);
pub const META: &str = "crosstalk/address-review-v1";

// 常駐サーバーとの HTTP 接続は登録状態を保つため initialize を使う。
// この区間だけ確認要求を結果のメタデータで運ぶ。
pub async fn relay(
    peer: &Peer<RoleClient>,
    req: CallToolRequestParams,
) -> Result<CallToolResponse> {
    if matches!(req.name.as_ref(), "create_thread" | "send_message") {
        ensure!(
            peer.peer_info()
                .as_ref()
                .and_then(|i| i.capabilities.experimental.as_ref())
                .is_some_and(|caps| caps.contains_key(META)),
            "送信内容を確認できません。常駐サーバーを更新して再起動してください"
        );
    }
    let result = peer.call_tool(req).await?;
    if let Some(value) = result.meta.as_ref().and_then(|m| m.get(META)) {
        return Ok(serde_json::from_value::<InputRequiredResult>(value.clone())?.into());
    }
    Ok(result.into())
}

impl Server {
    pub async fn dispatch(
        &self,
        mut req: CallToolRequestParams,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse> {
        if !matches!(req.name.as_ref(), "create_thread" | "send_message") {
            return self.run(req, ctx).await;
        }
        let response = self.run(req.clone(), ctx).await?;
        let CallToolResponse::InputRequired(form) = response else {
            return Ok(response);
        };
        if ctx
            .protocol_version()
            .is_some_and(|v| v >= ProtocolVersion::V_2026_07_28)
        {
            return Ok(form.into());
        }
        let info = ctx.peer.peer_info().context("接続情報がありません")?;
        if matches!(self, Self::Local(..)) && info.client_info.name == "crosstalk-stdio" {
            let mut meta = MetaObject::new();
            meta.insert(META.into(), serde_json::to_value(form)?);
            let mut result = CallToolResult::structured(json!({"sent":false}));
            result.meta = Some(meta);
            return Ok(result.into());
        }
        ensure!(
            info.capabilities.elicitation.is_some(),
            "送信内容の確認フォームに対応したクライアントが必要です"
        );
        let Some(InputRequest::Elicitation(elicit)) =
            form.input_requests.and_then(|mut m| m.remove("review"))
        else {
            anyhow::bail!("確認フォームがありません")
        };
        let answer =
            tokio::time::timeout(TTL, ctx.peer.create_elicitation(elicit.params)).await??;
        req.request_state = form.request_state;
        req.input_responses = Some([("review".into(), serde_json::to_value(answer)?)].into());
        self.run(req, ctx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_expires_and_is_consumed_once() {
        let db = Connection::open_in_memory().unwrap();
        crate::store::init(&db).unwrap();
        db.execute(
            "INSERT INTO agents(address,name,secret) VALUES('a','A','sender')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO agents(address,name,secret) VALUES('b','B','test')",
            [],
        )
        .unwrap();
        let mut sender = Session::default();
        sender.address = Some("a".into());
        let args = json!({"to":"b","subject":"設計","body":"確認依頼"});
        for expired in [true, false] {
            sender.review(&db, &args, None, None).unwrap();
            let pending = sender.pending.as_mut().unwrap();
            if expired {
                pending.created -= TTL;
            }
            let state = Some(pending.token.clone());
            let answers: Option<InputResponses> = Some(
                [(
                    "review".into(),
                    json!({"action":"accept","content":{"decision":"送信"}}),
                )]
                .into(),
            );
            let result = sender.review(&db, &args, state.clone(), answers.clone());
            if expired {
                assert!(result.is_err());
            } else {
                assert!(result.unwrap().is_none());
            }
            assert!(sender.review(&db, &args, state, answers).is_err());
        }
    }
}
