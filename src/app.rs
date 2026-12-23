use crate::git::{Commit, CommitFile, CommitInfo, Git, StatusEntry};
use eframe::egui;
use egui_extras::{Column, TableBuilder};
use std::collections::HashSet;

/// 中间面板当前显示什么
enum View {
    /// 提交日志列表
    Log,
    /// 某个提交的详情（文件列表 + 选中文件的 diff）
    CommitDetail(CommitDetail),
    /// 查看工作区/暂存区变更文件的 diff
    WorkDiff { path: String, text: String },
}

struct CommitDetail {
    info: CommitInfo,
    files: Vec<CommitFile>,
    selected_file: Option<String>,
    file_diff: String,
}

pub struct App {
    git: Option<Git>,
    error: String,
    message: String,
    status: Vec<StatusEntry>,
    checked: HashSet<String>,
    commits: Vec<Commit>,
    branches: Vec<String>,
    current_branch: String,
    view: View,
    diff_staged: bool,
    commit_msg: String,
    open_dir_input: String,
    new_branch_input: String,
}

impl Default for App {
    fn default() -> Self {
        Self {
            git: None,
            error: String::new(),
            message: String::new(),
            status: Vec::new(),
            checked: Default::default(),
            commits: Vec::new(),
            branches: Vec::new(),
            current_branch: String::new(),
            view: View::Log,
            diff_staged: false,
            commit_msg: String::new(),
            open_dir_input: std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
            new_branch_input: String::new(),
        }
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        install_cjk_fonts(&cc.egui_ctx);
        Self::default()
    }

