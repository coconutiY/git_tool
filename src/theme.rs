//! 主题与图标：VSCode Dark+ / Light+ 配色的 egui 视觉样式 + Phosphor 图标字体。

use eframe::egui::{self, Color32, CornerRadius, FontFamily, Stroke, Visuals};

/// 供 UI 引用的语义色（随主题切换）
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// diff 新增行
    pub diff_add: Color32,
    /// diff 删除行
    pub diff_del: Color32,
    /// diff hunk 头
    pub diff_hunk: Color32,
    /// diff 元信息
    pub diff_meta: Color32,
    /// 普通文本
    pub text: Color32,
    /// 弱化文本
    pub muted: Color32,
    /// 分支/ref 标签
    pub accent_green: Color32,
    pub accent_blue: Color32,
    /// 状态字母颜色
    pub st_m: Color32,
    pub st_a: Color32,
    pub st_d: Color32,
    pub st_r: Color32,
    pub st_u: Color32,
    pub st_q: Color32,
    /// 图标颜色
    pub icon_folder: Color32,
    pub icon_file: Color32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    pub fn toggle(self) -> Self {
        match self {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
        }
    }

    pub fn is_dark(self) -> bool {
        matches!(self, ThemeMode::Dark)
    }
}

// VSCode Dark+ 配色
const DARK_PANEL: Color32 = Color32::from_rgb(0x1e, 0x1e, 0x1e);
const DARK_SIDEBAR: Color32 = Color32::from_rgb(0x25, 0x25, 0x26);
const DARK_WIDGET: Color32 = Color32::from_rgb(0x2d, 0x2d, 0x30);
const DARK_WIDGET_HOVER: Color32 = Color32::from_rgb(0x3a, 0x3a, 0x3d);
const DARK_INPUT: Color32 = Color32::from_rgb(0x3c, 0x3c, 0x3c);
const DARK_TEXT: Color32 = Color32::from_rgb(0xcc, 0xcc, 0xcc);
const DARK_TEXT_BRIGHT: Color32 = Color32::from_rgb(0xe7, 0xe7, 0xe7);

// VSCode Light+ 配色
const LIGHT_PANEL: Color32 = Color32::from_rgb(0xff, 0xff, 0xff);
const LIGHT_SIDEBAR: Color32 = Color32::from_rgb(0xf3, 0xf3, 0xf3);
const LIGHT_WIDGET: Color32 = Color32::from_rgb(0xe8, 0xe8, 0xe8);
const LIGHT_WIDGET_HOVER: Color32 = Color32::from_rgb(0xdc, 0xdc, 0xdc);
const LIGHT_INPUT: Color32 = Color32::from_rgb(0xff, 0xff, 0xff);
const LIGHT_TEXT: Color32 = Color32::from_rgb(0x3b, 0x3b, 0x3b);
const LIGHT_TEXT_BRIGHT: Color32 = Color32::from_rgb(0x1f, 0x1f, 0x1f);

fn widget_visuals(
    bg: Color32,
    weak_bg: Color32,
    stroke: Stroke,
    fg: Stroke,
    radius: u8,
) -> egui::style::WidgetVisuals {
    egui::style::WidgetVisuals {
        bg_fill: bg,
        weak_bg_fill: weak_bg,
        bg_stroke: stroke,
        corner_radius: CornerRadius::same(radius),
        fg_stroke: fg,
        expansion: 0.0,
    }
}

