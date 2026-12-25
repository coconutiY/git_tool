//! 外部编辑器集成：检测常见 IDE/编辑器，用 `{path}` / `{line}` 模板命令打开工作区文件并定位到指定行。
//!
//! 设置保存在 `%APPDATA%/git_tool/settings.json`（或 `$HOME/.config/git_tool/settings.json`），
//! 只包含自定义命令模板，不涉及任何凭据。

use crate::theme::{Palette, icon, icon_text};
use crate::{t, tr};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 预设编辑器：`spec` 是完整命令行模板，第一个词是程序名。
struct Preset {
    id: &'static str,
    label: &'static str,
    spec: &'static str,
    /// 除 PATH 外还要检查的常见安装位置（相对路径由 `common_paths` 展开）
    extra: &'static [&'static str],
}

const PRESETS: &[Preset] = &[
    Preset { id: "vscode", label: "VS Code", spec: "code --goto \"{path}:{line}\"", extra: &["{LOCALAPPDATA}/Programs/Microsoft VS Code/bin/code.cmd", "{ProgramFiles}/Microsoft VS Code/bin/code.cmd"] },
    Preset { id: "vscode-insiders", label: "VS Code Insiders", spec: "code-insiders --goto \"{path}:{line}\"", extra: &["{LOCALAPPDATA}/Programs/Microsoft VS Code Insiders/bin/code-insiders.cmd"] },
    Preset { id: "cursor", label: "Cursor", spec: "cursor --goto \"{path}:{line}\"", extra: &["{LOCALAPPDATA}/Programs/cursor/resources/app/bin/cursor.cmd"] },
    Preset { id: "vscodium", label: "VSCodium", spec: "codium --goto \"{path}:{line}\"", extra: &["{LOCALAPPDATA}/Programs/VSCodium/bin/codium.cmd"] },
    Preset { id: "idea", label: "IntelliJ IDEA", spec: "idea64 --line {line} \"{path}\"", extra: &[] },
    Preset { id: "idea-ultimate", label: "IntelliJ IDEA", spec: "idea --line {line} \"{path}\"", extra: &[] },
    Preset { id: "notepadpp", label: "Notepad++", spec: "notepad++ -n{line} \"{path}\"", extra: &["{ProgramFiles}/Notepad++/notepad++.exe"] },
];

/// 一个可直接启动的编辑器条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Editor {
    pub id: String,
    pub label: String,
    /// 可执行文件（绝对路径或 PATH 中的名字）
    pub program: String,
    /// 参数模板（未展开），可含 `{path}` / `{line}` / `{col}`
    pub args: Vec<String>,
    pub custom: bool,
}

/// 持久化设置。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    /// 自定义命令模板，例如 `code --goto "{path}:{line}"`；为空表示未设置
    #[serde(default)]
    pub custom_command: Option<String>,
    /// 当前可用的编辑器（检测结果 + 自定义命令），不写入磁盘
    /// 主题：true 为深色（默认），false 为浅色
    #[serde(default = "default_dark_theme")]
    pub dark_theme: bool,
    /// 界面语言：`"zh-CN"`（默认）或 `"en"`
    #[serde(default)]
    pub language: Option<String>,
    /// 是否开启文件监视自动刷新
    #[serde(default = "default_auto_refresh")]
    pub auto_refresh: bool,
    /// 上次打开的仓库路径
    #[serde(default)]
    pub last_repo: Option<String>,
    #[serde(skip)]
    pub editors: Vec<Editor>,
}

fn default_dark_theme() -> bool {
    true
}

fn default_auto_refresh() -> bool {
    true
}

/// 设置文件里保存的语言代码（与 `i18n::Lang` 对应，不依赖 i18n 模块）。
pub const LANG_ZH: &str = "zh-CN";
pub const LANG_EN: &str = "en";

impl Default for Settings {
    fn default() -> Self {
        Self {
            custom_command: None,
            dark_theme: true,
            language: None,
            auto_refresh: true,
            last_repo: None,
            editors: Vec::new(),
        }
    }

}

/// 默认设置文件位置（与凭证库同目录）。
pub fn default_settings_path() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        PathBuf::from(appdata).join("git_tool").join("settings.json")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".config").join("git_tool").join("settings.json")
    } else {
        PathBuf::from("settings.json")
    }
}

