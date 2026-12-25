use std::path::{Path, PathBuf};
use std::process::Command;

/// 临时索引文件名的递增序号：`SystemTime` 在 Windows 上分辨率较粗，并行提交时仅靠时间戳可能重名。
static TEMP_INDEX_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

mod hunk;
mod merge;
mod snapshot;
pub use hunk::{BlockAction, Hunk, HunkError, HunkRequest, apply_hunks};
pub use merge::{ConflictChoice, ConflictMerge, apply_conflict_choices, parse_conflicts};
pub use snapshot::{Comparison, Snapshot, Version, WorkKind, redact_text};

/// 当前可执行文件路径（用作 GIT_ASKPASS）
pub fn askpass_exe() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

#[derive(Clone, Debug)]
pub struct StatusEntry {
    pub path: String,
    pub old_path: Option<String>,
    pub index: char,   // 暂存区状态: M/A/D/R/?/.
    pub worktree: char, // 工作区状态
}

/// 引用类型：决定标签图标颜色与气泡排序
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RefKind {
    /// 当前检出位置（黄色）
    Head,
    /// 本地分支（绿色）
    LocalBranch,
    /// 远程跟踪分支（紫色）
    RemoteBranch,
    /// Git Tag（蓝色）
    Tag,
}

/// 提交上的一个结构化引用（不再依赖 `%D` 展示字符串）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefLabel {
    pub kind: RefKind,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct Commit {
    pub hash: String,
    pub short: String,
    pub author: String,
    /// 作者时间戳（Unix 秒），供日期筛选与列表时间格式化使用
    pub timestamp: i64,
    pub subject: String,
    /// 指向该提交的结构化引用（HEAD → 本地分支 → 远程分支 → Tag）
    pub refs: Vec<RefLabel>,
    pub parents: Vec<String>,
    /// 本次提交改动的文件路径（相对仓库根），供路径筛选使用
    pub files: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ConflictContent {
    #[allow(dead_code)]
    pub base: Option<String>,
    pub ours: Option<String>,
    pub theirs: Option<String>,
}

/// 一个 stash 记录（`git stash list` 的一行）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StashEntry {
    /// `stash@{index}` 中的下标，0 为最新
    pub index: usize,
    /// 完整引用名 `stash@{0}`
    pub name: String,
    /// `%gs` 说明，例如 `WIP on master: ...`
    pub message: String,
    /// 相对时间（`%cr`）
    pub time: String,
}

/// `git blame` 的一行
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameLine {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub time: String,
    /// 工作区文件中的行号（从 1 开始）
    pub line: usize,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeMode {
    Default,
    FfOnly,
    NoFf,
}

#[derive(Clone, Copy, Debug)]
pub enum ResolveChoice {
    Ours,
    Theirs,
    Both,
}

#[derive(Clone, Copy, Debug)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
}

/// 仓库中正在进行中的 Git 操作（用于冲突解决与中止/继续）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Merge,
    CherryPick,
    Revert,
    Rebase,
}

impl OpKind {
    /// 界面展示用的操作名称之一（随当前语言变化）
    pub fn label(self) -> &'static str {
        match self {
            OpKind::Merge => crate::t!(OpMerge),
            OpKind::CherryPick => crate::t!(OpCherryPick),
            OpKind::Revert => crate::t!(OpRevert),
            OpKind::Rebase => crate::t!(OpRebase),
        }
    }
}

#[derive(Clone)]
pub struct Git {
    pub root: PathBuf,
}