fn build_visuals(dark: bool) -> Visuals {
    let (panel, widget, hover, input, text, text_bright, border, shadow) = if dark {
        (
            DARK_PANEL,
            DARK_WIDGET,
            DARK_WIDGET_HOVER,
            DARK_INPUT,
            DARK_TEXT,
            DARK_TEXT_BRIGHT,
            Color32::from_rgb(0x3c, 0x3c, 0x3c),
            Color32::from_black_alpha(120),
        )
    } else {
        (
            LIGHT_PANEL,
            LIGHT_WIDGET,
            LIGHT_WIDGET_HOVER,
            LIGHT_INPUT,
            LIGHT_TEXT,
            LIGHT_TEXT_BRIGHT,
            Color32::from_rgb(0xd0, 0xd0, 0xd0),
            Color32::from_black_alpha(40),
        )
    };

    // 选中色：VSCode 的列表选中背景
    let selection_bg = if dark {
        Color32::from_rgb(0x09, 0x47, 0x71)
    } else {
        Color32::from_rgb(0xcc, 0xe8, 0xf9)
    };
    let selection_fg = if dark { Color32::WHITE } else { text_bright };

    let text_color = Color32::from_rgb(
        ((text.r() as u16 + text_bright.r() as u16) / 2) as u8,
        ((text.g() as u16 + text_bright.g() as u16) / 2) as u8,
        ((text.b() as u16 + text_bright.b() as u16) / 2) as u8,
    );

    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    v.dark_mode = dark;
    v.panel_fill = panel;
    v.window_fill = if dark {
        Color32::from_rgb(0x25, 0x25, 0x26)
    } else {
        Color32::from_rgb(0xfc, 0xfc, 0xfc)
    };
    v.window_stroke = Stroke::new(1.0, border);
    v.window_corner_radius = CornerRadius::same(6);
    v.menu_corner_radius = CornerRadius::same(6);
    v.window_shadow = egui::epaint::Shadow {
        offset: [0, 4],
        blur: 16,
        spread: 0,
        color: shadow,
    };
    v.popup_shadow = egui::epaint::Shadow {
        offset: [0, 3],
        blur: 12,
        spread: 0,
        color: shadow,
    };
    v.extreme_bg_color = input;
    v.faint_bg_color = if dark {
        Color32::from_rgb(0x2a, 0x2a, 0x2a)
    } else {
        Color32::from_rgb(0xf5, 0xf5, 0xf5)
    };
    v.code_bg_color = if dark {
        Color32::from_rgb(0x2a, 0x2a, 0x2a)
    } else {
        Color32::from_rgb(0xf0, 0xf0, 0xf0)
    };
    v.hyperlink_color = Color32::from_rgb(0x37, 0x94, 0xff);
    v.warn_fg_color = Color32::from_rgb(0xcc, 0xa7, 0x00);
    v.error_fg_color = Color32::from_rgb(0xf1, 0x4c, 0x4c);
    v.text_edit_bg_color = Some(input);
    v.striped = true;
    v.override_text_color = Some(text_color);

    v.selection.bg_fill = selection_bg;
    v.selection.stroke = Stroke::new(1.0, selection_fg);

    let radius = 4;
    let noninteractive = widget_visuals(panel, panel, Stroke::new(1.0, border), Stroke::new(1.0, text), radius);
    let inactive = widget_visuals(widget, widget, Stroke::NONE, Stroke::new(1.0, text), radius);
    let hovered = widget_visuals(hover, hover, Stroke::NONE, Stroke::new(1.0, text_bright), radius);
    let active = widget_visuals(selection_bg, selection_bg, Stroke::NONE, Stroke::new(1.0, selection_fg), radius);
    let open = widget_visuals(hover, widget, Stroke::NONE, Stroke::new(1.0, text_bright), radius);

    v.widgets = egui::style::Widgets {
        noninteractive,
        inactive,
        hovered,
        active,
        open,
    };
    v
}