impl Settings {
    /// 读取设置并检测本机编辑器；文件损坏时按默认设置处理，不阻塞启动。
    pub fn load(path: &Path) -> Self {
        let settings = std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Settings>(&raw).ok())
            .unwrap_or_default();
        settings.normalized()
    }

    /// 保存自定义命令并刷新编辑器列表。
    pub fn save_custom(&mut self, path: &Path, command: Option<String>) -> Result<(), String> {
        let command = command.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        if let Some(cmd) = &command {
            validate_template(cmd)?;
        }
        let mut next = self.clone();
        next.custom_command = command;
        next.save(path)?;
        *self = next;
        self.editors = detect(self.custom_command.as_deref());
        Ok(())
    }

    /// 把全部设置写回磁盘（`editors` 不落盘）。
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let parent = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent).map_err(|e| tr!(CreateDirFailed, e))?;
        let mut to_save = self.clone();
        to_save.editors.clear();
        let raw = serde_json::to_string_pretty(&to_save).map_err(|e| tr!(WriteFileFailed, e))?;
        std::fs::write(path, raw).map_err(|e| tr!(WriteFileFailed, e))?;
        Ok(())
    }

    /// 旧版设置文件只保存 `custom_command`；其余字段缺失时由 serde 默认值补齐，这里统一归一化。
    pub fn normalized(mut self) -> Self {
        self.custom_command = self.custom_command.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        self.last_repo = self.last_repo.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        self.language = Some(match self.language.as_deref() {
            Some(LANG_EN) => LANG_EN.to_owned(),
            _ => LANG_ZH.to_owned(),
        });
        self.editors = detect(self.custom_command.as_deref());
        self

    }
}

/// 自定义命令至少要提供 `{path}` 占位符，否则启动后无法定位文件。
pub fn validate_template(template: &str) -> Result<(), String> {
    let tokens = tokenize(template)?;
    if tokens.len() < 2 {
        return Err(tr!(IdeOpenFailed, t!(IdeCustomHint)));
    }
    if !template.contains("{path}") {
        return Err(tr!(IdeOpenFailed, t!(IdeCustomHint)));
    }
    Ok(())
}

/// 把命令行拆成参数：支持双引号与 `\"` / `\\` 转义；Windows 路径中的反斜杠保持原样。
pub fn tokenize(template: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') if matches!(chars.peek(), Some('"') | Some('\\')) => {
                            cur.push(chars.next().unwrap());
                        }
                        Some(other) => cur.push(other),
                        None => return Err(tr!(IdeOpenFailed, template)),
                    }
                }
            }
            c if c.is_whitespace() => {
                if started {
                    tokens.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            '\\' if matches!(chars.peek(), Some('"') | Some(' ')) => {
                started = true;
                cur.push(chars.next().unwrap());
            }
            c => {
                started = true;
                cur.push(c);
            }
        }
    }
    if started {
        tokens.push(cur);
    }
    Ok(tokens)
}

fn spec_editor(id: &str, label: &str, spec: &str, program: &str, custom: bool) -> Option<Editor> {
    let tokens = tokenize(spec).ok()?;
    if tokens.is_empty() {
        return None;
    }
    Some(Editor {
        id: id.to_owned(),
        label: label.to_owned(),
        program: program.to_owned(),
        args: tokens[1..].to_vec(),
        custom,
    })
}

/// 检测可用编辑器：环境变量 `GIT_TOOL_EDITOR` 优先，其次 PATH 与常见安装目录，最后是设置中的自定义命令。
pub fn detect(custom: Option<&str>) -> Vec<Editor> {
    let mut out = Vec::new();
    if let Some(env) = std::env::var("GIT_TOOL_EDITOR").ok().filter(|s| !s.trim().is_empty()) {
        if let Some(editor) = parse_custom(env.trim(), "GIT_TOOL_EDITOR") {
            out.push(editor);
        }
    }
    for preset in PRESETS {
        let program = tokenize(preset.spec)
            .ok()
            .and_then(|t| t.into_iter().next())
            .unwrap_or_default();
        if let Some(found) = locate(&program, preset.extra) {
            if let Some(mut editor) = spec_editor(preset.id, preset.label, preset.spec, &found, false) {
                editor.program = found;
                out.push(editor);
            }
        }
    }
    if let Some(cmd) = custom.and_then(|c| parse_custom(c, "")).and_then(|e| {
        // 自定义命令的程序名先按 PATH 解析，找不到则保留原名交给系统解析
        let found = locate_name(&e.program);
        Some(Editor { program: found, ..e })
    }) {
        // 与已检测到的同一程序去重
        if !out.iter().any(|e| same_program(&e.program, &cmd.program)) {
            out.push(cmd);
        }
    }
    out
}

fn same_program(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace('\\', "/").to_lowercase();
    norm(a) == norm(b) || Path::new(a).file_name().zip(Path::new(b).file_name()).is_some_and(|(x, y)| x.eq_ignore_ascii_case(y))
}