impl Git {
    /// 打开一个目录，返回它所在的仓库根目录
    pub fn open(path: &Path) -> Result<Git, String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .map_err(|e| crate::tr!(GitExecFailed, e))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(Git {
            root: PathBuf::from(root),
        })
    }

    fn cmd_raw(&self, args: &[&str]) -> Result<(bool, String, String), String> {
        self.cmd_raw_env(args, &[])
    }

    fn cmd_raw_env(
        &self,
        args: &[&str],
        extra_env: &[(String, String)],
    ) -> Result<(bool, String, String), String> {
        let out = self.output(args, extra_env)?;
        Ok((
            out.status.success(),
            crate::credential::redact(&String::from_utf8_lossy(&out.stdout)),
            crate::credential::redact(&String::from_utf8_lossy(&out.stderr)),
        ))
    }

    fn output(&self, args: &[&str], extra_env: &[(String, String)]) -> Result<std::process::Output, String> {
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(&self.root)
            .args(["-c", "core.quotepath=false"])
            .args(args)
            // 避免 cherry-pick/revert --continue 拉起编辑器阻塞子进程
            .env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true")
            // 网络操作不要在终端等待输入凭据，拿不到就报错返回
            .env("GIT_TERMINAL_PROMPT", "0");
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.output().map_err(|e| crate::tr!(GitExecFailed, e))
    }

    /// 从标准输入向 git 子进程写入数据（按块写入暂存区时生成 blob）。
    pub(crate) fn output_with_input(
        &self,
        args: &[&str],
        input: &[u8],
    ) -> Result<std::process::Output, String> {
        use std::io::Write;
        use std::process::Stdio;
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(&self.root)
            .args(["-c", "core.quotepath=false"])
            .args(args)
            .env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| crate::tr!(GitExecFailed, e))?;
        if let Some(mut stdin) = child.stdin.take() {
            // 子进程提前退出时写入会失败，结果以退出状态为准。
            let _ = stdin.write_all(input);
        }
        child.wait_with_output().map_err(|e| crate::tr!(GitExecFailed, e))
    }

    fn cmd(&self, args: &[&str]) -> Result<String, String> {
        let (ok, stdout, stderr) = self.cmd_raw(args)?;
        if !ok {
            let msg = stderr.trim();
            return Err(if msg.is_empty() {
                crate::t!(GitCommandFailed).to_string()
            } else {
                msg.to_string()
            });
        }
        Ok(stdout)
    }

    fn cmd_env(&self, args: &[&str], extra_env: &[(String, String)]) -> Result<String, String> {
        let (ok, stdout, stderr) = self.cmd_raw_env(args, extra_env)?;
        if !ok {
            let msg = stderr.trim();
            return Err(if msg.is_empty() {
                crate::t!(GitCommandFailed).to_string()
            } else {
                msg.to_string()
            });
        }
        Ok(stdout)
    }

    /// 某分支对应远程的 URL
    pub fn remote_url_for_branch(&self, branch: &str) -> Option<String> {
        let remote = self
            .upstream_remote(branch)
            .or_else(|| self.default_remote())?;
        self.cmd(&["remote", "get-url", &remote])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// 从 URL 提取主机名，用于匹配凭证
    pub fn host_from_url(url: &str) -> String {
        let url = url.trim();
        // scheme://user@host/... 或 scheme://host/...
        if let Some(idx) = url.find("://") {
            let after = &url[idx + 3..];
            let authority = after.split('/').next().unwrap_or(after);
            let hostport = authority.rsplit('@').next().unwrap_or(authority);
            let host = hostport.split(':').next().unwrap_or(hostport);
            return host.to_lowercase();
        }
        // scp 风格 user@host:path
        if let Some((left, _)) = url.split_once(':') {
            if let Some((_, host)) = left.rsplit_once('@') {
                return host.to_lowercase();
            }
            return left.to_lowercase();
        }
        String::new()
    }

    fn askpass_env(&self, creds: &[(String, String)]) -> Vec<(String, String)> {
        let mut env = vec![
            ("GIT_ASKPASS".to_string(), askpass_exe()),
            ("GT_ASKPASS_ACTIVE".to_string(), "1".to_string()),
        ];
        for (k, v) in creds {
            env.push((k.clone(), v.clone()));
        }
        // SSH 口令同样走 askpass
        env.push((
            "SSH_ASKPASS".to_string(),
            std::env::current_exe()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
        ));
        env.push(("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()));
        env
    }

    /// 推送分支；creds 为 (GT_ASKPASS_USER, GT_ASKPASS_PASS) 等额外环境
    pub fn push_branch_env(
        &self,
        branch: &str,
        creds: &[(String, String)],
    ) -> Result<String, String> {
        let env = self.askpass_env(creds);
        if let Some(remote) = self.upstream_remote(branch) {
            self.cmd_env(
                &["push", &remote, &format!("refs/heads/{branch}:refs/heads/{branch}")],
                &env,
            )
        } else {
            let remote = self.default_remote().ok_or_else(|| crate::t!(NoRemoteConfigured).to_string())?;
            self.cmd_env(&["push", "-u", &remote, branch], &env)
        }
    }

    /// 强制推送分支：使用 `--force-with-lease`，仅当远程分支仍指向本地已知的提交时才覆盖，
    /// 避免把别人新推送的提交静默冲掉。`creds` 与 `push_branch_env` 相同。
    pub fn push_branch_force_env(
        &self,
        branch: &str,
        creds: &[(String, String)],
    ) -> Result<String, String> {
        let env = self.askpass_env(creds);
        if let Some(remote) = self.upstream_remote(branch) {
            self.cmd_env(
                &[
                    "push",
                    "--force-with-lease",
                    &remote,
                    &format!("refs/heads/{branch}:refs/heads/{branch}"),
                ],
                &env,
            )
        } else {
            let remote = self.default_remote().ok_or_else(|| crate::t!(NoRemoteConfigured).to_string())?;
            self.cmd_env(&["push", "-u", "--force-with-lease", &remote, branch], &env)
        }
    }

    /// 获取所有远程的更新；`prune` 为 true 时同时清理远程已删除的分支
    pub fn fetch_all(&self, prune: bool) -> Result<String, String> {
        if prune {
            self.cmd(&["fetch", "--all", "--prune"])
        } else {
            self.cmd(&["fetch", "--all"])
        }
    }

    pub fn update_branch_env(
        &self,
        branch: &str,
        is_current: bool,
        creds: &[(String, String)],
    ) -> Result<String, String> {
        let env = self.askpass_env(creds);
        if is_current {
            self.cmd_env(&["pull", "--no-edit"], &env)
        } else if self.has_upstream(branch) {
            let up = self.cmd(&["rev-parse", "--abbrev-ref", &format!("{branch}@{{upstream}}")])?;
            let remote = self
                .upstream_remote(branch)
                .ok_or_else(|| crate::t!(UpstreamRemoteUnknown).to_string())?;
            let remote_branch = up
                .trim()
                .strip_prefix(&format!("{remote}/"))
                .unwrap_or(branch)
                .to_string();
            self.cmd_env(&["fetch", &remote, &remote_branch], &env)
        } else {
            let remote = self.default_remote().ok_or_else(|| crate::t!(NoRemoteConfigured).to_string())?;
            self.cmd_env(&["fetch", &remote], &env)
        }
    }

    pub fn status(&self) -> Result<Vec<StatusEntry>, String> {
        let raw = self.cmd(&["status", "--porcelain=v2", "-z", "--untracked-files=all"])?;
        let mut entries = Vec::new();
        let mut parts = raw.split('\0');
        while let Some(rec) = parts.next() {
            if rec.is_empty() {
                continue;
            }
            let mut chars = rec.chars();
            let kind = chars.next().unwrap();
            match kind {
                '1' | '2' => {
                    // v2 的重命名记录比普通记录多一个相似度字段和一个 NUL 分隔的旧路径。
                    let count = if kind == '2' { 10 } else { 9 };
                    let rest: Vec<_> = rec.splitn(count, ' ').collect();
                    let old_path = if kind == '2' { parts.next() } else { None };
                    if rest.len() == count {
                        let mut xy = rest[1].chars();
                        entries.push(StatusEntry {
                            path: rest[count - 1].to_string(),
                            old_path: old_path.map(str::to_owned),
                            index: xy.next().unwrap_or('.'),
                            worktree: xy.next().unwrap_or('.'),
                        });
                    }
                }
                '?' => {
                    let path = &rec[2..];
                    entries.push(StatusEntry {
                        path: path.to_string(),
                        old_path: None,
                        index: '?',
                        worktree: '?',
                    });
                }
                'u' => {
                    let rest: Vec<&str> = rec.splitn(11, ' ').collect();
                    if rest.len() >= 11 {
                        entries.push(StatusEntry {
                            path: rest[10].to_string(),
                            old_path: None,
                            index: 'U',
                            worktree: 'U',
                        });
                    }
                }
                _ => {}
            }
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(entries)
    }

    /// 默认日志：HEAD 最近 `limit` 条（保留供测试/兼容使用）
    #[allow(dead_code)]
    pub fn log(&self, limit: usize) -> Result<Vec<Commit>, String> {
        let n = format!("-{limit}");
        self.log_with(&[n.as_str()], None, None)
    }

    /// 所有本地分支 + 所有远程跟踪分支 + HEAD（含游离 HEAD）的日志，去重后按拓扑与时间排序。
    ///
    /// `skip`/`limit` 用于滚动分批加载：只取排序后的第 skip..skip+limit 条。
    /// 不包含 stash 等无关引用。
    pub fn log_all_branches(&self, skip: usize, limit: usize) -> Result<Vec<Commit>, String> {
        let mut args: Vec<String> = Vec::new();
        args.push("--branches".to_string());
        args.push("--remotes".to_string());
        args.push("HEAD".to_string());
        self.log_with_args(&args, skip, limit)
    }

    /// 指定分支（或 HEAD）可达历史的并集，自动去重。
    /// 用于分支筛选：直接从 Git 获取历史，而不是仅过滤已加载的 500 条。
    pub fn log_for_refs(&self, refs: &[String], skip: usize, limit: usize) -> Result<Vec<Commit>, String> {
        if refs.is_empty() {
            return Ok(Vec::new());
        }
        // 以 `--` 结束 revision，避免与路径歧义；分支名在 UI 中来自 for-each-ref，可信
        let args: Vec<String> = refs.to_vec();
        self.log_with_args(&args, skip, limit)
    }

    /// 全部可达提交的作者与改动路径（用于筛选下拉的完整候选集，不受分页 500 条限制）。
    ///
    /// 不取提交说明、时间与引用，只拿筛选需要的两个字段，输出比完整日志小。
    /// 返回 `(authors, files)`：作者去重排序；文件路径为各提交改动文件的并集（未去重，交由
    /// `collect_paths` 提取父目录）。
    pub fn filter_meta(&self, revs: &[String]) -> Result<(Vec<String>, Vec<String>), String> {
        let mut args: Vec<String> = vec!["log".to_string(), "--format=%x1e%an".to_string()];
        args.push("--name-only".to_string());
        args.push("-z".to_string());
        if revs.is_empty() {
            args.push("--branches".to_string());
            args.push("--remotes".to_string());
            args.push("HEAD".to_string());
        } else {
            args.extend(revs.iter().cloned());
        }
        args.push("--".to_string());
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let raw = self.cmd(&arg_refs)?;
        let mut authors: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut files: Vec<String> = Vec::new();
        for rec in raw.split('\x1e').filter(|r| !r.is_empty()) {
            // 每条记录以作者名开头，后面是 \0 分隔的改动路径；记录开头带一个换行（`%x1e` 后紧接 `%an`，
            // `--name-only -z` 在作者名后输出 `\0` 再换行接第一个路径）。
            let mut parts = rec.split('\0');
            if let Some(author) = parts.next().map(str::trim).filter(|a| !a.is_empty()) {
                authors.insert(author.to_string());
            }
            files.extend(
                parts
                    .map(|p| p.trim_start_matches(['\r', '\n']))
                    .filter(|p| !p.is_empty())
                    .map(|p| p.replace('\\', "/")),
            );
        }
        let mut authors: Vec<String> = authors.into_iter().collect();
        authors.sort_by_key(|a| a.to_lowercase());
        Ok((authors, files))
    }

    #[allow(dead_code)]
    fn log_with(&self, revs: &[&str], skip: Option<usize>, limit: Option<usize>) -> Result<Vec<Commit>, String> {
        let args: Vec<String> = revs.iter().map(|s| s.to_string()).collect();
        self.log_with_args(&args, skip.unwrap_or(0), limit.unwrap_or(usize::MAX))
    }

    fn log_with_args(&self, revs: &[String], skip: usize, limit: usize) -> Result<Vec<Commit>, String> {
        let mut args: Vec<String> = vec!["log".to_string()];
        if skip > 0 {
            args.push(format!("--skip={skip}"));
        }
        if limit != usize::MAX {
            args.push(format!("-{limit}"));
        }
        // --topo-order 保证子提交在父提交之前；--date-order 同层按时间排序
        args.push("--topo-order".to_string());
        // 记录以 \x1e 开头：`--name-only -z` 会把每个提交改动的路径以 \0 追加在记录末尾，
        // 这样路径筛选用本地内存过滤，不必每次起新 git 进程。
        args.push(
            "--format=%x1e%H\x1f%h\x1f%an\x1f%at\x1f%s\x1f%P".to_string(),
        );
        args.push("--name-only".to_string());
        args.push("-z".to_string());
        args.extend(revs.iter().cloned());
        args.push("--".to_string());
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let raw = self.cmd(&arg_refs)?;
        let mut commits = parse_log(&raw);
        // 结构化引用：一次性取全部 refs（含附注标签解引用后的提交），再按 hash 归属
        if !commits.is_empty() {
            let refs = self.ref_labels().unwrap_or_default();
            for c in &mut commits {
                if let Some(r) = refs.get(&c.hash) {
                    c.refs = r.clone();
                }
            }
        }
        Ok(commits)
    }

    /// 读取所有引用并归属到提交：HEAD（当前检出位置）、本地分支、远程分支、Tag。
    /// 附注标签通过 `%(*objectname)` 解引用到标签指向的提交。
    fn ref_labels(&self) -> Result<std::collections::HashMap<String, Vec<RefLabel>>, String> {
        // %(HEAD) 为 "*" 时表示 HEAD 指向该引用
        let raw = self.cmd(&[
            "for-each-ref",
            "--format=%(refname)%1f%(objectname)%1f%(*objectname)%1f%(HEAD)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ])?;
        let mut map: std::collections::HashMap<String, Vec<RefLabel>> =
            std::collections::HashMap::new();
        let head_hash = self
            .cmd(&["rev-parse", "--verify", "HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        // 游离 HEAD：没有分支指向它时仍要显示 HEAD 标签
        if let Some(h) = &head_hash {
            map.entry(h.clone()).or_default();
        }
        for line in raw.lines() {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 4 {
                continue;
            }
            let full = parts[0];
            let obj = parts[1];
            let deref = parts[2];
            let is_head = parts[3].trim() == "*";
            // 附注标签的 objectname 是 tag 对象，*objectname 才是它指向的提交；轻量标签两者相同
            let target = if deref.is_empty() { obj } else { deref };
            if full.starts_with("refs/remotes/") && full.ends_with("/HEAD") {
                continue;
            }
            let (kind, name) = if let Some(n) = full.strip_prefix("refs/heads/") {
                (RefKind::LocalBranch, n.to_string())
            } else if let Some(n) = full.strip_prefix("refs/remotes/") {
                (RefKind::RemoteBranch, n.to_string())
            } else if let Some(n) = full.strip_prefix("refs/tags/") {
                (RefKind::Tag, n.to_string())
            } else {
                continue;
            };
            let entry = map.entry(target.to_string()).or_default();
            if !entry.iter().any(|r| r.kind == kind && r.name == name) {
                entry.push(RefLabel { kind, name });
            }
            if is_head && !entry.iter().any(|r| r.kind == RefKind::Head) {
                entry.push(RefLabel {
                    kind: RefKind::Head,
                    name: "HEAD".to_string(),
                });
            }
        }
        // 游离 HEAD（detached）：没有分支标记 HEAD 时，给 HEAD 所在提交补一个 HEAD 标签
        if let Some(h) = &head_hash {
            let entry = map.entry(h.clone()).or_default();
            let attached = entry.iter().any(|r| r.kind == RefKind::Head);
            if !attached {
                // 若当前有分支指向该提交（正常检出），for-each-ref 已给出 %(HEAD)=*
                let has_local = entry.iter().any(|r| r.kind == RefKind::LocalBranch);
                if !has_local {
                    entry.push(RefLabel {
                        kind: RefKind::Head,
                        name: "HEAD".to_string(),
                    });
                }
            }
        }
        for v in map.values_mut() {
            v.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
        }
        Ok(map)
    }

    /// 本地分支列表 + 当前分支名。一次 `for-each-ref` 同时取 `%(HEAD)` 与短名，
    /// 不再额外调用 `rev-parse`。
    pub fn branches(&self) -> Result<(Vec<String>, String), String> {
        let raw = self.cmd(&[
            "for-each-ref",
            "--format=%(HEAD)%1f%(refname:short)",
            "refs/heads",
        ])?;
        let mut list = Vec::new();
        let mut current = String::new();
        for line in raw.lines() {
            let mut parts = line.split('\x1f');
            let head_mark = parts.next().unwrap_or_default();
            let name = parts.next().unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            list.push(name.to_string());
            // `%(HEAD)` 为 `*` 的分支就是当前 HEAD 指向的分支
            if head_mark == "*" {
                current = name.to_string();
            }
        }
        // 游离 HEAD 时没有 `*` 标记，沿用 rev-parse 的 `HEAD` 表示；unborn 分支用 symbolic-ref 名称。
        if current.is_empty() {
            current = self
                .cmd(&["symbolic-ref", "-q", "--short", "HEAD"])
                .unwrap_or_else(|_| self.cmd(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default())
                .trim()
                .to_string();
        }
        Ok((list, current))
    }

    /// 远程分支（形如 origin/main；跳过 origin/HEAD 这类符号引用）
    ///
    /// `%(refname:short)` 会把 `refs/remotes/origin/HEAD` 显示成没有后缀的 `origin`，
    /// 所以不能按短名过滤，必须用完整 refname 和 `%(symref)` 判断。
    pub fn remote_branches(&self) -> Result<Vec<String>, String> {
        let raw = self.cmd(&[
            "for-each-ref",
            "--format=%(refname)%1f%(symref)",
            "refs/remotes",
        ])?;
        let mut out = Vec::new();
        for line in raw.lines() {
            let mut parts = line.split('\x1f');
            let full = parts.next().unwrap_or_default();
            let symref = parts.next().unwrap_or_default();
            // 符号引用（远程 HEAD 指向默认分支）不是可检出的远程分支
            if !symref.is_empty() || full.ends_with("/HEAD") {
                continue;
            }
            let Some(name) = full.strip_prefix("refs/remotes/") else {
                continue;
            };
            if !name.is_empty() {
                out.push(name.to_string());
            }
        }
        out.sort();
        Ok(out)
    }

    /// 各分支末端对应的提交哈希：(显示名, 完整 hash)，含本地分支与远程跟踪分支（排除 */HEAD）。
    #[allow(dead_code)]
    pub fn branch_tips(&self) -> Result<Vec<(String, String)>, String> {
        // refname:lstrip=2 去掉 refs/heads 或 refs/remotes 前缀，使本地与远程短名风格一致
        let raw = self.cmd(&[
            "for-each-ref",
            "--format=%(refname:lstrip=2)%1f%(objectname)%1f%(refname)",
            "refs/heads",
            "refs/remotes",
        ])?;
        let mut out = Vec::new();
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 3 {
                continue;
            }
            let name = parts[0];
            let hash = parts[1];
            let full = parts[2];
            // refs/remotes/origin/HEAD 是符号引用，不当作分支
            if full.ends_with("/HEAD") || name.is_empty() {
                continue;
            }
            out.push((name.to_string(), hash.to_string()));
        }
        out.sort();
        Ok(out)
    }

    /// 暂存指定路径（`add -A`）。整文件暂存 / 取消暂存 / 丢弃等单文件操作都走这里。
    pub fn stage(&self, paths: &[String]) -> Result<(), String> {
        let mut args = vec!["add", "-A", "--"];
        for p in paths {
            args.push(p);
        }
        self.cmd(&args).map(|_| ())
    }

    /// 取消暂存指定路径：把暂存区恢复为 HEAD，工作区文件保持不动。
    /// 重命名需要同时还原旧路径；unborn 分支（无 HEAD）时 `reset -- <path>` 会移除暂存条目。
    pub fn unstage(&self, path: &str, old_path: Option<&str>) -> Result<(), String> {
        let has_head = self.cmd_raw(&["rev-parse", "--verify", "-q", "HEAD"])?.0;
        let mut args: Vec<&str> = vec!["reset", "-q"];
        if has_head {
            args.push("HEAD");
        }
        args.push("--");
        args.push(path);
        if let Some(old) = old_path
            && old != path
        {
            args.push(old);
        }
        self.cmd(&args).map(|_| ())
    }

    /// 丢弃工作区修改：已跟踪文件从暂存区检出（保留 filters 与可执行位），
    /// 未跟踪文件直接删除。暂存区内容本身不变。
    pub fn discard_worktree(&self, path: &str, untracked: bool) -> Result<(), String> {
        if untracked {
            self.remove_worktree(path)
        } else {
            self.cmd(&["checkout-index", "-f", "--", path]).map(|_| ())
        }
    }

    /// 删除未跟踪的工作区文件（只用于丢弃未跟踪文件的全部内容）。
    pub fn remove_untracked(&self, path: &str) -> Result<(), String> {
        self.remove_worktree(path)
    }

    /// 提交所选路径。
    ///
    /// 不能直接对工作区执行 `add -A` 后提交：那样会把按差异块只暂存了部分内容的文件整体提交，
    /// 覆盖暂存区的选择（`git commit -- <path>` 本身也只认工作区内容、忽略索引）。
    /// 这里在临时索引上操作：已暂存的勾选路径保留暂存区内容，未暂存的勾选路径才补 `add -A`，
    /// 未勾选路径恢复成 HEAD 状态，然后提交整个临时索引；真实索引在成功后仅同步勾选路径。
    /// 未勾选文件和未暂存的差异块都保持原样。
    pub fn commit(&self, message: &str, paths: &[String]) -> Result<(), String> {
        if paths.is_empty() {
            return Err(crate::t!(NoFilesChecked).to_string());
        }
        self.commit_with_temp_index(paths, &["commit", "-q", "-m", message])
    }

    /// 修改上次提交。
    ///
    /// `paths` 为 None 时把当前暂存区的全部内容并入上次提交（标准 amend）；
    /// 为 Some 时只并入勾选路径（未暂存的勾选路径先 `add -A`），未勾选的暂存内容留在暂存区。
    /// `message` 为 None 时保留原提交说明。
    pub fn commit_amend(&self, message: Option<&str>, paths: Option<&[String]>) -> Result<(), String> {
        if !self.has_head() {
            return Err(crate::t!(AmendNoHead).to_string());
        }
        let mut args: Vec<&str> = vec!["commit", "--amend", "-q"];
        match message {
            Some(m) => {
                args.push("-m");
                args.push(m);
            }
            None => args.push("--no-edit"),
        }
        match paths {
            None => self.cmd(&args).map(|_| ()),
            Some(p) => {
                if p.is_empty() {
                    return Err(crate::t!(NoFilesChecked).to_string());
                }
                self.commit_with_temp_index(p, &args)
            }
        }
    }

    /// 在临时索引上按勾选路径提交：已暂存的勾选路径保留暂存区内容，未暂存的勾选路径才补 `add -A`，
    /// 未勾选路径恢复成 HEAD 状态，然后提交整个临时索引；真实索引在成功后仅同步勾选路径。
    fn commit_with_temp_index(&self, paths: &[String], commit_args: &[&str]) -> Result<(), String> {
        let st = self.status()?;
        let selected: std::collections::HashSet<&str> = paths.iter().map(String::as_str).collect();
        // 勾选了重命名后的新路径时，旧路径的删除也属于这次提交。
        let mut touched: Vec<String> = paths.to_vec();
        let mut need_add: Vec<String> = Vec::new();
        let mut unselected: Vec<String> = Vec::new();
        for e in &st {
            if selected.contains(e.path.as_str()) {
                if let Some(old) = &e.old_path {
                    if !touched.contains(old) {
                        touched.push(old.clone());
                    }
                }
                // 暂存区已有内容（含部分暂存）时以暂存区为准；只有未暂存修改/未跟踪文件才补 add。
                if e.index == '.' || e.index == '?' {
                    need_add.push(e.path.clone());
                }
            } else if e.index != '.' && e.index != '?' {
                unselected.push(e.path.clone());
                if let Some(old) = &e.old_path {
                    unselected.push(old.clone());
                }
            }
        }
        let has_head = self.has_head();
        let Some(dir) = self.absolute_git_dir() else {
            return Err(crate::t!(GitCommandFailed).to_string());
        };
        let tmp = std::env::temp_dir().join(format!(
            "git_tool_index_{}_{}_{}.tmp",
            std::process::id(),
            TEMP_INDEX_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        // 没提交过（unborn）分支时 `.git/index` 还不存在，直接复制会失败；用空索引更贴近真实情况。
        let index = dir.join("index");
        if index.exists() {
            std::fs::copy(&index, &tmp).map_err(|e| crate::tr!(GitExecFailed, e))?;
        }
        let env = vec![("GIT_INDEX_FILE".to_string(), tmp.to_string_lossy().to_string())];

        let result = (|| -> Result<(), String> {
            if !need_add.is_empty() {
                let mut add = vec!["add", "-A", "--"];
                add.extend(need_add.iter().map(String::as_str));
                self.cmd_env(&add, &env)?;
            }
            // 未勾选路径恢复成 HEAD 状态（工作区文件不动），不随本次提交进入 HEAD。
            if !unselected.is_empty() {
                let mut reset: Vec<&str> = vec!["reset", "-q"];
                if has_head {
                    reset.push("HEAD");
                }
                reset.push("--");
                reset.extend(unselected.iter().map(String::as_str));
                self.cmd_env(&reset, &env)?;
            }
            // 不带 pathspec：提交临时索引里的完整内容，保证部分暂存的差异块按暂存区原样提交。
            self.cmd_env(commit_args, &env).map(|_| ())
        })();
        let _ = std::fs::remove_file(&tmp);
        let mut lock = tmp.as_os_str().to_os_string();
        lock.push(".lock");
        let _ = std::fs::remove_file(std::path::PathBuf::from(lock));
        if result.is_ok() {
            // 真实索引与新的 HEAD 对齐：勾选路径的暂存差异变为已提交，未勾选路径的暂存状态保留。
            // 同步失败不影响已经成功的提交，界面刷新后会基于实际状态重新展示。
            let mut reset = vec!["reset".to_string(), "-q".to_string(), "HEAD".to_string(), "--".to_string()];
            reset.extend(touched.iter().cloned());
            let specs: Vec<&str> = reset.iter().map(String::as_str).collect();
            let _ = self.cmd_raw(&specs);
        }
        result
    }

    /// 真实 gitdir 的绝对路径（linked worktree 中 `root/.git` 是文件，状态文件在真实 gitdir 里）
    fn absolute_git_dir(&self) -> Option<std::path::PathBuf> {
        let raw = self.cmd(&["rev-parse", "--absolute-git-dir"]).ok()?;
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| std::path::PathBuf::from(trimmed))
    }

    pub fn checkout(&self, branch: &str) -> Result<(), String> {
        self.cmd(&["checkout", branch]).map(|_| ())
    }

    /// 本地分支是否已存在（精确匹配完整引用，避免把 `feat/foo` 当成 `origin/feat/foo` 的后缀）。
    pub fn local_branch_exists(&self, name: &str) -> bool {
        self.cmd_raw(&["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")])
            .map(|(ok, _, _)| ok)
            .unwrap_or(false)
    }

    /// 把远程分支检出为本地分支，而不是只检出远程引用进入 detached HEAD。
    ///
    /// 远程名取第一段（`origin/feat/x` → 本地 `feat/x`）；本地同名分支已存在则直接切换，
    /// 否则用 `checkout --track` 建立跟踪本地分支。
    pub fn checkout_remote_branch(&self, remote_branch: &str) -> Result<String, String> {
        let local = remote_branch
            .split_once('/')
            .map(|(_, rest)| rest)
            .unwrap_or(remote_branch);
        if local.is_empty() {
            return Err(crate::tr!(GitParseCommitFailed, remote_branch).to_string());
        }
        if self.local_branch_exists(local) {
            self.checkout(local)?;
        } else {
            // `git checkout --track` 会把名字里的 `/` 当成远程分支语法，参数前不加 `--`；
            // 调用方传入的是 `remote_branches()` 的输出，不含 `-` 前缀。
            self.cmd(&["checkout", "--track", remote_branch])?;
        }
        Ok(local.to_string())
    }

    /// 某次提交的完整信息（作者、日期、父提交、提交说明）
    pub fn commit_info(&self, hash: &str) -> Result<CommitInfo, String> {
        let raw = self.cmd(&[
            "show",
            "-s",
            "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%ar%x1f%P%x1f%B",
            hash,
        ])?;
        let f: Vec<&str> = raw.splitn(7, '\x1f').collect();
        if f.len() < 7 {
            return Err(crate::tr!(GitParseCommitFailed, raw));
        }
        Ok(CommitInfo {
            hash: f[0].trim().to_string(),
            short: f[1].to_string(),
            author: f[2].to_string(),
            email: f[3].to_string(),
            time: f[4].to_string(),
            parents: f[5].split_whitespace().map(|s| s.to_string()).collect(),
            message: f[6].trim_end().to_string(),
        })
    }

    /// 变更列表和快照必须使用同一对提交，尤其不能混入合并提交的其他父版本。
    pub fn commit_files(&self, info: &CommitInfo) -> Result<Vec<CommitFile>, String> {
        let mut args = vec!["diff-tree", "--root", "--no-commit-id", "-r", "-M", "--name-status", "-z"];
        if let Some(parent) = info.parents.first() {
            args.push(parent);
        }
        args.extend([info.hash.as_str(), "--"]);
        parse_name_status(&self.cmd(&args)?)
    }

    /// 列出仓库中的跟踪文件（已提交 + 暂存区），用于文件树
    pub fn ls_files(&self) -> Result<Vec<String>, String> {
        let raw = self.cmd(&["ls-files", "-z", "--cached", "--full-name"])?;
        let mut files: Vec<String> = raw
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(|p| p.to_string())
            .collect();
        files.sort();
        files.dedup();
        Ok(files)
    }

    /// 从指定基准分支创建新分支（不切换）
    pub fn create_branch_at(&self, name: &str, base: &str) -> Result<(), String> {
        self.cmd(&["branch", name, base]).map(|_| ())
    }

    /// 固定分支末端，避免切换文件时分支恰好移动导致列表与正文不一致。
    pub fn branch_files(&self, branch: &str) -> Result<(String, Vec<CommitFile>), String> {
        let rev = self.cmd(&["rev-parse", "--verify", "--end-of-options", &format!("{branch}^{{commit}}")])?;
        let hash = rev.trim();
        let raw = self.cmd(&["diff", "--no-ext-diff", "--name-status", "-z", "-M", hash, "--"])?;
        Ok((hash.to_owned(), parse_name_status(&raw)?))
    }

    /// 列出任意两个版本之间的变更文件；两个版本都已固定为提交哈希。
    pub fn diff_files(&self, a: &str, b: &str) -> Result<Vec<CommitFile>, String> {
        let raw = self.cmd(&["diff", "--no-ext-diff", "--name-status", "-z", "-M", a, b, "--"])?;
        parse_name_status(&raw)
    }

    /// 单个文件在两个版本之间的状态；内容相同时返回 None（调用方用 `file_exists` 区分「相同」与「两边都不存在」）。
    pub fn diff_file(&self, a: &str, b: &str, path: &str) -> Result<Option<CommitFile>, String> {
        // `:(literal)` 防止文件名里的 `*`、`?`、`[` 被当成 pathspec 通配符
        let spec = format!(":(literal){path}");
        let raw = self.cmd(&["diff", "--no-ext-diff", "--name-status", "-z", "-M", a, b, "--", &spec])?;
        Ok(parse_name_status(&raw)?.into_iter().next())
    }

    /// 某个版本中是否存在该路径的文件。
    pub fn file_exists(&self, rev: &str, path: &str) -> bool {
        let spec = format!("{rev}:{path}");
        self.output(&["cat-file", "-e", &spec], &[]).map(|o| o.status.success()).unwrap_or(false)
    }

    /// 把提交、分支、标签或任意 revision 表达式解析为完整提交哈希。
    pub fn resolve_commit(&self, rev: &str) -> Result<String, String> {
        let out = self.cmd(&["rev-parse", "--verify", "--end-of-options", &format!("{rev}^{{commit}}")])?;
        let hash = out.trim();
        if hash.len() >= 7 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            Ok(hash.to_owned())
        } else {
            Err(crate::tr!(GitParseCommitFailed, out))
        }
    }

    /// 标签列表（名称与指向的提交哈希，附注标签已解引用）。
    pub fn tags(&self) -> Result<Vec<(String, String)>, String> {
        let raw = self.cmd(&[
            "for-each-ref",
            "--format=%(refname:lstrip=2)%1f%(objectname)%1f%(*objectname)",
            "refs/tags",
        ])?;
        let mut out = Vec::new();
        for line in raw.lines() {
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 3 || parts[0].is_empty() {
                continue;
            }
            let target = if parts[2].is_empty() { parts[1] } else { parts[2] };
            out.push((parts[0].to_owned(), target.to_owned()));
        }
        out.sort();
        Ok(out)
    }

    /// 在指定路径检出某分支的附加工作树
    pub fn worktree_add(&self, path: &str, branch: &str) -> Result<String, String> {
        self.cmd(&["worktree", "add", path, branch])
    }

    pub fn rename_branch(&self, old: &str, new: &str) -> Result<(), String> {
        self.cmd(&["branch", "-m", old, new]).map(|_| ())
    }

    /// 默认远程名（git remote 的第一项）
    /// 列出所有远程仓库：(名称, 地址)
    pub fn remotes(&self) -> Result<Vec<(String, String)>, String> {
        let names = self.cmd(&["remote"])?;
        let mut out = Vec::new();
        for name in names.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let url = self
                .cmd(&["remote", "get-url", name])
                .unwrap_or_default()
                .trim()
                .to_string();
            out.push((name.to_string(), url));
        }
        Ok(out)
    }

    pub fn add_remote(&self, name: &str, url: &str) -> Result<(), String> {
        self.cmd(&["remote", "add", name, url]).map(|_| ())
    }

    pub fn set_remote_url(&self, name: &str, url: &str) -> Result<(), String> {
        self.cmd(&["remote", "set-url", name, url]).map(|_| ())
    }

    pub fn rename_remote(&self, old: &str, new: &str) -> Result<(), String> {
        self.cmd(&["remote", "rename", old, new]).map(|_| ())
    }

    pub fn remove_remote(&self, name: &str) -> Result<(), String> {
        self.cmd(&["remote", "remove", name]).map(|_| ())
    }

    pub fn default_remote(&self) -> Option<String> {
        self.cmd(&["remote"])
            .ok()
            .and_then(|out| out.lines().next().map(|s| s.to_string()))
            .filter(|s| !s.is_empty())
    }

    /// 分支对应的上游远程名（没有则 None）
    pub fn upstream_remote(&self, branch: &str) -> Option<String> {
        let spec = format!("{branch}@{{upstream}}");
        let up = self.cmd(&["rev-parse", "--abbrev-ref", &spec]).ok()?;
        let up = up.trim();
        if up.is_empty() {
            return None;
        }
        // remote/branch → remote；若远程名本身含 '/' 则通过已知远程名匹配前缀
        let remotes = self.remotes().ok()?;
        remotes
            .into_iter()
            .map(|(n, _)| n)
            .filter(|n| up.starts_with(&format!("{n}/")))
            .max_by_key(|n| n.len())
    }

    pub fn has_upstream(&self, branch: &str) -> bool {
        let spec = format!("{branch}@{{upstream}}");
        self.cmd(&["rev-parse", "--abbrev-ref", &spec])
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    }

    /// 推送分支（无额外凭据环境；测试用）
    #[cfg(test)]
    pub fn push_branch(&self, branch: &str) -> Result<String, String> {
        self.push_branch_env(branch, &[])
    }

    /// 更新分支（无额外凭据环境；测试用）
    #[cfg(test)]
    pub fn update_branch(&self, branch: &str, is_current: bool) -> Result<String, String> {
        self.update_branch_env(branch, is_current, &[])
    }

    /// 校验分支名：拒绝空名、以 `-` 开头（会被 git 当成选项）以及不合法的 ref 名。
    pub fn validate_branch_name(&self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(crate::t!(BranchNameEmpty).to_string());
        }
        if name.starts_with('-') {
            return Err(crate::t!(BranchNameDash).to_string());
        }
        let (ok, _, _) = self.cmd_raw(&["check-ref-format", "--branch", name])?;
        if !ok {
            return Err(crate::tr!(BranchNameInvalid, name).to_string());
        }
        Ok(())
    }

    /// 创建分支（界面统一走 `create_branch_at`，这里保留给测试使用）
    #[cfg(test)]
    pub fn create_branch(&self, name: &str, checkout: bool) -> Result<(), String> {
        if checkout {
            self.cmd(&["checkout", "-b", name]).map(|_| ())
        } else {
            self.cmd(&["branch", name]).map(|_| ())
        }
    }

    pub fn delete_branch(&self, name: &str, force: bool) -> Result<(), String> {
        let flag = if force { "-D" } else { "-d" };
        self.cmd(&["branch", flag, name]).map(|_| ())
    }

    /// 合并方式：默认（允许快进）/ 仅快进 / 不使用快进（--no-ff）
    pub fn merge_with(&self, target: &str, mode: MergeMode) -> Result<String, String> {
        let mut args = vec!["merge", "--no-edit"];
        match mode {
            MergeMode::Default => {}
            MergeMode::FfOnly => args.push("--ff-only"),
            MergeMode::NoFf => args.push("--no-ff"),
        }
        args.push("--");
        args.push(target);
        self.cmd(&args)
    }

    /// 非交互式变基：把当前分支变基到 `upstream`（默认自动选后端，冲突时进入 rebase-merge/rebase-apply 状态）
    pub fn rebase(&self, upstream: &str) -> Result<String, String> {
        self.cmd(&["rebase", "--", upstream])
    }

    /// 变基时跳过当前冲突提交
    pub fn rebase_skip(&self) -> Result<(), String> {
        self.cmd(&["rebase", "--skip"]).map(|_| ())
    }

    /// 是否存在提交（unborn 分支没有 HEAD）
    pub fn has_head(&self) -> bool {
        self.cmd_raw(&["rev-parse", "--verify", "-q", "HEAD"])
            .map(|(ok, _, _)| ok)
            .unwrap_or(false)
    }

    // ── Stash ──

    /// 把当前工作区与暂存区的修改存入 stash（可附带说明与未跟踪文件）
    pub fn stash_push(&self, message: Option<&str>, include_untracked: bool) -> Result<(), String> {
        let mut args = vec!["stash", "push"];
        if include_untracked {
            args.push("--include-untracked");
        }
        if let Some(m) = message.map(str::trim).filter(|m| !m.is_empty()) {
            args.push("-m");
            args.push(m);
        }
        self.cmd(&args).map(|_| ())
    }

    /// 列出全部 stash（最新在前）
    pub fn stash_list(&self) -> Result<Vec<StashEntry>, String> {
        let raw = self.cmd(&["stash", "list", "--format=%gd%x1f%gs%x1f%cr"])?;
        let mut out = Vec::new();
        for (i, line) in raw.lines().enumerate() {
            let parts: Vec<&str> = line.split('\x1f').collect();
            if parts.len() < 3 {
                continue;
            }
            out.push(StashEntry {
                index: i,
                name: parts[0].to_string(),
                message: parts[1].to_string(),
                time: parts[2].to_string(),
            });
        }
        Ok(out)
    }

    pub fn stash_apply(&self, index: usize) -> Result<(), String> {
        self.cmd(&["stash", "apply", &format!("stash@{{{index}}}")]).map(|_| ())
    }

    pub fn stash_pop(&self, index: usize) -> Result<(), String> {
        self.cmd(&["stash", "pop", &format!("stash@{{{index}}}")]).map(|_| ())
    }

    pub fn stash_drop(&self, index: usize) -> Result<(), String> {
        self.cmd(&["stash", "drop", &format!("stash@{{{index}}}")]).map(|_| ())
    }

    // ── 标签 ──

    /// 校验标签名：拒绝空名、`-` 前缀与非法 ref 名。
    pub fn validate_tag_name(&self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(crate::t!(BranchNameEmpty).to_string());
        }
        if name.starts_with('-') {
            return Err(crate::t!(BranchNameDash).to_string());
        }
        let (ok, _, _) = self.cmd_raw(&["check-ref-format", &format!("refs/tags/{name}")])?;
        if !ok {
            return Err(crate::tr!(TagNameInvalid, name).to_string());
        }
        Ok(())
    }

    /// 创建标签：`message` 非空创建附注标签，否则创建轻量标签。`target` 为提交哈希或 revision。
    pub fn create_tag(&self, name: &str, target: &str, message: Option<&str>) -> Result<(), String> {
        let mut args = vec!["tag"];
        if let Some(m) = message.map(str::trim).filter(|m| !m.is_empty()) {
            args.push("-a");
            args.push("-m");
            args.push(m);
        }
        args.push(name);
        args.push(target);
        self.cmd(&args).map(|_| ())
    }

    pub fn delete_tag(&self, name: &str) -> Result<(), String> {
        self.cmd(&["tag", "-d", name]).map(|_| ())
    }

    /// 检出标签（进入 detached HEAD，界面层负责先确认）
    pub fn checkout_tag(&self, name: &str) -> Result<(), String> {
        self.cmd(&["checkout", "--detach", &format!("refs/tags/{name}")]).map(|_| ())
    }

    // ── Blame ──

    /// 逐行提交信息。`rev` 为 None 时按工作区文件 blame，否则按指定提交/分支。
    pub fn blame(&self, path: &str, rev: Option<&str>) -> Result<Vec<BlameLine>, String> {
        let mut args: Vec<&str> = vec!["blame", "--line-porcelain"];
        if let Some(r) = rev {
            args.push(r);
        }
        args.push("--");
        args.push(path);
        let raw = self.cmd(&args)?;
        let mut out: Vec<BlameLine> = Vec::new();
        let mut hash = String::new();
        let mut author = String::new();
        let mut time = String::new();
        let mut final_line = 0usize;
        for line in raw.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some(text) = line.strip_prefix('\t') {
                // 行内容：一条记录结束
                if !hash.is_empty() {
                    out.push(BlameLine {
                        short: hash.chars().take(8).collect(),
                        hash: std::mem::take(&mut hash),
                        author: std::mem::take(&mut author),
                        time: std::mem::take(&mut time),
                        line: final_line,
                        text: text.to_string(),
                    });
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("author ") {
                author = rest.to_string();
            } else if let Some(rest) = line.strip_prefix("author-time ") {
                use chrono::TimeZone as _;
                let ts: i64 = rest.trim().parse().unwrap_or(0);
                time = chrono::Local
                    .timestamp_opt(ts, 0)
                    .single()
                    .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
                    .unwrap_or_default();
            } else if !line.starts_with(' ') {
                // 头行：<sha> <orig-line> <final-line> <num-lines>
                let mut it = line.split_whitespace();
                if let (Some(sha), Some(_orig), Some(fin)) = (it.next(), it.next(), it.next()) {
                    if sha.len() >= 40 && sha.chars().all(|c| c.is_ascii_hexdigit()) {
                        hash = sha.to_string();
                        final_line = fin.parse().unwrap_or(0);
                        author.clear();
                        time.clear();
                    }
                }
            }
        }
        Ok(out)
    }

    /// 旧的默认合并（保留给测试/兼容）
    #[cfg(test)]
    pub fn merge(&self, branch: &str) -> Result<String, String> {
        self.merge_with(branch, MergeMode::Default)
    }

    /// 冲突文件列表（界面刷新已改为从 `status` 结果推导，此处保留给测试使用）
    #[cfg(test)]
    pub fn conflicts(&self) -> Vec<String> {
        self.status()
            .map(|s| {
                s.into_iter()
                    .filter(|e| e.index == 'U' || e.worktree == 'U')
                    .map(|e| e.path)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 是否处于合并/拣选/回滚/变基进行中
    ///
    /// 状态文件位于当前工作树对应的真实 gitdir 下：主仓库是 `.git/`，linked worktree 是
    /// `.git/worktrees/<name>/`，所以不能直接用 `root/.git` 拼路径。
    /// 变基在交互/合并后端下是 `rebase-merge/` 目录，在 apply 后端下是 `rebase-apply/` 目录。
    pub fn op_in_progress(&self) -> Option<OpKind> {
        let dir = self.absolute_git_dir()?;
        if dir.join("rebase-merge").exists() || dir.join("rebase-apply").exists() {
            return Some(OpKind::Rebase);
        }
        for (file, kind) in [
            ("MERGE_HEAD", OpKind::Merge),
            ("CHERRY_PICK_HEAD", OpKind::CherryPick),
            ("REVERT_HEAD", OpKind::Revert),
        ] {
            if dir.join(file).exists() {
                return Some(kind);
            }
        }
        None
    }

    /// 读取冲突文件的三方内容（base/ours/theirs）
    pub fn conflict_content(&self, path: &str) -> Result<ConflictContent, String> {
        let read_stage = |stage: u8| -> Option<String> {
            let spec = format!(":{stage}:{path}");
            let (ok, out, _) = self.cmd_raw(&["show", &spec]).ok()?;
            if ok { Some(out) } else { None }
        };
        Ok(ConflictContent {
            base: read_stage(1),
            ours: read_stage(2),
            theirs: read_stage(3),
        })
    }

    /// 用某一方（或两边拼接）解决冲突并写入文件 + git add
    pub fn resolve_conflict(&self, path: &str, choice: ResolveChoice) -> Result<(), String> {
        match choice {
            ResolveChoice::Ours => {
                self.cmd(&["checkout", "--ours", "--", path]).map(|_| ())?;
            }
            ResolveChoice::Theirs => {
                self.cmd(&["checkout", "--theirs", "--", path]).map(|_| ())?;
            }
            ResolveChoice::Both => {
                let content = self.conflict_content(path)?;
                let mut merged = String::new();
                if let Some(o) = &content.ours {
                    merged.push_str(o);
                    if !o.ends_with('\n') {
                        merged.push('\n');
                    }
                }
                if let Some(t) = &content.theirs {
                    merged.push_str(t);
                }
                let full = self.root.join(path);
                std::fs::create_dir_all(full.parent().unwrap_or(&self.root))
                    .map_err(|e| crate::tr!(CreateDirFailed, e))?;
                std::fs::write(&full, merged).map_err(|e| crate::tr!(WriteFileFailed, e))?;
                self.cmd(&["add", "--", path]).map(|_| ())?;
            }
        }
        self.cmd(&["add", "--", path]).map(|_| ())
    }

    /// 中止进行中的合并/拣选/回滚
    pub fn abort_op(&self) -> Result<(), String> {
        if let Some(op) = self.op_in_progress() {
            match op {
                OpKind::Merge => self.cmd(&["merge", "--abort"]).map(|_| ()),
                OpKind::CherryPick => self.cmd(&["cherry-pick", "--abort"]).map(|_| ()),
                OpKind::Revert => self.cmd(&["revert", "--abort"]).map(|_| ()),
                OpKind::Rebase => self.cmd(&["rebase", "--abort"]).map(|_| ()),
            }
        } else {
            Err(crate::t!(NoOpInProgress).into())
        }
    }

    /// 冲突全部解决后继续（提交）
    pub fn continue_op(&self) -> Result<(), String> {
        if let Some(op) = self.op_in_progress() {
            match op {
                OpKind::Merge => self.cmd(&["commit", "--no-edit"]).map(|_| ()),
                OpKind::CherryPick => self.cmd(&["cherry-pick", "--continue"]).map(|_| ()),
                OpKind::Revert => self.cmd(&["revert", "--continue"]).map(|_| ()),
                OpKind::Rebase => self.cmd(&["rebase", "--continue"]).map(|_| ()),
            }
        } else {
            Err(crate::t!(NoOpInProgress).into())
        }
    }

    pub fn cherry_pick(&self, hash: &str) -> Result<(), String> {
        self.cmd(&["cherry-pick", hash]).map(|_| ())
    }

    pub fn revert(&self, hash: &str) -> Result<(), String> {
        self.cmd(&["revert", "--no-edit", hash]).map(|_| ())
    }

    pub fn reset(&self, hash: &str, mode: ResetMode) -> Result<(), String> {
        let flag = match mode {
            ResetMode::Soft => "--soft",
            ResetMode::Mixed => "--mixed",
            ResetMode::Hard => "--hard",
        };
        self.cmd(&["reset", flag, hash]).map(|_| ())
    }
}

#[derive(Clone, Debug)]
pub struct CommitInfo {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub email: String,
    pub time: String,
    pub parents: Vec<String>,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct CommitFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: char,
}

/// 解析 `git log --format=%x1e... --name-only -z` 的输出。
///
/// 每条记录以 `\x1e` 开头，头部字段用 `\x1f` 分隔；头部之后是 `\0` 包裹的
/// 改动文件路径（可能以 `\n` 开头，需剥掉）。路径里本身可能含换行或 `\x1f`，所以不能按行切。
fn parse_log(raw: &str) -> Vec<Commit> {
    let mut commits = Vec::new();
    for rec in raw.split('\x1e').skip(1) {
        // 头部字段不含 `\0`：第一个 `\0` 之前是 commit 元信息
        let (header, rest) = match rec.split_once('\0') {
            Some((h, r)) => (h, r),
            None => (rec, ""),
        };
        let f: Vec<&str> = header.split('\x1f').collect();
        if f.len() < 6 {
            continue;
        }
        // 路径段以 \0 结尾，下一段不以 \n 开头就是下一条记录（其实上面已经按 \x1e 切过了）
        let files: Vec<String> = rest
            .split('\0')
            .map(|p| p.trim_start_matches('\n'))
            .filter(|p| !p.is_empty())
            .map(|p| {
                // core.quotepath=false 时中文不再转义；统一用 / 便于后续前缀匹配
                p.replace('\\', "/")
            })
            .collect();
        commits.push(Commit {
            hash: f[0].to_string(),
            short: f[1].to_string(),
            author: f[2].to_string(),
            timestamp: f[3].trim().parse::<i64>().unwrap_or(0),
            subject: f[4].to_string(),
            refs: Vec::new(),
            parents: f[5].split_whitespace().map(|s| s.to_string()).collect(),
            files,
        });
    }
    commits
}

fn parse_name_status(raw: &str) -> Result<Vec<CommitFile>, String> {
    let mut parts = raw.split('\0').filter(|p| !p.is_empty());
    let mut files = Vec::new();
    while let Some(status) = parts.next() {
        let status = status.chars().next().unwrap_or('?');
        let mut next_path = || parts.next().map(str::to_owned).ok_or_else(|| crate::t!(GitCommandFailed).to_owned());
        let old_path = matches!(status, 'R' | 'C').then(&mut next_path).transpose()?;
        files.push(CommitFile { path: next_path()?, old_path, status });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

#[cfg(test)]
pub(crate) mod git_test_support {
    use std::process::Command;

    /// 新建临时测试仓库：两次提交后的干净工作区。
    pub fn scratch_repo(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("git_tool_test_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(&dir).args(args).status().unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@t.com"]);
        run(&["config", "user.name", "tester"]);
        run(&["config", "core.autocrlf", "false"]);
        std::fs::write(dir.join("keep.txt"), "hello\n").unwrap();
        std::fs::create_dir_all(dir.join("sub dir")).unwrap();
        std::fs::write(dir.join("sub dir").join("中文 名.txt"), "x\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-qm", "first commit"]);
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::git_test_support::scratch_repo;
    use super::*;

    #[test]
    fn status_parses_modified_deleted_untracked_and_spaces() {
        let dir = scratch_repo("status");
        std::fs::write(dir.join("keep.txt"), "hello\nworld\n").unwrap();
        std::fs::write(dir.join("new file.txt"), "n\n").unwrap();
        std::fs::remove_file(dir.join("sub dir").join("中文 名.txt")).unwrap();

        let git = Git::open(&dir).unwrap();
        let st = git.status().unwrap();
        let get = |p: &str| st.iter().find(|e| e.path == p).unwrap_or_else(|| panic!("missing {p}: {st:?}"));

        let a = get("keep.txt");
        assert_eq!((a.index, a.worktree), ('.', 'M'));
        let b = get("new file.txt");
        assert_eq!((b.index, b.worktree), ('?', '?'));
        let c = get("sub dir/中文 名.txt");
        assert_eq!((c.index, c.worktree), ('.', 'D'));
    }

    #[test]
    fn status_parses_rename() {
        let dir = scratch_repo("rename");
        std::fs::rename(dir.join("keep.txt"), dir.join("renamed.txt")).unwrap();
        let git = Git::open(&dir).unwrap();
        git.stage(&["keep.txt".into(), "renamed.txt".into()]).unwrap();
        let st = git.status().unwrap();
        let r = st.iter().find(|e| e.path == "renamed.txt").unwrap_or_else(|| panic!("{st:?}"));
        assert_eq!(r.index, 'R');
        assert_eq!(r.old_path.as_deref(), Some("keep.txt"));
        let pair = Comparison::work(&r.path, Some(r), false);
        assert_eq!(texts(&git, &pair), [Some("hello\n".into()), Some("hello\n".into())]);
        git.cmd(&["commit", "-qm", "rename"]).unwrap();
        let info = git.commit_info("HEAD").unwrap();
        let renamed = git.commit_files(&info).unwrap();
        assert_eq!(renamed[0].old_path, r.old_path);
        assert_eq!(texts(&git, &Comparison::commit(&info, &renamed[0])), [Some("hello\n".into()), Some("hello\n".into())]);
    }

    fn texts(git: &Git, pair: &Comparison) -> [Option<String>; 2] {
        pair.read(git).unwrap().map(|s| match s {
            Snapshot::Text(text) => Some(text),
            Snapshot::Missing => None,
            Snapshot::Binary => panic!("unexpected binary"),
        })
    }

    #[test]
    fn snapshots_distinguish_index_worktree_and_missing_files() {
        let dir = scratch_repo("snapshots");
        let git = Git::open(&dir).unwrap();
        let path = "keep.txt";
        let clean = Comparison::work(path, None, false);
        assert!(clean.preview());
        assert_eq!(texts(&git, &clean), [None, Some("hello\n".into())]);
        std::fs::write(dir.join(path), "index\n").unwrap();
        git.stage(&[path.into()]).unwrap();
        std::fs::write(dir.join(path), "work\r\n中文").unwrap();
        let status = git.status().unwrap();
        assert_eq!(texts(&git, &Comparison::work(path, status.first(), true)), [Some("hello\n".into()), Some("index\n".into())]);
        let work = Comparison::work(path, status.first(), false);
        assert_eq!(texts(&git, &work), [Some("index\n".into()), Some("work\r\n中文".into())]);
        std::fs::remove_file(dir.join(path)).unwrap();
        assert!(work.read(&git).is_err());
        let deleted = Comparison::work(path, git.status().unwrap().first(), false);
        assert_eq!(texts(&git, &deleted), [Some("index\n".into()), None]);
    }

    #[test]
    fn snapshots_untracked_empty_binary_and_unborn_index() {
        let dir = scratch_repo("unborn");
        let git = Git::open(&dir).unwrap();
        git.cmd(&["checkout", "--orphan", "new-root"]).unwrap();
        let path = "empty.txt";
        std::fs::write(dir.join(path), "").unwrap();
        let pair = || {
            let entries = git.status().unwrap();
            Comparison::work(path, entries.iter().find(|e| e.path == path), false)
        };
        assert!(!pair().preview());
        assert_eq!(texts(&git, &pair()), [None, Some(String::new())]);
        git.stage(&[path.into()]).unwrap();
        assert!(matches!(pair().versions[1], Version::Index));
        assert_eq!(texts(&git, &pair()), [None, Some(String::new())]);
        std::fs::write(dir.join(path), [0, 1, 2]).unwrap();
        assert!(matches!(pair().read(&git).unwrap()[1], Snapshot::Binary));
    }

    #[test]
    fn snapshots_compare_merge_against_first_parent_only() {
        let dir = scratch_repo("first_parent");
        let git = Git::open(&dir).unwrap();
        git.cmd(&["checkout", "-qb", "side"]).unwrap();
        std::fs::write(dir.join("keep.txt"), "side").unwrap();
        git.commit("side", &["keep.txt".into()]).unwrap();
        git.checkout("master").unwrap();
        std::fs::write(dir.join("main.txt"), "main").unwrap();
        git.commit("main", &["main.txt".into()]).unwrap();
        git.cmd(&["merge", "--no-edit", "side"]).unwrap();
        let info = git.commit_info("HEAD").unwrap();
        assert_eq!(info.parents.len(), 2);
        let files = git.commit_files(&info).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(texts(&git, &Comparison::commit(&info, &files[0])), [Some("hello\n".into()), Some("side".into())]);
    }

    #[test]
    fn log_commit_diff_commit_message() {
        let dir = scratch_repo("flow");
        std::fs::write(dir.join("keep.txt"), "hello\nchanged\n").unwrap();
        let git = Git::open(&dir).unwrap();

        let pair = Comparison::work("keep.txt", git.status().unwrap().first(), false);
        assert_eq!(texts(&git, &pair), [Some("hello\n".into()), Some("hello\nchanged\n".into())]);

        git.commit("second", &["keep.txt".into()]).unwrap();
        let log = git.log(10).unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].subject, "second");
        assert_eq!(log[0].author, "tester");
        assert_eq!(log[1].subject, "first commit");
        assert!(git.status().unwrap().is_empty());

        let (branches, current) = git.branches().unwrap();
        assert_eq!(current, "master");
        assert!(branches.iter().any(|b| b == "master"));
    }

    #[test]
    fn branch_tips_lists_local_and_remote_without_head() {
        let dir = scratch_repo("tips");
        let git = Git::open(&dir).unwrap();
        git.create_branch_at("feature/x", "master").unwrap();
        let tips = git.branch_tips().unwrap();
        assert!(tips.iter().any(|(n, _)| n == "master"), "{tips:?}");
        assert!(tips.iter().any(|(n, _)| n == "feature/x"), "{tips:?}");
        // 每个分支都应带完整 40 位哈希
        assert!(tips.iter().all(|(_, h)| h.len() == 40), "{tips:?}");

        // 远程分支也列出，但 origin/HEAD 这种符号引用要跳过
        let bare = std::env::temp_dir().join(format!("git_tool_test_tips_bare_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&bare);
        std::fs::create_dir_all(&bare).unwrap();
        let run = |args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(&bare).args(args).status().unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };
        run(&["init", "-q", "--bare"]);
        run(&["symbolic-ref", "HEAD", "refs/heads/master"]);
        git.add_remote("origin", bare.to_str().unwrap()).unwrap();
        git.push_branch("master").unwrap();
        let tips = git.branch_tips().unwrap();
        assert!(tips.iter().any(|(n, _)| n == "origin/master"), "{tips:?}");
        assert!(tips.iter().all(|(n, _)| !n.ends_with("/HEAD")), "{tips:?}");
    }

    #[test]
    fn structured_refs_head_local_remote_and_annotated_tag() {
        let dir = scratch_repo("refs");
        let git = Git::open(&dir).unwrap();
        // 本地分支 feat + 附注标签 v1.0.0 都指向当前提交
        let run = |args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(&dir).args(args).status().unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };
        run(&["branch", "feat"]);
        run(&["tag", "-a", "v1.0.0", "-m", "release"]);
        // 轻量标签指向根提交
        run(&["tag", "v0.1"]);
        let log = git.log(10).unwrap();
        let head = &log[0];
        let kinds: Vec<(RefKind, &str)> = head
            .refs
            .iter()
            .map(|r| (r.kind, r.name.as_str()))
            .collect();
        assert!(kinds.contains(&(RefKind::Head, "HEAD")), "{kinds:?}");
        assert!(kinds.contains(&(RefKind::LocalBranch, "master")), "{kinds:?}");
        assert!(kinds.contains(&(RefKind::LocalBranch, "feat")), "{kinds:?}");
        // 附注标签应解引用到提交（而不是 tag 对象），且排在分支之后
        assert!(kinds.contains(&(RefKind::Tag, "v1.0.0")), "{kinds:?}");
        let tag_pos = kinds.iter().position(|(k, _)| *k == RefKind::Tag).unwrap();
        let head_pos = kinds.iter().position(|(k, _)| *k == RefKind::Head).unwrap();
        assert_eq!(head_pos, 0, "HEAD 应排在最前: {kinds:?}");
        assert!(tag_pos > 0);
        // 轻量标签与附注标签都归属到同一提交
        assert!(kinds.contains(&(RefKind::Tag, "v0.1")), "{kinds:?}");
    }

    #[test]
    fn log_all_branches_includes_unmerged_branch_commits() {
        let dir = scratch_repo("allbranches");
        let git = Git::open(&dir).unwrap();
        git.create_branch_at("feature", "master").unwrap();
        git.checkout("feature").unwrap();
        std::fs::write(dir.join("f.txt"), "f\n").unwrap();
        git.commit("feature only", &["f.txt".into()]).unwrap();
        git.checkout("master").unwrap();
        std::fs::write(dir.join("m.txt"), "m\n").unwrap();
        git.commit("master only", &["m.txt".into()]).unwrap();

        // HEAD（master）只有 2 条，看不到 feature 的提交
        let head_log = git.log(10).unwrap();
        assert_eq!(head_log.len(), 2, "{:?}", head_log.iter().map(|c| &c.subject).collect::<Vec<_>>());
        // 所有分支：3 条，且同一提交只出现一次，子提交在父提交之前
        let all = git.log_all_branches(0, 100).unwrap();
        let subjects: Vec<&str> = all.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!(all.len(), 3, "{subjects:?}");
        assert!(subjects.contains(&"feature only") && subjects.contains(&"master only"));
        let root_pos = subjects.iter().position(|s| *s == "first commit").unwrap();
        let f_pos = subjects.iter().position(|s| *s == "feature only").unwrap();
        let m_pos = subjects.iter().position(|s| *s == "master only").unwrap();
        assert!(root_pos > f_pos && root_pos > m_pos, "{subjects:?}");

        // 分批加载：skip/limit 能取到剩余提交
        let page1 = git.log_all_branches(0, 2).unwrap();
        let page2 = git.log_all_branches(2, 2).unwrap();
        assert_eq!(page1.len(), 2);
        assert_eq!(page2.len(), 1);
        assert_ne!(page1[0].hash, page2[0].hash);
    }

    #[test]
    fn log_for_refs_returns_union_of_selected_branches() {
        let dir = scratch_repo("forrefs");
        let git = Git::open(&dir).unwrap();
        git.create_branch_at("feature", "master").unwrap();
        git.checkout("feature").unwrap();
        std::fs::write(dir.join("f.txt"), "f\n").unwrap();
        git.commit("feature only", &["f.txt".into()]).unwrap();
        git.checkout("master").unwrap();

        let feat = git.log_for_refs(&["feature".into()], 0, 100).unwrap();
        assert_eq!(feat.len(), 2);
        assert_eq!(feat[0].subject, "feature only");
        let master = git.log_for_refs(&["master".into()], 0, 100).unwrap();
        assert_eq!(master.len(), 1);
        assert_eq!(master[0].subject, "first commit");
        // 多选取并集并去重
        let both = git
            .log_for_refs(&["feature".into(), "master".into()], 0, 100)
            .unwrap();
        assert_eq!(both.len(), 2, "根提交只出现一次");
        // HEAD（游离或当前分支）也能作为 revision
        let head = git.log_for_refs(&["HEAD".into()], 0, 100).unwrap();
        assert_eq!(head.len(), 1);
    }

    #[test]
    fn detached_head_gets_head_label() {
        let dir = scratch_repo("detached");
        let git = Git::open(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        git.commit("second", &["a.txt".into()]).unwrap();
        let head_hash = git.log(1).unwrap()[0].hash.clone();
        let run = |args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(&dir).args(args).status().unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };
        run(&["checkout", "--detach", "HEAD~1"]);
        let all = git.log_all_branches(0, 100).unwrap();
        // 游离 HEAD 所在提交（根提交）带 HEAD 标签，但不是任何本地分支
        let head_now = all.iter().find(|c| c.refs.iter().any(|r| r.kind == RefKind::Head)).unwrap();
        assert_ne!(head_now.hash, head_hash);
        assert!(!head_now.refs.iter().any(|r| r.kind == RefKind::LocalBranch));
        // 原先的 HEAD 提交（master 末端）不再带 HEAD 标签
        let old_head = all.iter().find(|c| c.hash == head_hash).unwrap();
        assert!(!old_head.refs.iter().any(|r| r.kind == RefKind::Head));
        assert!(old_head.refs.iter().any(|r| r.kind == RefKind::LocalBranch && r.name == "master"));
    }

    #[test]
    fn log_parses_timestamp_and_changed_files() {
        let dir = scratch_repo("logfiles");
        let git = Git::open(&dir).unwrap();
        // 改一个带空格的文件名 + 新增一个中文路径
        std::fs::write(dir.join("keep.txt"), "changed\n").unwrap();
        std::fs::write(dir.join("中文 文件.txt"), "x\n").unwrap();
        git.commit("with files", &["keep.txt".into(), "中文 文件.txt".into()]).unwrap();

        let log = git.log(10).unwrap();
        assert_eq!(log.len(), 2);
        let c = &log[0];
        assert!(c.timestamp > 0, "timestamp={}", c.timestamp);
        assert!(c.files.contains(&"keep.txt".to_string()), "{:?}", c.files);
        assert!(c.files.contains(&"中文 文件.txt".to_string()), "{:?}", c.files);
        // 根提交：包含初始化时提交的两个文件
        assert!(log[1].files.iter().any(|p| p == "sub dir/中文 名.txt"), "{:?}", log[1].files);
    }

    #[test]
    fn commit_detail_root_and_regular() {
        let dir = scratch_repo("detail");
        let git = Git::open(&dir).unwrap();
        let log = git.log(10).unwrap();
        let root = &log[0];

        let info = git.commit_info(&root.hash).unwrap();
        assert_eq!(info.message, "first commit");
        assert!(info.parents.is_empty());
        let files = git.commit_files(&info).unwrap();
        assert_eq!(texts(&git, &Comparison::commit(&info, &files[0])), [None, Some("hello\n".into())]);
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"keep.txt"), "{files:?}");
        assert!(paths.contains(&"sub dir/中文 名.txt"), "{files:?}");
        assert!(files.iter().all(|f| f.status == 'A'));

        std::fs::write(dir.join("keep.txt"), "hello\nmore\n").unwrap();
        git.commit("second", &["keep.txt".into()]).unwrap();
        let log = git.log(10).unwrap();
        let second = &log[0];
        let info2 = git.commit_info(&second.hash).unwrap();
        assert_eq!(info2.parents, vec![root.hash.clone()]);
        let files2 = git.commit_files(&info2).unwrap();
        assert_eq!(files2.len(), 1);
        assert_eq!((files2[0].path.as_str(), files2[0].status), ("keep.txt", 'M'));
        let pair = Comparison::commit(&info2, &files2[0]);
        assert_eq!(texts(&git, &pair), [Some("hello\n".into()), Some("hello\nmore\n".into())]);
    }

    #[test]
    fn branch_create_delete_merge() {
        let dir = scratch_repo("branch");
        let git = Git::open(&dir).unwrap();
        git.create_branch("feature", true).unwrap();
        assert_eq!(git.branches().unwrap().1, "feature");

        std::fs::write(dir.join("feature.txt"), "f\n").unwrap();
        git.commit("feature work", &["feature.txt".into()]).unwrap();

        git.checkout("master").unwrap();
        assert!(!dir.join("feature.txt").exists());
        let out = git.merge("feature").unwrap();
        assert!(out.contains("Fast-forward") || out.contains("Merge"), "{out}");
        assert!(dir.join("feature.txt").exists());

        git.delete_branch("feature", false).unwrap();
        assert!(!git.branches().unwrap().0.iter().any(|b| b == "feature"));
        assert!(git.conflicts().is_empty());
    }

    #[test]
    fn conflict_detection_resolution_and_abort() {
        let dir = scratch_repo("conflict");
        let git = Git::open(&dir).unwrap();
        // 分支 feature 修改 keep.txt 第 1 行
        git.create_branch("feature", true).unwrap();
        std::fs::write(dir.join("keep.txt"), "FEATURE\n").unwrap();
        git.commit("feature edit", &["keep.txt".into()]).unwrap();
        // master 上同样修改
        git.checkout("master").unwrap();
        std::fs::write(dir.join("keep.txt"), "MASTER\n").unwrap();
        git.commit("master edit", &["keep.txt".into()]).unwrap();

        // 合并应失败并留下冲突
        assert!(git.merge("feature").is_err());
        let conflicts = git.conflicts();
        assert_eq!(conflicts, vec!["keep.txt".to_string()]);
        assert!(!git.conflicts().is_empty());
        assert!(git.op_in_progress().is_some());

        let content = git.conflict_content("keep.txt").unwrap();
        assert_eq!(content.ours.as_deref(), Some("MASTER\n"));
        assert_eq!(content.theirs.as_deref(), Some("FEATURE\n"));
        assert_eq!(content.base.as_deref(), Some("hello\n"));

        // 采用 theirs 解决
        git.resolve_conflict("keep.txt", ResolveChoice::Theirs).unwrap();
        assert!(git.conflicts().is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "FEATURE\n");
        git.continue_op().unwrap();
        assert!(git.op_in_progress().is_none());
        assert!(git.log(10).unwrap()[0].subject.contains("Merge"));
    }

    #[test]
    fn conflict_both_and_abort() {
        let dir = scratch_repo("conflict2");
        let git = Git::open(&dir).unwrap();
        git.create_branch("feature", true).unwrap();
        std::fs::write(dir.join("keep.txt"), "FEATURE\n").unwrap();
        git.commit("feature edit", &["keep.txt".into()]).unwrap();
        git.checkout("master").unwrap();
        std::fs::write(dir.join("keep.txt"), "MASTER\n").unwrap();
        git.commit("master edit", &["keep.txt".into()]).unwrap();
        assert!(git.merge("feature").is_err());
        git.resolve_conflict("keep.txt", ResolveChoice::Both).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("keep.txt")).unwrap(),
            "MASTER\nFEATURE\n"
        );
        assert!(git.conflicts().is_empty());
        // 中止
        git.abort_op().unwrap();
        assert!(git.op_in_progress().is_none());
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "MASTER\n");
    }

    #[test]
    fn cherry_pick_revert_reset() {
        let dir = scratch_repo("pick");
        let git = Git::open(&dir).unwrap();
        git.create_branch("feature", true).unwrap();
        std::fs::write(dir.join("f.txt"), "one\n").unwrap();
        git.commit("add f", &["f.txt".into()]).unwrap();
        let f_hash = git.log(10).unwrap()[0].hash.clone();

        git.checkout("master").unwrap();
        assert!(!dir.join("f.txt").exists());

        // cherry-pick
        git.cherry_pick(&f_hash).unwrap();
        assert_eq!(git.log(10).unwrap()[0].subject, "add f");
        assert!(dir.join("f.txt").exists());
        let picked_hash = git.log(10).unwrap()[0].hash.clone();

        // revert
        git.revert(&picked_hash).unwrap();
        assert!(!dir.join("f.txt").exists());
        assert_eq!(git.log(10).unwrap()[0].subject, "Revert \"add f\"");

        // reset --hard 回到 cherry-pick 后的状态
        git.reset(&picked_hash, ResetMode::Hard).unwrap();
        assert!(dir.join("f.txt").exists());

        // reset --soft 回退到根提交，文件仍在暂存区
        let root_hash = git.log(10).unwrap().last().unwrap().hash.clone();
        git.reset(&root_hash, ResetMode::Soft).unwrap();
        assert_eq!(git.log(10).unwrap().len(), 1);
        assert!(git.status().unwrap().iter().any(|e| e.path == "f.txt"));
    }

    #[test]
    fn remote_branches_lists_tracking_refs_without_head() {
        // 源仓库 + 裸仓库作为 remote，推送一个分支后再列举
        let src = scratch_repo("remote_src");
        let bare = std::env::temp_dir().join(format!("git_tool_test_bare_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&bare);
        let run = |cwd: &Path, args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(cwd).args(args).status().unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };
        std::fs::create_dir_all(&bare).unwrap();
        run(&bare, &["init", "-q", "--bare"]);
        run(&src, &["remote", "add", "origin", bare.to_str().unwrap()]);
        run(&src, &["push", "-q", "-u", "origin", "HEAD"]);
        let git = Git::open(&src).unwrap();
        let remotes = git.remote_branches().unwrap();
        assert!(remotes.iter().any(|b| b == "origin/master"), "{remotes:?}");
        assert!(remotes.iter().all(|b| !b.ends_with("/HEAD")), "{remotes:?}");

        // 建立 origin/HEAD 符号引用后，`%(refname:short)` 会显示成 `origin`，列表必须仍然只有真实分支
        run(&src, &["remote", "set-head", "origin", "-a"]);
        let remotes = git.remote_branches().unwrap();
        assert!(remotes.iter().any(|b| b == "origin/master"), "{remotes:?}");
        assert!(remotes.iter().all(|b| b != "origin" && !b.ends_with("/HEAD")), "{remotes:?}");
    }

    #[test]
    fn branch_menu_ops() {
        let dir = scratch_repo("menuops");
        let git = Git::open(&dir).unwrap();

        // 从 base 新建分支（不切换）
        git.create_branch_at("topic", "master").unwrap();
        assert_eq!(git.branches().unwrap().1, "master");
        assert!(git.branches().unwrap().0.iter().any(|b| b == "topic"));

        // 切到 topic 改文件，再切回 master：与工作树有差异
        git.checkout("topic").unwrap();
        std::fs::write(dir.join("keep.txt"), "topic change\n").unwrap();
        git.commit("topic change", &["keep.txt".into()]).unwrap();
        git.checkout("master").unwrap();
        let (hash, files) = git.branch_files("topic").unwrap();
        assert_eq!(files.len(), 1);
        let pair = Comparison::branch("topic", &hash, &files[0]);
        assert_eq!(texts(&git, &pair), [Some("topic change\n".into()), Some("hello\n".into())]);

        // 重命名
        git.rename_branch("topic", "topic2").unwrap();
        let (bs, _) = git.branches().unwrap();
        assert!(bs.iter().any(|b| b == "topic2"));
        assert!(!bs.iter().any(|b| b == "topic"));

        // worktree 需要目录不存在
        let wt = std::env::temp_dir().join(format!("git_tool_test_wt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&wt);
        git.worktree_add(wt.to_str().unwrap(), "topic2").unwrap();
        assert!(wt.join("keep.txt").exists());
        let _ = std::fs::remove_dir_all(&wt);
    }

    #[test]
    fn push_and_update_with_remote() {
        let src = scratch_repo("push");
        let bare = std::env::temp_dir().join(format!("git_tool_test_bare2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&bare);
        std::fs::create_dir_all(&bare).unwrap();
        let run = |cwd: &Path, args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(cwd).args(args).status().unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };
        run(&bare, &["init", "-q", "--bare"]);
        run(&src, &["remote", "add", "origin", bare.to_str().unwrap()]);
        let git = Git::open(&src).unwrap();
        assert!(!git.has_upstream("master"));
        git.push_branch("master").unwrap();
        assert!(git.has_upstream("master"));
        // 已推送后再 push 应成功（无改动也 ok）
        git.push_branch("master").unwrap();
        // 当前分支 update = pull
        git.update_branch("master", true).unwrap();
    }

    #[test]
    fn push_non_current_branch_uses_explicit_ref() {
        let src = scratch_repo("pushnc");
        let bare = std::env::temp_dir().join(format!("git_tool_test_bare3_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&bare);
        std::fs::create_dir_all(&bare).unwrap();
        let run = |cwd: &Path, args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(cwd).args(args).status().unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };
        run(&bare, &["init", "-q", "--bare"]);
        run(&src, &["remote", "add", "origin", bare.to_str().unwrap()]);
        let git = Git::open(&src).unwrap();
        git.push_branch("master").unwrap();

        // 建一个非当前分支并提交
        git.create_branch_at("topic", "master").unwrap();
        run(&src, &["checkout", "-q", "topic"]);
        std::fs::write(src.join("t.txt"), "t\n").unwrap();
        git.commit("topic work", &["t.txt".into()]).unwrap();
        run(&src, &["checkout", "-q", "master"]);

        // 推送非当前分支：不应报 "src refspec 'topic' does not match any"
        git.push_branch("topic").unwrap();
        // 裸仓库里应出现 topic 分支
        let out = Command::new("git").arg("-C").arg(&bare).args(["branch", "--list"]).output().unwrap();
        let txt = String::from_utf8_lossy(&out.stdout);
        assert!(txt.contains("topic"), "{txt}");
    }

    #[test]
    fn compare_between_resolves_revisions_lists_files_and_tags() {
        let dir = scratch_repo("between");
        let git = Git::open(&dir).unwrap();
        let root = git.log(10).unwrap()[0].hash.clone();
        git.create_branch_at("topic", "master").unwrap();
        git.checkout("topic").unwrap();
        std::fs::write(dir.join("keep.txt"), "topic\n").unwrap();
        git.commit("topic change", &["keep.txt".into()]).unwrap();
        let tip = git.log(10).unwrap()[0].hash.clone();
        git.checkout("master").unwrap();
        git.cmd(&["tag", "v0.1", &root]).unwrap();
        git.cmd(&["tag", "-a", "v1.0", "-m", "release", &tip]).unwrap();

        // 分支、标签与提交都可解析为固定的完整哈希
        assert_eq!(git.resolve_commit("topic").unwrap(), tip);
        assert_eq!(git.resolve_commit("v1.0").unwrap(), tip);
        assert_eq!(git.resolve_commit("v0.1").unwrap(), root);
        assert_eq!(git.resolve_commit(&tip[..7]).unwrap(), tip);
        assert!(git.resolve_commit("no-such-rev").is_err());

        let tags = git.tags().unwrap();
        assert!(tags.contains(&("v0.1".into(), root.clone())), "{tags:?}");
        assert!(tags.contains(&("v1.0".into(), tip.clone())), "{tags:?}");

        // 任意两个版本之间的文件列表与只读比较
        let files = git.diff_files(&root, &tip).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!((files[0].path.as_str(), files[0].status), ("keep.txt", 'M'));
        let pair = Comparison::between(("v0.1", &root), ("v1.0", &tip), &files[0]);
        assert!(pair.work.is_none(), "任意版本比较必须只读");
        assert_eq!(texts(&git, &pair), [Some("hello\n".into()), Some("topic\n".into())]);
        assert!(git.diff_files(&tip, &tip).unwrap().is_empty());

        // 单文件比较：只返回该路径的状态；相同内容没有状态，缺失由 file_exists 区分
        let single = git.diff_file(&root, &tip, "keep.txt").unwrap().unwrap();
        assert_eq!((single.path.as_str(), single.status), ("keep.txt", 'M'));
        assert!(git.diff_file(&root, &tip, "sub dir/中文 名.txt").unwrap().is_none());
        assert!(git.diff_file(&root, &root, "keep.txt").unwrap().is_none());
        assert!(git.file_exists(&root, "keep.txt"));
        assert!(!git.file_exists(&root, "missing.txt"));
        assert!(git.diff_file(&root, &tip, "missing.txt").unwrap().is_none());
        // 名称是另一文件前缀时不会串到别的文件
        std::fs::write(dir.join("keep.txt.bak"), "bak\n").unwrap();
        git.cmd(&["add", "keep.txt.bak"]).unwrap();
        git.cmd(&["commit", "-qm", "bak"]).unwrap();
        let bak = git.resolve_commit("HEAD").unwrap();
        assert!(git.diff_file(&root, &bak, "keep.txt").unwrap().is_none());
        assert_eq!(git.diff_file(&root, &bak, "keep.txt.bak").unwrap().unwrap().status, 'A');
    }

    #[test]
    fn read_only_snapshots_are_redacted_but_raw_keeps_original() {
        let dir = scratch_repo("redact");
        let git = Git::open(&dir).unwrap();
        let path = "keep.txt";
        let url = "https://user:secret@github.com/a.git\r\n";
        // 暂存区保留带凭据的 URL，工作区改成别的内容：比较读取的是暂存区一侧
        git.cmd(&["update-index", "--add", "--cacheinfo", &format!("100644,{},keep.txt", blob_sha(&git, url.as_bytes()))]).unwrap();
        std::fs::write(dir.join(path), "changed\r\n").unwrap();
        let entries = git.status().unwrap();
        let pair = Comparison::work(path, entries.iter().find(|e| e.path == path), false);
        let read = pair.read(&git).unwrap();
        assert_eq!(read[0], Snapshot::Text("https://user:***@github.com/a.git\r\n".into()));
        // 原文保留凭据与 CRLF，写入校验不能用脱敏文本
        let raw = pair.read_raw(&git).unwrap();
        assert_eq!(raw[0], Snapshot::Text(url.into()));
        assert_ne!(read[0], raw[0]);
    }

    fn blob_sha(git: &Git, bytes: &[u8]) -> String {
        let out = git.output_with_input(&["hash-object", "-w", "--stdin"], bytes).unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn remote_add_edit_rename_remove() {
        let dir = scratch_repo("remoteops");
        let git = Git::open(&dir).unwrap();
        assert!(git.remotes().unwrap().is_empty());

        git.add_remote("origin", "https://example.com/a.git").unwrap();
        git.add_remote("upstream", "https://example.com/b.git").unwrap();
        let rs = git.remotes().unwrap();
        assert_eq!(rs.len(), 2);
        assert!(rs.contains(&("origin".to_string(), "https://example.com/a.git".to_string())));
        assert!(rs.contains(&("upstream".to_string(), "https://example.com/b.git".to_string())));

        // 改地址
        git.set_remote_url("origin", "https://example.com/c.git").unwrap();
        let rs = git.remotes().unwrap();
        assert!(rs.contains(&("origin".to_string(), "https://example.com/c.git".to_string())));

        // 重命名 + 改地址
        git.rename_remote("upstream", "up").unwrap();
        git.set_remote_url("up", "https://example.com/d.git").unwrap();
        let rs = git.remotes().unwrap();
        assert!(rs.contains(&("up".to_string(), "https://example.com/d.git".to_string())));
        assert!(!rs.iter().any(|(n, _)| n == "upstream"));

        // 移除
        git.remove_remote("up").unwrap();
        let rs = git.remotes().unwrap();
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0].0, "origin");
    }

    #[test]
    fn commit_selected_only_commits_staged_content() {
        let dir = scratch_repo("commit_selected");
        let git = Git::open(&dir).unwrap();
        let init = git.cmd(&["rev-parse", "HEAD"]).unwrap();

        // keep.txt：先暂存一部分内容，再在工作区继续修改（模拟按差异块只暂存第 1 块）。
        std::fs::write(dir.join("keep.txt"), "hello\nworld\n").unwrap();
        git.stage(&["keep.txt".into()]).unwrap();
        std::fs::write(dir.join("keep.txt"), "hello\nworld\nmore\n").unwrap();
        // staged.txt：已暂存但未勾选。
        std::fs::write(dir.join("staged.txt"), "s\n").unwrap();
        git.stage(&["staged.txt".into()]).unwrap();
        // added.txt：未跟踪且勾选；work.txt：只改工作区且勾选。
        std::fs::write(dir.join("added.txt"), "a\n").unwrap();
        std::fs::write(dir.join("work.txt"), "w\n").unwrap();

        let selected: Vec<String> =
            ["keep.txt", "added.txt", "work.txt"].iter().map(|s| s.to_string()).collect();
        git.commit("only selected", &selected).unwrap();

        // 提交里 keep.txt 只包含暂存区版本，不包含工作区后续修改。
        assert_eq!(git.cmd(&["show", "HEAD:keep.txt"]).unwrap(), "hello\nworld\n");
        assert_eq!(git.cmd(&["show", "HEAD:added.txt"]).unwrap(), "a\n");
        assert_eq!(git.cmd(&["show", "HEAD:work.txt"]).unwrap(), "w\n");
        // 未勾选的 staged.txt 不进入提交，且仍保持暂存状态。
        assert!(!git.cmd_raw(&["cat-file", "-e", "HEAD:staged.txt"]).unwrap().0);
        let st = git.status().unwrap();
        let staged = st.iter().find(|e| e.path == "staged.txt").unwrap();
        assert_eq!(staged.index, 'A');
        // keep.txt 的第二块仍在工作区。
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "hello\nworld\nmore\n");
        let keep = st.iter().find(|e| e.path == "keep.txt").unwrap();
        assert_eq!((keep.index, keep.worktree), ('.', 'M'));
        assert_eq!(git.cmd(&["rev-parse", "HEAD^"]).unwrap().trim(), init.trim());
    }

    #[test]
    fn commit_selected_handles_rename_and_unborn() {
        let dir = scratch_repo("commit_rename");
        let git = Git::open(&dir).unwrap();
        git.cmd(&["mv", "keep.txt", "renamed.txt"]).unwrap();
        git.commit("rename only", &["renamed.txt".into()]).unwrap();
        let tree = git.cmd(&["ls-tree", "-r", "--name-only", "HEAD"]).unwrap();
        assert!(tree.contains("renamed.txt"));
        assert!(!tree.lines().any(|l| l == "keep.txt"));
        // 真实索引同步后不应留下「旧路径已删除」的暂存差异。
        let st = git.status().unwrap();
        assert!(st.iter().all(|e| e.path != "keep.txt" && e.path != "renamed.txt"), "{st:?}");

        // unborn 分支（没有任何提交）也能勾选提交。
        let fresh = std::env::temp_dir().join(format!("git_tool_test_unborn_commit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fresh);
        std::fs::create_dir_all(&fresh).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@t.com"],
            vec!["config", "user.name", "tester"],
        ] {
            let ok = Command::new("git").arg("-C").arg(&fresh).args(&args).status().unwrap().success();
            assert!(ok, "git {args:?}");
        }
        std::fs::write(fresh.join("first.txt"), "1\n").unwrap();
        let g2 = Git::open(&fresh).unwrap();
        g2.commit("first", &["first.txt".into()]).unwrap();
        assert_eq!(g2.cmd(&["show", "HEAD:first.txt"]).unwrap(), "1\n");
        let _ = std::fs::remove_dir_all(&fresh);
    }

    #[test]
    fn checkout_remote_branch_creates_local_branch() {
        let src = scratch_repo("checkout_remote");
        let bare = std::env::temp_dir().join(format!("git_tool_test_bare4_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&bare);
        let run = |cwd: &Path, args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(cwd).args(args).status().unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };
        std::fs::create_dir_all(&bare).unwrap();
        run(&bare, &["init", "-q", "--bare"]);
        let git = Git::open(&src).unwrap();
        git.cmd(&["remote", "add", "origin", bare.to_str().unwrap()]).unwrap();
        // 源仓库推一个 feature 分支，然后切回主分支并把本地 feature 删掉，只留远程引用。
        git.create_branch("feature", false).unwrap();
        git.cmd(&["push", "-q", "origin", "feature"]).unwrap();
        git.cmd(&["fetch", "-q", "origin"]).unwrap();
        git.cmd(&["branch", "-D", "feature"]).unwrap();
        assert!(!git.local_branch_exists("feature"));

        let local = git.checkout_remote_branch("origin/feature").unwrap();
        assert_eq!(local, "feature");
        assert!(git.local_branch_exists("feature"));
        assert_eq!(git.branches().unwrap().1, "feature");
        assert_eq!(git.cmd(&["branch", "--show-current"]).unwrap().trim(), "feature");
        // 已建立上游跟踪。
        assert_eq!(git.cmd(&["rev-parse", "--abbrev-ref", "feature@{upstream}"]).unwrap().trim(), "origin/feature");
        // 切回主分支后再检出：本地分支已存在，直接切换，不重复创建也不进入 detached HEAD。
        git.checkout("master").unwrap();
        let again = git.checkout_remote_branch("origin/feature").unwrap();
        assert_eq!(again, "feature");
        assert_eq!(git.cmd(&["branch", "--show-current"]).unwrap().trim(), "feature");
        let _ = std::fs::remove_dir_all(&bare);
    }

    #[test]
    fn op_in_progress_detects_linked_worktree_merge() {
        let dir = scratch_repo("worktree_op");
        let git = Git::open(&dir).unwrap();
        // master 与 other 从同一提交分叉并修改同一文件，方便在 worktree 中制造合并冲突。
        git.cmd(&["checkout", "-qb", "other"]).unwrap();
        std::fs::write(dir.join("keep.txt"), "other side\n").unwrap();
        git.commit("other side", &["keep.txt".into()]).unwrap();
        git.checkout("master").unwrap();
        std::fs::write(dir.join("keep.txt"), "master side\n").unwrap();
        git.commit("master side", &["keep.txt".into()]).unwrap();

        let wt = std::env::temp_dir().join(format!("git_tool_test_wt_merge_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&wt);
        git.worktree_add(wt.to_str().unwrap(), "other").unwrap();
        // linked worktree 的 `.git` 是文件，状态文件在真实 gitdir 里。
        assert!(wt.join(".git").is_file());
        let wt_git = Git::open(&wt).unwrap();
        // 合并冲突：命令返回失败，但 MERGE_HEAD 已经写入。
        let (ok, _, _) = wt_git.cmd_raw(&["merge", "--no-edit", "master"]).unwrap();
        assert!(!ok);
        assert_eq!(wt_git.op_in_progress(), Some(OpKind::Merge));
        assert!(!wt_git.conflicts().is_empty());

        wt_git.abort_op().unwrap();
        assert_eq!(wt_git.op_in_progress(), None);
        assert!(wt_git.conflicts().is_empty());

        // 再次合并并走「解决冲突 → 继续完成操作」路径。
        let (ok, _, _) = wt_git.cmd_raw(&["merge", "--no-edit", "master"]).unwrap();
        assert!(!ok);
        assert_eq!(wt_git.op_in_progress(), Some(OpKind::Merge));
        let conflicts = wt_git.conflicts();
        for p in &conflicts {
            wt_git.resolve_conflict(p, ResolveChoice::Ours).unwrap();
        }
        wt_git.continue_op().unwrap();
        assert_eq!(wt_git.op_in_progress(), None);
        let parents = wt_git.cmd(&["rev-list", "--parents", "-n", "1", "HEAD"]).unwrap();
        assert_eq!(parents.split_whitespace().count(), 3, "expected merge commit: {parents}");
        let _ = std::fs::remove_dir_all(&wt);
    }

    #[test]
    fn per_file_unstage_discard_and_untracked() {
        let dir = scratch_repo("per_file_ops");
        let git = Git::open(&dir).unwrap();

        // 修改已暂存文件：取消暂存后工作区内容保留、暂存区回到 HEAD。
        std::fs::write(dir.join("keep.txt"), "changed\n").unwrap();
        git.stage(&["keep.txt".into()]).unwrap();
        git.unstage("keep.txt", None).unwrap();
        let st = git.status().unwrap();
        let e = st.iter().find(|e| e.path == "keep.txt").unwrap();
        assert_eq!((e.index, e.worktree), ('.', 'M'), "{st:?}");
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "changed\n");

        // 丢弃工作区修改：恢复为暂存区（HEAD）内容。
        git.discard_worktree("keep.txt", false).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "hello\n");
        assert!(git.status().unwrap().is_empty());

        // 重命名后取消暂存：旧路径还要恢复，新路径变成未跟踪。
        std::fs::rename(dir.join("keep.txt"), dir.join("moved.txt")).unwrap();
        git.stage(&["keep.txt".into(), "moved.txt".into()]).unwrap();
        git.unstage("moved.txt", Some("keep.txt")).unwrap();
        let st = git.status().unwrap();
        assert!(st.iter().any(|e| e.path == "keep.txt" && e.worktree == 'D'), "{st:?}");
        assert!(st.iter().any(|e| e.path == "moved.txt" && e.index == '?'), "{st:?}");

        // 未跟踪文件：丢弃 / 删除都会移除文件。
        std::fs::write(dir.join("untracked.txt"), "u\n").unwrap();
        git.discard_worktree("untracked.txt", true).unwrap();
        assert!(!dir.join("untracked.txt").exists());
        std::fs::write(dir.join("untracked2.txt"), "u2\n").unwrap();
        git.remove_untracked("untracked2.txt").unwrap();
        assert!(!dir.join("untracked2.txt").exists());

        // unborn 分支上取消暂存：新文件回到未跟踪。
        let fresh = std::env::temp_dir().join(format!("git_tool_test_unborn_ops_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fresh);
        std::fs::create_dir_all(&fresh).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@t.com"],
            vec!["config", "user.name", "tester"],
        ] {
            let ok = Command::new("git").arg("-C").arg(&fresh).args(&args).status().unwrap().success();
            assert!(ok, "git {args:?}");
        }
        std::fs::write(fresh.join("first.txt"), "1\n").unwrap();
        let g2 = Git::open(&fresh).unwrap();
        g2.stage(&["first.txt".into()]).unwrap();
        g2.unstage("first.txt", None).unwrap();
        let st = g2.status().unwrap();
        let e = st.iter().find(|e| e.path == "first.txt").unwrap();
        assert_eq!((e.index, e.worktree), ('?', '?'), "{st:?}");
        let _ = std::fs::remove_dir_all(&fresh);
    }

    #[test]
    fn validate_branch_name_rejects_bad_names() {
        let dir = scratch_repo("branch_name");
        let git = Git::open(&dir).unwrap();
        for ok in ["feature", "feat/dev/v1", "release-1.0"] {
            assert!(git.validate_branch_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", "   ", "-option", "--help", "has space", "a..b", "x.lock", "bad~1", "bad:name", "bad?name", "HEAD"] {
            assert!(git.validate_branch_name(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn filter_meta_lists_authors_and_files_across_branches() {
        let dir = scratch_repo("filter_meta");
        let git = Git::open(&dir).unwrap();
        let author = |name: &str| {
            vec![
                ("GIT_AUTHOR_NAME".to_string(), name.to_string()),
                ("GIT_AUTHOR_EMAIL".to_string(), format!("{name}@t.com")),
                ("GIT_COMMITTER_NAME".to_string(), name.to_string()),
                ("GIT_COMMITTER_EMAIL".to_string(), format!("{name}@t.com")),
            ]
        };
        git.cmd_env(&["checkout", "-qb", "feature"], &[]).unwrap();
        std::fs::write(dir.join("feature.txt"), "f\n").unwrap();
        git.stage(&["feature.txt".into()]).unwrap();
        git.cmd_env(&["commit", "-q", "-m", "feature"], &author("alice")).unwrap();
        git.cmd_env(&["checkout", "-q", "master"], &[]).unwrap();
        std::fs::write(dir.join("main.txt"), "m\n").unwrap();
        git.stage(&["main.txt".into()]).unwrap();
        git.cmd_env(&["commit", "-q", "-m", "main"], &author("bob")).unwrap();

        // 默认范围：所有分支的作者与改动文件都进入候选
        let (authors, files) = git.filter_meta(&[]).unwrap();
        assert_eq!(authors, vec!["alice", "bob", "tester"], "{authors:?}");
        for f in ["keep.txt", "sub dir/中文 名.txt", "feature.txt", "main.txt"] {
            assert!(files.iter().any(|p| p == f), "missing {f}: {files:?}");
        }
        // 只看某个分支范围时，只包含该分支可达提交的作者与文件
        let (authors, files) = git.filter_meta(&["feature".into()]).unwrap();
        assert_eq!(authors, vec!["alice", "tester"], "{authors:?}");
        assert!(files.iter().any(|p| p == "feature.txt"), "{files:?}");
        assert!(!files.iter().any(|p| p == "main.txt"), "{files:?}");
    }

    #[test]
    fn merge_modes_no_ff_and_ff_only() {
        let dir = scratch_repo("merge_modes");
        let git = Git::open(&dir).unwrap();
        git.cmd_env(&["checkout", "-qb", "feature"], &[]).unwrap();
        std::fs::write(dir.join("feature.txt"), "f\n").unwrap();
        git.commit("feature work", &["feature.txt".into()]).unwrap();
        git.checkout("master").unwrap();
        std::fs::write(dir.join("main.txt"), "m\n").unwrap();
        git.commit("main work", &["main.txt".into()]).unwrap();

        // 分叉后 --ff-only 必须失败，且不留下进行中的操作
        assert!(git.merge_with("feature", MergeMode::FfOnly).is_err());
        assert!(git.op_in_progress().is_none());

        // 默认合并成功并产生合并提交（分叉后无法快进）
        git.merge_with("feature", MergeMode::Default).unwrap();
        let parents = git
            .cmd(&["rev-list", "--parents", "-n", "1", "HEAD"])
            .unwrap();
        assert_eq!(parents.split_whitespace().count(), 3, "{parents}");

        // 再建一个可快进的分支，用 --no-ff 也生成合并提交
        git.cmd_env(&["checkout", "-qb", "topic", "master~1"], &[]).unwrap();
        std::fs::write(dir.join("topic.txt"), "t\n").unwrap();
        git.commit("topic work", &["topic.txt".into()]).unwrap();
        git.checkout("master").unwrap();
        git.merge_with("topic", MergeMode::NoFf).unwrap();
        let parents = git
            .cmd(&["rev-list", "--parents", "-n", "1", "HEAD"])
            .unwrap();
        assert_eq!(parents.split_whitespace().count(), 3, "{parents}");
    }

    #[test]
    fn rebase_conflict_continue_skip_and_abort() {
        let dir = scratch_repo("rebase");
        let git = Git::open(&dir).unwrap();
        git.cmd_env(&["checkout", "-qb", "feature"], &[]).unwrap();
        std::fs::write(dir.join("keep.txt"), "FEATURE\n").unwrap();
        git.commit("feature edit", &["keep.txt".into()]).unwrap();
        git.checkout("master").unwrap();
        std::fs::write(dir.join("keep.txt"), "MASTER\n").unwrap();
        git.commit("master edit", &["keep.txt".into()]).unwrap();

        // 变基产生冲突：应识别为 Rebase 进行中
        git.checkout("feature").unwrap();
        assert!(git.rebase("master").is_err());
        assert_eq!(git.op_in_progress(), Some(OpKind::Rebase));
        assert_eq!(git.conflicts(), vec!["keep.txt".to_string()]);

        // 中止变基：回到 feature 原状
        git.abort_op().unwrap();
        assert!(git.op_in_progress().is_none());
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "FEATURE\n");

        // 再次变基，用跳过当前提交完成
        assert!(git.rebase("master").is_err());
        git.rebase_skip().unwrap();
        assert!(git.op_in_progress().is_none());
        // 跳过冲突提交后，feature 与 master 历史相同（只剩 master 上的提交）
        let head = git.cmd(&["rev-parse", "HEAD"]).unwrap();
        let master = git.cmd(&["rev-parse", "master"]).unwrap();
        assert_eq!(head.trim(), master.trim());
        assert_eq!(git.branches().unwrap().1, "feature");
    }

    #[test]
    fn rebase_conflict_resolve_and_continue() {
        let dir = scratch_repo("rebase_continue");
        let git = Git::open(&dir).unwrap();
        git.cmd_env(&["checkout", "-qb", "feature"], &[]).unwrap();
        std::fs::write(dir.join("keep.txt"), "FEATURE\n").unwrap();
        git.commit("feature edit", &["keep.txt".into()]).unwrap();
        git.checkout("master").unwrap();
        std::fs::write(dir.join("keep.txt"), "MASTER\n").unwrap();
        git.commit("master edit", &["keep.txt".into()]).unwrap();

        git.checkout("feature").unwrap();
        assert!(git.rebase("master").is_err());
        assert_eq!(git.op_in_progress(), Some(OpKind::Rebase));
        git.resolve_conflict("keep.txt", ResolveChoice::Theirs).unwrap();
        git.continue_op().unwrap();
        assert!(git.op_in_progress().is_none());
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "FEATURE\n");
        assert_eq!(git.branches().unwrap().1, "feature");
    }

    #[test]
    fn stash_push_list_apply_pop_and_drop() {
        let dir = scratch_repo("stash");
        let git = Git::open(&dir).unwrap();
        std::fs::write(dir.join("keep.txt"), "changed\n").unwrap();
        std::fs::write(dir.join("new.txt"), "untracked\n").unwrap();
        git.stash_push(Some("my stash"), true).unwrap();
        assert!(git.status().unwrap().is_empty(), "{:?}", git.status());
        let list = git.stash_list().unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].message.contains("my stash"), "{:?}", list);

        // apply：工作区恢复改动，stash 仍在
        git.stash_apply(0).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "changed\n");
        assert_eq!(git.stash_list().unwrap().len(), 1);

        // drop：清理 stash 后重新暂存再 pop
        git.stash_drop(0).unwrap();
        assert!(git.stash_list().unwrap().is_empty());
        // 重新暂存并 pop，stash 被移除且工作区恢复
        git.cmd(&["checkout", "--", "keep.txt"]).unwrap();
        let _ = std::fs::remove_file(dir.join("new.txt"));
        std::fs::write(dir.join("keep.txt"), "again\n").unwrap();
        git.stash_push(None, false).unwrap();
        assert_eq!(git.stash_list().unwrap().len(), 1);
        git.stash_pop(0).unwrap();
        assert!(git.stash_list().unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "again\n");
    }

    #[test]
    fn tags_create_validate_and_delete() {
        let dir = scratch_repo("tags");
        let git = Git::open(&dir).unwrap();
        let head = git.resolve_commit("HEAD").unwrap();
        git.create_tag("v1.0", &head, None).unwrap();
        git.create_tag("v1.1", &head, Some("release")).unwrap();
        let tags = git.tags().unwrap();
        assert!(tags.contains(&("v1.0".into(), head.clone())), "{tags:?}");
        assert!(tags.contains(&("v1.1".into(), head.clone())), "{tags:?}");
        // 附注标签应解引用到提交
        let out = git.cmd(&["cat-file", "-t", "refs/tags/v1.1"]).unwrap();
        assert_eq!(out.trim(), "tag");

        for bad in ["", "-bad", "has space", "a..b"] {
            assert!(git.validate_tag_name(bad).is_err(), "{bad:?}");
        }
        assert!(git.validate_tag_name("release/1.0").is_ok());

        git.delete_tag("v1.0").unwrap();
        assert!(!git.tags().unwrap().iter().any(|(n, _)| n == "v1.0"));

        // 检出标签进入游离 HEAD（branches() 返回 "HEAD"）
        git.checkout_tag("v1.1").unwrap();
        assert_eq!(git.branches().unwrap().1, "HEAD");
    }

    #[test]
    fn blame_reports_lines_and_commits() {
        let dir = scratch_repo("blame");
        let git = Git::open(&dir).unwrap();
        std::fs::write(dir.join("keep.txt"), "hello\nsecond\n").unwrap();
        git.commit("second", &["keep.txt".into()]).unwrap();
        let lines = git.blame("keep.txt", None).unwrap();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0].text, "hello");
        assert_eq!(lines[1].text, "second");
        assert_eq!(lines[0].line, 1);
        assert_eq!(lines[1].line, 2);
        assert!(lines[0].author == "tester", "{lines:?}");
        assert_eq!(lines[0].short.len(), 8);
        // 第二行来自最新提交，第一行来自根提交
        assert_ne!(lines[0].hash, lines[1].hash);
    }

    #[test]
    fn amend_folds_staged_changes_and_edits_message() {
        let dir = scratch_repo("amend");
        let git = Git::open(&dir).unwrap();
        let before = git.log(10).unwrap().len();
        std::fs::write(dir.join("keep.txt"), "amended\n").unwrap();
        git.stage(&["keep.txt".into()]).unwrap();
        // 不传路径：暂存区全部并入上次提交，说明保留
        git.commit_amend(None, None).unwrap();
        let log = git.log(10).unwrap();
        assert_eq!(log.len(), before);
        assert_eq!(log[0].subject, "first commit");
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "amended\n");
        assert!(git.status().unwrap().is_empty());

        // 传路径与说明：只并入勾选路径，说明改写
        std::fs::write(dir.join("keep.txt"), "again\n").unwrap();
        std::fs::write(dir.join("other.txt"), "o\n").unwrap();
        git.stage(&["other.txt".into()]).unwrap();
        git.commit_amend(Some("renamed message"), Some(&["keep.txt".into()])).unwrap();
        let log = git.log(10).unwrap();
        assert_eq!(log[0].subject, "renamed message");
        // other.txt 的暂存内容留在暂存区
        let st = git.status().unwrap();
        assert!(st.iter().any(|e| e.path == "other.txt" && e.index == 'A'), "{st:?}");
    }

    #[test]
    fn force_push_with_lease_and_fetch_prune() {
        let src = scratch_repo("forcepush");
        let bare = std::env::temp_dir().join(format!("git_tool_test_bare_fp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&bare);
        std::fs::create_dir_all(&bare).unwrap();
        let run = |cwd: &Path, args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(cwd).args(args).status().unwrap();
            assert!(st.success(), "git {:?} failed", args);
        };
        run(&bare, &["init", "-q", "--bare"]);
        run(&src, &["remote", "add", "origin", bare.to_str().unwrap()]);
        let git = Git::open(&src).unwrap();
        git.push_branch("master").unwrap();

        // 改写本地历史后普通推送被拒绝，force-with-lease 成功
        std::fs::write(src.join("keep.txt"), "rewritten\n").unwrap();
        git.stage(&["keep.txt".into()]).unwrap();
        git.commit_amend(None, None).unwrap();
        assert!(git.push_branch("master").is_err());
        git.push_branch_force_env("master", &[]).unwrap();

        // 清理远程已删除分支：推送 topic 后在裸仓库删除它，fetch --prune 后远程跟踪分支消失
        git.create_branch_at("topic", "master").unwrap();
        git.push_branch("topic").unwrap();
        assert!(git.remote_branches().unwrap().iter().any(|b| b == "origin/topic"));
        run(&bare, &["branch", "-D", "topic"]);
        git.fetch_all(true).unwrap();
        assert!(!git.remote_branches().unwrap().iter().any(|b| b == "origin/topic"));
    }
}
