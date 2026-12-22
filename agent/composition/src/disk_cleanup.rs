//! 落盘过期清理（`aemeath cleanup` 的过期清理面）。
//!
//! 按 `cleanup.retention_days` 清理 session 三件套、audit、
//! tmp 与 `~/.agents` 旧布局遗留。
//!
//! 设计约束：
//! - 核心扫描全部注入 roots / retention / now，零 env 依赖（可测）；
//! - 薄封装 [`run_disk_cleanup`] 只做 paths 解析与配置读取；
//! - 判定口径：目录条目取**目录树内最新 mtime**（AtomicDataset 写入
//!   走原子替换，父目录 mtime 会更新，树内最新值最保守），文件取
//!   自身 mtime；
//! - 幂等；dry-run 与执行同扫描口径；
//! - 单条目删除失败记入 errors 继续其余条目，不整体中止。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use share::config::cleanup::CleanupFace;

/// 单面清理报告。
#[derive(Debug, Clone, Default)]
pub struct FaceCleanupReport {
    /// 面名（展示用，如 `sessions` / `audit`）。
    pub face: &'static str,
    /// 该面被配置禁用（`0` 天）时为 true，扫描与删除均跳过。
    pub disabled: bool,
    /// 扫描条目数。
    pub scanned: usize,
    /// 命中删除的条目展示名（相对各 root 的路径或 id）。
    pub removed: Vec<String>,
    /// 命中条目的磁盘占用合计（dry-run 即预览回收量）。
    pub reclaimed_bytes: u64,
    /// 单条目失败明细（fail-soft，不中止整体）。
    pub errors: Vec<String>,
}

/// 全部过期清理面的汇总报告。
#[derive(Debug, Clone, Default)]
pub struct DiskCleanupReport {
    pub faces: Vec<FaceCleanupReport>,
    /// 只报告不删除的提示项（`~/.aemeath/state.bak-*` 一次性备份等）。
    pub advisories: Vec<AdvisoryItem>,
    pub dry_run: bool,
}

/// 报告型提示项（cleanup 永不自动删除）。
#[derive(Debug, Clone)]
pub struct AdvisoryItem {
    pub label: String,
    pub bytes: u64,
}

impl DiskCleanupReport {
    /// 是否存在任一面有待删除条目。
    pub fn has_pending(&self) -> bool {
        self.faces.iter().any(|face| !face.removed.is_empty())
    }

    /// 回收字节合计。
    pub fn total_reclaimed_bytes(&self) -> u64 {
        self.faces.iter().map(|face| face.reclaimed_bytes).sum()
    }
}

/// 计算路径磁盘占用：文件取长度，目录递归求和；失败按 0 计。
fn path_size(path: &Path) -> u64 {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return 0;
    };
    if metadata.is_file() {
        return metadata.len();
    }
    if !metadata.is_dir() {
        return 0;
    }
    let mut total = 0;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            total += path_size(&entry.path());
        }
    }
    total
}

/// 目录树数据活跃度：**成员 mtime 优先**，空树回退目录自身 mtime。
///
/// 忽略根目录自身 mtime 的原因：目录 mtime 只反映成员增删，刚创建
/// 或刚搬移过的目录 mtime 恒新，不代表数据仍在写入；真实写入
/// （AtomicDataset 的 tmp+rename）总会同步刷新成员文件 mtime。
fn dir_newest_mtime(path: &Path, now: SystemTime) -> SystemTime {
    let mut newest: Option<SystemTime> = None;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let child = entry.path();
            let child_newest = match entry.file_type() {
                Ok(kind) if kind.is_dir() => dir_newest_mtime(&child, now),
                Ok(kind) if kind.is_file() => entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .unwrap_or(now),
                _ => return now,
            };
            newest = Some(match newest {
                Some(current) if current >= child_newest => current,
                _ => child_newest,
            });
        }
    }
    newest.unwrap_or_else(|| {
        fs::symlink_metadata(path)
            .and_then(|metadata| metadata.modified())
            .unwrap_or(now)
    })
}

/// 条目判定用 mtime：目录取树内最新，文件取自身。
fn entry_mtime(path: &Path, now: SystemTime) -> SystemTime {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => dir_newest_mtime(path, now),
        Ok(meta) if meta.is_file() => meta.modified().unwrap_or(now),
        _ => now,
    }
}

