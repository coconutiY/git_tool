use crate::diff;
use crate::git::{
    BlameLine, BlockAction, Comparison, Commit, CommitFile, CommitInfo, ConflictChoice, ConflictContent,
    ConflictMerge, Git, HunkError, HunkRequest, MergeMode, OpKind, ResetMode, ResolveChoice,
    StashEntry, StatusEntry, apply_conflict_choices, apply_hunks,
};
use crate::ide;
use crate::graph::GraphRow;
use crate::log_filter::{DateFilter, DateQuick, LogFilters, LogSearch, collect_authors, collect_paths};
use crate::log_view::{self, LogColumns, RefTooltipState};
use crate::credential::{self, Credential, CredentialKind, Vault};
use crate::theme::{self, Palette, ThemeMode, icon, icon_text};
use crate::ui;
use crate::{t, tr};
use eframe::egui;
use notify::Watcher as _;
use zeroize::Zeroize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// 提交日志每页加载条数（首次加载与滚动加载一致）
const LOG_PAGE_SIZE: usize = 500;

/// 中间面板当前显示什么
enum View {
    /// 提交日志列表
    Log,
    WorkDiff { path: String, staged: bool, tree: bool },
    Compare { base: DiffBase, files: Vec<CommitFile>, selected: usize },
    /// 合并/拣选/回滚冲突解决
    Conflict {
        selected: Option<String>,
        content: ConflictContent,
        /// 逐块三方合并所需的冲突标记解析结果（文件不含冲突标记时为 None）
        merge: Option<ConflictMerge>,
        /// 每个冲突块的选择（下标与 `merge.blocks` 对应），未选择为 None
        choices: Vec<Option<ConflictChoice>>,
        /// 解析/选择所基于的工作区原文，写入前用于版本校验
        expected: String,
    },
    /// 只读逐行提交视图（blame）
    Blame {
        path: String,
        lines: Option<Vec<BlameLine>>,
        error: Option<String>,
    },
}

/// 更改列表行的逐文件操作
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChangeAction {
    Stage,
    Unstage,
    Discard,
    DeleteUntracked,
}

/// 文件树节点
#[derive(Clone, Debug)]
struct TreeNode {
    name: String,
    path: String,
    is_dir: bool,
    children: Vec<TreeNode>,
}

fn build_tree(files: &[String]) -> Vec<TreeNode> {
    #[derive(Default)]
    struct Tmp {
        children: std::collections::BTreeMap<String, Tmp>,
        is_file: bool,
    }
    let mut root = Tmp::default();
    for f in files {
        let mut cur = &mut root;
        for part in f.split('/') {
            cur = cur.children.entry(part.to_string()).or_default();
        }
        cur.is_file = true;
    }
    fn conv(name: &str, path: &str, t: &Tmp) -> TreeNode {
        let mut children = Vec::new();
        for (n, c) in &t.children {
            let p = if path.is_empty() { n.clone() } else { format!("{path}/{n}") };
            children.push(conv(n, &p, c));
        }
        // 目录排前面，再按名字排
        children.sort_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        TreeNode {
            name: name.to_string(),
            path: path.to_string(),
            is_dir: !children.is_empty(),
            children,
        }
    }
    let mut out = Vec::new();
    for (n, c) in &root.children {
        out.push(conv(n, n, c));
    }
    out.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

/// 「管理远程」窗口里的编辑状态
#[derive(Clone, Debug)]
struct RemoteEdit {
    /// 原名称；None 表示新增
    old_name: Option<String>,
    name: String,
    url: String,
}

/// 后台刷新采集到的仓库快照。`refresh()` 在后台线程里一次性跑完所有 git 子进程，
/// 主线程只负责把结果写回 `App`，避免大仓库刷新时卡住界面。
struct RefreshSnapshot {
    status: Result<Vec<StatusEntry>, String>,
    commits: Result<Vec<Commit>, String>,
    branches: Result<(Vec<String>, String), String>,
    remote_branches: Vec<String>,
    remotes: Vec<(String, String)>,
    op_in_progress: Option<OpKind>,
    ls_files: Vec<String>,
    /// 分支比较视图需要同时刷新文件列表（`View::Compare` 的 Branch 变体）
    branch_files: Option<Result<(String, Vec<crate::git::CommitFile>), String>>,
    /// 冲突解决视图需要重新读取当前文件的三方内容
    conflict_content: Option<ConflictContent>,
    /// 全量作者与改动路径（筛选下拉候选，不受分页 500 条限制）
    filter_meta: (Vec<String>, Vec<String>),
    /// stash 列表（stash 管理窗口展示）
    stash_list: Vec<StashEntry>,
}

/// 待认证的远程操作
#[derive(Clone, Debug)]
struct PendingAuth {
    /// 远程操作类型（推送 / 更新）
    op: RemoteOp,
    branch: String,
    is_current: bool,
    host: String,
    username: String,
    password: String,
    kind: CredentialKind,
    remember: bool,
}

/// 分支相关的输入对话框
enum BranchDialog {
    /// 从 base 分支新建分支
    NewBranch { base: String, name: String },
    /// 重命名分支
    Rename { old: String, name: String },
}

/// 合并到当前分支对话框
struct MergeDialog {
    target: String,
    target_label: String,
    mode: MergeMode,
}

/// 变基到目标分支对话框
struct RebaseDialog {
    target: String,
}

/// 创建标签对话框
struct TagDialog {
    name: String,
    message: String,
    target: String,
    target_label: String,
    error: Option<String>,
}

/// 文件树节点的右键动作
#[derive(Clone, Debug)]
enum FileTreeAction {
    Blame(String),
    Discard(String),
    DeleteUntracked(String),
}

/// 需要凭证的远程操作
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteOp {
    Push,
    ForcePush,
    Update,
    FetchAll,
    FetchPrune,
}

impl RemoteOp {
    /// 界面展示用的操作名称（随当前语言变化）
    fn label(self) -> &'static str {
        match self {
            RemoteOp::Push => t!(OpPush),
            RemoteOp::ForcePush => t!(OpForcePush),
            RemoteOp::Update => t!(OpUpdate),
            RemoteOp::FetchAll => t!(FetchAllPrune),
            RemoteOp::FetchPrune => t!(FetchAllPrune),
        }
    }
}

/// 任意两个版本中的一个：显示名 + 已解析固定的提交哈希。
#[derive(Clone, Debug, PartialEq, Eq)]
struct DiffRev {
    name: String,
    hash: String,
}

enum DiffBase {
    Commit(CommitInfo),
    Branch { name: String, hash: String },
    /// 任意两个提交、分支或标签之间的只读比较；`file` 为 Some 时只比较该文件
    Between { a: DiffRev, b: DiffRev, file: Option<String> },
}

/// 「比较两个版本」对话框：输入、候选列表与校验错误
struct CompareDialog {
    a: String,
    b: String,
    /// 非空时只比较该文件（从差异查看器进入）
    file: Option<String>,
    error: Option<String>,
    local: Vec<String>,
    remote: Vec<String>,
    tags: Vec<String>,
    /// 最近提交：(短哈希, 提交信息首行)
    commits: Vec<(String, String)>,
}

/// 一条日志/通知（右下角铃铛面板）
#[derive(Clone, Debug)]
struct LogEntry {
    time: String,
    level: LogLevel,
    text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogLevel {
    Info,
    Error,
}

/// 日志窗口的停靠位置
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogDock {
    Float,
    Left,
    Right,
    Top,
    Bottom,
}

/// 筛选下拉里触发的操作，表格渲染时收集，渲染后再执行
pub enum LogCmd {
    Open(String),
    CherryPick(String),
    Revert(String),
    Reset(String, ResetMode),
    /// 与所选提交比较（打开「比较两个版本」对话框并预填该提交）
    Compare(String),
    /// 把所选提交合并到当前分支
    Merge(String),
    /// 在所选提交上创建标签
    Tag(String),
}

/// 日志列表的交互/显示状态（表头、选中行、列宽、悬停气泡、是否还有更多）
pub struct LogListState {
    /// 是否显示表头（默认隐藏，由眼睛图标控制）
    pub show_header: bool,
    /// 当前选中的提交 hash
    pub selected_hash: Option<String>,
    /// 列宽
    pub cols: LogColumns,
    /// 引用悬停气泡状态
    pub tooltip: RefTooltipState,
    /// 是否还有未加载的后续提交
    pub has_more: bool,
}

impl Default for LogListState {
    fn default() -> Self {
        Self {
            show_header: false,
            selected_hash: None,
            cols: LogColumns::default(),
            tooltip: RefTooltipState::default(),
            has_more: false,
        }
    }
}

/// 提交日志筛选下拉的缓存选项与输入状态
#[derive(Default)]
struct FilterOptions {
    /// HEAD 指向的当前分支（为空表示未知/游离 HEAD）
    head_branch: Option<String>,
    /// 可选本地分支（排序）
    local_branches: Vec<String>,
    /// 可选远程分支（排序）
    remote_branches: Vec<String>,
    /// 可选作者
    authors: Vec<String>,
    /// 可选路径（文件与目录）
    paths: Vec<String>,
    /// 各下拉里的搜索词
    branch_query: String,
    author_query: String,
    path_query: String,
    /// 分支筛选树里被折叠的目录（与侧栏分支树共用 BranchTree 结构）
    branch_collapsed: HashSet<String>,
    /// 日期日历当前显示的月份（年, 月）；year == 0 表示尚未初始化
    cal_year: i32,
    cal_month: u32,
    /// 日历当前在编辑哪一端
    cal_endpoint: CalEndpoint,
}

/// 日历当前在编辑的日期端点
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum CalEndpoint {
    #[default]
    From,
    To,
}

impl FilterOptions {
    /// 刷新选项列表（仓库数据变化后调用）。
    /// `authors` / `files` 来自 Git 全量查询；为空时回退到已加载提交里收集（例如切换仓库前的占位状态）。
    fn refresh(
        &mut self,
        commits: &[Commit],
        current_branch: &str,
        local: &[String],
        remote: &[String],
        authors: Option<&[String]>,
        files: Option<&[String]>,
    ) {
        self.head_branch = if current_branch.is_empty() {
            None
        } else {
            Some(current_branch.to_string())
        };
        let mut ls: Vec<String> = local.to_vec();
        ls.sort();
        ls.dedup();
        self.local_branches = ls;
        let mut rs: Vec<String> = remote.to_vec();
        rs.sort();
        rs.dedup();
        self.remote_branches = rs;
        self.authors = match authors {
            Some(a) if !a.is_empty() => a.to_vec(),
            _ => collect_authors(commits),
        };
        self.paths = match files {
            Some(f) if !f.is_empty() => crate::log_filter::collect_paths_from_files(f),
            _ => collect_paths(commits),
        };
    }
}

pub struct App {
    egui_ctx: egui::Context,
    git: Option<Git>,
    /// 全部日志（含历史和未读），新条目追加到末尾
    logs: Vec<LogEntry>,
    /// 已读位置：logs[unread_from..] 为未读
    unread_from: usize,
    /// 日志窗口的停靠位置
    log_dock: LogDock,
    /// 最新一条日志弹出的时间（浮动提示显示 4 秒）
    toast_shown_at: Option<Instant>,
    toast_dismissed: bool,
    status: Vec<StatusEntry>,
    checked: HashSet<String>,
    commits: Vec<Commit>,
    /// 过滤后仍可见的提交在 `commits` 中的下标（按原顺序）
    log_view: Vec<usize>,
    /// 与 `log_view` 对应的分支图
    log_graph: Vec<GraphRow>,
    /// 提交日志搜索条件（文本框 + 正则 + 区分大小写）
    log_search: LogSearch,
    /// 正则表达式无效时的提示（此时列表保持完整）
    log_search_error: Option<String>,
    /// 提交日志筛选条件（用户 / 路径多选 + 日期）；分支筛选单独存放
    log_filters: LogFilters,
    /// 分支筛选选中的引用（本地/远程分支名，或特殊标记 "HEAD"）；空集表示所有分支
    log_branch_filter: HashSet<String>,
    /// 当前已从 Git 加载的提交数（用于滚动分批加载）
    log_loaded: usize,
    /// 日志列表交互状态（表头/选中/气泡/是否还有更多）
    log_list: LogListState,
    /// 筛选下拉的选项与当前搜索词
    filter_opts: FilterOptions,
    branches: Vec<String>,
    remote_branches: Vec<String>,
    current_branch: String,
    op_in_progress: Option<OpKind>,
    conflicts: Vec<String>,
    view: View,
    diff: diff::Viewer,
    tree_paths: Vec<String>,
    commit_msg: String,
    open_dir_input: String,
    // 文件监视
    auto_refresh: bool,
    watcher: Option<notify::RecommendedWatcher>,
    events_rx: Option<Receiver<()>>,
    pending_change: Option<Instant>,
    // Reset --hard 的确认弹窗
    confirm_reset: Option<(String, ResetMode)>,
    // 冲突提示弹窗
    conflict_dialog: bool,
    dialog_selected: Option<String>,
    // 主题
    theme_mode: ThemeMode,
    // 文件树
    file_tree: Vec<TreeNode>,
    collapsed_dirs: HashSet<String>,
    collapsed_branch_dirs: HashSet<String>,
    // 分支对话框
    branch_dialog: Option<BranchDialog>,
    // 远程仓库管理
    remotes: Vec<(String, String)>,
    remote_manager_open: bool,
    remote_edit: Option<RemoteEdit>,
    // 后台任务（推送/拉取等网络操作，避免阻塞 UI）
    task_rx: Option<Receiver<Result<String, String>>>,
    task_op: Option<RemoteOp>,
    task_branch: String,
    task_ok_msg: String,
    // 凭证库（IDEA 式本地加密文件）
    vault: Vault,
    vault_path: std::path::PathBuf,
    vault_prompt: Option<VaultPrompt>,
    cred_manager_open: bool,
    cred_edit: Option<CredEdit>,
    cred_visible: HashSet<String>,
    pending_auth: Option<PendingAuth>,
    /// 凭证库未解锁时发起的远程操作：解锁后自动继续
    after_unlock: Option<PendingAuth>,
    // 日志窗口
    log_window_open: bool,
    // 任意两个版本比较对话框
    compare_dialog: Option<CompareDialog>,
    // 外部编辑器设置
    ide: ide::Settings,
    ide_path: PathBuf,
    /// 自定义编辑器命令弹窗的输入；Some 表示弹窗打开
    ide_custom: Option<String>,
    /// 等待确认的差异块还原：(差异块数量, 请求)
    confirm_discard: Option<(usize, HunkRequest)>,
    /// 等待确认的逐文件丢弃 / 删除：(是否删除未跟踪文件, 路径)
    confirm_discard_file: Option<(bool, String)>,
    /// 后台刷新：(请求序号, 结果通道)。序号用于丢弃过期的刷新结果（切换仓库或有新请求时）。
    refresh_rx: Option<(u64, Receiver<RefreshSnapshot>)>,
    refresh_seq: u64,
    /// 后台刷新拿到的全量作者与改动路径（用于筛选下拉候选）
    filter_authors: Vec<String>,
    filter_files: Vec<String>,
    /// 刷新进行中时只保留最新一次请求，等当前刷新结束再补跑
    refresh_pending: bool,
    /// `git_op` 之后需要在新状态到达时检查是否退出冲突视图
    exit_conflict_after_refresh: bool,
    // ── P2：合并 / 变基 / 暂存 / 标签 / amend / blame ──
    merge_dialog: Option<MergeDialog>,
    rebase_dialog: Option<RebaseDialog>,
    tag_dialog: Option<TagDialog>,
    /// 待确认检出的标签名（检出会进入游离 HEAD）
    confirm_checkout_tag: Option<String>,
    /// 待确认强制推送的分支
    confirm_force_push: Option<String>,
    /// 待确认丢弃的文件树文件路径
    confirm_discard_tree: Option<String>,
    /// 是否处于 amend 模式（提交区勾选）
    amend_mode: bool,
    /// stash 管理窗口
    stash_open: bool,
    stash_list: Vec<StashEntry>,
    stash_message: String,
    stash_include_untracked: bool,
    /// 待确认删除的 stash 下标
    confirm_stash_drop: Option<usize>,
    /// 正在查看差异的 stash 下标（`stash@{n}`）
    stash_diff: Option<usize>,
    /// blame 后台读取通道
    blame_rx: Option<Receiver<Result<Vec<BlameLine>, String>>>,
}

/// 主密码输入场景
#[derive(Clone, Debug)]
enum VaultPrompt {
    /// 首次创建主密码
    Create { pass: String, confirm: String },
    /// 解锁
    Unlock { pass: String },
}

#[derive(Clone, Debug)]
struct CredEdit {
    id: Option<String>,
    host: String,
    username: String,
    kind: CredentialKind,
    secret: String,
}

impl Default for App {
    fn default() -> Self {
        Self {
            egui_ctx: egui::Context::default(),
            git: None,
            logs: Vec::new(),
            unread_from: 0,
            log_window_open: false,
            log_dock: LogDock::Bottom,
            toast_shown_at: None,
            toast_dismissed: false,
            status: Vec::new(),
            checked: Default::default(),
            commits: Vec::new(),
            log_view: Vec::new(),
            log_graph: Vec::new(),
            log_search: LogSearch::default(),
            log_search_error: None,
            log_filters: LogFilters::default(),
            log_branch_filter: HashSet::new(),
            log_loaded: 0,
            log_list: LogListState::default(),
            filter_opts: FilterOptions::default(),
            branches: Vec::new(),
            remote_branches: Vec::new(),
            current_branch: String::new(),
            op_in_progress: None,
            conflicts: Vec::new(),
            view: View::Log,
            diff: diff::Viewer::default(),
            tree_paths: Vec::new(),
            commit_msg: String::new(),
            open_dir_input: std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
            auto_refresh: true,
            watcher: None,
            events_rx: None,
            pending_change: None,
            confirm_reset: None,
            conflict_dialog: false,
            dialog_selected: None,
            theme_mode: ThemeMode::Dark,
            file_tree: Vec::new(),
            collapsed_dirs: HashSet::new(),
            collapsed_branch_dirs: HashSet::new(),
            branch_dialog: None,
            remotes: Vec::new(),
            remote_manager_open: false,
            remote_edit: None,
            task_rx: None,
            task_op: None,
            task_branch: String::new(),
            task_ok_msg: String::new(),
            vault: Vault::new(credential::default_store_path()),
            vault_path: credential::default_store_path(),
            vault_prompt: None,
            cred_manager_open: false,
            cred_edit: None,
            cred_visible: HashSet::new(),
            pending_auth: None,
            after_unlock: None,
            compare_dialog: None,
            ide: ide::Settings::default(),
            ide_path: ide::default_settings_path(),
            ide_custom: None,
            confirm_discard: None,
            confirm_discard_file: None,
            refresh_rx: None,
            refresh_seq: 0,
            refresh_pending: false,
            exit_conflict_after_refresh: false,
            merge_dialog: None,
            rebase_dialog: None,
            tag_dialog: None,
            confirm_checkout_tag: None,
            confirm_force_push: None,
            confirm_discard_tree: None,
            amend_mode: false,
            stash_open: false,
            stash_list: Vec::new(),
            stash_message: String::new(),
            stash_include_untracked: false,
            confirm_stash_drop: None,
            stash_diff: None,
            blame_rx: None,
            filter_authors: Vec::new(),
            filter_files: Vec::new(),
        }
    }
}

impl App {
    fn palette(&self) -> Palette {
        theme::palette(self.theme_mode.is_dark())
    }

    /// 凭证按钮的提示：直接显示当前凭证库状态，避免界面出现未汉化的残留
    fn cred_button_tip(&self) -> String {
        if self.vault.is_unlocked() {
            t!(VaultUnlocked).to_string()
        } else {
            t!(VaultLocked).to_string()
        }
    }

    /// 冲突弹窗标题文案（进行中的操作类型）
    fn conflict_title(&self) -> String {
        match self.op_in_progress {
            Some(op) => tr!(ConflictTitle, op.label()),
            None => t!(ConflictWord).to_string(),
        }
    }

    /// 冲突解决界面的标题文案
    fn conflict_resolve_title(&self) -> String {
        match self.op_in_progress {
            Some(op) => tr!(ResolveConflictTitle, op.label()),
            None => t!(ResolveGenericConflict).to_string(),
        }
    }

    /// 追加一条日志；新条目视为未读并触发浮动提示
    fn push_log(&mut self, level: LogLevel, text: impl Into<String>) {
        let time = chrono::Local::now().format("%H:%M:%S").to_string();
        self.logs.push(LogEntry {
            time,
            level,
            text: text.into(),
        });
        self.toast_dismissed = false;
        self.toast_shown_at = Some(Instant::now());
        self.egui_ctx.request_repaint();
    }

    fn log_info(&mut self, text: impl Into<String>) {
        self.push_log(LogLevel::Info, text);
    }

    fn log_error(&mut self, text: impl Into<String>) {
        self.push_log(LogLevel::Error, text);
    }

    /// 轮询后台任务结果；未完成时请求稍后重绘
    fn poll_task(&mut self) {
        let Some(rx) = &self.task_rx else { return };
        match rx.try_recv() {
            Ok(Ok(_)) => {
                self.task_rx = None;
                self.task_op = None;
                // 成功文案在任务发起时按当时的语言拼好；这里只补上分支名
                let ok_msg = std::mem::take(&mut self.task_ok_msg);
                self.log_info(ok_msg);
                self.refresh();
            }
            Ok(Err(e)) => {
                self.task_rx = None;
                let desc = self.task_label();
                self.task_op = None;
                self.log_error(tr!(RemoteOpFailed, desc, e));
                self.refresh();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.egui_ctx.request_repaint_after(Duration::from_millis(120));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.task_rx = None;
                let desc = self.task_label();
                self.task_op = None;
                self.log_error(tr!(RemoteOpInterrupted, desc));
            }
        }
    }

    /// 后台任务的操作描述（随当前语言变化）
    fn task_label(&self) -> String {
        match self.task_op {
            Some(op) if self.task_branch.is_empty() => op.label().to_string(),
            Some(op) => format!("{} {}", op.label(), self.task_branch),
            None => String::new(),
        }
    }

    // ── 凭证库 ──

    fn prompt_vault(&mut self) {
        if self.vault_prompt.is_some() {
            return;
        }
        if std::path::Path::new(&self.vault_path).exists() {
            self.vault_prompt = Some(VaultPrompt::Unlock { pass: String::new() });
        } else {
            self.vault_prompt = Some(VaultPrompt::Create {
                pass: String::new(),
                confirm: String::new(),
            });
        }
    }

    fn submit_vault_prompt(&mut self) {
        let Some(prompt) = self.vault_prompt.clone() else { return };
        match prompt {
            VaultPrompt::Create { pass, confirm } => {
                if pass.len() < 6 {
                    self.log_error(t!(VaultPassTooShort));
                    return;
                }
                if pass != confirm {
                    self.log_error(t!(VaultPassMismatch));
                    return;
                }
                match Vault::create(&self.vault_path, &pass) {
                    Ok(v) => {
                        self.vault = v;
                        self.vault_prompt = None;
                        self.log_info(t!(VaultCreated));
                    }
                    Err(e) => self.log_error(tr!(VaultCreateFailed, e)),
                }
            }
            VaultPrompt::Unlock { pass } => match Vault::unlock(&self.vault_path, &pass) {
                Ok(v) => {
                    self.vault = v;
                    self.vault_prompt = None;
                    self.log_info(t!(VaultUnlocked));
                }
                Err(e) => self.log_error(tr!(VaultUnlockFailed, e)),
            },
        }
    }

    /// 主机匹配凭证，组装 askpass 环境变量
    fn creds_env_for_host(&self, host: &str, username: Option<&str>) -> Option<Vec<(String, String)>> {
        let host_l = host.to_lowercase();
        let c = self.vault.find(&host_l, username)?;
        let mut env = vec![
            ("GT_ASKPASS_USER".to_string(), c.username.clone()),
            ("GT_ASKPASS_PASS".to_string(), c.secret.clone()),
        ];
        // SSH 口令：主机名可能不带 user@
        if c.kind == CredentialKind::SshPassphrase {
            env.push(("GT_ASKPASS_PASS".to_string(), c.secret.clone()));
        }
        Some(env)
    }

    /// 发起需要网络/凭证的远程操作：已解锁且有凭证则直接后台执行；
    /// 未解锁先要求解锁（解锁后自动继续）；解锁后仍无凭证才弹认证框
    fn start_remote_op(&mut self, op: RemoteOp, branch: &str, is_current: bool) {
        let Some(git) = &self.git else { return };
        let url = if branch.is_empty() {
            git.default_remote()
                .and_then(|r| git.remotes().ok()?.into_iter().find(|(n, _)| *n == r).map(|(_, u)| u))
                .unwrap_or_default()
        } else {
            git.remote_url_for_branch(branch).unwrap_or_default()
        };
        let host = crate::git::Git::host_from_url(&url);
        if !self.vault.is_unlocked() {
            // 凭证库锁定（例如刚重启程序）：先解锁，解锁后自动重新走本流程
            self.after_unlock = Some(PendingAuth {
                op,
                branch: branch.to_string(),
                is_current,
                host,
                username: String::new(),
                password: String::new(),
                kind: CredentialKind::UsernamePassword,
                remember: false,
            });
            self.prompt_vault();
            return;
        }
        self.launch_remote_op_unlocked(op, branch, is_current, &host);
    }

    /// 凭证库已解锁时的远程操作：命中凭证直接执行，否则弹认证框
    fn launch_remote_op_unlocked(&mut self, op: RemoteOp, branch: &str, is_current: bool, host: &str) {
        // 查已解锁凭证库
        if let Some(env) = self.creds_env_for_host(host, None) {
            let ok_msg = self.remote_ok_msg(op, branch, is_current);
            self.spawn_remote_task(op, branch, is_current, ok_msg, env);
            return;
        }
        // 没有匹配凭证 → 弹认证框
        let username = self.vault.find(host, None).map(|c| c.username).unwrap_or_default();
        self.pending_auth = Some(PendingAuth {
            op,
            branch: branch.to_string(),
            is_current,
            host: host.to_string(),
            username,
            password: String::new(),
            kind: CredentialKind::UsernamePassword,
            remember: false,
        });
    }

