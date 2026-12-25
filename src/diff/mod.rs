mod highlight;
mod layout;
pub(crate) mod model;
mod paint;

use crate::git::{BlockAction, Comparison, Git, HunkRequest, Snapshot, Version, WorkKind, redact_text};
use crate::theme::{Palette, icon, icon_text};
use crate::{t, tr};
use eframe::egui::{self, Key, Modifiers, RichText, vec2};
use highlight::Highlight;
use layout::{Layout, Mode};
use model::Document;
use std::ops::Range;
use std::sync::{Arc, mpsc};

#[derive(Default)]
pub struct Viewer {
    session: Option<Session>,
    options: Options,
}

/// 一帧界面交互产生的结果：错误只记录一次；按差异块写入请求交给应用层执行。
#[derive(Default)]
pub struct Outcome {
    pub error: Option<String>,
    pub hunk: Option<(BlockAction, HunkRequest)>,
    /// 用户点击了「比较该文件的任意版本…」，由应用层用当前文件路径打开比较对话框
    pub compare: bool,
}

#[derive(Default)]
struct Options {
    mode: Mode,
    fold: bool,
    ignore_space: bool,
}

enum Update {
    Loaded(Arc<Document>),
    Styled([Highlight; 2]),
    Failed(String),
}

/// 「忽略空白」切换后基于缓存原文重建的结果；`seq` 用于丢弃已被后续切换取代的重建任务。
struct RebuildUpdate {
    seq: u64,
    doc: Arc<Document>,
}

struct Session {
    request: Comparison,
    rx: mpsc::Receiver<Update>,
    _lifetime: Arc<()>,
    doc: Option<Arc<Document>>,
    syntax: [Highlight; 2],
    failed: bool,
    screen: Screen,
    /// 忽略空白重建通道（与主通道分离，避免覆盖主加载线程尚未送出的 Styled 更新）
    rebuild_rx: Option<mpsc::Receiver<RebuildUpdate>>,
    rebuild_seq: u64,
}

impl Session {
    // 每个请求独占接收端。切换文件后旧任务即使完成也不能写入新视图。
    fn start(ctx: &egui::Context, git: &Git, request: Comparison, ignore: bool) -> Self {
        let (tx, rx) = mpsc::channel();
        let lifetime = Arc::new(());
        let weak = Arc::downgrade(&lifetime);
        let ctx = ctx.clone();
        let git = git.clone();
        let pair = request.clone();
        std::thread::spawn(move || {
            let cancelled = || weak.strong_count() == 0;
            // 界面展示逐行脱敏后的文本（行号不变）；写入与校验始终使用未脱敏的原文 `raw`。
            let raw = match pair.read_raw(&git) {
                Ok(s) => s,
                Err(e) => {
                    let _ = tx.send(Update::Failed(e));
                    ctx.request_repaint();
                    return;
                }
            };
            if cancelled() { return; }
            let display = raw.clone().map(|snapshot| match snapshot {
                Snapshot::Text(text) => Snapshot::Text(redact_text(&text)),
                other => other,
            });
            let doc = Arc::new(Document::build_with_raw(display, raw, pair.preview(), ignore));
            if tx.send(Update::Loaded(doc.clone())).is_err() { return; }
            ctx.request_repaint();
            if doc.binary { return; }
            let syntax = std::array::from_fn(|side| {
                highlight::parse(&pair.paths[side], &doc.files[side], cancelled).unwrap_or_default()
            });
            if tx.send(Update::Styled(syntax)).is_ok() { ctx.request_repaint(); }
        });
        Self {
            request,
            rx,
            _lifetime: lifetime,
            doc: None,
            syntax: Default::default(),
            failed: false,
            screen: Screen::default(),
            rebuild_rx: None,
            rebuild_seq: 0,
        }
    }

