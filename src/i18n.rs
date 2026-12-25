//! 界面文案国际化。
//!
//! 约定：所有用户可见的界面文案都从 `Key` 目录取，不要在各处硬编码中文或英文。
//! - 无占位符：`t!(KeyName)` 返回 `&'static str`
//! - 带占位符（`{}`）：`tr!(KeyName, arg1, arg2)` 返回 `String`，按顺序替换 `{}`
//!
//! 新增文案时在 `catalog!` 里补一条 `Key => ("中文", "English")`，两条占位符数量必须一致。

use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    ZhCn,
    En,
}

impl Lang {
    fn code(self) -> u8 {
        match self {
            Lang::ZhCn => 0,
            Lang::En => 1,
        }
    }

    fn from_code(code: u8) -> Self {
        match code {
            1 => Lang::En,
            _ => Lang::ZhCn,
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// 当前界面语言
pub fn lang() -> Lang {
    Lang::from_code(CURRENT.load(Ordering::Relaxed))
}

/// 切换界面语言，返回新语言
pub fn toggle() -> Lang {
    let next = match lang() {
        Lang::ZhCn => Lang::En,
        Lang::En => Lang::ZhCn,
    };
    CURRENT.store(next.code(), Ordering::Relaxed);
    next
}

/// 设置界面语言（启动时从设置恢复用）
pub fn set_lang(lang: Lang) {
    CURRENT.store(lang.code(), Ordering::Relaxed);
}

/// 语言在设置文件中的代码
pub fn lang_code(lang: Lang) -> &'static str {
    match lang {
        Lang::ZhCn => "zh-CN",
        Lang::En => "en",
    }
}

/// 从设置文件中的代码解析语言；无法识别时回落到中文
pub fn lang_from_code(code: Option<&str>) -> Lang {
    match code {
        Some("en") => Lang::En,
        _ => Lang::ZhCn,
    }
}

macro_rules! catalog {
    ($($key:ident => ($zh:literal, $en:literal $(,)?)),* $(,)?) => {
        /// 界面文案键
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Key {
            $($key),*
        }

        impl Key {
            /// 取指定语言的文本（纯函数，便于测试）
            pub fn text(self, lang: Lang) -> &'static str {
                match self {
                    $(Key::$key => match lang {
                        Lang::ZhCn => $zh,
                        Lang::En => $en,
                    }),*
                }
            }
        }

        /// 全部文案键，供测试遍历
        #[cfg(test)]
        pub const ALL_KEYS: &[Key] = &[$(Key::$key),*];
    };
}

catalog! {
    // ── 通用 ──
    LanguageSwitch => ("English", "中文"),
    LanguageTip => ("切换界面语言", "Switch interface language"),
    Cancel => ("取消", "Cancel"),
    Confirm => ("确定", "OK"),
    Save => ("保存", "Save"),
    Close => ("关闭", "Close"),
    Reload => ("重新加载", "Reload"),
    Edit => ("编辑", "Edit"),
    Delete => ("删除", "Delete"),
    Hide => ("隐藏", "Hide"),
    Show => ("显示", "Show"),
    Remove => ("移除", "Remove"),
    Create => ("创建", "Create"),
    Rename => ("重命名", "Rename"),
    Clear => ("清除", "Clear"),
    Resolve => ("解决", "Resolve"),
    Unknown => ("(未知)", "(unknown)"),
    NotExist => ("<不存在>", "<not present>"),
    Actions => ("操作", "Actions"),
    Name => ("名称", "Name"),

    // ── 顶栏 ──
    RepoLabel => ("仓库:", "Repository:"),
    Open => ("打开", "Open"),
    ChooseDir => ("选择目录…", "Choose folder…"),
    RefreshButton => ("{} 刷新", "{} Refresh"),
    AutoRefresh => ("自动刷新", "Auto refresh"),
    ThemeLight => ("{} 浅色", "{} Light"),
    ThemeDark => ("{} 深色", "{} Dark"),
    CredentialsButton => ("{} 凭证", "{} Credentials"),

    // ── 凭证库 ──
    VaultPassTooShort => ("主密码至少 6 位", "Master password must be at least 6 characters"),
    VaultPassMismatch => ("两次输入的主密码不一致", "The two master passwords do not match"),
    VaultCreated => ("已创建凭证库", "Credential vault created"),
    VaultCreateFailed => ("创建凭证库失败: {}", "Failed to create credential vault: {}"),
    VaultUnlocked => ("凭证库已解锁", "Credential vault unlocked"),
    VaultUnlockFailed => ("解锁失败: {}", "Failed to unlock: {}"),
    VaultLocked => ("凭证库未解锁。", "Credential vault is locked."),
    VaultLockedMsg => ("凭证库已锁定", "Credential vault locked"),
    UnlockOrCreateMaster => ("解锁 / 创建主密码", "Unlock / Create master password"),
    Lock => ("锁定", "Lock"),
    CredCount => ("共 {} 条", "{} credentials"),
    CredStorageHint => (
        "密码/令牌仅存于本地加密文件，不明文落盘",
        "Passwords/tokens are stored only in a local encrypted file, never in plaintext",
    ),
    EditCredential => ("编辑凭证", "Edit credential"),
    NewCredential => ("新增凭证", "New credential"),
    FormHost => ("主机/地址:", "Host/address:"),
    HostHint => ("如 github.com", "e.g. github.com"),
    FormUsername => ("用户名:", "Username:"),
    FormKind => ("类型:", "Type:"),
    FormSecret => ("密码/令牌/口令:", "Password/token/passphrase:"),
    SecretKeepHint => ("留空表示不修改", "Leave blank to keep unchanged"),
    SecretHint => ("密码/令牌/口令", "Password/token/passphrase"),
    CredSaved => ("已保存凭证 {}", "Saved credential {}"),
    SaveCredFailed => ("保存凭证失败: {}", "Failed to save credential: {}"),
    NoCredentials => ("尚无凭证。点击「新增」添加。", "No credentials yet. Click “Add” to create one."),
    CredTableHost => ("主机/地址", "Host/address"),
    CredTableUser => ("用户名", "Username"),
    CredTableKind => ("类型", "Type"),
    CredTableSecret => ("密码/令牌", "Password/token"),
    CredTableLastUsed => ("最后使用", "Last used"),
    CredDeleted => ("已删除凭证 {}", "Deleted credential {}"),
    DeleteCredFailed => ("删除凭证失败: {}", "Failed to delete credential: {}"),
    CredManagerTitle => ("凭证管理", "Credential manager"),
    CredUserPass => ("用户名/密码", "Username/password"),
    CredToken => ("令牌", "Token"),
    CredSshPass => ("SSH 口令", "SSH passphrase"),
    NewCredentialCreateTitle => ("创建主密码", "Create master password"),
    UnlockVaultTitle => ("解锁凭证库", "Unlock credential vault"),
    VaultCreateHint => (
        "首次使用凭证库。请设置主密码（不保存、忘记无法找回）：",
        "First time using the vault. Set a master password (it is not stored and cannot be recovered):",
    ),
    MasterPassword => ("主密码", "Master password"),
    MasterPasswordMinHint => ("主密码（至少 6 位）", "Master password (at least 6 characters)"),
    ConfirmPassword => ("确认密码", "Confirm password"),
    ConfirmPasswordHint => ("再输入一次", "Enter it again"),
    VaultUnlockHint => ("请输入主密码以解锁本地凭证库：", "Enter the master password to unlock the local vault:"),

    // ── 远程操作与认证 ──
    OpPush => ("推送", "Push"),
    OpForcePush => ("强制推送", "Force push"),
    OpUpdate => ("更新", "Update"),
    RemoteOpFailed => ("{}失败: {}", "{} failed: {}"),
    RemoteOpInterrupted => ("{}被意外中断", "{} was interrupted unexpectedly"),
    RemoteOpBusy => (
        "已有远程操作正在进行，请稍候",
        "A remote operation is already in progress. Please wait.",
    ),
    TaskRunning => ("正在{}…", "Running {}…"),
    PushedBranch => ("已推送 {}", "Pushed {}"),
    UpdatedBranch => ("已更新 {}", "Updated {}"),
    FetchedRemoteUpdate => (
        "已获取远程更新（合并请切换分支后更新）",
        "Fetched remote updates. Check out the branch before updating it.",
    ),
    AuthRequiredHeader => ("需要认证 — {}", "Authentication required — {}"),
    AuthEmpty => (
        "用户名和密码/令牌不能为空",
        "Username and password/token cannot be empty",
    ),
    CredSavedFor => ("已保存 {} 的凭证（{}）", "Saved credential for {} ({})"),
    AuthHost => ("主机", "Host"),
    Branch => ("分支", "Branch"),
    Username => ("用户名", "Username"),
    PasswordToken => ("密码/令牌", "Password/token"),
    PasswordOrTokenHint => ("密码或访问令牌", "Password or access token"),
    RememberCred => ("记住凭证（保存到凭证库）", "Remember credential (save to vault)"),
    VaultUnlockBeforeAuthHint => (
        "凭证库尚未解锁，点击确定后将先要求输入主密码（或首次创建）。",
        "The credential vault is locked. You will be asked for the master password (or to create one) after confirming.",
    ),

    // ── 远程仓库管理 ──
    RemotesTitle => ("远程仓库", "Remote repositories"),
    AddNew => ("{} 新增", "{} Add"),
    RemoteCount => ("共 {} 个远程仓库", "{} remotes"),
    EditRemoteOld => ("编辑远程仓库（原名 {}）", "Edit remote (was {})"),
    NewRemoteTitle => ("新增远程仓库", "Add remote repository"),
    FormName => ("名称:", "Name:"),
    RemoteNameHint => ("如 origin", "e.g. origin"),
    FormRemoteUrl => ("远程地址:", "Remote URL:"),
    RemoteUrlHint => ("如 https://github.com/user/repo.git", "e.g. https://github.com/user/repo.git"),
    RemoteAdded => ("已新增远程 {}", "Added remote {}"),
    RemoteUpdated => ("已更新远程 {}", "Updated remote {}"),
    UpdateRemoteFailed => ("更新远程失败: {}", "Failed to update remote: {}"),
    NoRemotes => (
        "尚未配置任何远程仓库。点击「新增」添加。",
        "No remote repositories configured. Click “Add” to create one.",
    ),
    RemoteUrl => ("远程地址", "Remote URL"),
    RemoteRemoved => ("已移除远程 {}", "Removed remote {}"),

    // ── 日志列表 ──
    LogTitleCount => ("日志（{}）", "Log ({})"),
    CollapseLogWindow => ("收起日志窗口", "Collapse log window"),
    DockBottom => ("停靠到下方", "Dock to bottom"),
    DockTop => ("停靠到上方", "Dock to top"),
    DockRight => ("停靠到右侧", "Dock to right"),
    DockLeft => ("停靠到左侧", "Dock to left"),
    DockFloat => ("浮动窗口", "Floating window"),
    ClearLog => ("清空日志", "Clear log"),
    NoLogs => ("暂无日志。", "No logs yet."),
    LogWindowTitle => ("日志", "Log"),
    SearchHint => ("搜索提交信息、作者或哈希", "Search commit message, author, or hash"),
    ClearSearch => ("清除搜索", "Clear search"),
    RegexMatch => ("正则匹配", "Regular expression"),
    CaseSensitive => ("区分大小写", "Case sensitive"),
    ClearFilters => ("清除筛选", "Clear filters"),
    ClearFiltersTip => (
        "清除全部分支 / 用户 / 日期 / 路径筛选",
        "Clear all branch / author / date / path filters",
    ),
    ShownLoadedTip => ("当前显示 / 已加载提交数", "Shown / loaded commits"),
    ListControl => ("列表控制", "List options"),
    RefreshLog => ("刷新提交日志", "Refresh commit log"),
    FilterAuthor => ("用户", "Author"),
    FilterPath => ("路径", "Path"),
    SearchAuthors => ("搜索用户…", "Search authors…"),
    SearchPaths => ("搜索路径…", "Search paths…"),
    NoAuthors => ("暂无作者信息", "No authors"),
    NoPaths => ("暂无提交路径", "No commit paths"),
    NoMatchingFilter => ("没有匹配的{}（共 {} 项）", "No matching {} ({} items)"),
    SelectedOf => ("已选 {} / 共 {} 项", "{} of {} selected"),
    SelectAllMatched => ("全选匹配项", "Select all matching"),
    FilterByKind => ("按{}筛选（可多选）", "Filter by {} (multiple)"),
    BranchCount => ("分支（{}）", "Branch ({})"),
    FilterByBranch => ("按分支筛选（可多选）", "Filter by branch (multiple)"),
    SearchBranches => ("搜索分支…", "Search branches…"),
    LocalBranches => ("本地 ({})", "Local ({})"),
    NoLocalBranches => ("（无本地分支）", "(no local branches)"),
    ManageRemotes => ("管理远程", "Manage remotes"),
    RemoteBranches => ("远程 ({})", "Remote ({})"),
    NoRemoteBranches => ("（无远程分支）", "(no remote branches)"),
    QuickSelect => ("快捷选择", "Quick ranges"),
    FilterByDate => (
        "按日期筛选（快捷范围或自定义范围）",
        "Filter by date (quick or custom range)",
    ),
    CustomRange => ("自定义范围", "Custom range"),
    StartDate => ("开始日期", "Start date"),
    EndDate => ("结束日期", "End date"),
    ClearDateFilter => ("清除日期筛选", "Clear date filter"),
    DateLabel => ("日期", "Date"),
    CalendarTitle => ("{} 年 {}", "{} {}"),
    DateToday => ("今天", "Today"),
    DateLast24Hours => ("过去 24 小时", "Last 24 hours"),
    DateLast7Days => ("过去 7 天", "Last 7 days"),
    DateLast30Days => ("过去 30 天", "Last 30 days"),
    DateLast90Days => ("过去 90 天", "Last 90 days"),
    DateLastYear => ("过去一年", "Last year"),
    DateFrom => ("{} 起", "Since {}"),
    DateUntil => ("截至 {}", "Until {}"),
    InvalidRegex => ("正则表达式无效: {}", "Invalid regular expression: {}"),
    MonthJan => ("1 月", "January"),
    MonthFeb => ("2 月", "February"),
    MonthMar => ("3 月", "March"),
    MonthApr => ("4 月", "April"),
    MonthMay => ("5 月", "May"),
    MonthJun => ("6 月", "June"),
    MonthJul => ("7 月", "July"),
    MonthAug => ("8 月", "August"),
    MonthSep => ("9 月", "September"),
    MonthOct => ("10 月", "October"),
    MonthNov => ("11 月", "November"),
    MonthDec => ("12 月", "December"),
    WeekdayMon => ("一", "Mo"),
    WeekdayTue => ("二", "Tu"),
    WeekdayWed => ("三", "We"),
    WeekdayThu => ("四", "Th"),
    WeekdayFri => ("五", "Fr"),
    WeekdaySat => ("六", "Sa"),
    WeekdaySun => ("日", "Su"),
    ColumnGraph => ("分支路线图", "Branch graph"),
    ColumnGraphShort => ("图", "Graph"),
    ColumnMessage => ("提交信息", "Commit message"),
    ColumnAuthor => ("作者", "Author"),
    ColumnTime => ("时间", "Time"),
    ColumnHash => ("Hash", "Hash"),
    ListDisplay => ("列表显示", "List display"),
    ShowHeader => ("显示表头", "Show header"),
    TodayTime => ("今天 {}", "Today {}"),
    YesterdayTime => ("昨天 {}", "Yesterday {}"),
    NoMatchingCommits => ("没有匹配的提交，请调整搜索条件。", "No matching commits. Adjust the search filters."),
    NoCommits => ("仓库暂无提交。", "No commits in this repository."),

    // ── 日志行右键菜单 / 重置确认 ──
    MenuViewCommit => ("查看提交详情", "View commit details"),
    MenuCherryPick => ("拣选到当前分支", "Cherry-pick to current branch"),
    MenuRevert => ("还原此提交（创建反向提交）", "Revert this commit (create inverse commit)"),
    MenuResetSoft => (
        "软重置到此提交（保留暂存区和工作区）",
        "Soft reset to this commit (keep index and working tree)",
    ),
    MenuResetMixed => (
        "混合重置到此提交（仅保留工作区）",
        "Mixed reset to this commit (keep working tree only)",
    ),
    MenuResetHard => (
        "硬重置到此提交（丢弃更改）…",
        "Hard reset to this commit (discard changes)…",
    ),
    CherryPickDone => ("已拣选到当前分支", "Cherry-picked to current branch"),
    RevertDone => ("已创建反向提交", "Created inverse commit"),
    ResetSoft => ("软重置", "Soft reset"),
    ResetMixed => ("混合重置", "Mixed reset"),
    ResetDone => ("已{}到 {}", "{} to {}"),
    ConfirmHardReset => ("确认硬重置", "Confirm hard reset"),
    HardResetBody => (
        "将当前分支重置到提交 {}，并同步暂存区和工作区。",
        "Reset the current branch to commit {} and sync the index and working tree.",
    ),
    HardResetWarning => (
        "已跟踪文件中未提交的更改将丢失，无法撤销。",
        "Uncommitted changes in tracked files will be lost and cannot be undone.",
    ),
    ConfirmHardResetButton => ("确认硬重置", "Hard reset"),
    HardResetDone => ("硬重置完成", "Hard reset completed"),
    OperationFailed => ("操作失败: {}", "Operation failed: {}"),

    // ── 冲突解决与进行中的操作 ──
    OpMerge => ("合并", "Merge"),
    OpCherryPick => ("拣选", "Cherry-pick"),
    OpRevert => ("还原", "Revert"),
    OpRebase => ("变基", "Rebase"),
    ResolveConflictTitle => ("解决{}冲突", "Resolve {} conflict"),
    ResolveGenericConflict => ("解决冲突", "Resolve conflict"),
    ConflictTitle => ("{}冲突", "{} conflict"),
    ConflictWord => ("冲突", "Conflict"),
    AllConflictsResolved => (
        "所有冲突已解决，点击「继续完成操作」完成本次操作。",
        "All conflicts are resolved. Click “Continue” to complete the operation.",
    ),
    ConflictCount => (
        "有 {} 个文件存在冲突，请选择文件逐一解决，或回滚本次操作。",
        "{} files have conflicts. Select each file to resolve, or abort the operation.",
    ),
    AbortOp => ("回滚本次操作", "Abort operation"),
    ContinueOp => ("继续完成操作", "Continue"),
    AbortDone => ("已回滚本次操作", "Operation aborted"),
    ContinueDone => ("已继续完成操作", "Operation continued"),
    NoOpInProgress => ("当前没有进行中的操作", "No operation is in progress"),
    RebaseSkip => ("跳过当前提交", "Skip commit"),
    ConflictResolved => ("已解决: {}", "Resolved: {}"),
    ResolveConflictFailed => ("解决冲突失败: {}", "Failed to resolve conflict: {}"),
    BackToConflictList => ("返回冲突列表", "Back to conflict list"),
    UseOurs => ("采用本地 (ours)", "Use ours"),
    UseTheirs => ("采用远程 (theirs)", "Use theirs"),
    UseBoth => ("两者都要", "Keep both"),
    OursLabel => ("本地 (ours)", "Ours"),
    TheirsLabel => ("远程 (theirs)", "Theirs"),
    NoConflictsToResolve => ("没有需要解决的冲突。", "No conflicts to resolve."),
    // 逐块三方合并（P2-6）
    ConflictBlocksTitle => ("冲突块 ({})", "Conflict blocks ({})"),
    ConflictBlockLabel => ("冲突块 {}", "Conflict {}"),
    ConflictChoiceOurs => ("本地", "Ours"),
    ConflictChoiceTheirs => ("远程", "Theirs"),
    ConflictChoiceBoth => ("两者", "Both"),
    ConflictChoiceClear => ("清除", "Clear"),
    ConflictApplyChoices => ("应用选择", "Apply choices"),
    ConflictApplyHint => (
        "按块选择保留的内容；全部冲突块选择后会自动暂存该文件，未选完时只写入已选块并保留其余冲突标记。",
        "Choose what to keep per block. Once every block is chosen the file is staged; otherwise only chosen blocks are written and the rest keep their markers.",
    ),
    ConflictAppliedAll => ("已按块解决冲突并暂存 {}", "Resolved and staged {}"),
    ConflictAppliedPartial => ("已写入选择，仍有 {} 个冲突块待处理", "Choices written; {} block(s) still unresolved"),
    ConflictNoChoice => ("请至少为一个冲突块选择保留内容", "Choose a side for at least one block"),
    ConflictNoMarkers => (
        "文件中没有可识别的冲突标记（可能已在外部解决）。",
        "No recognizable conflict markers in the file (it may have been resolved externally).",
    ),
    ConflictApplyFailed => ("写入冲突解决结果失败: {}", "Failed to write conflict resolution: {}"),
    ReadFileFailed => ("读取文件失败: {}", "Failed to read file: {}"),

    // ── 侧栏：分支 / 文件 / 更改 ──
    Files => ("文件", "Files"),
    Changes => ("更改", "Changes"),
    SelectAll => ("全选", "Select all"),
    DeselectAll => ("全不选", "Deselect all"),
    CommitMessage => ("提交信息", "Commit message"),
    CommitMsgHint => ("输入提交信息", "Enter commit message"),
    SelectedFiles => ("已选 {} 个文件", "{} files selected"),
    CommitSelected => ("提交所选", "Commit selected"),
    ChangeStage => ("暂存", "Stage"),
    ChangeUnstage => ("取消暂存", "Unstage"),
    ChangeDiscard => ("丢弃修改", "Discard changes"),
    ChangeDeleteUntracked => ("删除未跟踪文件", "Delete untracked file"),
    ChangeStaged => ("已暂存 {}", "Staged {}"),
    ChangeUnstaged => ("已取消暂存 {}", "Unstaged {}"),
    ChangeDiscarded => ("已丢弃 {} 的工作区修改", "Discarded working tree changes in {}"),
    ChangeDeleted => ("已删除未跟踪文件 {}", "Deleted untracked file {}"),
    ConfirmDiscardFileTitle => ("确认丢弃修改", "Confirm discard changes"),
    ConfirmDiscardFileBody => (
        "将丢弃 {} 在工作区中的修改，无法撤销。",
        "This will discard working tree changes in {} and cannot be undone.",
    ),
    ConfirmDeleteUntrackedTitle => ("确认删除未跟踪文件", "Confirm delete untracked file"),
    ConfirmDeleteUntrackedBody => (
        "将删除未跟踪文件 {}，无法撤销。",
        "This will delete the untracked file {} and cannot be undone.",
    ),
    ConfirmDiscardFileButton => ("确认丢弃", "Discard"),
    ConfirmDeleteFileButton => ("确认删除", "Delete"),
    CommitMsgEmpty => ("提交信息不能为空", "Commit message cannot be empty"),
    NoFilesChecked => ("请先勾选要提交的文件", "Select at least one file to commit"),
    CommitSuccess => ("提交成功", "Commit succeeded"),
    CommitFailed => ("提交失败: {}", "Commit failed: {}"),
    CurrentBranchSuffix => ("{} (当前)", "{} (current)"),
    Checkout => ("签出", "Check out"),
    NewBranchFrom => ("从 \"{}\" 新建分支", "New branch from \"{}\""),
    ShowDiffWithWorktree => ("显示与工作树的差异", "Show diff with working tree"),
    NewWorktreeFrom => ("从 \"{}\" 新建工作树", "New worktree from \"{}\""),
    DeleteBranch => ("删除分支", "Delete branch"),
    PickWorktreeDir => ("选择放置新工作树的目录", "Choose directory for new worktree"),
    WorktreeCreated => ("已创建工作树 {}", "Worktree created at {}"),
    BranchDeleted => ("已删除分支 {}", "Deleted branch {}"),
    SwitchedTo => ("已切换到 {}", "Switched to {}"),
    CheckoutAsLocal => ("检出为本地分支", "Check out as local branch"),
    NewBranchTitle => ("新建分支", "New branch"),
    SourceBranch => ("来源分支", "Source branch"),
    NewBranchName => ("新分支名", "New branch name"),
    BranchNameHint => ("输入分支名", "Enter branch name"),
    BranchCreated => ("已创建分支 {}", "Created branch {}"),
    CreateBranchFailed => ("创建分支失败: {}", "Failed to create branch: {}"),
    BranchNameEmpty => ("分支名不能为空", "Branch name cannot be empty"),
    BranchNameDash => ("分支名不能以 '-' 开头", "Branch name cannot start with '-'"),
    BranchNameInvalid => ("分支名不合法: {}", "Invalid branch name: {}"),
    RenameBranchTitle => ("重命名分支", "Rename branch"),
    RenameBranchFailed => ("重命名分支失败: {}", "Failed to rename branch: {}"),
    OldBranchName => ("原分支名", "Current name"),
    NewName => ("新名称", "New name"),
    BranchRenamed => ("已将 {} 重命名为 {}", "Renamed {} to {}"),

    // ── P2：合并 / 变基 / 标签 / 暂存 ──
    MenuMergeIntoCurrent => ("合并到当前分支", "Merge into current branch"),
    MenuRebaseOnto => ("将当前分支变基到…", "Rebase current branch onto…"),
    MenuTagHere => ("在此创建标签…", "Create tag here…"),
    MenuDeleteTag => ("删除标签", "Delete tag"),
    MenuCheckoutTag => ("检出标签（游离 HEAD）", "Check out tag (detached HEAD)"),
    MenuBlame => ("查看逐行提交 (Blame)", "Blame this file"),
    MergeDialogTitle => ("合并到当前分支", "Merge into current branch"),
    MergeTargetLabel => ("合并来源", "Merge from"),
    MergeModeLabel => ("合并方式", "Merge mode"),
    MergeModeDefault => ("默认（可快进）", "Default (allow fast-forward)"),
    MergeModeFfOnly => ("仅快进", "Fast-forward only"),
    MergeModeNoFf => ("始终创建合并提交", "Always create merge commit"),
    MergeInto => ("将 {} 合并到 {}", "Merge {} into {}"),
    RebaseDialogTitle => ("变基到目标分支", "Rebase onto"),
    RebaseOntoLabel => ("目标（upstream）", "Upstream"),
    RebaseConfirmBody => (
        "将把当前分支 {} 上的提交重放到 {} 之上，提交历史会被改写。",
        "Commits on {} will be replayed onto {}. History will be rewritten.",
    ),
    RebaseDone => ("已将 {} 变基到 {}", "Rebased {} onto {}"),
    MergeDone => ("已合并 {}", "Merged {}"),
    MergeFailed => ("合并失败: {}", "Merge failed: {}"),
    RebaseFailed => ("变基失败: {}", "Rebase failed: {}"),
    TagDialogTitle => ("创建标签", "Create tag"),
    TagNameLabel => ("标签名", "Tag name"),
    TagNameHint => ("如 v1.0.0", "e.g. v1.0.0"),
    TagTargetLabel => ("目标提交", "Target commit"),
    TagMessageLabel => ("说明（可选，填写后创建附注标签）", "Message (optional; creates an annotated tag)"),
    TagMessageHint => ("留空创建轻量标签", "Leave blank for a lightweight tag"),
    TagCreated => ("已创建标签 {}", "Created tag {}"),
    TagDeleted => ("已删除标签 {}", "Deleted tag {}"),
    TagNameInvalid => ("标签名不合法: {}", "Invalid tag name: {}"),
    TagCheckoutTitle => ("确认检出标签", "Confirm tag checkout"),
    TagCheckoutBody => (
        "将检出标签 {}，仓库进入游离 HEAD（detached HEAD）状态；后续提交不属于任何分支。",
        "Checking out tag {} enters a detached HEAD state; new commits will not belong to any branch.",
    ),
    ConfirmCheckoutTagButton => ("确认检出", "Check out"),
    TagCheckoutDone => ("已检出标签 {}", "Checked out tag {}"),

    // Stash
    StashTitle => ("暂存更改 (Stash)", "Stash changes"),
    StashPushLabel => ("说明（可选）", "Message (optional)"),
    StashPushHint => ("留空使用默认说明", "Leave blank for the default message"),
    StashIncludeUntracked => ("包含未跟踪文件", "Include untracked files"),
    StashPush => ("暂存更改", "Stash changes"),
    StashPushed => ("已暂存更改", "Changes stashed"),
    StashApply => ("应用", "Apply"),
    StashPop => ("弹出", "Pop"),
    StashDrop => ("删除", "Drop"),
    StashApplied => ("已应用 {}", "Applied {}"),
    StashPopped => ("已弹出 {}", "Popped {}"),
    StashDropped => ("已删除 {}", "Deleted {}"),
    StashEmpty => ("没有 stash 记录。", "No stash entries."),
    StashConfirmDropTitle => ("确认删除 stash", "Confirm stash drop"),
    StashConfirmDropBody => ("将删除 {}，无法撤销。", "This will delete {} and cannot be undone."),
    StashApplyFailed => ("应用 stash 失败: {}", "Failed to apply stash: {}"),
    StashPopFailed => ("弹出 stash 失败: {}", "Failed to pop stash: {}"),
    StashPushFailed => ("暂存更改失败: {}", "Failed to stash changes: {}"),

    // Amend
    AmendToggle => ("修改上次提交 (Amend)", "Amend last commit"),
    AmendHint => (
        "已暂存的内容会并入上次提交，可同时修改提交说明。",
        "Staged changes are folded into the last commit; the message can be edited too.",
    ),
    AmendDone => ("已修改上次提交", "Amended last commit"),
    AmendFailed => ("修改上次提交失败: {}", "Failed to amend: {}"),
    AmendNoHead => ("仓库还没有提交，无法修改上次提交", "No commit to amend yet"),

    // Force push / fetch all
    ForcePushWithLease => ("强制推送（--force-with-lease）", "Force push (--force-with-lease)"),
    ForcePushConfirmTitle => ("确认强制推送", "Confirm force push"),
    ForcePushConfirmBody => (
        "将强制推送分支 {}，远程分支的历史会被覆盖。",
        "Branch {} will be force-pushed; the remote history will be overwritten.",
    ),
    ForcePushWarning => (
        "仅当远程分支仍指向你已知的提交时才会覆盖（--force-with-lease），无法撤销。",
        "The remote is only overwritten if it still points to the commit you last fetched (--force-with-lease). This cannot be undone.",
    ),
    ConfirmForcePushButton => ("确认强制推送", "Force push"),
    ForcePushed => ("已强制推送 {}", "Force-pushed {}"),
    FetchAllPrune => ("全部获取并清理", "Fetch all & prune"),
    FetchAllPruneTip => ("获取所有远程更新并清理远程已删除的分支", "Fetch all remotes and prune deleted remote branches"),
    FetchAllDone => ("已获取全部远程更新并清理远程分支", "Fetched all remotes and pruned stale branches"),

    // Blame
    BlameTitle => ("逐行提交: {}", "Blame: {}"),
    BlameCommit => ("提交", "Commit"),
    BlameAuthor => ("作者", "Author"),
    BlameTime => ("时间", "Time"),
    BlameLineNo => ("行", "Line"),
    BlameContent => ("内容", "Content"),
    BlameLoading => ("正在读取 blame…", "Loading blame…"),
    BlameEmpty => ("文件为空。", "The file is empty."),
    BlameFailed => ("读取 blame 失败: {}", "Failed to read blame: {}"),

    // ── 详情 / 对比视图 ──
    BackToLog => ("返回日志", "Back to log"),
    ViewStaged => ("已暂存", "Staged"),
    DiffUnstaged => ("未暂存", "Unstaged"),
    DiffIndex => ("暂存区", "Index"),
    DiffWorktree => ("工作区", "Working tree"),
    DiffReadOnly => ("只读", "Read only"),
    DiffLoading => ("正在读取文件…", "Reading file…"),
    DiffUnavailable => ("无法读取文件，请查看日志。", "File unavailable. See the log for details."),
    DiffBinary => ("二进制文件或非 UTF-8 文本，无法进行文本对比。", "Binary file or non-UTF-8 text. Text comparison is unavailable."),
    DiffEmpty => ("空文件", "Empty file"),
    DiffNoNewline => ("末尾无换行", "No final newline"),
    DiffPreviousFile => ("上一个文件", "Previous file"),
    DiffNextFile => ("下一个文件", "Next file"),
    DiffPrevious => ("上一处差异", "Previous change"),
    DiffNext => ("下一处差异", "Next change"),
    DiffCount => ("差异 {} / {}", "Change {} / {}"),
    DiffOptions => ("显示选项", "View options"),
    DiffAligned => ("双栏 · 补齐", "Aligned sides"),
    DiffNatural => ("双栏 · 自然行序", "Connected sides"),
    DiffUnified => ("单栏 · 合并", "Unified"),
    DiffFold => ("折叠未修改区域", "Fold unchanged lines"),
    DiffExpand => ("展开 {} 行", "Show {} lines"),
    DiffWhitespace => ("忽略行内空白", "Ignore inline whitespace"),
    DiffSearch => ("在文件中查找", "Find in file"),
    DiffMatchPrev => ("上一个匹配", "Previous match"),
    DiffMatchNext => ("下一个匹配", "Next match"),
    WorktreeBranchDiff => ("工作树 ↔ 分支 {} 的差异", "Working tree ↔ branch {} diff"),
    NoDiffWithBranch => ("工作树与该分支没有差异。", "No differences between working tree and this branch."),
    MergeCommitParents => ("合并提交 ({} 个父)", "Merge commit ({} parents)"),
    ChangedFiles => ("修改的文件 ({})", "Changed files ({})"),
    NoFilesInCommit => ("此提交没有修改任何文件。", "This commit did not change any files."),
    NoTextDiff => ("该文件没有可显示的文本差异。", "No text diff to display for this file."),
    AuthorLine => ("作者: {} <{}>", "Author: {} <{}>"),
    TimeLine => ("时间: {}", "Time: {}"),
    CopyHashTip => ("点击复制完整哈希", "Click to copy full hash"),

    // ── 第三阶段：任意版本比较 ──
    CompareRevs => ("比较两个版本…", "Compare two revisions…"),
    CompareTitle => ("比较任意两个提交或分支", "Compare two commits or branches"),
    CompareVersionA => ("版本 A（旧）", "Version A (old)"),
    CompareVersionB => ("版本 B（新）", "Version B (new)"),
    CompareHint => ("分支、标签、提交哈希或 revision 表达式", "Branch, tag, commit hash, or revision expression"),
    ComparePick => ("选择…", "Pick…"),
    CompareLocal => ("本地分支", "Local branches"),
    CompareRemote => ("远程分支", "Remote branches"),
    CompareTags => ("标签", "Tags"),
    CompareCommits => ("最近提交", "Recent commits"),
    CompareNeedTwo => ("请输入两个有效的版本。", "Enter two valid revisions."),
    CompareBetween => ("{} ↔ {} 的差异", "Diff {} ↔ {}"),
    NoDiffBetween => ("两个版本没有差异。", "No differences between the two revisions."),
    CompareResolveFailed => ("无法解析版本 {}：{}", "Cannot resolve revision {}: {}"),
    CompareDiffFailed => ("比较 {} 与 {} 失败：{}", "Failed to compare {} and {}: {}"),
    MenuCompareWith => ("与…比较", "Compare with…"),
    CompareFileRevs => ("比较该文件的任意版本…", "Compare file across revisions…"),
    CompareFileTitle => ("比较该文件的任意版本", "Compare file across revisions"),
    CompareFileLabel => ("文件", "File"),
    CompareFileMissingBoth => ("该文件在两个版本中都不存在。", "This file does not exist in either revision."),

    // ── 第三阶段：按差异块暂存 / 取消暂存 / 还原 ──
    HunkStage => ("暂存此差异块", "Stage this change"),
    HunkStageAll => ("暂存全部差异块", "Stage all changes"),
    HunkUnstage => ("取消暂存此差异块", "Unstage this change"),
    HunkUnstageAll => ("取消暂存全部差异块", "Unstage all changes"),
    HunkDiscard => ("还原此差异块", "Roll back this change"),
    HunkDiscardAll => ("还原全部差异块", "Roll back all changes"),
    HunkMore => ("全部差异块操作", "All-change actions"),
    HunkStageAt => ("暂存差异块 {}", "Stage change {}"),
    HunkUnstageAt => ("取消暂存差异块 {}", "Unstage change {}"),
    HunkDiscardAt => ("还原差异块 {}", "Roll back change {}"),
    HunkStaged => ("已暂存 {} 个差异块", "Staged {} change(s)"),
    HunkUnstaged => ("已取消暂存 {} 个差异块", "Unstaged {} change(s)"),
    HunkDiscarded => ("已还原 {} 个差异块", "Rolled back {} change(s)"),
    HunkStale => ("文件或暂存区已发生变化，本次未写入，已重新加载。", "The file or index changed; nothing was written and the view was reloaded."),
    HunkActionMismatch => ("当前视图不支持此差异块操作。", "This change action is not available in the current view."),
    HunkRenameUnsupported => ("重命名文件仅支持整体取消暂存。", "Renamed files can only be unstaged as a whole."),
    HunkDiscardTooLarge => ("该差异块超过 {} 行，请整文件还原或改用其他工具。", "This change exceeds {} lines; roll back the whole file or use another tool."),
    ConfirmDiscardHunkTitle => ("确认还原差异块", "Confirm rollback"),
    ConfirmDiscardHunkBody => (
        "将丢弃工作区中该文件 {} 个差异块的修改，无法撤销。",
        "This will discard changes in {} block(s) of this file in the working tree and cannot be undone.",
    ),
    ConfirmDiscardHunkAllBody => (
        "将丢弃该文件在工作区中的全部修改（共 {} 个差异块），无法撤销。",
        "This will discard all changes to this file in the working tree ({} block(s)) and cannot be undone.",
    ),
    ConfirmDiscardButton => ("确认还原", "Roll back"),

    // ── 第三阶段：外部 IDE 定位 ──
    OpenInIde => ("在外部编辑器中打开", "Open in external editor"),
    OpenInIdeAtLine => ("在外部编辑器中打开（第 {} 行）", "Open in external editor (line {})"),
    IdeOpenDone => ("已在 {} 中打开 {}:{}", "Opened {}:{} in {}"),
    IdeOpenFailed => ("无法打开外部编辑器：{}", "Failed to open external editor: {}"),
    IdeNone => (
        "未检测到可用的编辑器，请在菜单中选择「自定义命令…」并填写 {path} 与 {line} 占位符。",
        "No editor detected. Choose “Custom command…” in the menu and use {path} and {line} placeholders.",
    ),
    IdeCustom => ("自定义命令…", "Custom command…"),
    IdeCustomTitle => ("自定义编辑器命令", "Custom editor command"),
    IdeCustomHint => ("例如：code --goto \"{path}:{line}\"", "e.g. code --goto \"{path}:{line}\""),
    IdeCustomSaved => ("已保存编辑器设置", "Editor settings saved"),
    IdeMissingPath => ("文件在工作区中不存在：{}", "File does not exist in the working tree: {}"),

    // ── Git 错误信息 ──
    GitExecFailed => ("无法执行 git: {}", "Failed to run git: {}"),
    GitCommandFailed => ("git 命令失败", "Git command failed"),
    GitParseCommitFailed => ("无法解析提交信息: {}", "Failed to parse commit info: {}"),
    CreateDirFailed => ("创建目录失败: {}", "Failed to create directory: {}"),
    WriteFileFailed => ("写入文件失败: {}", "Failed to write file: {}"),
    NoRemoteConfigured => ("没有配置远程仓库", "No remote repository configured"),
    UpstreamRemoteUnknown => ("无法确定上游远程", "Cannot determine the upstream remote"),
    VaultReadFailed => ("读取凭证库失败: {}", "Failed to read credential vault: {}"),
    VaultCorrupt => ("凭证库文件格式损坏", "Credential vault file is corrupted"),
    VaultUnknownFormat => ("凭证库文件格式不识别", "Unrecognized credential vault format"),
    VaultBadKdf => ("KDF 参数无效: {}", "Invalid KDF parameters: {}"),
    VaultDeriveFailed => ("派生密钥失败: {}", "Failed to derive key: {}"),
    VaultExists => ("凭证库已存在", "Credential vault already exists"),
    VaultBadPassOrCorrupt => ("主密码错误或凭证库损坏", "Wrong master password or corrupted vault"),
    VaultNotUnlocked => ("凭证库未解锁", "Credential vault is locked"),
    CredNotFound => ("凭证不存在", "Credential not found"),
    CredSerializeFailed => ("序列化凭证失败: {}", "Failed to serialize credential: {}"),
    VaultWriteFailed => ("写入凭证库失败: {}", "Failed to write credential vault: {}"),
    VaultEncryptFailed => ("加密失败: {}", "Encryption failed: {}"),
    FileWatchFailed => ("文件监视启动失败: {}", "Failed to start file watcher: {}"),
    OpenRepoFailed => ("打开仓库失败: {}", "Failed to open repository: {}"),
    StatusFailed => ("status 失败: {}", "Failed to read status: {}"),
    LogFailedNoCommit => (
        "log 失败 (仓库可能还没有提交): {}",
        "Failed to load log (the repository may have no commits yet): {}",
    ),
    LoadMoreLogFailed => ("加载更多日志失败: {}", "Failed to load more commits: {}"),
    DiffFailed => ("diff 失败: {}", "Failed to read diff: {}"),
    CommitDetailFailed => ("读取提交详情失败: {}", "Failed to read commit details: {}"),
}

/// 当前语言下的静态文案
pub fn t(key: Key) -> &'static str {
    key.text(lang())
}