fn is_expired(path: &Path, days: u64, now: SystemTime) -> bool {
    match now.duration_since(entry_mtime(path, now)) {
        Ok(age) => age.as_secs() >= days * 86_400,
        Err(_) => false,
    }
}

/// 删除单个条目（目录递归 / 文件直接删），返回其占用字节数。
fn remove_entry(path: &Path) -> std::io::Result<u64> {
    let bytes = path_size(path);
    if path.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(bytes)
}

/// age 清理一个扁平/浅层目录下的**顶层条目**（文件或目录）。
///
/// 用于 tmp、audit、legacy 各遗留目录：顶层条目 mtime 过期即整条
/// 回收；目录不存在视为空面（scanned = 0）。
fn sweep_face(
    face: &'static str,
    roots: &[PathBuf],
    days: u64,
    now: SystemTime,
    dry_run: bool,
) -> FaceCleanupReport {
    let mut report = FaceCleanupReport {
        face,
        scanned: 0,
        ..FaceCleanupReport::default()
    };
    if days == 0 {
        report.disabled = true;
        return report;
    }
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let entries = match fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) => {
                report
                    .errors
                    .push(format!("{}: 读取失败: {error}", root.display()));
                continue;
            }
        };
        for entry in entries.flatten() {
            report.scanned += 1;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if is_expired(&path, days, now) {
                if dry_run {
                    report.reclaimed_bytes += path_size(&path);
                    report.removed.push(rel_name(root, name));
                } else {
                    match remove_entry(&path) {
                        Ok(bytes) => {
                            report.reclaimed_bytes += bytes;
                            report.removed.push(rel_name(root, name));
                        }
                        Err(error) => {
                            report
                                .errors
                                .push(format!("{}: 删除失败: {error}", path.display()));
                        }
                    }
                }
            }
        }
    }
    report
}

fn rel_name(root: &Path, name: &str) -> String {
    // 展示名带 root 目录名前缀，区分 legacy 多目录同构条目。
    format!("{}/{name}", root.display())
}

