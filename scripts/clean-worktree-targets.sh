#!/usr/bin/env bash
# 清理 worktree 开发模式下的 Cargo target 产物（#1226）。
#
# 默认策略：
#   1. 删除各 checkout/worktree 内遗留的 target/
#   2. prune Git 已失效的 worktree 元数据
#   3. 删除 ~/.cache/aemeath-target 中不属于活跃 worktree 的新格式缓存
#      （旧版分支名缓存无法可靠反查来源，只报告为 legacy/unmanaged）
#   4. 报告共享缓存是否超过预算；绝不为满足预算删除活跃 worktree 缓存
#   可选 --slim：瘦身活跃 worktree 缓存——删除 build/*/incremental 与
#      deps/ 中每 crate 仅保留最新哈希组以外的历史产物（下次构建按需重编）
#
# 用法：
#   ./scripts/clean-worktree-targets.sh
#   ./scripts/clean-worktree-targets.sh --dry-run
#   ./scripts/clean-worktree-targets.sh --yes
#   ./scripts/clean-worktree-targets.sh --keep-current
#   ./scripts/clean-worktree-targets.sh --current --yes
#   ./scripts/clean-worktree-targets.sh --slim [--dry-run|--yes]
#   ./scripts/clean-worktree-targets.sh --max-size-gb 50

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
readonly SHARED_CACHE="${HOME}/.cache/aemeath-target"

# shellcheck source=../.cargo/lib.sh
source "$ROOT/.cargo/lib.sh"

DRY_RUN=0
ASSUME_YES=0
KEEP_CURRENT=0
CURRENT_ONLY=0
SLIM=0
MAX_SIZE_GB=50

usage() {
  awk 'NR > 1 { if ($0 ~ /^#/) { sub(/^# ?/, ""); print; next } exit }' "${BASH_SOURCE[0]}"
  exit "${1:-0}"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --dry-run) DRY_RUN=1; shift ;;
    --yes|-y) ASSUME_YES=1; shift ;;
    --keep-current) KEEP_CURRENT=1; shift ;;
    --current) CURRENT_ONLY=1; shift ;;
    --slim) SLIM=1; shift ;;
    --max-size-gb)
      [[ $# -ge 2 && "$2" =~ ^[0-9]+$ ]] || { echo "--max-size-gb 需要非负整数" >&2; exit 1; }
      MAX_SIZE_GB="$2"; shift 2 ;;
    -h|--help) usage 0 ;;
    *) echo "unknown arg: $1" >&2; usage 1 ;;
  esac
done

cd "$ROOT"

human_size() {
  [[ -e "$1" ]] || return 0
  du -sh "$1" 2>/dev/null | awk '{print $1}'
}

dir_size_kb() {
  [[ -d "$1" ]] || { echo 0; return; }
  du -sk "$1" 2>/dev/null | awk '{print $1}'
}