/// 按顺序把模板中的 `{}` 替换为参数
pub fn fill(template: &str, args: &[String]) -> String {
    let mut out = template.to_string();
    for arg in args {
        out = out.replacen("{}", arg, 1);
    }
    out
}

/// 按当前语言拼接带 `{}` 占位符的文案
pub fn fmt(key: Key, args: &[String]) -> String {
    fill(key.text(lang()), args)
}

#[macro_export]
macro_rules! t {
    ($key:ident) => {
        $crate::i18n::t($crate::i18n::Key::$key)
    };
}

#[macro_export]
macro_rules! tr {
    ($key:ident, $($arg:expr),+ $(,)?) => {{
        $crate::i18n::fmt(
            $crate::i18n::Key::$key,
            &[$(format!("{}", $arg)),+],
        )
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_keys_have_both_languages_and_matching_placeholders() {
        for &key in ALL_KEYS {
            let zh = key.text(Lang::ZhCn);
            let en = key.text(Lang::En);
            assert!(!zh.trim().is_empty(), "{key:?} 缺少中文");
            assert!(!en.trim().is_empty(), "{key:?} 缺少英文");
            assert_eq!(
                zh.matches("{}").count(),
                en.matches("{}").count(),
                "{key:?} 中英文占位符数量不一致"
            );
        }
    }

    #[test]
    fn fill_replaces_placeholders_in_order_for_both_languages() {
        let zh = fill(
            Key::RemoteOpFailed.text(Lang::ZhCn),
            &["推送".to_string(), "boom".to_string()],
        );
        assert_eq!(zh, "推送失败: boom");
        let en = fill(
            Key::RemoteOpFailed.text(Lang::En),
            &["Push".to_string(), "boom".to_string()],
        );
        assert_eq!(en, "Push failed: boom");
    }

    #[test]
    fn language_switch_changes_current_text() {
        // 依赖全局语言状态，测试结束后恢复，避免影响其他用例
        let before = lang();
        let switched = toggle();
        assert_ne!(switched, before);
        assert_eq!(t(Key::MenuResetHard), Key::MenuResetHard.text(switched));
        toggle();
        assert_eq!(lang(), before);
    }
}