    /// 只切换「忽略空白」：用已缓存的原文在后台重建差异模型，不重新读取文件、不重新做语法高亮。
    fn rebuild_with_ignore(&mut self, ctx: &egui::Context, ignore: bool) {
        let Some(doc) = &self.doc else { return };
        let raw = doc.raw.clone();
        let display = raw.clone().map(|snapshot| match snapshot {
            Snapshot::Text(text) => Snapshot::Text(redact_text(&text)),
            other => other,
        });
        let preview = self.request.preview();
        self.rebuild_seq = self.rebuild_seq.wrapping_add(1);
        let seq = self.rebuild_seq;
        let (tx, rx) = mpsc::channel();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let doc = Arc::new(Document::build_with_raw(display, raw, preview, ignore));
            if tx.send(RebuildUpdate { seq, doc }).is_ok() {
                ctx2.request_repaint();
            }
        });
        self.rebuild_rx = Some(rx);
    }

    fn poll(&mut self, options: &Options) -> Option<String> {
        while let Ok(update) = self.rx.try_recv() {
            match update {
                Update::Loaded(doc) => {
                    let mode = if self.request.preview() { Mode::Unified } else { options.mode };
                    self.screen.rebuild(&doc, mode, options.fold);
                    self.doc = Some(doc);
                }
                Update::Styled(syntax) => self.syntax = syntax,
                Update::Failed(e) => {
                    self.failed = true;
                    return Some(e);
                }
            }
        }
        if let Some(rx) = &self.rebuild_rx {
            // 重建线程只发送一次结果后结束；收到结果或通道断开都要清掉 rx，否则界面会一直停在重建中。
            let mut done = false;
            loop {
                match rx.try_recv() {
                    Ok(update) => {
                        if update.seq == self.rebuild_seq {
                            let mode = if self.request.preview() { Mode::Unified } else { options.mode };
                            self.screen.rebuild(&update.doc, mode, options.fold);
                            self.doc = Some(update.doc);
                            done = true;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        done = true;
                        break;
                    }
                }
            }
            if done {
                self.rebuild_rx = None;
            }
        }
        None
    }

    /// 忽略空白切换后的后台重建是否还在进行（此时旧文档仍显示，但差异块写入要暂时禁用）
    fn rebuilding(&self) -> bool {
        self.rebuild_rx.is_some()
    }
}

impl Viewer {
    pub fn invalidate(&mut self) { self.session = None; }

    /// 返回新产生的错误（只由应用的日志入口记录一次）以及界面触发的差异块写入请求。
    pub fn show(&mut self, ui: &mut egui::Ui, git: &Git, request: Comparison, pal: &Palette) -> Outcome {
        let mut outcome = Outcome::default();
        if self.session.as_ref().is_none_or(|s| s.request != request) {
            self.session = Some(Session::start(ui.ctx(), git, request, self.options.ignore_space));
        }
        let session = self.session.as_mut().unwrap();
        outcome.error = session.poll(&self.options);
        let Some(doc) = &session.doc else {
            ui.horizontal(|ui| {
                if session.failed { ui.weak(t!(DiffUnavailable)); } else { ui.spinner(); ui.weak(t!(DiffLoading)); }
                ui.add(egui::Label::new(&session.request.paths[1]).truncate());
            });
            return outcome;
        };
        let old_ignore = self.options.ignore_space;
        let rebuilding = session.rebuilding();
        let screen = &mut session.screen;
        screen.toolbar(ui, doc, &session.request, &mut self.options, pal);
        if old_ignore != self.options.ignore_space {
            // 只切换忽略空白：用已缓存原文在后台重建差异模型，不重新读取文件与语法高亮
            session.rebuild_with_ignore(ui.ctx(), self.options.ignore_space);
            ui.ctx().request_repaint();
            return outcome;
        }
        versions(ui, &session.request, doc, pal);
        if doc.binary {
            ui.weak(t!(DiffBinary));
        } else if doc.files.iter().all(|f| f.len() == 0) {
            ui.weak(t!(DiffEmpty));
        } else {
            let allow = session.request.work.is_some()
                && !self.options.ignore_space
                && !rebuilding
                && !doc.changes.is_empty();
            if screen.paint(ui, doc, &session.syntax, pal, &session.request, allow) {
                self.options.fold = false;
                screen.rebuild(doc, screen.layout.mode, false);
                ui.ctx().request_repaint();
            }
        }
        outcome.compare = std::mem::take(&mut screen.compare_requested);
        if let Some((action, which)) = screen.requested.take() {
            let selected: Vec<usize> = match which {
                Some(index) if index < doc.changes.len() => vec![index],
                Some(_) => Vec::new(),
                None => (0..doc.changes.len()).collect(),
            };
            if session.request.work.is_some() && (which.is_none() || !selected.is_empty()) {
                outcome.hunk = Some((action, HunkRequest {
                    comparison: session.request.clone(),
                    action,
                    blocks: doc.hunks(),
                    changes: doc.changes.clone(),
                    selected,
                    all: which.is_none(),
                    expected: doc.raw.clone(),
                }));
            }
        }
        outcome
    }

