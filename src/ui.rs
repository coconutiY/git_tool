//! 弹窗 / 对话框公共样式组件。
//!
//! 约定见 docs/开发规范.md：
//! - 模态对话框统一用 `dialog_modal`（`dialog_frame` 提供背景、圆角、边框、阴影、内边距）。
//! - 标题统一用 `dialog_header`（左侧图标 + 粗体标题 + 下划线）。
//! - 表单用 `form_row` / `egui::Grid` 对齐标签与输入框。
//! - 底部按钮统一用 `dialog_footer`，主/危险/次要按钮分别用
//!   `primary_button` / `danger_button` / `secondary_button`。

use crate::theme::{Palette, icon_text};
use eframe::egui::{self, Color32, CornerRadius};

/// 弹窗边框色（比 palette.panel_bg 略亮/略暗的 1px 描边）
fn dialog_border(pal: &Palette) -> Color32 {
    pal.muted.gamma_multiply(0.35)
}

/// 卡片/弹窗内嵌表单背景色
fn card_fill(pal: &Palette) -> Color32 {
    pal.muted.gamma_multiply(0.10)
}

/// 统一的弹窗 Frame：背景、圆角 8、1px 边框、阴影、内边距 20×16
pub fn dialog_frame(pal: &Palette) -> egui::Frame {
    egui::Frame::NONE
        .fill(pal.panel_bg)
        .stroke(egui::Stroke::new(1.0, dialog_border(pal)))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(20, 16))
        .shadow(egui::epaint::Shadow {
            offset: [0, 6],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(140),
        })
}

/// 统一的模态对话框：居中 + 半透明遮罩 + `dialog_frame`
pub fn dialog_modal(id: egui::Id, pal: &Palette) -> egui::Modal {
    egui::Modal::new(id)
        .frame(dialog_frame(pal))
        .backdrop_color(Color32::from_black_alpha(120))
}

/// 标题行：左侧图标 + 粗体标题 + 下方分隔线
pub fn dialog_header(
    ui: &mut egui::Ui,
    icon: &str,
    icon_color: Color32,
    title: impl Into<String>,
    pal: &Palette,
) {
    ui.horizontal(|ui| {
        ui.label(icon_text(icon, icon_color).size(18.0));
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(title.into())
                .size(16.0)
                .strong()
                .color(pal.text),
        );
    });
    ui.add_space(6.0);
    ui.separator();
    ui.add_space(6.0);
}

/// 表单行：固定宽度右对齐标签 + 占满剩余宽度的控件
pub fn form_row(
    ui: &mut egui::Ui,
    label: &str,
    pal: &Palette,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(92.0, ui.spacing().interact_size.y),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                ui.label(egui::RichText::new(label).color(pal.muted));
            },
        );
        ui.add_space(8.0);
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            add_contents(ui);
        });
    });
}

/// 底部按钮区：分隔线 + 按钮行。`add_buttons` 里用 `primary_button` 等绘制按钮，
/// 调用顺序为「次要动作在左，主要动作在右」时请用 `with_layout(right_to_left)` 包裹主按钮。
pub fn dialog_footer(ui: &mut egui::Ui, add_buttons: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        add_buttons(ui);
    });
}

/// 次要按钮（描边，灰色文字）
pub fn secondary_button(text: impl Into<String>, pal: &Palette) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text.into()).color(pal.text))
        .fill(Color32::TRANSPARENT)
        .stroke(egui::Stroke::new(1.0, dialog_border(pal)))
        .corner_radius(CornerRadius::same(5))
        .min_size(egui::vec2(72.0, 28.0))
}

/// 主按钮（蓝色实心、白色文字）
pub fn primary_button(text: impl Into<String>, pal: &Palette) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(text.into())
            .strong()
            .color(Color32::WHITE),
    )
    .fill(pal.accent_blue)
    .stroke(egui::Stroke::NONE)
    .corner_radius(CornerRadius::same(5))
    .min_size(egui::vec2(72.0, 28.0))
}

/// 危险按钮（红色实心、白色文字）
pub fn danger_button(text: impl Into<String>, pal: &Palette) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(text.into())
            .strong()
            .color(Color32::WHITE),
    )
    .fill(pal.diff_del)
    .stroke(egui::Stroke::NONE)
    .corner_radius(CornerRadius::same(5))
    .min_size(egui::vec2(72.0, 28.0))
}

