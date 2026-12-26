use anyhow::{Result, bail, ensure};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS agents(
            address TEXT PRIMARY KEY, name TEXT NOT NULL, secret TEXT NOT NULL UNIQUE);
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
    Ok(())
}

#[derive(Default)]
pub struct Session {
    pub address: Option<String>,
}

pub enum Outcome {
    Ready(Value),
    Changed(Value),
    Pending,
}

pub fn execute(
    db: &mut Connection,
    session: &mut Session,
    name: &str,
    args: &Value,
) -> Result<Outcome> {
    use Outcome::*;
    let text = |key: &str| -> Result<&str> {
        let Some(value) = args[key].as_str() else {
            bail!("文字列が必要です: {key}")
        };
        ensure!(
            !value.trim().is_empty() && value.len() <= 65536,
            "空文字または長すぎる入力です: {key}"
        );
        Ok(value)
    };
    if name == "register_agent" || name == "resume_agent" {
        ensure!(session.address.is_none(), "この接続は登録済みです");
        let (address, secret) = if name == "register_agent" {
            let label = text("name")?;
            ensure!(label.len() <= 128, "表示名が長すぎます");
            let address = Uuid::new_v4().to_string();
            let secret = Uuid::new_v4().to_string();
            db.execute(
                "INSERT INTO agents VALUES(?,?,?)",
                params![address, label, secret],
            )?;
            (address, secret)
        } else {
            let secret = text("token")?;
            let address: String = db
                .query_row("SELECT address FROM agents WHERE secret=?", [secret], |r| {
                    r.get(0)
                })
                .map_err(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => anyhow::anyhow!("復帰できません"),
                    _ => e.into(),
                })?;
            (address, secret.to_owned())
        };
        session.address = Some(address.clone());
        return Ok(Ready(json!({"address":address,"token":secret})));
    }
    let Some(me) = session.address.as_deref() else {
        bail!("先に register_agent または resume_agent を実行してください")
    };
    if name == "list_agents" {
        let mut q = db.prepare("SELECT address,name FROM agents ORDER BY rowid")?;
        let agents = q
            .query_map([], |r| {
                Ok(json!({"address":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        return Ok(Ready(json!({"agents":agents})));
    }
    if name == "create_thread" {
        let to = text("to")?;
        ensure!(to != me, "自分自身を宛先にできません");
        let tx = db.transaction()?;
        ensure!(
            tx.execute(
                "INSERT INTO threads(a,b,subject) SELECT ?,address,? FROM agents WHERE address=?",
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
        tx.commit()?;
        return Ok(Changed(json!({"thread":id,"seq":seq})));
    }
    let after = args["after"].as_i64().unwrap_or(0);
    ensure!(after >= 0, "after は非負整数です");
    if matches!(name, "check_inbox" | "wait_for_inbox") {
        let mut q = db.prepare(
            "SELECT m.seq,t.id,t.subject,m.sender,t.closed
            FROM messages m JOIN threads t ON t.id=m.thread
            LEFT JOIN receipts r ON r.agent=?1 AND r.thread=t.id
            WHERE ?1 IN (t.a,t.b) AND m.sender<>?1 AND m.seq>max(?2,coalesce(r.seen,0))
            ORDER BY m.seq LIMIT 100",
        )?;
        let items=q.query_map(params![me,after],|r|Ok(json!({"seq":r.get::<_,i64>(0)?,"thread":r.get::<_,i64>(1)?,"subject":r.get::<_,String>(2)?,"sender":r.get::<_,String>(3)?,"closed":r.get::<_,bool>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        if name == "wait_for_inbox" && items.is_empty() {
            return Ok(Pending);
        }
        return Ok(Ready(json!({"items":items})));
    }
    let Some(id) = args["thread"].as_i64() else {
        bail!("thread が必要です")
    };
    let tx = db.transaction()?;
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
        "read_thread" | "wait_for_reply" => {
            let waiting = name == "wait_for_reply";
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
    tx.commit()?;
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
        (
            db,
            Session {
                address: Some("a".into()),
            },
            Session {
                address: Some("b".into()),
            },
        )
    }

    #[test]
    fn registration_required() {
        let (mut db, _, _) = fixture();
        assert!(execute(&mut db, &mut Session::default(), "list_agents", &json!({})).is_err());
    }

    #[test]
    fn first_message_failure_rolls_back_thread() {
        let (mut db, mut a, _) = fixture();
        db.execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT,'failure'); END;").unwrap();
        assert!(
            execute(
                &mut db,
                &mut a,
                "create_thread",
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
            "create_thread",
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
            execute(&mut db, &mut b, "wait_for_inbox", &json!({})).unwrap(),
            Outcome::Pending
        ));
    }
}