    /// 远程操作成功后的日志文案
    fn remote_ok_msg(&self, op: RemoteOp, branch: &str, is_current: bool) -> String {
        match op {
            RemoteOp::Push => tr!(PushedBranch, branch),
            RemoteOp::ForcePush => tr!(ForcePushed, branch),
            RemoteOp::Update if is_current => tr!(UpdatedBranch, branch),
            RemoteOp::Update => t!(FetchedRemoteUpdate).to_string(),
            RemoteOp::FetchAll | RemoteOp::FetchPrune => t!(FetchAllDone).to_string(),
        }
    }

    fn spawn_remote_task(
        &mut self,
        op: RemoteOp,
        branch: &str,
        is_current: bool,
        ok_msg: String,
        env: Vec<(String, String)>,
    ) {
        let Some(git) = self.git.clone() else { return };
        if self.task_rx.is_some() {
            self.log_error(t!(RemoteOpBusy));
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let branch2 = branch.to_string();
        let env2 = env.clone();
        std::thread::spawn(move || {
            let r = match op {
                RemoteOp::Push => git.push_branch_env(&branch2, &env2),
                RemoteOp::ForcePush => git.push_branch_force_env(&branch2, &env2),
                RemoteOp::Update => git.update_branch_env(&branch2, is_current, &env2),
                RemoteOp::FetchAll => git.fetch_all(false),
                RemoteOp::FetchPrune => git.fetch_all(true),
            };
            let _ = tx.send(r);
        });
        self.task_rx = Some(rx);
        self.task_op = Some(op);
        self.task_branch = branch.to_string();
        self.task_ok_msg = ok_msg;
        self.egui_ctx.request_repaint();
    }

    /// 提交认证框
    fn submit_auth(&mut self) {
        let Some(auth) = self.pending_auth.clone() else { return };
        if auth.username.trim().is_empty() || auth.password.is_empty() {
            self.log_error(t!(AuthEmpty));
            return;
        }
        // 若勾选记住：需要库已解锁，否则先提示解锁并保留 auth
        if auth.remember && !self.vault.is_unlocked() {
            self.after_unlock = Some(auth.clone());
            self.prompt_vault();
            return;
        }
        if auth.remember {
            let cred = match self
                .vault
                .find(&auth.host, Some(&auth.username))
                .map(|c| c.id.clone())
            {
                Some(id) => self
                    .vault
                    .update(&id, auth.host.clone(), auth.username.clone(), auth.kind, auth.password.clone()),
                None => self.vault.add(Credential::new(
                    auth.host.clone(),
                    auth.username.clone(),
                    auth.kind,
                    auth.password.clone(),
                )),
            };
            if let Err(e) = cred {
                self.log_error(tr!(SaveCredFailed, e));
            } else {
                self.log_info(tr!(CredSavedFor, auth.host, auth.username));
            }
        }
        self.pending_auth = None;
        let env = vec![
            ("GT_ASKPASS_USER".to_string(), auth.username.clone()),
            ("GT_ASKPASS_PASS".to_string(), auth.password.clone()),
        ];
        let ok_msg = self.remote_ok_msg(auth.op, &auth.branch, auth.is_current);
        self.spawn_remote_task(auth.op, &auth.branch, auth.is_current, ok_msg, env);
    }

    /// 解锁后若有挂起的认证，重新触发
    fn retry_pending_auth(&mut self) {
        // 先处理“解锁后自动继续的远程操作”
        if let Some(op) = self.after_unlock.take()
            && self.vault.is_unlocked()
        {
            if !op.password.is_empty() || !op.username.is_empty() {
                // 从认证框进入的“记住凭证”流程：解锁后重新提交认证
                self.pending_auth = Some(op);
                self.submit_auth();
            } else {
                // 从远程操作进入：解锁后按凭证库重新走一遍
                let PendingAuth { op, branch, is_current, host, .. } = op;
                self.launch_remote_op_unlocked(op, &branch, is_current, &host);
            }
            return;
        }
        if self.pending_auth.is_some() && self.vault.is_unlocked() && self.vault_prompt.is_none() {
            self.submit_auth();
        }
    }

    fn unread_count(&self) -> usize {
        self.logs.len().saturating_sub(self.unread_from)
    }

    fn latest_unread(&self) -> Option<&LogEntry> {
        if self.unread_from < self.logs.len() {
            Some(&self.logs[self.logs.len() - 1])
        } else {
            None
        }
    }

    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_cjk_fonts(&cc.egui_ctx);
        theme::install_icon_font(&cc.egui_ctx);
        let mut app = Self {
            egui_ctx: cc.egui_ctx.clone(),
            ..Default::default()
        };
        app.ide = ide::Settings::load(&app.ide_path);
        // 恢复上次保存的界面设置：主题、语言、自动刷新与上次打开的仓库
        app.theme_mode = if app.ide.dark_theme { ThemeMode::Dark } else { ThemeMode::Light };
        theme::apply(&cc.egui_ctx, app.theme_mode);
        crate::i18n::set_lang(crate::i18n::lang_from_code(app.ide.language.as_deref()));
        app.auto_refresh = app.ide.auto_refresh;
        if let Some(repo) = app.ide.last_repo.clone() {
            app.open_dir_input = repo;
        }
        // 默认打开当前工作目录（或上次打开的仓库）；不是 git 仓库就静默失败
        let p = app.open_dir_input.clone();
        if let Ok(git) = Git::open(Path::new(&p)) {
            app.git = Some(git);
            app.start_watcher();
            app.refresh();
        }
        app
    }

    /// 把当前界面设置同步到设置结构并写回磁盘；写盘失败只记日志，不打断操作。
    fn persist_settings(&mut self) {
        self.ide.dark_theme = self.theme_mode.is_dark();
        self.ide.language = Some(crate::i18n::lang_code(crate::i18n::lang()).to_owned());
        self.ide.auto_refresh = self.auto_refresh;
        if self.git.is_some() {
            self.ide.last_repo = Some(self.open_dir_input.clone());
        }
        if let Err(e) = self.ide.save(&self.ide_path) {
            self.log_error(e);
        }
    }

    fn start_watcher(&mut self) {
        self.watcher = None;
        self.events_rx = None;
        self.pending_change = None;
        if !self.auto_refresh {
            return;
        }
        let Some(git) = &self.git else { return };
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let ctx = self.egui_ctx.clone();
        let watcher = notify::recommended_watcher(
            move |res: Result<notify::Event, notify::Error>| {
                if let Ok(event) = res {
                    // 忽略 .git 内部变化：自己执行的 git 命令会改 index，不忽略会造成刷新死循环；
                    // 同时跳过常见构建/依赖目录（被 .gitignore 忽略、与仓库状态无关），
                    // 否则 cargo build 等在后台写 target/ 会持续触发刷新。
                    let relevant = event.paths.iter().any(|p| {
                        !p.components().any(|c| is_ignored_dir_component(c.as_os_str()))
                    });
                    if relevant {
                        let _ = tx.send(());
                        ctx.request_repaint();
                    }
                }
            },
        );
        match watcher {
            Ok(mut w) => match w.watch(&git.root, notify::RecursiveMode::Recursive) {
                Ok(()) => {
                    self.watcher = Some(w);
                    self.events_rx = Some(rx);
                }
                Err(e) => self.log_error(tr!(FileWatchFailed, e)),
            },
            Err(e) => self.log_error(tr!(FileWatchFailed, e)),
        }
    }

    /// 防抖：事件停止 400ms 后才刷新
    fn poll_fs_events(&mut self) {
        let Some(rx) = &self.events_rx else { return };
        let mut got = false;
        while rx.try_recv().is_ok() {
            got = true;
        }
        if got {
            self.pending_change = Some(Instant::now());
        }
        if let Some(t) = self.pending_change {
            let wait = Duration::from_millis(400);
            let elapsed = t.elapsed();
            if elapsed >= wait {
                self.pending_change = None;
                self.refresh();
            } else {
                self.egui_ctx.request_repaint_after(wait - elapsed);
            }
        }
    }

    fn open_repo(&mut self, path: &str) {
        match Git::open(Path::new(path)) {
            Ok(git) => {
                // 切换仓库：丢弃旧仓库还在进行的刷新结果，并让新刷新排在后面
                self.refresh_seq = self.refresh_seq.wrapping_add(1);
                self.refresh_rx = None;
                self.refresh_pending = false;
                // 清掉旧仓库的界面数据，避免后台刷新完成前显示另一个仓库的文件与提交
                self.status.clear();
                self.conflicts.clear();
                self.commits.clear();
                self.log_view.clear();
                self.log_graph.clear();
                self.branches.clear();
                self.remote_branches.clear();
                self.current_branch.clear();
                self.file_tree.clear();
                self.tree_paths.clear();
                self.git = Some(git);
                self.open_dir_input = path.to_string();
                self.view = View::Log;
                self.checked.clear();
                self.confirm_reset = None;
                self.confirm_discard_file = None;
                self.blame_rx = None;
                self.amend_mode = false;
                self.merge_dialog = None;
                self.rebase_dialog = None;
                self.tag_dialog = None;
                self.stash_open = false;
                self.stash_list.clear();
                self.start_watcher();
                self.refresh();
                self.persist_settings();
            }
            Err(e) => self.log_error(tr!(OpenRepoFailed, e)),
        }
    }

