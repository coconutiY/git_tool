//! 按差异块暂存 / 取消暂存 / 还原。
//!
//! 写入前重新读取两侧原文，并与界面计算差异时的原文逐字节比较；不一致时拒绝写入（`HunkError::Stale`）。
//! 新内容只由行范围和原始文件重建，不读取界面上的占位行、脱敏文本或高亮结果。

use super::snapshot::{Comparison, Snapshot, WorkKind};
use super::Git;
use std::ops::Range;

/// 文档中的一个块，行号为从 0 开始的左闭右开区间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockAction {
    /// 暂存区 ↔ 工作区：把选中块从工作区应用到暂存区
    Stage,
    /// HEAD ↔ 暂存区：把选中块在暂存区恢复为 HEAD 版本
    Unstage,
    /// 暂存区 ↔ 工作区：把选中块的工作区内容还原为暂存区版本
    Discard,
}

/// 界面发起的块操作请求。`changes` 是非相同块在 `blocks` 中的下标，`selected` 是要应用的 `changes` 下标。
#[derive(Clone, Debug)]
pub struct HunkRequest {
    pub comparison: Comparison,
    pub action: BlockAction,
    pub blocks: Vec<Hunk>,
    pub changes: Vec<usize>,
    pub selected: Vec<usize>,
    /// 是否对该文件的全部差异块执行操作（新增/删除的空文件没有差异块时也走整文件路径）
    pub all: bool,
    /// 计算差异时读取的两侧原文（未脱敏）；写入前用它与重新读取的内容比较。
    pub expected: [Snapshot; 2],
}

#[derive(Debug)]
pub enum HunkError {
    /// 文件、暂存区或 HEAD 在读取后发生了变化，本次不写入
    Stale,
    /// 其他失败（已可展示的消息）
    Message(String),
}

impl HunkRequest {
    /// 单块操作最多改动的行数；整块还原会丢掉远多于此的行时拒绝，避免误操作范围过大。
    pub const DISCARD_LINE_LIMIT: usize = 2000;

    pub fn discard_too_large(&self) -> bool {
        self.action == BlockAction::Discard
            && !self.all
            && self
                .blocks
                .iter()
                .enumerate()
                .filter(|(i, _)| self.selected.contains(i))
                .any(|(_, block)| block.new.len() > Self::DISCARD_LINE_LIMIT)
    }
}

impl HunkError {
    pub fn message(&self) -> String {
        match self {
            HunkError::Stale => crate::t!(HunkStale).to_owned(),
            HunkError::Message(message) => message.clone(),
        }
    }
}

/// 执行块操作。成功后调用方应刷新仓库，让视图重新读取新的两侧内容。
pub fn apply_hunks(git: &Git, request: &HunkRequest) -> Result<(), HunkError> {
    let comparison = &request.comparison;
    let kind = comparison.work.ok_or(HunkError::Stale)?;
    let valid = matches!(
        (kind, request.action),
        (WorkKind::Unstaged, BlockAction::Stage | BlockAction::Discard) | (WorkKind::Staged, BlockAction::Unstage)
    );
    if !valid {
        return Err(HunkError::Message(crate::t!(HunkActionMismatch).to_owned()));
    }
    let fresh = comparison.read_raw(git).map_err(HunkError::Message)?;
    if fresh != request.expected {
        return Err(HunkError::Stale);
    }
    let [old, new] = &fresh;
    let path = &comparison.paths[1];

    // 把「选中的 changes 下标」换成按块下标的标记。
    let mut applied = vec![false; request.blocks.len()];
    for &index in &request.selected {
        if let Some(&block) = request.changes.get(index) {
            applied[block] = true;
        }
    }
    let any = applied.iter().any(|&v| v);
    let all_changes = request.all
        || (request.changes.len() > 0
            && request.changes.iter().all(|&block| applied.get(block).copied().unwrap_or(false)));
    let unchanged = !request.all && (request.changes.is_empty() || !any);
    // 重命名只有「整体取消暂存」由 git reset 一次还原两侧条目；其余按块写入需要同一路径。
    if comparison.paths[0] != comparison.paths[1] && !(kind == WorkKind::Staged && request.action == BlockAction::Unstage && all_changes) {
        return Err(HunkError::Message(crate::t!(HunkRenameUnsupported).to_owned()));
    }
    if request.discard_too_large() {
        return Err(HunkError::Message(crate::tr!(HunkDiscardTooLarge, HunkRequest::DISCARD_LINE_LIMIT)));
    }

    match (kind, request.action) {
        (WorkKind::Unstaged, BlockAction::Stage) => stage(git, old, new, &request.blocks, &applied, all_changes, path),
        (WorkKind::Unstaged, BlockAction::Discard) => discard(git, old, new, &request.blocks, &applied, all_changes, unchanged, path),
        (WorkKind::Staged, BlockAction::Unstage) => {
            let old_path = &comparison.paths[0];
            unstage(git, old, new, &request.blocks, &applied, all_changes, unchanged, old_path, path)
        }
        _ => unreachable!(),
    }
}