# 活跃缓存瘦身：删除 build/*/incremental 与 deps 中每 crate 仅保留最新哈希组
# 之外的旧哈希产物（cargo 不主动清理历史哈希）。下次构建若 fingerprint 仍引用
# 被清产物会自动重编，不影响正确性，只影响一次构建耗时。
slim_cache() {
  local cache_dir="$1" cache_key="$2"
  python3 - "$cache_dir" "$cache_key" "$DRY_RUN" <<'PY'
import collections
import os
import re
import shutil
import sys

cache_dir, cache_key, dry_run = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
pat = re.compile(r"^(?:lib)?([A-Za-z0-9_]+)-([0-9a-f]{16})(?:\.|$)")
incremental_bytes = 0
old_hash_bytes = 0


def dir_size(path):
    total = 0
    for root, _, files in os.walk(path):
        for name in files:
            try:
                total += os.lstat(os.path.join(root, name)).st_size
            except FileNotFoundError:
                pass
    return total


build_root = os.path.join(cache_dir, "build")
profiles = []
if os.path.isdir(build_root):
    profiles = sorted(
        entry
        for entry in os.listdir(build_root)
        if os.path.isdir(os.path.join(build_root, entry))
    )

for profile in profiles:
    profile_dir = os.path.join(build_root, profile)
    incremental = os.path.join(profile_dir, "incremental")
    if os.path.isdir(incremental):
        incremental_bytes += dir_size(incremental)
        if not dry_run:
            shutil.rmtree(incremental, ignore_errors=True)

    deps = os.path.join(profile_dir, "deps")
    if not os.path.isdir(deps):
        continue
    groups = collections.defaultdict(
        lambda: collections.defaultdict(lambda: [0, 0.0])
    )
    files = collections.defaultdict(list)
    for name in os.listdir(deps):
        match = pat.match(name)
        if not match:
            continue
        path = os.path.join(deps, name)
        if not os.path.isfile(path):
            continue
        try:
            stat = os.lstat(path)
        except FileNotFoundError:
            continue
        crate, hash_id = match.groups()
        group = groups[crate][hash_id]
        group[0] += stat.st_size
        group[1] = max(group[1], stat.st_mtime)
        files[(crate, hash_id)].append(path)
    for crate, hashes in groups.items():
        keep = max(hashes.items(), key=lambda item: item[1][1])[0]
        for hash_id in hashes:
            if hash_id == keep:
                continue
            for path in files[(crate, hash_id)]:
                try:
                    old_hash_bytes += os.lstat(path).st_size
                    if not dry_run:
                        os.remove(path)
                except FileNotFoundError:
                    pass


def human(size):
    if size >= 1024 ** 3:
        return f"{size / 1024 ** 3:.2f}G"
    return f"{size / 1024 ** 2:.0f}M"


if dry_run:
    print(
        f"  [dry-run] would slim {cache_key}: "
        f"incremental {human(incremental_bytes)} + old deps hashes {human(old_hash_bytes)}"
    )
elif incremental_bytes or old_hash_bytes:
    print(
        f"  slimmed {cache_key}: removed "
        f"incremental {human(incremental_bytes)} + old deps hashes {human(old_hash_bytes)}"
    )
else:
    print(f"  clean {cache_key}: nothing to slim")
PY
}

run_rm() {
  local target="$1"
  if [[ $DRY_RUN -eq 1 ]]; then
    echo "  [dry-run] would remove: $target"
  elif rm -rf "$target" 2>/dev/null || rm -rf "$target" 2>/dev/null; then
    echo "  removed: $target"
  else
    echo "  WARN: failed to remove (in use?): $target" >&2
  fi
}

mapfile_compat() {
  local line
  while IFS= read -r line; do ACTIVE_WORKTREES+=("$line"); done
}

ACTIVE_WORKTREES=()
mapfile_compat < <(git worktree list --porcelain | awk '/^worktree / {sub(/^worktree /, ""); print}')
current_worktree="$(git rev-parse --show-toplevel 2>/dev/null || true)"

if [[ $CURRENT_ONLY -eq 1 ]]; then
  [[ $ASSUME_YES -eq 1 ]] || {
    echo "--current 只能与 --yes 一起使用，避免误删当前构建缓存" >&2
    exit 1
  }
  current_cache="$SHARED_CACHE/$(worktree_cache_key "$current_worktree")"
  echo "==> 清理当前 worktree 构建缓存"
  if [[ -d "$current_cache" ]]; then
    echo "  current: $current_cache ($(human_size "$current_cache"))"
    run_rm "$current_cache"
  else
    echo "  no current cache: $current_cache"
  fi
  exit 0
fi

echo "==> 1/5 清理 checkout/worktree 内遗留 target/"
for wt_path in "${ACTIVE_WORKTREES[@]}"; do
  target="$wt_path/target"
  [[ -d "$target" ]] || continue
  if [[ $KEEP_CURRENT -eq 1 && "$wt_path" == "$current_worktree" ]]; then
    echo "  keep (current): $target ($(human_size "$target"))"
    continue
  fi
  echo "  legacy target: $target ($(human_size "$target"))"
  run_rm "$target"
done

echo
echo "==> 2/5 清理失效 worktree 元数据"
if [[ $DRY_RUN -eq 1 ]]; then
  git worktree prune --dry-run 2>/dev/null || true
