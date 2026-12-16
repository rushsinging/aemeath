//! #2258：`--resume` 必须先在已有会话上取得 session lock，再进入 bootstrap。
//!
//! 该测试把“另一个活跃进程”建模为当前测试进程（存活 PID）持有的 lock 文件，
//! 再用隔离 HOME / AGENTS_DIR 启动真实 `aemeath` 二进制竞争同一 session：
//! - 必须退出码 4（非交互拒绝接管）；
//! - 不得覆盖/删除另一活跃进程的 lock；
//! - 不得触发任何迁移、会话元数据或模型配置写入。

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            if path.is_dir() {
                out.insert(relative, Vec::new());
                visit(root, &path, out);
            } else {
                out.insert(relative, std::fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}

fn session_lock_file(home: &Path, session_id: &str) -> PathBuf {
    home.join("state")
        .join("sessions")
        .join(format!("{session_id}.lock"))
}

#[test]
fn failed_bootstrap_releases_resume_lock_before_exiting() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let state = root.path().join("app");
    let agents = root.path().join("agents");
    let cwd = root.path().join("work");
    for directory in [&home, &state, &agents, &cwd] {
        std::fs::create_dir_all(directory).unwrap();
    }
    std::fs::write(agents.join("aemeath.json"), b"{invalid").unwrap();
    let session = "ses-bootstrap-rejected";
    let result = Command::new(env!("CARGO_BIN_EXE_aemeath"))
        .args(["--resume", session, "-q", "--cwd", cwd.to_str().unwrap()])
        .current_dir(&cwd)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("AEMEATH_HOME_DIR", &state)
        .env("AEMEATH_AGENTS_DIR", agents)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{:?}", result.stderr);
    let lock = session_lock_file(&state, session);
    assert!(
        lock.parent().unwrap().is_dir(),
        "test did not reach lock acquisition"
    );
    assert!(!lock.exists(), "startup error left the session locked");
}

#[test]
fn resume_lock_held_by_live_process_blocks_bootstrap_without_writes() {
    let root = tempfile::tempdir().expect("isolated root");
    let home = root.path().join("home");
    let aemeath_home = root.path().join("aemeath-home");
    let agents_dir = root.path().join("agents");
    let cwd = root.path().join("workspace");
    for dir in [&home, &aemeath_home, &agents_dir, &cwd] {
        std::fs::create_dir_all(dir).expect("create isolated dir");
    }

    let session_id = "ses-resume-lock-guard";
    let lock_path = session_lock_file(&aemeath_home, session_id);
    std::fs::create_dir_all(lock_path.parent().unwrap()).expect("create sessions dir");
    let lock_bytes = format!(
        r#"{{"pid":{},"created_at":"@1","hostname":"lock-holder"}}"#,
        std::process::id()
    );
    std::fs::write(&lock_path, &lock_bytes).expect("write live lock");
    let before = snapshot_tree(root.path());

    let binary = env!("CARGO_BIN_EXE_aemeath");
    let output = Command::new(binary)
        .args(["--resume", session_id, "-q", "--cwd", cwd.to_str().unwrap()])
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
        )
        .env("HOME", &home)
        .env("AEMEATH_HOME_DIR", &aemeath_home)
        .env("AEMEATH_AGENTS_DIR", &agents_dir)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn aemeath");

    assert_eq!(
        output.status.code(),
        Some(4),
        "existing-session lock conflict must exit 4 before bootstrap; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read(&lock_path).expect("lock still exists"),
        lock_bytes.as_bytes(),
        "must not force-acquire or rewrite another live process's lock"
    );
    let after = snapshot_tree(root.path());
    assert_eq!(
        before, after,
        "lock conflict must not write metadata, migration state or model config"
    );
}
