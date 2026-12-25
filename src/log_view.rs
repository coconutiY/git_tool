//! 提交日志列表的绘制逻辑（从 app.rs 独立出来，避免继续膨胀）。
//!
//! 包含：分支路线图、提交信息 + 叠放引用标签、悬停引用气泡、时间格式化、
//! 行样式（悬停高亮 / 选中高亮）、默认隐藏表头、滚动分批加载触发。

use crate::app::{LogCmd, LogListState};
use crate::git::{Commit, RefKind, RefLabel};
use crate::graph::GraphRow;
use crate::theme::{Palette, icon};
use eframe::egui;
use egui::{Color32, CornerRadius, FontId, Pos2, Rect, Stroke, Vec2};

/// 行高（IDEA 紧凑布局）
pub const ROW_H: f32 = 26.0;
/// 每列泳道的水平间距
const LANE_W: f32 = 14.0;
/// 路线图左侧留白
const GRAPH_PAD: f32 = 8.0;
/// 路线图最多显示多少列，超出后截断（避免极宽仓库挤压其他列）
const MAX_GRAPH_LANES: usize = 24;

/// 引用标签颜色（跟随主题）
pub fn ref_color(pal: &Palette, kind: RefKind) -> Color32 {
    match kind {
        RefKind::Head => pal.ref_head,
        RefKind::LocalBranch => pal.ref_local,
        RefKind::RemoteBranch => pal.ref_remote,
        RefKind::Tag => pal.ref_tag,
    }
}

/// 路线图颜色（按颜色编号循环取色）
pub fn lane_color(pal: &Palette, idx: usize) -> Color32 {
    pal.graph[idx % pal.graph.len()]
}

/// 格式化提交时间：今天 14:33 / 昨天 14:33 / 2026/12/21 14:33
pub fn format_commit_time(ts: i64, now: chrono::DateTime<chrono::Local>) -> String {
    use chrono::{Datelike as _, TimeZone as _, Timelike as _};
    let Some(dt) = chrono::Local.timestamp_opt(ts, 0).single() else {
        return String::new();
    };
    let today = now.date_naive();
    let day = dt.date_naive();
    let time = format!("{:02}:{:02}", dt.hour(), dt.minute());
    if day == today {
        crate::tr!(TodayTime, time)
    } else if day == today.pred_opt().unwrap_or(today) {
        crate::tr!(YesterdayTime, time)
    } else {
        format!("{}/{:02}/{:02} {time}", day.year(), day.month(), day.day())
    }
}

/// 引用简写：返回（图标个数, 显示文字, 是否截断）
///
/// 规则（见 docs/git_log开发方案.md 4.2）：
/// - HEAD + feat/v1.0 + origin/feat/v1.0 → 3 个图标 + "origin & feat/v1.0"
/// - main → 1 个图标 + "main"
/// - main、origin/main → 2 个图标 + "origin & main"
/// - feat/v1.0、dev、其他分支 → 2 个图标 + "feat/v1.0 +2"
/// - v1.0.0 → 1 个图标 + "v1.0.0"
pub fn compress_refs(refs: &[RefLabel]) -> Option<(usize, String, bool)> {
    if refs.is_empty() {
        return None;
    }
    let icons = refs.len().min(3);
    // 去掉 HEAD 后的实际分支/标签；HEAD 只通过图标数量体现（除非游离 HEAD 没有任何分支）
    let non_head: Vec<&RefLabel> = refs.iter().filter(|r| r.kind != RefKind::Head).collect();
    let text = match non_head.len() {
        0 => "HEAD".to_string(),
        1 => non_head[0].name.clone(),
        2 if non_head.iter().any(|r| r.kind == RefKind::LocalBranch)
            && non_head.iter().any(|r| r.kind == RefKind::RemoteBranch) =>
        {
            let local = non_head.iter().find(|r| r.kind == RefKind::LocalBranch).unwrap();
            let remote = non_head.iter().find(|r| r.kind == RefKind::RemoteBranch).unwrap();
            // 远程名只取远程仓库名（如 origin/main → origin）
            let remote_short = remote.name.split('/').next().unwrap_or(&remote.name);
            format!("{remote_short} & {}", local.name)
        }
        n => {
            // 多个引用：优先本地分支，其次远程分支、标签；其余用 +N 折叠
            let primary = non_head
                .iter()
                .find(|r| r.kind == RefKind::LocalBranch)
                .or_else(|| non_head.iter().find(|r| r.kind == RefKind::RemoteBranch))
                .or_else(|| non_head.iter().find(|r| r.kind == RefKind::Tag))
                .unwrap_or(&non_head[0]);
            format!("{} +{}", primary.name, n - 1)
        }
    };
    Some((icons, text, refs.len() > 3))
}