/// session 三件套联动面。
///
/// 锚点是 session dataset 目录：直接位于 `session_root` 下的
/// `<id>.dataset/`，以及一层 scoped 目录 `<scope>/<id>.dataset/`。
/// - 现代 dataset（包括锁文件丢失的情况）必须在 storage 数据集锁内经
///   [`storage::SafeStorageRoot::cleanup_expired_session`] 复查与清理；
///   仅当返回 `true`（已删除或预览）才回收伴随残留，`false`/`Err` 整组
///   跳过，锁文件独存目录不计作可清理；
/// - 旧版非数据集目录（仅含普通文件 `session.json`）沿用
///   按 mtime 整目录回收；
/// - dataset 已不存在的孤儿（tool-results / lock / background-process /
///   ledger / stale-revision 残留）按自身 mtime 兜底过期回收；
/// - 同 id 任一 dataset 仍活跃或未能清理时，不回收该 id 的伴随残留。
#[allow(clippy::too_many_arguments)]
fn sweep_sessions_face(
    session_root: &Path,
    sessions_root: &Path,
    tool_results_root: &Path,
    days: u64,
    now: SystemTime,
    dry_run: bool,
) -> FaceCleanupReport {
    let mut report = FaceCleanupReport {
        face: "sessions",
        scanned: 0,
        ..FaceCleanupReport::default()
    };
    if days == 0 {
        report.disabled = true;
        return report;
    }
    if !session_root.is_dir() && !sessions_root.is_dir() && !tool_results_root.is_dir() {
        return report;
    }

    let (datasets, scope_dirs) = collect_session_datasets(session_root);
    // 现存 session id（dataset 锚点，忽略 stale-revision/bak 后缀变体）：
    // flat 与 scoped dataset 的 id 全部纳入，保证活跃同 id 的伴随残留与
    // 锁文件独存目录不被孤儿路径误删。
    let live_ids: Vec<String> = datasets.iter().map(|entry| entry.id.clone()).collect();

    let mut cleared_bytes: BTreeMap<String, u64> = BTreeMap::new();
    let mut cleared_ids: BTreeSet<String> = BTreeSet::new();
    let mut blocked_ids: BTreeSet<String> = BTreeSet::new();

    for entry in &datasets {
        if entry.only_lock {
            // gc 后只剩 dataset.lock 的目录：不计作可清理，也不进入删除路径。
            continue;
        }
        report.scanned += 1;
        if !is_expired(&entry.path, days, now) {
            blocked_ids.insert(entry.id.clone());
            continue;
        }
        match entry.kind {
            SessionDatasetKind::Managed => {
                let payload_bytes = dataset_payload_size(&entry.path);
                let still_expired = || is_expired(&entry.path, days, now);
                match cleanup_managed_session(&entry.path, dry_run, still_expired) {
                    Ok(true) => {
                        cleared_ids.insert(entry.id.clone());
                        *cleared_bytes.entry(entry.id.clone()).or_insert(0) += payload_bytes;
                    }
                    Ok(false) => {
                        blocked_ids.insert(entry.id.clone());
                    }
                    Err(error) => {
                        blocked_ids.insert(entry.id.clone());
                        report.errors.push(format!(
                            "{}: 数据集清理失败: {}",
                            entry.path.display(),
                            error.message()
                        ));
                    }
                }
            }
            SessionDatasetKind::Legacy => {
                if dry_run {
                    cleared_ids.insert(entry.id.clone());
                    *cleared_bytes.entry(entry.id.clone()).or_insert(0) += path_size(&entry.path);
                } else {
                    match remove_entry(&entry.path) {
                        Ok(bytes) => {
                            cleared_ids.insert(entry.id.clone());
                            *cleared_bytes.entry(entry.id.clone()).or_insert(0) += bytes;
                        }
                        Err(error) => {
                            blocked_ids.insert(entry.id.clone());
                            report
                                .errors
                                .push(format!("{}: 删除失败: {error}", entry.path.display()));
                        }
                    }
                }
            }
        }
    }

    // 同 id 全组均清空（无活跃/跳过/失败的 dataset）才回收伴随残留。
    for id in cleared_ids.iter() {
        if blocked_ids.contains(id) {
            continue;
        }
        let companions = session_companions(session_root, sessions_root, tool_results_root, id);
        let label = format!("session {id}");
        let before = report.removed.len();
        reclaim_companions(&companions, &label, dry_run, &mut report);
        report.reclaimed_bytes += cleared_bytes.get(id).copied().unwrap_or(0);
        if report.removed.len() == before {
            // dataset 本体已清理/预览，即使没有伴随残留也记一条。
            report.removed.push(label);
        }
    }

    // 面二：孤儿兜底（dataset 锚点已消失的残留）。
    sweep_orphans(
        sessions_root,
        &live_ids,
        |name| {
            name.strip_suffix(".lock")
                .or_else(|| name.strip_suffix(".background-process"))
                .map(str::to_owned)
        },
        days,
        now,
        dry_run,
        &[],
        &mut report,
    );
    sweep_orphans(
        tool_results_root,
        &live_ids,
        |name| Some(name.to_owned()),
        days,
        now,
        dry_run,
        &[],
        &mut report,
    );
    // dataset 目录内的变体残留（.dataset.stale-revision-* / .dataset.bak.*）
    // 与 accepted-input-ledger 孤儿：dataset 锚点不在时按自身 mtime 回收。
    // scope 目录整体跳过，避免把活跃 scoped dataset 所在目录当作孤儿回收。
    sweep_orphans(
        session_root,
        &live_ids,
        |name| {
            if let Some(stripped) = name.strip_suffix(".dataset") {
                return Some(stripped.to_owned());
            }
            for marker in [".dataset.stale-revision-", ".dataset.bak."] {
                if let Some(index) = name.find(marker) {
                    return Some(name[..index].to_owned());
                }
            }
            if let Some(rest) = name.strip_prefix("accepted-input-ledger-") {
                // ledger 文件名形如 accepted-input-ledger-<id>.lock /
                // .quarantine.<hash>，取 <id>。
                let id = rest.split('.').next().unwrap_or(rest);
                return Some(id.to_owned());
            }
            None
        },
        days,
        now,
        dry_run,
        &scope_dirs,
        &mut report,
    );

    report
}

use crate::constants::DATASET_LOCK_FILE;

