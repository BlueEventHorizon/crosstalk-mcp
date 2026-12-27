//! 利用先のプロジェクトには触れず、ユーザーごとの共通 SKILL だけを管理する。
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
};

const SOURCE: &[u8] = include_bytes!("../skills/crosstalk/SKILL.md");
const FILE: &str = "SKILL.md";
const RECORD: &str = ".crosstalk-install.json";
const STAGE: &str = ".crosstalk-stage";
const HELP: &str =
    "crosstalk-mcp skill <status|install|update|uninstall> [--client claude|codex|all] [--dry-run]
  status      配置先と状態を確認
  install     未配置の SKILL を追加
  update      この CLI が配置した未編集の SKILL を更新
  uninstall   この CLI が配置した未編集の SKILL を削除
  --client    対象を指定（省略時は両方）
  --dry-run   ファイルを変更せず予定を表示";

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Absent,
    Current,
    Outdated,
    Unmanaged,
    Modified,
    Incomplete,
}

impl State {
    fn label(self) -> &'static str {
        match self {
            Self::Absent => "未配置",
            Self::Current => "配置済み（同梱版と一致）",
            Self::Outdated => "更新可能（同梱版と異なる）",
            Self::Unmanaged => "管理外",
            Self::Modified => "変更または差し替えを検出",
            Self::Incomplete => "管理記録が不正または配置が不完全",
        }
    }
}

struct Target {
    client: &'static str,
    dir: PathBuf,
}

fn absolute(var: &str) -> Result<PathBuf> {
    let path = PathBuf::from(env::var_os(var).with_context(|| format!("{var} が未設定です"))?);
    ensure!(
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        "{var} には .. を含まない絶対パスが必要です"
    );
    Ok(path)
}

fn target(client: &'static str) -> Result<Target> {
    let base = match client {
        "claude" if env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|v| !v.is_empty()) => {
            absolute("CLAUDE_CONFIG_DIR")?
        }
        "claude" => absolute("HOME")?.join(".claude"),
        "codex" => absolute("HOME")?.join(".agents"),
        _ => bail!("対象が不正です"),
    };
    Ok(Target {
        client,
        dir: base.join("skills/crosstalk"),
    })
}

// リンクをたどって別のプロジェクトや SKILL を書き換えない。
fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(m) => {
            ensure!(
                !m.is_symlink(),
                "シンボリックリンクを検出: {}",
                path.display()
            );
            Ok(Some(m))
        }
    }
}

fn verify_dir(dir: &Path) -> Result<()> {
    for p in dir.ancestors() {
        if let Some(m) = metadata(p)? {
            ensure!(m.is_dir(), "ディレクトリではありません: {}", p.display());
        }
    }
    Ok(())
}

fn digest(data: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(data) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

impl Target {
    fn record(&self, meta: &fs::Metadata, hash: &str, created: bool) -> Value {
        let mut value = json!({"format":"crosstalk-skill-v1","client":self.client,
            "sha256":hash,"created_directory":created});
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            value["device"] = json!(meta.dev());
            value["inode"] = json!(meta.ino());
        }
        value
    }

    fn inspect(&self, dir: &Path) -> Result<(State, bool)> {
        verify_dir(dir)?;
        let file = dir.join(FILE);
        let record = dir.join(RECORD);
        let skill_meta = metadata(&file)?;
        let Some(receipt) = metadata(&record)? else {
            return Ok((
                if skill_meta.is_some() {
                    State::Unmanaged
                } else {
                    State::Absent
                },
                false,
            ));
        };
        let Some(meta) = skill_meta else {
            return Ok((State::Incomplete, false));
        };
        if !meta.is_file() || !receipt.is_file() || receipt.len() > 4096 {
            return Ok((State::Incomplete, false));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 || receipt.nlink() != 1 {
                return Ok((State::Modified, false));
            }
        }
        let bytes = fs::read(record)?;
        let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
            return Ok((State::Incomplete, false));
        };
        let Some(created) = value["created_directory"].as_bool() else {
            return Ok((State::Incomplete, false));
        };
        let hash = digest(&fs::read(file)?);
        if bytes != serde_json::to_vec_pretty(&self.record(&meta, &hash, created))? {
            return Ok((State::Modified, false));
        }
        Ok((
            if hash == digest(SOURCE) {
                State::Current
            } else {
                State::Outdated
            },
            created,
        ))
    }
}

fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    let mut f = fs::File::create_new(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

// 移動先に誰かが作成したファイルがあれば上書きしない。
fn publish(src: &Path, dst: &Path) -> Result<()> {
    fs::hard_link(src, dst)?;
    fs::remove_file(src)?;
    Ok(())
}

impl Target {
    fn apply(&self, action: &str, expected: State) -> Result<()> {
        verify_dir(&self.dir)?;
        let created = match fs::create_dir(&self.dir) {
            Ok(()) => true,
            Err(e) if e.kind() == ErrorKind::NotFound && expected == State::Absent => {
                fs::create_dir_all(self.dir.parent().unwrap())?;
                fs::create_dir(&self.dir)?;
                true
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => false,
            Err(e) => return Err(e.into()),
        };
        verify_dir(&self.dir)?;
        // 同じ配置先の操作を直列化。中断時には退避内容を残して再実行を止める。
        let stage = self.dir.join(STAGE);
        fs::create_dir(&stage)
            .with_context(|| format!("作業中または前回中断: {}", stage.display()))?;
        let file = self.dir.join(FILE);
        let record = self.dir.join(RECORD);
        let old = stage.join(FILE);
        let old_record = stage.join(RECORD);
        let new = stage.join("next");
        let new_record = stage.join("next.json");
        let mut remove_dir = created;
        let mut moved = false;
        let mut published = false;
        let change = (|| -> Result<()> {
            let (state, owned) = self.inspect(&self.dir)?;
            ensure!(state == expected, "検査後に配置状態が変わりました");
            remove_dir |= owned;
            if action != "uninstall" {
                write_new(&new, SOURCE)?;
                let value = self.record(&new.metadata()?, &digest(SOURCE), remove_dir);
                write_new(&new_record, &serde_json::to_vec_pretty(&value)?)?;
            }
            if expected != State::Absent {
                fs::rename(&file, &old)?;
                moved = true;
                fs::rename(&record, &old_record)?;
                ensure!(
                    self.inspect(&stage)?.0 == expected,
                    "退避中にファイルが変更されました"
                );
            }
            if action != "uninstall" {
                publish(&new, &file)?;
                published = true;
                publish(&new_record, &record)?;
            }
            Ok(())
        })();
        if change.is_err() {
            if published {
                ensure!(
                    fs::read(&file)? == SOURCE,
                    "復旧を中断しました: {}",
                    stage.display()
                );
                fs::remove_file(&file)?;
            }
            if moved {
                publish(&old, &file)?;
                if old_record.try_exists()? {
                    publish(&old_record, &record)?;
                }
            }
        }
        for p in [old, old_record, new, new_record] {
            if p.try_exists()? {
                fs::remove_file(p)?;
            }
        }
        fs::remove_dir(stage)?;
        if remove_dir && (action == "uninstall" || change.is_err()) {
            match fs::remove_dir(&self.dir) {
                Err(e) if e.kind() != ErrorKind::DirectoryNotEmpty => return Err(e.into()),
                _ => {}
            }
        }
        change
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let mut it = args.iter().map(String::as_str);
    let action = match it.next() {
        Some(a @ ("install" | "uninstall" | "status" | "update")) => a,
        Some("--help" | "-h") | None => {
            println!("{HELP}");
            return Ok(());
        }
        _ => bail!("{HELP}"),
    };
    let mut client = None;
    let mut dry = false;
    while let Some(arg) = it.next() {
        match arg {
            "--dry-run" if !dry => dry = true,
            "--client" if client.is_none() => {
                client = Some(it.next().context("--client の指定が必要です")?)
            }
            _ => bail!("{HELP}"),
        }
    }
    let targets = match client.unwrap_or("all") {
        "claude" => vec![target("claude")?],
        "codex" => vec![target("codex")?],
        "all" => vec![target("claude")?, target("codex")?],
        _ => bail!("{HELP}"),
    };
    if targets.len() == 2 {
        ensure!(
            targets[0].dir != targets[1].dir,
            "両クライアントの配置先が同じです"
        );
    }
    let mut plan = Vec::new();
    let mut blocked = false;
    for t in targets {
        let path = t.dir.join(FILE);
        let (mut state, owned) = t
            .inspect(&t.dir)
            .with_context(|| path.display().to_string())?;
        if metadata(&t.dir.join(STAGE))?.is_some() {
            println!("作業中または前回中断: {}", t.dir.join(STAGE).display());
            state = State::Incomplete;
        }
        let op = match (action, state) {
            ("status", _) => "",
            ("install", State::Absent) => "追加",
            ("update", State::Outdated) => "更新",
            ("uninstall", State::Current | State::Outdated) => "削除",
            (_, State::Unmanaged | State::Modified | State::Incomplete) => "保護",
            _ => "変更なし",
        };
        println!(
            "{}  {}  {}  {}",
            t.client,
            path.display(),
            state.label(),
            op
        );
        if op == "保護" {
            blocked = true
        }
        if matches!(op, "追加" | "更新" | "削除") {
            println!("  管理記録: {}", t.dir.join(RECORD).display());
            if action == "uninstall" && owned {
                println!("  空の場合のみ削除: {}", t.dir.display());
            }
            plan.push((t, state));
        }
    }
    ensure!(
        !blocked,
        "保護対象があるため変更しません。必要なら --client で対象を限定してください"
    );
    if dry {
        println!("プレビューのみ。変更はありません。");
    } else {
        for (t, state) in plan {
            t.apply(action, state)
                .with_context(|| t.dir.display().to_string())?;
            println!("{}: {} 完了", t.client, action);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_replaces_a_managed_previous_version() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".temp")
            .join(uuid::Uuid::new_v4().to_string());
        let t = Target {
            client: "claude",
            dir,
        };
        fs::create_dir_all(&t.dir).unwrap();
        let file = t.dir.join(FILE);
        let old = b"previous version";
        write_new(&file, old).unwrap();
        let receipt = t.record(&file.metadata().unwrap(), &digest(old), true);
        write_new(
            &t.dir.join(RECORD),
            &serde_json::to_vec_pretty(&receipt).unwrap(),
        )
        .unwrap();
        assert_eq!(t.inspect(&t.dir).unwrap(), (State::Outdated, true));
        t.apply("update", State::Outdated).unwrap();
        assert_eq!(fs::read(&file).unwrap(), SOURCE);
        assert_eq!(t.inspect(&t.dir).unwrap(), (State::Current, true));
        t.apply("uninstall", State::Current).unwrap();
        assert!(!t.dir.exists());
    }
}