/// 叠放图标各位置对应的引用类型（最多 `shown` 个）。
/// 优先展示实际分支/标签；只有游离 HEAD 没有任何其他引用时才用 HEAD 类型。
fn ref_icon_kinds(refs: &[RefLabel], shown: usize) -> Vec<RefKind> {
    let mut kinds: Vec<RefKind> = refs
        .iter()
        .filter(|r| r.kind != RefKind::Head)
        .map(|r| r.kind)
        .take(shown)
        .collect();
    if kinds.is_empty() {
        kinds.push(RefKind::Head);
    }
    // 本地分支在最前，其次远程分支、Tag
    kinds.sort_by_key(|k| match k {
        RefKind::LocalBranch => 0,
        RefKind::RemoteBranch => 1,
        RefKind::Tag => 2,
        RefKind::Head => 3,
    });
    kinds
}

/// 绘制一行分支路线图（在给定 rect 内绘制；行高与行间距已由调用方对齐）。
/// `is_head` 为 true 时节点画成双层圆环，突出当前检出位置。
pub fn paint_graph(painter: &egui::Painter, rect: Rect, row: &GraphRow, is_head: bool, pal: &Palette) {
    let cy = rect.center().y;
    let top = rect.top();
    let bottom = rect.bottom();
    let x_of = |j: usize| rect.left() + GRAPH_PAD + j as f32 * LANE_W;
    let stroke_w = 1.6;

    // 1) 过路泳道：行顶到行底的竖线
    for l in &row.pass {
        let x = x_of(l.lane);
        let color = lane_color(pal, l.color);
        draw_vline(painter, x, top, bottom, color, stroke_w, l.dashed);
    }

    // 2) 其他泳道汇入本节点：行顶斜线到节点中心
    for l in &row.incoming {
        let from = Pos2::new(x_of(l.lane), top);
        let to = Pos2::new(x_of(row.lane), cy);
        let color = lane_color(pal, l.color);
        draw_line(painter, from, to, color, stroke_w, l.dashed);
    }

    // 3) 节点上方竖线（该泳道从上一行延续到节点）
    let node_x = x_of(row.lane);
    let node_color = lane_color(pal, row.color);
    if row.above {
        // 上方延续的线：从行顶到节点边缘
        draw_vline(painter, node_x, top, cy - 4.0, node_color, stroke_w, false);
    }

    // 4) 节点到父提交的线
    for l in &row.outgoing {
        let color = lane_color(pal, l.color);
        if l.lane == row.lane {
            draw_vline(painter, node_x, cy + 4.0, bottom, color, stroke_w, l.dashed);
        } else {
            let to = Pos2::new(x_of(l.lane), bottom);
            draw_line(painter, Pos2::new(node_x, cy), to, color, stroke_w, l.dashed);
        }
    }

    // 5) 节点样式
    let center = Pos2::new(node_x, cy);
    // 空心节点内部填内容区背景色，露出圆环
    let bg = pal.canvas_bg;
    if is_head {
        // HEAD 提交：双层圆环，突出当前位置
        painter.circle_filled(center, 5.2, bg);
        painter.circle_stroke(center, 5.2, Stroke::new(1.8, node_color));
        painter.circle_filled(center, 2.2, node_color);
    } else if row.merge {
        // 合并提交：空心圆环
        painter.circle_filled(center, 4.2, bg);
        painter.circle_stroke(center, 4.2, Stroke::new(1.8, node_color));
    } else {
        // 普通提交：彩色实心圆；根提交线路在此结束（用稍大的实心圆）
        painter.circle_filled(center, if row.root { 3.8 } else { 3.4 }, node_color);
    }
}