/// 暗/亮两套主题各自的语义色
pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            diff_add: Color32::from_rgb(0x4e, 0xc9, 0x80),
            diff_del: Color32::from_rgb(0xf1, 0x6c, 0x6c),
            diff_hunk: Color32::from_rgb(0x56, 0x9c, 0xd6),
            diff_meta: Color32::from_rgb(0x85, 0x85, 0x85),
            text: DARK_TEXT,
            muted: Color32::from_rgb(0x85, 0x85, 0x85),
            accent_green: Color32::from_rgb(0x4e, 0xc9, 0x80),
            accent_blue: Color32::from_rgb(0x56, 0x9c, 0xd6),
            st_m: Color32::from_rgb(0xe2, 0xc0, 0x8d),
            st_a: Color32::from_rgb(0x73, 0xc9, 0x91),
            st_d: Color32::from_rgb(0xf1, 0x4c, 0x4c),
            st_r: Color32::from_rgb(0x6c, 0xb6, 0xf0),
            st_u: Color32::from_rgb(0xf0, 0x7a, 0xb8),
            st_q: Color32::from_rgb(0x9a, 0x9a, 0x9a),
            icon_folder: Color32::from_rgb(0xdc, 0xdc, 0xaa),
            icon_file: Color32::from_rgb(0xb0, 0xb0, 0xb0),
        }
    } else {
        Palette {
            diff_add: Color32::from_rgb(0x2e, 0x8b, 0x57),
            diff_del: Color32::from_rgb(0xcc, 0x33, 0x33),
            diff_hunk: Color32::from_rgb(0x04, 0x51, 0xa5),
            diff_meta: Color32::from_rgb(0x6e, 0x76, 0x81),
            text: LIGHT_TEXT,
            muted: Color32::from_rgb(0x6e, 0x76, 0x81),
            accent_green: Color32::from_rgb(0x2e, 0x8b, 0x57),
            accent_blue: Color32::from_rgb(0x04, 0x51, 0xa5),
            st_m: Color32::from_rgb(0x9a, 0x6b, 0x1e),
            st_a: Color32::from_rgb(0x2e, 0x8b, 0x57),
            st_d: Color32::from_rgb(0xcc, 0x33, 0x33),
            st_r: Color32::from_rgb(0x04, 0x51, 0xa5),
            st_u: Color32::from_rgb(0xb3, 0x2f, 0x8a),
            st_q: Color32::from_rgb(0x6e, 0x76, 0x81),
            icon_folder: Color32::from_rgb(0xc0, 0x8a, 0x3e),
            icon_file: Color32::from_rgb(0x77, 0x77, 0x77),
        }
    }
}

/// 安装 VSCode 风格的两套主题到 egui 上下文，并设置当前模式
pub fn apply(ctx: &egui::Context, mode: ThemeMode) {
    ctx.set_visuals_of(egui::Theme::Dark, build_visuals(true));
    ctx.set_visuals_of(egui::Theme::Light, build_visuals(false));
    ctx.set_theme(match mode {
        ThemeMode::Dark => egui::ThemePreference::Dark,
        ThemeMode::Light => egui::ThemePreference::Light,
    });
    // 让操作系统窗口（标题栏/边框）也跟随主题：Windows 上是深色/浅色标题栏
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(match mode {
        ThemeMode::Dark => egui::SystemTheme::Dark,
        ThemeMode::Light => egui::SystemTheme::Light,
    }));
}


/// Phosphor 图标字体（MIT/Apache-2.0，见 assets/fonts/）
pub const PHOSPHOR_BYTES: &[u8] = include_bytes!("../assets/fonts/Phosphor.ttf");

/// 侧边栏/面板填充色（VSCode 侧栏略深于编辑区）
pub fn sidebar_fill(dark: bool) -> Color32 {
    if dark { DARK_SIDEBAR } else { LIGHT_SIDEBAR }
}