    /// 发起一次刷新：把全部 git 查询放到后台线程执行，结果回到主线程后再写回 `App`。
    /// 刷新进行中再次请求时只记一个待办标记，当前刷新结束后补跑最新状态，
    /// 并用请求序号丢弃旧结果（例如切换仓库后旧仓库的延迟结果）。
    fn refresh(&mut self) {
        let Some(git) = self.git.clone() else { return };
        if self.refresh_rx.is_some() {
            self.refresh_pending = true;
            return;
        }
        self.refresh_seq = self.refresh_seq.wrapping_add(1);
        let seq = self.refresh_seq;
        let revs = self.branch_filter_revs();
        // 视图需要的信息在主线程先取出来传给后台，避免后台线程访问界面状态
        let branch_view = match &self.view {
            View::Compare { base: DiffBase::Branch { name, .. }, .. } => Some(name.clone()),
            _ => None,
        };
        let conflict_path = match &self.view {
            View::Conflict { selected: Some(p), .. } => Some(p.clone()),
            _ => None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let revs_for_filter = revs.clone();
        std::thread::spawn(move || {
            let status = git.status();
            let commits = if revs.is_empty() {
                git.log_all_branches(0, LOG_PAGE_SIZE)
            } else {
                git.log_for_refs(&revs, 0, LOG_PAGE_SIZE)
            };
            let branches = git.branches();
            let remote_branches = git.remote_branches().unwrap_or_default();
            let remotes = git.remotes().unwrap_or_default();
            let op_in_progress = git.op_in_progress();
            let ls_files = git.ls_files().unwrap_or_default();
            let branch_files = branch_view.as_deref().map(|name| git.branch_files(name));
            let conflict_content = conflict_path.as_deref().map(|p| git.conflict_content(p).unwrap_or_default());
            let filter_meta = git.filter_meta(&revs_for_filter).unwrap_or_default();
            let stash_list = git.stash_list().unwrap_or_default();
            let _ = tx.send(RefreshSnapshot {
                status,
                commits,
                branches,
                remote_branches,
                remotes,
                op_in_progress,
                ls_files,
                branch_files,
                conflict_content,
                filter_meta,
                stash_list,
            });
        });
        self.refresh_rx = Some((seq, rx));
        self.egui_ctx.request_repaint();
    }

    /// 轮询后台刷新结果；未完成时请求稍后重绘。
    fn poll_refresh(&mut self) {
        let Some((seq, rx)) = &self.refresh_rx else { return };
        let seq = *seq;
        match rx.try_recv() {
            Ok(snapshot) => {
                self.refresh_rx = None;
                if seq == self.refresh_seq {
                    self.apply_refresh(snapshot);
                }
                if self.refresh_pending {
                    self.refresh_pending = false;
                    self.refresh();
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.egui_ctx.request_repaint_after(Duration::from_millis(30));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.refresh_rx = None;
                if self.refresh_pending {
                    self.refresh_pending = false;
                    self.refresh();
                }
            }
        }
    }

    /// 把后台采集到的快照写回界面状态（只在主线程调用）。
    fn apply_refresh(&mut self, snapshot: RefreshSnapshot) {
        let mut errors: Vec<String> = Vec::new();
        match snapshot.status {
            Ok(s) => {
                let paths: HashSet<&String> = s.iter().map(|e| &e.path).collect();
                self.checked.retain(|p| paths.contains(p));
                self.status = s;
                // 冲突文件直接从 status 结果推导，省掉再次启动 `git status` 的子进程
                self.conflicts = self
                    .status
                    .iter()
                    .filter(|e| e.index == 'U' || e.worktree == 'U')
                    .map(|e| e.path.clone())
                    .collect();
            }
            Err(e) => errors.push(tr!(StatusFailed, e)),
        }
        match snapshot.commits {
            Ok(c) => {
                self.log_loaded = c.len();
                self.log_list.has_more = c.len() >= LOG_PAGE_SIZE;
                self.commits = c;
            }
            Err(e) => errors.push(tr!(LogFailedNoCommit, e)),
        }
        if let Ok((b, cur)) = snapshot.branches {
            self.branches = b;
            self.current_branch = cur;
        }
        self.remote_branches = snapshot.remote_branches;
        self.remotes = snapshot.remotes;
        self.op_in_progress = snapshot.op_in_progress;
        self.filter_authors = snapshot.filter_meta.0;
        self.filter_files = snapshot.filter_meta.1;
        self.stash_list = snapshot.stash_list;
        // 文件树 = 跟踪文件 + 未跟踪文件
        let mut files = snapshot.ls_files;
        for e in &self.status {
            if !files.contains(&e.path) {
                files.push(e.path.clone());
            }
        }
        files.sort();
        files.dedup();
        self.file_tree = build_tree(&files);
        self.tree_paths = files;

        // 有未解决的冲突且不在解决界面里 → 弹出冲突列表弹窗
        if !self.conflicts.is_empty() && !matches!(self.view, View::Conflict { .. }) {
            self.conflict_dialog = true;
            if self
                .dialog_selected
                .as_ref()
                .is_none_or(|p| !self.conflicts.contains(p))
            {
                self.dialog_selected = self.conflicts.first().cloned();
            }
        }
        if self.conflicts.is_empty() && self.op_in_progress.is_none() {
            self.conflict_dialog = false;
        }

        // 刷新当前视图里可能过期的内容
        let blame_refresh = match &self.view {
            View::Blame { path, .. } => self.git.as_ref().map(|g| g.blame(path, None)),
            _ => None,
        };
        match &mut self.view {
            View::WorkDiff { .. } => self.diff.invalidate(),
            View::Compare { base: DiffBase::Branch { hash, .. }, files, selected, .. } => {
                self.diff.invalidate();
                match snapshot.branch_files {
                    Some(Ok((rev, changed))) => {
                        *hash = rev;
                        *selected = files
                            .get(*selected)
                            .and_then(|old| changed.iter().position(|f| f.path == old.path))
                            .unwrap_or(0);
                        *files = changed;
                    }
                    Some(Err(e)) => {
                        errors.push(tr!(DiffFailed, e));
                        self.view = View::Log;
                    }
                    None => {}
                }
            }
            View::Compare { base: DiffBase::Commit(_) | DiffBase::Between { .. }, .. } => {}
            View::Conflict { selected, content, merge, choices, expected } => {
                // 重新加载当前冲突文件的三方内容；文件已解决则清空选择
                let still_conflicted = selected.as_ref().is_some_and(|s| self.conflicts.contains(s));
                if !still_conflicted {
                    *selected = None;
                    *content = ConflictContent::default();
                    *merge = None;
                    choices.clear();
                    expected.clear();
                } else if let Some(c) = snapshot.conflict_content {
                    *content = c;
                    // 逐块合并数据随刷新重读（文件可能已被外部修改或解决）
                    match selected.as_deref().and_then(|p| self.git.as_ref().map(|g| (g, p))) {
                        Some((git, p)) => reload_conflict_merge(git, p, merge, choices, expected),
                        None => {
                            *merge = None;
                            choices.clear();
                            expected.clear();
                        }
                    }
                }
            }
            View::Blame { lines, error, .. } => {
                // 工作区文件变化后重新读取逐行提交信息（结果在进入 match 前已取好）
                if let Some(res) = blame_refresh {
                    match res {
                        Ok(l) => {
                            *lines = Some(l);
                            *error = None;
                        }
                        Err(e) => *error = Some(e),
                    }
                }
            }
            View::Log => {}
        }
        for e in errors {
            self.log_error(e);
        }
        // 操作后如果冲突已清空且操作已结束，退出冲突视图（原来是直接检查，现在等新状态到达）
        if self.exit_conflict_after_refresh {
            self.exit_conflict_after_refresh = false;
            if matches!(self.view, View::Conflict { .. })
                && self.conflicts.is_empty()
                && self.op_in_progress.is_none()
            {
                self.view = View::Log;
            }
        }
        self.rebuild_filter_opts();
        self.apply_log_filter();
    }

    /// 按当前搜索 + 用户/路径/日期筛选条件重算可见提交列表与对应的分支路线图
    fn apply_log_filter(&mut self) {
        // 1) 用户/路径/日期筛选（与搜索为 AND 关系）
        let candidates = self.log_filters.apply(&self.commits);
        // 2) 搜索框（文本 / 哈希 / 正则）
        let indices = match self.log_search.filter_indices(&self.commits, &candidates) {
            Ok(indices) => {
                self.log_search_error = None;
                indices
            }
            Err(e) => {
                // 非法正则：保留筛选后的列表，仅显示错误提示
                self.log_search_error = Some(e);
                candidates
            }
        };
        let visible: Vec<&Commit> = indices.iter().map(|&i| &self.commits[i]).collect();
        self.log_graph = crate::graph::compute_graph_filtered(&visible);
        self.log_view = indices;
    }

    /// 分支筛选的 Git revision 列表：空集表示默认范围（所有分支 + HEAD）
    fn branch_filter_revs(&self) -> Vec<String> {
        let mut revs: Vec<String> = self.log_branch_filter.iter().cloned().collect();
        revs.sort();
        revs
    }

    /// 滚动到底部时继续加载下一页
    fn load_more_log(&mut self) {
        if !self.log_list.has_more {
            return;
        }
        let Some(git) = self.git.clone() else { return };
        let revs = self.branch_filter_revs();
        let skip = self.log_loaded;
        let res = if revs.is_empty() {
            git.log_all_branches(skip, LOG_PAGE_SIZE)
        } else {
            git.log_for_refs(&revs, skip, LOG_PAGE_SIZE)
        };
        match res {
            Ok(c) => {
                let n = c.len();
                self.log_loaded += n;
                self.log_list.has_more = n >= LOG_PAGE_SIZE;
                self.commits.extend(c);
                self.rebuild_filter_opts();
                self.apply_log_filter();
            }
            Err(e) => {
                self.log_list.has_more = false;
                self.log_error(tr!(LoadMoreLogFailed, e));
            }
        }
    }

    /// 刷新筛选下拉的选项，并丢弃已不存在的筛选条件
    fn rebuild_filter_opts(&mut self) {
        self.filter_opts.refresh(
            &self.commits,
            &self.current_branch,
            &self.branches,
            &self.remote_branches,
            Some(&self.filter_authors),
            Some(&self.filter_files),
        );
        // 丢掉已不存在的选项，避免界面上看不到的筛选条件继续生效
        let opts = &self.filter_opts;
        let head_ok = opts.head_branch.is_some();
        self.log_branch_filter.retain(|b| {
            (b == "HEAD" && head_ok)
                || opts.local_branches.contains(b)
                || opts.remote_branches.contains(b)
        });
        self.log_filters.authors.retain(|a| opts.authors.contains(a));
        self.log_filters.paths.retain(|p| opts.paths.contains(p));
    }

    /// 选中某个冲突文件，进入冲突解决界面
    fn open_conflict_file(&mut self, path: String) {
        let Some(git) = &self.git else { return };
        let content = git.conflict_content(&path).unwrap_or_default();
        let mut merge = None;
        let mut choices = Vec::new();
        let mut expected = String::new();
        reload_conflict_merge(git, &path, &mut merge, &mut choices, &mut expected);
        self.view = View::Conflict {
            selected: Some(path),
            content,
            merge,
            choices,
            expected,
        };
        self.conflict_dialog = false;
    }

    fn load_work_diff(&mut self, path: String, tree: bool) {
        self.view = View::WorkDiff { path, staged: false, tree };
    }

    fn open_commit(&mut self, hash: &str) {
        let Some(git) = &self.git else { return };
        match git.commit_info(hash).and_then(|info| {
            let files = git.commit_files(&info)?;
            Ok((info, files))
        }) {
            Ok((info, files)) => self.view = View::Compare {
                base: DiffBase::Commit(info), files, selected: 0,
            },
            Err(e) => self.log_error(tr!(CommitDetailFailed, e)),
        }
    }

    fn open_branch_diff(&mut self, name: &str) {
        let Some(git) = &self.git else { return };
        match git.branch_files(name) {
            Ok((hash, files)) => self.view = View::Compare {
                base: DiffBase::Branch { name: name.to_owned(), hash }, files, selected: 0,
            },
            Err(e) => self.log_error(tr!(DiffFailed, e)),
        }
    }

    /// 打开「比较两个版本」对话框，候选列表来自当前仓库的分支、标签与最近提交。
    /// 打开比较对话框。`initial` 预填版本 A（从日志行进入时为该提交）；
    /// `file` 非空时只比较这个文件（从差异查看器的「比较该文件的任意版本…」进入）。
    fn open_compare_dialog(&mut self, initial: Option<&str>, file: Option<String>) {
        let Some(git) = &self.git else { return };
        let local = self.branches.clone();
        let remote = self.remote_branches.clone();
        let tags = git.tags().map(|t| t.into_iter().map(|(n, _)| n).collect()).unwrap_or_default();
        let commits = self
            .commits
            .iter()
            .take(30)
            .map(|c| (c.short.clone(), c.subject.clone()))
            .collect();
        let mut dialog = CompareDialog {
            a: String::new(),
            b: if self.current_branch.is_empty() { "HEAD".to_owned() } else { self.current_branch.clone() },
            file,
            error: None,
            local,
            remote,
            tags,
            commits,
        };
        if let Some(rev) = initial {
            // 从日志行进入时，通常想和当前分支比较
            dialog.a = rev.to_owned();
        }
        self.compare_dialog = Some(dialog);
    }

    /// 解析对话框中的两个版本；成功时切换为两版本比较视图。
    fn submit_compare(&mut self) {
        let Some(dialog) = &mut self.compare_dialog else { return };
        let Some(git) = &self.git else { return };
        let err = |text: &str| match git.resolve_commit(text.trim()) {
            Ok(_) => None,
            Err(e) => Some(tr!(CompareResolveFailed, text.trim(), e)),
        };
        let (a_hash, b_hash) = match (git.resolve_commit(dialog.a.trim()), git.resolve_commit(dialog.b.trim())) {
            (Ok(a), Ok(b)) => (a, b),
            _ => {
                dialog.error = Some(
                    err(&dialog.a)
                        .or_else(|| err(&dialog.b))
                        .unwrap_or_else(|| t!(CompareNeedTwo).to_owned()),
                );
                return;
            }
        };
        let a = DiffRev { name: dialog.a.trim().to_owned(), hash: a_hash };
        let b = DiffRev { name: dialog.b.trim().to_owned(), hash: b_hash };
        let file = dialog.file.clone();
        self.compare_dialog = None;
        self.open_between(a, b, file);
    }

    /// 打开任意两个版本之间的比较视图；`file` 为 Some 时只比较该文件。
    fn open_between(&mut self, a: DiffRev, b: DiffRev, file: Option<String>) {
        let Some(git) = &self.git else { return };
        if let Some(path) = file {
            let status = if a.hash == b.hash { None } else { git.diff_file(&a.hash, &b.hash, &path).ok().flatten() };
            let files = match status {
                Some(f) => vec![f],
                // 内容相同（或两边都不存在）：单文件视图用 'M' 表示「不变」，两侧内容相同
                None => {
                    if !git.file_exists(&a.hash, &path) && !git.file_exists(&b.hash, &path) {
                        Vec::new()
                    } else {
                        vec![CommitFile { path: path.clone(), old_path: None, status: 'M' }]
                    }
                }
            };
            self.view = View::Compare { base: DiffBase::Between { a, b, file: Some(path) }, files, selected: 0 };
            return;
        }
        if a.hash == b.hash {
            // 完全相同的提交没有差异，仍显示空列表，便于用户确认结果
            self.view = View::Compare { base: DiffBase::Between { a, b, file: None }, files: Vec::new(), selected: 0 };
            return;
        }
        match git.diff_files(&a.hash, &b.hash) {
            Ok(files) => self.view = View::Compare { base: DiffBase::Between { a, b, file: None }, files, selected: 0 },
            Err(e) => self.log_error(tr!(CompareDiffFailed, a.name, b.name, e)),
        }
    }

    /// 执行差异块写入请求。`Discard` 会丢失工作区内容，需先确认。
    fn apply_hunk_request(&mut self, action: BlockAction, request: HunkRequest) {
        if action == BlockAction::Discard && self.confirm_discard.is_none() {
            self.confirm_discard = Some((request.selected.len(), request));
            return;
        }
        self.commit_hunk_request(action, &request);
    }

    fn commit_hunk_request(&mut self, action: BlockAction, request: &HunkRequest) {
        let Some(git) = &self.git else { return };
        match apply_hunks(git, request) {
            Ok(()) => {
                let count = request.selected.len();
                let message = match action {
                    BlockAction::Stage => tr!(HunkStaged, count),
                    BlockAction::Unstage => tr!(HunkUnstaged, count),
                    BlockAction::Discard => tr!(HunkDiscarded, count),
                };
                self.log_info(message);
            }
            Err(e @ HunkError::Stale) => {
                self.log_error(e.message());
            }
            Err(e) => {
                self.log_error(tr!(OperationFailed, e.message()));
            }
        }
        // 无论成功还是版本已过期，都重新读取状态与当前差异视图。
        self.refresh();
    }

    /// 更改列表的逐文件操作：暂存、取消暂存、丢弃修改、删除未跟踪文件。
    fn change_list_action(&mut self, action: ChangeAction, path: &str) {
        let Some(git) = &self.git else { return };
        let entry = self.status.iter().find(|e| e.path == path).cloned();
        match action {
            ChangeAction::Stage => {
                match git.stage(&[path.to_string()]) {
                    Ok(()) => {
                        self.log_info(tr!(ChangeStaged, path));
                        self.refresh();
                    }
                    Err(e) => self.log_error(tr!(OperationFailed, e)),
                }
            }
            ChangeAction::Unstage => {
                let old = entry.as_ref().and_then(|e| e.old_path.as_deref());
                match git.unstage(path, old) {
                    Ok(()) => {
                        self.log_info(tr!(ChangeUnstaged, path));
                        self.refresh();
                    }
                    Err(e) => self.log_error(tr!(OperationFailed, e)),
                }
            }
            ChangeAction::Discard => {
                // 丢弃 / 删除不可撤销：先弹出确认框，由确认框回调 commit_change_list_action。
                self.confirm_discard_file = Some((false, path.to_string()));
            }
            ChangeAction::DeleteUntracked => {
                self.confirm_discard_file = Some((true, path.to_string()));
            }
        }
    }

    /// 确认后执行丢弃修改 / 删除未跟踪文件。
    fn commit_change_list_action(&mut self, delete_untracked: bool, path: &str) {
        let Some(git) = &self.git else { return };
        let untracked = self
            .status
            .iter()
            .find(|e| e.path == path)
            .is_some_and(|e| e.index == '?' && e.worktree == '?');
        let result = if delete_untracked || untracked {
            git.remove_untracked(path)
        } else {
            git.discard_worktree(path, false)
        };
        match result {
            Ok(()) => {
                if delete_untracked {
                    self.log_info(tr!(ChangeDeleted, path));
                } else {
                    self.log_info(tr!(ChangeDiscarded, path));
                }
            }
            Err(e) => self.log_error(tr!(OperationFailed, e)),
        }
        self.refresh();
    }

    fn do_commit(&mut self) {
        let message = self.commit_msg.trim().to_string();
        let paths: Vec<String> = self.checked.iter().cloned().collect();
        let Some(git) = &self.git else { return };
        if self.amend_mode {
            // amend：勾选了文件时只并入勾选路径；未勾选时把暂存区全部内容并入。
            // 提交说明留空表示保留原提交说明。
            let res = if paths.is_empty() {
                git.commit_amend(None, None)
            } else {
                git.commit_amend(Some(&message), Some(&paths))
            };
            match res {
                Ok(()) => {
                    self.commit_msg.clear();
                    self.checked.clear();
                    self.amend_mode = false;
                    self.log_info(t!(AmendDone));
                    self.refresh();
                }
                Err(e) => self.log_error(tr!(AmendFailed, e)),
            }
            return;
        }
        if message.is_empty() {
            self.log_error(t!(CommitMsgEmpty));
            return;
        }
        if paths.is_empty() {
            self.log_error(t!(NoFilesChecked));
            return;
        }
        match git.commit(&message, &paths) {
            Ok(()) => {
                self.commit_msg.clear();
                self.checked.clear();
                self.log_info(t!(CommitSuccess));
                self.refresh();
            }
            Err(e) => self.log_error(tr!(CommitFailed, e)),
        }
    }

    /// 逐块三方合并：把当前冲突文件按块选择写回工作区；全部块选完时暂存该文件。
    fn apply_conflict_merge(&mut self) {
        let Some(git) = self.git.clone() else { return };
        let View::Conflict { selected: Some(path), choices, expected, .. } = &self.view else {
            return;
        };
        let path = path.clone();
        let choices = choices.clone();
        let expected = expected.clone();
        if choices.iter().all(Option::is_none) {
            self.log_error(t!(ConflictNoChoice));
            return;
        }
        match apply_conflict_choices(&git, &path, &expected, &choices) {
            Ok(true) => {
                self.log_info(tr!(ConflictAppliedAll, path));
                // 文件已解决：刷新后冲突列表会移除它，返回日志视图
                self.view = View::Log;
                self.refresh();
            }
            Ok(false) => {
                let pending = choices.iter().filter(|c| c.is_none()).count();
                self.log_info(tr!(ConflictAppliedPartial, pending));
                self.refresh();
            }
            Err(e @ HunkError::Stale) => {
                self.log_error(e.message());
                self.view = View::Log;
                self.refresh();
            }
            Err(e) => self.log_error(tr!(ConflictApplyFailed, e.message())),
        }
    }

    /// 执行一个 git 操作；失败时也刷新（比如合并因冲突失败，需要展示冲突界面）
    fn git_op(&mut self, ok_msg: &str, f: impl FnOnce(&Git) -> Result<(), String>) {
        let Some(git) = &self.git else { return };
        match f(git) {
            Ok(()) => {
                self.log_info(ok_msg);
            }
            Err(e) => self.log_error(tr!(OperationFailed, e)),
        }
        // 刷新在后台执行，结果回来后由 `apply_refresh` 判断是否退出冲突视图。
        self.exit_conflict_after_refresh = true;
        self.refresh();
    }

    fn resolve_conflict(&mut self, choice: ResolveChoice) {
        let Some(git) = &self.git else { return };
        let View::Conflict { selected: Some(p), .. } = &self.view else {
            return;
        };
        let p = p.clone();
        match git.resolve_conflict(&p, choice) {
            Ok(()) => {
                self.log_info(tr!(ConflictResolved, p));
                // 解决完成返回冲突列表弹窗
                self.view = View::Log;
                self.conflict_dialog = true;
                self.dialog_selected = None;
                self.refresh();
            }
            Err(e) => self.log_error(tr!(ResolveConflictFailed, e)),
        }
    }

    // ── P2：合并 / 变基 / 标签 / 暂存 / blame ──

    /// 打开「合并到当前分支」对话框
    fn open_merge_dialog(&mut self, target: &str, label: Option<&str>) {
        if self.current_branch.is_empty() {
            self.log_error(t!(OperationFailed));
            return;
        }
        self.merge_dialog = Some(MergeDialog {
            target: target.to_string(),
            target_label: label.unwrap_or(target).to_string(),
            mode: MergeMode::Default,
        });
    }

    /// 打开「变基到目标分支」对话框
    fn open_rebase_dialog(&mut self, target: &str) {
        if self.current_branch.is_empty() {
            self.log_error(t!(OperationFailed));
            return;
        }
        self.rebase_dialog = Some(RebaseDialog {
            target: target.to_string(),
        });
    }

    /// 打开「创建标签」对话框
    fn open_tag_dialog(&mut self, target: &str, label: Option<&str>) {
        self.tag_dialog = Some(TagDialog {
            name: String::new(),
            message: String::new(),
            target: target.to_string(),
            target_label: label.unwrap_or(target).to_string(),
            error: None,
        });
    }

    /// 标签列表（名称 + 指向的提交哈希）
    fn tags(&self) -> Vec<(String, String)> {
        self.git.as_ref().and_then(|g| g.tags().ok()).unwrap_or_default()
    }

    /// 打开 blame 视图：在后台读取逐行提交信息，避免大文件阻塞界面
    fn open_blame(&mut self, path: String) {
        let Some(git) = self.git.clone() else { return };
        self.view = View::Blame {
            path: path.clone(),
            lines: None,
            error: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let p = path.clone();
        std::thread::spawn(move || {
            let res = git.blame(&p, None);
            let _ = tx.send(res);
            // 主线程在 poll_blame 中轮询
        });
        self.blame_rx = Some(rx);
        self.egui_ctx.request_repaint();
    }

    /// 轮询 blame 后台结果
    fn poll_blame(&mut self) {
        let Some(rx) = &self.blame_rx else { return };
        match rx.try_recv() {
            Ok(res) => {
                self.blame_rx = None;
                if let View::Blame { lines, error, .. } = &mut self.view {
                    match res {
                        Ok(l) => {
                            *lines = Some(l);
                            *error = None;
                        }
                        Err(e) => *error = Some(e),
                    }
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.egui_ctx.request_repaint_after(Duration::from_millis(50));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.blame_rx = None;
            }
        }
    }

    /// 执行合并（失败时保留冲突状态并刷新，让冲突解决界面出现）
    fn do_merge(&mut self, target: String, mode: MergeMode) {
        let Some(git) = &self.git else { return };
        let current = self.current_branch.clone();
        match git.merge_with(&target, mode) {
            Ok(_) => self.log_info(tr!(MergeDone, target)),
            Err(e) => self.log_error(tr!(MergeFailed, e)),
        }
        let _ = current;
        self.exit_conflict_after_refresh = true;
        self.refresh();
    }

    /// 执行变基（冲突时进入 rebase 状态，由冲突解决界面继续/中止/跳过）
    fn do_rebase(&mut self, target: String) {
        let Some(git) = &self.git else { return };
        let current = self.current_branch.clone();
        match git.rebase(&target) {
            Ok(_) => self.log_info(tr!(RebaseDone, current, target)),
            Err(e) => self.log_error(tr!(RebaseFailed, e)),
        }
        self.exit_conflict_after_refresh = true;
        self.refresh();
    }

    /// 刷新 stash 列表（stash 操作后立即更新窗口内容）
    fn reload_stash_list(&mut self) {
        if let Some(git) = &self.git {
            self.stash_list = git.stash_list().unwrap_or_default();
        }
    }

    fn stash_push(&mut self) {
        let Some(git) = &self.git else { return };
        let msg = self.stash_message.trim().to_string();
        let include = self.stash_include_untracked;
        match git.stash_push((!msg.is_empty()).then_some(msg.as_str()), include) {
            Ok(()) => {
                self.stash_message.clear();
                self.log_info(t!(StashPushed));
                self.reload_stash_list();
                self.refresh();
            }
            Err(e) => self.log_error(tr!(StashPushFailed, e)),
        }
    }

    fn stash_apply_or_pop(&mut self, index: usize, pop: bool) {
        let Some(git) = &self.git else { return };
        let res = if pop { git.stash_pop(index) } else { git.stash_apply(index) };
        match res {
            Ok(()) => {
                let name = format!("stash@{{{index}}}");
                if pop {
                    self.log_info(tr!(StashPopped, name));
                } else {
                    self.log_info(tr!(StashApplied, name));
                }
                self.reload_stash_list();
                self.refresh();
            }
            Err(e) => {
                if pop {
                    self.log_error(tr!(StashPopFailed, e));
                } else {
                    self.log_error(tr!(StashApplyFailed, e));
                }
            }
        }
    }

    fn stash_drop(&mut self, index: usize) {
        let Some(git) = &self.git else { return };
        match git.stash_drop(index) {
            Ok(()) => {
                self.log_info(tr!(StashDropped, format!("stash@{{{index}}}")));
                self.reload_stash_list();
                self.refresh();
            }
            Err(e) => self.log_error(tr!(OperationFailed, e)),
        }
    }
}

/// 重新读取冲突文件并解析冲突标记；冲突块数量未变时保留原有选择，否则清空。
fn reload_conflict_merge(
    git: &Git,
    path: &str,
    merge: &mut Option<ConflictMerge>,
    choices: &mut Vec<Option<ConflictChoice>>,
    expected: &mut String,
) {
    let raw = git.read_worktree(path).ok().and_then(|b| String::from_utf8(b).ok());
    let parsed = raw.as_deref().and_then(crate::git::parse_conflicts);
    match parsed {
        Some(m) => {
            let old_count = choices.len();
            let count = m.block_count();
            if old_count != count {
                choices.clear();
                choices.resize(count, None);
            }
            *expected = m.raw.clone();
            *merge = Some(m);
        }
        None => {
            *merge = None;
            choices.clear();
            expected.clear();
        }
    }
}

/// 提交日志顶部工具栏：左侧搜索框（含正则 / 区分大小写开关），右侧刷新与列表控制图标。
/// 返回 true 表示需要重新加载仓库数据。
fn log_toolbar(ui: &mut egui::Ui, app: &mut App, pal: &Palette) -> bool {
    let mut should_refresh = false;
    let mut filter_changed = false;
    let mut branch_changed = false;
    let prev_query = app.log_search.query.clone();
    let prev_regex = app.log_search.regex;
    let prev_case = app.log_search.case_sensitive;

    ui.horizontal(|ui| {
        // ── 搜索框 ──
        let icon_size = 16.0;
        let search = egui::TextEdit::singleline(&mut app.log_search.query)
            .hint_text(t!(SearchHint))
            .desired_width(200.0)
            // 右侧留出清除按钮的位置，按钮叠在输入框内部，不占用工具栏宽度
            .margin(egui::Margin {
                left: 4,
                right: 22,
                top: 4,
                bottom: 4,
            })
            .prefix(icon_text(icon::SEARCH, pal.muted).size(icon_size));
        let resp = ui.add(search);
        if resp.changed() {
            filter_changed = true;
        }
        // 有内容时在输入框内部右端叠加一个清除按钮（后绘制，因此盖在输入框之上并优先响应点击）
        if !app.log_search.query.is_empty() {
            let center = egui::pos2(resp.rect.right() - 12.0, resp.rect.center().y);
            let clear_rect = egui::Rect::from_center_size(center, egui::vec2(16.0, 16.0));
            let clear_resp =
                ui.interact(clear_rect, resp.id.with("clear"), egui::Sense::click());
            let hovered = clear_resp.hovered();
            ui.painter().circle_filled(
                center,
                7.0,
                if hovered {
                    pal.muted.gamma_multiply(0.30)
                } else {
                    egui::Color32::TRANSPARENT
                },
            );
            let fg = if hovered { pal.text } else { pal.muted };
            ui.painter().text(
                center,
                egui::Align2::CENTER_CENTER,
                icon::X,
                egui::FontId::new(11.0, egui::FontFamily::Name("phosphor".into())),
                fg,
            );
            if clear_resp.on_hover_text(t!(ClearSearch)).clicked() {
                app.log_search.query.clear();
                filter_changed = true;
            }
        }

        ui.add_space(2.0);
        // 正则开关（.*）
        let regex_btn = egui::Button::selectable(
            app.log_search.regex,
            egui::RichText::new(".*").monospace().strong().color(if app.log_search.regex {
                pal.accent_blue
            } else {
                pal.muted
            }),
        )
        .min_size(egui::vec2(24.0, 22.0))
        .corner_radius(4);
        if ui
            .add(regex_btn)
            .on_hover_text(t!(RegexMatch))
            .clicked()
        {
            app.log_search.regex = !app.log_search.regex;
            filter_changed = true;
        }
        // 区分大小写开关（Cc）
        let case_btn = egui::Button::selectable(
            app.log_search.case_sensitive,
            egui::RichText::new("Cc").strong().color(if app.log_search.case_sensitive {
                pal.accent_blue
            } else {
                pal.muted
            }),
        )
        .min_size(egui::vec2(26.0, 22.0))
        .corner_radius(4);
        if ui
            .add(case_btn)
            .on_hover_text(t!(CaseSensitive))
            .clicked()
        {
            app.log_search.case_sensitive = !app.log_search.case_sensitive;
            filter_changed = true;
        }

        ui.add_space(4.0);
        ui.separator();

        // ── 分支 / 用户 / 路径 多选筛选 ──
        if branch_filter_button(
            ui,
            app.filter_opts.head_branch.as_deref(),
            &app.filter_opts.local_branches,
            &app.filter_opts.remote_branches,
            &mut app.filter_opts.branch_query,
            &mut app.filter_opts.branch_collapsed,
            &mut app.log_branch_filter,
            &pal,
        ) {
            filter_changed = true;
            branch_changed = true;
        }
        if multi_filter_button(
            ui,
            FilterKind::Author,
            &app.filter_opts.authors,
            &mut app.filter_opts.author_query,
            &mut app.log_filters.authors,
            &pal,
        ) {
            filter_changed = true;
        }
        if date_filter_button(
            ui,
            &mut app.log_filters.date,
            &mut app.filter_opts,
            &pal,
        ) {
            filter_changed = true;
        }
        if multi_filter_button(
            ui,
            FilterKind::Path,
            &app.filter_opts.paths,
            &mut app.filter_opts.path_query,
            &mut app.log_filters.paths,
            &pal,
        ) {
            filter_changed = true;
        }
        let branch_filter_active = !app.log_branch_filter.is_empty();
        if app.log_filters.is_active() || branch_filter_active {
            ui.add_space(4.0);
            if ui
                .add(
                    egui::Button::new(
                        egui::RichText::new(t!(ClearFilters)).small().color(pal.muted),
                    )
                    .frame(false),
                )
                .on_hover_text(t!(ClearFiltersTip))
                .clicked()
            {
                if !app.log_branch_filter.is_empty() {
                    branch_changed = true;
                }
                app.log_filters.clear();
                app.log_branch_filter.clear();
                filter_changed = true;
            }
        }

        // ── 右侧：刷新 + 列表控制（眼睛，占位） ──
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if (app.log_filters.is_active()
                || !app.log_branch_filter.is_empty()
                || !app.log_search.is_empty())
                && app.log_view.len() != app.commits.len()
            {
                ui.label(
                    egui::RichText::new(format!("{}/{}", app.log_view.len(), app.commits.len()))
                        .small()
                        .color(pal.muted),
                )
                .on_hover_text(t!(ShownLoadedTip));
            }
            let eye_resp = ui
                .add(
                    egui::Button::new(icon_text(icon::EYE, pal.muted).size(18.0))
                        .frame(false)
                        .min_size(egui::vec2(26.0, 22.0)),
                )
                .on_hover_text(t!(ListControl));
            log_view::list_control_menu(&eye_resp, &mut app.log_list, &pal);
            if ui
                .add(
                    egui::Button::new(icon_text(icon::REFRESH, pal.text).size(18.0))
                        .frame(false)
                        .min_size(egui::vec2(26.0, 22.0)),
                )
                .on_hover_text(t!(RefreshLog))
                .clicked()
            {
                should_refresh = true;
            }
        });
    });

    if filter_changed
        || prev_query != app.log_search.query
        || prev_regex != app.log_search.regex
        || prev_case != app.log_search.case_sensitive
    {
        if branch_changed {
            // 分支筛选变化后重新从 Git 取所选历史与筛选候选（在 refresh 的后台线程里完成）
            should_refresh = true;
        } else {
            app.apply_log_filter();
        }
    }
    should_refresh
}

/// 多选下拉筛选的种类（分支有独立的分段树弹层）
#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterKind {
    Author,
    Path,
}

impl FilterKind {
    fn title(self) -> &'static str {
        match self {
            FilterKind::Author => t!(FilterAuthor),
            FilterKind::Path => t!(FilterPath),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            FilterKind::Author => icon::FILTER_USER,
            FilterKind::Path => icon::FILTER_PATH,
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            FilterKind::Author => t!(SearchAuthors),
            FilterKind::Path => t!(SearchPaths),
        }
    }

    /// 列表为空时的提示
    fn empty_text(self, listed: usize, total: usize) -> String {
        if total == 0 {
            match self {
                FilterKind::Author => t!(NoAuthors).to_string(),
                FilterKind::Path => t!(NoPaths).to_string(),
            }
        } else {
            tr!(NoMatchingFilter, self.title(), listed)
        }
    }
}

/// 分支筛选按钮：与侧栏「分支」面板同样的分段结构——
/// HEAD（当前分支）、本地（按 '/' 组织成树）、远程（按 '/' 组织成树），每项前带复选框。
fn branch_filter_button(
    ui: &mut egui::Ui,
    head_branch: Option<&str>,
    local: &[String],
    remote: &[String],
    query: &mut String,
    collapsed: &mut HashSet<String>,
    selected: &mut HashSet<String>,
    pal: &Palette,
) -> bool {
    let active = !selected.is_empty();
    let label = if active {
        tr!(BranchCount, selected.len())
    } else {
        t!(Branch).to_string()
    };
    let text_color = if active { pal.accent_blue } else { pal.muted };
    let btn = egui::Button::new(
        egui::RichText::new(format!("{} {}", icon::FILTER_BRANCH, label)).color(text_color),
    )
    .min_size(egui::vec2(0.0, 24.0))
    .corner_radius(4);
    let resp = ui.add(btn).on_hover_text(t!(FilterByBranch));

    let mut changed = false;
    egui::Popup::from_toggle_button_response(&resp)
        .kind(egui::PopupKind::Menu)
        .layout(egui::Layout::top_down_justified(egui::Align::Min))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(280.0)
        .gap(2.0)
        .show(|ui| {
            ui.set_min_width(260.0);
            let search = ui.add(
                egui::TextEdit::singleline(query)
                    .hint_text(t!(SearchBranches))
                    .desired_width(f32::INFINITY),
            );
            if ui.memory(|m| m.focused().is_none()) {
                search.request_focus();
            }
            let q = query.trim().to_lowercase();
            let total = local.len() + remote.len() + usize::from(head_branch.is_some());
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(tr!(SelectedOf, selected.len(), total))
                        .small()
                        .color(pal.muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if active
                        && ui
                            .add(egui::Button::new(t!(Clear)).frame(false).small())
                            .clicked()
                    {
                        selected.clear();
                        changed = true;
                    }
                });
            });
            ui.separator();
            let max_h = (ui.ctx().viewport_rect().height() * 0.5).max(140.0);
            egui::ScrollArea::vertical()
                .id_salt("filter_scroll_branch")
                .max_height(max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    // 1) HEAD（当前分支）
                    if let Some(cur) = head_branch {
                        if q.is_empty() || cur.to_lowercase().contains(&q) {
                            ui.horizontal(|ui| {
                                ui.label(icon_text(icon::GIT_BRANCH, pal.accent_green));
                                ui.label(
                                    egui::RichText::new("HEAD")
                                        .monospace()
                                        .color(pal.muted),
                                );
                                let mut on = selected.contains("HEAD");
                                let cb = ui.add(
                                    egui::Checkbox::new(&mut on, egui::RichText::new(cur).strong()),
                                );
                                if cb.changed() {
                                    if on {
                                        selected.insert("HEAD".to_string());
                                    } else {
                                        selected.remove("HEAD");
                                    }
                                    changed = true;
                                }
                            });
                        }
                    }
                    // 2) 本地分支树
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(tr!(LocalBranches, local.len()))
                            .strong()
                            .color(pal.text),
                    );
                    ui.add_space(2.0);
                    let local_tree = build_branch_tree(local);
                    if local.is_empty() {
                        ui.weak(t!(NoLocalBranches));
                    } else {
                        branch_filter_tree(
                            ui,
                            0,
                            "filter_local",
                            &local_tree,
                            &q,
                            pal,
                            collapsed,
                            selected,
                            &mut changed,
                        );
                    }
                    // 3) 远程分支树
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(tr!(RemoteBranches, remote.len()))
                            .strong()
                            .color(pal.text),
                    );
                    ui.add_space(2.0);
                    let remote_tree = build_branch_tree(remote);
                    if remote.is_empty() {
                        ui.weak(t!(NoRemoteBranches));
                    } else {
                        branch_filter_tree(
                            ui,
                            0,
                            "filter_remote",
                            &remote_tree,
                            &q,
                            pal,
                            collapsed,
                            selected,
                            &mut changed,
                        );
                    }
                });
        });
    changed
}

/// 递归绘制分支筛选树（与侧栏分支树同构，只把叶子换成复选框）
#[allow(clippy::too_many_arguments)]
fn branch_filter_tree(
    ui: &mut egui::Ui,
    depth: usize,
    key_prefix: &str,
    nodes: &[BranchTree],
    q: &str,
    pal: &Palette,
    collapsed: &mut HashSet<String>,
    selected: &mut HashSet<String>,
    changed: &mut bool,
) {
    for node in nodes {
        let has_children = !node.children.is_empty();
        let key = format!("{key_prefix}:{}", node.path);
        let auto_open = !q.is_empty();
        let mut toggled = false;
        if let Some(b) = &node.branch {
            // 分支节点：叶子直接显示；同时有子节点的（feat/dev 与 feat/dev/v1 共存）还要在左侧提供折叠箭头。
            // 搜索时自身或任一后代匹配就显示，子节点由递归按同一搜索词过滤。
            let self_matches = q.is_empty() || b.to_lowercase().contains(q);
            let descendant_matches = !q.is_empty() && has_children && branch_tree_matches(node, q);
            if !self_matches && !descendant_matches {
                continue;
            }
            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 12.0);
                if has_children {
                    let is_collapsed = collapsed.contains(&key);
                    let arrow = if is_collapsed && !auto_open {
                        icon::CARET_RIGHT
                    } else {
                        icon::CARET_DOWN
                    };
                    if ui
                        .add(egui::Label::new(icon_text(arrow, pal.muted)).sense(egui::Sense::click()))
                        .clicked()
                    {
                        toggled = true;
                    }
                }
                ui.label(icon_text(icon::GIT_BRANCH, pal.muted));
                let mut on = selected.contains(b);
                let cb = ui.add(egui::Checkbox::new(
                    &mut on,
                    egui::RichText::new(&node.name).monospace(),
                ));
                if cb.changed() {
                    if on {
                        selected.insert(b.clone());
                    } else {
                        selected.remove(b);
                    }
                    *changed = true;
                }
            });
        } else {
            // 目录：全部叶子都与搜索词不匹配时隐藏整个目录
            if !q.is_empty() && !branch_tree_matches(node, q) {
                continue;
            }
            let is_collapsed = collapsed.contains(&key);
            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 12.0);
                let arrow = if is_collapsed && !auto_open {
                    icon::CARET_RIGHT
                } else {
                    icon::CARET_DOWN
                };
                if ui
                    .add(egui::Label::new(icon_text(arrow, pal.muted)).sense(egui::Sense::click()))
                    .clicked()
                {
                    toggled = true;
                }
                let folder_icon = if is_collapsed && !auto_open {
                    icon::FOLDER
                } else {
                    icon::FOLDER_OPEN
                };
                if ui
                    .add(
                        egui::Label::new(icon_text(folder_icon, pal.icon_folder))
                            .sense(egui::Sense::click()),
                    )
                    .clicked()
                {
                    toggled = true;
                }
                if ui
                    .add(
                        egui::Label::new(egui::RichText::new(&node.name).color(pal.text))
                            .sense(egui::Sense::click())
                            .truncate(),
                    )
                    .clicked()
                {
                    toggled = true;
                }
            });
        }
        if toggled && !collapsed.remove(&key) {
            collapsed.insert(key.clone());
        }
        // 子节点：目录折叠时隐藏；分支兼目录节点与纯目录节点共用同一个 key
        if has_children && (auto_open || !collapsed.contains(&key)) {
            branch_filter_tree(
                ui,
                depth + 1,
                key_prefix,
                &node.children,
                q,
                pal,
                collapsed,
                selected,
                changed,
            );
        }
    }
}