fn lines(snapshot: &Snapshot) -> Vec<&str> {
    match snapshot {
        Snapshot::Text(text) => text.split_inclusive('\n').collect(),
        Snapshot::Missing | Snapshot::Binary => Vec::new(),
    }
}

fn text(snapshot: &Snapshot) -> &str {
    match snapshot {
        Snapshot::Text(text) => text,
        Snapshot::Missing | Snapshot::Binary => "",
    }
}

/// 以一侧为底，把被选中的块替换为另一侧的对应行。
///
/// `base_is_old` 为 true 时以左侧旧版本为底（暂存）；否则以右侧新版本为底（取消暂存 / 还原）。
fn patch(old: &Snapshot, new: &Snapshot, blocks: &[Hunk], applied: &[bool], base_is_old: bool) -> String {
    let old_lines = lines(old);
    let new_lines = lines(new);
    let (base, other) = if base_is_old { (&old_lines, &new_lines) } else { (&new_lines, &old_lines) };
    // 补入的行沿用被写入一侧的换行风格：暂存区为 LF 时补入的行也转为 LF，工作区为 CRLF 时转为 CRLF。
    // 被写入一侧为空（新增文件）时不转换，保持 git add 会写入的原样。
    let base_text = if base_is_old { text(old) } else { text(new) };
    let style = if !base_text.is_empty() { Some(base_text.contains("\r\n")) } else { None };
    let mut out = String::with_capacity(text(old).len().max(text(new).len()));
    let mut cursor = 0usize;
    for (index, block) in blocks.iter().enumerate() {
        let (keep, replace) = if base_is_old { (&block.old, &block.new) } else { (&block.new, &block.old) };
        let start = keep.start.min(base.len());
        let end = keep.end.min(base.len());
        if start < cursor {
            continue;
        }
        for line in &base[cursor..start] {
            out.push_str(line);
        }
        let replaced = applied.get(index).copied().unwrap_or(false);
        let source = if replaced { other } else { base };
        let range = if replaced { replace } else { keep };
        for line in &source[range.start.min(source.len())..range.end.min(source.len())] {
            match style {
                Some(crlf) if replaced => push_line(&mut out, line, crlf),
                _ => out.push_str(line),
            }
        }
        cursor = end.max(cursor);
    }
    for line in &base[cursor.min(base.len())..] {
        out.push_str(line);
    }
    out
}

/// 按目标换行风格追加一行：`crlf` 为 true 时 `\n` 写成 `\r\n`，否则去掉 `\r\n` 中的 `\r`。
fn push_line(out: &mut String, line: &str, crlf: bool) {
    if crlf {
        if let Some(body) = line.strip_suffix('\n') {
            out.push_str(body.strip_suffix('\r').unwrap_or(body));
            out.push_str("\r\n");
        } else {
            out.push_str(line);
        }
    } else if let Some(body) = line.strip_suffix("\r\n") {
        out.push_str(body);
        out.push('\n');
    } else {
        out.push_str(line);
    }
}

fn stage(
    git: &Git,
    old: &Snapshot,
    new: &Snapshot,
    blocks: &[Hunk],
    applied: &[bool],
    all: bool,
    path: &str,
) -> Result<(), HunkError> {
    // 全部暂存交给 git add：同时处理新增、删除、可执行位与过滤器。
    if all {
        return git.cmd(&["add", "-A", "--", path]).map(|_| ()).map_err(HunkError::Message);
    }
    if !applied.iter().any(|&v| v) {
        return Ok(());
    }
    let content = patch(old, new, blocks, applied, true);
    // 工作区文件已删除且应用后内容为空：暂存这次删除（移除暂存区条目），而不是写一个空文件
    if matches!(new, Snapshot::Missing) && content.is_empty() {
        return git.cmd(&["update-index", "--force-remove", "--", path]).map(|_| ()).map_err(HunkError::Message);
    }
    let mode = index_mode(git, path).or_else(|| tree_mode(git, "HEAD", path)).unwrap_or_else(|| "100644".into());
    write_index_blob(git, path, &content, &mode)
}