    /// 外部 IDE 打开时使用的行号（0 基，工作区/新版本一侧）：
    /// 优先取单侧选区所在行，其次当前差异块的起始行。
    pub fn target_line(&self) -> Option<usize> {
        let session = self.session.as_ref()?;
        let doc = session.doc.as_ref()?;
        let screen = &session.screen;
        if let Some(s) = &screen.selection && s.side == 1 {
            let file = &doc.files[1];
            return Some(file.line_index(s.head.min(file.text.len())));
        }
        if let Some(&block) = doc.changes.get(screen.current) {
            let lines = &doc.blocks[block].lines[1];
            let line = if lines.is_empty() { doc.blocks[block].lines[0].start } else { lines.start };
            return Some(line.min(doc.files[1].len().saturating_sub(1)));
        }
        Some(0)
    }
}

fn button(ui: &mut egui::Ui, pal: &Palette, symbol: &str, hint: &str, enabled: bool) -> bool {
    ui.add_enabled(enabled, egui::Button::new(icon_text(symbol, pal.text)).frame(false))
        .on_hover_text(hint).clicked()
}

pub fn file_nav(ui: &mut egui::Ui, pal: &Palette, index: usize, total: usize) -> Option<usize> {
    let prev = button(ui, pal, icon::CARET_LEFT, t!(DiffPreviousFile), index > 0);
    ui.label(RichText::new(format!("{} / {total}", index + 1)).monospace().small());
    let next = button(ui, pal, icon::CARET_RIGHT, t!(DiffNextFile), index + 1 < total);
    if prev { Some(index - 1) } else if next { Some(index + 1) } else { None }
}

fn versions(ui: &mut egui::Ui, pair: &Comparison, doc: &Document, pal: &Palette) {
    let two = !pair.preview();
    let header = |ui: &mut egui::Ui, side: usize| {
        let file = &doc.files[side];
        let version = &pair.versions[side];
        let label = match version {
            Version::Missing => t!(NotExist),
            Version::Index => t!(DiffIndex),
            Version::Worktree => t!(DiffWorktree),
            Version::Revision { label, .. } => label.as_str(),
        };
        let note = if doc.binary || matches!(version, Version::Missing) { "" }
            else if file.text.is_empty() { t!(DiffEmpty) }
            else if !file.text.ends_with('\n') { t!(DiffNoNewline) } else { "" };
        let path = &pair.paths[side];
        let name = path.rsplit('/').next().unwrap_or(path);
        let title = format!("{label}  {name}  {note}");
        ui.horizontal(|ui| {
            ui.label(icon_text(crate::theme::file_icon(name), pal.icon_file));
            // 联排时宽度由画布决定，不能单独增大一列的宽度，否则两栏会错位。
            ui.add(egui::Label::new(RichText::new(title).small().color(pal.text)).truncate())
                .on_hover_text(format!("{label} · {path}\n{note}"));
        });
    };
    if !two { header(ui, 1); return; }
    let width = (ui.available_width() - ui.spacing().item_spacing.x) * 0.5;
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(width, 0.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_max_width(width);
            header(ui, 0);
        });
        ui.allocate_ui_with_layout(vec2(width, 0.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_max_width(width);
            header(ui, 1);
        });
    });
}