fn parse_custom(spec: &str, label: &str) -> Option<Editor> {
    let tokens = tokenize(spec).ok()?;
    if tokens.len() < 2 || !spec.contains("{path}") {
        return None;
    }
    Some(Editor {
        id: "custom".to_owned(),
        label: if label.is_empty() { t!(IdeCustom).trim_end_matches('…').to_owned() } else { label.to_owned() },
        program: tokens[0].clone(),
        args: tokens[1..].to_vec(),
        custom: true,
    })
}

/// 在 PATH 与常见安装目录中查找程序，返回可直接启动的路径。
fn locate(program: &str, extra: &[&str]) -> Option<String> {
    if let Some(found) = find_in_path(program) {
        return Some(found);
    }
    for pattern in extra {
        let expanded = expand_env(pattern);
        let path = Path::new(&expanded);
        if path.is_file() {
            return Some(expanded);
        }
    }
    None
}

fn expand_env(pattern: &str) -> String {
    let mut out = pattern.to_owned();
    for (key, value) in std::env::vars() {
        let needle = format!("{{{key}}}");
        if out.contains(&needle) {
            out = out.replace(&needle, &value);
        }
    }
    out
}

fn locate_name(program: &str) -> String {
    // 已经是绝对路径或带目录的相对路径时原样使用，由系统解析
    let as_path = Path::new(program);
    if as_path.components().count() > 1 || as_path.is_absolute() {
        return program.to_owned();
    }
    find_in_path(program).unwrap_or_else(|| program.to_owned())
}

