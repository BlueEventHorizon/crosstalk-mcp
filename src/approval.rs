//! 通信許可は表示名の変更や再利用から独立したメールボックスの組で管理する。
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

pub fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS approvals(
            a TEXT NOT NULL REFERENCES agents,
            b TEXT NOT NULL REFERENCES agents,
            expires INTEGER NOT NULL,
            generation INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(a,b), CHECK(a<b));
        CREATE TRIGGER IF NOT EXISTS forget_approvals AFTER UPDATE OF deleted ON mailbox_state
        WHEN NEW.deleted=1 BEGIN
            DELETE FROM approvals WHERE NEW.address IN (a,b);
        END;",
    )?;
    Ok(())
}

pub fn list(db: &Connection, me: &str) -> Result<Value> {
    let mut stmt = db.prepare(
        "SELECT a.name,a.address,p.expires FROM approvals p
         JOIN active_agents a ON a.address=CASE WHEN p.a=?1 THEN p.b ELSE p.a END
         WHERE ?1 IN (p.a,p.b) AND p.expires>unixepoch() ORDER BY p.expires,a.address",
    )?;
    let approvals = stmt
        .query_map([me], |r| {
            Ok(json!({
                "name":r.get::<_,String>(0)?, "address":r.get::<_,String>(1)?,
                "expires_at":r.get::<_,i64>(2)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"approvals":approvals}))
}

// 送信方向に依存しない一組を保存し、双方が同じ期限と世代を参照する。
fn pair<'a>(me: &'a str, to: &'a str) -> (&'a str, &'a str) {
    (me.min(to), me.max(to))
}

// 取り消し前のフォームを別接続から後で承認しても許可を復活させない。
pub fn state(db: &Connection, me: &str, to: &str) -> Result<(bool, i64)> {
    Ok(db
        .query_row(
            "SELECT expires>unixepoch(),generation FROM approvals WHERE a=? AND b=?",
            pair(me, to),
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or_default())
}

// 発言と同じトランザクションでだけ更新し、送信失敗時は更新も取り消す。
pub fn renew(db: &Connection, me: &str, to: &str) -> Result<()> {
    db.execute(
        "INSERT INTO approvals(a,b,expires) VALUES(?,?,unixepoch()+86400)
                ON CONFLICT(a,b) DO UPDATE SET expires=excluded.expires",
        pair(me, to),
    )?;
    Ok(())
}

pub fn revoke(db: &Connection, me: &str, to: &str) -> Result<Value> {
    ensure!(
        to != me
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM active_agents WHERE address=?)",
                [to],
                |r| r.get::<_, bool>(0)
            )?,
        "取り消す相手が見つかりません"
    );
    let active = state(db, me, to)?.0;
    db.execute(
        "INSERT INTO approvals(a,b,expires,generation) VALUES(?,?,0,1)
         ON CONFLICT(a,b) DO UPDATE SET expires=0,generation=generation+1",
        pair(me, to),
    )?;
    Ok(json!({"revoked":active}))
}
