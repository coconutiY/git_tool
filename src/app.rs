use crate::git::{
    Commit, CommitFile, CommitInfo, ConflictContent, Git, ResetMode, ResolveChoice, StatusEntry,
};
use crate::graph::{GraphRow, compute_graph};
use crate::theme::{self, Palette, ThemeMode, icon, icon_text};
use eframe::egui;
use egui_extras::{Column, TableBuilder};
use notify::Watcher as _;
use std::collections::HashSet;
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// 中间面板当前显示什么
enum View {
    /// 提交日志列表
    Log,
    /// 某个提交的详情（文件列表 + 选中文件的 diff）
    CommitDetail(CommitDetail),
    /// 查看工作区/暂存区变更文件的 diff
    WorkDiff { path: String, text: String },
    /// 某分支末端与当前工作树的差异
    BranchDiff { branch: String, text: String },
    /// 合并/拣选/回滚冲突解决
    Conflict {
        selected: Option<String>,
        content: ConflictContent,
    },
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

/// 分支相关的输入对话框
enum BranchDialog {
    /// 从 base 分支新建分支
    NewBranch { base: String, name: String },
    /// 重命名分支
    Rename { old: String, name: String },
}

struct CommitDetail {
    info: CommitInfo,
    files: Vec<CommitFile>,
    selected_file: Option<String>,
    file_diff: String,
}

/// 日志表格里触发的操作，表格渲染时收集，渲染后再执行
enum LogCmd {
    Open(String),
    CherryPick(String),
    Revert(String),
    Reset(String, ResetMode),
}

pub struct App {
    egui_ctx: egui::Context,
    git: Option<Git>,
    error: String,
    message: String,
    status: Vec<StatusEntry>,
    checked: HashSet<String>,
    commits: Vec<Commit>,
    graph: Vec<GraphRow>,
    branches: Vec<String>,
    remote_branches: Vec<String>,
    current_branch: String,
    op_in_progress: Option<String>,
    conflicts: Vec<String>,
    view: View,
    diff_staged: bool,
    commit_msg: String,
    open_dir_input: String,
    new_branch_input: String,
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
}

impl Default for App {
    fn default() -> Self {
        Self {
            egui_ctx: egui::Context::default(),
            git: None,
            error: String::new(),
            message: String::new(),
            status: Vec::new(),
            checked: Default::default(),
            commits: Vec::new(),
            graph: Vec::new(),
            branches: Vec::new(),
            remote_branches: Vec::new(),
            current_branch: String::new(),
            op_in_progress: None,
            conflicts: Vec::new(),
            view: View::Log,
            diff_staged: false,
            commit_msg: String::new(),
            open_dir_input: std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
            new_branch_input: String::new(),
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
        }
    }
}

impl App {
    fn palette(&self) -> Palette {
        theme::palette(self.theme_mode.is_dark())
    }

    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx, ThemeMode::Dark);
        install_cjk_fonts(&cc.egui_ctx);
        theme::install_icon_font(&cc.egui_ctx);
        let mut app = Self {
            egui_ctx: cc.egui_ctx.clone(),
            ..Default::default()
        };
        // 默认打开当前工作目录；不是 git 仓库就静默失败
        let p = app.open_dir_input.clone();
        if let Ok(git) = Git::open(Path::new(&p)) {
            app.git = Some(git);
            app.start_watcher();
            app.refresh();
        }
        app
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
                    // 忽略 .git 内部变化：自己执行的 git 命令会改 index，不忽略会造成刷新死循环
                    let relevant = event
                        .paths
                        .iter()
                        .any(|p| !p.components().any(|c| c.as_os_str() == ".git"));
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
                Err(e) => self.error = format!("文件监视启动失败: {e}"),
            },
            Err(e) => self.error = format!("文件监视启动失败: {e}"),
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
        self.error.clear();
        self.message.clear();
        match Git::open(Path::new(path)) {
            Ok(git) => {
                self.git = Some(git);
                self.view = View::Log;
                self.checked.clear();
                self.confirm_reset = None;
                self.start_watcher();
                self.refresh();
            }
            Err(e) => self.error = format!("打开仓库失败: {e}"),
        }
    }

    fn refresh(&mut self) {
        let Some(git) = &self.git else { return };
        match git.status() {
            Ok(s) => {
                let paths: HashSet<&String> = s.iter().map(|e| &e.path).collect();
                self.checked.retain(|p| paths.contains(p));
                self.status = s;
                self.conflicts = git.conflicts();
            }
            Err(e) => self.error = format!("status 失败: {e}"),
        }
        match git.log(500) {
            Ok(c) => {
                self.graph = compute_graph(&c);
                self.commits = c;
            }
            Err(e) => self.error = format!("log 失败 (仓库可能还没有提交): {e}"),
        }
        if let Ok((b, cur)) = git.branches() {
            self.branches = b;
            self.current_branch = cur;
        }
        self.remote_branches = git.remote_branches().unwrap_or_default();
        self.op_in_progress = git.op_in_progress();
        // 文件树 = 跟踪文件 + 未跟踪文件
        let mut files = git.ls_files().unwrap_or_default();
        for e in &self.status {
            if !files.contains(&e.path) {
                files.push(e.path.clone());
            }
        }
        files.sort();
        self.file_tree = build_tree(&files);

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
        match &mut self.view {
            View::WorkDiff { path, text } => {
                if let Ok(d) = git.diff_file(path, self.diff_staged) {
                    *text = d;
                }
            }
            View::BranchDiff { branch, text } => {
                if let Ok(d) = git.diff_with_worktree(branch) {
                    *text = d;
                }
            }
            View::CommitDetail(d) => {
                if let Some(p) = d.selected_file.clone()
                    && let Ok(diff) = git.commit_file_diff(&d.info.hash, &p)
                {
                    d.file_diff = diff;
                }
            }
            View::Conflict { selected, content } => {
                // 重新加载当前冲突文件的三方内容；文件已解决则清空选择
                let still_conflicted = selected.as_ref().is_some_and(|s| self.conflicts.contains(s));
                if !still_conflicted {
                    *selected = None;
                }
                *content = match selected {
                    Some(p) => git.conflict_content(p).unwrap_or_default(),
                    None => ConflictContent::default(),
                };
            }
            View::Log => {}
        }
    }

    /// 选中某个冲突文件，进入冲突解决界面
    fn open_conflict_file(&mut self, path: String) {
        let Some(git) = &self.git else { return };
        let content = git.conflict_content(&path).unwrap_or_default();
        self.view = View::Conflict {
            selected: Some(path),
            content,
        };
        self.conflict_dialog = false;
    }

    fn load_work_diff(&mut self, path: &str) {
        let Some(git) = &self.git else { return };
        match git.diff_file(path, self.diff_staged) {
            Ok(text) => {
                self.view = View::WorkDiff {
                    path: path.to_string(),
                    text,
                };
            }
            Err(e) => self.error = format!("diff 失败: {e}"),
        }
    }

    fn open_commit(&mut self, hash: &str) {
        let Some(git) = &self.git else { return };
        match (git.commit_info(hash), git.commit_files(hash)) {
            (Ok(info), Ok(files)) => {
                let first = files.first().map(|f| f.path.clone());
                let file_diff = first
                    .as_ref()
                    .and_then(|p| git.commit_file_diff(&info.hash, p).ok())
                    .unwrap_or_default();
                self.view = View::CommitDetail(CommitDetail {
                    info,
                    files,
                    selected_file: first,
                    file_diff,
                });
            }
            (Err(e), _) | (_, Err(e)) => self.error = format!("读取提交详情失败: {e}"),
        }
    }

    fn select_commit_file(&mut self, path: &str) {
        let Some(git) = &self.git else { return };
        let View::CommitDetail(d) = &mut self.view else { return };
        match git.commit_file_diff(&d.info.hash, path) {
            Ok(diff) => {
                d.selected_file = Some(path.to_string());
                d.file_diff = diff;
            }
            Err(e) => self.error = format!("diff 失败: {e}"),
        }
    }

    fn do_commit(&mut self) {
        if self.commit_msg.trim().is_empty() {
            self.error = "提交信息不能为空".into();
            return;
        }
        let paths: Vec<String> = self.checked.iter().cloned().collect();
        if paths.is_empty() {
            self.error = "请先勾选要提交的文件".into();
            return;
        }
        let Some(git) = &self.git else { return };
        match git.commit(self.commit_msg.trim(), &paths) {
            Ok(()) => {
                self.commit_msg.clear();
                self.checked.clear();
                self.error.clear();
                self.message = "提交成功".into();
                self.refresh();
            }
            Err(e) => self.error = format!("提交失败: {e}"),
        }
    }

    /// 执行一个 git 操作；失败时也刷新（比如合并因冲突失败，需要展示冲突界面）
    fn git_op(&mut self, ok_msg: &str, f: impl FnOnce(&Git) -> Result<(), String>) {
        let Some(git) = &self.git else { return };
        match f(git) {
            Ok(()) => {
                self.error.clear();
                self.message = ok_msg.to_string();
            }
            Err(e) => self.error = format!("操作失败: {e}"),
        }
        self.refresh();
        // 操作后如果冲突已清空或操作已结束，退出冲突视图
        if matches!(self.view, View::Conflict { .. })
            && self.conflicts.is_empty()
            && self.op_in_progress.is_none()
        {
            self.view = View::Log;
        }
    }

    fn resolve_conflict(&mut self, choice: ResolveChoice) {
        let Some(git) = &self.git else { return };
        let View::Conflict { selected: Some(p), .. } = &self.view else {
            return;
        };
        let p = p.clone();
        match git.resolve_conflict(&p, choice) {
            Ok(()) => {
                self.error.clear();
                self.message = format!("已解决: {p}");
                // 解决完成返回冲突列表弹窗
                self.view = View::Log;
                self.conflict_dialog = true;
                self.dialog_selected = None;
                self.refresh();
            }
            Err(e) => self.error = format!("解决冲突失败: {e}"),
        }
    }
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