fn draw_vline(
    painter: &egui::Painter,
    x: f32,
    y0: f32,
    y1: f32,
    color: Color32,
    width: f32,
    dashed: bool,
) {
    if y1 <= y0 {
        return;
    }
    draw_line(painter, Pos2::new(x, y0), Pos2::new(x, y1), color, width, dashed);
}

fn draw_line(
    painter: &egui::Painter,
    a: Pos2,
    b: Pos2,
    color: Color32,
    width: f32,
    dashed: bool,
) {
    let stroke = Stroke::new(width, color);
    if dashed {
        let shapes = egui::Shape::dashed_line(&[a, b], stroke, 3.0, 2.5);
        painter.extend(shapes);
    } else {
        painter.line_segment([a, b], stroke);
    }
}

/// 绘制叠放的引用标签（在给定 rect 内，左侧开始），返回（占用宽度, 命中响应）。
/// `show_text` 为 false 时只画图标（窄窗口）。
pub fn paint_ref_tags(
    ui: &mut egui::Ui,
    id: egui::Id,
    rect: Rect,
    refs: &[RefLabel],
    bg: Color32,
    pal: &Palette,
    show_text: bool,
) -> (f32, egui::Response) {
    if refs.is_empty() {
        let resp = ui.interact(Rect::from_min_size(rect.min, Vec2::ZERO), id, egui::Sense::hover());
        return (0.0, resp);
    }
    let Some((n, text, _truncated)) = compress_refs(refs) else {
        let resp = ui.interact(Rect::from_min_size(rect.min, Vec2::ZERO), id, egui::Sense::hover());
        return (0.0, resp);
    };
    // 图标错位叠放：每个图标间隔 9px（图标本身约 13px），最多画 3 个
    let icon_size = 13.0;
    let step = 9.0;
    let shown_icons = n.min(3);
    let x = rect.left();
    let cy = rect.center().y;
    let icon_font = FontId::new(icon_size, egui::FontFamily::Name("phosphor".into()));
    // 叠放图标自后向前绘制，保证最前面的（最重要类型）压在顶层；
    // 颜色按引用类型：本地分支 → 远程分支 → Tag → HEAD（游离 HEAD 单独存在时仍可见黄色）
    let kinds = ref_icon_kinds(refs, shown_icons);
    for (i, kind) in kinds.iter().enumerate().rev() {
        let color = ref_color(pal, *kind);
        let pos = Pos2::new(x + i as f32 * step + icon_size / 2.0, cy);
        // 先画一个背景小圆，让叠放有层次
        ui.painter().circle_filled(pos, 6.0, bg);
        ui.painter().text(
            pos,
            egui::Align2::CENTER_CENTER,
            icon::TAG,
            icon_font.clone(),
            color,
        );
    }
    let icons_w = (shown_icons as f32 - 1.0).max(0.0) * step + icon_size;
    let mut used = icons_w;

    if show_text {
        let max_w = (rect.right() - (rect.left() + icons_w + 4.0)).max(0.0);
        if max_w > 16.0 {
            let mut job = egui::text::LayoutJob::simple_singleline(
                text,
                FontId::proportional(12.0),
                pal.muted,
            );
            job.wrap = egui::text::TextWrapping {
                max_width: max_w,
                max_rows: 1,
                break_anywhere: true,
                overflow_character: Some('…'),
            };
            let galley = ui.painter().layout_job(job);
            let w = galley.size().x;
            let pos = Pos2::new(rect.left() + icons_w + 4.0, cy - galley.size().y / 2.0);
            ui.painter().galley(pos, galley, pal.muted);
            used += 4.0 + w;
        }
    }
    let hit = Rect::from_min_size(rect.min, Vec2::new(used.max(icon_size), rect.height()));
    let resp = ui.interact(hit, id, egui::Sense::hover());
    (used, resp)
}

/// 悬停引用气泡的状态（挂在 LogListState 上，跨帧保持）
#[derive(Clone, Debug, Default)]
pub struct RefTooltipState {
    /// 当前悬停的提交 hash
    pub hash: Option<String>,
    /// 开始悬停的时间
    pub since: Option<std::time::Instant>,
}