/// 目录下是否有任意分支名包含搜索词
fn branch_tree_matches(node: &BranchTree, q: &str) -> bool {
    for c in &node.children {
        if c.branch.as_deref().is_some_and(|b| b.to_lowercase().contains(q)) {
            return true;
        }
        // 分支兼目录节点（feat/dev 与 feat/dev/v1 共存）自身不匹配时也要继续看它的子节点
        if branch_tree_matches(c, q) {
            return true;
        }
    }
    false
}

/// 多选筛选按钮：按钮上显示图标 + 标题（有选中时显示数量），点击展开带搜索框的复选列表。
/// 返回是否修改了选择集合。
fn multi_filter_button(
    ui: &mut egui::Ui,
    kind: FilterKind,
    options: &[String],
    query: &mut String,
    selected: &mut HashSet<String>,
    pal: &Palette,
) -> bool {
    let active = !selected.is_empty();
    let label = if active {
        format!("{}（{}）", kind.title(), selected.len())
    } else {
        kind.title().to_string()
    };
    let text_color = if active { pal.accent_blue } else { pal.muted };
    let btn = egui::Button::new(
        egui::RichText::new(format!("{} {}", kind.icon(), label)).color(text_color),
    )
    .min_size(egui::vec2(0.0, 24.0))
    .corner_radius(4);
    let resp = ui.add(btn).on_hover_text(tr!(FilterByKind, kind.title()));

    let mut changed = false;
    let popup = egui::Popup::from_toggle_button_response(&resp)
        .kind(egui::PopupKind::Menu)
        .layout(egui::Layout::top_down_justified(egui::Align::Min))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(280.0)
        .gap(2.0);
    popup.show(|ui| {
            ui.set_min_width(260.0);
            let search = ui.add(
                egui::TextEdit::singleline(query)
                    .hint_text(kind.placeholder())
                    .desired_width(f32::INFINITY),
            );
            // 仅在没有其他控件持有键盘焦点时聚焦搜索框，避免每帧抢焦点导致复选框无法点击
            if ui.memory(|m| m.focused().is_none()) {
                search.request_focus();
            }
            let q = query.trim().to_lowercase();
            let matched: Vec<&String> = options
                .iter()
                .filter(|o| q.is_empty() || o.to_lowercase().contains(&q))
                .collect();
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(tr!(SelectedOf, selected.len(), options.len()))
                        .small()
                        .color(pal.muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if active
                        && ui
                            .add(egui::Button::new(t!(Clear)).frame(false).small())
                            .clicked()
                    {
                        selected.clear();
                        changed = true;
                    }
                    if matched.len() < options.len() && !matched.is_empty() {
                        if ui
                            .add(egui::Button::new(t!(SelectAllMatched)).frame(false).small())
                            .clicked()
                        {
                            for o in &matched {
                                selected.insert((*o).clone());
                            }
                            changed = true;
                        }
                    }
                });
            });
            ui.separator();
            let max_h = (ui.ctx().viewport_rect().height() * 0.5).max(140.0);
            egui::ScrollArea::vertical()
                .id_salt(("filter_scroll", kind.title()))
                .max_height(max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if matched.is_empty() {
                        ui.label(egui::RichText::new(kind.empty_text(0, options.len())).color(pal.muted));
                    }
                    for o in matched {
                        let mut on = selected.contains(o);
                        let resp = ui.add(
                            egui::Checkbox::new(&mut on, egui::RichText::new(o).monospace()),
                        );
                        if resp.changed() {
                            if on {
                                selected.insert(o.clone());
                            } else {
                                selected.remove(o);
                            }
                            changed = true;
                        }
                    }
                });
        });
    changed
}

/// 日期筛选按钮：按钮显示当前条件，点击展开「快捷选项 + 起止日历范围」弹层。
/// 返回是否修改了日期条件。
fn date_filter_button(
    ui: &mut egui::Ui,
    date: &mut DateFilter,
    opts: &mut FilterOptions,
    pal: &Palette,
) -> bool {
    let active = date.is_active();
    let summary = date.summary();
    let text_color = if active { pal.accent_blue } else { pal.muted };
    let btn = egui::Button::new(
        egui::RichText::new(format!("{} {}", icon::FILTER_DATE, summary)).color(text_color),
    )
    .min_size(egui::vec2(0.0, 24.0))
    .corner_radius(4);
    let resp = ui.add(btn);
    let resp = resp.on_hover_text(t!(FilterByDate));
    let mut changed = false;
    egui::Popup::from_toggle_button_response(&resp)
        .kind(egui::PopupKind::Menu)
        .layout(egui::Layout::top_down_justified(egui::Align::Min))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(300.0)
        .gap(2.0)
        .show(|ui| {
            ui.set_min_width(280.0);
            // 快捷选项：当前已选中的快捷项高亮
            ui.label(egui::RichText::new(t!(QuickSelect)).small().strong().color(pal.muted));
            ui.add_space(2.0);
            let now = chrono::Local::now().timestamp();
            for quick in [
                DateQuick::Today,
                DateQuick::Last24Hours,
                DateQuick::Last7Days,
                DateQuick::Last30Days,
                DateQuick::Last90Days,
                DateQuick::LastYear,
            ] {
                let is_sel = matches!(date, DateFilter::Quick { quick: q, .. } if *q == quick);
                if ui.selectable_label(is_sel, quick.label()).clicked() {
                    let (from, to) = quick.bounds(now);
                    *date = DateFilter::Quick {
                        quick,
                        from,
                        to,
                    };
                    changed = true;
                }
            }
            ui.separator();
            // 自定义范围
            ui.label(egui::RichText::new(t!(CustomRange)).small().strong().color(pal.muted));
            let (mut from, mut to) = match date {
                DateFilter::Range { from, to } => (*from, *to),
                _ => (None, None),
            };
            let mut cal_changed = false;
            ui.horizontal(|ui| {
                let from_active = opts.cal_endpoint == CalEndpoint::From;
                let to_active = opts.cal_endpoint == CalEndpoint::To;
                if ui
                    .selectable_label(
                        from_active,
                        from.map(|d| d.to_string()).unwrap_or_else(|| t!(StartDate).into()),
                    )
                    .clicked()
                {
                    opts.cal_endpoint = CalEndpoint::From;
                }
                ui.label("~");
                if ui
                    .selectable_label(
                        to_active,
                        to.map(|d| d.to_string()).unwrap_or_else(|| t!(EndDate).into()),
                    )
                    .clicked()
                {
                    opts.cal_endpoint = CalEndpoint::To;
                }
                if (from.is_some() || to.is_some()) && ui.small_button(t!(Clear)).clicked() {
                    from = None;
                    to = None;
                    cal_changed = true;
                }
            });
            // 日历初始显示月份：首次打开时定位到当前编辑端点（或今天）
            if opts.cal_year == 0 || opts.cal_month == 0 {
                use chrono::Datelike as _;
                let base = match opts.cal_endpoint {
                    CalEndpoint::From => from,
                    CalEndpoint::To => to,
                }
                .unwrap_or_else(|| chrono::Local::now().date_naive());
                opts.cal_year = base.year();
                opts.cal_month = base.month();
            }
            if let Some(picked) = draw_calendar(ui, &mut opts.cal_year, &mut opts.cal_month, pal) {
                match opts.cal_endpoint {
                    CalEndpoint::From => from = Some(picked),
                    CalEndpoint::To => to = Some(picked),
                }
                cal_changed = true;
            }
            if cal_changed {
                if from.is_some() || to.is_some() {
                    *date = DateFilter::Range { from, to };
                } else {
                    *date = DateFilter::None;
                }
                changed = true;
            }
            ui.separator();
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(t!(ClearDateFilter)).frame(false).small()).clicked() {
                    *date = DateFilter::None;
                    changed = true;
                    ui.close();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(ui::secondary_button(t!(Close), pal)).clicked() {
                        ui.close();
                    }
                });
            });
        });
    changed
}

/// 绘制一个月的日历，返回点选的日期。
/// `year` / `month` 为当前显示月份；左右箭头可翻月。
fn draw_calendar(
    ui: &mut egui::Ui,
    year: &mut i32,
    month: &mut u32,
    pal: &Palette,
) -> Option<chrono::NaiveDate> {
    use chrono::{Datelike as _, NaiveDate};
    let mut picked = None;
    ui.horizontal(|ui| {
        if ui.small_button(icon_text(icon::CARET_LEFT, pal.muted)).clicked() {
            if *month == 1 {
                *month = 12;
                *year -= 1;
            } else {
                *month -= 1;
            }
        }
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(year_month_label(*year, *month))
                .strong()
                .color(pal.text),
        );
        ui.add_space(4.0);
        if ui.small_button(icon_text(icon::CARET_RIGHT, pal.muted)).clicked() {
            if *month == 12 {
                *month = 1;
                *year += 1;
            } else {
                *month += 1;
            }
        }
    });
    // 星期标题：一 二 三 四 五 六 日
    let weekdays = [
        t!(WeekdayMon),
        t!(WeekdayTue),
        t!(WeekdayWed),
        t!(WeekdayThu),
        t!(WeekdayFri),
        t!(WeekdaySat),
        t!(WeekdaySun),
    ];
    let Some(first) = NaiveDate::from_ymd_opt(*year, *month, 1) else {
        return None;
    };
    egui::Grid::new("cal_grid")
        .num_columns(7)
        .spacing([2.0, 2.0])
        .show(ui, |ui| {
            for w in weekdays {
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new(w).small().color(pal.muted));
                });
            }
            ui.end_row();
            // 当月 1 号是周几（0=周一 .. 6=周日）
            let offset = first.weekday().num_days_from_monday() as usize;
            // 首行前面的空格
            for _ in 0..offset {
                ui.label("");
            }
            let days = days_in_month(*year, *month);
            let today = chrono::Local::now().date_naive();
            for day in 1..=days {
                let Some(d) = NaiveDate::from_ymd_opt(*year, *month, day) else { continue };
                let is_today = d == today;
                let text = if is_today {
                    egui::RichText::new(day.to_string()).strong().color(pal.accent_blue)
                } else {
                    egui::RichText::new(day.to_string())
                };
                if ui
                    .add(egui::Button::new(text).frame(false).min_size(egui::vec2(30.0, 22.0)))
                    .clicked()
                {
                    picked = Some(d);
                }
                if (offset + day as usize) % 7 == 0 && day != days {
                    ui.end_row();
                }
            }
        });
    picked
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// 日历标题：中文「2026 年 12 月」，英文「December 2026」
fn year_month_label(year: i32, month: u32) -> String {
    let name = match month {
        1 => t!(MonthJan),
        2 => t!(MonthFeb),
        3 => t!(MonthMar),
        4 => t!(MonthApr),
        5 => t!(MonthMay),
        6 => t!(MonthJun),
        7 => t!(MonthJul),
        8 => t!(MonthAug),
        9 => t!(MonthSep),
        10 => t!(MonthOct),
        11 => t!(MonthNov),
        12 => t!(MonthDec),
        _ => "",
    };
    // 标题模板随语言走 i18n，顺序差异（年在前 / 月在前）由模板决定
    if crate::i18n::lang() == crate::i18n::Lang::ZhCn {
        tr!(CalendarTitle, year, name)
    } else {
        tr!(CalendarTitle, name, year)
    }
}

/// 文件监视里忽略的目录名：版本库元数据与常见构建/依赖输出目录。
fn is_ignored_dir_component(name: &std::ffi::OsStr) -> bool {
    matches!(
        name.to_str(),
        Some(
            ".git"
                | "target"
                | "node_modules"
                | "dist"
                | "build"
                | "out"
                | ".idea"
                | ".vscode"
                | "__pycache__"
                | ".venv"
                | "venv"
        )
    )
}

/// 状态列的显示文本：未跟踪显示 `N`（`??` 看起来像乱码），`.` 用空格占位。
fn status_label(index: char, worktree: char) -> String {
    if index == '?' && worktree == '?' {
        return "N".to_string();
    }
    let show = |c: char| if c == '.' { ' ' } else { c };
    format!("{}{}", show(index), show(worktree))
}

/// 文件状态字母对应的颜色（跟随主题）
fn status_color(pal: &Palette, c: char) -> egui::Color32 {
    match c {
        'M' => pal.st_m,
        'A' => pal.st_a,
        'D' => pal.st_d,
        'R' | 'C' => pal.st_r,
        '?' => pal.st_q,
        'U' => pal.st_u,
        _ => pal.muted,
    }
}

/// 分支树的节点（分支名按 '/' 拆分）
#[derive(Clone, Debug)]
struct BranchTree {
    name: String,
    path: String,
    /// 节点本身就是一个分支时为本分支全名；同时有子节点时目录行下仍可操作该分支
    branch: Option<String>,
    children: Vec<BranchTree>,
}

impl BranchTree {
    fn is_dir(&self) -> bool {
        !self.children.is_empty()
    }
}

/// 把分支名列表按 '/' 转成树，例如 ["feat/dev/v1","fix/x"] →
/// feat → dev → v1；fix → x。`feat/dev` 与 `feat/dev/v1` 共存时，
/// `feat/dev` 节点既是目录又保留分支名（`branch` 为 Some）。
fn build_branch_tree(names: &[String]) -> Vec<BranchTree> {
    #[derive(Default)]
    struct Tmp {
        children: std::collections::BTreeMap<String, Tmp>,
    }
    let branches: HashSet<&str> = names.iter().map(String::as_str).collect();
    let mut root = Tmp::default();
    for n in names {
        let mut cur = &mut root;
        for part in n.split('/') {
            cur = cur.children.entry(part.to_string()).or_default();
        }
    }
    fn conv(name: &str, path: &str, t: &Tmp, branches: &HashSet<&str>) -> BranchTree {
        let mut children: Vec<BranchTree> = t
            .children
            .iter()
            .map(|(n, c)| {
                let p = if path.is_empty() {
                    n.clone()
                } else {
                    format!("{path}/{n}")
                };
                conv(n, &p, c, branches)
            })
            .collect();
        children.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        BranchTree {
            name: name.to_string(),
            path: path.to_string(),
            branch: branches.contains(path).then(|| path.to_string()),
            children,
        }
    }
    let mut out: Vec<BranchTree> = root
        .children
        .iter()
        .map(|(n, c)| conv(n, n, c, &branches))
        .collect();
    out.sort_by(|a, b| {
        b.is_dir()
            .cmp(&a.is_dir())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

/// 版本栏/工具栏的外部编辑器入口：打开工作区中的文件并定位到当前行。
fn ide_button(
    ui: &mut egui::Ui,
    pal: &Palette,
    settings: &ide::Settings,
    root: &Path,
    path: &str,
    line: usize,
    open_custom: &mut bool,
) -> Option<Result<String, String>> {
    let full = root.join(path);
    ide::menu_button(ui, pal, settings, &full, full.is_file(), line, 0, open_custom)
}

/// 比较对话框里的一行：标签 + 版本输入框 + 选择候选的菜单。
fn compare_version_row(ui: &mut egui::Ui, label: &str, dlg: &mut CompareDialog, side: usize, pal: &Palette) {
    let mut picked: Option<String> = None;
    ui::form_row(ui, label, pal, |ui| {
        let target = if side == 0 { &mut dlg.a } else { &mut dlg.b };
        ui.add(
            egui::TextEdit::singleline(target)
                .desired_width(250.0)
                .hint_text(t!(CompareHint)),
        );
        ui.menu_button(t!(ComparePick), |ui| {
            ui.set_min_width(220.0);
            let sections: [(&str, Vec<(String, String)>); 4] = [
                (t!(CompareLocal), dlg.local.iter().map(|n| (n.clone(), n.clone())).collect()),
                (t!(CompareRemote), dlg.remote.iter().map(|n| (n.clone(), n.clone())).collect()),
                (t!(CompareTags), dlg.tags.iter().map(|n| (n.clone(), n.clone())).collect()),
                (
                    t!(CompareCommits),
                    dlg.commits.iter().map(|(h, s)| (h.clone(), format!("{h}  {s}"))).collect(),
                ),
            ];
            for (title, items) in sections.into_iter().filter(|(_, items)| !items.is_empty()) {
                ui.label(egui::RichText::new(title).small().strong().color(pal.muted));
                for (name, display) in items {
                    if ui.button(display).clicked() {
                        picked = Some(name);
                        ui.close();
                    }
                }
                ui.separator();
            }
        });
    });
    if let Some(name) = picked {
        if side == 0 {
            dlg.a = name;
        } else {
            dlg.b = name;
        }
    }
}

/// 侧栏折叠标题：无箭头图标、文字贴最左，点击整行切换展开/收起；返回头部响应（可挂右键菜单）
fn section_header<R>(
    ui: &mut egui::Ui,
    id_salt: &str,
    default_open: bool,
    title: &str,
    title_size: f32,
    pal: &Palette,
    add_body: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::Response {
    use egui::collapsing_header::CollapsingState;
    let id = ui.make_persistent_id(id_salt);
    let mut state = CollapsingState::load_with_default_open(ui.ctx(), id, default_open);
    let galley = egui::WidgetText::from(egui::RichText::new(title).size(title_size).strong())
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Extend),
            f32::INFINITY,
            egui::TextStyle::Button,
        );
    let height = (galley.size().y + 6.0).max(ui.spacing().interact_size.y);
    let width = ui.available_width();
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    if resp.clicked() {
        state.toggle(ui);
    }
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(4), pal.muted.gamma_multiply(0.12));
    }
    let text_pos = egui::pos2(rect.left(), rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, pal.text);
    let header_resp = resp;
    state.show_body_indented(&header_resp, ui, add_body);
    header_resp
}

/// 一行本地分支：右键分支菜单。display 是树上显示的短名（最后一段），b 是完整分支名。
fn branch_row(ui: &mut egui::Ui, display: &str, b: &str, is_cur: bool, pal: &Palette, app: &mut App) {
    let label = if is_cur {
        tr!(CurrentBranchSuffix, display)
    } else {
        display.to_string()
    };
    let resp = ui.selectable_label(
        is_cur,
        egui::RichText::new(label).color(if is_cur { pal.accent_green } else { pal.text }),
    );
    resp.context_menu(|ui| {
        let mut menu_action: Option<usize> = None;
        if !is_cur && ui.button(t!(Checkout)).clicked() {
            menu_action = Some(8);
            ui.close();
        }
        if ui.button(tr!(NewBranchFrom, b)).clicked() {
            menu_action = Some(1);
            ui.close();
        }
        if !is_cur && ui.button(t!(MenuMergeIntoCurrent)).clicked() {
            menu_action = Some(9);
            ui.close();
        }
        if !is_cur && ui.button(t!(MenuRebaseOnto)).clicked() {
            menu_action = Some(10);
            ui.close();
        }
        ui.separator();
        if ui.button(t!(ShowDiffWithWorktree)).clicked() {
            menu_action = Some(2);
            ui.close();
        }
        if ui.button(t!(MenuTagHere)).clicked() {
            menu_action = Some(11);
            ui.close();
        }
        ui.separator();
        if ui.button(tr!(NewWorktreeFrom, b)).clicked() {
            menu_action = Some(3);
            ui.close();
        }
        ui.separator();
        if ui.button(t!(OpUpdate)).clicked() {
            menu_action = Some(4);
            ui.close();
        }
        if ui.button(t!(OpPush)).clicked() {
            menu_action = Some(5);
            ui.close();
        }
        if ui.button(t!(ForcePushWithLease)).clicked() {
            menu_action = Some(12);
            ui.close();
        }
        ui.separator();
        if ui.button(t!(Rename)).clicked() {
            menu_action = Some(6);
            ui.close();
        }
        if !is_cur {
            ui.separator();
            if ui.add(egui::Button::new(ui::danger_text(t!(DeleteBranch), pal)).frame(false)).clicked() {
                menu_action = Some(7);
                ui.close();
            }
        }
        match menu_action {
            Some(1) => {
                app.branch_dialog = Some(BranchDialog::NewBranch {
                    base: b.to_string(),
                    name: String::new(),
                });
            }
            Some(2) => app.open_branch_diff(b),
            Some(3) => {
                if let Some(parent) = rfd::FileDialog::new()
                    .set_title(t!(PickWorktreeDir))
                    .pick_folder()
                {
                    let dir = parent.join(b);
                    let dir_str = dir.to_string_lossy().to_string();
                    app.git_op(&tr!(WorktreeCreated, dir_str), |g| {
                        g.worktree_add(&dir_str, b).map(|_| ())
                    });
                }
            }
            Some(4) => {
                app.start_remote_op(RemoteOp::Update, b, is_cur);
            }
            Some(5) => {
                app.start_remote_op(RemoteOp::Push, b, is_cur);
            }
            Some(6) => {
                app.branch_dialog = Some(BranchDialog::Rename {
                    old: b.to_string(),
                    name: b.to_string(),
                });
            }
            Some(7) => {
                app.git_op(&tr!(BranchDeleted, b), |g| g.delete_branch(b, false));
            }
            Some(8) => {
                app.git_op(&tr!(SwitchedTo, b), |g| g.checkout(b));
            }
            Some(9) => app.open_merge_dialog(b, None),
            Some(10) => app.open_rebase_dialog(b),
            Some(11) => app.open_tag_dialog(b, Some(b)),
            Some(12) => app.confirm_force_push = Some(b.to_string()),
            _ => {}
        }
    });
}

/// 递归绘制分支树（本地/远程共用）。collapsed 的 key 带 local:/remote: 前缀以免冲突。
fn draw_branch_tree(
    ui: &mut egui::Ui,
    nodes: &[BranchTree],
    depth: usize,
    key_prefix: &str,
    is_remote: bool,
    pal: &Palette,
    collapsed: &mut HashSet<String>,
    app: &mut App,
) {
    for node in nodes {
        let has_children = !node.children.is_empty();
        // 分支行：叶子节点是分支；同时有子节点的目录节点（feat/dev 与 feat/dev/v1 共存）也算一个可操作的分支。
        if let Some(b) = &node.branch {
            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 12.0);
                if has_children {
                    // 目录节点同时是分支：左侧保留折叠箭头，点击箭头展开/收起，点击分支名做分支操作
                    let key = format!("{key_prefix}:{}", node.path);
                    let is_collapsed = collapsed.contains(&key);
                    let arrow = if is_collapsed { icon::CARET_RIGHT } else { icon::CARET_DOWN };
                    if ui
                        .add(egui::Label::new(icon_text(arrow, pal.muted)).sense(egui::Sense::click()))
                        .clicked()
                    {
                        if !collapsed.remove(&key) {
                            collapsed.insert(key.clone());
                        }
                    }
                }
                if is_remote {
                    ui.label(icon_text(icon::GIT_BRANCH, pal.accent_blue));
                    let resp = ui.selectable_label(false, node.name.as_str());
                    resp.context_menu(|ui| {
                        ui.label(egui::RichText::new(b.as_str()).monospace());
                        ui.separator();
                        if ui.button(t!(CheckoutAsLocal)).clicked() {
                            // 远程分支 `origin/feat` 对应的本地名是去掉远程前缀后的 `feat`
                            let local = b.split_once('/').map(|(_, rest)| rest).unwrap_or(b);
                            app.git_op(&tr!(SwitchedTo, local), |g| {
                                g.checkout_remote_branch(b).map(|_| ())
                            });
                            ui.close();
                        }
                        if ui.button(t!(MenuMergeIntoCurrent)).clicked() {
                            app.open_merge_dialog(b, None);
                            ui.close();
                        }
                        if ui.button(t!(MenuRebaseOnto)).clicked() {
                            app.open_rebase_dialog(b);
                            ui.close();
                        }
                        if ui.button(t!(MenuTagHere)).clicked() {
                            app.open_tag_dialog(b, Some(b));
                            ui.close();
                        }
                    });
                } else {
                    let is_cur = *b == app.current_branch;
                    ui.label(icon_text(
                        icon::GIT_BRANCH,
                        if is_cur { pal.accent_green } else { pal.muted },
                    ));
                    branch_row(ui, &node.name, b, is_cur, pal, app);
                }
            });
        } else if has_children {
            let key = format!("{key_prefix}:{}", node.path);
            let is_collapsed = collapsed.contains(&key);
            let mut toggled = false;
            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 12.0);
                let arrow = if is_collapsed { icon::CARET_RIGHT } else { icon::CARET_DOWN };
                if ui
                    .add(egui::Label::new(icon_text(arrow, pal.muted)).sense(egui::Sense::click()))
                    .clicked()
                {
                    toggled = true;
                }
                let folder_icon = if is_collapsed { icon::FOLDER } else { icon::FOLDER_OPEN };
                if ui
                    .add(
                        egui::Label::new(icon_text(folder_icon, pal.icon_folder))
                            .sense(egui::Sense::click()),
                    )
                    .clicked()
                {
                    toggled = true;
                }
                if ui
                    .add(
                        egui::Label::new(egui::RichText::new(&node.name).color(pal.text))
                            .sense(egui::Sense::click())
                            .truncate(),
                    )
                    .clicked()
                {
                    toggled = true;
                }
            });
            if toggled {
                if !collapsed.remove(&key) {
                    collapsed.insert(key.clone());
                }
            }
        }
        // 子节点：目录折叠时隐藏；纯目录节点按 collapsed 判断，分支兼目录节点则使用各自的 key
        let key = format!("{key_prefix}:{}", node.path);
        let show_children = has_children
            && !collapsed.contains(&key);
        if show_children {
            draw_branch_tree(
                ui,
                &node.children,
                depth + 1,
                key_prefix,
                is_remote,
                pal,
                collapsed,
                app,
            );
        }
    }
}

