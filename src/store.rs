use anyhow::{Result, bail, ensure};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

pub fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS agents(
            address TEXT PRIMARY KEY, name TEXT NOT NULL, secret TEXT NOT NULL UNIQUE);
        CREATE TABLE IF NOT EXISTS reserved_names(
            name TEXT PRIMARY KEY, address TEXT NOT NULL UNIQUE REFERENCES agents);
        CREATE TABLE IF NOT EXISTS threads(
            id INTEGER PRIMARY KEY, a TEXT NOT NULL REFERENCES agents,
            b TEXT NOT NULL REFERENCES agents, subject TEXT NOT NULL,
            closed INTEGER NOT NULL DEFAULT 0, CHECK(a<>b));
        CREATE TABLE IF NOT EXISTS messages(
            seq INTEGER PRIMARY KEY, thread INTEGER NOT NULL REFERENCES threads,
            sender TEXT NOT NULL REFERENCES agents, body TEXT NOT NULL,
            sent INTEGER NOT NULL DEFAULT (unixepoch()));
        CREATE INDEX IF NOT EXISTS history ON messages(thread,seq);
        CREATE TABLE IF NOT EXISTS receipts(
            agent TEXT NOT NULL REFERENCES agents, thread INTEGER NOT NULL REFERENCES threads,
            seen INTEGER NOT NULL, PRIMARY KEY(agent,thread));",
    )?;
    crate::mailbox::init(db)?;
    crate::approval::init(db)
}

pub type Presence = Arc<Mutex<HashMap<String, usize>>>;

#[derive(Default)]
pub struct Session {
    pub(crate) address: Option<String>,
    pub(crate) pending: Option<crate::confirm::Draft>,
    presence: Presence,
}

impl Session {
    pub fn new(presence: Presence) -> Self {
        Self {
            address: None,
            pending: None,
            presence,
        }
    }

    fn bind(&mut self, address: String) {
        let mut counts = self.presence.lock().unwrap_or_else(|e| e.into_inner());
        *counts.entry(address.clone()).or_default() += 1;
        self.address = Some(address);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // 同じメールボックスに複数接続がある場合は、最後の切断でのみオフラインになる。
        if let Some(address) = &self.address {
            let mut counts = self.presence.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(count) = counts.get_mut(address) {
                *count -= 1;
                if *count == 0 {
                    counts.remove(address);
                }
            }
        }
    }
}

fn matches_name(name: &str, args: &Value) -> bool {
    let (project, tail) = name.rsplit_once('@').unwrap_or(("", name));
    let (agent, role) = tail.split_once(':').unwrap_or((tail, ""));
    let agent = agent
        .rsplit_once('#')
        .filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .map_or(agent, |(a, _)| a);
    let exact = |key: &str, part: &str| {
        args[key]
            .as_str()
            .is_none_or(|s| part.to_lowercase() == s.trim().to_lowercase())
    };
    args["query"]
        .as_str()
        .is_none_or(|q| name.to_lowercase().contains(&q.trim().to_lowercase()))
        && exact("project", project)
        && (exact("agent", agent)
            || (agent.eq_ignore_ascii_case("Claude Code") && exact("agent", "claude")))
        && exact("role", role)
}

fn directory(db: &Connection, session: &Session, args: &Value) -> Result<Value> {
    let online = session
        .presence
        .lock()
        .map_err(|_| anyhow::anyhow!("接続状態を取得できません"))?
        .keys()
        .cloned()
        .collect::<std::collections::HashSet<_>>();
    let approved = args["approved_only"] == true;
    ensure!(
        !approved || session.address.is_some(),
        "通信許可の一覧には登録または復帰が必要です"
    );
    let mut q = db.prepare(
        "SELECT a.address,a.name,p.expires FROM active_agents a
         LEFT JOIN approvals p ON p.a=min(a.address,?1) AND p.b=max(a.address,?1)
             AND p.expires>unixepoch()
         WHERE (?2 IS NULL OR a.name=?2) AND (NOT ?3 OR p.expires IS NOT NULL)
         ORDER BY CASE WHEN ?3 THEN p.expires END,a.registration_order",
    )?;
    let mut rows = q.query(params![session.address, args["name"].as_str(), approved])?;
    let mut agents = Vec::new();
    while let Some(row) = rows.next()? {
        let address: &str = row.get_ref(0)?.as_str()?;
        let label: &str = row.get_ref(1)?.as_str()?;
        // 初期版の自由入力に含まれ得るパスを検索で公開しない。
        if label.contains(['/', '\\'])
            || label.chars().any(char::is_control)
            || !matches_name(label, args)
        {
            continue;
        }
        let status = if online.contains(address) {
            "online"
        } else {
            "offline"
        };
        if args["status"].as_str().is_some_and(|s| s != status) {
            continue;
        }
        let mut item = json!({"name":label,"status":status});
        if let Some(me) = session.address.as_deref() {
            item["address"] = json!(address);
            item["is_self"] = json!(address == me);
            if let Some(expires) = row.get::<_, Option<i64>>(2)? {
                item["expires_at"] = json!(expires);
            }
        }
        agents.push(item);
    }
    let mut result = json!({"agents":agents});
    if let Some(label) = args["name"].as_str() {
        result["available"] = json!(available(db, label)?);
    }
    Ok(result)
}