impl RefTooltipState {
    /// 记录本帧的悬停目标；返回是否已经悬停满 300ms 应显示气泡
    pub fn update(&mut self, hovered: Option<&str>, now: std::time::Instant) -> bool {
        match hovered {
            Some(h) => {
                if self.hash.as_deref() != Some(h) {
                    self.hash = Some(h.to_string());
                    self.since = Some(now);
                    false
                } else {
                    self.since.is_some_and(|t| now.duration_since(t).as_millis() >= 300)
                }
            }
            None => {
                self.hash = None;
                self.since = None;
                false
            }
        }
    }
}

/// 绘制引用气泡（在鼠标位置附近，自动判断屏幕边界）
pub fn paint_ref_bubble(
    ctx: &egui::Context,
    anchor: Pos2,
    refs: &[RefLabel],
    pal: &Palette,
) {
    if refs.is_empty() {
        return;
    }
    let font = FontId::proportional(12.5);
    let icon_font = FontId::new(13.0, egui::FontFamily::Name("phosphor".into()));
    let line_h = 22.0;
    let pad_x = 12.0;
    let pad_y = 8.0;
    // 每行：图标 + 名称
    let mut galleys: Vec<(String, std::sync::Arc<egui::Galley>)> = Vec::new();
    let mut max_w = 120.0_f32;
    for r in refs {
        let job = egui::text::LayoutJob::simple_singleline(
            r.name.clone(),
            font.clone(),
            pal.text,
        );
        let g = ctx.fonts_mut(|f| f.layout_job(job));
        max_w = max_w.max(g.size().x + 26.0);
        galleys.push((r.name.clone(), g));
    }
    let width = max_w + pad_x * 2.0;
    let height = refs.len() as f32 * line_h + pad_y * 2.0;
    let screen = ctx.content_rect();
    // 默认在锚点上方显示，空间不足则下方
    let mut x = anchor.x - width / 2.0;
    x = x.clamp(screen.left() + 4.0, (screen.right() - width - 4.0).max(screen.left() + 4.0));
    let mut y = anchor.y - height - 8.0;
    if y < screen.top() + 4.0 {
        y = anchor.y + 8.0;
    }
    let rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(width, height));
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::new("ref_tooltip_layer"),
    ));
    let bg = pal.panel_bg;
    let border = pal.muted.gamma_multiply(0.35);
    // 柔和阴影：外层逐级扩散的半透明圆角矩形
    for i in 0..4 {
        let grow = 2.0 + i as f32 * 1.5;
        let alpha = 0.10 - i as f32 * 0.02;
        painter.rect_filled(
            rect.expand(grow),
            CornerRadius::same(8),
            Color32::from_black_alpha((alpha * 255.0) as u8),
        );
    }
    painter.rect_filled(rect, CornerRadius::same(6), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0, border),
        egui::StrokeKind::Outside,
    );
    for (i, (r, g)) in refs.iter().zip(galleys.iter()).enumerate() {
        let cy = rect.top() + pad_y + i as f32 * line_h + line_h / 2.0;
        let color = ref_color(pal, r.kind);
        painter.text(
            Pos2::new(rect.left() + pad_x, cy),
            egui::Align2::LEFT_CENTER,
            icon::TAG,
            icon_font.clone(),
            color,
        );
        let pos = Pos2::new(rect.left() + pad_x + 18.0, cy - g.1.size().y / 2.0);
        painter.galley(pos, g.1.clone(), pal.text);
    }
}

/// 日志列表的列宽配置（表头显示时可拖拽调整，这里简化为固定比例）
#[derive(Clone, Debug)]
pub struct LogColumns {
    pub author_w: f32,
    pub time_w: f32,
    pub hash_w: f32,
}

impl Default for LogColumns {
    fn default() -> Self {
        Self {
            author_w: 110.0,
            time_w: 120.0,
            hash_w: 72.0,
        }
    }
}