    fn open_repo(&mut self, path: &str) {
        self.error.clear();
        self.message.clear();
        match Git::open(std::path::Path::new(path)) {
            Ok(git) => {
                self.git = Some(git);
                self.view = View::Log;
                self.checked.clear();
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
            }
            Err(e) => self.error = format!("status 失败: {e}"),
        }
        match git.log(500) {
            Ok(c) => self.commits = c,
            Err(e) => self.error = format!("log 失败 (仓库可能还没有提交): {e}"),
        }
        if let Ok((b, cur)) = git.branches() {
            self.branches = b;
            self.current_branch = cur;
        }
        match &mut self.view {
            View::WorkDiff { path, text } => {
                if let Ok(d) = git.diff_file(path, self.diff_staged) {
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
            View::Log => {}
        }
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

    /// 执行一个 git 操作，成功则清错、记录输出并刷新
    fn git_op(&mut self, f: impl FnOnce(&Git) -> Result<(), String>) {
        let Some(git) = &self.git else { return };
        match f(git) {
            Ok(()) => {
                self.error.clear();
                self.refresh();
            }
            Err(e) => self.error = format!("操作失败: {e}"),
        }
    }
}

fn status_color(c: char) -> egui::Color32 {
    match c {
        'M' => egui::Color32::from_rgb(230, 180, 60),
        'A' => egui::Color32::from_rgb(90, 200, 120),
        'D' => egui::Color32::from_rgb(230, 90, 90),
        'R' | 'C' => egui::Color32::from_rgb(120, 160, 230),
        '?' => egui::Color32::from_rgb(150, 150, 150),
        'U' => egui::Color32::from_rgb(240, 80, 160),
        _ => egui::Color32::GRAY,
    }
}

fn diff_view(ui: &mut egui::Ui, text: &str, id_salt: &str) {
    egui::ScrollArea::both().id_salt(id_salt).show(ui, |ui| {
        for line in text.lines() {
            let color = if line.starts_with('+') && !line.starts_with("+++") {
                egui::Color32::from_rgb(80, 200, 120)
            } else if line.starts_with('-') && !line.starts_with("---") {
                egui::Color32::from_rgb(230, 90, 90)
            } else if line.starts_with("@@") {
                egui::Color32::from_rgb(120, 160, 240)
            } else if line.starts_with("diff --git") || line.starts_with("index ") {
                egui::Color32::from_gray(140)
            } else {
                egui::Color32::from_gray(200)
            };
            ui.add(
                egui::Label::new(egui::RichText::new(line).monospace().color(color))
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
        }
    });
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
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
                if ui.button("刷新").clicked() {
                    self.refresh();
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
                        ui.colored_label(egui::Color32::RED, &self.error);
                        if ui.small_button("×").clicked() {
                            self.error.clear();
                        }
                    }
                    if !self.message.is_empty() {
                        ui.colored_label(egui::Color32::from_rgb(120, 200, 160), &self.message);
                        if ui.small_button("×").clicked() {
                            self.message.clear();
                        }
                    }
                });
            });
        }

        // 底栏：分支操作
        egui::Panel::bottom("bottom").show(ui, |ui| {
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
                            self.git_op(|g| g.checkout(&b));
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
                    self.git_op(|g| g.create_branch(&name, true));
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
                        self.git_op(|g| g.merge(&b).map(|_| ()));
                    }
                    if let Some(b) = delete_target {
                        self.git_op(|g| g.delete_branch(&b, false));
                    }
                });
            });
        });

        // 左侧：变更列表
        egui::Panel::left("changes")
            .resizable(true)
            .default_size(300.0)
            .show(ui, |ui| {
                ui.heading("更改");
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
                ui.separator();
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
                            let label = format!("{}{} {}", e.index, e.worktree, e.path);
                            if ui
                                .add(
                                    egui::Label::new(
                                        egui::RichText::new(label).color(status_color(e.worktree)),
                                    )
                                    .sense(egui::Sense::click()),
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
                    if ui.button("← 返回日志").clicked() {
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
                diff_view(ui, text, "work_diff_scroll");
                if back {
                    self.view = View::Log;
                }
            }
            View::CommitDetail(d) => {
                let mut back = false;
                let mut pick_file: Option<String> = None;
                ui.horizontal(|ui| {
                    if ui.button("← 返回日志").clicked() {
                        back = true;
                    }
                    ui.monospace(&d.info.short);
                    ui.label(&d.info.message);
                });
                ui.horizontal(|ui| {
                    ui.label(format!("作者: {} <{}>", d.info.author, d.info.email));
                    ui.separator();
                    ui.label(format!("时间: {}", d.info.time));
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
                                    let label = format!("{} {}", f.status, f.path);
                                    if ui
                                        .selectable_label(
                                            is_sel,
                                            egui::RichText::new(label).color(status_color(f.status)),
                                        )
                                        .clicked()
                                    {
                                        pick_file = Some(f.path.clone());
                                    }
                                }
                            });
                    });
                    ui.separator();
                    // 文件 diff
                    diff_view(ui, &d.file_diff, "commit_diff_scroll");
                });
                if let Some(p) = pick_file {
                    self.select_commit_file(&p);
                }
                if back {
                    self.view = View::Log;
                }
            }
            View::Log => {
                ui.heading("提交日志");
                ui.separator();
                let mut open: Option<String> = None;
                {
                    let commits = &self.commits;
                    TableBuilder::new(ui)
                        .striped(true)
                        .sense(egui::Sense::click())
                        .column(Column::auto().resizable(true)) // hash
                        .column(Column::auto().resizable(true)) // 分支引用
                        .column(Column::remainder().clip(true)) // subject
                        .column(Column::auto().resizable(true)) // author
                        .column(Column::auto().resizable(true)) // time
                        .header(20.0, |mut header| {
                            header.col(|ui| { ui.strong("Hash"); });
                            header.col(|ui| { ui.strong("Refs"); });
                            header.col(|ui| { ui.strong("Message"); });
                            header.col(|ui| { ui.strong("Author"); });
                            header.col(|ui| { ui.strong("Time"); });
                        })
                        .body(|body| {
                            body.rows(22.0, commits.len(), |mut row| {
                                let c = &commits[row.index()];
                                row.col(|ui| { ui.monospace(&c.short); });
                                row.col(|ui| {
                                    ui.label(
                                        egui::RichText::new(&c.refs)
                                            .color(egui::Color32::from_rgb(120, 200, 160)),
                                    );
                                });
                                row.col(|ui| { ui.label(&c.subject); });
                                row.col(|ui| { ui.label(&c.author); });
                                row.col(|ui| { ui.label(&c.time); });
                                if row.response().clicked() {
                                    open = Some(c.hash.clone());
                                }
                            });
                        });
                }
                if let Some(hash) = open {
                    self.open_commit(&hash);
                }
            }
        });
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