pub enum Outcome {
    Ready(Value),
    Changed(Value),
    Pending,
}

fn available(db: &Connection, label: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM active_agents WHERE name=?)",
        [label],
        |r| r.get(0),
    )?)
}

fn thread_list(db: &Connection, me: &str, before: Option<i64>) -> Result<Value> {
    // 更新される発言時刻でなく、作成後に変わらない番号でページを区切る。
    let mut query = db.prepare(
        "SELECT t.id,t.subject,t.closed,p.address,p.name,
            (SELECT max(seq) FROM messages WHERE thread=t.id),
            (SELECT count(*) FROM messages
             WHERE thread=t.id AND seq>coalesce(r.seen,0) AND sender<>?1)
         FROM threads t
         JOIN agents p ON p.address=CASE WHEN t.a=?1 THEN t.b ELSE t.a END
         LEFT JOIN receipts r ON r.agent=?1 AND r.thread=t.id
         WHERE ?1 IN (t.a,t.b) AND (?2 IS NULL OR t.id<?2)
         ORDER BY t.id DESC LIMIT 51",
    )?;
    let mut threads = query
        .query_map(params![me, before], |r| {
            Ok(json!({
                "thread":r.get::<_,i64>(0)?,"subject":r.get::<_,String>(1)?,
                "closed":r.get::<_,bool>(2)?,
                "peer":{"address":r.get::<_,String>(3)?,"name":r.get::<_,String>(4)?},
                "last_seq":r.get::<_,i64>(5)?,"unread":r.get::<_,i64>(6)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next = (threads.len() > 50).then(|| threads[49]["thread"].clone());
    threads.truncate(50);
    Ok(json!({"threads":threads,"next_before":next}))
}

#[cfg(test)]
pub fn execute(
    db: &mut Connection,
    session: &mut Session,
    name: &str,
    args: &Value,
) -> Result<Outcome> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    execute_transaction(tx, session, name, args)
}

pub fn execute_transaction(
    tx: rusqlite::Transaction<'_>,
    session: &mut Session,
    name: &str,
    args: &Value,
) -> Result<Outcome> {
    if let Some(me) = &session.address
        && !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM active_agents WHERE address=?)",
            [me],
            |r| r.get::<_, bool>(0),
        )?
    {
        *session = Session::new(session.presence.clone());
        ensure!(name == "whoami", "メールボックスは削除されました");
    }
    let result = execute_inner(&tx, session, name, args)?;
    let binding = match &result {
        Outcome::Ready(v) if name == "open_mailbox" => v["address"].as_str(),
        _ => None,
    };
    if let Some(address) = binding.or(session.address.as_deref())
        && !matches!(name, "whoami" | "list_agents")
        && !matches!(result, Outcome::Pending)
    {
        tx.execute("UPDATE mailbox_state SET last_used=unixepoch(),revision=lower(hex(randomblob(16))) WHERE address=?",[address])?;
    }
    tx.commit()?;
    if let Some(address) = binding {
        session.bind(address.to_owned());
    }
    Ok(result)
}

pub(crate) fn field<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    let Some(value) = args[key].as_str() else {
        bail!("文字列が必要です: {key}")
    };
    ensure!(
        !value.trim().is_empty() && value.len() <= 65536,
        "空文字または長すぎる入力です: {key}"
    );
    Ok(value)
}

fn execute_inner(db: &Connection, session: &Session, name: &str, args: &Value) -> Result<Outcome> {
    use Outcome::*;
    let text = |key: &str| field(args, key);
    if name == "whoami" {
        let Some(me) = &session.address else {
            return Ok(Ready(json!({"registered":false})));
        };
        let label: String = db.query_row("SELECT name FROM agents WHERE address=?", [me], |r| {
            r.get(0)
        })?;
        return Ok(Ready(json!({"registered":true,"address":me,"name":label})));
    }
    if (name == "list_agents" && args.get("name").is_some())
        || (name == "open_mailbox" && args["mode"] == "register")
    {
        let label = text("name")?;
        ensure!(
            label.len() <= 128
                && label == label.trim()
                && !label.contains(['/', '\\'])
                && !label.chars().any(char::is_control),
            "名前は前後の空白・パス区切り・制御文字を除く128バイト以内で指定してください"
        );
    }
    if name == "open_mailbox" {
        ensure!(session.address.is_none(), "この接続は登録済みです");
        let label = text("name")?;
        let address = if text("mode")? == "register" {
            let tx = db;
            ensure!(
                available(tx, label)?,
                "この名前は使用中です。別の候補を確認してください"
            );
            let address = Uuid::new_v4().to_string();
            // 旧スキーマの NOT NULL UNIQUE 列は互換用。認証には利用しない。
            let placeholder = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO agents VALUES(?,?,?)",
                params![address, label, placeholder],
            )?;
            tx.execute(
                "INSERT INTO reserved_names(name,address) VALUES(?,?)",
                params![label, address],
            )?;
            address
        } else {
            ensure!(
                text("mode")? == "resume",
                "登録または復帰を指定してください"
            );
            let mut stmt = db.prepare("SELECT address FROM active_agents WHERE name=? LIMIT 2")?;
            let mut rows = stmt.query([label])?;
            let address: String = rows
                .next()?
                .ok_or_else(|| anyhow::anyhow!("復帰先がありません"))?
                .get(0)?;
            ensure!(
                rows.next()?.is_none(),
                "同名の登録が複数あるため復帰できません"
            );
            if let Some(expected) = args.get("address") {
                ensure!(
                    expected.as_str() == Some(address.as_str()),
                    "復帰先が変更されています"
                );
            }
            address
        };
        return Ok(Ready(json!({"address":address})));
    }
    if name == "list_agents" {
        return Ok(Ready(directory(db, session, args)?));
    }
    let Some(me) = session.address.as_deref() else {
        bail!("先に open_mailbox で登録または復帰してください")
    };
    if name == "list_threads" {
        return Ok(Ready(thread_list(db, me, args["before"].as_i64())?));
    }
    if name == "revoke_approval" {
        return Ok(Ready(crate::approval::revoke(db, me, text("address")?)?));
    }
    if name == "send_message" && args.get("to").is_some() {
        let to = text("to")?;
        ensure!(to != me, "自分自身を宛先にできません");
        let tx = db;
        ensure!(
            tx.execute(
                "INSERT INTO threads(a,b,subject) SELECT ?,address,? FROM active_agents WHERE address=?",
                params![me, text("subject")?, to]
            )? == 1,
            "宛先がありません"
        );
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO messages(thread,sender,body) VALUES(?,?,?)",
            params![id, me, text("body")?],
        )?;
        let seq = tx.last_insert_rowid();
        return Ok(Changed(json!({"thread":id,"seq":seq})));
    }
    let after = args["after"].as_i64().unwrap_or(0);
    ensure!(after >= 0, "after は非負整数です");
    let waiting = args.get("wait_seconds").is_some();
    if name == "check_inbox" {
        let mut q = db.prepare(
            "SELECT m.seq,t.id,t.subject,m.sender,t.closed
            FROM messages m JOIN threads t ON t.id=m.thread
            LEFT JOIN receipts r ON r.agent=?1 AND r.thread=t.id
            WHERE ?1 IN (t.a,t.b) AND m.sender<>?1 AND m.seq>max(?2,coalesce(r.seen,0))
            ORDER BY m.seq LIMIT 100",
        )?;
        let items=q.query_map(params![me,after],|r|Ok(json!({"seq":r.get::<_,i64>(0)?,"thread":r.get::<_,i64>(1)?,"subject":r.get::<_,String>(2)?,"sender":r.get::<_,String>(3)?,"closed":r.get::<_,bool>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        if waiting && items.is_empty() {
            return Ok(Pending);
        }
        return Ok(Ready(json!({"items":items})));
    }
    let Some(id) = args["thread"].as_i64() else {
        bail!("thread が必要です")
    };
    let tx = db;
    let mut state = tx.prepare("SELECT closed,subject FROM threads WHERE id=? AND ? IN (a,b)")?;
    let (closed, subject) = {
        let mut rows = state.query(params![id, me])?;
        let Some(row) = rows.next()? else {
            bail!("参照可能なスレッドがありません")
        };
        (row.get::<_, bool>(0)?, row.get::<_, String>(1)?)
    };
    drop(state);
    let out = match name {
        "send_message" => {
            ensure!(!closed, "終了済みです");
            tx.execute(
                "INSERT INTO messages(thread,sender,body) VALUES(?,?,?)",
                params![id, me, text("body")?],
            )?;
            Changed(json!({"seq":tx.last_insert_rowid()}))
        }
        "close_thread" => {
            tx.execute("UPDATE threads SET closed=1 WHERE id=?", [id])?;
            Changed(json!({"closed":true}))
        }
        "mark_as_read" => {
            let Some(seq) = args["seq"].as_i64() else {
                bail!("seq が必要です")
            };
            ensure!(tx.execute("INSERT INTO receipts SELECT ?1,thread,seq FROM messages WHERE thread=?2 AND seq=?3
                ON CONFLICT(agent,thread) DO UPDATE SET seen=max(seen,excluded.seen)",params![me,id,seq])?==1,"発言番号が一致しません");
            Ready(json!({"ok":true}))
        }
        "read_thread" => {
            let mut q=tx.prepare("SELECT seq,sender,body,sent FROM messages WHERE thread=? AND seq>? AND (?=0 OR sender<>?) ORDER BY seq LIMIT 50")?;
            let messages=q.query_map(params![id,after,waiting,me],|r|Ok(json!({"seq":r.get::<_,i64>(0)?,"sender":r.get::<_,String>(1)?,"body":r.get::<_,String>(2)?,"sent":r.get::<_,i64>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            if waiting && !closed && messages.is_empty() {
                Pending
            } else {
                Ready(json!({"thread":id,"subject":subject,"closed":closed,"messages":messages}))
            }
        }
        _ => bail!("不明な操作です"),
    };
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Connection, Session, Session) {
        let db = Connection::open_in_memory().unwrap();
        init(&db).unwrap();
        db.execute_batch("INSERT INTO agents VALUES ('a','same','one'),('b','same','two');")
            .unwrap();
        let mut a = Session::default();
        let mut b = Session::new(a.presence.clone());
        a.bind("a".into());
        b.bind("b".into());
        (db, a, b)
    }

    #[test]
    fn existing_names_survive_upgrade() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE agents(address TEXT PRIMARY KEY,name TEXT NOT NULL,secret TEXT NOT NULL UNIQUE);
            INSERT INTO agents VALUES('a','same','one'),('b','same','two');").unwrap();
        init(&db).unwrap();
        init(&db).unwrap();
        let mut s = Session::default();
        assert!(!available(&db, "same").unwrap());
        assert!(
            execute(
                &mut db,
                &mut s,
                "open_mailbox",
                &json!({"mode":"register","name":"same"})
            )
            .is_err()
        );
        assert!(
            execute(
                &mut db,
                &mut s,
                "open_mailbox",
                &json!({"mode":"register","name":"/private/repo"})
            )
            .is_err()
        );
        assert!(s.address.is_none());
        assert!(
            execute(
                &mut db,
                &mut s,
                "open_mailbox",
                &json!({"mode":"resume","name":"same"})
            )
            .is_err()
        );
        assert!(s.address.is_none());
    }

    #[test]
    fn history_is_private_paginated_and_read_only() {
        let (mut db, mut a, mut b) = fixture();
        for i in 1..=51 {
            execute(
                &mut db,
                &mut a,
                "send_message",
                &json!({"subject":i.to_string(),"body":"test","to":"b"}),
            )
            .unwrap();
        }
        execute(
            &mut db,
            &mut b,
            "mark_as_read",
            &json!({"thread":50,"seq":50}),
        )
        .unwrap();
        let first = thread_list(&db, "b", None).unwrap();
        assert_eq!(first["threads"].as_array().unwrap().len(), 50);
        assert_eq!(first["threads"][0]["unread"], 1);
        assert_eq!(first["threads"][1]["unread"], 0);
        assert_eq!(first["next_before"], 2);
        let last = thread_list(&db, "b", Some(2)).unwrap();
        assert_eq!(last["threads"][0]["thread"], 1);
        assert!(last["next_before"].is_null());
        assert_eq!(thread_list(&db, "b", None).unwrap(), first);
        assert_eq!(thread_list(&db, "c", None).unwrap()["threads"], json!([]));
    }

    #[test]
    fn search_before_registration_does_not_grant_access() {
        let (mut db, a, b) = fixture();
        let mut observer = Session::new(a.presence.clone());
        let mut other = Session::new(a.presence.clone());
        other.bind("b".into());
        drop(b);
        let filter = json!({"status":"online"});
        assert_eq!(
            directory(&db, &observer, &filter).unwrap()["agents"],
            json!([
            {"name":"same","status":"online"},{"name":"same","status":"online"}])
        );
        drop(other);
        assert_eq!(
            directory(&db, &observer, &filter).unwrap()["agents"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(execute(&mut db, &mut observer, "check_inbox", &json!({})).is_err());
        assert!(
            execute(
                &mut db,
                &mut observer,
                "send_message",
                &json!({"to":"a","subject":"test","body":"test"})
            )
            .is_err()
        );
    }

    #[test]
    fn name_filters_are_literal_and_combined() {
        let filters =
            json!({"project":"My_Repo","agent":"claude","role":"reviewer","query":"_REPO@"});
        assert!(matches_name("my_repo@Claude:Reviewer", &filters));
        assert!(!matches_name("my_repo@claude#2", &filters));
        assert!(!matches_name("my_repo2@claude:reviewer", &filters));
        assert!(!matches_name("my_repo@codex:reviewer", &filters));
        assert!(!matches_name(
            "my_repo@claude:reviewer",
            &json!({"query":"%"})
        ));
        assert!(matches_name("Claude Code", &json!({"agent":"Claude"})));
        assert!(matches_name(
            "開発@codex#2",
            &json!({"project":"開発","agent":"codex"})
        ));
    }

    #[test]
    fn same_agent_notice_candidates() {
        let (mut db, current, _) = fixture();
        let mut newcomer = Session::new(current.presence.clone());
        let filter = json!({"project":"repo","agent":"claude"});
        db.execute_batch(
            "INSERT INTO agents VALUES
            ('c','repo@codex#1','three'),('d','other@claude#1','four');",
        )
        .unwrap();
        assert_eq!(
            directory(&db, &newcomer, &filter).unwrap()["agents"],
            json!([])
        );
        execute(
            &mut db,
            &mut newcomer,
            "open_mailbox",
            &json!({"mode":"register","name":"repo@claude#2"}),
        )
        .unwrap();
        let mut peer = Session::new(current.presence.clone());
        execute(
            &mut db,
            &mut peer,
            "open_mailbox",
            &json!({"mode":"register","name":"repo@claude:設計"}),
        )
        .unwrap();
        drop(peer);
        let agents = directory(&db, &newcomer, &filter).unwrap();
        let others: Vec<_> = agents["agents"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["is_self"] == false)
            .collect();
        assert_eq!(others.len(), 1);
        assert_eq!(others[0]["name"], "repo@claude:設計");
        let next = Session::new(current.presence.clone());
        assert_eq!(
            directory(&db, &next, &filter).unwrap()["agents"],
            json!([
                {"name":"repo@claude#2","status":"online"},
                {"name":"repo@claude:設計","status":"offline"}
            ])
        );
    }

    #[test]
    fn first_message_failure_rolls_back_thread() {
        let (mut db, mut a, _) = fixture();
        db.execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT,'failure'); END;").unwrap();
        assert!(
            execute(
                &mut db,
                &mut a,
                "send_message",
                &json!({"to":"b","subject":"test","body":"hello"})
            )
            .is_err()
        );
        let count: i64 = db
            .query_row("SELECT count(*) FROM threads", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn receipts_never_move_backwards() {
        let (mut db, mut a, mut b) = fixture();
        execute(
            &mut db,
            &mut a,
            "send_message",
            &json!({"to":"b","subject":"test","body":"one"}),
        )
        .unwrap();
        execute(
            &mut db,
            &mut a,
            "send_message",
            &json!({"thread":1,"body":"two"}),
        )
        .unwrap();
        for seq in [2, 1] {
            execute(
                &mut db,
                &mut b,
                "mark_as_read",
                &json!({"thread":1,"seq":seq}),
            )
            .unwrap();
        }
        assert!(matches!(
            execute(
                &mut db,
                &mut b,
                "check_inbox",
                &json!({"wait_seconds":3600})
            )
            .unwrap(),
            Outcome::Pending
        ));
    }
}
