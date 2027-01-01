use anyhow::{Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde_json::{Value, json};

// 過去の履歴から参照される agents は残し、利用可能な登録だけを別に管理する。
pub fn init(db: &Connection) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    tx.execute_batch("
        CREATE TABLE IF NOT EXISTS mailbox_state(
            address TEXT PRIMARY KEY REFERENCES agents,
            last_used INTEGER, deleted INTEGER NOT NULL DEFAULT 0,
            revision TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))));
        INSERT OR IGNORE INTO mailbox_state(address) SELECT address FROM agents;
        CREATE TRIGGER IF NOT EXISTS new_mailbox AFTER INSERT ON agents BEGIN
            INSERT INTO mailbox_state(address,last_used) VALUES(NEW.address,unixepoch());
        END;
        CREATE TRIGGER IF NOT EXISTS incoming_mail AFTER INSERT ON messages BEGIN
            UPDATE mailbox_state SET revision=lower(hex(randomblob(16)))
            WHERE address=(SELECT CASE WHEN a=NEW.sender THEN b ELSE a END FROM threads WHERE id=NEW.thread);
        END;
        CREATE VIEW IF NOT EXISTS active_agents AS
            SELECT a.address,a.name,a.secret,a.rowid AS registration_order FROM agents a JOIN mailbox_state s USING(address) WHERE s.deleted=0;")?;
    tx.commit()?;
    Ok(())
}

fn list(db: &Connection) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "
        WITH unreads AS (
            SELECT CASE WHEN m.sender=t.a THEN t.b ELSE t.a END AS recipient,
                   m.thread,m.seq FROM messages m JOIN threads t ON m.thread=t.id
        ), counts AS (
            SELECT u.recipient,count(*) AS unread FROM unreads u
            LEFT JOIN receipts r ON r.agent=u.recipient AND r.thread=u.thread
            WHERE u.seq>coalesce(r.seen,0) GROUP BY u.recipient
        )
        SELECT a.name,datetime(s.last_used,'unixepoch','localtime'),
               max(0,unixepoch()-s.last_used)/86400,coalesce(c.unread,0),s.revision
        FROM agents a JOIN mailbox_state s USING(address)
        LEFT JOIN counts c ON c.recipient=a.address
        WHERE s.deleted=0 ORDER BY s.last_used IS NULL,s.last_used,a.name,a.address",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(json!({
            "name":r.get::<_,String>(0)?,"last_used":r.get::<_,Option<String>>(1)?,
            "inactive_days":r.get::<_,Option<i64>>(2)?,"unread":r.get::<_,i64>(3)?,
            "revision":r.get::<_,String>(4)?
        }))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn delete(db: &mut Connection, revisions: &[String]) -> Result<()> {
    ensure!(!revisions.is_empty(), "削除対象を指定してください");
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for revision in revisions {
        // 一覧取得後に利用・着信・削除があった場合は全件を取り消す。
        let address:String=tx.query_row(
            "UPDATE mailbox_state SET deleted=1 WHERE revision=? AND deleted=0 RETURNING address",
            [revision],|r|r.get(0)
        ).map_err(|e|match e {
            rusqlite::Error::QueryReturnedNoRows=>anyhow::anyhow!("対象が変更済み、重複、または無効です。削除せず一覧を再取得してください"),
            _=>e.into()
        })?;
        tx.execute("DELETE FROM reserved_names WHERE address=?", [&address])?;
        tx.execute(
            "UPDATE threads SET closed=1 WHERE ? IN (a,b) AND closed=0",
            [&address],
        )?;
        tx.execute(
            "UPDATE agents SET secret=? WHERE address=?",
            params![uuid::Uuid::new_v4().to_string(), address],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    const USAGE: &str =
        "mailbox list DATABASE | mailbox delete DATABASE --confirm REVISION [REVISION ...]";
    match args {
        [cmd] if cmd == "--help" => println!("{USAGE}"),
        [cmd, path] if cmd == "list" => {
            let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            for (i, mut row) in list(&db)?.into_iter().enumerate() {
                row["number"] = json!(i + 1);
                println!("{row}");
            }
        }
        [cmd, path, confirm, revisions @ ..] if cmd == "delete" && confirm == "--confirm" => {
            let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            db.pragma_update(None, "foreign_keys", true)?;
            delete(&mut db, revisions)?;
            println!(
                "{} 件の登録を削除しました。会話履歴は保持しています。",
                revisions.len()
            );
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{self, Outcome, Session};

    fn call(db: &mut Connection, s: &mut Session, name: &str, args: Value) -> Value {
        match store::execute(db, s, name, &args).unwrap() {
            Outcome::Changed(v) | Outcome::Ready(v) => v,
            Outcome::Pending => panic!("予期しない待機"),
        }
    }
    fn revision(row: &Value) -> String {
        row["revision"].as_str().unwrap().to_owned()
    }

    #[test]
    fn inactivity_and_legacy_rows() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE agents(address TEXT PRIMARY KEY,name TEXT NOT NULL,secret TEXT NOT NULL UNIQUE);
            INSERT INTO agents VALUES('old','legacy','before');").unwrap();
        store::init(&db).unwrap();
        let mut a = Session::default();
        let mut b = Session::default();
        let first = call(
            &mut db,
            &mut a,
            "open_mailbox",
            json!({"mode":"register","name":"A"}),
        );
        call(
            &mut db,
            &mut b,
            "open_mailbox",
            json!({"mode":"register","name":"B"}),
        );
        db.execute(
            "UPDATE mailbox_state SET last_used=unixepoch()-864001 WHERE address=?",
            [first["address"].as_str().unwrap()],
        )
        .unwrap();
        let rows = list(&db).unwrap();
        assert_eq!(rows[0]["name"], "A");
        assert_eq!(rows[0]["inactive_days"], 10);
        assert_eq!(rows[1]["inactive_days"], 0);
        assert!(rows[2]["last_used"].is_null());
        assert!(rows[2]["inactive_days"].is_null());
        call(
            &mut db,
            &mut b,
            "send_message",
            json!({"to":first["address"],"subject":"質問","body":"本文"}),
        );
        let incoming = list(&db).unwrap();
        assert_eq!(incoming[0]["last_used"], rows[0]["last_used"]);
        assert_eq!(incoming[0]["unread"], 1);
        assert!(delete(&mut db, &[revision(&rows[2]), revision(&rows[0])]).is_err());
        assert_eq!(list(&db).unwrap(), incoming);
        call(&mut db, &mut a, "whoami", json!({}));
        assert_eq!(list(&db).unwrap(), incoming);
        call(&mut db, &mut a, "check_inbox", json!({}));
        assert!(delete(&mut db, &[revision(&incoming[0])]).is_err());
        assert_eq!(list(&db).unwrap()[0]["inactive_days"], 0);
        call(
            &mut db,
            &mut Session::default(),
            "open_mailbox",
            json!({"mode":"resume","name":"legacy"}),
        );
        let current = list(&db).unwrap();
        assert!(current.iter().all(|r| r["inactive_days"] == 0));
        delete(&mut db, &[revision(&current[0]), revision(&current[2])]).unwrap();
        assert_eq!(list(&db).unwrap().len(), 1);
    }
}
