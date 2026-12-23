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

    fn cmd(&self, args: &[&str]) -> Result<String, String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["-c", "core.quotepath=false"])
            .args(args)
            .output()
            .map_err(|e| format!("无法执行 git: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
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
            "--format=%H\x1f%h\x1f%an\x1f%ar\x1f%s\x1f%D\x1e",
        ])?;
        let mut commits = Vec::new();
        for rec in raw.split('\x1e') {
            let rec = rec.trim_start_matches('\n');
            if rec.is_empty() {
                continue;
            }
            let f: Vec<&str> = rec.split('\x1f').collect();
            if f.len() >= 6 {
                commits.push(Commit {
                    hash: f[0].to_string(),
                    short: f[1].to_string(),
                    author: f[2].to_string(),
                    time: f[3].to_string(),
                    subject: f[4].to_string(),
                    refs: f[5].to_string(),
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

    /// 是否存在冲突的文件
    pub fn has_conflicts(&self) -> bool {
        self.status()
            .map(|s| s.iter().any(|e| e.index == 'U' || e.worktree == 'U'))
            .unwrap_or(false)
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
        assert!(!git.has_conflicts());
    }
}