fn discard(
    git: &Git,
    old: &Snapshot,
    new: &Snapshot,
    blocks: &[Hunk],
    applied: &[bool],
    all: bool,
    unchanged: bool,
    path: &str,
) -> Result<(), HunkError> {
    if unchanged {
        return Ok(());
    }
    if all {
        return match old {
            // 暂存区没有该文件：未跟踪文件直接移出工作区
            Snapshot::Missing => git.remove_worktree(path).map_err(HunkError::Message),
            // 其余情况从暂存区检出，保留 filters 与可执行位
            _ => git.cmd(&["checkout-index", "-f", "--", path]).map(|_| ()).map_err(HunkError::Message),
        };
    }
    let content = patch(old, new, blocks, applied, false);
    if content.is_empty() {
        // 未跟踪文件的所有内容块被还原：文件本身也应移出工作区
        git.remove_worktree(path).map_err(HunkError::Message)
    } else {
        git.write_worktree(path, content.as_bytes()).map_err(HunkError::Message)
    }
}

#[allow(clippy::too_many_arguments)]
fn unstage(
    git: &Git,
    old: &Snapshot,
    new: &Snapshot,
    blocks: &[Hunk],
    applied: &[bool],
    all: bool,
    unchanged: bool,
    old_path: &str,
    path: &str,
) -> Result<(), HunkError> {
    if unchanged {
        return Ok(());
    }
    // 全部取消暂存：git reset 能正确移除新增条目、恢复删除文件并还原文件模式
    // （无 HEAD 的仓库中 `reset -- path` 同样会把路径移出暂存区；重命名时旧路径也要还原）
    if all {
        let mut args = vec!["reset", "-q", "--", path];
        if old_path != path {
            args.push(old_path);
        }
        return git.cmd(&args).map(|_| ()).map_err(HunkError::Message);
    }
    let content = patch(old, new, blocks, applied, false);
    // 新增文件只取消部分块时保留条目并写入部分内容；若还原后为空则移除条目。
    if matches!(old, Snapshot::Missing) && content.is_empty() {
        return git.cmd(&["update-index", "--force-remove", "--", path]).map(|_| ()).map_err(HunkError::Message);
    }
    let mode = index_mode(git, path).or_else(|| tree_mode(git, "HEAD", path)).unwrap_or_else(|| "100644".into());
    write_index_blob(git, path, &content, &mode)
}

fn index_mode(git: &Git, path: &str) -> Option<String> {
    let out = git.output(&["ls-files", "-s", "-z", "--", path], &[]).ok()?;
    if !out.status.success() { return None; }
    let raw = String::from_utf8_lossy(&out.stdout);
    let mode = raw.split('\0').next()?.split(' ').next()?;
    (mode.len() == 6 && mode.chars().all(|c| c.is_ascii_hexdigit())).then(|| mode.to_owned())
}

fn tree_mode(git: &Git, rev: &str, path: &str) -> Option<String> {
    let out = git.output(&["ls-tree", "-z", rev, "--", path], &[]).ok()?;
    if !out.status.success() { return None; }
    let raw = String::from_utf8_lossy(&out.stdout);
    let mode = raw.split('\0').next()?.split(' ').next()?;
    (mode.len() == 6 && mode.chars().all(|c| c.is_ascii_hexdigit())).then(|| mode.to_owned())
}