#[allow(dead_code)]
pub mod icon {
    pub const FOLDER: &str = "\u{E24A}";
    pub const FOLDER_OPEN: &str = "\u{E256}";
    pub const FILE: &str = "\u{E230}";
    pub const FILE_CODE: &str = "\u{E914}";
    pub const FILE_TEXT: &str = "\u{E23A}";
    pub const FILE_MD: &str = "\u{ED50}";
    pub const FILE_CSS: &str = "\u{EB34}";
    pub const FILE_HTML: &str = "\u{EB38}";
    pub const FILE_JS: &str = "\u{EB24}";
    pub const FILE_JSX: &str = "\u{EB3A}";
    pub const FILE_TS: &str = "\u{EB26}";
    pub const FILE_TSX: &str = "\u{EB3C}";
    pub const FILE_RS: &str = "\u{EB28}";
    pub const FILE_PY: &str = "\u{EB2C}";
    pub const FILE_C: &str = "\u{EB32}";
    pub const FILE_CPP: &str = "\u{EB2E}";
    pub const FILE_JSON: &str = "\u{E860}";
    pub const FILE_LOCK: &str = "\u{E95C}";
    pub const FILE_IMAGE: &str = "\u{EA24}";
    pub const FILE_ZIP: &str = "\u{E958}";
    pub const GIT_BRANCH: &str = "\u{E278}";
    pub const GIT_COMMIT: &str = "\u{E27A}";
    pub const GIT_MERGE: &str = "\u{E280}";
    pub const SUN: &str = "\u{E472}";
    pub const MOON: &str = "\u{E330}";
    pub const ARROW_LEFT: &str = "\u{E058}";
    pub const ARROW_CLOCKWISE: &str = "\u{E036}";
    pub const PLUS: &str = "\u{E3D4}";
    pub const X: &str = "\u{E4F6}";
    pub const CARET_DOWN: &str = "\u{E136}";
    pub const CARET_RIGHT: &str = "\u{E13A}";
    pub const CHECK: &str = "\u{E182}";
    pub const WARNING: &str = "\u{E4E0}";
    pub const INFO: &str = "\u{E2CE}";
    pub const FILES: &str = "\u{E710}";
    pub const TREE_STRUCTURE: &str = "\u{E67C}";
    pub const PALETTE: &str = "\u{E6C8}";
    pub const TRASH: &str = "\u{E4A6}";
    pub const MAGNIFYING_GLASS: &str = "\u{E30C}";
}

/// 按文件名/扩展名选文件图标
pub fn file_icon(name: &str) -> &'static str {
    let lower = name.to_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    match lower.as_str() {
        "cargo.toml" | "cargo.lock" | "package.json" | "package-lock.json" | "tsconfig.json" => {
            return icon::FILE_JSON;
        }
        ".gitignore" | ".gitattributes" | ".gitmodules" => return icon::FILES,
        _ => {}
    }
    match ext {
        "rs" => icon::FILE_RS,
        "js" | "mjs" | "cjs" => icon::FILE_JS,
        "jsx" => icon::FILE_JSX,
        "ts" => icon::FILE_TS,
        "tsx" => icon::FILE_TSX,
        "py" => icon::FILE_PY,
        "c" | "h" => icon::FILE_C,
        "cpp" | "cc" | "cxx" | "hpp" => icon::FILE_CPP,
        "json" | "toml" | "yaml" | "yml" | "ini" => icon::FILE_JSON,
        "css" | "scss" | "less" => icon::FILE_CSS,
        "html" | "htm" => icon::FILE_HTML,
        "md" | "markdown" => icon::FILE_MD,
        "txt" => icon::FILE_TEXT,
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "ico" => icon::FILE_IMAGE,
        "zip" | "gz" | "tar" | "7z" | "rar" => icon::FILE_ZIP,
        "lock" => icon::FILE_LOCK,
        _ => icon::FILE,
    }
}

/// 用图标字体把图标绘制成一个 `RichText`（配合 ui.label 用）
pub fn icon_text(icon: &str, color: Color32) -> egui::RichText {
    egui::RichText::new(icon)
        .family(FontFamily::Name("phosphor".into()))
        .color(color)
}

/// 注册 Phosphor 图标字体（放到 Proportional 回退链末尾之后、CJK 之前的独立 family）
pub fn install_icon_font(ctx: &egui::Context) {
    let data = egui::FontData::from_static(PHOSPHOR_BYTES).tweak(egui::FontTweak {
        y_offset_factor: 0.1,
        ..Default::default()
    });
    // 同时挂到默认字体族的回退链末尾，这样普通文本里混排的图标字符（如 heading 里的）
    // 也能渲染出字形，而不是方框
    let mut families = vec![egui::epaint::text::InsertFontFamily {
        family: FontFamily::Name("phosphor".into()),
        priority: egui::epaint::text::FontPriority::Lowest,
    }];
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        families.push(egui::epaint::text::InsertFontFamily {
            family,
            priority: egui::epaint::text::FontPriority::Lowest,
        });
    }
    ctx.add_font(egui::epaint::text::FontInsert::new("phosphor", data, families));
}
