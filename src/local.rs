//! 同一ユーザーの stdio 中継とループバック HTTP の接続管理。
use anyhow::{Context, Result, bail, ensure};
use axum::{
    extract::{Request, State},
    http::{StatusCode, header::AUTHORIZATION},
    middleware::Next,
    response::Response,
};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{ErrorKind, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

fn owned(meta: &fs::Metadata) -> bool {
    meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0
}
fn directory() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME が必要です")?;
    let dir = PathBuf::from(home).join(".crosstalk-mcp");
    ensure!(dir.is_absolute(), "HOME は絶対パスで指定してください");
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.is_dir() && owned(&meta),
        "認証用ディレクトリの所有者と権限（700）を確認してください"
    );
    Ok(dir)
}

pub fn database(path: &Path) -> Result<rusqlite::Connection> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && owned(&meta) && meta.nlink() == 1,
        "DB の所有者と権限（600）を確認してください"
    );
    Ok(rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?)
}

// 生存中のサーバーが排他ロックを保持する。前回のファイルを再利用しない。
pub fn publish(port: u16, db: &Path) -> Result<(File, String)> {
    let dir = directory()?;
    let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let tmp = dir.join(format!("{}.tmp", Uuid::new_v4()));
    let mut lease = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    lease.try_lock()?;
    let record = json!({"database":db.canonicalize()?,"bearer":key,"pid":std::process::id()});
    writeln!(lease, "{record}")?;
    fs::rename(tmp, dir.join(format!("{port}.json")))?;
    Ok((lease, format!("Bearer {key}")))
}

pub async fn authenticate(
    State(expected): State<String>,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let value = request
        .headers_mut()
        .remove(AUTHORIZATION)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !bool::from(value.as_bytes().ct_eq(expected.as_bytes())) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(request).await)
}

fn running(file: &Path, db: Option<&Path>) -> Result<Option<String>> {
    let f = match OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(file)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = f.metadata()?;
    ensure!(
        meta.is_file() && owned(&meta) && meta.nlink() == 1,
        "認証情報の所有者または権限が不正です"
    );
    match f.try_lock_shared() {
        Ok(()) => return Ok(None),
        Err(TryLockError::WouldBlock) => {}
        Err(e) => return Err(e.into()),
    }
    let record: Value = serde_json::from_reader(f).context("接続情報を読み取れません")?;
    if let Some(path) = db {
        ensure!(
            record["database"] == json!(path.canonicalize()?),
            "指定したポートは別のデータベースで使用中です"
        );
    }
    let key = record["bearer"].as_str().context("接続情報がありません")?;
    ensure!(
        key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()),
        "接続情報が不正です"
    );
    Ok(Some(key.to_owned()))
}

pub fn connect(port: u16, db: Option<&Path>) -> Result<String> {
    ensure!(port != 0, "stdio では待受ポートを指定してください");
    let dir = directory()?;
    let file = dir.join(format!("{port}.json"));
    // 同時に起動した中継が複数の常駐プロセスを作らないよう直列化する。
    let guard = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(dir.join(format!("{port}.start")))?;
    guard.lock()?;
    if let Some(key) = running(&file, db)? {
        return Ok(key);
    }
    let path = db
        .context("常駐サーバーがありません。自動起動には stdio PORT DATABASE を指定してください")?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("http")
        .arg(port.to_string())
        .arg(path)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(key) = running(&file, db)? {
            return Ok(key);
        }
        if child.try_wait()?.is_some() {
            bail!("常駐サーバーを起動できません。ポートと DB の権限を確認してください")
        }
        if Instant::now() >= deadline {
            bail!("常駐サーバーの起動待ちが期限に達しました")
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}