fn write_index_blob(git: &Git, path: &str, content: &str, mode: &str) -> Result<(), HunkError> {
    // --path 走仓库的 clean 过滤器，使暂存内容与 git add 在 autocrlf 下得到的 blob 一致。
    let spec = format!("--path={path}");
    let out = git
        .output_with_input(&["hash-object", "-w", "--stdin", &spec], content.as_bytes())
        .map_err(HunkError::Message)?;
    if !out.status.success() {
        let msg = crate::credential::redact(&String::from_utf8_lossy(&out.stderr));
        let msg = msg.trim();
        return Err(HunkError::Message(if msg.is_empty() { crate::t!(GitCommandFailed).to_owned() } else { msg.to_owned() }));
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if sha.is_empty() || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(HunkError::Message(crate::t!(GitCommandFailed).to_owned()));
    }
    git.cmd(&["update-index", "--add", "--cacheinfo", mode, &sha, path]).map(|_| ()).map_err(HunkError::Message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::git_test_support::scratch_repo;
    use crate::git::Comparison;

    /// 从当前工作区比较构建请求；`pick` 决定选中哪些 changes。
    fn request(git: &Git, path: &str, staged: bool, action: BlockAction, pick: impl Fn(usize, usize) -> bool) -> HunkRequest {
        let entries = git.status().unwrap();
        let entry = entries.iter().find(|e| e.path == path);
        let comparison = Comparison::work(path, entry, staged);
        let raw = comparison.read_raw(git).unwrap();
        let doc = crate::diff::model::Document::build_with_raw(raw.clone(), raw.clone(), false, false);
        let changes: Vec<usize> = doc.blocks.iter().enumerate().filter(|(_, b)| b.tag != similar::DiffTag::Equal).map(|(i, _)| i).collect();
        let blocks: Vec<Hunk> = doc.blocks.iter().map(|b| Hunk { old: b.lines[0].clone(), new: b.lines[1].clone() }).collect();
        let all = pick(0, changes.len()) && (1..changes.len()).all(|i| pick(i, changes.len()));
        let selected = (0..changes.len()).filter(|i| pick(*i, changes.len())).collect();
        HunkRequest { comparison, action, blocks, changes, selected, all, expected: raw }
    }

    fn index_text(git: &Git, path: &str) -> Option<String> {
        let out = git.output(&["show", &format!(":0:{path}")], &[]).ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"))
    }

    #[test]
    fn stage_single_block_keeps_other_worktree_changes_unstaged() {
        let dir = scratch_repo("hunk_stage");
        let git = Git::open(&dir).unwrap();
        // 两个相隔较远的修改块，外加文件末尾换行
        let original = (1..=20).map(|i| format!("line {i}\n")).collect::<String>();
        std::fs::write(dir.join("keep.txt"), &original).unwrap();
        git.commit("base", &["keep.txt".into()]).unwrap();
        let mut edited = original.clone();
        edited = edited.replace("line 2\n", "line 2 changed\n");
        edited = edited.replace("line 18\n", "line 18 changed\n");
        std::fs::write(dir.join("keep.txt"), &edited).unwrap();

        // 只暂存第一个块
        let req = request(&git, "keep.txt", false, BlockAction::Stage, |i, n| n == 2 && i == 0);
        assert_eq!(req.changes.len(), 2);
        apply_hunks(&git, &req).unwrap();
        let staged = index_text(&git, "keep.txt").unwrap();
        assert!(staged.contains("line 2 changed\n"), "{staged}");
        assert!(!staged.contains("line 18 changed"), "{staged}");
        // 工作区保持原样：两个修改都还在
        let work = std::fs::read_to_string(dir.join("keep.txt")).unwrap();
        assert_eq!(work, edited);
        let status = git.status().unwrap();
        let e = status.iter().find(|e| e.path == "keep.txt").unwrap();
        assert_eq!((e.index, e.worktree), ('M', 'M'));

        // 再暂存第二个块：全部暂存后工作区与暂存区一致
        let req = request(&git, "keep.txt", false, BlockAction::Stage, |_, _| true);
        apply_hunks(&git, &req).unwrap();
        assert_eq!(index_text(&git, "keep.txt").unwrap(), edited.replace("\r\n", "\n"));
        let e = git.status().unwrap().into_iter().find(|e| e.path == "keep.txt").unwrap();
        assert_eq!((e.index, e.worktree), ('M', '.'));
    }

    #[test]
    fn stale_request_is_rejected_without_writing() {
        let dir = scratch_repo("hunk_stale");
        let git = Git::open(&dir).unwrap();
        std::fs::write(dir.join("keep.txt"), "hello\nworld\n").unwrap();
        let req = request(&git, "keep.txt", false, BlockAction::Stage, |_, _| true);
        // 界面读取之后文件又被改了
        std::fs::write(dir.join("keep.txt"), "hello\nexternal\n").unwrap();
        let err = apply_hunks(&git, &req).unwrap_err();
        assert!(matches!(err, HunkError::Stale));
        assert_eq!(index_text(&git, "keep.txt").unwrap(), "hello\n");
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "hello\nexternal\n");
    }

    #[test]
    fn unstage_single_block_restores_only_that_block_from_head() {
        let dir = scratch_repo("hunk_unstage");
        let git = Git::open(&dir).unwrap();
        std::fs::write(dir.join("keep.txt"), "hello\nworld\n").unwrap();
        git.commit("base", &["keep.txt".into()]).unwrap();
        // 暂存两个相距较远的修改
        let base = (1..=20).map(|i| format!("row {i}\n")).collect::<String>();
        std::fs::write(dir.join("keep.txt"), &base).unwrap();
        git.commit("base2", &["keep.txt".into()]).unwrap();
        let staged = base.replace("row 3\n", "row 3 staged\n").replace("row 17\n", "row 17 staged\n");
        std::fs::write(dir.join("keep.txt"), &staged).unwrap();
        git.stage(&["keep.txt".into()]).unwrap();

        // 取消第二个块：暂存区里该块回到 HEAD，另一个块保留
        let req = request(&git, "keep.txt", true, BlockAction::Unstage, |i, n| n == 2 && i == 1);
        assert_eq!(req.changes.len(), 2);
        apply_hunks(&git, &req).unwrap();
        let after = index_text(&git, "keep.txt").unwrap();
        assert!(after.contains("row 3 staged\n"), "{after}");
        assert!(after.contains("row 17\n"), "{after}");
        assert!(!after.contains("row 17 staged"), "{after}");
        // 工作区不受影响
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), staged);
        let e = git.status().unwrap().into_iter().find(|e| e.path == "keep.txt").unwrap();
        assert_eq!((e.index, e.worktree), ('M', 'M'));

        // 全部取消暂存：暂存区回到 HEAD
        let req = request(&git, "keep.txt", true, BlockAction::Unstage, |_, _| true);
        apply_hunks(&git, &req).unwrap();
        assert_eq!(index_text(&git, "keep.txt").unwrap(), base);
        let e = git.status().unwrap().into_iter().find(|e| e.path == "keep.txt").unwrap();
        assert_eq!((e.index, e.worktree), ('.', 'M'));
    }

    #[test]
    fn unstage_new_file_removes_index_entry_but_keeps_worktree() {
        let dir = scratch_repo("hunk_new");
        let git = Git::open(&dir).unwrap();
        std::fs::write(dir.join("untracked.txt"), "alpha\nbeta\n").unwrap();
        git.stage(&["untracked.txt".into()]).unwrap();
        let req = request(&git, "untracked.txt", true, BlockAction::Unstage, |_, _| true);
        assert_eq!(req.changes.len(), 1);
        apply_hunks(&git, &req).unwrap();
        assert!(index_text(&git, "untracked.txt").is_none());
        assert!(dir.join("untracked.txt").exists());
        let e = git.status().unwrap().into_iter().find(|e| e.path == "untracked.txt").unwrap();
        assert_eq!((e.index, e.worktree), ('?', '?'));
    }

    #[test]
    fn discard_block_restores_from_index_and_keeps_other_block() {
        let dir = scratch_repo("hunk_discard");
        let git = Git::open(&dir).unwrap();
        let base = (1..=20).map(|i| format!("row {i}\n")).collect::<String>();
        std::fs::write(dir.join("keep.txt"), &base).unwrap();
        git.commit("base", &["keep.txt".into()]).unwrap();
        let edited = base.replace("row 2\n", "row 2 work\n").replace("row 19\n", "row 19 work\n");
        std::fs::write(dir.join("keep.txt"), &edited).unwrap();

        let req = request(&git, "keep.txt", false, BlockAction::Discard, |i, n| n == 2 && i == 0);
        assert_eq!(req.changes.len(), 2);
        apply_hunks(&git, &req).unwrap();
        let work = std::fs::read_to_string(dir.join("keep.txt")).unwrap();
        assert!(work.contains("row 2\n"), "{work}");
        assert!(work.contains("row 19 work\n"), "{work}");
        assert!(!work.contains("row 2 work"), "{work}");

        // 还原剩余块：工作区完全回到暂存区内容
        let req = request(&git, "keep.txt", false, BlockAction::Discard, |_, _| true);
        apply_hunks(&git, &req).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), base);
        assert!(git.status().unwrap().is_empty());
    }

    #[test]
    fn discard_untracked_file_all_removes_file() {
        let dir = scratch_repo("hunk_untracked");
        let git = Git::open(&dir).unwrap();
        std::fs::write(dir.join("extra.txt"), "one\ntwo\n").unwrap();
        let req = request(&git, "extra.txt", false, BlockAction::Discard, |_, _| true);
        apply_hunks(&git, &req).unwrap();
        assert!(!dir.join("extra.txt").exists());
        assert!(git.status().unwrap().is_empty());
    }

    #[test]
    fn stage_deleted_file_and_empty_file_creations() {
        let dir = scratch_repo("hunk_delete");
        let git = Git::open(&dir).unwrap();
        std::fs::remove_file(dir.join("keep.txt")).unwrap();
        let req = request(&git, "keep.txt", false, BlockAction::Stage, |_, _| true);
        apply_hunks(&git, &req).unwrap();
        assert!(index_text(&git, "keep.txt").is_none());
        let e = git.status().unwrap().into_iter().find(|e| e.path == "keep.txt").unwrap();
        assert_eq!(e.index, 'D');

        // 空的新文件：没有差异块，整文件暂存
        std::fs::write(dir.join("empty.txt"), "").unwrap();
        let req = request(&git, "empty.txt", false, BlockAction::Stage, |_, _| true);
        assert!(req.changes.is_empty());
        apply_hunks(&git, &req).unwrap();
        let e = git.status().unwrap().into_iter().find(|e| e.path == "empty.txt").unwrap();
        assert_eq!(e.index, 'A');
    }

    #[test]
    fn discard_keeps_crlf_line_endings_of_worktree() {
        let dir = scratch_repo("hunk_crlf");
        let git = Git::open(&dir).unwrap();
        let base = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";
        std::fs::write(dir.join("keep.txt"), base).unwrap();
        git.commit("base", &["keep.txt".into()]).unwrap();
        let crlf = base.replace('\n', "\r\n").replace("two\r\n", "TWO\r\n").replace("eight\r\n", "EIGHT\r\n");
        std::fs::write(dir.join("keep.txt"), &crlf).unwrap();
        // CRLF 与 LF 只算行内容差异：还原第一块后，文件仍是 CRLF，另一块保留
        let req = request(&git, "keep.txt", false, BlockAction::Discard, |i, _| i == 0);
        apply_hunks(&git, &req).unwrap();
        let work = std::fs::read_to_string(dir.join("keep.txt")).unwrap();
        assert_eq!(work, base.replace('\n', "\r\n").replace("eight\r\n", "EIGHT\r\n"));
    }

    #[test]
    fn staging_crlf_worktree_into_lf_index_keeps_index_style() {
        let dir = scratch_repo("hunk_style");
        let git = Git::open(&dir).unwrap();
        let base = (1..=20).map(|i| format!("row {i}\n")).collect::<String>();
        std::fs::write(dir.join("keep.txt"), &base).unwrap();
        git.commit("base", &["keep.txt".into()]).unwrap();
        // 工作区整体被编辑器写成 CRLF，并改动两处
        let work = base.replace('\n', "\r\n").replace("row 2\r\n", "row 2 work\r\n").replace("row 18\r\n", "row 18 work\r\n");
        std::fs::write(dir.join("keep.txt"), &work).unwrap();
        let req = request(&git, "keep.txt", false, BlockAction::Stage, |i, n| n == 2 && i == 0);
        assert_eq!(req.changes.len(), 2);
        apply_hunks(&git, &req).unwrap();
        let staged = index_text(&git, "keep.txt").unwrap();
        // 暂存区原本是 LF：补入的行也用 LF，不引入混合换行
        assert!(staged.contains("row 2 work\n"), "{staged:?}");
        assert!(!staged.contains("\r\n"), "{staged:?}");
        assert!(!staged.contains("row 18 work"), "{staged:?}");
    }

    #[test]
    fn oversized_discard_is_rejected() {
        let dir = scratch_repo("hunk_limit");
        let git = Git::open(&dir).unwrap();
        std::fs::write(dir.join("big.txt"), "x\n").unwrap();
        let mut req = request(&git, "big.txt", false, BlockAction::Discard, |_, _| true);
        req.blocks[req.changes[0]].new = 0..HunkRequest::DISCARD_LINE_LIMIT + 1;
        req.all = false;
        assert!(req.discard_too_large());
        assert!(matches!(apply_hunks(&git, &req), Err(HunkError::Message(_))));
        assert_eq!(std::fs::read_to_string(dir.join("big.txt")).unwrap(), "x\n");
    }

    #[test]
    fn action_must_match_comparison_direction() {
        let dir = scratch_repo("hunk_dir");
        let git = Git::open(&dir).unwrap();
        std::fs::write(dir.join("keep.txt"), "hello\nx\n").unwrap();
        let req = request(&git, "keep.txt", false, BlockAction::Unstage, |_, _| true);
        assert!(matches!(apply_hunks(&git, &req), Err(HunkError::Message(_))));
        assert_eq!(index_text(&git, "keep.txt").unwrap(), "hello\n");
    }
}
