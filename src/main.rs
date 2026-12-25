mod app;
mod credential;
mod diff;
mod git;
mod graph;
mod i18n;
mod ide;
mod log_filter;
mod log_view;
mod theme;
mod ui;

/// GIT_ASKPASS 子命令入口：git 需要凭据时会调用 `git_tool --askpass "<prompt>"`。
/// 凭据仅通过环境变量传入（GT_ASKPASS_USER / GT_ASKPASS_PASS），
/// 按 prompt 内容决定返回用户名还是密码，明文只写到 stdout 管道。
fn askpass_main(prompt: &str) -> i32 {
    let prompt_l = prompt.to_lowercase();
    let want_password = prompt_l.contains("password")
        || prompt_l.contains("token")
        || prompt_l.contains("passphrase")
        || prompt_l.contains("口令");
    let value = if want_password {
        std::env::var("GT_ASKPASS_PASS").unwrap_or_default()
    } else if prompt_l.contains("username") || prompt_l.contains("user") || prompt_l.contains("login") {
        std::env::var("GT_ASKPASS_USER").unwrap_or_default()
    } else {
        std::env::var("GT_ASKPASS_PASS").unwrap_or_default()
    };
    // 写到 stdout 供 git 读取
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "{value}");
    let _ = std::io::stdout().flush();
    if value.is_empty() { 1 } else { 0 }
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    // 由 git/ssh 以 GIT_ASKPASS/SSH_ASKPASS 身份调起：不带 --askpass 时 prompt 在 args[1]
    if args.get(1).map(String::as_str) == Some("--askpass")
        || std::env::var("GT_ASKPASS_ACTIVE").as_deref() == Ok("1")
    {
        let prompt = if args.get(1).map(String::as_str) == Some("--askpass") {
            args.get(2).cloned().unwrap_or_default()
        } else {
            args.get(1).cloned().unwrap_or_default()
        };
        std::process::exit(askpass_main(&prompt));
    }

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 720.0])
            .with_title("Git Tool"),
        ..Default::default()
    };
    eframe::run_native(
        "Git Tool",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_from_url_parsing() {
        use crate::git::Git;
        assert_eq!(Git::host_from_url("https://user:pass@github.com/a/b.git"), "github.com");
        assert_eq!(Git::host_from_url("https://github.com:443/a.git"), "github.com");
        assert_eq!(Git::host_from_url("git@github.com:user/repo.git"), "github.com");
        assert_eq!(Git::host_from_url("ssh://git@gitlab.com:2222/a.git"), "gitlab.com");
        assert_eq!(Git::host_from_url("https://GitHub.com/a"), "github.com");
    }
}