fn lane_color(lane: usize) -> egui::Color32 {
    const COLORS: [egui::Color32; 8] = [
        egui::Color32::from_rgb(100, 170, 240),
        egui::Color32::from_rgb(240, 160, 80),
        egui::Color32::from_rgb(120, 210, 140),
        egui::Color32::from_rgb(220, 120, 200),
        egui::Color32::from_rgb(240, 210, 90),
        egui::Color32::from_rgb(100, 210, 210),
        egui::Color32::from_rgb(240, 110, 110),
        egui::Color32::from_rgb(170, 150, 240),
    ];
    COLORS[lane % COLORS.len()]
}

fn diff_view(ui: &mut egui::Ui, text: &str, id_salt: &str, pal: &Palette) {
    let row_bg = |line: &str| -> Option<egui::Color32> {
        if line.starts_with('+') && !line.starts_with("+++") {
            Some(pal.diff_add.gamma_multiply(0.18))
        } else if line.starts_with('-') && !line.starts_with("---") {
            Some(pal.diff_del.gamma_multiply(0.18))
        } else {
            None
        }
    };
    egui::ScrollArea::both()
        .id_salt(id_salt)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for line in text.lines() {
                let color = if line.starts_with('+') && !line.starts_with("+++") {
                    pal.diff_add
                } else if line.starts_with('-') && !line.starts_with("---") {
                    pal.diff_del
                } else if line.starts_with("@@") {
                    pal.diff_hunk
                } else if line.starts_with("diff --git") || line.starts_with("index ") {
                    pal.diff_meta
                } else {
                    pal.text
                };
                let mut rt = egui::RichText::new(line).monospace().color(color);
                if let Some(bg) = row_bg(line) {
                    rt = rt.background_color(bg);
                }
                ui.add(
                    egui::Label::new(rt)
                        .wrap_mode(egui::TextWrapMode::Extend)
                        .selectable(false),
                );
            }
        });
}

