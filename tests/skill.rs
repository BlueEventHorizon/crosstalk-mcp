//! 実際のホームや MCP サーバーを使用しない CLI 試験。
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

const SOURCE: &[u8] = include_bytes!("../skills/crosstalk/SKILL.md");
const RECORD: &str = ".crosstalk-install.json";

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".temp")
            .join(Uuid::new_v4().to_string());
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_crosstalk-mcp"));
        c.arg("skill")
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env_remove("CLAUDE_CONFIG_DIR");
        c
    }
    fn run(&self, args: &str, ok: bool) -> String {
        let out = self
            .command()
            .args(args.split_whitespace())
            .output()
            .unwrap();
        let msg = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.status.success(), ok, "{args} {msg}");
        msg
    }
    fn claude(&self) -> PathBuf {
        self.0.join(".claude/skills/crosstalk")
    }
    fn codex(&self) -> PathBuf {
        self.0.join(".agents/skills/crosstalk")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn preview_and_lifecycle() {
    let home = Home::new();
    let paths = [home.claude(), home.codex()];
    for args in ["status", "install --dry-run", "update", "uninstall"] {
        let output = home.run(args, true);
        for path in &paths {
            assert!(output.contains(path.join("SKILL.md").to_str().unwrap()));
            assert!(!path.exists());
        }
    }
    home.run("install", true);
    home.run("install", true);
    home.run("update", true);
    let preview = home.run("uninstall --dry-run", true);
    for path in &paths {
        assert_eq!(fs::read(path.join("SKILL.md")).unwrap(), SOURCE);
        assert!(path.join(RECORD).is_file());
        assert!(preview.contains(path.join(RECORD).to_str().unwrap()));
    }
    home.run("uninstall --client codex", true);
    assert!(!home.codex().exists());
    assert!(home.claude().join("SKILL.md").exists());
    home.run("uninstall", true);
    assert!(!home.claude().exists());
    home.run("uninstall", true);
}

#[test]
fn unmanaged_and_edited_files_block_both_clients() {
    let h = Home::new();
    let dir = h.codex();
    fs::create_dir_all(&dir).unwrap();
    let f = dir.join("SKILL.md");
    fs::write(&f, SOURCE).unwrap();
    for action in ["install", "update", "uninstall"] {
        h.run(action, false);
        assert_eq!(fs::read(&f).unwrap(), SOURCE);
        assert!(!h.claude().exists());
    }
    fs::remove_file(&f).unwrap();
    h.run("install", true);
    fs::write(&f, "ローカル変更").unwrap();
    assert!(h.run("status", true).contains("変更または差し替え"));
    for action in ["install", "update", "uninstall", "uninstall --dry-run"] {
        h.run(action, false);
        assert_eq!(fs::read_to_string(&f).unwrap(), "ローカル変更");
        assert!(h.claude().join("SKILL.md").exists());
    }
    h.run("uninstall --client claude", true);
    assert!(f.exists());
}

#[test]
fn unrelated_files_and_preexisting_directories_survive() {
    let h = Home::new();
    fs::create_dir_all(h.codex()).unwrap();
    h.run("install", true);
    let config = h.0.join(".claude/settings.json");
    let other = h.0.join(".claude/skills/other/SKILL.md");
    fs::create_dir_all(other.parent().unwrap()).unwrap();
    let files = [
        config,
        other,
        h.claude().join("notes.md"),
        h.0.join("history.sqlite"),
    ];
    for path in &files {
        fs::write(path, "untouched").unwrap();
    }
    h.run("uninstall", true);
    assert!(h.codex().is_dir());
    assert!(!h.claude().join("SKILL.md").exists());
    assert!(!h.claude().join(RECORD).exists());
    for path in &files {
        assert_eq!(fs::read_to_string(path).unwrap(), "untouched");
    }
}

#[test]
fn custom_path_and_invalid_arguments() {
    let h = Home::new();
    for args in [
        "install --client other",
        "uninstall --client",
        "install --force",
        "install --client claude --client codex",
    ] {
        h.run(args, false);
    }
    assert!(
        !h.command()
            .env("CLAUDE_CONFIG_DIR", "relative")
            .arg("install")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        h.command()
            .env("CLAUDE_CONFIG_DIR", h.0.join("custom"))
            .args(["install", "--client", "claude"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(h.0.join("custom/skills/crosstalk/SKILL.md").is_file());
    assert!(!h.codex().exists());
    assert!(!h.claude().exists());
}

#[test]
fn interrupted_install_or_damaged_record_blocks_changes() {
    let h = Home::new();
    h.run("install", true);
    let dir = h.codex();
    let stage = dir.join(".crosstalk-stage");
    fs::create_dir(&stage).unwrap();
    h.run("uninstall", false);
    assert!(h.claude().join("SKILL.md").is_file());
    fs::remove_dir(stage).unwrap();
    fs::write(dir.join(RECORD), "broken").unwrap();
    h.run("uninstall", false);
    assert_eq!(fs::read(dir.join("SKILL.md")).unwrap(), SOURCE);
    assert_eq!(fs::read_to_string(dir.join(RECORD)).unwrap(), "broken");
}

#[cfg(unix)]
#[test]
fn reject_links_and_replacement_even_with_identical_content() {
    use std::os::unix::fs::symlink;
    let h = Home::new();
    let external = h.0.join("external");
    fs::create_dir(&external).unwrap();
    symlink(&external, h.0.join(".claude")).unwrap();
    h.run("install", false);
    assert!(!external.join("skills").exists());
    h.run("install --client codex", true);
    let f = h.codex().join("SKILL.md");
    let copy = external.join("backup");
    fs::rename(&f, &copy).unwrap();
    symlink(&copy, &f).unwrap();
    h.run("uninstall --client codex", false);
    assert!(f.is_symlink());
    fs::remove_file(&f).unwrap();
    fs::copy(&copy, &f).unwrap();
    h.run("uninstall --client codex", false);
    assert_eq!(fs::read(f).unwrap(), SOURCE);
    assert_eq!(fs::read(copy).unwrap(), SOURCE);
}