else
  git worktree prune
  echo "  pruned stale worktrees"
fi

echo
echo "==> 3/5 清理非活跃 worktree 缓存"
ACTIVE_KEYS=()
for wt_path in "${ACTIVE_WORKTREES[@]}"; do
  ACTIVE_KEYS+=("$(worktree_cache_key "$wt_path")")
done

is_active_key() {
  local candidate="$1" key
  for key in "${ACTIVE_KEYS[@]}"; do
    [[ "$candidate" == "$key" ]] && return 0
  done
  return 1
}

ORPHANS=()
if [[ -d "$SHARED_CACHE" ]]; then
  shopt -s nullglob
  for cache_dir in "$SHARED_CACHE"/*; do
    [[ -d "$cache_dir" ]] || continue
    cache_key="$(basename "$cache_dir")"
    if is_active_key "$cache_key"; then
      echo "  keep (active): $cache_key ($(human_size "$cache_dir"))"
    elif [[ "$cache_key" =~ -[0-9a-f]{16}$ ]]; then
      ORPHANS+=("$cache_dir")
      echo "  orphan: $cache_key ($(human_size "$cache_dir"))"
    else
      echo "  keep (legacy/unmanaged): $cache_key ($(human_size "$cache_dir"))"
    fi
  done
  shopt -u nullglob
else
  echo "  (共享缓存目录不存在，跳过)"
fi

if [[ ${#ORPHANS[@]} -gt 0 ]]; then
  if [[ $DRY_RUN -eq 0 && $ASSUME_YES -ne 1 ]]; then
    printf "  删除以上 %d 个孤儿缓存？(y/N) " "${#ORPHANS[@]}"
    read -r answer
    if [[ "$answer" != "y" && "$answer" != "Y" ]]; then
      echo "  跳过孤儿缓存清理"
      ORPHANS=()
    fi
  fi
  for cache_dir in "${ORPHANS[@]}"; do run_rm "$cache_dir"; done
else
  echo "  no orphan caches"
fi

echo
echo "==> 4/5 瘦身活跃 worktree 缓存"
if [[ $SLIM -eq 1 ]]; then
  if [[ $DRY_RUN -eq 0 && $ASSUME_YES -ne 1 ]]; then
    printf "  对活跃 worktree 缓存执行瘦身（删除 incremental 与旧哈希 deps 产物）？(y/N) "
    read -r answer
    if [[ "$answer" != "y" && "$answer" != "Y" ]]; then
      echo "  跳过活跃缓存瘦身"
      SLIM=0
    fi
  fi
  if [[ $SLIM -eq 1 ]]; then
    slimmed_any=0
    for cache_key in "${ACTIVE_KEYS[@]}"; do
      cache_dir="$SHARED_CACHE/$cache_key"
      [[ -d "$cache_dir" ]] || continue
      slim_cache "$cache_dir" "$cache_key"
      slimmed_any=1
    done
    [[ $slimmed_any -eq 1 ]] || echo "  (无活跃 worktree 缓存可瘦身)"
  fi
else
  echo "  (未启用；加 --slim 可清理 incremental 与旧哈希 deps 产物)"
fi

echo
echo "==> 5/5 检查共享缓存预算"
size_kb="$(dir_size_kb "$SHARED_CACHE")"
limit_kb=$((MAX_SIZE_GB * 1024 * 1024))
if (( size_kb > limit_kb )); then
  echo "  WARN: 共享缓存约 $((size_kb / 1024 / 1024)) GiB，超过预算 ${MAX_SIZE_GB} GiB。" >&2
  echo "  活跃 worktree 缓存不会自动删除；请移除不用的 worktree 或加 --slim 瘦身后重新运行清理。" >&2
else
  echo "  within budget: $(human_size "$SHARED_CACHE") / ${MAX_SIZE_GB}G"
fi

if [[ $DRY_RUN -eq 1 ]]; then
  echo
  echo "[dry-run] 未删除任何文件。去掉 --dry-run 执行实际清理。"
fi