/// 在固定大小的格子里画一行分支图
fn paint_graph_row(ui: &mut egui::Ui, row: &GraphRow, lanes_w: f32, h: f32, pal: &Palette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(lanes_w, h), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let x_of = |j: usize| rect.left() + 8.0 + j as f32 * 14.0;
    let cy = rect.center().y;
    for (j, cell) in row.cells.iter().enumerate() {
        if let Some(color_idx) = cell {
            let color = lane_color(*color_idx);
            if *color_idx == row.lane {
                continue; // 提交节点自己画圆
            }
            // 该泳道在本行是过路分支：竖线
            painter.line_segment(
                [egui::pos2(x_of(j), rect.top()), egui::pos2(x_of(j), rect.bottom())],
                egui::Stroke::new(1.5, color),
            );
        }
    }
    let x = x_of(row.lane);
    if row.merge {
        painter.circle(
            egui::pos2(x, cy),
            4.0,
            if pal.text.r() > 128 { egui::Color32::WHITE } else { egui::Color32::from_gray(30) },
            egui::Stroke::new(1.8, lane_color(row.lane)),
        );
    } else {
        painter.circle_filled(egui::pos2(x, cy), 3.5, lane_color(row.lane));
    }
    let _ = (x, cy);
}

/// 分支树的节点（分支名按 '/' 拆分）
#[derive(Clone, Debug)]
struct BranchTree {
    name: String,
    path: String,
    /// 叶子节点时为本分支全名
    branch: Option<String>,
    children: Vec<BranchTree>,
}

impl BranchTree {
    fn is_dir(&self) -> bool {
        self.branch.is_none()
    }
}

