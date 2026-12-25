use super::{CommitFile, CommitInfo, Git, StatusEntry};
use crate::{credential, t};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Version {
    Missing,
    Revision { rev: String, label: String },
    Index,
    Worktree,
}

/// 工作区比较的两种方向：决定差异块可以执行哪些写入操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkKind {
    /// 暂存区 ↔ 工作区（可暂存 / 还原到暂存区）
    Unstaged,
    /// HEAD ↔ 暂存区（可取消暂存 / 还原）
    Staged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparison {
    pub versions: [Version; 2],
    pub paths: [String; 2],
    pub status: char,
    /// 只有工作区比较才允许按差异块写入；历史、分支和两个提交之间的比较为只读。
    pub work: Option<WorkKind>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Snapshot {
    Missing,
    Binary,
    Text(String),
}

impl StatusEntry {
    pub fn has_staged(&self) -> bool {
        !matches!(self.index, '.' | '?' | 'U')
    }

    pub fn has_unstaged(&self) -> bool {
        !matches!(self.worktree, '.' | 'U')
    }
}

impl Comparison {
    fn new(
        path: &str,
        old_path: Option<&str>,
        status: char,
        mut versions: [Version; 2],
        work: Option<WorkKind>,
    ) -> Self {
        match status {
            'A' | '?' | '.' => versions[0] = Version::Missing,
            'D' => versions[1] = Version::Missing,
            _ => {}
        }
        let old = if matches!(status, 'R' | 'C') { old_path.unwrap_or(path) } else { path };
        Self { paths: [old.to_owned(), path.to_owned()], versions, status, work }
    }

    /// 无变更的文件以及没有 stage 0 的冲突文件只预览工作区。
    pub fn work(path: &str, entry: Option<&StatusEntry>, staged: bool) -> Self {
        if let Some(e) = entry {
            if e.has_staged() && (staged || !e.has_unstaged()) {
                let head = Version::Revision { rev: "HEAD".into(), label: "HEAD".into() };
                return Self::new(path, e.old_path.as_deref(), e.index, [head, Version::Index], Some(WorkKind::Staged));
            }
            if e.has_unstaged() {
                return Self::new(
                    path,
                    e.old_path.as_deref(),
                    e.worktree,
                    [Version::Index, Version::Worktree],
                    Some(WorkKind::Unstaged),
                );
            }
        }
        Self::new(path, None, '.', [Version::Missing, Version::Worktree], None)
    }

    pub fn commit(info: &CommitInfo, file: &CommitFile) -> Self {
        let parent = info.parents.first().map_or(Version::Missing, |rev| Version::Revision {
            rev: rev.clone(),
            label: rev.chars().take(8).collect(),
        });
        let current = Version::Revision { rev: info.hash.clone(), label: info.short.clone() };
        Self::new(&file.path, file.old_path.as_deref(), file.status, [parent, current], None)
    }

    pub fn branch(name: &str, hash: &str, file: &CommitFile) -> Self {
        let branch = Version::Revision { rev: hash.to_owned(), label: name.to_owned() };
        Self::new(&file.path, file.old_path.as_deref(), file.status, [branch, Version::Worktree], None)
    }

    /// 任意两个已解析为提交哈希的版本（分支、标签或提交）之间的只读比较。
    pub fn between(a: (&str, &str), b: (&str, &str), file: &CommitFile) -> Self {
        let left = Version::Revision { rev: a.1.to_owned(), label: a.0.to_owned() };
        let right = Version::Revision { rev: b.1.to_owned(), label: b.0.to_owned() };
        Self::new(&file.path, file.old_path.as_deref(), file.status, [left, right], None)
    }

    pub fn preview(&self) -> bool { self.status == '.' }

    /// 供界面使用的两份快照（已脱敏）；写入操作使用 `read_raw`。
    #[cfg(test)]
    pub fn read(&self, git: &Git) -> Result<[Snapshot; 2], String> {
        Ok(self.read_raw(git)?.map(|snapshot| match snapshot {
            Snapshot::Text(text) => Snapshot::Text(redact_text(&text)),
            other => other,
        }))
    }

    /// 文件原文快照（未脱敏），只用于差异计算与按块写入。
    pub fn read_raw(&self, git: &Git) -> Result<[Snapshot; 2], String> {
        Ok([
            git.snapshot_raw(&self.versions[0], &self.paths[0])?,
            git.snapshot_raw(&self.versions[1], &self.paths[1])?,
        ])
    }
}

/// 界面展示用的脱敏：逐行处理，保留原有换行，避免归一化后破坏 CRLF 行结构。
pub fn redact_text(text: &str) -> String {
    if !needs_redact(text) { return text.to_owned(); }
    let mut safe = String::with_capacity(text.len());
    for raw in text.split_inclusive('\n') {
        let line = raw.strip_suffix("\r\n").or_else(|| raw.strip_suffix('\n')).unwrap_or(raw);
        safe.push_str(&credential::redact_line(line));
        safe.push_str(&raw[line.len()..]);
    }
    safe
}

/// 大多数文件不含凭据模式，避免对每个文件都逐行做字符串替换。
fn needs_redact(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("://") || lower.contains("authorization:") || lower.contains("bearer ")
        || ["password=", "passwd=", "token=", "secret=", "api_key=", "apikey="]
            .iter()
            .any(|k| lower.contains(k))
}

impl Git {
    /// 读取某个版本的文件原始内容；不脱敏。区分缺失、二进制和文本。
    pub(crate) fn snapshot_raw(&self, version: &Version, path: &str) -> Result<Snapshot, String> {
        let bytes = match version {
            Version::Missing => return Ok(Snapshot::Missing),
            Version::Worktree => self.read_worktree(path).map_err(|e| credential::redact(&e.to_string()))?,
            _ => {
                let spec = match version {
                    Version::Revision { rev, .. } => format!("{rev}:{path}"),
                    Version::Index => format!(":0:{path}"),
                    _ => unreachable!(),
                };
                let out = self.output(&["cat-file", "blob", &spec], &[])?;
                if !out.status.success() {
                    let msg = credential::redact(&String::from_utf8_lossy(&out.stderr));
                    return Err(if msg.trim().is_empty() { t!(GitCommandFailed).to_owned() } else { msg.trim().to_owned() });
                }
                out.stdout
            }
        };
        if bytes.contains(&0) { return Ok(Snapshot::Binary); }
        let Ok(text) = String::from_utf8(bytes) else { return Ok(Snapshot::Binary) };
        Ok(Snapshot::Text(text))
    }

    /// 校验路径只包含普通片段，返回仓库内的绝对路径。
    pub(crate) fn repo_path(&self, path: &str) -> Result<PathBuf, std::io::Error> {
        use std::io;
        let mut full = self.root.clone();
        let mut parts = Path::new(path).components().peekable();
        if parts.peek().is_none() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        for part in parts {
            let Component::Normal(name) = part else { return Err(io::ErrorKind::InvalidInput.into()) };
            full.push(name);
        }
        Ok(full)
    }

    pub(crate) fn read_worktree(&self, path: &str) -> std::io::Result<Vec<u8>> {
        use std::{fs, io};
        let mut full = self.root.clone();
        let mut parts = Path::new(path).components().peekable();
        while let Some(part) = parts.next() {
            let Component::Normal(name) = part else { return Err(io::ErrorKind::InvalidInput.into()) };
            full.push(name);
            let meta = fs::symlink_metadata(&full)?;
            // Git 存放的是链接本身，不能读取链接指向的仓库外文件或设备。
            if meta.is_symlink() && parts.peek().is_none() {
                return Ok(fs::read_link(&full)?.as_os_str().as_encoded_bytes().to_vec());
            }
            if parts.peek().is_some() && !meta.is_dir() { return Err(io::ErrorKind::InvalidInput.into()); }
            if parts.peek().is_none() && meta.is_file() { return fs::read(full); }
        }
        Err(io::ErrorKind::InvalidInput.into())
    }

    /// 覆盖工作区文件（必要时创建父目录）。
    pub(crate) fn write_worktree(&self, path: &str, bytes: &[u8]) -> Result<(), String> {
        let full = self.repo_path(path).map_err(|e| crate::tr!(WriteFileFailed, e))?;
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).map_err(|e| crate::tr!(CreateDirFailed, e))?;
        }
        std::fs::write(full, bytes).map_err(|e| crate::tr!(WriteFileFailed, e))
    }

    /// 删除工作区文件（只用于还原新建文件的全部差异块）。
    pub(crate) fn remove_worktree(&self, path: &str) -> Result<(), String> {
        let full = self.repo_path(path).map_err(|e| crate::tr!(WriteFileFailed, e))?;
        match std::fs::remove_file(full) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(crate::tr!(WriteFileFailed, e)),
        }
    }
}