/// session dataset 条目来源：真实锁内数据集与旧版非数据集目录区分处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionDatasetKind {
    /// 现代或未知布局只能走 storage 的锁内清理入口，无法取得原锁时跳过。
    Managed,
    /// 旧版仅含普通文件 `session.json` 的目录沿用整目录过期回收。
    Legacy,
}

#[derive(Debug, Clone)]
struct SessionDatasetEntry {
    id: String,
    path: PathBuf,
    kind: SessionDatasetKind,
    /// 真实 dataset 清理后只剩锁文件的残留目录：不计作可清理，也不删除。
    only_lock: bool,
}

fn is_dataset_leftover_name(name: &str) -> bool {
    name.contains(".dataset.stale-revision-") || name.contains(".dataset.bak.")
}

/// 顶层非 dataset 目录是否可作为 scoped session 的 scope 目录扫描。
fn is_scope_dir_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with("accepted-input-ledger-")
        && !is_dataset_leftover_name(name)
}

fn dataset_is_only_lock(path: &Path) -> bool {
    let Ok(entries) = fs::read_dir(path) else {
        return false;
    };
    let mut has_lock = false;
    for entry in entries.flatten() {
        if entry.file_name().to_str() == Some(DATASET_LOCK_FILE) {
            has_lock = true;
        } else {
            return false;
        }
    }
    has_lock
}

fn classify_dataset(path: &Path, id: &str) -> SessionDatasetEntry {
    // 锁丢失、权限不足或清单损坏都不能把现代数据集降为可递归删除的旧目录。
    let legacy = fs::read_dir(path).is_ok_and(|mut entries| {
        matches!(entries.next(), Some(Ok(file)) if file.file_name() == "session.json"
            && file.file_type().is_ok_and(|kind| kind.is_file()))
            && entries.next().is_none()
    });
    if legacy {
        return SessionDatasetEntry {
            id: id.to_owned(),
            path: path.to_path_buf(),
            kind: SessionDatasetKind::Legacy,
            only_lock: false,
        };
    }
    SessionDatasetEntry {
        id: id.to_owned(),
        path: path.to_path_buf(),
        kind: SessionDatasetKind::Managed,
        only_lock: dataset_is_only_lock(path),
    }
}

/// 扫描 `<session_root>/<id>.dataset` 与一层 scoped 目录
/// `<session_root>/<scope>/<id>.dataset`；不跟随符号链接。
fn collect_session_datasets(session_root: &Path) -> (Vec<SessionDatasetEntry>, Vec<PathBuf>) {
    let mut datasets = Vec::new();
    let mut scope_dirs = Vec::new();
    let Ok(entries) = fs::read_dir(session_root) else {
        return (datasets, scope_dirs);
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = entry.path();
        if let Some(id) = name.strip_suffix(".dataset").filter(|id| !id.is_empty()) {
            datasets.push(classify_dataset(&path, id));
            continue;
        }
        if !is_scope_dir_name(&name) {
            continue;
        }
        scope_dirs.push(path.clone());
        let Ok(scoped_entries) = fs::read_dir(&path) else {
            continue;
        };
        for child in scoped_entries.flatten() {
            let Ok(child_type) = child.file_type() else {
                continue;
            };
            if child_type.is_symlink() || !child_type.is_dir() {
                continue;
            }
            let Some(child_name) = child.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if let Some(id) = child_name
                .strip_suffix(".dataset")
                .filter(|id| !id.is_empty())
            {
                datasets.push(classify_dataset(&child.path(), id));
            }
        }
    }
    datasets.sort_by(|left, right| left.path.cmp(&right.path));
    (datasets, scope_dirs)
}

/// 真实 dataset 的负载字节数（不含保留的锁文件）。
fn dataset_payload_size(dataset: &Path) -> u64 {
    let total = path_size(dataset);
    let lock_bytes = fs::symlink_metadata(dataset.join(DATASET_LOCK_FILE))
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    total.saturating_sub(lock_bytes)
}

/// 通过 storage 锁内入口清理/预览真实 dataset；锁、事务恢复现场与隔离证据
/// 由 storage 复查，任何 `Err`/`false` 都交由调用方跳过整组。
fn cleanup_managed_session(
    dataset: &Path,
    dry_run: bool,
    still_expired: impl FnOnce() -> bool,
) -> Result<bool, share::error::DomainError> {
    storage::SafeStorageRoot::open(dataset)?.cleanup_expired_session(dry_run, still_expired)
}