#[derive(Default)]
struct Screen {
    layout: Layout,
    current: usize,
    x: [f32; 2],
    y: [f32; 2],
    width: [f32; 2],
    selection: Option<Selection>,
    search: Option<Search>,
    /// 工具栏或右键菜单触发的差异块操作：(动作, 选中的 changes 下标；None 表示全部)
    requested: Option<(BlockAction, Option<usize>)>,
    /// 右键菜单所在的差异块（changes 下标），菜单关闭后清空
    menu_target: Option<usize>,
    /// 工具栏点击「比较该文件的任意版本…」
    compare_requested: bool,
}

struct Selection {
    side: usize,
    anchor: usize,
    head: usize,
}

impl Selection {
    fn range(&self) -> Range<usize> { self.anchor.min(self.head)..self.anchor.max(self.head) }
    fn text<'a>(&self, doc: &'a Document) -> &'a str { &doc.files[self.side].text[self.range()] }
}

#[derive(Default)]
struct Search {
    query: String,
    hits: Vec<(usize, usize)>,
    index: usize,
}

impl Screen {
    fn rebuild(&mut self, doc: &Document, mode: Mode, fold: bool) {
        self.layout = Layout::build(doc, mode, fold);
        self.width = [0.0; 2];
        self.current = self.current.min(doc.changes.len().saturating_sub(1));
        self.jump(doc, self.current);
    }

