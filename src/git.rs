use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug)]
pub struct StatusEntry {
    pub path: String,
    pub index: char,   // 暂存区状态: M/A/D/R/?/.
    pub worktree: char, // 工作区状态
}

#[derive(Clone, Debug)]
pub struct Commit {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub time: String,
    pub subject: String,
    pub refs: String,
    pub parents: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ConflictContent {
    #[allow(dead_code)]
    pub base: Option<String>,
    pub ours: Option<String>,
    pub theirs: Option<String>,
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
            .map_err(|e| format!("无法执行 git: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(Git {
            root: PathBuf::from(root),
        })
    }

    fn cmd_raw(&self, args: &[&str]) -> Result<(bool, String, String), String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["-c", "core.quotepath=false"])
            .args(args)
            // 避免 cherry-pick/revert --continue 拉起编辑器阻塞子进程
            .env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true")
            .output()
            .map_err(|e| format!("无法执行 git: {e}"))?;
        Ok((
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        ))
    }

    fn cmd(&self, args: &[&str]) -> Result<String, String> {
        let (ok, stdout, stderr) = self.cmd_raw(args)?;
        if !ok {
            let msg = stderr.trim();
            return Err(if msg.is_empty() { "git 命令失败".to_string() } else { msg.to_string() });
        }
        Ok(stdout)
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
                '1' => {
                    // 1 XY sub mH mI mW hH hI path
                    let rest: Vec<&str> = rec.splitn(9, ' ').collect();
                    if rest.len() >= 9 {
                        let xy: Vec<char> = rest[1].chars().collect();
                        entries.push(StatusEntry {
                            path: rest[8].to_string(),
                            index: xy.first().copied().unwrap_or('.'),
                            worktree: xy.get(1).copied().unwrap_or('.'),
                        });
                    }
                }
                '2' => {
                    // 重命名: 1 XY ... path\0origPath —— 用 splitn 取路径后再跳过原名
                    let rest: Vec<&str> = rec.splitn(10, ' ').collect();
                    if rest.len() >= 10 {
                        let xy: Vec<char> = rest[1].chars().collect();
                        entries.push(StatusEntry {
                            path: rest[9].to_string(),
                            index: xy.first().copied().unwrap_or('R'),
                            worktree: xy.get(1).copied().unwrap_or('.'),
                        });
                    }
                    let _orig = parts.next(); // 跳过原路径
                }
                '?' => {
                    let path = &rec[2..];
                    entries.push(StatusEntry {
                        path: path.to_string(),
                        index: '?',
                        worktree: '?',
                    });
                }
                'u' => {
                    let rest: Vec<&str> = rec.splitn(11, ' ').collect();
                    if rest.len() >= 11 {
                        entries.push(StatusEntry {
                            path: rest[10].to_string(),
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

    pub fn log(&self, limit: usize) -> Result<Vec<Commit>, String> {
        let n = format!("-{limit}");
        let raw = self.cmd(&[
            "log",
            &n,
            "--format=%H\x1f%h\x1f%an\x1f%ar\x1f%s\x1f%D\x1f%P\x1e",
        ])?;
        let mut commits = Vec::new();
        for rec in raw.split('\x1e') {
            let rec = rec.trim_start_matches('\n');
            if rec.is_empty() {
                continue;
            }
            let f: Vec<&str> = rec.split('\x1f').collect();
            if f.len() >= 7 {
                commits.push(Commit {
                    hash: f[0].to_string(),
                    short: f[1].to_string(),
                    author: f[2].to_string(),
                    time: f[3].to_string(),
                    subject: f[4].to_string(),
                    refs: f[5].to_string(),
                    parents: f[6].split_whitespace().map(|s| s.to_string()).collect(),
                });
            }
        }
        Ok(commits)
    }

    pub fn branches(&self) -> Result<(Vec<String>, String), String> {
        let raw = self.cmd(&["branch", "--format=%(refname:short)"])?;
        let list: Vec<String> = raw
            .lines()
            .filter(|l| !l.is_empty())
            .map(|s| s.to_string())
            .collect();
        let current = self
            .cmd(&["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap_or_default()
            .trim()
            .to_string();
        Ok((list, current))
    }

    /// 远程分支（形如 origin/main；跳过 origin/HEAD 这类符号引用）
    pub fn remote_branches(&self) -> Result<Vec<String>, String> {
        let raw = self.cmd(&["branch", "-r", "--format=%(refname:short)"])?;
        Ok(raw
            .lines()
            .filter(|l| !l.is_empty() && !l.ends_with("/HEAD"))
            .map(|s| s.to_string())
            .collect())
    }

    /// 查看单文件 diff：staged=true 看暂存区 vs HEAD，否则看工作区 vs 暂存区
    pub fn diff_file(&self, path: &str, staged: bool) -> Result<String, String> {
        let mut args = vec!["diff", "--no-color", "--no-ext-diff"];
        if staged {
            args.push("--cached");
        }
        args.push("--");
        args.push(path);
        let out = self.cmd(&args)?;
        if out.is_empty() {
            // 可能是未跟踪文件，直接展示内容
            let full = self.root.join(path);
            if full.exists() {
                let content = std::fs::read_to_string(&full).unwrap_or_default();
                let mut s = format!("--- /dev/null\n+++ b/{path}\n");
                for line in content.lines() {
                    s.push('+');
                    s.push_str(line);
                    s.push('\n');
                }
                return Ok(s);
            }
        }
        Ok(out)
    }

    pub fn stage(&self, paths: &[String]) -> Result<(), String> {
        let mut args = vec!["add", "-A", "--"];
        for p in paths {
            args.push(p);
        }
        self.cmd(&args).map(|_| ())
    }

    pub fn commit(&self, message: &str, paths: &[String]) -> Result<(), String> {
        self.stage(paths)?;
        let mut args = vec!["commit", "-m", message, "--"];
        for p in paths {
            args.push(p);
        }
        self.cmd(&args).map(|_| ())
    }

    pub fn checkout(&self, branch: &str) -> Result<(), String> {
        self.cmd(&["checkout", branch]).map(|_| ())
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
            return Err(format!("无法解析提交信息: {raw}"));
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

    /// 某次提交改动的文件列表（含状态字母）。根提交和合并提交都按“相对第一个父提交”处理。
    pub fn commit_files(&self, hash: &str) -> Result<Vec<CommitFile>, String> {
        let raw = self.cmd(&[
            "diff-tree",
            "--root",
            "--no-commit-id",
            "-r",
            "-M",
            "-m",
            "--first-parent",
            "--name-status",
            "-z",
            hash,
        ])?;
        parse_name_status(&raw)
    }

    /// 某次提交中单个文件的 diff
    pub fn commit_file_diff(&self, hash: &str, path: &str) -> Result<String, String> {
        self.cmd(&[
            "show",
            "--no-color",
            "--no-ext-diff",
            "--format=",
            "-m",
            "--first-parent",
            hash,
            "--",
            path,
        ])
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

    /// 工作树与某分支末端之间的差异
    pub fn diff_with_worktree(&self, branch: &str) -> Result<String, String> {
        self.cmd(&["diff", "--no-color", "--no-ext-diff", branch])
    }

    /// 在指定路径检出某分支的附加工作树
    pub fn worktree_add(&self, path: &str, branch: &str) -> Result<String, String> {
        self.cmd(&["worktree", "add", path, branch])
    }

    pub fn rename_branch(&self, old: &str, new: &str) -> Result<(), String> {
        self.cmd(&["branch", "-m", old, new]).map(|_| ())
    }

    /// 默认远程名（git remote 的第一项）
    pub fn default_remote(&self) -> Option<String> {
        self.cmd(&["remote"])
            .ok()
            .and_then(|out| out.lines().next().map(|s| s.to_string()))
            .filter(|s| !s.is_empty())
    }

    pub fn has_upstream(&self, branch: &str) -> bool {
        let spec = format!("{branch}@{{upstream}}");
        self.cmd(&["rev-parse", "--abbrev-ref", &spec])
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    }

    /// 推送分支：已跟踪则直接 push，否则 push -u <remote> <branch>
    pub fn push_branch(&self, branch: &str) -> Result<String, String> {
        if self.has_upstream(branch) {
            self.cmd(&["push"])
        } else {
            let remote = self.default_remote().ok_or("没有配置远程仓库")?;
            self.cmd(&["push", "-u", &remote, branch])
        }
    }

    /// 更新分支：当前分支执行 pull；非当前分支执行 fetch（合并需先切换）
    pub fn update_branch(&self, _branch: &str, is_current: bool) -> Result<String, String> {
        if is_current {
            self.cmd(&["pull", "--no-edit"])
        } else {
            let remote = self.default_remote().ok_or("没有配置远程仓库")?;
            self.cmd(&["fetch", &remote])
        }
    }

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

    pub fn merge(&self, branch: &str) -> Result<String, String> {
        self.cmd(&["merge", "--no-edit", branch])
    }

    /// 冲突文件列表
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

    /// 是否处于合并/拣选/回滚进行中（MERGE_HEAD / CHERRY_PICK_HEAD / REVERT_HEAD 存在）
    pub fn op_in_progress(&self) -> Option<String> {
        for (file, name) in [
            ("MERGE_HEAD", "合并"),
            ("CHERRY_PICK_HEAD", "Cherry-pick"),
            ("REVERT_HEAD", "Revert"),
            ("REBASE_HEAD", "Rebase"),
        ] {
            let p = self.root.join(".git").join(file);
            if p.exists() {
                return Some(name.to_string());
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
                    .map_err(|e| format!("创建目录失败: {e}"))?;
                std::fs::write(&full, merged).map_err(|e| format!("写入文件失败: {e}"))?;
                self.cmd(&["add", "--", path]).map(|_| ())?;
            }
        }
        self.cmd(&["add", "--", path]).map(|_| ())
    }

    /// 中止进行中的合并/拣选/回滚
    pub fn abort_op(&self) -> Result<(), String> {
        if let Some(op) = self.op_in_progress() {
            match op.as_str() {
                "合并" => self.cmd(&["merge", "--abort"]).map(|_| ()),
                "Cherry-pick" => self.cmd(&["cherry-pick", "--abort"]).map(|_| ()),
                "Revert" => self.cmd(&["revert", "--abort"]).map(|_| ()),
                _ => Err(format!("暂不支持中止 {op}")),
            }
        } else {
            Err("当前没有进行中的操作".into())
        }
    }

    /// 冲突全部解决后继续（提交）
    pub fn continue_op(&self) -> Result<(), String> {
        if let Some(op) = self.op_in_progress() {
            match op.as_str() {
                "合并" => self.cmd(&["commit", "--no-edit"]).map(|_| ()),
                "Cherry-pick" => self.cmd(&["cherry-pick", "--continue"]).map(|_| ()),
                "Revert" => self.cmd(&["revert", "--continue"]).map(|_| ()),
                _ => Err(format!("暂不支持继续 {op}")),
            }
        } else {
            Err("当前没有进行中的操作".into())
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
    pub status: char,
}

fn parse_name_status(raw: &str) -> Result<Vec<CommitFile>, String> {
    let mut parts = raw.split('\0').filter(|p| !p.is_empty());
    let mut files = Vec::new();
    while let Some(status) = parts.next() {
        let status = status.chars().next().unwrap_or('?');
        let path = match parts.next() {
            Some(p) => p.to_string(),
            None => break,
        };
        let path = if status == 'R' || status == 'C' {
            parts.next().unwrap_or(&path).to_string()
        } else {
            path
        };
        files.push(CommitFile { path, status });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_repo(name: &str) -> std::path::PathBuf {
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
    }

    #[test]
    fn log_commit_diff_commit_message() {
        let dir = scratch_repo("flow");
        std::fs::write(dir.join("keep.txt"), "hello\nchanged\n").unwrap();
        let git = Git::open(&dir).unwrap();

        let diff = git.diff_file("keep.txt", false).unwrap();
        assert!(diff.contains("+changed"), "{diff}");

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
    fn commit_detail_root_and_regular() {
        let dir = scratch_repo("detail");
        let git = Git::open(&dir).unwrap();
        let log = git.log(10).unwrap();
        let root = &log[0];

        let info = git.commit_info(&root.hash).unwrap();
        assert_eq!(info.message, "first commit");
        assert!(info.parents.is_empty());
        let files = git.commit_files(&root.hash).unwrap();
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
        let files2 = git.commit_files(&second.hash).unwrap();
        assert_eq!(files2.len(), 1);
        assert_eq!((files2[0].path.as_str(), files2[0].status), ("keep.txt", 'M'));
        let diff = git.commit_file_diff(&second.hash, "keep.txt").unwrap();
        assert!(diff.contains("+more"), "{diff}");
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
        let diff = git.diff_with_worktree("topic").unwrap();
        assert!(diff.contains("topic change"), "{diff}");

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
}