/// 构造某 session id 的伴随残留路径（不含 dataset 目录本体）。
fn session_companions(
    session_root: &Path,
    sessions_root: &Path,
    tool_results_root: &Path,
    id: &str,
) -> Vec<PathBuf> {
    let mut companions = vec![
        sessions_root.join(format!("{id}.lock")),
        sessions_root.join(format!("{id}.background-process")),
        tool_results_root.join(id),
    ];
    let ledger_prefix = format!("accepted-input-ledger-{id}");
    if let Ok(entries) = fs::read_dir(session_root) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&ledger_prefix))
            {
                companions.push(entry.path());
            }
        }
    }
    companions
}

/// 联动回收一组伴随路径：聚合为**一个**报告条目（同一 session 的
/// dataset / lock / background-process / tool-results / ledger 属同次
/// 联动决策），字节数累加。
fn reclaim_companions(
    paths: &[PathBuf],
    label: &str,
    dry_run: bool,
    report: &mut FaceCleanupReport,
) {
    let mut reclaimed = 0u64;
    let mut hit = 0usize;
    let mut failed = false;
    for path in paths {
        if !path.exists() {
            continue;
        }
        hit += 1;
        if dry_run {
            reclaimed += path_size(path);
        } else {
            match remove_entry(path) {
                Ok(bytes) => reclaimed += bytes,
                Err(error) => {
                    report
                        .errors
                        .push(format!("{}: 删除失败: {error}", path.display()));
                    failed = true;
                }
            }
        }
    }
    if hit > 0 && !failed {
        report.reclaimed_bytes += reclaimed;
        report.removed.push(label.to_owned());
    } else if hit > 0 {
        report.reclaimed_bytes += reclaimed;
        report.removed.push(format!("{label}（部分失败）"));
    }
}

/// 孤儿兜底：`root` 下条目经 `extract_id` 归属 session id；
/// 归属 id 不在 `live_ids`（dataset 锚点已消失）且自身过期时回收。
/// 符号链接与 `skip_dirs` 中的目录不跟随、不回收。
#[allow(clippy::too_many_arguments)]
fn sweep_orphans(
    root: &Path,
    live_ids: &[String],
    extract_id: impl Fn(&str) -> Option<String>,
    days: u64,
    now: SystemTime,
    dry_run: bool,
    skip_dirs: &[PathBuf],
    report: &mut FaceCleanupReport,
) {
    if !root.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if skip_dirs.iter().any(|skip| skip == &path) {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(id) = extract_id(&name) else {
            continue;
        };
        report.scanned += 1;
        if live_ids.iter().any(|live| live == &id) {
            continue;
        }
        if is_expired(&path, days, now) {
            if dry_run {
                report.reclaimed_bytes += path_size(&path);
                report.removed.push(format!("orphan {name}"));
            } else {
                match remove_entry(&path) {
                    Ok(bytes) => {
                        report.reclaimed_bytes += bytes;
                        report.removed.push(format!("orphan {name}"));
                    }
                    Err(error) => {
                        report
                            .errors
                            .push(format!("{}: 删除失败: {error}", path.display()));
                    }
                }
            }
        }
    }
}

/// 过期清理全部面（roots / retention / now 全注入）。
pub fn run_disk_cleanup_with_roots(
    roots: &DiskCleanupRoots,
    retention: &share::config::cleanup::CleanupRetentionDaysConfig,
    now: SystemTime,
    dry_run: bool,
) -> DiskCleanupReport {
    let mut faces = Vec::new();

    let sessions_days = retention.effective_days(CleanupFace::Sessions);
    faces.push(match sessions_days {
        Some(days) => sweep_sessions_face(
            &roots.session_datasets,
            &roots.sessions,
            &roots.tool_results,
            days,
            now,
            dry_run,
        ),
        None => disabled_face("sessions"),
    });

    let audit_days = retention.effective_days(CleanupFace::Audit);
    faces.push(match audit_days {
        Some(days) => sweep_face(
            "audit",
            std::slice::from_ref(&roots.audit_usage),
            days,
            now,
            dry_run,
        ),
        None => disabled_face("audit"),
    });

    let tmp_days = retention.effective_days(CleanupFace::Tmp);
    faces.push(match tmp_days {
        Some(days) => sweep_face("tmp", std::slice::from_ref(&roots.tmp), days, now, dry_run),
        None => disabled_face("tmp"),
    });

    let legacy_days = retention.effective_days(CleanupFace::Legacy);
    faces.push(match legacy_days {
        Some(days) => sweep_face("legacy", &roots.legacy_dirs, days, now, dry_run),
        None => disabled_face("legacy"),
    });

    DiskCleanupReport {
        faces,
        advisories: collect_state_backup_advisories(&roots.aemeath_home),
        dry_run,
    }
}