/// 递归绘制文件树的一行
fn draw_node(
    ui: &mut egui::Ui,
    node: &TreeNode,
    pal: &Palette,
    collapsed: &HashSet<String>,
    clicked: &mut Option<String>,
    toggled: &mut Option<String>,
    tree_action: &mut Option<FileTreeAction>,
) {
    let depth = node.path.matches('/').count();
    ui.horizontal(|ui| {
        ui.add_space(depth as f32 * 12.0);
        if node.is_dir {
            let is_collapsed = collapsed.contains(&node.path);
            let arrow = if is_collapsed { icon::CARET_RIGHT } else { icon::CARET_DOWN };
            if ui
                .add(
                    egui::Label::new(icon_text(arrow, pal.muted)).sense(egui::Sense::click()),
                )
                .clicked()
            {
                *toggled = Some(node.path.clone());
            }
            let icon = if is_collapsed { icon::FOLDER } else { icon::FOLDER_OPEN };
            if ui
                .add(
                    egui::Label::new(icon_text(icon, pal.icon_folder))
                        .sense(egui::Sense::click()),
                )
                .clicked()
            {
                *toggled = Some(node.path.clone());
            }
            if ui
                .add(
                    egui::Label::new(egui::RichText::new(&node.name).color(pal.text))
                        .sense(egui::Sense::click())
                        .truncate(),
                )
                .clicked()
            {
                *toggled = Some(node.path.clone());
            }
        } else {
            ui.add_space(12.0 + 8.0);
            let fi = theme::file_icon(&node.name);
            if ui
                .add(
                    egui::Label::new(icon_text(fi, pal.icon_file))
                        .sense(egui::Sense::click()),
                )
                .clicked()
            {
                *clicked = Some(node.path.clone());
            }
            let name_resp = ui.add(
                egui::Label::new(egui::RichText::new(&node.name).color(pal.text))
                    .sense(egui::Sense::click())
                    .truncate(),
            );
            if name_resp.clicked() {
                *clicked = Some(node.path.clone());
            }
            name_resp.context_menu(|ui| {
                ui.label(egui::RichText::new(&node.path).monospace().small());
                ui.separator();
                if ui.button(t!(MenuBlame)).clicked() {
                    *tree_action = Some(FileTreeAction::Blame(node.path.clone()));
                    ui.close();
                }
                ui.separator();
                // 文件树右键不区分状态：未跟踪文件在确认后走删除，已跟踪文件走丢弃工作区修改
                if ui.button(ui::danger_text(t!(ChangeDiscard), pal)).clicked() {
                    *tree_action = Some(FileTreeAction::Discard(node.path.clone()));
                    ui.close();
                }
                if ui.button(ui::danger_text(t!(ChangeDeleteUntracked), pal)).clicked() {
                    *tree_action = Some(FileTreeAction::DeleteUntracked(node.path.clone()));
                    ui.close();
                }
            });
        }
    });
    if node.is_dir && !collapsed.contains(&node.path) {
        for child in &node.children {
            draw_node(ui, child, pal, collapsed, clicked, toggled, tree_action);
        }
    }
}

/// 逐块三方合并的块列表：每块显示本地/远程（以及可用的基准）内容与选择按钮。
/// 选择直接写入 `choices`（与 `merge.blocks` 下标对应）。
fn render_conflict_blocks(
    ui: &mut egui::Ui,
    merge: &ConflictMerge,
    choices: &mut [Option<ConflictChoice>],
    pal: &Palette,
) {
    egui::ScrollArea::vertical()
        .id_salt("conflict_blocks_scroll")
        .max_height(360.0)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (index, block) in merge.blocks.iter().enumerate() {
                let current = choices.get(index).copied().flatten();
                ui::card_frame(pal).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(tr!(ConflictBlockLabel, index + 1))
                                .strong()
                                .color(pal.text),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .selectable_label(current == Some(ConflictChoice::Both), t!(ConflictChoiceBoth))
                                .clicked()
                            {
                                choices[index] = Some(ConflictChoice::Both);
                            }
                            if ui
                                .selectable_label(current == Some(ConflictChoice::Theirs), t!(ConflictChoiceTheirs))
                                .clicked()
                            {
                                choices[index] = Some(ConflictChoice::Theirs);
                            }
                            if ui
                                .selectable_label(current == Some(ConflictChoice::Ours), t!(ConflictChoiceOurs))
                                .clicked()
                            {
                                choices[index] = Some(ConflictChoice::Ours);
                            }
                            if current.is_some() && ui.small_button(t!(ConflictChoiceClear)).clicked() {
                                choices[index] = None;
                            }
                        });
                    });
                    ui.add_space(2.0);
                    ui.horizontal_top(|ui| {
                        let col = (ui.available_width() - 16.0) / 3.0;
                        let mut column = |title: &str, text: &str, color: egui::Color32| {
                            ui.vertical(|ui| {
                                ui.set_width(col);
                                ui.label(egui::RichText::new(title).small().strong().color(color));
                                egui::ScrollArea::both()
                                    .id_salt(("conflict_block_col", index, title))
                                    .max_height(120.0)
                                    .auto_shrink([false, true])
                                    .show(ui, |ui| {
                                        for line in text.lines() {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(line).monospace().color(pal.text),
                                                )
                                                .wrap_mode(egui::TextWrapMode::Extend),
                                            );
                                        }
                                    });
                            });
                        };
                        column(t!(OursLabel), &block.ours, pal.accent_green);
                        column(t!(TheirsLabel), &block.theirs, pal.accent_blue);
                        if let Some(base) = &block.base {
                            column("base", base, pal.muted);
                        }
                    });
                });
                ui.add_space(6.0);
            }
        });
}

/// 右下角铃铛按钮：点击打开/关闭日志窗口；未读时右上角显示数量角标
fn bell_button(ui: &mut egui::Ui, pal: &Palette, app: &mut App) {
    let unread = app.unread_count();
    let icon_resp = ui.add(
        egui::Button::new(icon_text(icon::BELL, pal.text).size(18.0))
            .frame(false)
            .min_size(egui::vec2(28.0, 24.0)),
    );
    if icon_resp.clicked() {
        app.log_window_open = !app.log_window_open;
        if app.log_window_open {
            app.unread_from = app.logs.len();
            app.toast_shown_at = None;
        }
    }
    if unread > 0 {
        // 未读角标：红底白字，贴在铃铛图标右上角
        let text = if unread > 99 { "99+".to_string() } else { unread.to_string() };
        let center = icon_resp.rect.right_top() + egui::vec2(-2.0, 4.0);
        let painter = ui.painter();
        let galley = painter.layout_no_wrap(
            text,
            egui::FontId::proportional(10.0),
            egui::Color32::WHITE,
        );
        let pad = egui::vec2(4.0, 1.0);
        let size = galley.size() + pad * 2.0;
        let rect = egui::Rect::from_center_size(center, egui::vec2(size.x.max(14.0), size.y.max(14.0)));
        painter.rect_filled(rect, 8.0, pal.diff_del);
        painter.galley(
            rect.center() - galley.size() / 2.0,
            galley,
            egui::Color32::WHITE,
        );
    }
}

/// 浮动消息提示：只显示最新的一条未读日志，右下角 margin 10px，4 秒后淡出
fn paint_toast(ctx: &egui::Context, app: &mut App, pal: &Palette) {
    if app.log_window_open {
        // 日志窗口开着时用户已经能看到消息，不弹提示
        app.toast_shown_at = None;
        return;
    }
    let Some(shown) = app.toast_shown_at else { return };
    let life = 4.0_f32;
    let elapsed = shown.elapsed().as_secs_f32();
    if app.toast_dismissed || elapsed >= life {
        app.toast_shown_at = None;
        ctx.request_repaint();
        return;
    }
    let Some(entry) = app.latest_unread() else {
        app.toast_shown_at = None;
        return;
    };
    let alpha = if elapsed > life - 0.6 {
        (life - elapsed) / 0.6
    } else {
        1.0
    };
    let mut dismissed = false;
    egui::Area::new(egui::Id::new("toast"))
        .order(egui::Order::Tooltip)
        // 距右 10px；距底留出底栏高度，悬浮在状态栏上方
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-10.0, -42.0))
        .interactable(true)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style())
                .fill(pal.panel_bg.gamma_multiply(alpha))
                .stroke(egui::Stroke::new(1.0, (if entry.level == LogLevel::Error { pal.diff_del } else { pal.accent_green }).gamma_multiply(alpha)))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .corner_radius(6)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let icon_c = if entry.level == LogLevel::Error { pal.diff_del } else { pal.accent_green };
                        ui.label(icon_text(
                            if entry.level == LogLevel::Error { icon::WARNING } else { icon::INFO },
                            icon_c.gamma_multiply(alpha),
                        ));
                        ui.label(
                            egui::RichText::new(entry.time.clone())
                                .monospace()
                                .small()
                                .color(pal.muted.gamma_multiply(alpha)),
                        );
                        ui.label(
                            egui::RichText::new(entry.text.clone())
                                .color(pal.text.gamma_multiply(alpha)),
                        );
                        if ui
                            .add(
                                egui::Button::new(icon_text(icon::X, pal.muted.gamma_multiply(alpha)).small())
                                    .frame(false),
                            )
                            .clicked()
                        {
                            dismissed = true;
                        }
                    });
                });
        });
    if dismissed {
        app.toast_dismissed = true;
        app.toast_shown_at = None;
    }
    ctx.request_repaint_after(Duration::from_millis(50));
}

/// 单个停靠窗口图标按钮：用一个窗口示意图标表示停靠位置（高亮对应区域）
fn dock_button(ui: &mut egui::Ui, pal: &Palette, dock: LogDock, active: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(22.0, 18.0), egui::Sense::click());
    let fg = if active {
        pal.accent_blue
    } else if resp.hovered() {
        pal.text
    } else {
        pal.muted
    };
    let painter = ui.painter();
    let r = rect.shrink(3.0);
    let stroke = egui::Stroke::new(1.2, fg);
    match dock {
        LogDock::Float => {
            // 两个错位的小窗口
            let back = egui::Rect::from_min_size(r.min + egui::vec2(0.0, 0.0), egui::vec2(r.width() - 3.0, r.height() - 3.0));
            let front = egui::Rect::from_min_size(r.max - egui::vec2(r.width() - 3.0, r.height() - 3.0), egui::vec2(r.width() - 3.0, r.height() - 3.0));
            painter.rect_filled(back, 1.5, pal.panel_bg);
            painter.rect_stroke(back, 1.5, stroke, egui::StrokeKind::Inside);
            painter.rect_filled(front, 1.5, pal.panel_bg);
            painter.rect_stroke(front, 1.5, stroke, egui::StrokeKind::Inside);
        }
        _ => {
            painter.rect_stroke(r, 2.0, stroke, egui::StrokeKind::Inside);
            // 停靠区域：占窗口三分之一宽度/高度，用实心块表示
            let fill = if active { fg } else { fg.gamma_multiply(0.7) };
            let region = match dock {
                LogDock::Left => egui::Rect::from_min_max(r.min, egui::pos2(r.min.x + r.width() / 3.0, r.max.y)),
                LogDock::Right => egui::Rect::from_min_max(egui::pos2(r.max.x - r.width() / 3.0, r.min.y), r.max),
                LogDock::Top => egui::Rect::from_min_max(r.min, egui::pos2(r.max.x, r.min.y + r.height() / 3.0)),
                LogDock::Bottom => egui::Rect::from_min_max(egui::pos2(r.min.x, r.max.y - r.height() / 3.0), r.max),
                LogDock::Float => unreachable!(),
            };
            painter.rect_filled(region.shrink(1.5), 1.0, fill);
        }
    }
    resp
}

/// 清空按钮：灰色圆形底 + 空心 X
fn clear_button(ui: &mut egui::Ui, pal: &Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
    let (bg, fg) = if resp.hovered() {
        (pal.muted.gamma_multiply(0.38), pal.text)
    } else {
        (pal.muted.gamma_multiply(0.22), pal.muted)
    };
    let painter = ui.painter();
    let c = rect.center();
    painter.circle_filled(c, 9.0, bg);
    let r = 3.6;
    let stroke = egui::Stroke::new(1.3, fg);
    painter.line_segment([c + egui::vec2(-r, -r), c + egui::vec2(r, r)], stroke);
    painter.line_segment([c + egui::vec2(-r, r), c + egui::vec2(r, -r)], stroke);
    resp
}

/// 日志面板标题栏：标题在左，右侧依次是 清空 / 停靠位置图标（浮动·左·右·上·下） / 最小化
fn log_header(
    ui: &mut egui::Ui,
    app: &mut App,
    pal: &Palette,
    clear: &mut bool,
    close: &mut bool,
) {
    ui.horizontal(|ui| {
        ui.label(icon_text(icon::BELL, pal.accent_green));
        ui.label(
            egui::RichText::new(tr!(LogTitleCount, app.logs.len()))
                .strong()
                .color(pal.text),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(egui::Button::new(icon_text(icon::MINUS, pal.muted)).frame(false))
                .on_hover_text(t!(CollapseLogWindow))
                .clicked()
            {
                *close = true;
            }
            // right_to_left 布局：按视觉从左到右的顺序是 浮动、左、右、上、下，故反向添加
            for (dock, tip) in [
                (LogDock::Bottom, t!(DockBottom)),
                (LogDock::Top, t!(DockTop)),
                (LogDock::Right, t!(DockRight)),
                (LogDock::Left, t!(DockLeft)),
                (LogDock::Float, t!(DockFloat)),
            ] {
                let active = app.log_dock == dock;
                if dock_button(ui, pal, dock, active)
                    .on_hover_text(tip)
                    .clicked()
                {
                    app.log_dock = dock;
                }
            }
            if clear_button(ui, pal).on_hover_text(t!(ClearLog)).clicked() {
                *clear = true;
            }
        });
    });
    ui.separator();
}

/// 日志条目列表（可滚动，自动滚到最新）
fn log_entries(ui: &mut egui::Ui, app: &App, pal: &Palette, id_salt: &str) {
    egui::ScrollArea::vertical()
        .id_salt(id_salt)
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            if app.logs.is_empty() {
                ui.weak(t!(NoLogs));
            }
            for entry in &app.logs {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(&entry.time)
                            .monospace()
                            .small()
                            .color(pal.muted),
                    );
                    let (ic, c) = match entry.level {
                        LogLevel::Error => (icon::WARNING, pal.diff_del),
                        LogLevel::Info => (icon::INFO, pal.accent_green),
                    };
                    ui.label(icon_text(ic, c));
                    ui.label(egui::RichText::new(&entry.text).color(
                        if entry.level == LogLevel::Error {
                            pal.diff_del
                        } else {
                            pal.text
                        },
                    ));
                });
            }
        });
}

fn apply_log_actions(app: &mut App, clear: bool, close: bool) {
    if clear {
        app.logs.clear();
        app.unread_from = 0;
        app.toast_shown_at = None;
    }
    if close {
        app.log_window_open = false;
        app.toast_shown_at = None;
    }
}

/// 浮动日志窗口（无系统标题栏，自绘标题栏：标题在左，可拖拽）
fn show_log_float(ctx: &egui::Context, app: &mut App, pal: &Palette) {
    if !app.log_window_open || app.log_dock != LogDock::Float {
        return;
    }
    // 窗口打开期间全部视为已读
    app.unread_from = app.logs.len();
    let mut clear = false;
    let mut close = false;
    egui::Window::new(t!(LogWindowTitle))
        .id(egui::Id::new("log_window"))
        .title_bar(false)
        .collapsible(false)
        .resizable(true)
        .drag_area(egui::WindowDrag::Anywhere)
        .default_size([520.0, 300.0])
        .default_pos([
            ctx.content_rect().max.x - 560.0,
            ctx.content_rect().max.y - 400.0,
        ])
        .show(ctx, |ui| {
            log_header(ui, app, pal, &mut clear, &mut close);
            log_entries(ui, app, pal, "log_float_scroll");
        });
    apply_log_actions(app, clear, close);
}

/// 停靠日志面板：占用中央区域的一侧，不会遮盖顶栏/底栏/左侧栏
fn show_log_docked(ui: &mut egui::Ui, app: &mut App, pal: &Palette) {
    if !app.log_window_open || app.log_dock == LogDock::Float {
        return;
    }
    app.unread_from = app.logs.len();
    let mut clear = false;
    let mut close = false;
    // 默认占整个窗口的 1/4：左右停靠占 1/4 宽度，上下停靠占 1/4 高度
    let full = ui.ctx().content_rect().size();
    let quarter_w = (full.x / 4.0).max(180.0);
    let quarter_h = (full.y / 4.0).max(140.0);
    // 每个方向用独立 id，各自记住用户拖拽后的尺寸，切换方向时重新按 1/4 默认值
    let panel = match app.log_dock {
        LogDock::Left => egui::Panel::left("log_dock_left")
            .resizable(true)
            .default_size(quarter_w),
        LogDock::Right => egui::Panel::right("log_dock_right")
            .resizable(true)
            .default_size(quarter_w),
        LogDock::Top => egui::Panel::top("log_dock_top")
            .resizable(true)
            .default_size(quarter_h),
        LogDock::Bottom => egui::Panel::bottom("log_dock_bottom")
            .resizable(true)
            .default_size(quarter_h),
        LogDock::Float => unreachable!(),
    };
    panel
        .frame(
            egui::Frame::NONE
                .fill(pal.panel_bg)
                .inner_margin(egui::Margin::symmetric(8, 6)),
        )
        .show(ui, |ui| {
            log_header(ui, app, pal, &mut clear, &mut close);
            log_entries(ui, app, pal, "log_dock_scroll");
        });
    apply_log_actions(app, clear, close);
}

