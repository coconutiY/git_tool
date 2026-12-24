use super::{CommitFile, CommitInfo, Git, StatusEntry};
use crate::{credential, t};
use std::path::{Component, Path};

#[derive(Clone, PartialEq, Eq)]
pub enum Version {
    Missing,
    Revision { rev: String, label: String },
    Index,
    Worktree,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Comparison {
    pub versions: [Version; 2],
    pub paths: [String; 2],
    pub status: char,
}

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
    fn new(path: &str, old_path: Option<&str>, status: char, mut versions: [Version; 2]) -> Self {
        match status {
            'A' | '?' | '.' => versions[0] = Version::Missing,
            'D' => versions[1] = Version::Missing,
            _ => {}
        }
        let old = if matches!(status, 'R' | 'C') { old_path.unwrap_or(path) } else { path };
        Self { paths: [old.to_owned(), path.to_owned()], versions, status }
    }

    /// 无变更的文件以及没有 stage 0 的冲突文件只预览工作区。
    pub fn work(path: &str, entry: Option<&StatusEntry>, staged: bool) -> Self {
        if let Some(e) = entry {
            if e.has_staged() && (staged || !e.has_unstaged()) {
                let head = Version::Revision { rev: "HEAD".into(), label: "HEAD".into() };
                return Self::new(path, e.old_path.as_deref(), e.index, [head, Version::Index]);
            }
            if e.has_unstaged() {
                return Self::new(path, e.old_path.as_deref(), e.worktree, [Version::Index, Version::Worktree]);
            }
        }
        Self::new(path, None, '.', [Version::Missing, Version::Worktree])
    }

    pub fn commit(info: &CommitInfo, file: &CommitFile) -> Self {
        let parent = info.parents.first().map_or(Version::Missing, |rev| Version::Revision {
            rev: rev.clone(), label: rev.chars().take(8).collect(),
        });
        let current = Version::Revision { rev: info.hash.clone(), label: info.short.clone() };
        Self::new(&file.path, file.old_path.as_deref(), file.status, [parent, current])
    }

    pub fn branch(name: &str, hash: &str, file: &CommitFile) -> Self {
        let branch = Version::Revision { rev: hash.to_owned(), label: name.to_owned() };
        Self::new(&file.path, file.old_path.as_deref(), file.status, [branch, Version::Worktree])
    }

    pub fn preview(&self) -> bool { self.status == '.' }

    pub fn read(&self, git: &Git) -> Result<[Snapshot; 2], String> {
        Ok([git.snapshot(&self.versions[0], &self.paths[0])?, git.snapshot(&self.versions[1], &self.paths[1])?])
    }
}

impl Git {
    fn snapshot(&self, version: &Version, path: &str) -> Result<Snapshot, String> {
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
        // 命令日志的脱敏入口会归一化换行，而文件选区需要保留原有 CRLF。
        let mut safe = String::with_capacity(text.len());
        for raw in text.split_inclusive('\n') {
            let line = raw.strip_suffix("\r\n").or_else(|| raw.strip_suffix('\n')).unwrap_or(raw);
            safe.push_str(&credential::redact_line(line));
            safe.push_str(&raw[line.len()..]);
        }
        Ok(Snapshot::Text(safe))
    }

    fn read_worktree(&self, path: &str) -> std::io::Result<Vec<u8>> {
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
}