/// 收集 `~/.aemeath/state.bak-*` 一次性备份目录：只报告体积，永不删除。
fn collect_state_backup_advisories(aemeath_home: &Path) -> Vec<AdvisoryItem> {
    let Ok(entries) = fs::read_dir(aemeath_home) else {
        return Vec::new();
    };
    let mut advisories = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with("state.bak") && entry.path().is_dir() {
            advisories.push(AdvisoryItem {
                label: name,
                bytes: path_size(&entry.path()),
            });
        }
    }
    advisories.sort_by_key(|item| std::cmp::Reverse(item.bytes));
    advisories
}

fn disabled_face(face: &'static str) -> FaceCleanupReport {
    FaceCleanupReport {
        face,
        disabled: true,
        ..FaceCleanupReport::default()
    }
}

/// 过期清理面的根目录集合（由 [`run_disk_cleanup`] 从 paths 解析）。
#[derive(Debug, Clone)]
pub struct DiskCleanupRoots {
    /// `state/session/`：dataset 与 accepted-input-ledger 落盘根。
    pub session_datasets: PathBuf,
    /// `state/sessions/`：会话 lock 与 background-process 残留。
    pub sessions: PathBuf,
    /// `state/tool-results/`：per-session 工具结果目录。
    pub tool_results: PathBuf,
    /// `state/audit/usage/`：审计 jsonl。
    pub audit_usage: PathBuf,
    /// `state/tmp/`。
    pub tmp: PathBuf,
    /// `~/.agents` 旧布局遗留 state 目录（memory、
    /// skills/hooks/config 等组件面不在此列）。
    pub legacy_dirs: Vec<PathBuf>,
    /// `~/.aemeath`（advisory 扫描用，不参与删除）。
    pub aemeath_home: PathBuf,
}

impl DiskCleanupRoots {
    /// 从全局 paths 解析真实根目录。
    pub fn resolve() -> Self {
        use share::config::paths::{
            aemeath_home_dir, global_agents_dir, global_audit_dir, global_session_datasets_dir,
            global_sessions_dir, global_tmp_dir, global_tool_results_dir,
        };
        let agents_root = global_agents_dir();
        let legacy_leaves = [
            "sessions",
            "session",
            "tool-results",
            "tool-result",
            "tool_outputs",
            "audit",
            "tmp",
        ];
        Self {
            session_datasets: global_session_datasets_dir(),
            sessions: global_sessions_dir(),
            tool_results: global_tool_results_dir(),
            audit_usage: global_audit_dir().join("usage"),
            tmp: global_tmp_dir(),
            legacy_dirs: legacy_leaves
                .into_iter()
                .map(|leaf| agents_root.join(leaf))
                .collect(),
            aemeath_home: aemeath_home_dir(),
        }
    }
}

/// 生产入口：解析 paths + 读配置快照后执行。
///
/// `retention` 传 `None` 时使用默认保留天数（30 天）。
pub fn run_disk_cleanup(
    retention: Option<share::config::cleanup::CleanupRetentionDaysConfig>,
    dry_run: bool,
) -> Result<DiskCleanupReport, String> {
    let retention = retention.unwrap_or_default();
    let report = run_disk_cleanup_with_roots(
        &DiskCleanupRoots::resolve(),
        &retention,
        SystemTime::now(),
        dry_run,
    );
    Ok(report)
}

#[cfg(test)]
#[path = "disk_cleanup_tests.rs"]
mod tests;