/// 在列内绘制单行文本，超出列宽时省略号截断（保证不挤压相邻列）
fn paint_clipped_text(
    painter: &egui::Painter,
    rect: Rect,
    text: &str,
    font: FontId,
    color: Color32,
) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping {
        max_width: (rect.width() - 8.0).max(8.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = painter.layout_job(job);
    painter.galley(
        Pos2::new(rect.left() + 4.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
}

/// 绘制整个日志列表区域（在 `ui` 的可用区域内）。
///
/// 返回：需要执行的命令、是否需要加载更多。
pub fn draw_log_list(
    ui: &mut egui::Ui,
    commits: &[Commit],
    view: &[usize],
    graph: &[GraphRow],
    state: &mut LogListState,
    pal: &Palette,
) -> (Option<LogCmd>, bool) {
    let mut cmd: Option<LogCmd> = None;
    let mut load_more = false;

    // 动态路线图列宽：根据实际最大泳道数
    let max_lanes = graph
        .iter()
        .map(|r| r.max_lane() + 1)
        .max()
        .unwrap_or(1)
        .min(MAX_GRAPH_LANES)
        .max(1);
    let graph_w = GRAPH_PAD * 2.0 + (max_lanes as f32 - 1.0) * LANE_W + 10.0;
    let graph_w = graph_w.max(22.0);

    let total_w = ui.available_width();
    let show_text = total_w > 620.0;

    // 表头（默认隐藏，由眼睛图标控制）
    if state.show_header {
        let (hdr_rect, _) = ui.allocate_exact_size(egui::vec2(total_w, 22.0), egui::Sense::hover());
        let p = ui.painter_at(hdr_rect);
        let text_col_w = (hdr_rect.width() - graph_w - state.cols.author_w - state.cols.time_w - state.cols.hash_w).max(80.0);
        // 路线图列窄时用短标题「图」，否则「分支路线图」会被截断成「分…」
        let graph_title = if graph_w >= ui.painter()
                .layout_no_wrap(crate::t!(ColumnGraph).to_string(), FontId::proportional(12.0), pal.muted)
                .size()
                .x + 8.0
        {
            crate::t!(ColumnGraph)
        } else {
            crate::t!(ColumnGraphShort)
        };
        // 每列宽度：表头文字超出列宽时省略截断，避免与前后的表头文字重叠
        let cols = [
            (graph_w, graph_title),
            (text_col_w, crate::t!(ColumnMessage)),
            (state.cols.author_w, crate::t!(ColumnAuthor)),
            (state.cols.time_w, crate::t!(ColumnTime)),
            (state.cols.hash_w, crate::t!(ColumnHash)),
        ];
        let mut x = hdr_rect.left();
        for (w, title) in cols {
            let cell = Rect::from_min_size(Pos2::new(x, hdr_rect.top()), Vec2::new(w, hdr_rect.height()));
            paint_clipped_text(&p, cell, title, FontId::proportional(12.0), pal.muted);
            x += w;
        }
        ui.separator();
    }

    // 行与行之间不留间距，保证纵向线路跨行连续（不受行间距影响）
    ui.spacing_mut().item_spacing.y = 0.0;
    let row_h_with_spacing = ROW_H;
    let now_dt = chrono::Local::now();
    let now_instant = std::time::Instant::now();
    let mut hovered_ref_hash: Option<String> = None;
    let mut hovered_ref_commit: Option<usize> = None;
    let mut hovered_ref_pos: Option<Pos2> = None;

    let scroll = egui::ScrollArea::vertical()
        .id_salt("log_list_scroll")
        .auto_shrink([false, false])
        .show_rows(ui, row_h_with_spacing, view.len(), |ui, range| {
            let row_w = ui.available_width();
            let text_col_w = (row_w - graph_w - state.cols.author_w - state.cols.time_w - state.cols.hash_w).max(80.0);
            for idx in range {
                let c = &commits[view[idx]];
                let g = &graph[idx];
                let (rect, resp) = ui.allocate_exact_size(
                    egui::vec2(row_w, ROW_H),
                    egui::Sense::click(),
                );
                let selected = state.selected_hash.as_deref() == Some(c.hash.as_str());
                let hovered = resp.hovered();
                // 行背景：统一背景（无斑马纹），悬停/选中整行高亮
                let bg = if selected {
                    pal.row_selected
                } else if hovered {
                    pal.row_hover
                } else {
                    Color32::TRANSPARENT
                };
                if bg != Color32::TRANSPARENT {
                    ui.painter().rect_filled(rect, CornerRadius::ZERO, bg);
                }

                let painter = ui.painter_at(rect);
                // 1) 路线图
                let graph_rect = Rect::from_min_size(rect.min, Vec2::new(graph_w, ROW_H));
                let is_head = c.refs.iter().any(|r| r.kind == crate::git::RefKind::Head);
                paint_graph(&painter, graph_rect, g, is_head, pal);

                // 2) 提交信息 + 引用标签（合并为一列）
                let mut x = rect.left() + graph_w;
                let text_rect = Rect::from_min_size(
                    Pos2::new(x, rect.top()),
                    Vec2::new(text_col_w, ROW_H),
                );
                let refs = &c.refs;
                // 先测量提交信息宽度，引用标签紧跟在提交信息之后；
                // 空间不足时提交信息先截断，标签最多占提交信息列的 55%，不挤压作者/时间/Hash 列。
                let max_refs_w = text_col_w * 0.55;
                let (ref_icons_w, ref_text) = if refs.is_empty() {
                    (0.0, String::new())
                } else {
                    let (n, text, _) = compress_refs(refs).unwrap();
                    let icons_w = ((n as f32 - 1.0).max(0.0)) * 9.0 + 13.0;
                    (icons_w, text)
                };
                let ref_text_w = if show_text && !ref_text.is_empty() {
                    ui.painter()
                        .layout_no_wrap(ref_text.clone(), FontId::proportional(12.0), pal.muted)
                        .size()
                        .x
                } else {
                    0.0
                };
                let refs_w = if refs.is_empty() {
                    0.0
                } else {
                    (ref_icons_w + if ref_text_w > 0.0 { ref_text_w + 4.0 } else { 0.0 })
                        .min(max_refs_w)
                };
                let subject_max_w = (text_col_w - refs_w - 8.0).max(30.0);
                let subject_galley = {
                    let mut job = egui::text::LayoutJob::simple_singleline(
                        c.subject.clone(),
                        FontId::proportional(13.0),
                        pal.text,
                    );
                    job.wrap = egui::text::TextWrapping {
                        max_width: subject_max_w,
                        max_rows: 1,
                        break_anywhere: true,
                        overflow_character: Some('…'),
                    };
                    ui.painter().layout_job(job)
                };
                let subject_w = subject_galley.size().x;
                painter.galley(
                    Pos2::new(text_rect.left(), rect.center().y - subject_galley.size().y / 2.0),
                    subject_galley,
                    pal.text,
                );

                if !refs.is_empty() {
                    let refs_left = text_rect.left() + subject_w + 8.0;
                    let refs_rect = Rect::from_min_max(
                        Pos2::new(refs_left, rect.top()),
                        Pos2::new((refs_left + refs_w).min(text_rect.right()), rect.bottom()),
                    );
                    let tag_id = ui.id().with(("log_ref_tag", idx));
                    let tag_bg = if bg != Color32::TRANSPARENT { bg } else { pal.canvas_bg };
                    let (used, tag_resp) =
                        paint_ref_tags(ui, tag_id, refs_rect, refs, tag_bg, pal, show_text);
                    if tag_resp.hovered() {
                        hovered_ref_hash = Some(c.hash.clone());
                        hovered_ref_commit = Some(view[idx]);
                        hovered_ref_pos = Some(Pos2::new(
                            refs_rect.left() + used / 2.0,
                            rect.top(),
                        ));
                    }
                }

                // 3) 作者（独立列，适当加粗）
                x += text_col_w;
                let author_rect = Rect::from_min_size(Pos2::new(x, rect.top()), Vec2::new(state.cols.author_w, ROW_H));
                paint_clipped_text(
                    &painter,
                    author_rect,
                    &c.author,
                    FontId::proportional(12.5),
                    pal.text,
                );
                // 4) 时间
                x += state.cols.author_w;
                let time_text = format_commit_time(c.timestamp, now_dt);
                let time_rect = Rect::from_min_size(Pos2::new(x, rect.top()), Vec2::new(state.cols.time_w, ROW_H));
                paint_clipped_text(
                    &painter,
                    time_rect,
                    &time_text,
                    FontId::proportional(12.0),
                    pal.muted,
                );
                // 5) Hash（最右侧，等宽，短哈希；右对齐贴窗口右边缘）
                x += state.cols.time_w;
                let hash_rect = Rect::from_min_size(Pos2::new(x, rect.top()), Vec2::new(state.cols.hash_w, ROW_H));
                let hash_galley = ui.painter().layout_no_wrap(
                    c.short.clone(),
                    FontId::monospace(12.0),
                    pal.muted,
                );
                let hash_x = (hash_rect.right() - 8.0 - hash_galley.size().x).max(hash_rect.left() + 4.0);
                painter.galley(
                    Pos2::new(hash_x, rect.center().y - hash_galley.size().y / 2.0),
                    hash_galley,
                    pal.muted,
                );

                if resp.clicked() {
                    state.selected_hash = Some(c.hash.clone());
                    cmd = Some(LogCmd::Open(c.hash.clone()));
                }
                resp.context_menu(|ui| {
                    ui.label(egui::RichText::new(&c.short).monospace());
                    ui.separator();
                    if ui.button(crate::t!(MenuViewCommit)).clicked() {
                        state.selected_hash = Some(c.hash.clone());
                        cmd = Some(LogCmd::Open(c.hash.clone()));
                        ui.close();
                    }
                    if ui.button(crate::t!(MenuCompareWith)).clicked() {
                        cmd = Some(LogCmd::Compare(c.hash.clone()));
                        ui.close();
                    }
                    if ui.button(crate::t!(MenuMergeIntoCurrent)).clicked() {
                        cmd = Some(LogCmd::Merge(c.hash.clone()));
                        ui.close();
                    }
                    if ui.button(crate::t!(MenuTagHere)).clicked() {
                        cmd = Some(LogCmd::Tag(c.hash.clone()));
                        ui.close();
                    }
                    if ui.button(crate::t!(MenuCherryPick)).clicked() {
                        cmd = Some(LogCmd::CherryPick(c.hash.clone()));
                        ui.close();
                    }
                    if ui.button(crate::t!(MenuRevert)).clicked() {
                        cmd = Some(LogCmd::Revert(c.hash.clone()));
                        ui.close();
                    }
                    ui.separator();
                    if ui.button(crate::t!(MenuResetSoft)).clicked() {
                        cmd = Some(LogCmd::Reset(c.hash.clone(), crate::git::ResetMode::Soft));
                        ui.close();
                    }
                    if ui.button(crate::t!(MenuResetMixed)).clicked() {
                        cmd = Some(LogCmd::Reset(c.hash.clone(), crate::git::ResetMode::Mixed));
                        ui.close();
                    }
                    ui.separator();
                    if ui
                        .button(crate::ui::danger_text(crate::t!(MenuResetHard), pal))
                        .clicked()
                    {
                        cmd = Some(LogCmd::Reset(c.hash.clone(), crate::git::ResetMode::Hard));
                        ui.close();
                    }
                });
            }
        });

    // 滚动到底部附近时触发加载更多；只有用户已经向下滚动过才触发，
    // 避免窗口很高、首屏不足一屏时反复加载
    if state.has_more
        && scroll.state.offset.y > 0.0
        && scroll.state.offset.y + scroll.inner_rect.height() >= scroll.content_size.y - ROW_H * 4.0
    {
        load_more = true;
    }

    // 引用悬停气泡：300ms 延迟
    let show_bubble = state.tooltip.update(hovered_ref_hash.as_deref(), now_instant);
    if show_bubble {
        if let (Some(idx), Some(pos)) = (hovered_ref_commit, hovered_ref_pos) {
            paint_ref_bubble(ui.ctx(), pos, &commits[idx].refs, pal);
            // 气泡显示期间持续重绘
            ui.ctx().request_repaint();
        }
    } else if hovered_ref_hash.is_some() {
        // 悬停中但尚未到 300ms：安排下一次重绘
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }

    (cmd, load_more)
}

/// 眼睛图标：列表控制菜单（显示/隐藏表头，仍保留眼睛占位）
pub fn list_control_menu(resp: &egui::Response, state: &mut LogListState, pal: &Palette) {
    egui::Popup::from_toggle_button_response(resp)
        .kind(egui::PopupKind::Menu)
        .layout(egui::Layout::top_down_justified(egui::Align::Min))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(180.0)
        .gap(2.0)
        .show(|ui| {
            ui.set_min_width(160.0);
            ui.label(egui::RichText::new(crate::t!(ListDisplay)).small().strong().color(pal.muted));
            ui.add_space(2.0);
            ui.checkbox(&mut state.show_header, crate::t!(ShowHeader));
        });
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::RefLabel;

    fn r(kind: RefKind, name: &str) -> RefLabel {
        RefLabel {
            kind,
            name: name.to_string(),
        }
    }

    #[test]
    fn compress_refs_matches_spec_examples() {
        // 无引用
        assert!(compress_refs(&[]).is_none());
        // 单个本地分支：◇ main
        let (n, t, _) = compress_refs(&[r(RefKind::LocalBranch, "main")]).unwrap();
        assert_eq!((n, t.as_str()), (1, "main"));
        // 单个远程分支
        let (n, t, _) = compress_refs(&[r(RefKind::RemoteBranch, "origin/main")]).unwrap();
        assert_eq!((n, t.as_str()), (1, "origin/main"));
        // 单个标签
        let (n, t, _) = compress_refs(&[r(RefKind::Tag, "v1.0.0")]).unwrap();
        assert_eq!((n, t.as_str()), (1, "v1.0.0"));
        // main + origin/main：◇◇ origin & main
        let (n, t, _) = compress_refs(&[
            r(RefKind::LocalBranch, "main"),
            r(RefKind::RemoteBranch, "origin/main"),
        ])
        .unwrap();
        assert_eq!((n, t.as_str()), (2, "origin & main"));
        // HEAD + feat/v1.0 + origin/feat/v1.0：◇◇◇ origin & feat/v1.0
        let (n, t, _) = compress_refs(&[
            r(RefKind::Head, "HEAD"),
            r(RefKind::LocalBranch, "feat/v1.0"),
            r(RefKind::RemoteBranch, "origin/feat/v1.0"),
        ])
        .unwrap();
        assert_eq!((n, t.as_str()), (3, "origin & feat/v1.0"));
        // feat/v1.0 + dev + other：◇◇ feat/v1.0 +2（图标最多叠 3 个）
        let (n, t, _) = compress_refs(&[
            r(RefKind::LocalBranch, "feat/v1.0"),
            r(RefKind::LocalBranch, "dev"),
            r(RefKind::LocalBranch, "other"),
        ])
        .unwrap();
        assert_eq!((n, t.as_str()), (3, "feat/v1.0 +2"));
        // 游离 HEAD 无分支
        let (n, t, _) = compress_refs(&[r(RefKind::Head, "HEAD")]).unwrap();
        assert_eq!((n, t.as_str()), (1, "HEAD"));
    }

    #[test]
    fn format_commit_time_today_yesterday_and_date() {
        use chrono::{Datelike as _, TimeZone as _};
        let now = chrono::Local
            .with_ymd_and_hms(2026, 12, 24, 15, 30, 0)
            .single()
            .unwrap();
        let today_ts = chrono::Local
            .with_ymd_and_hms(2026, 12, 24, 14, 33, 0)
            .single()
            .unwrap()
            .timestamp();
        let yday_ts = chrono::Local
            .with_ymd_and_hms(2026, 12, 23, 9, 5, 0)
            .single()
            .unwrap()
            .timestamp();
        let old_ts = chrono::Local
            .with_ymd_and_hms(2026, 12, 21, 14, 33, 0)
            .single()
            .unwrap()
            .timestamp();
        assert_eq!(format_commit_time(today_ts, now), "今天 14:33");
        assert_eq!(format_commit_time(yday_ts, now), "昨天 09:05");
        assert_eq!(format_commit_time(old_ts, now), "2026/12/21 14:33");
        assert_eq!(now.year(), 2026);
    }
}