/// 危险操作的警示横幅（红色浅底 + 警告图标 + 提示文案）
pub fn danger_banner(ui: &mut egui::Ui, text: impl Into<String>, pal: &Palette) {
    egui::Frame::NONE
        .fill(pal.diff_del.gamma_multiply(0.12))
        .stroke(egui::Stroke::new(1.0, pal.diff_del.gamma_multiply(0.5)))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(icon_text(crate::theme::icon::WARNING, pal.diff_del));
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(text.into())
                        .color(pal.diff_del)
                        .strong(),
                );
            });
        });
}

/// 卡片容器：窗口内嵌编辑表单用，代替裸 `ui.group`
pub fn card_frame(pal: &Palette) -> egui::Frame {
    egui::Frame::NONE
        .fill(card_fill(pal))
        .stroke(egui::Stroke::new(1.0, dialog_border(pal)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(12, 10))
}

/// 卡片标题（小号粗体 + 弱化色）
pub fn card_title(ui: &mut egui::Ui, text: impl Into<String>, pal: &Palette) {
    ui.label(
        egui::RichText::new(text.into())
            .strong()
            .color(pal.text),
    );
    ui.add_space(4.0);
}

/// 不同尺寸的提示文本（弱化色）
pub fn hint(ui: &mut egui::Ui, text: impl Into<String>, pal: &Palette) {
    ui.label(
        egui::RichText::new(text.into())
            .small()
            .color(pal.muted),
    );
}

/// 返回按钮：无边框，左侧图标 + 文字；悬停时显示浅色圆角底
pub fn back_button(ui: &mut egui::Ui, label: &str, pal: &Palette) -> egui::Response {
    let icon_font = egui::FontId::new(15.0, egui::FontFamily::Name("phosphor".into()));
    let text_font = egui::FontId::proportional(13.0);
    let text_galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), text_font.clone(), pal.text);
    // 图标字号 + 文字字号都按 egui 的墨水边界（mesh_bounds）测量，后面再按可见中心对齐
    let probe_icon = ui
        .painter()
        .layout_no_wrap(crate::theme::icon::ARROW_LEFT.to_string(), icon_font.clone(), pal.muted);
    let pad_x = 7.0;
    let gap = 4.0;
    let width = pad_x * 2.0 + probe_icon.size().x + gap + text_galley.size().x;
    let height = 24.0_f32.max(text_galley.size().y + 6.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    let hovered = resp.hovered();
    if hovered {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(4), pal.muted.gamma_multiply(0.14));
    }
    let icon_color = if hovered { pal.accent_blue } else { pal.muted };
    let icon_galley = ui
        .painter()
        .layout_no_wrap(crate::theme::icon::ARROW_LEFT.to_string(), icon_font, icon_color);
    // 图标字体带 y_offset_factor 下移且行高与中文字体不同，按整块 galley 居中会让箭头偏低；
    // 改为各自墨水边界的垂直中心都对齐到按钮中心。
    let cy = rect.center().y;
    let icon_ink_cy = (icon_galley.mesh_bounds.top() + icon_galley.mesh_bounds.bottom()) / 2.0;
    let text_ink_cy = (text_galley.mesh_bounds.top() + text_galley.mesh_bounds.bottom()) / 2.0;
    let icon_x = rect.left() + pad_x - icon_galley.mesh_bounds.left().min(0.0);
    ui.painter().galley(
        egui::pos2(icon_x, cy - icon_ink_cy),
        icon_galley,
        icon_color,
    );
    let text_x = rect.left() + pad_x + probe_icon.size().x + gap;
    ui.painter()
        .galley(egui::pos2(text_x, cy - text_ink_cy), text_galley, pal.text);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 右键菜单危险项文字
pub fn danger_text(text: impl Into<String>, pal: &Palette) -> egui::RichText {
    egui::RichText::new(text.into()).color(pal.diff_del)
}

/// 窗口标题栏自定义用的图标 + 标题文本（供 `Window::new` 使用）
pub fn window_title(icon: &str, title: &str, pal: &Palette) -> egui::WidgetText {
    egui::RichText::new(format!("{icon} {title}"))
        .color(pal.text)
        .into()
}