/// 把分支名列表按 '/' 转成树，例如 ["feat/dev/v1","fix/x"] →
/// feat → dev → v1；fix → x
fn build_branch_tree(names: &[String]) -> Vec<BranchTree> {
    #[derive(Default)]
    struct Tmp {
        children: std::collections::BTreeMap<String, Tmp>,
    }
    let mut root = Tmp::default();
    for n in names {
        let mut cur = &mut root;
        for part in n.split('/') {
            cur = cur.children.entry(part.to_string()).or_default();
        }
    }
    fn conv(name: &str, path: &str, t: &Tmp) -> BranchTree {
        let mut children: Vec<BranchTree> = t
            .children
            .iter()
            .map(|(n, c)| {
                let p = if path.is_empty() {
                    n.clone()
                } else {
                    format!("{path}/{n}")
                };
                conv(n, &p, c)
            })
            .collect();
        children.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        let is_leaf = children.is_empty();
        BranchTree {
            name: name.to_string(),
            path: path.to_string(),
            branch: if is_leaf { Some(path.to_string()) } else { None },
            children,
        }
    }
    let mut out: Vec<BranchTree> = root
        .children
        .iter()
        .map(|(n, c)| conv(n, n, c))
        .collect();
    out.sort_by(|a, b| {
        b.is_dir()
            .cmp(&a.is_dir())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

/// 一行本地分支：右键分支菜单。display 是树上显示的短名（最后一段），b 是完整分支名。
fn branch_row(ui: &mut egui::Ui, display: &str, b: &str, is_cur: bool, pal: &Palette, app: &mut App) {
    let label = if is_cur {
        format!("{display} (当前)")
    } else {
        display.to_string()
    };
    let resp = ui.selectable_label(
        is_cur,
        egui::RichText::new(label).color(if is_cur { pal.accent_green } else { pal.text }),
    );
    resp.context_menu(|ui| {
        let mut menu_action: Option<usize> = None;
        if !is_cur && ui.button("签出").clicked() {
            menu_action = Some(8);
            ui.close();
        }
        if ui.button(format!("从 \"{b}\" 新建分支")).clicked() {
            menu_action = Some(1);
            ui.close();
        }
        ui.separator();
        if ui.button("显示与工作树的差异").clicked() {
            menu_action = Some(2);
            ui.close();
        }
        ui.separator();
        if ui.button(format!("从 \"{b}\" 新建工作树")).clicked() {
            menu_action = Some(3);
            ui.close();
        }
        ui.separator();
        if ui.button("更新").clicked() {
            menu_action = Some(4);
            ui.close();
        }
        if ui.button("推送").clicked() {
            menu_action = Some(5);
            ui.close();
        }
        ui.separator();
        if ui.button("重命名").clicked() {
            menu_action = Some(6);
            ui.close();
        }
        if !is_cur {
            ui.separator();
            if ui.button("删除分支").clicked() {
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
            Some(2) => {
                if let Some(git) = &app.git
                    && let Ok(text) = git.diff_with_worktree(b)
                {
                    app.view = View::BranchDiff {
                        branch: b.to_string(),
                        text,
                    };
                }
            }
            Some(3) => {
                if let Some(parent) = rfd::FileDialog::new()
                    .set_title("选择放置新工作树的目录")
                    .pick_folder()
                {
                    let dir = parent.join(b);
                    let dir_str = dir.to_string_lossy().to_string();
                    app.git_op(&format!("已创建工作树 {dir_str}"), |g| {
                        g.worktree_add(&dir_str, b).map(|_| ())
                    });
                }
            }
            Some(4) => {
                let msg = if is_cur {
                    format!("已更新 {b}")
                } else {
                    "已获取远程更新（合并请切换分支后更新）".to_string()
                };
                app.git_op(&msg, |g| g.update_branch(b, is_cur).map(|_| ()));
            }
            Some(5) => {
                app.git_op(&format!("已推送 {b}"), |g| g.push_branch(b).map(|_| ()));
            }
            Some(6) => {
                app.branch_dialog = Some(BranchDialog::Rename {
                    old: b.to_string(),
                    name: b.to_string(),
                });
            }
            Some(7) => {
                app.git_op(&format!("已删除分支 {b}"), |g| g.delete_branch(b, false));
            }
            Some(8) => {
                app.git_op(&format!("已切换到 {b}"), |g| g.checkout(b));
            }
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
        if let Some(b) = &node.branch {
            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 12.0);
                if is_remote {
                    ui.label(icon_text(icon::GIT_BRANCH, pal.accent_blue));
                    let resp = ui.selectable_label(false, node.name.as_str());
                    resp.context_menu(|ui| {
                        ui.label(egui::RichText::new(b.as_str()).monospace());
                        ui.separator();
                        if ui.button("检出为本地分支").clicked() {
                            app.git_op(&format!("已切换到 {b}"), |g| g.checkout(b));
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
        } else {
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
            if !collapsed.contains(&key) {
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
}

/// 递归绘制文件树的一行
fn draw_node(
    ui: &mut egui::Ui,
    node: &TreeNode,
    pal: &Palette,
    collapsed: &HashSet<String>,
    clicked: &mut Option<String>,
    toggled: &mut Option<String>,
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
            if ui
                .add(
                    egui::Label::new(egui::RichText::new(&node.name).color(pal.text))
                        .sense(egui::Sense::click())
                        .truncate(),
                )
                .clicked()
            {
                *clicked = Some(node.path.clone());
            }
        }
    });
    if node.is_dir && !collapsed.contains(&node.path) {
        for child in &node.children {
            draw_node(ui, child, pal, collapsed, clicked, toggled);
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_fs_events();
        let pal = self.palette();

        // 顶栏
        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("仓库:");
                ui.add(egui::TextEdit::singleline(&mut self.open_dir_input).desired_width(400.0));
                if ui.button("打开").clicked() {
                    let p = self.open_dir_input.clone();
                    self.open_repo(&p);
                }
                if ui.button("选择目录…").clicked()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    self.open_dir_input = dir.to_string_lossy().to_string();
                    let p = self.open_dir_input.clone();
                    self.open_repo(&p);
                }
                if ui
                    .button(format!("{} 刷新", icon::ARROW_CLOCKWISE))
                    .clicked()
                {
                    self.refresh();
                }
                let before = self.auto_refresh;
                ui.checkbox(&mut self.auto_refresh, "自动刷新");
                if before != self.auto_refresh {
                    self.start_watcher();
                }
                ui.separator();
                let theme_btn = if self.theme_mode.is_dark() {
                    format!("{} 浅色", icon::SUN)
                } else {
                    format!("{} 深色", icon::MOON)
                };
                if ui.button(theme_btn).clicked() {
                    self.theme_mode = self.theme_mode.toggle();
                    theme::apply(&self.egui_ctx, self.theme_mode);
                }
                if let Some(git) = &self.git {
                    ui.separator();
                    ui.label(
                        egui::RichText::new(git.root.to_string_lossy().to_string())
                            .weak()
                            .small(),
                    );
                }
            });
        });

        if !self.error.is_empty() || !self.message.is_empty() {
            egui::Panel::top("msg").show(ui, |ui| {
                ui.horizontal(|ui| {
                    if !self.error.is_empty() {
                        ui.colored_label(pal.diff_del, &self.error);
                        if ui.small_button("×").clicked() {
                            self.error.clear();
                        }
                    }
                    if !self.message.is_empty() {
                        ui.colored_label(pal.accent_green, &self.message);
                        if ui.small_button("×").clicked() {
                            self.message.clear();
                        }
                    }
                });
            });
        }

        // 底栏：分支操作
        egui::Panel::bottom("bottom")
            .frame(
                egui::Frame::NONE
                    .fill(theme::sidebar_fill(self.theme_mode.is_dark()))
                    .inner_margin(egui::Margin::symmetric(8, 4)),
            )
            .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("当前分支:");
                let cur = if self.current_branch.is_empty() {
                    "-".to_string()
                } else {
                    self.current_branch.clone()
                };
                egui::ComboBox::from_id_salt("branches")
                    .selected_text(cur.clone())
                    .show_ui(ui, |ui| {
                        let mut checkout_to: Option<String> = None;
                        for b in &self.branches {
                            if ui.selectable_label(b == &self.current_branch, b).clicked()
                                && b != &self.current_branch
                            {
                                checkout_to = Some(b.clone());
                            }
                        }
                        if let Some(b) = checkout_to {
                            self.git_op(&format!("已切换到 {b}"), |g| g.checkout(&b));
                        }
                    });

                ui.separator();
                ui.label("新分支:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_branch_input)
                        .desired_width(120.0)
                        .hint_text("分支名"),
                );
                if ui.button("创建并切换").clicked() && !self.new_branch_input.trim().is_empty() {
                    let name = self.new_branch_input.trim().to_string();
                    self.git_op(&format!("已创建并切换到 {name}"), |g| {
                        g.create_branch(&name, true)
                    });
                    self.new_branch_input.clear();
                }

                ui.separator();
                let other: Vec<String> = self
                    .branches
                    .iter()
                    .filter(|b| **b != self.current_branch)
                    .cloned()
                    .collect();
                let merge_label = if other.is_empty() { "合并" } else { "合并分支" };
                ui.menu_button(merge_label, |ui| {
                    let mut merge_into: Option<String> = None;
                    let mut delete_target: Option<String> = None;
                    for b in &other {
                        ui.horizontal(|ui| {
                            if ui.button(format!("合并 {b} → {cur}")).clicked() {
                                merge_into = Some(b.clone());
                            }
                            if ui.small_button("删除").clicked() {
                                delete_target = Some(b.clone());
                            }
                        });
                    }
                    if let Some(b) = merge_into {
                        self.git_op(&format!("已合并 {b}"), |g| g.merge(&b).map(|_| ()));
                    }
                    if let Some(b) = delete_target {
                        self.git_op(&format!("已删除分支 {b}"), |g| g.delete_branch(&b, false));
                    }
                });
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
                egui::CollapsingHeader::new(format!("{} 分支", icon::GIT_BRANCH))
                    .id_salt("section_branches")
                    .default_open(true)
                    .show(ui, |ui| {
                        // 1) HEAD（当前分支）
                        ui.horizontal(|ui| {
                            ui.label(icon_text(icon::GIT_BRANCH, pal.accent_green));
                            ui.label(
                                egui::RichText::new("HEAD")
                                    .monospace()
                                    .color(pal.muted),
                            );
                            if self.current_branch.is_empty() {
                                ui.label(egui::RichText::new("(未知)").strong().color(pal.muted));
                            } else {
                                let cur = self.current_branch.clone();
                                branch_row(ui, &cur, &cur, true, &pal, self);
                            }
                        });

                        // 2) 本地分支（折叠面板，按 '/' 组织成树）
                        egui::CollapsingHeader::new(format!("本地 ({})", self.branches.len()))
                            .id_salt("section_local_branches")
                            .default_open(true)
                            .show(ui, |ui| {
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

                        // 3) 远程分支（折叠面板，按 '/' 组织成树）
                        egui::CollapsingHeader::new(format!("远程 ({})", self.remote_branches.len()))
                            .id_salt("section_remote_branches")
                            .default_open(true)
                            .show(ui, |ui| {
                                if self.remote_branches.is_empty() {
                                    ui.weak("（无远程分支）");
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
                    });

                // ── 文件 ──
                egui::CollapsingHeader::new(format!("{} 文件", icon::FOLDER_OPEN))
                    .id_salt("section_files")
                    .default_open(true)
                    .show(ui, |ui| {
                        let mut clicked_file: Option<String> = None;
                        let mut toggled_dir: Option<String> = None;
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
                                    );
                                }
                            });
                        if let Some(d) = toggled_dir {
                            if !self.collapsed_dirs.remove(&d) {
                                self.collapsed_dirs.insert(d);
                            }
                        }
                        if let Some(f) = clicked_file {
                            self.load_work_diff(&f);
                        }
                    });

                // ── 更改 ──
                egui::CollapsingHeader::new(format!("{} 更改", icon::FILE_CODE))
                    .id_salt("section_changes")
                    .default_open(true)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("全选").clicked() {
                                for e in &self.status {
                                    self.checked.insert(e.path.clone());
                                }
                            }
                            if ui.button("全不选").clicked() {
                                self.checked.clear();
                            }
                            ui.label(format!("({}/{})", self.checked.len(), self.status.len()));
                        });
                        let scroll = egui::ScrollArea::vertical().id_salt("status_scroll");
                        scroll.show(ui, |ui| {
                            let mut toggle: Option<(String, bool)> = None;
                            let mut select_diff: Option<String> = None;
                            for e in &self.status {
                                ui.horizontal(|ui| {
                                    let mut on = self.checked.contains(&e.path);
                                    if ui.checkbox(&mut on, "").changed() {
                                        toggle = Some((e.path.clone(), on));
                                    }
                                    let fname = e.path.rsplit('/').next().unwrap_or(&e.path);
                                    let fi = theme::file_icon(fname);
                                    ui.label(icon_text(fi, pal.icon_file));
                                    let label = format!("{}{}", e.index, e.worktree);
                                    if ui
                                        .add(
                                            egui::Label::new(
                                                egui::RichText::new(label)
                                                    .monospace()
                                                    .color(status_color(&pal, e.worktree)),
                                            )
                                            .sense(egui::Sense::click()),
                                        )
                                        .clicked()
                                    {
                                        select_diff = Some(e.path.clone());
                                    }
                                    if ui
                                        .add(
                                            egui::Label::new(
                                                egui::RichText::new(&e.path).color(pal.text),
                                            )
                                            .sense(egui::Sense::click())
                                            .truncate(),
                                        )
                                        .clicked()
                                    {
                                        select_diff = Some(e.path.clone());
                                    }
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
                                self.load_work_diff(&p);
                            }
                        });
                    });

                ui.separator();
                ui.label("提交信息:");
                ui.add(
                    egui::TextEdit::multiline(&mut self.commit_msg)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
                if ui.button("提交所选").clicked() {
                    self.do_commit();
                }
            });

        // 中央区域
        egui::CentralPanel::default_margins().show(ui, |ui| match &mut self.view {
            View::WorkDiff { path, text } => {
                let mut back = false;
                ui.horizontal(|ui| {
                    if ui.button(format!("{} 返回日志", icon::ARROW_LEFT)).clicked() {
                        back = true;
                    }
                    if ui.checkbox(&mut self.diff_staged, "查看暂存区 (--cached)").changed() {
                        if let Some(git) = &self.git {
                            if let Ok(d) = git.diff_file(path, self.diff_staged) {
                                *text = d;
                            }
                        }
                    }
                    if ui.button("重新加载").clicked()
                        && let Some(git) = &self.git
                    {
                        if let Ok(d) = git.diff_file(path, self.diff_staged) {
                            *text = d;
                        }
                    }
                    ui.label(path.as_str());
                });
                ui.separator();
                diff_view(ui, text, "work_diff_scroll", &pal);
                if back {
                    self.view = View::Log;
                }
            }
            View::BranchDiff { branch, text } => {
                let mut back = false;
                let mut reload = false;
                ui.horizontal(|ui| {
                    if ui.button(format!("{} 返回日志", icon::ARROW_LEFT)).clicked() {
                        back = true;
                    }
                    if ui.button("重新加载").clicked() {
                        reload = true;
                    }
                    ui.label(format!("工作树 ↔ 分支 {branch} 的差异"));
                });
                if reload
                    && let Some(git) = &self.git
                    && let Ok(d) = git.diff_with_worktree(branch)
                {
                    *text = d;
                }
                ui.separator();
                if text.trim().is_empty() {
                    ui.weak("工作树与该分支没有差异。");
                } else {
                    diff_view(ui, text, "branch_diff_scroll", &pal);
                }
                if back {
                    self.view = View::Log;
                }
            }
            View::CommitDetail(d) => {
                let mut back = false;
                let mut pick_file: Option<String> = None;
                ui.horizontal(|ui| {
                    if ui.button(format!("{} 返回日志", icon::ARROW_LEFT)).clicked() {
                        back = true;
                    }
                    ui.monospace(&d.info.short);
                    ui.label(&d.info.message);
                });
                ui.horizontal(|ui| {
                    ui.label(format!("作者: {} <{}>", d.info.author, d.info.email));
                    ui.separator();
                    ui.label(format!("时间: {}", d.info.time));
                    if d.info.parents.len() > 1 {
                        ui.separator();
                        ui.label(format!("合并提交 ({} 个父)", d.info.parents.len()));
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    // 文件列表
                    ui.vertical(|ui| {
                        ui.set_min_width(220.0);
                        ui.set_max_width(280.0);
                        ui.strong(format!("修改的文件 ({})", d.files.len()));
                        egui::ScrollArea::vertical()
                            .id_salt("commit_files_scroll")
                            .show(ui, |ui| {
                                for f in &d.files {
                                    let is_sel = d.selected_file.as_deref() == Some(f.path.as_str());
                                    let fname = f.path.rsplit('/').next().unwrap_or(&f.path);
                                    let label = format!("{} {}", f.status, f.path);
                                    ui.horizontal(|ui| {
                                        ui.label(icon_text(
                                            theme::file_icon(fname),
                                            pal.icon_file,
                                        ));
                                        if ui
                                            .selectable_label(
                                                is_sel,
                                                egui::RichText::new(label)
                                                    .color(status_color(&pal, f.status)),
                                            )
                                            .clicked()
                                        {
                                            pick_file = Some(f.path.clone());
                                        }
                                    });
                                }
                            });
                    });
                    ui.separator();
                    // 文件 diff
                    diff_view(ui, &d.file_diff, "commit_diff_scroll", &pal);
                });
                if let Some(p) = pick_file {
                    self.select_commit_file(&p);
                }
                if back {
                    self.view = View::Log;
                }
            }
            View::Conflict { selected, content } => {
                let op = self
                    .op_in_progress
                    .clone()
                    .unwrap_or_else(|| "冲突".to_string());
                let mut resolve: Option<ResolveChoice> = None;
                let mut back = false;

                ui.horizontal(|ui| {
                    if ui.button(format!("{} 返回冲突列表", icon::ARROW_LEFT)).clicked() {
                        back = true;
                    }
                    ui.heading(format!("解决{op}冲突"));
                });
                ui.separator();
                if let Some(p) = selected {
                    ui.horizontal(|ui| {
                        ui.monospace(p.as_str());
                        ui.separator();
                        if ui.button("采用本地 (ours)").clicked() {
                            resolve = Some(ResolveChoice::Ours);
                        }
                        if ui.button("采用远程 (theirs)").clicked() {
                            resolve = Some(ResolveChoice::Theirs);
                        }
                        if ui.button("两者都要").clicked() {
                            resolve = Some(ResolveChoice::Both);
                        }
                    });
                    ui.separator();
                    let half = (ui.available_width() - 12.0) / 2.0;
                    ui.horizontal_top(|ui| {
                        ui.vertical(|ui| {
                            ui.set_width(half);
                            ui.strong("本地 (ours)");
                            egui::ScrollArea::both()
                                .id_salt("conflict_ours")
                                .show(ui, |ui| {
                                    let text = content.ours.as_deref().unwrap_or("<不存在>");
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
                            ui.strong("远程 (theirs)");
                            egui::ScrollArea::both()
                                .id_salt("conflict_theirs")
                                .show(ui, |ui| {
                                    let text = content.theirs.as_deref().unwrap_or("<不存在>");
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
                } else {
                    ui.label("没有需要解决的冲突。");
                }

                if let Some(choice) = resolve {
                    self.resolve_conflict(choice);
                } else if back {
                    self.view = View::Log;
                    self.conflict_dialog = true;
                    self.refresh();
                }
            }
            View::Log => {
                ui.heading("提交日志");
                ui.separator();
                let mut cmd: Option<LogCmd> = None;
                let max_lanes = self
                    .graph
                    .iter()
                    .map(|r| r.cells.len())
                    .max()
                    .unwrap_or(1)
                    .max(1);
                let lanes_w = (max_lanes as f32 * 14.0 + 8.0).max(20.0);
                {
                    let commits = &self.commits;
                    let graph = &self.graph;
                    TableBuilder::new(ui)
                        .striped(true)
                        .sense(egui::Sense::click())
                        .column(Column::exact(lanes_w)) // 分支图
                        .column(Column::auto().resizable(true)) // hash
                        .column(Column::auto().resizable(true)) // 分支引用
                        .column(Column::remainder().clip(true)) // subject
                        .column(Column::auto().resizable(true)) // author
                        .column(Column::auto().resizable(true)) // time
                        .header(20.0, |mut header| {
                            header.col(|ui| { ui.strong("图"); });
                            header.col(|ui| { ui.strong("Hash"); });
                            header.col(|ui| { ui.strong("Refs"); });
                            header.col(|ui| { ui.strong("Message"); });
                            header.col(|ui| { ui.strong("Author"); });
                            header.col(|ui| { ui.strong("Time"); });
                        })
                        .body(|body| {
                            body.rows(24.0, commits.len(), |mut row| {
                                let idx = row.index();
                                let c = &commits[idx];
                                let g = &graph[idx];
                                row.col(|ui| {
                                    paint_graph_row(ui, g, lanes_w, 24.0, &pal);
                                });
                                row.col(|ui| { ui.monospace(&c.short); });
                                row.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(&c.refs).color(pal.accent_green),
                                    );
                                });
                                row.col(|ui| { ui.label(&c.subject); });
                                row.col(|ui| { ui.label(&c.author); });
                                row.col(|ui| { ui.label(&c.time); });
                                let resp = row.response();
                                if resp.clicked() {
                                    cmd = Some(LogCmd::Open(c.hash.clone()));
                                }
                                resp.context_menu(|ui| {
                                    ui.label(egui::RichText::new(&c.short).monospace());
                                    ui.separator();
                                    if ui.button("查看详情").clicked() {
                                        cmd = Some(LogCmd::Open(c.hash.clone()));
                                        ui.close();
                                    }
                                    if ui.button("Cherry-pick 到当前分支").clicked() {
                                        cmd = Some(LogCmd::CherryPick(c.hash.clone()));
                                        ui.close();
                                    }
                                    if ui.button("Revert 此提交").clicked() {
                                        cmd = Some(LogCmd::Revert(c.hash.clone()));
                                        ui.close();
                                    }
                                    ui.separator();
                                    if ui.button("Reset --soft 到此提交").clicked() {
                                        cmd = Some(LogCmd::Reset(c.hash.clone(), ResetMode::Soft));
                                        ui.close();
                                    }
                                    if ui.button("Reset --mixed 到此提交").clicked() {
                                        cmd = Some(LogCmd::Reset(c.hash.clone(), ResetMode::Mixed));
                                        ui.close();
                                    }
                                    if ui.button("Reset --hard 到此提交").clicked() {
                                        cmd = Some(LogCmd::Reset(c.hash.clone(), ResetMode::Hard));
                                        ui.close();
                                    }
                                });
                            });
                        });
                }
                match cmd {
                    Some(LogCmd::Open(h)) => self.open_commit(&h),
                    Some(LogCmd::CherryPick(h)) => {
                        self.git_op("Cherry-pick 完成", |g| g.cherry_pick(&h))
                    }
                    Some(LogCmd::Revert(h)) => self.git_op("Revert 完成", |g| g.revert(&h)),
                    Some(LogCmd::Reset(h, ResetMode::Hard)) => {
                        self.confirm_reset = Some((h, ResetMode::Hard));
                    }
                    Some(LogCmd::Reset(h, mode)) => {
                        let label = format!("已 Reset ({mode:?}) 到 {}", &h[..7.min(h.len())]);
                        self.git_op(&label, |g| g.reset(&h, mode));
                    }
                    None => {}
                }
            }
        });

        // 分支新建 / 重命名对话框
        if let Some(dlg) = self.branch_dialog.take() {
            let mut done: Option<Result<String, String>> = None;
            match dlg {
                BranchDialog::NewBranch { base, mut name } => {
                    let mut cancelled = false;
                    egui::Modal::new(egui::Id::new("dlg_new_branch")).show(ui.ctx(), |ui| {
                        ui.set_min_width(360.0);
                        ui.heading(format!("从 \"{base}\" 新建分支"));
                        ui.separator();
                        ui.label("新分支名:");
                        let te = ui.add(
                            egui::TextEdit::singleline(&mut name)
                                .desired_width(f32::INFINITY)
                                .hint_text("输入分支名"),
                        );
                        let enter = te.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        ui.horizontal(|ui| {
                            if ui.button("取消").clicked() {
                                cancelled = true;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let can = !name.trim().is_empty() && name.trim() != base;
                                if ui.add_enabled(can, egui::Button::new("创建")).clicked() || (can && enter) {
                                    done = Some(Ok(name.trim().to_string()));
                                }
                            });
                        });
                    });
                    if let Some(Ok(new_name)) = done.clone() {
                        let msg = format!("已创建分支 {new_name}");
                        self.git_op(&msg, |g| g.create_branch_at(&new_name, &base));
                    } else if !cancelled {
                        self.branch_dialog = Some(BranchDialog::NewBranch { base, name });
                    }
                    if let Some(Err(e)) = done {
                        self.error = format!("创建分支失败: {e}");
                    }
                }
                BranchDialog::Rename { old, mut name } => {
                    let mut cancelled = false;
                    egui::Modal::new(egui::Id::new("dlg_rename_branch")).show(ui.ctx(), |ui| {
                        ui.set_min_width(360.0);
                        ui.heading(format!("重命名分支 \"{old}\""));
                        ui.separator();
                        ui.label("新名称:");
                        let te = ui.add(
                            egui::TextEdit::singleline(&mut name)
                                .desired_width(f32::INFINITY),
                        );
                        let enter = te.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        ui.horizontal(|ui| {
                            if ui.button("取消").clicked() {
                                cancelled = true;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let can = !name.trim().is_empty() && name.trim() != old;
                                if ui.add_enabled(can, egui::Button::new("重命名")).clicked() || (can && enter) {
                                    done = Some(Ok(name.trim().to_string()));
                                }
                            });
                        });
                    });
                    if let Some(Ok(new_name)) = done {
                        let msg = format!("已将 {old} 重命名为 {new_name}");
                        self.git_op(&msg, |g| g.rename_branch(&old, &new_name));
                    } else if !cancelled {
                        self.branch_dialog = Some(BranchDialog::Rename { old, name });
                    }
                }
            }
        }

        // Reset --hard 确认弹窗
        if let Some((hash, mode)) = self.confirm_reset.clone() {
            let mut confirmed = false;
            let mut cancelled = false;
            egui::Window::new("确认 Reset --hard")
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.label(format!(
                        "将丢弃所有未提交的更改并将当前分支移到 {}。",
                        &hash[..7.min(hash.len())]
                    ));
                    ui.label("此操作不可恢复。");
                    ui.horizontal(|ui| {
                        if ui.button("确认").clicked() {
                            confirmed = true;
                        }
                        if ui.button("取消").clicked() {
                            cancelled = true;
                        }
                    });
                });
            if confirmed {
                self.confirm_reset = None;
                self.git_op("已 Reset --hard", |g| g.reset(&hash, mode));
            } else if cancelled {
                self.confirm_reset = None;
            }
        }

        // 冲突列表弹窗
        if self.conflict_dialog && (!self.conflicts.is_empty() || self.op_in_progress.is_some()) {
            let op = self
                .op_in_progress
                .clone()
                .unwrap_or_else(|| "合并".to_string());
            let mut resolve_file: Option<String> = None;
            let mut rollback = false;
            let mut continue_op = false;
            egui::Modal::new(egui::Id::new("conflict_dialog")).show(ui.ctx(), |ui| {
                ui.set_min_width(460.0);
                ui.heading(format!("{op}冲突"));
                if self.conflicts.is_empty() {
                    ui.colored_label(
                        pal.accent_green,
                        "所有冲突已解决，点击「继续完成操作」完成本次操作。",
                    );
                } else {
                    ui.label(format!(
                        "有 {} 个文件存在冲突，请选择文件逐一解决，或回滚本次操作。",
                        self.conflicts.len()
                    ));
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .id_salt("dialog_conflicts")
                        .max_height(260.0)
                        .show(ui, |ui| {
                            for p in &self.conflicts {
                                let sel = self.dialog_selected.as_deref() == Some(p.as_str());
                                if ui
                                    .selectable_label(
                                        sel,
                                        egui::RichText::new(p)
                                            .color(status_color(&pal, 'U')),
                                    )
                                    .clicked()
                                {
                                    self.dialog_selected = Some(p.clone());
                                }
                            }
                        });
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("回滚本次操作").clicked() {
                        rollback = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.conflicts.is_empty() {
                            if ui.button("继续完成操作").clicked() {
                                continue_op = true;
                            }
                        } else {
                            let can = self.dialog_selected.is_some();
                            if ui
                                .add_enabled(can, egui::Button::new("解决"))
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
                self.git_op("已回滚本次操作", |g| g.abort_op());
                self.view = View::Log;
            } else if continue_op {
                self.git_op("已继续完成操作", |g| g.continue_op());
                self.view = View::Log;
            } else if let Some(p) = resolve_file {
                self.open_conflict_file(p);
            }
        }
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
            match &n.branch {
                Some(b) => out.push(format!("B:{b}")),
                None => {
                    out.push(format!("D:{}", n.path));
                    out.extend(names(&n.children));
                }
            }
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
        // 目录优先（feat, fix），feat/dev 既是分支又是目录：dev 下有 v1 时 dev 变成目录，feat/dev 本身不再单独成叶
        assert!(got.contains(&"D:feat".to_string()), "{got:?}");
        assert!(got.contains(&"D:feat/dev".to_string()), "{got:?}");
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
}