/// 凭证管理窗口：列表 + 新增/编辑/删除 + 锁定
fn show_cred_manager(ctx: &egui::Context, app: &mut App, pal: &Palette) {
    if !app.cred_manager_open {
        return;
    }
    let mut open = true;
    let mut clear_sec = false;
    let frame = ui::dialog_frame(pal).inner_margin(egui::Margin::symmetric(14, 10));
    egui::Window::new(ui::window_title(icon::CHECK, t!(CredManagerTitle), pal))
        .id(egui::Id::new("cred_manager"))
        .open(&mut open)
        .frame(frame)
        .default_size([640.0, 380.0])
        .resizable(true)
        .collapsible(false)
        .show(ctx, |ui| {
            if !app.vault.is_unlocked() {
                ui::hint(ui, t!(VaultLocked), pal);
                ui.add_space(6.0);
                if ui.add(ui::primary_button(t!(UnlockOrCreateMaster), pal)).clicked() {
                    app.prompt_vault();
                }
                return;
            }
            ui.horizontal(|ui| {
                if ui.button(tr!(AddNew, icon::PLUS)).clicked() {
                    app.cred_edit = Some(CredEdit {
                        id: None,
                        host: String::new(),
                        username: String::new(),
                        kind: CredentialKind::UsernamePassword,
                        secret: String::new(),
                    });
                }
                if ui.button(t!(Lock)).clicked() {
                    app.vault.lock();
                    app.cred_edit = None;
                    clear_sec = true;
                    app.log_info(t!(VaultLockedMsg));
                }
                ui.label(tr!(CredCount, app.vault.items().len()));
                ui.separator();
                ui::hint(ui, t!(CredStorageHint), pal);
            });
            ui.separator();

            // 编辑表单
            if app.cred_edit.is_some() {
                let mut edit = app.cred_edit.clone().unwrap();
                let editing = edit.id.is_some();
                let mut save = false;
                let mut cancel = false;
                ui::card_frame(pal).show(ui, |ui| {
                    ui::card_title(ui, if editing { t!(EditCredential) } else { t!(NewCredential) }, pal);
                    egui::Grid::new("cred_edit_grid")
                        .num_columns(2)
                        .spacing([10.0, 6.0])
                        .show(ui, |ui| {
                            ui.label(t!(FormHost));
                            ui.add(
                                egui::TextEdit::singleline(&mut edit.host)
                                    .desired_width(300.0)
                                    .hint_text(t!(HostHint)),
                            );
                            ui.end_row();
                            ui.label(t!(FormUsername));
                            ui.add(
                                egui::TextEdit::singleline(&mut edit.username)
                                    .desired_width(300.0),
                            );
                            ui.end_row();
                            ui.label(t!(FormKind));
                            egui::ComboBox::from_id_salt("cred_edit_kind")
                                .selected_text(edit.kind.label())
                                .show_ui(ui, |ui| {
                                    for k in [
                                        CredentialKind::UsernamePassword,
                                        CredentialKind::Token,
                                        CredentialKind::SshPassphrase,
                                    ] {
                                        ui.selectable_value(&mut edit.kind, k, k.label());
                                    }
                                });
                            ui.end_row();
                            ui.label(t!(FormSecret));
                            ui.add(
                                egui::TextEdit::singleline(&mut edit.secret)
                                    .password(true)
                                    .desired_width(300.0)
                                    .hint_text(if editing { t!(SecretKeepHint) } else { t!(SecretHint) }),
                            );
                            ui.end_row();
                        });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let can = !edit.host.trim().is_empty() && !edit.username.trim().is_empty();
                        if ui.add(ui::secondary_button(t!(Cancel), pal)).clicked() {
                            cancel = true;
                        }
                        if ui
                            .add_enabled(can, ui::primary_button(t!(Save), pal))
                            .clicked()
                        {
                            save = true;
                        }
                    });
                });
                if save {
                    let host = edit.host.trim().to_string();
                    let username = edit.username.trim().to_string();
                    let res = match &edit.id {
                        Some(id) => app.vault.update(
                            id,
                            host.clone(),
                            username.clone(),
                            edit.kind,
                            edit.secret.clone(),
                        ),
                        None => app.vault.add(Credential::new(
                            host.clone(),
                            username.clone(),
                            edit.kind,
                            edit.secret.clone(),
                        )),
                    };
                    match res {
                        Ok(()) => {
                            app.log_info(tr!(CredSaved, host));
                            app.cred_edit = None;
                            edit.secret.zeroize();
                        }
                        Err(e) => app.log_error(tr!(SaveCredFailed, e)),
                    }
                } else if cancel {
                    edit.secret.zeroize();
                    app.cred_edit = None;
                } else {
                    app.cred_edit = Some(edit);
                }
                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);
            }

            // 列表
            let mut edit_target: Option<Credential> = None;
            let mut remove_target: Option<(String, String)> = None;
            let mut toggle_visible: Option<String> = None;
            egui::ScrollArea::vertical()
                .id_salt("cred_list_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if app.vault.items().is_empty() {
                        ui.weak(t!(NoCredentials));
                    } else {
                        egui::Grid::new("cred_grid")
                            .num_columns(6)
                            .striped(true)
                            .spacing([14.0, 6.0])
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(t!(CredTableHost)).strong().color(pal.text));
                                ui.label(egui::RichText::new(t!(CredTableUser)).strong().color(pal.text));
                                ui.label(egui::RichText::new(t!(CredTableKind)).strong().color(pal.text));
                                ui.label(egui::RichText::new(t!(CredTableSecret)).strong().color(pal.text));
                                ui.label(egui::RichText::new(t!(CredTableLastUsed)).strong().color(pal.text));
                                ui.label(egui::RichText::new(t!(Actions)).strong().color(pal.text));
                                ui.end_row();
                                for c in app.vault.items() {
                                    ui.monospace(&c.host);
                                    ui.label(&c.username);
                                    ui.label(c.kind.label());
                                    let visible = app.cred_visible.contains(&c.id);
                                    ui.horizontal(|ui| {
                                        if visible {
                                            ui.monospace(&c.secret);
                                        } else {
                                            ui.label("••••••••");
                                        }
                                        if ui.small_button(if visible { t!(Hide) } else { t!(Show) }).clicked() {
                                            toggle_visible = Some(c.id.clone());
                                        }
                                    });
                                    ui.label(c.last_used.as_deref().unwrap_or("—"));
                                    ui.horizontal(|ui| {
                                        if ui.small_button(t!(Edit)).clicked() {
                                            edit_target = Some(c.clone());
                                        }
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new(t!(Delete)).color(pal.diff_del),
                                                )
                                                .small(),
                                            )
                                            .clicked()
                                        {
                                            remove_target = Some((c.id.clone(), c.host.clone()));
                                        }
                                    });
                                    ui.end_row();
                                }
                            });
                    }
                });
            if let Some(id) = toggle_visible {
                if !app.cred_visible.remove(&id) {
                    app.cred_visible.insert(id);
                }
            }
            if let Some(c) = edit_target {
                app.cred_edit = Some(CredEdit {
                    id: Some(c.id.clone()),
                    host: c.host.clone(),
                    username: c.username.clone(),
                    kind: c.kind,
                    secret: String::new(),
                });
            }
            if let Some((id, host)) = remove_target {
                match app.vault.remove(&id) {
                    Ok(()) => app.log_info(tr!(CredDeleted, host)),
                    Err(e) => app.log_error(tr!(DeleteCredFailed, e)),
                }
            }
        });
    if clear_sec {
        app.cred_visible.clear();
    }
    app.cred_manager_open = open;
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_fs_events();
        self.poll_refresh();
        self.poll_task();
        self.poll_blame();
        let pal = self.palette();

        // 顶栏
        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(t!(RepoLabel));
                ui.add(egui::TextEdit::singleline(&mut self.open_dir_input).desired_width(400.0));
                if ui.button(t!(Open)).clicked() {
                    let p = self.open_dir_input.clone();
                    self.open_repo(&p);
                }
                if ui.button(t!(ChooseDir)).clicked()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    self.open_dir_input = dir.to_string_lossy().to_string();
                    let p = self.open_dir_input.clone();
                    self.open_repo(&p);
                }
                if ui.button(tr!(RefreshButton, icon::ARROW_CLOCKWISE)).clicked() {
                    self.refresh();
                }
                if ui
                    .button(tr!(CompareRevs, icon::GIT_DIFF))
                    .on_hover_text(t!(CompareTitle))
                    .clicked()
                {
                    self.open_compare_dialog(None, None);
                }
                if ui
                    .button(tr!(StashPush, icon::GIT_COMMIT))
                    .on_hover_text(t!(StashTitle))
                    .clicked()
                {
                    self.stash_open = true;
                    self.reload_stash_list();
                }
                let before = self.auto_refresh;
                ui.checkbox(&mut self.auto_refresh, t!(AutoRefresh));
                if before != self.auto_refresh {
                    self.start_watcher();
                    self.persist_settings();
                }
                ui.separator();
                let theme_btn = if self.theme_mode.is_dark() {
                    tr!(ThemeLight, icon::SUN)
                } else {
                    tr!(ThemeDark, icon::MOON)
                };
                if ui.button(theme_btn).clicked() {
                    self.theme_mode = self.theme_mode.toggle();
                    theme::apply(&self.egui_ctx, self.theme_mode);
                    self.persist_settings();
                }
                if ui
                    .button(tr!(CredentialsButton, icon::CHECK))
                    .on_hover_text(self.cred_button_tip())
                    .clicked()
                {
                    self.cred_manager_open = true;
                    self.cred_edit = None;
                    if !self.vault.is_unlocked() {
                        self.prompt_vault();
                    }
                }
                if ui
                    .button(t!(LanguageSwitch))
                    .on_hover_text(t!(LanguageTip))
                    .clicked()
                {
                    crate::i18n::toggle();
                    self.persist_settings();
                }
            });
        });

        // 底栏：仅保留右下角的通知铃铛与后台任务进度
        egui::Panel::bottom("bottom")
            .frame(
                egui::Frame::NONE
                    .fill(theme::sidebar_fill(self.theme_mode.is_dark()))
                    .inner_margin(egui::Margin::symmetric(8, 4)),
            )
            .show(ui, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    bell_button(ui, &pal, self);
                    if self.task_rx.is_some() {
                        ui.spinner();
                        ui.label(
                            egui::RichText::new(tr!(TaskRunning, self.task_label()))
                                .color(pal.accent_blue),
                        );
                    }
                });
            });

        // 左侧：分支 / 文件 / 更改 三个可折叠面板
        let sidebar_bg = theme::sidebar_fill(self.theme_mode.is_dark());
        egui::Panel::left("changes")
            .resizable(true)
            .default_size(300.0)
            .frame(egui::Frame::NONE.fill(sidebar_bg).inner_margin(egui::Margin::symmetric(8, 6)))
            .show(ui, |ui| {
                // ── 分支 ──
                section_header(ui, "section_branches", true, t!(Branch), 15.0, &pal, |ui| {
                        // 1) HEAD（当前分支）
                        ui.horizontal(|ui| {
                            ui.label(icon_text(icon::GIT_BRANCH, pal.accent_green));
                            ui.label(
                                egui::RichText::new("HEAD")
                                    .monospace()
                                    .color(pal.muted),
                            );
                            if self.current_branch.is_empty() {
                                ui.label(egui::RichText::new(t!(Unknown)).strong().color(pal.muted));
                            } else {
                                let cur = self.current_branch.clone();
                                branch_row(ui, &cur, &cur, true, &pal, self);
                            }
                        });

                        // 2) 本地分支（折叠面板，按 '/' 组织成树）
                        section_header(ui, "section_local_branches", true, &tr!(LocalBranches, self.branches.len()), 12.5, &pal, |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt("branch_list_scroll")
                                    .max_height(140.0)
                                    .show(ui, |ui| {
                                        let branches = self.branches.clone();
                                        let tree = build_branch_tree(&branches);
                                        let mut collapsed =
                                            std::mem::take(&mut self.collapsed_branch_dirs);
                                        draw_branch_tree(
                                            ui,
                                            &tree,
                                            0,
                                            "local",
                                            false,
                                            &pal,
                                            &mut collapsed,
                                            self,
                                        );
                                        self.collapsed_branch_dirs = collapsed;
                                    });
                            });

                        // 3) 标签（折叠面板，右键创建/删除/检出）
                        let tags = self.tags();
                        section_header(ui, "section_tags", true, &tr!(CompareTags, tags.len()), 12.5, &pal, |ui| {
                                if tags.is_empty() {
                                    ui.weak(t!(StashEmpty));
                                } else {
                                    egui::ScrollArea::vertical()
                                        .id_salt("tag_list_scroll")
                                        .max_height(120.0)
                                        .show(ui, |ui| {
                                            let mut action: Option<(usize, String)> = None;
                                            for (name, _hash) in &tags {
                                                let resp = ui.horizontal(|ui| {
                                                    ui.label(icon_text(icon::TAG, pal.ref_tag));
                                                    ui.label(egui::RichText::new(name).color(pal.text));
                                                }).response;
                                                resp.context_menu(|ui| {
                                                    ui.label(egui::RichText::new(name).monospace());
                                                    ui.separator();
                                                    if ui.button(t!(MenuCheckoutTag)).clicked() {
                                                        action = Some((0, name.clone()));
                                                        ui.close();
                                                    }
                                                    if ui.button(t!(MenuDeleteTag)).clicked() {
                                                        action = Some((1, name.clone()));
                                                        ui.close();
                                                    }
                                                });
                                            }
                                            if let Some((kind, name)) = action {
                                                match kind {
                                                    0 => self.confirm_checkout_tag = Some(name),
                                                    1 => self.git_op(&tr!(TagDeleted, name), |g| g.delete_tag(&name)),
                                                    _ => {}
                                                }
                                            }
                                        });
                                }
                            });

                        // 4) 远程分支（折叠面板，按 '/' 组织成树）。右键标题 → 管理远程
                        let remote_resp =
                            section_header(ui, "section_remote_branches", true, &tr!(RemoteBranches, self.remote_branches.len()), 12.5, &pal, |ui| {
                                    if self.remote_branches.is_empty() {
                                        ui.weak(t!(NoRemoteBranches));
                                    } else {
                                        egui::ScrollArea::vertical()
                                            .id_salt("remote_branch_list_scroll")
                                            .max_height(140.0)
                                            .show(ui, |ui| {
                                                let remotes = self.remote_branches.clone();
                                                let tree = build_branch_tree(&remotes);
                                                let mut collapsed =
                                                    std::mem::take(&mut self.collapsed_branch_dirs);
                                                draw_branch_tree(
                                                    ui,
                                                    &tree,
                                                    0,
                                                    "remote",
                                                    true,
                                                    &pal,
                                                    &mut collapsed,
                                                    self,
                                                );
                                                self.collapsed_branch_dirs = collapsed;
                                            });
                                    }
                                });
                        remote_resp.context_menu(|ui| {
                            if ui.button(t!(ManageRemotes)).clicked() {
                                self.remote_manager_open = true;
                                self.remote_edit = None;
                                ui.close();
                            }
                        });
                    });

                // ── 文件 ──
                section_header(ui, "section_files", true, t!(Files), 15.0, &pal, |ui| {
                        let mut clicked_file: Option<String> = None;
                        let mut toggled_dir: Option<String> = None;
                        let mut tree_action: Option<FileTreeAction> = None;
                        egui::ScrollArea::vertical()
                            .id_salt("file_tree_scroll")
                            .max_height(260.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                for node in &self.file_tree {
                                    draw_node(
                                        ui,
                                        node,
                                        &pal,
                                        &self.collapsed_dirs,
                                        &mut clicked_file,
                                        &mut toggled_dir,
                                        &mut tree_action,
                                    );
                                }
                            });
                        if let Some(d) = toggled_dir {
                            if !self.collapsed_dirs.remove(&d) {
                                self.collapsed_dirs.insert(d);
                            }
                        }
                        if let Some(f) = clicked_file {
                            self.load_work_diff(f, true);
                        }
                        match tree_action {
                            Some(FileTreeAction::Blame(path)) => self.open_blame(path),
                            Some(FileTreeAction::Discard(path)) => {
                                self.confirm_discard_tree = Some(path);
                            }
                            Some(FileTreeAction::DeleteUntracked(path)) => {
                                self.confirm_discard_file = Some((true, path));
                            }
                            None => {}
                        }
                    });

                // ── 更改 ──
                section_header(ui, "section_changes", true, t!(Changes), 15.0, &pal, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button(t!(SelectAll)).clicked() {
                                for e in &self.status {
                                    self.checked.insert(e.path.clone());
                                }
                            }
                            if ui.button(t!(DeselectAll)).clicked() {
                                self.checked.clear();
                            }
                            ui.label(format!("({}/{})", self.checked.len(), self.status.len()));
                        });
                        let scroll = egui::ScrollArea::vertical()
                            .id_salt("status_scroll")
                            .max_height(200.0);
                        scroll.show(ui, |ui| {
                            let mut toggle: Option<(String, bool)> = None;
                            let mut select_diff: Option<String> = None;
                            let mut file_action: Option<(ChangeAction, String)> = None;
                            for e in &self.status {
                                ui.horizontal(|ui| {
                                    let mut on = self.checked.contains(&e.path);
                                    if ui.checkbox(&mut on, "").changed() {
                                        toggle = Some((e.path.clone(), on));
                                    }
                                    let fname = e.path.rsplit('/').next().unwrap_or(&e.path);
                                    let fi = theme::file_icon(fname);
                                    ui.label(icon_text(fi, pal.icon_file));
                                    let label = status_label(e.index, e.worktree);
                                    let color_key = if e.worktree == '.' { e.index } else { e.worktree };
                                    if ui
                                        .add(
                                            egui::Label::new(
                                                egui::RichText::new(label)
                                                    .monospace()
                                                    .color(status_color(&pal, color_key)),
                                            )
                                            .sense(egui::Sense::click()),
                                        )
                                        .clicked()
                                    {
                                        select_diff = Some(e.path.clone());
                                    }
                                    let path_resp = ui
                                        .add(
                                            egui::Label::new(
                                                egui::RichText::new(&e.path).color(pal.text),
                                            )
                                            .sense(egui::Sense::click())
                                            .truncate(),
                                        );
                                    if path_resp.clicked() {
                                        select_diff = Some(e.path.clone());
                                    }
                                    // 悬停行时在行尾显示快捷操作：暂存 / 取消暂存 / 丢弃 / 删除
                                    let has_staged = e.has_staged();
                                    let has_unstaged = e.has_unstaged();
                                    let untracked = e.index == '?' && e.worktree == '?';
                                    let row_hovered = ui.rect_contains_pointer(path_resp.rect);
                                    if path_resp.hovered() || row_hovered {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if untracked {
                                                    if ui
                                                        .add(
                                                            egui::Button::new(icon_text(
                                                                icon::TRASH,
                                                                pal.diff_del,
                                                            ))
                                                            .frame(false),
                                                        )
                                                        .on_hover_text(t!(ChangeDeleteUntracked))
                                                        .clicked()
                                                    {
                                                        file_action = Some((
                                                            ChangeAction::DeleteUntracked,
                                                            e.path.clone(),
                                                        ));
                                                    }
                                                } else {
                                                    if has_unstaged
                                                        && ui
                                                            .add(
                                                                egui::Button::new(icon_text(
                                                                    icon::X,
                                                                    pal.diff_del,
                                                                ))
                                                                .frame(false),
                                                            )
                                                            .on_hover_text(t!(ChangeDiscard))
                                                            .clicked()
                                                    {
                                                        file_action = Some((
                                                            ChangeAction::Discard,
                                                            e.path.clone(),
                                                        ));
                                                    }
                                                    if has_staged
                                                        && ui
                                                            .add(
                                                                egui::Button::new(icon_text(
                                                                    icon::MINUS,
                                                                    pal.accent_blue,
                                                                ))
                                                                .frame(false),
                                                            )
                                                            .on_hover_text(t!(ChangeUnstage))
                                                            .clicked()
                                                    {
                                                        file_action = Some((
                                                            ChangeAction::Unstage,
                                                            e.path.clone(),
                                                        ));
                                                    }
                                                    if has_unstaged
                                                        && ui
                                                            .add(
                                                                egui::Button::new(icon_text(
                                                                    icon::PLUS,
                                                                    pal.accent_green,
                                                                ))
                                                                .frame(false),
                                                            )
                                                            .on_hover_text(t!(ChangeStage))
                                                            .clicked()
                                                    {
                                                        file_action = Some((
                                                            ChangeAction::Stage,
                                                            e.path.clone(),
                                                        ));
                                                    }
                                                }
                                            },
                                        );
                                    }
                                    // 右键菜单提供同样的操作（不在悬停时也能触达）
                                    path_resp.context_menu(|ui| {
                                        ui.label(
                                            egui::RichText::new(&e.path).monospace().small(),
                                        );
                                        ui.separator();
                                        if untracked {
                                            if ui
                                                .button(ui::danger_text(
                                                    t!(ChangeDeleteUntracked),
                                                    &pal,
                                                ))
                                                .clicked()
                                            {
                                                file_action = Some((
                                                    ChangeAction::DeleteUntracked,
                                                    e.path.clone(),
                                                ));
                                                ui.close();
                                            }
                                        } else {
                                            if has_unstaged
                                                && ui.button(t!(ChangeStage)).clicked()
                                            {
                                                file_action = Some((
                                                    ChangeAction::Stage,
                                                    e.path.clone(),
                                                ));
                                                ui.close();
                                            }
                                            if has_staged
                                                && ui.button(t!(ChangeUnstage)).clicked()
                                            {
                                                file_action = Some((
                                                    ChangeAction::Unstage,
                                                    e.path.clone(),
                                                ));
                                                ui.close();
                                            }
                                            if has_unstaged {
                                                ui.separator();
                                                if ui
                                                    .button(ui::danger_text(
                                                        t!(ChangeDiscard),
                                                        &pal,
                                                    ))
                                                    .clicked()
                                                {
                                                    file_action = Some((
                                                        ChangeAction::Discard,
                                                        e.path.clone(),
                                                    ));
                                                    ui.close();
                                                }
                                            }
                                        }
                                    });
                                });
                            }
                            if let Some((p, on)) = toggle {
                                if on {
                                    self.checked.insert(p);
                                } else {
                                    self.checked.remove(&p);
                                }
                            }
                            if let Some(p) = select_diff {
                                self.load_work_diff(p, false);
                            }
                            if let Some((action, path)) = file_action {
                                self.change_list_action(action, &path);
                            }
                        });
                        ui.add_space(4.0);
                        ui.separator();
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(t!(CommitMessage))
                                .strong()
                                .color(pal.muted),
                        );
                        ui.add_space(2.0);
                        ui.add(
                            egui::TextEdit::multiline(&mut self.commit_msg)
                                .desired_rows(3)
                                .desired_width(f32::INFINITY)
                                .hint_text(t!(CommitMsgHint)),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            let changed = ui
                                .checkbox(&mut self.amend_mode, t!(AmendToggle))
                                .on_hover_text(t!(AmendHint))
                                .changed();
                            if changed && self.amend_mode {
                                // 进入 amend 时用上次提交的说明预填，方便直接修改
                                if let Some(git) = &self.git
                                    && let Ok(info) = git.commit_info("HEAD")
                                {
                                    self.commit_msg = info.message;
                                }
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(tr!(SelectedFiles, self.checked.len()))
                                    .small()
                                    .color(pal.muted),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let can = (self.amend_mode || !self.commit_msg.trim().is_empty())
                                    && (self.amend_mode || !self.checked.is_empty());
                                let label = if self.amend_mode { t!(AmendToggle) } else { t!(CommitSelected) };
                                if ui
                                    .add_enabled(can, ui::primary_button(label, &pal))
                                    .clicked()
                                {
                                    self.do_commit();
                                }
                            });
                        });
                    });
            });

        // 停靠的日志面板（在中央区域之前占位，不会遮盖各操作栏）
        show_log_docked(ui, self, &pal);

        // 冲突标题依赖 op_in_progress，需要在可变借用 self.view 之前算好
        let conflict_title = self.conflict_resolve_title();
        let mut diff_error = None;
        let mut hunk_request: Option<(BlockAction, HunkRequest)> = None;
        let mut open_custom_ide = false;
        let mut ide_result: Option<Result<String, String>> = None;
        let mut compare_file: Option<String> = None;
        let mut refresh_diff = false;
        // 中央区域
        egui::CentralPanel::default_margins().show(ui, |ui| match &mut self.view {
            View::WorkDiff { path, staged, tree } => {
                let mut back = false;
                let open_custom = &mut open_custom_ide;
                ui.horizontal_wrapped(|ui| {
                    back = ui::back_button(ui, t!(BackToLog), &pal).clicked();
                    let (index, len) = if *tree {
                        (self.tree_paths.binary_search(path).ok(), self.tree_paths.len())
                    } else {
                        (self.status.iter().position(|e| e.path == *path), self.status.len())
                    };
                    if let Some(index) = index
                        && let Some(next) = diff::file_nav(ui, &pal, index, len)
                    {
                        *path = if *tree { self.tree_paths[next].clone() } else { self.status[next].path.clone() };
                        *staged = false;
                    }
                    let entry = self.status.iter().find(|e| e.path == *path);
                    if entry.is_some_and(|e| e.has_staged() && e.has_unstaged()) {
                        ui.selectable_value(staged, false, t!(DiffUnstaged));
                        ui.selectable_value(staged, true, t!(ViewStaged));
                    }
                    refresh_diff = ui.button(icon_text(icon::REFRESH, pal.muted)).on_hover_text(t!(Reload)).clicked();
                    if let Some(git) = &self.git {
                        let line = self.diff.target_line().unwrap_or(0);
                        if let Some(result) = ide_button(ui, &pal, &self.ide, &git.root, path.as_str(), line, open_custom) {
                            ide_result = Some(result);
                        }
                    }
                });
                ui.separator();
                if let Some(git) = &self.git {
                    let entry = self.status.iter().find(|e| e.path == *path);
                    let request = Comparison::work(path, entry, *staged);
                    let outcome = self.diff.show(ui, git, request, &pal);
                    diff_error = outcome.error;
                    if outcome.compare {
                        compare_file = Some(path.clone());
                    }
                    if let Some((action, hunk)) = outcome.hunk {
                        hunk_request = Some((action, hunk));
                    }
                }
                if back { self.view = View::Log; }
            }
            View::Compare { base, files, selected } => {
                let mut back = false;
                let open_custom = &mut open_custom_ide;
                if let DiffBase::Commit(info) = base {
                    // 顶部栏：返回按钮 + 提交摘要
                    ui.horizontal(|ui| {
                        back = ui::back_button(ui, t!(BackToLog), &pal).clicked();
                        ui.add_space(6.0);
                        // 提交信息：单行截断，悬停显示完整说明
                        let title = info.message.lines().next().unwrap_or("").to_string();
                        let resp = ui.add(
                            egui::Label::new(egui::RichText::new(title).strong()).truncate(),
                        );
                        if info.message.lines().count() > 1 {
                            resp.on_hover_text(&info.message);
                        }
                        // 右侧：短哈希，点击复制完整哈希
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let hash_resp = ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new(&info.short)
                                            .monospace()
                                            .color(pal.muted),
                                    )
                                    .frame(false)
                                    .small(),
                                )
                                .on_hover_text(t!(CopyHashTip));
                            if hash_resp.clicked() {
                                ui.ctx().copy_text(info.hash.clone());
                            }
                        });
                    });
                    // 元信息行：作者 · 时间 · 父提交数
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(tr!(AuthorLine, info.author, info.email))
                                .small()
                                .color(pal.muted),
                        );
                        ui.label(egui::RichText::new("·").small().color(pal.muted));
                        ui.label(
                            egui::RichText::new(tr!(TimeLine, info.time))
                                .small()
                                .color(pal.muted),
                        );
                        if info.parents.len() > 1 {
                            ui.label(egui::RichText::new("·").small().color(pal.muted));
                            ui.label(
                                egui::RichText::new(tr!(MergeCommitParents, info.parents.len()))
                                    .small()
                                    .color(pal.muted),
                            );
                        }
                    });
                } else if let DiffBase::Branch { name, .. } = base {
                    ui.horizontal(|ui| {
                        back = ui::back_button(ui, t!(BackToLog), &pal).clicked();
                        refresh_diff = ui.button(icon_text(icon::REFRESH, pal.muted)).on_hover_text(t!(Reload)).clicked();
                        ui.add(egui::Label::new(tr!(WorktreeBranchDiff, name)).truncate());
                        if let (Some(file), Some(git)) = (files.get(*selected), self.git.as_ref()) {
                            let path = file.path.clone();
                            let line = self.diff.target_line().unwrap_or(0);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if let Some(r) = ide_button(ui, &pal, &self.ide, &git.root, &path, line, open_custom) {
                                    ide_result = Some(r);
                                }
                            });
                        }
                    });
                } else if let DiffBase::Between { a, b, .. } = base {
                    ui.horizontal(|ui| {
                        back = ui::back_button(ui, t!(BackToLog), &pal).clicked();
                        ui.add(egui::Label::new(tr!(CompareBetween, a.name, b.name)).truncate());
                        if let (Some(file), Some(git)) = (files.get(*selected), self.git.as_ref()) {
                            let path = file.path.clone();
                            let line = self.diff.target_line().unwrap_or(0);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if let Some(r) = ide_button(ui, &pal, &self.ide, &git.root, &path, line, open_custom) {
                                    ide_result = Some(r);
                                }
                            });
                        }
                    });
                }
                ui.separator();

                // 左侧：修改文件列表（占满剩余高度，可拖拽宽度）
                egui::Panel::left("commit_detail_files")
                    .resizable(true)
                    .default_size(250.0)
                    .min_size(160.0)
                    .max_size(420.0)
                    .frame(
                        egui::Frame::NONE
                            .fill(pal.panel_bg)
                            .inner_margin(egui::Margin::symmetric(8, 6)),
                    )
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(icon_text(icon::FILES, pal.muted).small());
                            ui.label(
                                egui::RichText::new(tr!(ChangedFiles, files.len()))
                                    .strong()
                                    .color(pal.text),
                            );
                        });
                        ui.add_space(4.0);
                        ui.separator();
                        ui.add_space(2.0);
                        if files.is_empty() {
                            ui.weak(match base {
                                DiffBase::Commit(_) => t!(NoFilesInCommit),
                                DiffBase::Branch { .. } => t!(NoDiffWithBranch),
                                DiffBase::Between { file: Some(_), .. } => t!(CompareFileMissingBoth),
                                DiffBase::Between { .. } => t!(NoDiffBetween),
                            });
                        } else {
                            egui::ScrollArea::vertical()
                                .id_salt("commit_files_scroll")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    for (index, f) in files.iter().enumerate() {
                                        let is_sel = index == *selected;
                                        let fname = f.path.rsplit('/').next().unwrap_or(&f.path);
                                        let row = egui::Button::selectable(
                                            is_sel,
                                            (
                                                icon_text(theme::file_icon(fname), pal.icon_file),
                                                egui::RichText::new(fname).color(pal.text),
                                            ),
                                        )
                                        .frame_when_inactive(false)
                                        .right_text(
                                            egui::RichText::new(f.status)
                                                .monospace()
                                                .color(status_color(&pal, f.status)),
                                        )
                                        .truncate()
                                        .min_size(egui::vec2(ui.available_width(), 26.0));
                                        if ui.add(row).on_hover_text(&f.path).clicked() {
                                            *selected = index;
                                        }
                                    }
                                });
                        }
                    });

                ui.vertical(|ui| {
                    if let Some(git) = &self.git && !files.is_empty() {
                        ui.horizontal(|ui| {
                            if let Some(next) = diff::file_nav(ui, &pal, *selected, files.len()) {
                                *selected = next;
                            }
                            ui.add(egui::Label::new(&files[*selected].path).truncate());
                            if matches!(base, DiffBase::Commit(_))
                                && let Some(git) = self.git.as_ref()
                            {
                                let path = files[*selected].path.clone();
                                let line = self.diff.target_line().unwrap_or(0);
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if let Some(r) = ide_button(ui, &pal, &self.ide, &git.root, &path, line, open_custom) {
                                        ide_result = Some(r);
                                    }
                                });
                            }
                        });
                        let file = &files[*selected];
                        let request = match base {
                            DiffBase::Commit(info) => Comparison::commit(info, file),
                            DiffBase::Branch { name, hash } => Comparison::branch(name, hash, file),
                            DiffBase::Between { a, b, .. } => Comparison::between((&a.name, &a.hash), (&b.name, &b.hash), file),
                        };
                        let outcome = self.diff.show(ui, git, request, &pal);
                        diff_error = outcome.error;
                        if outcome.compare {
                            compare_file = Some(files[*selected].path.clone());
                        }
                        if let Some((action, hunk)) = outcome.hunk {
                            hunk_request = Some((action, hunk));
                        }
                    }
                });
                if back { self.view = View::Log; }
            }
            View::Conflict { selected, content, merge, choices, expected } => {
                let mut resolve: Option<ResolveChoice> = None;
                let mut back = false;
                let mut apply_choices = false;

                ui.horizontal(|ui| {
                    back = ui::back_button(ui, t!(BackToConflictList), &pal).clicked();
                    ui.add_space(6.0);
                    ui.heading(&conflict_title);
                });
                ui.separator();
                if let Some(p) = selected {
                    ui.horizontal(|ui| {
                        ui.monospace(p.as_str());
                        ui.separator();
                        let has_blocks = merge.as_ref().is_some_and(|m| m.is_conflicted());
                        if ui.add_enabled(!has_blocks, egui::Button::new(t!(UseOurs))).clicked() {
                            resolve = Some(ResolveChoice::Ours);
                        }
                        if ui.add_enabled(!has_blocks, egui::Button::new(t!(UseTheirs))).clicked() {
                            resolve = Some(ResolveChoice::Theirs);
                        }
                        if ui.add_enabled(!has_blocks, egui::Button::new(t!(UseBoth))).clicked() {
                            resolve = Some(ResolveChoice::Both);
                        }
                    });
                    ui.separator();
                    if let Some(m) = merge.as_ref().filter(|m| m.is_conflicted()) {
                        // ── 逐块三方合并（P2-6）──
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(tr!(ConflictBlocksTitle, m.block_count()))
                                    .strong()
                                    .color(pal.text),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let any = choices.iter().any(|c| c.is_some());
                                if ui
                                    .add_enabled(any, ui::primary_button(t!(ConflictApplyChoices), &pal))
                                    .on_hover_text(t!(ConflictApplyHint))
                                    .clicked()
                                {
                                    apply_choices = true;
                                }
                            });
                        });
                        ui.add_space(4.0);
                        render_conflict_blocks(ui, m, choices, &pal);
                        ui.separator();
                        // 兼容视图：当前文件整体内容（工作区文本，含标记时以块列表为准）
                        let _ = expected;
                    } else {
                        let half = (ui.available_width() - 12.0) / 2.0;
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width(half);
                                ui.strong(t!(OursLabel));
                                egui::ScrollArea::both()
                                    .id_salt("conflict_ours")
                                    .show(ui, |ui| {
                                        let text = content.ours.as_deref().unwrap_or(t!(NotExist));
                                        for line in text.lines() {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(line).monospace().color(
                                                        pal.accent_green,
                                                    ),
                                                )
                                                .wrap_mode(egui::TextWrapMode::Extend),
                                            );
                                        }
                                    });
                            });
                            ui.separator();
                            ui.vertical(|ui| {
                                ui.set_width(half);
                                ui.strong(t!(TheirsLabel));
                                egui::ScrollArea::both()
                                    .id_salt("conflict_theirs")
                                    .show(ui, |ui| {
                                        let text = content.theirs.as_deref().unwrap_or(t!(NotExist));
                                        for line in text.lines() {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(line).monospace().color(
                                                        pal.accent_blue,
                                                    ),
                                                )
                                                .wrap_mode(egui::TextWrapMode::Extend),
                                            );
                                        }
                                    });
                            });
                        });
                    }
                } else {
                    ui.label(t!(NoConflictsToResolve));
                }

                if apply_choices {
                    self.apply_conflict_merge();
                } else if let Some(choice) = resolve {
                    self.resolve_conflict(choice);
                } else if back {
                    self.view = View::Log;
                    self.conflict_dialog = true;
                    self.refresh();
                }
            }
            View::Blame { path, lines, error } => {
                let mut back = false;
                ui.horizontal(|ui| {
                    back = ui::back_button(ui, t!(BackToLog), &pal).clicked();
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(tr!(BlameTitle, path.as_str()))
                            .strong()
                            .color(pal.text),
                    );
                    if let Some(git) = &self.git
                        && let Some(result) = ide_button(
                            ui,
                            &pal,
                            &self.ide,
                            &git.root,
                            path.as_str(),
                            self.diff.target_line().unwrap_or(0),
                            &mut open_custom_ide,
                        )
                    {
                        ide_result = Some(result);
                    }
                });
                ui.separator();
                if let Some(err) = error {
                    ui.label(egui::RichText::new(tr!(BlameFailed, err)).color(pal.diff_del));
                } else if let Some(lines) = lines {
                    if lines.is_empty() {
                        ui.weak(t!(BlameEmpty));
                    } else {
                        // 固定列宽：短哈希 / 作者 / 时间 / 行号 / 内容；只读，不可编辑
                        ui.horizontal(|ui| {
                            let h = |ui: &mut egui::Ui, w: f32, text: &str| {
                                ui.add_sized(
                                    [w, 20.0],
                                    egui::Label::new(
                                        egui::RichText::new(text).small().strong().color(pal.muted),
                                    ),
                                );
                            };
                            h(ui, 76.0, t!(BlameCommit));
                            h(ui, 110.0, t!(BlameAuthor));
                            h(ui, 120.0, t!(BlameTime));
                            h(ui, 44.0, t!(BlameLineNo));
                            ui.label(
                                egui::RichText::new(t!(BlameContent)).small().strong().color(pal.muted),
                            );
                        });
                        ui.separator();
                        egui::ScrollArea::both()
                            .id_salt("blame_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                for l in lines {
                                    ui.horizontal(|ui| {
                                        ui.add_sized(
                                            [76.0, 20.0],
                                            egui::Label::new(
                                                egui::RichText::new(&l.short).monospace().small().color(pal.muted),
                                            )
                                            .truncate(),
                                        );
                                        ui.add_sized(
                                            [110.0, 20.0],
                                            egui::Label::new(
                                                egui::RichText::new(&l.author).small().color(pal.text),
                                            )
                                            .truncate(),
                                        );
                                        ui.add_sized(
                                            [120.0, 20.0],
                                            egui::Label::new(
                                                egui::RichText::new(&l.time).small().color(pal.muted),
                                            )
                                            .truncate(),
                                        );
                                        ui.add_sized(
                                            [44.0, 20.0],
                                            egui::Label::new(
                                                egui::RichText::new(l.line.to_string())
                                                    .monospace()
                                                    .small()
                                                    .color(pal.muted),
                                            ),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(&l.text).monospace().small().color(pal.text),
                                            )
                                            .wrap_mode(egui::TextWrapMode::Extend),
                                        );
                                    });
                                }
                            });
                    }
                } else {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.weak(t!(BlameLoading));
                    });
                }
                if back {
                    self.view = View::Log;
                }
            }
            View::Log => {
                if log_toolbar(ui, self, &pal) {
                    self.refresh();
                }
                if let Some(err) = &self.log_search_error {
                    ui.horizontal(|ui| {
                        ui.label(icon_text(icon::WARNING, pal.diff_del).small());
                        ui.label(egui::RichText::new(err).small().color(pal.diff_del));
                    });
                }
                ui.separator();
                let (cmd, load_more) = if self.log_view.is_empty() && !self.commits.is_empty() {
                    ui.add_space(12.0);
                    ui.weak(t!(NoMatchingCommits));
                    (None, false)
                } else if self.commits.is_empty() {
                    ui.add_space(12.0);
                    ui.weak(t!(NoCommits));
                    (None, false)
                } else {
                    log_view::draw_log_list(
                        ui,
                        &self.commits,
                        &self.log_view,
                        &self.log_graph,
                        &mut self.log_list,
                        &pal,
                    )
                };
                if load_more {
                    self.load_more_log();
                }
                match cmd {
                    Some(LogCmd::Open(h)) => self.open_commit(&h),
                    Some(LogCmd::Compare(h)) => self.open_compare_dialog(Some(&h), None),
                    Some(LogCmd::Merge(h)) => self.open_merge_dialog(&h, Some(&h)),
                    Some(LogCmd::Tag(h)) => self.open_tag_dialog(&h, Some(&h)),
                    Some(LogCmd::CherryPick(h)) => {
                        self.git_op(t!(CherryPickDone), |g| g.cherry_pick(&h))
                    }
                    Some(LogCmd::Revert(h)) => self.git_op(t!(RevertDone), |g| g.revert(&h)),
                    Some(LogCmd::Reset(h, ResetMode::Hard)) => {
                        self.confirm_reset = Some((h, ResetMode::Hard));
                    }
                    Some(LogCmd::Reset(h, mode)) => {
                        let action = if matches!(mode, ResetMode::Soft) {
                            t!(ResetSoft)
                        } else {
                            t!(ResetMixed)
                        };
                        let label = tr!(ResetDone, action, &h[..7.min(h.len())]);
                        self.git_op(&label, |g| g.reset(&h, mode));
                    }
                    None => {}
                }
            }
        });
        if let Some(error) = diff_error {
            self.log_error(tr!(DiffFailed, error));
        }
        if let Some(result) = ide_result {
            match result {
                Ok(msg) => self.log_info(msg),
                Err(e) => self.log_error(e),
            }
        }
        if open_custom_ide {
            self.ide_custom = Some(
                self.ide
                    .custom_command
                    .clone()
                    .unwrap_or_else(|| r#"code --goto "{path}:{line}""#.to_owned()),
            );
        }
        if let Some(path) = compare_file {
            self.open_compare_dialog(None, Some(path));
        }
        if let Some((action, request)) = hunk_request {
            self.apply_hunk_request(action, request);
        }
        if refresh_diff { self.refresh(); }
        if !matches!(self.view, View::WorkDiff { .. } | View::Compare { .. } | View::Blame { .. }) {
            self.diff.invalidate();
        }

        // 比较两个版本对话框
        if let Some(mut dlg) = self.compare_dialog.take() {
            let mut cancelled = false;
            let mut submitted = false;
            let modal = ui::dialog_modal(egui::Id::new("dlg_compare_revs"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(460.0);
                let title = if dlg.file.is_some() { t!(CompareFileTitle) } else { t!(CompareTitle) };
                ui::dialog_header(ui, icon::GIT_DIFF, pal.accent_blue, title, &pal);
                if let Some(path) = &dlg.file {
                    ui::form_row(ui, t!(CompareFileLabel), &pal, |ui| {
                        ui.add(egui::Label::new(egui::RichText::new(path).monospace().color(pal.text)).truncate());
                    });
                    ui.add_space(8.0);
                }
                compare_version_row(ui, t!(CompareVersionA), &mut dlg, 0, &pal);
                ui.add_space(8.0);
                compare_version_row(ui, t!(CompareVersionB), &mut dlg, 1, &pal);
                if let Some(err) = &dlg.error {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(err).small().color(pal.diff_del));
                }
                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancelled = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let can = !dlg.a.trim().is_empty() && !dlg.b.trim().is_empty();
                        if ui.add_enabled(can, ui::primary_button(t!(Confirm), &pal)).clicked() || (can && enter) {
                            submitted = true;
                        }
                    });
                });
            });
            if modal.should_close() && !submitted {
                cancelled = true;
            }
            if submitted {
                dlg.error = None;
                self.compare_dialog = Some(dlg);
                self.submit_compare();
            } else if !cancelled {
                self.compare_dialog = Some(dlg);
            }
        }

        // 自定义外部编辑器命令
        if let Some(mut command) = self.ide_custom.take() {
            let mut cancelled = false;
            let mut saved = false;
            let modal = ui::dialog_modal(egui::Id::new("dlg_ide_custom"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(480.0);
                ui::dialog_header(ui, icon::FILE_CODE, pal.accent_blue, t!(IdeCustomTitle), &pal);
                ui::hint(ui, t!(IdeCustomHint), &pal);
                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::singleline(&mut command)
                        .desired_width(f32::INFINITY)
                        .hint_text(r#"code --goto "{path}:{line}""#),
                );
                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancelled = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let can = !command.trim().is_empty();
                        if ui.add_enabled(can, ui::primary_button(t!(Save), &pal)).clicked() || (can && enter) {
                            saved = true;
                        }
                    });
                });
            });
            if modal.should_close() && !saved {
                cancelled = true;
            }
            if saved {
                let value = Some(command.clone()).filter(|c| !c.trim().is_empty());
                match self.ide.save_custom(&self.ide_path, value) {
                    Ok(()) => self.log_info(t!(IdeCustomSaved)),
                    Err(e) => {
                        self.log_error(e);
                        self.ide_custom = Some(command);
                    }
                }
            } else if !cancelled {
                self.ide_custom = Some(command);
            }
        }

        // 逐文件丢弃修改 / 删除未跟踪文件的确认弹窗（不可撤销）
        if let Some((delete_untracked, path)) = self.confirm_discard_file.take() {
            let mut confirmed = false;
            let mut cancelled = false;
            let modal = ui::dialog_modal(egui::Id::new("dlg_discard_file"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(420.0);
                let (title, body, button) = if delete_untracked {
                    (
                        t!(ConfirmDeleteUntrackedTitle),
                        tr!(ConfirmDeleteUntrackedBody, path),
                        t!(ConfirmDeleteFileButton),
                    )
                } else {
                    (
                        t!(ConfirmDiscardFileTitle),
                        tr!(ConfirmDiscardFileBody, path),
                        t!(ConfirmDiscardFileButton),
                    )
                };
                ui::dialog_header(ui, icon::WARNING, pal.diff_del, title, &pal);
                ui.label(egui::RichText::new(body).color(pal.text));
                ui.add_space(6.0);
                ui.label(egui::RichText::new(&path).monospace().small().color(pal.muted));
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancelled = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ui::danger_button(button, &pal)).clicked() {
                            confirmed = true;
                        }
                    });
                });
            });
            if modal.should_close() && !confirmed {
                cancelled = true;
            }
            if confirmed {
                self.commit_change_list_action(delete_untracked, &path);
            } else if !cancelled {
                self.confirm_discard_file = Some((delete_untracked, path));
            }
        }

        // 文件树右键丢弃修改的确认弹窗（与更改列表共用危险样式）
        if let Some(path) = self.confirm_discard_tree.take() {
            let mut confirmed = false;
            let mut cancelled = false;
            let modal = ui::dialog_modal(egui::Id::new("dlg_discard_tree"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(420.0);
                ui::dialog_header(ui, icon::WARNING, pal.diff_del, t!(ConfirmDiscardFileTitle), &pal);
                ui.label(egui::RichText::new(tr!(ConfirmDiscardFileBody, path)).color(pal.text));
                ui.add_space(6.0);
                ui.label(egui::RichText::new(&path).monospace().small().color(pal.muted));
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancelled = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ui::danger_button(t!(ConfirmDiscardFileButton), &pal)).clicked() {
                            confirmed = true;
                        }
                    });
                });
            });
            if modal.should_close() && !confirmed {
                cancelled = true;
            }
            if confirmed {
                self.commit_change_list_action(false, &path);
            } else if !cancelled {
                self.confirm_discard_tree = Some(path);
            }
        }

        // 还原差异块确认（丢弃工作区内容不可撤销）
        if let Some((count, request)) = self.confirm_discard.take() {
            let mut confirmed = false;
            let mut cancelled = false;
            let path = request.comparison.paths[1].clone();
            let all = count >= request.changes.len() && !request.changes.is_empty();
            let modal = ui::dialog_modal(egui::Id::new("dlg_discard_hunk"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(420.0);
                ui::dialog_header(ui, icon::WARNING, pal.diff_del, t!(ConfirmDiscardHunkTitle), &pal);
                let body = if all {
                    tr!(ConfirmDiscardHunkAllBody, count)
                } else {
                    tr!(ConfirmDiscardHunkBody, count)
                };
                ui.label(egui::RichText::new(body).color(pal.text));
                ui.add_space(6.0);
                ui.label(egui::RichText::new(path).monospace().small().color(pal.muted));
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancelled = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ui::danger_button(t!(ConfirmDiscardButton), &pal)).clicked() {
                            confirmed = true;
                        }
                    });
                });
            });
            if modal.should_close() && !confirmed {
                cancelled = true;
            }
            if confirmed {
                self.commit_hunk_request(BlockAction::Discard, &request);
            } else if !cancelled {
                self.confirm_discard = Some((count, request));
            }
        }

        // 分支新建 / 重命名对话框
        if let Some(dlg) = self.branch_dialog.take() {
            let mut done: Option<Result<String, String>> = None;
            match dlg {
                BranchDialog::NewBranch { base, mut name } => {
                    let mut cancelled = false;
                    ui::dialog_modal(egui::Id::new("dlg_new_branch"), &pal).show(ui.ctx(), |ui| {
                        ui.set_min_width(380.0);
                        ui::dialog_header(ui, icon::GIT_BRANCH, pal.accent_green, t!(NewBranchTitle), &pal);
                        ui::form_row(ui, t!(SourceBranch), &pal, |ui| {
                            ui.label(egui::RichText::new(&base).monospace().color(pal.text));
                        });
                        ui.add_space(6.0);
                        ui::form_row(ui, t!(NewBranchName), &pal, |ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut name)
                                    .desired_width(f32::INFINITY)
                                    .hint_text(t!(BranchNameHint)),
                            );
                        });
                        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        ui::dialog_footer(ui, |ui| {
                            if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                                cancelled = true;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let can = !name.trim().is_empty() && name.trim() != base;
                                if ui
                                    .add_enabled(can, ui::primary_button(t!(Create), &pal))
                                    .clicked()
                                    || (can && enter)
                                {
                                    done = Some(Ok(name.trim().to_string()));
                                }
                            });
                        });
                    });
                    if let Some(Ok(new_name)) = done.clone() {
                        // 先用 git check-ref-format 校验名称，避免把非法名 / 选项参数传给 git branch
                        let valid = self
                            .git
                            .as_ref()
                            .map(|g| g.validate_branch_name(&new_name));
                        match valid {
                            Some(Ok(())) => {
                                let msg = tr!(BranchCreated, new_name);
                                self.git_op(&msg, |g| g.create_branch_at(&new_name, &base));
                            }
                            Some(Err(e)) => self.log_error(tr!(CreateBranchFailed, e)),
                            None => {}
                        }
                    } else if !cancelled {
                        self.branch_dialog = Some(BranchDialog::NewBranch { base, name });
                    }
                    if let Some(Err(e)) = done {
                        self.log_error(tr!(CreateBranchFailed, e));
                    }
                }
                BranchDialog::Rename { old, mut name } => {
                    let mut cancelled = false;
                    ui::dialog_modal(egui::Id::new("dlg_rename_branch"), &pal).show(ui.ctx(), |ui| {
                        ui.set_min_width(380.0);
                        ui::dialog_header(ui, icon::GIT_BRANCH, pal.accent_green, t!(RenameBranchTitle), &pal);
                        ui::form_row(ui, t!(OldBranchName), &pal, |ui| {
                            ui.label(egui::RichText::new(&old).monospace().color(pal.text));
                        });
                        ui.add_space(6.0);
                        ui::form_row(ui, t!(NewName), &pal, |ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut name)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        ui::dialog_footer(ui, |ui| {
                            if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                                cancelled = true;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let can = !name.trim().is_empty() && name.trim() != old;
                                if ui
                                    .add_enabled(can, ui::primary_button(t!(Rename), &pal))
                                    .clicked()
                                    || (can && enter)
                                {
                                    done = Some(Ok(name.trim().to_string()));
                                }
                            });
                        });
                    });
                    if let Some(Ok(new_name)) = done {
                        let valid = self
                            .git
                            .as_ref()
                            .map(|g| g.validate_branch_name(&new_name));
                        match valid {
                            Some(Ok(())) => {
                                let msg = tr!(BranchRenamed, old, new_name);
                                self.git_op(&msg, |g| g.rename_branch(&old, &new_name));
                            }
                            Some(Err(e)) => self.log_error(tr!(RenameBranchFailed, e)),
                            None => {}
                        }
                    } else if !cancelled {
                        self.branch_dialog = Some(BranchDialog::Rename { old, name });
                    }
                }
            }
        }

        // 主密码弹窗
        if self.vault_prompt.is_some() {
            let mut submit = false;
            let mut cancel = false;
            let mut prompt = self.vault_prompt.clone().unwrap();
            let is_create = matches!(prompt, VaultPrompt::Create { .. });
            ui::dialog_modal(egui::Id::new("vault_prompt"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(400.0);
                ui::dialog_header(
                    ui,
                    icon::CHECK,
                    pal.accent_blue,
                    if is_create {
                        t!(NewCredentialCreateTitle)
                    } else {
                        t!(UnlockVaultTitle)
                    },
                    &pal,
                );
                match &mut prompt {
                    VaultPrompt::Create { pass, confirm } => {
                        ui::hint(
                            ui,
                            t!(VaultCreateHint),
                            &pal,
                        );
                        ui.add_space(8.0);
                        ui::form_row(ui, t!(MasterPassword), &pal, |ui| {
                            ui.add(
                                egui::TextEdit::singleline(pass)
                                    .password(true)
                                    .hint_text(t!(MasterPasswordMinHint))
                                    .desired_width(f32::INFINITY),
                            );
                        });
                        ui.add_space(6.0);
                        ui::form_row(ui, t!(ConfirmPassword), &pal, |ui| {
                            ui.add(
                                egui::TextEdit::singleline(confirm)
                                    .password(true)
                                    .hint_text(t!(ConfirmPasswordHint))
                                    .desired_width(f32::INFINITY),
                            );
                        });
                    }
                    VaultPrompt::Unlock { pass } => {
                        ui::hint(ui, t!(VaultUnlockHint), &pal);
                        ui.add_space(8.0);
                        ui::form_row(ui, t!(MasterPassword), &pal, |ui| {
                            ui.add(
                                egui::TextEdit::singleline(pass)
                                    .password(true)
                                    .hint_text(t!(MasterPassword))
                                    .desired_width(f32::INFINITY),
                            );
                        });
                    }
                }
                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancel = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ui::primary_button(t!(Confirm), &pal)).clicked() {
                            submit = true;
                        }
                    });
                });
            });
            if cancel {
                self.vault_prompt = None;
                self.pending_auth = None;
                self.after_unlock = None;
            } else if submit {
                self.vault_prompt = Some(prompt);
                self.submit_vault_prompt();
                if self.vault_prompt.is_none() {
                    self.retry_pending_auth();
                }
            } else {
                self.vault_prompt = Some(prompt);
            }
        }

        // 远程认证弹窗（push/pull 需要凭据时）
        if self.pending_auth.is_some() {
            let mut auth = self.pending_auth.clone().unwrap();
            let mut submit = false;
            let mut cancel = false;
            ui::dialog_modal(egui::Id::new("auth_prompt"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(440.0);
                ui::dialog_header(
                    ui,
                    icon::CHECK,
                    pal.accent_blue,
                    tr!(AuthRequiredHeader, auth.op.label()),
                    &pal,
                );
                egui::Frame::NONE
                    .fill(pal.muted.gamma_multiply(0.10))
                    .corner_radius(egui::CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        egui::Grid::new("auth_info_grid")
                            .num_columns(2)
                            .spacing([14.0, 4.0])
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(t!(AuthHost)).color(pal.muted));
                                ui.label(egui::RichText::new(&auth.host).monospace().color(pal.text));
                                ui.end_row();
                                ui.label(egui::RichText::new(t!(Branch)).color(pal.muted));
                                ui.label(egui::RichText::new(&auth.branch).monospace().color(pal.text));
                                ui.end_row();
                            });
                    });
                ui.add_space(10.0);
                ui::form_row(ui, t!(Username), &pal, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut auth.username)
                            .desired_width(f32::INFINITY)
                            .hint_text(t!(Username)),
                    );
                });
                ui.add_space(6.0);
                ui::form_row(ui, t!(PasswordToken), &pal, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut auth.password)
                            .password(true)
                            .desired_width(f32::INFINITY)
                            .hint_text(t!(PasswordOrTokenHint)),
                    );
                });
                ui.add_space(6.0);
                ui::form_row(ui, t!(FormKind), &pal, |ui| {
                    egui::ComboBox::from_id_salt("auth_kind")
                        .selected_text(auth.kind.label())
                        .width(180.0)
                        .show_ui(ui, |ui| {
                            for k in [
                                CredentialKind::UsernamePassword,
                                CredentialKind::Token,
                                CredentialKind::SshPassphrase,
                            ] {
                                ui.selectable_value(&mut auth.kind, k, k.label());
                            }
                        });
                });
                ui.add_space(8.0);
                ui.checkbox(&mut auth.remember, t!(RememberCred));
                if auth.remember && !self.vault.is_unlocked() {
                    ui.add_space(2.0);
                    ui::hint(
                        ui,
                        t!(VaultUnlockBeforeAuthHint),
                        &pal,
                    );
                }
                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancel = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ui::primary_button(t!(Confirm), &pal)).clicked() {
                            submit = true;
                        }
                    });
                });
            });
            if cancel {
                self.pending_auth = None;
            } else if submit {
                self.pending_auth = Some(auth);
                self.submit_auth();
            } else {
                self.pending_auth = Some(auth);
            }
        }

        // 合并对话框
        if let Some(mut dlg) = self.merge_dialog.take() {
            let mut cancelled = false;
            let mut submitted = false;
            let modal = ui::dialog_modal(egui::Id::new("dlg_merge"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(400.0);
                ui::dialog_header(ui, icon::GIT_MERGE, pal.accent_blue, t!(MergeDialogTitle), &pal);
                ui::form_row(ui, t!(MergeTargetLabel), &pal, |ui| {
                    ui.label(egui::RichText::new(&dlg.target_label).monospace().color(pal.text));
                });
                ui.add_space(6.0);
                ui::form_row(ui, t!(MergeModeLabel), &pal, |ui| {
                    egui::ComboBox::from_id_salt("merge_mode")
                        .selected_text(match dlg.mode {
                            MergeMode::Default => t!(MergeModeDefault),
                            MergeMode::FfOnly => t!(MergeModeFfOnly),
                            MergeMode::NoFf => t!(MergeModeNoFf),
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut dlg.mode, MergeMode::Default, t!(MergeModeDefault));
                            ui.selectable_value(&mut dlg.mode, MergeMode::FfOnly, t!(MergeModeFfOnly));
                            ui.selectable_value(&mut dlg.mode, MergeMode::NoFf, t!(MergeModeNoFf));
                        });
                });
                ui.add_space(8.0);
                ui::hint(
                    ui,
                    tr!(MergeInto, dlg.target_label, self.current_branch),
                    &pal,
                );
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancelled = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ui::primary_button(t!(Confirm), &pal)).clicked() {
                            submitted = true;
                        }
                    });
                });
            });
            if modal.should_close() && !submitted {
                cancelled = true;
            }
            if submitted {
                let target = dlg.target.clone();
                let mode = dlg.mode;
                self.do_merge(target, mode);
            } else if !cancelled {
                self.merge_dialog = Some(dlg);
            }
        }

        // 变基对话框
        if let Some(dlg) = self.rebase_dialog.take() {
            let mut cancelled = false;
            let mut submitted = false;
            let modal = ui::dialog_modal(egui::Id::new("dlg_rebase"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(420.0);
                ui::dialog_header(ui, icon::GIT_COMMIT, pal.accent_blue, t!(RebaseDialogTitle), &pal);
                ui::form_row(ui, t!(RebaseOntoLabel), &pal, |ui| {
                    ui.label(egui::RichText::new(&dlg.target).monospace().color(pal.text));
                });
                ui.add_space(8.0);
                ui::danger_banner(
                    ui,
                    tr!(RebaseConfirmBody, self.current_branch, dlg.target),
                    &pal,
                );
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancelled = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ui::primary_button(t!(Confirm), &pal)).clicked() {
                            submitted = true;
                        }
                    });
                });
            });
            if modal.should_close() && !submitted {
                cancelled = true;
            }
            if submitted {
                let target = dlg.target.clone();
                self.do_rebase(target);
            } else if !cancelled {
                self.rebase_dialog = Some(dlg);
            }
        }

        // 创建标签对话框
        if let Some(mut dlg) = self.tag_dialog.take() {
            let mut cancelled = false;
            let mut submitted = false;
            let modal = ui::dialog_modal(egui::Id::new("dlg_tag"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(400.0);
                ui::dialog_header(ui, icon::TAG, pal.accent_blue, t!(TagDialogTitle), &pal);
                ui::form_row(ui, t!(TagTargetLabel), &pal, |ui| {
                    ui.label(egui::RichText::new(&dlg.target_label).monospace().color(pal.text));
                });
                ui.add_space(6.0);
                ui::form_row(ui, t!(TagNameLabel), &pal, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut dlg.name)
                            .desired_width(f32::INFINITY)
                            .hint_text(t!(TagNameHint)),
                    );
                });
                ui.add_space(6.0);
                ui::form_row(ui, t!(TagMessageLabel), &pal, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut dlg.message)
                            .desired_width(f32::INFINITY)
                            .hint_text(t!(TagMessageHint)),
                    );
                });
                if let Some(err) = &dlg.error {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(err).small().color(pal.diff_del));
                }
                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancelled = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let can = !dlg.name.trim().is_empty();
                        if ui.add_enabled(can, ui::primary_button(t!(Create), &pal)).clicked() || (can && enter) {
                            submitted = true;
                        }
                    });
                });
            });
            if modal.should_close() && !submitted {
                cancelled = true;
            }
            if submitted {
                let name = dlg.name.trim().to_string();
                let message = dlg.message.trim().to_string();
                let target = dlg.target.clone();
                let valid = self.git.as_ref().map(|g| g.validate_tag_name(&name));
                match valid {
                    Some(Ok(())) => {
                        self.git_op(&tr!(TagCreated, name), |g| {
                            g.create_tag(&name, &target, (!message.is_empty()).then_some(message.as_str()))
                        });
                    }
                    Some(Err(e)) => {
                        dlg.error = Some(e);
                        self.tag_dialog = Some(dlg);
                    }
                    None => {}
                }
            } else if !cancelled {
                self.tag_dialog = Some(dlg);
            }
        }

        // 检出标签确认（进入游离 HEAD）
        if let Some(name) = self.confirm_checkout_tag.take() {
            let mut confirmed = false;
            let mut cancelled = false;
            let modal = ui::dialog_modal(egui::Id::new("dlg_checkout_tag"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(420.0);
                ui::dialog_header(ui, icon::TAG, pal.accent_blue, t!(TagCheckoutTitle), &pal);
                ui.label(egui::RichText::new(tr!(TagCheckoutBody, name)).color(pal.text));
                ui.add_space(6.0);
                ui.label(egui::RichText::new(&name).monospace().small().color(pal.muted));
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancelled = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ui::primary_button(t!(ConfirmCheckoutTagButton), &pal)).clicked() {
                            confirmed = true;
                        }
                    });
                });
            });
            if modal.should_close() && !confirmed {
                cancelled = true;
            }
            if confirmed {
                self.git_op(&tr!(TagCheckoutDone, name), |g| g.checkout_tag(&name));
            } else if !cancelled {
                self.confirm_checkout_tag = Some(name);
            }
        }

        // 强制推送确认（红色警示）
        if let Some(branch) = self.confirm_force_push.take() {
            let mut confirmed = false;
            let mut cancelled = false;
            let modal = ui::dialog_modal(egui::Id::new("dlg_force_push"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(420.0);
                ui::dialog_header(ui, icon::WARNING, pal.diff_del, t!(ForcePushConfirmTitle), &pal);
                ui.label(egui::RichText::new(tr!(ForcePushConfirmBody, branch)).color(pal.text));
                ui.add_space(8.0);
                ui::danger_banner(ui, t!(ForcePushWarning), &pal);
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancelled = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ui::danger_button(t!(ConfirmForcePushButton), &pal)).clicked() {
                            confirmed = true;
                        }
                    });
                });
            });
            if modal.should_close() && !confirmed {
                cancelled = true;
            }
            if confirmed {
                let is_current = branch == self.current_branch;
                self.start_remote_op(RemoteOp::ForcePush, &branch, is_current);
            } else if !cancelled {
                self.confirm_force_push = Some(branch);
            }
        }

        // 删除 stash 确认
        if let Some(index) = self.confirm_stash_drop.take() {
            let mut confirmed = false;
            let mut cancelled = false;
            let name = format!("stash@{{{index}}}");
            let modal = ui::dialog_modal(egui::Id::new("dlg_stash_drop"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(400.0);
                ui::dialog_header(ui, icon::WARNING, pal.diff_del, t!(StashConfirmDropTitle), &pal);
                ui.label(egui::RichText::new(tr!(StashConfirmDropBody, name)).color(pal.text));
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancelled = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ui::danger_button(t!(StashDrop), &pal)).clicked() {
                            confirmed = true;
                        }
                    });
                });
            });
            if modal.should_close() && !confirmed {
                cancelled = true;
            }
            if confirmed {
                self.stash_drop(index);
            } else if !cancelled {
                self.confirm_stash_drop = Some(index);
            }
        }

        // Stash 管理窗口
        if self.stash_open {
            let mut open = self.stash_open;
            let frame = ui::dialog_frame(&pal).inner_margin(egui::Margin::symmetric(14, 10));
            let mut action: Option<(usize, u8)> = None; // (index, 0=apply 1=pop 2=drop 3=diff)
            egui::Window::new(ui::window_title(icon::GIT_COMMIT, t!(StashTitle), &pal))
                .id(egui::Id::new("stash_manager"))
                .open(&mut open)
                .frame(frame)
                .default_size([560.0, 360.0])
                .resizable(true)
                .collapsible(false)
                .show(ui.ctx(), |ui| {
                    ui::card_frame(&pal).show(ui, |ui| {
                        ui::card_title(ui, t!(StashPush), &pal);
                        ui::form_row(ui, t!(StashPushLabel), &pal, |ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.stash_message)
                                    .desired_width(f32::INFINITY)
                                    .hint_text(t!(StashPushHint)),
                            );
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.stash_include_untracked, t!(StashIncludeUntracked));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.add(ui::primary_button(t!(StashPush), &pal)).clicked() {
                                    self.stash_push();
                                }
                            });
                        });
                    });
                    ui.add_space(6.0);
                    if self.stash_list.is_empty() {
                        ui.weak(t!(StashEmpty));
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("stash_list_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                for s in &self.stash_list {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new(&s.name)
                                                .monospace()
                                                .small()
                                                .color(pal.accent_blue),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(&s.message).color(pal.text),
                                            )
                                            .truncate(),
                                        );
                                        ui.label(
                                            egui::RichText::new(&s.time).small().color(pal.muted),
                                        );
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            if ui.small_button(t!(StashDrop)).clicked() {
                                                action = Some((s.index, 2));
                                            }
                                            if ui.small_button(t!(StashPop)).clicked() {
                                                action = Some((s.index, 1));
                                            }
                                            if ui.small_button(t!(StashApply)).clicked() {
                                                action = Some((s.index, 0));
                                            }
                                            if ui.small_button(t!(MenuViewCommit)).clicked() {
                                                action = Some((s.index, 3));
                                            }
                                        });
                                    });
                                    ui.separator();
                                }
                            });
                    }
                });
            self.stash_open = open;
            if let Some((index, kind)) = action {
                match kind {
                    0 => self.stash_apply_or_pop(index, false),
                    1 => self.stash_apply_or_pop(index, true),
                    2 => self.confirm_stash_drop = Some(index),
                    3 => {
                        self.stash_diff = Some(index);
                        self.stash_open = false;
                        self.open_between(
                            DiffRev {
                                name: format!("stash@{{{index}}}~1"),
                                hash: self
                                    .git
                                    .as_ref()
                                    .and_then(|g| g.resolve_commit(&format!("stash@{{{index}}}^1")).ok())
                                    .unwrap_or_default(),
                            },
                            DiffRev {
                                name: format!("stash@{{{index}}}"),
                                hash: self
                                    .git
                                    .as_ref()
                                    .and_then(|g| g.resolve_commit(&format!("stash@{{{index}}}")).ok())
                                    .unwrap_or_default(),
                            },
                            None,
                        );
                    }
                    _ => {}
                }
            }
        }

        // 凭证管理窗口
        show_cred_manager(ui.ctx(), self, &pal);

        // 远程仓库管理窗口
        if self.remote_manager_open {
            let mut open = self.remote_manager_open;
            let frame = ui::dialog_frame(&pal).inner_margin(egui::Margin::symmetric(14, 10));
            egui::Window::new(ui::window_title(icon::GIT_BRANCH, t!(RemotesTitle), &pal))
                .id(egui::Id::new("remote_manager"))
                .open(&mut open)
                .frame(frame)
                .default_size([560.0, 320.0])
                .resizable(true)
                .collapsible(false)
                .show(ui.ctx(), |ui| {
                    if ui
                        .button(tr!(AddNew, icon::PLUS))
                        .clicked()
                    {
                        self.remote_edit = Some(RemoteEdit {
                            old_name: None,
                            name: String::new(),
                            url: String::new(),
                        });
                    }
                    ui.label(tr!(RemoteCount, self.remotes.len()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(t!(FetchAllPrune))
                            .on_hover_text(t!(FetchAllPruneTip))
                            .clicked()
                        {
                            self.start_remote_op(RemoteOp::FetchPrune, "", false);
                        }
                        if ui.button(t!(OpUpdate)).clicked() {
                            self.start_remote_op(RemoteOp::FetchAll, "", false);
                        }
                    });
                    ui.separator();

                    // 编辑表单
                    if self.remote_edit.is_some() {
                        let mut edit = self.remote_edit.clone().unwrap();
                        let title = match &edit.old_name {
                            Some(old) => tr!(EditRemoteOld, old),
                            None => t!(NewRemoteTitle).to_string(),
                        };
                        let mut save = false;
                        let mut cancel = false;
                        ui::card_frame(&pal).show(ui, |ui| {
                            ui::card_title(ui, title, &pal);
                            egui::Grid::new("remote_edit_grid")
                                .num_columns(2)
                                .spacing([10.0, 6.0])
                                .show(ui, |ui| {
                                    ui.label(t!(FormName));
                                    ui.add(
                                        egui::TextEdit::singleline(&mut edit.name)
                                            .desired_width(360.0)
                                            .hint_text(t!(RemoteNameHint)),
                                    );
                                    ui.end_row();
                                    ui.label(t!(FormRemoteUrl));
                                    ui.add(
                                        egui::TextEdit::singleline(&mut edit.url)
                                            .desired_width(360.0)
                                            .hint_text(t!(RemoteUrlHint)),
                                    );
                                    ui.end_row();
                                });
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                let can = !edit.name.trim().is_empty() && !edit.url.trim().is_empty();
                                if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                                    cancel = true;
                                }
                                if ui
                                    .add_enabled(can, ui::primary_button(t!(Save), &pal))
                                    .clicked()
                                {
                                    save = true;
                                }
                            });
                        });
                        if save {
                            let name = edit.name.trim().to_string();
                            let url = edit.url.trim().to_string();
                            let old = edit.old_name.clone();
                            self.remote_edit = None;
                            match old {
                                None => self.git_op(&tr!(RemoteAdded, name), |g| {
                                    g.add_remote(&name, &url)
                                }),
                                Some(old) => {
                                    let result = match &self.git {
                                        Some(git) => {
                                            let renamed = if old != name {
                                                git.rename_remote(&old, &name)
                                            } else {
                                                Ok(())
                                            };
                                            renamed.and_then(|_| git.set_remote_url(&name, &url))
                                        }
                                        None => Ok(()),
                                    };
                                    match result {
                                        Ok(()) => {
                                            self.log_info(tr!(RemoteUpdated, name));
                                            self.refresh();
                                        }
                                        Err(e) => self.log_error(tr!(UpdateRemoteFailed, e)),
                                    }
                                }
                            }
                        } else if cancel {
                            self.remote_edit = None;
                        } else {
                            self.remote_edit = Some(edit);
                        }
                        ui.add_space(4.0);
                        ui.separator();
                        ui.add_space(4.0);
                    }

                    // 远程列表：名称 + 远程地址
                    let mut edit_target: Option<(String, String)> = None;
                    let mut remove_target: Option<String> = None;
                    egui::ScrollArea::vertical()
                        .id_salt("remote_manager_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if self.remotes.is_empty() {
                                ui.weak(t!(NoRemotes));
                            } else {
                                egui::Grid::new("remote_grid")
                                    .num_columns(3)
                                    .striped(true)
                                    .spacing([16.0, 6.0])
                                    .show(ui, |ui| {
                                        ui.label(egui::RichText::new(t!(Name)).strong().color(pal.text));
                                        ui.label(egui::RichText::new(t!(RemoteUrl)).strong().color(pal.text));
                                        ui.label(egui::RichText::new(t!(Actions)).strong().color(pal.text));
                                        ui.end_row();
                                        for (name, url) in &self.remotes {
                                            ui.monospace(name);
                                            ui.label(url);
                                            ui.horizontal(|ui| {
                                                if ui.small_button(t!(Edit)).clicked() {
                                                    edit_target = Some((name.clone(), url.clone()));
                                                }
                                                if ui
                                                    .add(
                                                        egui::Button::new(
                                                            egui::RichText::new(t!(Remove)).color(pal.diff_del),
                                                        )
                                                        .small(),
                                                    )
                                                    .clicked()
                                                {
                                                    remove_target = Some(name.clone());
                                                }
                                            });
                                            ui.end_row();
                                        }
                                    });
                            }
                        });
                    if let Some((name, url)) = edit_target {
                        self.remote_edit = Some(RemoteEdit {
                            old_name: Some(name.clone()),
                            name,
                            url,
                        });
                    }
                    if let Some(name) = remove_target {
                        self.git_op(&tr!(RemoteRemoved, name), |g| g.remove_remote(&name));
                    }
                });
            self.remote_manager_open = open;
        }

        // Reset --hard 确认弹窗
        if let Some((hash, mode)) = self.confirm_reset.clone() {
            let mut confirmed = false;
            let mut cancelled = false;
            ui::dialog_modal(egui::Id::new("confirm_reset"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(420.0);
                ui::dialog_header(ui, icon::WARNING, pal.diff_del, t!(ConfirmHardReset), &pal);
                ui.label(tr!(HardResetBody, &hash[..7.min(hash.len())]));
                ui.add_space(8.0);
                ui::danger_banner(ui, t!(HardResetWarning), &pal);
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::secondary_button(t!(Cancel), &pal)).clicked() {
                        cancelled = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(ui::danger_button(t!(ConfirmHardResetButton), &pal)).clicked() {
                            confirmed = true;
                        }
                    });
                });
            });
            if confirmed {
                self.confirm_reset = None;
                self.git_op(t!(HardResetDone), |g| g.reset(&hash, mode));
            } else if cancelled {
                self.confirm_reset = None;
            }
        }

        // 冲突列表弹窗
        if self.conflict_dialog && (!self.conflicts.is_empty() || self.op_in_progress.is_some()) {
            let title = self.conflict_title();
            let mut resolve_file: Option<String> = None;
            let mut rollback = false;
            let mut continue_op = false;
            let mut skip_rebase = false;
            ui::dialog_modal(egui::Id::new("conflict_dialog"), &pal).show(ui.ctx(), |ui| {
                ui.set_min_width(460.0);
                ui::dialog_header(ui, icon::GIT_MERGE, pal.diff_del, title, &pal);
                if self.conflicts.is_empty() {
                    egui::Frame::NONE
                        .fill(pal.accent_green.gamma_multiply(0.12))
                        .stroke(egui::Stroke::new(1.0, pal.accent_green.gamma_multiply(0.5)))
                        .corner_radius(egui::CornerRadius::same(5))
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(icon_text(icon::INFO, pal.accent_green));
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new(t!(AllConflictsResolved))
                                        .color(pal.accent_green),
                                );
                            });
                        });
                } else {
                    ui.label(tr!(ConflictCount, self.conflicts.len()));
                    ui.add_space(6.0);
                    egui::Frame::NONE
                        .fill(pal.muted.gamma_multiply(0.08))
                        .stroke(egui::Stroke::new(1.0, pal.muted.gamma_multiply(0.25)))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::same(4))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("dialog_conflicts")
                                .max_height(240.0)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    for p in &self.conflicts {
                                        let sel = self.dialog_selected.as_deref() == Some(p.as_str());
                                        let resp = ui.add(
                                            egui::Button::selectable(
                                                sel,
                                                egui::RichText::new(format!("{} {p}", icon::FILE))
                                                    .color(status_color(&pal, 'U')),
                                            )
                                            .frame(false)
                                            .min_size(egui::vec2(ui.available_width(), 24.0)),
                                        );
                                        if resp.clicked() {
                                            self.dialog_selected = Some(p.clone());
                                        }
                                    }
                                });
                        });
                }
                ui::dialog_footer(ui, |ui| {
                    if ui.add(ui::danger_button(t!(AbortOp), &pal)).clicked() {
                        rollback = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.conflicts.is_empty() {
                            if self.op_in_progress == Some(OpKind::Rebase) {
                                if ui.add(ui::secondary_button(t!(RebaseSkip), &pal)).clicked() {
                                    skip_rebase = true;
                                }
                            }
                            if ui.add(ui::primary_button(t!(ContinueOp), &pal)).clicked() {
                                continue_op = true;
                            }
                        } else {
                            let can = self.dialog_selected.is_some();
                            if ui
                                .add_enabled(can, ui::primary_button(t!(Resolve), &pal))
                                .clicked()
                                && let Some(p) = self.dialog_selected.clone()
                            {
                                resolve_file = Some(p);
                            }
                        }
                    });
                });
            });
            if rollback {
                self.conflict_dialog = false;
                self.dialog_selected = None;
                self.git_op(t!(AbortDone), |g| g.abort_op());
                self.view = View::Log;
            } else if skip_rebase {
                self.git_op(t!(ContinueDone), |g| g.rebase_skip());
                self.view = View::Log;
            } else if continue_op {
                self.git_op(t!(ContinueDone), |g| g.continue_op());
                self.view = View::Log;
            } else if let Some(p) = resolve_file {
                self.open_conflict_file(p);
            }
        }

        // 浮动日志窗口与浮动消息提示
        let ctx = ui.ctx().clone();
        paint_toast(&ctx, self, &pal);
        show_log_float(&ctx, self, &pal);
    }
}

