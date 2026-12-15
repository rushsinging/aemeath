---
name: clean-worktree
description: Use when auditing or cleaning Git worktrees, local branches left after pull requests, or Cargo build caches in the aemeath repository.
---

# Clean Worktree

## Overview

安全盘查并清理 aemeath 的 Git worktree、本地分支和构建缓存。核心原则：**先证明工作已进入 `origin/main`，再删除；任何 dirty、未合入或证据不足的对象只报告。**

## Safety Rules

- MUST 从主 checkout 执行；先记录 `git worktree list --porcelain`。
- MUST `git fetch --all --prune`，以最新 `origin/main` 为唯一合入基线。
- NEVER 删除当前 worktree、主 checkout、dirty/untracked worktree 或 `.claude/.agents` 配置目录。
- NEVER 仅因远端分支消失、Issue 已关闭、PR 已关闭或 `git branch -d` 成功就认定可清理。
- NEVER 仅靠 ancestry 判断 squash merge；也不得把相同标题当作充分证据。
- NEVER 对证据不足的分支执行 `git branch -D` 或 `git worktree remove --force`。
- MUST 先成功移除 worktree，再删除其本地分支；不得手工 `rm -rf` worktree。
- MUST 使用仓库脚本清理与瘦身构建缓存；NEVER 手工删除活跃 worktree 的缓存。活跃缓存瘦身一律走 `clean-worktree-targets.sh --slim`（只清可重建产物）。

## Workflow

### 1. 回到主仓并冻结盘点

```bash
root=$(git rev-parse --show-toplevel)
common_dir=$(git rev-parse --path-format=absolute --git-common-dir)
main_root=$(git -C "$(dirname "$common_dir")" rev-parse --show-toplevel)
cd "$main_root"
git fetch --all --prune
git status --short --branch
git worktree list --porcelain
```

主仓 dirty 时停止自动清理并报告。

### 2. 审计每个 worktree

对每个非主 worktree 收集：路径、分支、HEAD、`git status --porcelain`、upstream、关联 PR。只要有 modified、staged、untracked、rebase/merge 状态，分类为 **保留**。

关联 PR 优先按 head branch 查询；临时 review 分支再查询 tip commit association：

```bash
gh api --paginate "repos/rushsinging/aemeath/pulls?state=all&head=rushsinging:<branch>&per_page=100"
gh api "repos/rushsinging/aemeath/commits/<sha>/pulls" \
  -H 'Accept: application/vnd.github+json'
```

### 3. 证明已进入 origin/main

仅当存在完整证据链时标记 **可清理**：

| 场景 | 必需证据 |
|---|---|
| 普通 merge | PR `mergedAt` 非空，merge commit 是 `origin/main` ancestor，且本地 head 被 PR head 覆盖 |
| Squash merge | PR `mergedAt` 非空，squash commit 在 `origin/main`；本地 head 等于/被 PR head 覆盖，或全部本地 patch 与 PR commits 对应 |
| Release 集成 | 子 PR 已合入 release，且后续 release→main PR 的 merge commit在 `origin/main`，并包含该子 PR merge commit |
| 替代 PR | 后续 merged PR 明确关联同一 Issue/工作，且逐项 patch、文件或最终行为证明确实覆盖旧分支 |

PR `closed` 但 `mergedAt == null` 一律视为 **未合入**，除非另有替代 PR 的完整证据。

常用核验：

```bash
git merge-base --is-ancestor <merge_sha> origin/main
git log --oneline --no-merges origin/main..<branch>
git patch-id --stable
gh pr view <pr> --json state,mergedAt,headRefOid,mergeCommit,baseRefName,headRefName
```

### 4. 先报告，再删除

输出三组：

1. 可清理：clean 且已证明进入 `origin/main`；
2. 必须保留：dirty、open PR、closed-unmerged PR、无 PR 或未提交工作；
3. 证据不足：说明缺少什么。

仅删除第一组：

```bash
git worktree remove <path>
git worktree prune
git branch -D -- <branch>
```

删除前重新检查该 worktree 的 status，避免盘查后状态变化（TOCTOU）。

### 5. 清理 Cargo 构建缓存

```bash
scripts/clean-worktree-targets.sh --dry-run --max-size-gb 20
scripts/clean-worktree-targets.sh --yes --max-size-gb 20
```

脚本标记为 active 的缓存必须保留（不整删对应 worktree 缓存）。若仍超预算，进入 5.1 瘦身而不是手工删除。

#### 5.1 活跃缓存瘦身（通用流程）

适用于共享缓存超预算，或某个活跃 worktree 缓存异常大（典型成因：`build/*/incremental` 累积 + `deps/` 里同一 crate 保留多个历史哈希版本，cargo 不会主动清理）。

```bash
scripts/clean-worktree-targets.sh --slim --dry-run
scripts/clean-worktree-targets.sh --slim --yes --max-size-gb 20
```

脚本对所有活跃 worktree 缓存执行以下可重建产物清理：

1. 删除 `build/*/incremental`（增量编译缓存，下次冷增编自动重建）。
2. 对 `build/*/deps` 按 `crate-<16位哈希>` 分组（含 `lib` 前缀、`.rlib` / `.rmeta` / `.o` / `.d` / dylib / 测试二进制），每个 crate 只保留最新 mtime 的哈希组，删除其余历史哈希产物；不匹配分组规则的文件保持不动。

约束与预期：

- 只删「可重建产物」，绝不删 worktree、源码、dirty 改动；脚本在 `--dry-run` 下只报告每个缓存可释放的体积。
- 瘦身后首次构建若发现 fingerprint 仍引用被清产物，cargo 会自动重编对应 crate，属预期代价；不得为此恢复旧产物。
- 瘦身后必须重新运行 `--dry-run` 或常规清理确认总量回到预算内，并在报告中列出每个缓存瘦身前后的体积。
- 若瘦身后仍超预算：报告活跃 worktree 清单及其体积，交由用户决定移除哪些 worktree，不手工删缓存。

### 6. 最终验证

```bash
git fetch --all --prune
git status --short --branch
git rev-parse HEAD
git rev-parse origin/main
git worktree list --porcelain
git for-each-ref --format='%(refname:short)|%(objectname)|%(upstream:track)' refs/heads
gh pr list --repo rushsinging/aemeath --state open --limit 100
```

报告删除的 worktree、分支、缓存体积，以及所有保留项和关联 PR。不能声称清理完成，除非主仓状态和剩余对象已重新核验。

## Common Mistakes

| 错误 | 正确做法 |
|---|---|
| squash 后 ancestry 不成立就认为未合入 | 查询 PR head/merge commit，并比较 patch/最终覆盖 |
| PR closed 就删除 | `mergedAt == null` 默认保留 |
| 直接 `rm -rf .worktrees/x` | 使用 `git worktree remove` |
| dirty worktree 也用 `--force` | 停止并报告未提交内容 |
| 手工删 `~/.cache/aemeath-target/*` | 使用 `scripts/clean-worktree-targets.sh`（orphan 用 `--yes`，活跃缓存放不下/体积异常大用 `--slim --yes`） |
| 把 `.claude/worktrees` 当 Git worktree 根 | 以 `git worktree list --porcelain` 为唯一 worktree 清单 |
