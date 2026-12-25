# MCP 方案

日期：2026-12-25。仅方案评估，暂不开发。

现有代码复用度很高：`git.rs` 已有约 40 个 Git 方法，`snapshot.rs` / `hunk.rs` 有带版本校验的读写引擎，`serde` / `serde_json` 已在依赖中。

## 一、两种形态

### A. 把 git_tool 作为 MCP Server（推荐）

stdio + JSON-RPC 2.0，让 Claude Code / Cursor 等 agent 直接操作仓库。

- 在 [src/main.rs](../src/main.rs) 的 `--askpass` 分支旁新增 `--mcp [--repo <path>]` 分支，不初始化 GUI、不弹窗；Windows 下直接走 stdio。
- 每个工具带 `repo` 参数或在启动时用 `--repo` 绑定，天然支持多仓库。

### B. 让 git_tool 作为 MCP Client（建议后置）

在界面内嵌 AI 助手连接外部 MCP Server（文件系统、代码搜索等）。需要引入 HTTP/SSE 客户端并把结果渲染进 egui，工作量明显大于 A。

## 二、可暴露的工具清单（形态 A）

| 层级 | 工具 | 复用的现有能力 |
|---|---|---|
| 只读（默认开放） | `repo_status`、`repo_info` | `Git::status`、`branches` |
| | `log_search`（分支/作者/路径/日期/正则/分页） | `log_all_branches`、`log_filter` |
| | `commit_show` / `commit_files` | `commit_info`、`commit_files` |
| | `diff_files(revA, revB)`、`diff_file(revA, revB, path)` | `diff_files`、`diff_file`、`Comparison::between` |
| | `list_branches` / `list_remote_branches` / `list_tags` / `list_remotes` | 同名方法 |
| | `resolve_revision` | `resolve_commit` |
| | `conflict_list` / `conflict_content` | `conflicts`、`conflict_content` |
| 写入（需审批） | `stage_paths` / `unstage_paths` / `discard_hunks` / `stage_hunks` | `stage`、`apply_hunks`（含 Stale 校验） |
| | `commit(message, paths)` | `commit`（需先修「提交所选覆盖部分暂存」问题） |
| | `branch_create` / `branch_delete` / `checkout` / `branch_rename` | 同名方法（需先修远程分支检出问题） |
| | `cherry_pick` / `revert` / `reset(mode)` | 同名方法，`reset --hard` 强制显式确认 |
| | `merge` / `rebase` / `stash` / `tag_create` / `tag_delete` | 需先补后端与 UI 缺口 |

其他能力：

- **Resources**：仓库状态、当前未暂存 diff、当前冲突文件列表。
- **Prompts**：生成提交信息、评审未暂存改动、冲突解决建议。

## 三、设计要点

- **协议与启动**：JSON-RPC over stdio，结果统一返回结构化 `content`；新增 `--mcp` 子命令或独立 bin，避免 GUI 进程与弹窗阻塞。
- **安全**：
  - 只读工具默认开放；写入分三档：
    1. 暂存 / 提交；
    2. 分支 / 同步；
    3. 破坏性操作（`reset --hard`、discard、`branch -D`）必须显式带 `confirm=true` 或一次性 token。
  - 所有工具输出过 `credential::redact`；凭证库只允许暴露主机 + 用户名，绝不返回 secret。
  - 路径限制在仓库内（`repo_path` 已按组件校验，可直接复用）。
- **并发一致性**：写操作复用 `apply_hunks` 的「写入前重新读取原文逐字节比对，不一致返回 Stale」机制；agent 与用户同时改文件时返回最新状态让 agent 重试，而不是静默覆盖。
- **输出控制**：大 diff / 日志分页返回，避免超过 agent 上下文；文件内容按行号区间截取。

## 四、前置依赖

先修 [git功能检查.md](git功能检查.md) 中的 4 个实测缺陷并补齐 merge / rebase / stash / tag 后端，否则 MCP 暴露出来的是带 bug 的能力。