    fn jump(&mut self, doc: &Document, index: usize) {
        if let Some(&block) = doc.changes.get(index) {
            self.current = index;
            self.y = self.layout.target(block).map(|y| (y - 3.0).max(0.0));
            self.x = [0.0; 2];
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, doc: &Document, pair: &Comparison, options: &mut Options, pal: &Palette) {
        let before = (options.mode, options.fold);
        let count = doc.changes.len();
        let mut focus = ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if !pair.preview() {
                let status = pair.status;
                ui.label(RichText::new(status).monospace().color(match status {
                    'A' | '?' => pal.diff_add,
                    'D' => pal.diff_del,
                    _ => pal.diff_hunk,
                }));
                if button(ui, pal, icon::CARET_UP, t!(DiffPrevious), self.current > 0) { self.jump(doc, self.current - 1); }
                ui.label(RichText::new(tr!(DiffCount, (self.current + 1).min(count), count)).small())
                    .on_hover_text(t!(NoTextDiff));
                if button(ui, pal, icon::CARET_DOWN, t!(DiffNext), self.current + 1 < count) { self.jump(doc, self.current + 1); }
                // 按差异块写入：只有工作区比较（且未开启忽略空白）允许；空文件没有差异块，只提供整文件操作
                if let Some(work) = pair.work.filter(|_| !doc.binary) {
                    let enabled = !options.ignore_space;
                    let has_blocks = count > 0;
                    let current = self.current.min(count.saturating_sub(1));
                    if enabled && has_blocks {
                        ui.separator();
                        match work {
                            WorkKind::Unstaged => {
                                if button(ui, pal, icon::PLUS, t!(HunkStage), true) {
                                    self.requested = Some((BlockAction::Stage, Some(current)));
                                }
                                if button(ui, pal, icon::ARROW_CLOCKWISE, t!(HunkDiscard), true) {
                                    self.requested = Some((BlockAction::Discard, Some(current)));
                                }
                            }
                            WorkKind::Staged => {
                                if button(ui, pal, icon::MINUS, t!(HunkUnstage), true) {
                                    self.requested = Some((BlockAction::Unstage, Some(current)));
                                }
                            }
                        }
                    }
                    ui.menu_button(t!(HunkMore), |ui| {
                        match work {
                            WorkKind::Unstaged => {
                                if ui.add_enabled(enabled, egui::Button::new(t!(HunkStageAll))).clicked() {
                                    self.requested = Some((BlockAction::Stage, None));
                                    ui.close();
                                }
                                if ui.add_enabled(enabled, egui::Button::new(crate::ui::danger_text(t!(HunkDiscardAll), pal))).clicked() {
                                    self.requested = Some((BlockAction::Discard, None));
                                    ui.close();
                                }
                            }
                            WorkKind::Staged => {
                                if ui.add_enabled(enabled, egui::Button::new(t!(HunkUnstageAll))).clicked() {
                                    self.requested = Some((BlockAction::Unstage, None));
                                    ui.close();
                                }
                            }
                        }
                    });
                }
                if !doc.binary {
                    ui.menu_button(t!(DiffOptions), |ui| {
                        ui.selectable_value(&mut options.mode, Mode::Aligned, t!(DiffAligned));
                        ui.selectable_value(&mut options.mode, Mode::Natural, t!(DiffNatural));
                        ui.selectable_value(&mut options.mode, Mode::Unified, t!(DiffUnified));
                        ui.separator();
                        ui.checkbox(&mut options.fold, t!(DiffFold));
                        ui.checkbox(&mut options.ignore_space, t!(DiffWhitespace));
                    });
                }
            }
            if !doc.binary && button(ui, pal, icon::SEARCH, t!(DiffSearch), true) {
                if self.search.is_some() { self.search = None; } else { focus = true; }
            }
            if button(ui, pal, icon::GIT_DIFF, t!(CompareFileRevs), true) {
                self.compare_requested = true;
            }
            if pair.work.is_none() {
                ui.weak(t!(DiffReadOnly));
            }
        });
        if before != (options.mode, options.fold) { self.rebuild(doc, options.mode, options.fold); }
        if focus && !doc.binary { self.search.get_or_insert_with(Search::default); }
        if self.search.is_some() { self.find(ui, doc, options, pal, focus); }
    }

    fn find(&mut self, ui: &mut egui::Ui, doc: &Document, options: &mut Options, pal: &Palette, focus: bool) {
        let search = self.search.as_mut().unwrap();
        let mut jump = false;
        let mut close = false;
        ui.horizontal(|ui| {
            let response = ui.add(egui::TextEdit::singleline(&mut search.query).hint_text(t!(DiffSearch)).desired_width(150.0));
            if focus { response.request_focus(); }
            if response.changed() {
                search.hits.clear();
                search.index = 0;
                if !search.query.is_empty() {
                    for side in [1, 0] {
                        search.hits.extend(doc.files[side].text.match_indices(&search.query).map(|(byte, _)| (side, byte)));
                    }
                }
                jump = true;
            }
            let total = search.hits.len();
            ui.weak(format!("{} / {total}", (search.index + 1).min(total)));
            let enter = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if enter { response.request_focus(); }
            if button(ui, pal, icon::CARET_UP, t!(DiffMatchPrev), total > 0) && total > 0 {
                search.index = (search.index + total - 1) % total;
                jump = true;
            }
            if (button(ui, pal, icon::CARET_DOWN, t!(DiffMatchNext), total > 0) || enter) && total > 0 {
                search.index = (search.index + 1) % total;
                jump = true;
            }
            close = button(ui, pal, icon::X, t!(Close), true) || ui.input(|i| i.key_pressed(Key::Escape));
        });
        if jump {
            self.selection = None;
            if let Some(&(side, byte)) = search.hits.get(search.index) {
                let file = &doc.files[side];
                let line = file.line_index(byte);
                let block = doc.blocks.partition_point(|b| b.lines[side].end <= line);
                options.fold = false;
                self.layout = Layout::build(doc, self.layout.mode, false);
                let row = self.layout.spans[block].rows[side].start + line - doc.blocks[block].lines[side].start;
                self.y[side] = (row as f32 - 3.0).max(0.0);
                self.y[1-side] = (self.layout.map(side, row as f32) - 3.0).max(0.0);
                let lane = if self.layout.mode == Mode::Unified { 1 } else { side };
                let column = file.text[file.start(line)..byte].chars().count();
                self.x[lane] = column.saturating_sub(8) as f32 * ui.fonts_mut(|f| f.glyph_width(&paint::font(), '0'));
                self.selection = Some(Selection { side, anchor: byte, head: byte + search.query.len() });
            }
        }
        if close { self.search = None; }
    }
}
