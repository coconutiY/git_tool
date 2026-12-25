# 未完成项与 Git 功能检查

检查日期：2026-12-25；分支 `feat/v1.0`，最新提交 `0c15c8e`。

结论：`cargo check` 无警告、`cargo test` 76 项全部通过，[git_diff实施记录.md](git_diff实施记录.md) 与 [git_log开发方案.md](git_log开发方案.md) 中的清单均已勾选；但 Git 功能**并非全部正常**：以下 4 个缺陷已在临时仓库中实测复现（其中 1、2 会直接导致提交内容或分支状态错误），另有若干常见操作在界面上没有入口。

## 一、实测复现的缺陷

### 1. 「提交所选」会覆盖按差异块暂存的暂存区内容

- 位置：[src/git.rs:577](../src/git.rs#L577) `commit()`、[src/app.rs:1237](../src/app.rs#L1237) `do_commit()`。
- 原因：`commit()` 先执行 `git add -A -- <paths>` 再 `git commit -m msg -- <paths>`。
- 复现：用差异块只暂存第 1 块、第 2 块留在工作区，勾选该文件点「提交所选」，最终提交的是工作区全文（两块都在）。
- 影响：本应用提供的「按差异块暂存」通过本应用提交时失效。
- 方向：文件已部分暂存时直接 `git commit -m msg -- <path>`（不先 add），或先比较暂存区与工作区再决定是否需要 add。

### 2. 远程分支「检出为本地分支」实际进入 detached HEAD

- 位置：[src/app.rs:2473](../src/app.rs#L2473)。
- 原因：对 `origin/feature` 这样的名字直接调用 `git checkout origin/feature`。
- 复现：git 输出 `You are in 'detached HEAD' state`，并未创建本地分支，与菜单文案「检出为本地分支」不符。
- 方向：改用 `git checkout --track <remote>/<branch>` 或 `git switch -c <name> <remote>/<branch>`。

### 3. 远程分支列表混入伪条目 `origin`

- 位置：[src/git.rs:527](../src/git.rs#L527) `remote_branches()`。
- 原因：用 `!l.ends_with("/HEAD")` 过滤符号引用，但 `%(refname:short)` 会把 `refs/remotes/origin/HEAD` 显示成 `origin`（没有 `/HEAD` 后缀）。
- 复现：本仓库实测 `git branch -r --format='%(refname:short)'` 输出 `origin`、`origin/feat/v1.0`、`origin/main`，侧栏会多出一个叫 `origin` 的远程分支；点它还会触发缺陷 2。
- 测试漏因：[src/git.rs:1456](../src/git.rs#L1456) 的测试用临时 bare 仓库没有建立 `origin/HEAD`。
- 方向：改为用 `%(refname)` 判断并过滤 `refs/remotes/*/HEAD`，或用 `git for-each-ref` 加 `%(symref)` 判断是否符号引用。

### 4. linked worktree 中无法继续/中止合并

- 位置：[src/git.rs:816](../src/git.rs#L816) `op_in_progress()`。
- 原因：直接检查 `root/.git/MERGE_HEAD` 等文件，而 linked worktree 的 `.git` 是内容为 `gitdir: ...` 的文件，状态文件在真实 gitdir 中。
- 复现：在 `git worktree add` 出来的工作树里执行 `git merge` 产生冲突后，`MERGE_HEAD` 存在于 `.git/worktrees/<name>/` 下，应用检测不到：冲突解决界面不出现「继续完成操作」，`abort_op` / `continue_op` 都报「当前没有进行中的操作」。
- 方向：用 `git rev-parse --git-dir` 解析真实目录后再检查状态文件。

## 二、功能面缺口（未实现，而非缺陷）

- **合并**：`Git::merge` 存在（[src/git.rs:799](../src/git.rs#L799)）但标记 `#[allow(dead_code)]`，界面没有任何 merge 入口。冲突解决界面目前只能处理外部（命令行或其他工具）发起的 merge、cherry-pick、revert。
- **rebase**：只有 `OpKind::Rebase` 和「暂不支持中止/继续」文案，能力未实现。
- **stash**：完全没有（仅一处注释说明日志不含 stash）。
- **标签**：只能读取（用于比较对话框候选），不能创建、删除、检出。
- **其他常见操作**：没有 amend、force push、fetch all / prune、blame、逐文件丢弃。
- **更改列表缺少直接操作**：侧栏「更改」只有复选框，没有逐文件的暂存/取消暂存/丢弃按钮；不能在列表里丢弃整文件修改或删除未跟踪文件，必须打开差异查看器。
- **设置不持久化**：主题、语言、自动刷新、上次打开的仓库重启后都回默认；`settings.json` 目前只保存 IDE 自定义命令（[src/ide.rs:43](../src/ide.rs#L43)），启动固定深色（[src/app.rs:784](../src/app.rs#L784)）。
- **已记录的不做项**：三方冲突逐块合并、右侧直接编辑，评估结论见 [git_diff实施记录.md](git_diff实施记录.md)。
- **未做人工验收的部分**：按记录，本次只完成编译与单元测试；比较对话框、右键菜单、还原确认框、外部编辑器实际拉起均未在 GUI 中点选验证。本机未检测到 VS Code / IDEA，编辑器启动仅验证了命令拆词。
- **分页筛选局限**：作者 / 路径筛选下拉只基于已加载的 500 条提交（`rebuild_filter_opts`）。
- **工程细节**：`cargo clippy` 有 30 条警告（`too_many_arguments`、可合并 `if`、`manual_clamp` 等）；`src/main.rs:65` 有未使用的 `use super::*`；`egui_extras` 在 `Cargo.toml` 中声明但源码零引用。

## 三、需要补的测试场景

- 远程分支列表过滤 `origin/HEAD`（带符号引用的真实 remote）。
- `op_in_progress` 在 linked worktree 中正确识别。
- 部分暂存后再提交，提交内容应只包含暂存区内容。
- 远程分支检出后应生成对应本地分支，而不是 detached HEAD。