fn find_in_path(program: &str) -> Option<String> {
    let as_path = Path::new(program);
    if as_path.components().count() > 1 || as_path.is_absolute() {
        return as_path.is_file().then(|| program.to_owned());
    }
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(|e| e.to_ascii_lowercase())
            .collect()
    } else {
        Vec::new()
    };
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        if cfg!(windows) {
            for ext in &exts {
                let candidate = dir.join(format!("{program}{ext}"));
                if candidate.is_file() {
                    return Some(candidate.to_string_lossy().into_owned());
                }
            }
            let bare = dir.join(program);
            if bare.is_file() {
                return Some(bare.to_string_lossy().into_owned());
            }
        } else {
            let candidate = dir.join(program);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// 展开参数模板中的占位符。`{path}` 为绝对路径，`{line}` 为 0 基行号，`{col}` 为 0 基列号。
pub fn render(mut args: Vec<String>, path: &Path, line: usize, col: usize) -> Vec<String> {
    let path = path.to_string_lossy();
    let line = line.to_string();
    let col = col.to_string();
    // 先替换数字占位符再替换路径，路径里的字面量 `{line}` 不会被二次展开。
    for arg in &mut args {
        *arg = arg.replace("{line}", &line).replace("{col}", &col).replace("{path}", &path);
    }
    args
}

/// 启动编辑器并立即返回（不等待 IDE 退出）。
pub fn launch(editor: &Editor, path: &Path, line: usize, col: usize) -> Result<(), String> {
    let program = render(vec![editor.program.clone()], path, line, col).remove(0);
    let args = render(editor.args.clone(), path, line, col);
    let mut cmd = Command::new(&program);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(cwd) = path.parent() {
        cmd.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// 在工具栏绘制「在外部编辑器中打开」按钮：点击后弹出编辑器列表与「自定义命令…」。
/// 返回 `Some(Ok(提示文案))` 表示已启动，`Some(Err(错误文案))` 表示失败；
/// 用户点击「自定义命令…」时把 `open_custom` 置为 true 并返回 None。
pub fn menu_button(
    ui: &mut egui::Ui,
    pal: &Palette,
    settings: &Settings,
    path: &Path,
    exists: bool,
    line: usize,
    col: usize,
    open_custom: &mut bool,
) -> Option<Result<String, String>> {
    let mut result = None;
    let hint = tr!(OpenInIdeAtLine, line + 1);
    let icon = icon_text(icon::FILE_CODE, pal.text).size(15.0);
    let inner = ui.menu_button(icon, |ui| {
        ui.set_min_width(220.0);
        ui.label(egui::RichText::new(t!(OpenInIde)).strong().color(pal.text));
        ui.separator();
        if settings.editors.is_empty() {
            ui.add(egui::Label::new(egui::RichText::new(t!(IdeNone)).small().color(pal.muted)).wrap());
        } else {
            for editor in &settings.editors {
                if ui.button(editor.label.as_str()).clicked() {
                    let outcome = if !exists {
                        Err(tr!(IdeMissingPath, path.display()))
                    } else {
                        launch(editor, path, line, col).map(|_| {
                            tr!(IdeOpenDone, &editor.label, path.display(), line + 1)
                        })
                    };
                    result = Some(outcome);
                    ui.close();
                }
            }
        }
        ui.separator();
        if ui.button(t!(IdeCustom)).clicked() {
            *open_custom = true;
            ui.close();
        }
    });
    inner.response.on_hover_text(hint);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_respects_quotes_and_windows_paths() {
        assert_eq!(
            tokenize(r#"code --goto "{path}:{line}""#).unwrap(),
            vec!["code", "--goto", "{path}:{line}"]
        );
        assert_eq!(
            tokenize(r#""C:\Program Files\Code\code.exe" --line {line} "C:\my dir\a.rs""#).unwrap(),
            vec!["C:\\Program Files\\Code\\code.exe", "--line", "{line}", "C:\\my dir\\a.rs"]
        );
        assert_eq!(tokenize(r#"tool --msg "say \"hi\"""#).unwrap(), vec!["tool", "--msg", "say \"hi\""]);
        assert!(tokenize(r#"tool "unclosed"#).is_err());
    }

    #[test]
    fn render_replaces_placeholders_and_keeps_path_intact() {
        let args = render(
            vec!["--goto".into(), "{path}:{line}:{col}".into()],
            Path::new(r"C:\repo\a {line}.rs"),
            41,
            0,
        );
        assert_eq!(args[1], r"C:\repo\a {line}.rs:41:0");

        let args = render(vec!["--line".into(), "{line}".into(), "{path}".into()], Path::new(r"C:\repo\src\main.rs"), 7, 3);
        assert_eq!(args, vec!["--line", "7", r"C:\repo\src\main.rs"]);
    }

    #[test]
    fn custom_template_requires_path_placeholder_and_program() {
        assert!(validate_template(r#"code --goto "{path}:{line}""#).is_ok());
        assert!(validate_template("code {line}").is_err());
        assert!(validate_template("{path}").is_err());
        let editor = parse_custom(r#"myide --line {line} "{path}""#, "").unwrap();
        assert_eq!((editor.program.as_str(), editor.args.len(), editor.custom), ("myide", 3, true));
        assert!(parse_custom("echo hi", "").is_none());
    }

    #[test]
    fn settings_roundtrip_saves_custom_command_only() {
        let dir = std::env::temp_dir().join(format!("git_tool_ide_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let mut settings = Settings::load(&path);
        assert!(settings.custom_command.is_none());
        settings.save_custom(&path, Some(r#"nonexistent-editor-xyz --line {line} "{path}""#.into())).unwrap();
        let reloaded = Settings::load(&path);
        assert_eq!(reloaded.custom_command.as_deref(), Some(r#"nonexistent-editor-xyz --line {line} "{path}""#));
        assert!(reloaded.editors.iter().any(|e| e.custom && e.label == t!(IdeCustom).trim_end_matches('…')));
        settings.save_custom(&path, Some("no placeholder".into())).unwrap_err();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

    #[test]
    fn settings_persist_ui_fields_and_accept_legacy_file() {
        let dir = std::env::temp_dir().join(format!("git_tool_settings_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");

        // 旧版本只写了 custom_command：读取后其余字段回落到默认值
        std::fs::write(&path, r#"{"custom_command": "myide --line {line} \"{path}\""}"#).unwrap();
        let legacy = Settings::load(&path);
        assert_eq!(legacy.custom_command.as_deref(), Some(r#"myide --line {line} "{path}""#));
        assert!(legacy.dark_theme, "旧文件缺省应为深色主题");
        assert!(legacy.auto_refresh, "旧文件缺省应开启自动刷新");
        assert_eq!(legacy.language.as_deref(), Some(LANG_ZH));
        assert!(legacy.last_repo.is_none());

        // 保存全部字段后重新读取保持一致
        let mut s = Settings::load(&path);
        s.dark_theme = false;
        s.language = Some(LANG_EN.to_owned());
        s.auto_refresh = false;
        s.last_repo = Some(r"C:\repos\demo".to_owned());
        s.save(&path).unwrap();
        let loaded = Settings::load(&path);
        assert!(!loaded.dark_theme);
        assert_eq!(loaded.language.as_deref(), Some(LANG_EN));
        assert!(!loaded.auto_refresh);
        assert_eq!(loaded.last_repo.as_deref(), Some(r"C:\repos\demo"));
        assert_eq!(loaded.custom_command.as_deref(), Some(r#"myide --line {line} "{path}""#));
        // 语言代码与 i18n 解析一致
        assert_eq!(crate::i18n::lang_from_code(loaded.language.as_deref()), crate::i18n::Lang::En);
        assert_eq!(crate::i18n::lang_code(crate::i18n::Lang::ZhCn), LANG_ZH);
        let _ = std::fs::remove_dir_all(&dir);
    }