/// egui 默认字体不含中文字形，把系统中的中文字体作为回退字体加进两个字体族。
fn install_cjk_fonts(ctx: &egui::Context) {
    const CANDIDATES: &[&str] = &[
        r"C:\Windows\Fonts\msyh.ttc",   // 微软雅黑
        r"C:\Windows\Fonts\Deng.ttf",   // 等线
        r"C:\Windows\Fonts\simhei.ttf", // 黑体
        r"C:\Windows\Fonts\simsun.ttc", // 宋体
        "/System/Library/Fonts/PingFang.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    ];
    let Some(bytes) = CANDIDATES.iter().find_map(|p| std::fs::read(p).ok()) else {
        return;
    };
    use egui::{FontData, FontFamily};
    let mut families = Vec::new();
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        families.push(egui::epaint::text::InsertFontFamily {
            family,
            priority: egui::epaint::text::FontPriority::Lowest,
        });
    }
    ctx.add_font(egui::epaint::text::FontInsert::new(
        "cjk",
        FontData::from_owned(bytes),
        families,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(t: &[BranchTree]) -> Vec<String> {
        let mut out = Vec::new();
        for n in t {
            let dir = if n.children.is_empty() { "" } else { " (dir)" };
            match &n.branch {
                Some(b) => out.push(format!("B:{b}{dir}")),
                None => out.push(format!("D:{}", n.path)),
            }
            out.extend(names(&n.children));
        }
        out
    }

    #[test]
    fn branch_tree_splits_slashes_into_folders() {
        let files: Vec<String> = ["feat/dev/v1", "feat/dev", "fix/x", "main"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let tree = build_branch_tree(&files);
        let got = names(&tree);
        // feat/dev 既是分支又是目录：既要能操作 feat/dev 分支，也要保留子节点 feat/dev/v1
        assert!(got.contains(&"D:feat".to_string()), "{got:?}");
        assert!(got.contains(&"B:feat/dev (dir)".to_string()), "{got:?}");
        assert!(got.contains(&"B:feat/dev/v1".to_string()), "{got:?}");
        assert!(got.contains(&"D:fix".to_string()), "{got:?}");
        assert!(got.contains(&"B:fix/x".to_string()), "{got:?}");
        assert!(got.contains(&"B:main".to_string()), "{got:?}");
    }

    #[test]
    fn branch_tree_leaf_and_dir_without_children() {
        let files: Vec<String> = ["feat/dev", "feat/other"].iter().map(|s| s.to_string()).collect();
        let tree = build_branch_tree(&files);
        let got = names(&tree);
        assert!(got.contains(&"D:feat".to_string()), "{got:?}");
        assert!(got.contains(&"B:feat/dev".to_string()), "{got:?}");
        assert!(got.contains(&"B:feat/other".to_string()), "{got:?}");
    }

    #[test]
    fn branch_tree_search_matches_branch_and_descendants() {
        let files: Vec<String> = ["feat/dev", "feat/dev/v1", "fix/x"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let tree = build_branch_tree(&files);
        // 分支兼目录节点自身匹配 + 其子节点也匹配
        let feat = &tree[0];
        assert_eq!(feat.path, "feat");
        assert!(branch_tree_matches(feat, "dev"));
        assert!(branch_tree_matches(feat, "v1"));
        // 分支兼目录节点自身不匹配时，仍能通过子节点继续向下匹配
        let dev = &feat.children[0];
        assert_eq!(dev.branch.as_deref(), Some("feat/dev"));
        assert!(!dev.branch.as_deref().unwrap().contains("v1"));
        assert!(branch_tree_matches(dev, "v1"));
        assert!(!branch_tree_matches(dev, "nope"));
    }

    #[test]
    fn calendar_title_follows_language() {
        let before = crate::i18n::lang();
        crate::i18n::set_lang(crate::i18n::Lang::ZhCn);
        assert_eq!(year_month_label(2026, 12), "2026 年 12 月");
        crate::i18n::set_lang(crate::i18n::Lang::En);
        assert_eq!(year_month_label(2026, 12), "December 2026");
        crate::i18n::set_lang(before);
    }

    #[test]
    fn log_unread_count_and_dismiss() {
        let mut app = App::default();
        assert_eq!(app.unread_count(), 0);
        app.log_info("hello");
        app.log_error("boom");
        assert_eq!(app.unread_count(), 2);
        assert_eq!(app.latest_unread().unwrap().text, "boom");
        // 标记已读
        app.unread_from = app.logs.len();
        assert_eq!(app.unread_count(), 0);
        assert!(app.latest_unread().is_none());
        // 新消息再次未读
        app.log_info("again");
        assert_eq!(app.unread_count(), 1);
        assert_eq!(app.latest_unread().unwrap().text, "again");
    }

    #[test]
    fn watcher_ignores_git_and_build_directories() {
        use std::ffi::OsStr;
        for ignored in [".git", "target", "node_modules", "dist", "build", "out", "__pycache__"] {
            assert!(is_ignored_dir_component(OsStr::new(ignored)), "{ignored}");
        }
        for kept in ["src", "docs", "mybuild"] {
            assert!(!is_ignored_dir_component(OsStr::new(kept)), "{kept}");
        }
    }

    #[test]
    fn background_refresh_applies_latest_snapshot_only() {
        let dir = crate::git::git_test_support::scratch_repo("bg_refresh");
        let git = Git::open(&dir).unwrap();
        let mut app = App::default();
        app.egui_ctx = egui::Context::default();
        app.git = Some(git);
        // 发起后台刷新并轮询到结果
        app.refresh();
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.refresh_rx.is_some() && Instant::now() < deadline {
            app.poll_refresh();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.refresh_rx.is_none(), "refresh should finish");
        assert!(!app.commits.is_empty(), "commits loaded");
        assert_eq!(app.current_branch, "master");
        assert!(app.branches.iter().any(|b| b == "master"));
        assert!(app.status.is_empty());

        // 提交一笔新改动后再次刷新：不应残留旧数据，冲突列表保持为空
        std::fs::write(dir.join("keep.txt"), "changed\n").unwrap();
        app.refresh();
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.refresh_rx.is_some() && Instant::now() < deadline {
            app.poll_refresh();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.status.len(), 1);
        assert!(app.conflicts.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
