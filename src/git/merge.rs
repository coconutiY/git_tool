//! 逐块三方合并：按冲突标记把冲突文件切成 context / base / ours / theirs，
//! 每块独立选择保留哪一方后写回工作区；全部块都做出选择时 `git add` 暂存该文件。
//!
//! 与差异块还原（`hunk.rs`）一致：写入前重新读取工作区原文并与界面解析时使用的原文逐字节比较，
//! 不一致时拒绝写入（`HunkError::Stale`）。

use super::{Git, HunkError};

/// 单个冲突块的一方选择
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    /// 采用本地（ours，当前分支）
    Ours,
    /// 采用远程（theirs，被合并进来的分支）
    Theirs,
    /// 两者都保留（ours 在前，theirs 在后）
    Both,
}

/// 一个冲突块。`original` 保存原始标记文本，未做选择的块写回时原样保留。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictBlock {
    /// `|||||||` 之后的基准内容；只有 diff3/zdiff3 冲突风格才会有
    pub base: Option<String>,
    pub ours: String,
    pub theirs: String,
    /// 包含 `<<<<<<<` / `=======` / `>>>>>>>` 标记的原始文本
    pub original: String,
}

/// 冲突文件按标记切分后的片段序列
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictMerge {
    /// 解析时的完整原文；写入前用它校验文件是否被外部修改
    pub raw: String,
    pub parts: Vec<MergePart>,
    /// 冲突块列表；`MergePart::Conflict(i)` 用下标记入这里
    pub blocks: Vec<ConflictBlock>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergePart {
    /// 冲突标记之外的普通内容
    Text(String),
    /// 冲突块在 [`ConflictMerge::blocks`] 中的下标
    Conflict(usize),
}

impl ConflictMerge {
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// 是否存在冲突标记
    pub fn is_conflicted(&self) -> bool {
        !self.blocks.is_empty()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Normal,
    Ours,
    Base,
    Theirs,
}

/// 解析冲突标记。没有冲突标记或标记不完整时返回 `None`（按非冲突文件处理）。
///
/// 识别 git 默认的 merge 风格（`<<<<<<<` / `=======` / `>>>>>>>`）与 diff3 风格
/// （额外包含 `|||||||` 基准段）。
pub fn parse_conflicts(text: &str) -> Option<ConflictMerge> {
    let mut parts: Vec<MergePart> = Vec::new();
    let mut blocks: Vec<ConflictBlock> = Vec::new();
    let mut context = String::new();
    let mut state = State::Normal;

    let mut ours = String::new();
    let mut base: Option<String> = None;
    let mut theirs = String::new();
    let mut original = String::new();

    for line in text.split_inclusive('\n') {
        let bare = line
            .strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .unwrap_or(line);
        let is_start = bare.starts_with("<<<<<<<");
        let is_base = bare.starts_with("|||||||");
        let is_sep = bare.trim_end() == "=======";
        let is_end = bare.starts_with(">>>>>>>");
        match state {
            State::Normal => {
                if is_start {
                    if !context.is_empty() {
                        parts.push(MergePart::Text(std::mem::take(&mut context)));
                    }
                    ours.clear();
                    base = None;
                    theirs.clear();
                    original.clear();
                    original.push_str(line);
                    state = State::Ours;
                } else {
                    context.push_str(line);
                }
            }
            State::Ours => {
                original.push_str(line);
                if is_base {
                    base = Some(String::new());
                    state = State::Base;
                } else if is_sep {
                    state = State::Theirs;
                } else {
                    ours.push_str(line);
                }
            }
            State::Base => {
                original.push_str(line);
                if is_sep {
                    state = State::Theirs;
                } else if let Some(b) = base.as_mut() {
                    b.push_str(line);
                }
            }
            State::Theirs => {
                original.push_str(line);
                if is_end {
                    let index = blocks.len();
                    blocks.push(ConflictBlock {
                        base: base.take(),
                        ours: std::mem::take(&mut ours),
                        theirs: std::mem::take(&mut theirs),
                        original: std::mem::take(&mut original),
                    });
                    parts.push(MergePart::Conflict(index));
                    state = State::Normal;
                } else {
                    theirs.push_str(line);
                }
            }
        }
    }

    // 标记不完整（文件在冲突块中途被截断）：把未完成的部分当作普通文本保留，不产出该冲突块。
    if state != State::Normal {
        if !context.is_empty() {
            parts.push(MergePart::Text(std::mem::take(&mut context)));
        }
        parts.push(MergePart::Text(std::mem::take(&mut original)));
    }
    if !context.is_empty() {
        parts.push(MergePart::Text(context));
    }
    if blocks.is_empty() {
        return None;
    }
    Some(ConflictMerge {
        raw: text.to_string(),
        parts,
        blocks,
    })
}

/// 按每块的 `choices` 重写冲突文件。
///
/// - `choices` 长度不足时缺少的块按「未选择」处理；
/// - 全部冲突块都已选择：写回工作区并 `git add`，返回 `Ok(true)`；
/// - 只选择了部分块：写回工作区但保留未选择块的冲突标记、不暂存，返回 `Ok(false)`；
/// - 没有任何选择：不写文件，返回 `Ok(false)`；
/// - 工作区文件内容与 `expected` 不一致：返回 `HunkError::Stale`，不写文件。
pub fn apply_conflict_choices(
    git: &Git,
    path: &str,
    expected: &str,
    choices: &[Option<ConflictChoice>],
) -> Result<bool, HunkError> {
    let bytes = git
        .read_worktree(path)
        .map_err(|e| HunkError::Message(crate::tr!(ReadFileFailed, e)))?;
    if bytes != expected.as_bytes() {
        return Err(HunkError::Stale);
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return Err(HunkError::Message(crate::t!(ConflictNoMarkers).to_owned()));
    };
    let fresh = parse_conflicts(&text)
        .ok_or_else(|| HunkError::Message(crate::t!(ConflictNoMarkers).to_owned()))?;
    let count = fresh.block_count();
    let choice_at = |i: usize| choices.get(i).copied().flatten();
    let any = (0..count).any(|i| choice_at(i).is_some());
    if !any {
        return Ok(false);
    }
    let mut out = String::with_capacity(text.len());
    for part in &fresh.parts {
        match part {
            MergePart::Text(t) => out.push_str(t),
            MergePart::Conflict(i) => match choice_at(*i) {
                Some(ConflictChoice::Ours) => out.push_str(&fresh.blocks[*i].ours),
                Some(ConflictChoice::Theirs) => out.push_str(&fresh.blocks[*i].theirs),
                Some(ConflictChoice::Both) => {
                    let block = &fresh.blocks[*i];
                    out.push_str(&block.ours);
                    if !block.ours.is_empty() && !block.ours.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str(&block.theirs);
                }
                None => out.push_str(&fresh.blocks[*i].original),
            },
        }
    }
    let all = (0..count).all(|i| choice_at(i).is_some());
    git.write_worktree(path, out.as_bytes())
        .map_err(HunkError::Message)?;
    if all {
        // 任何写入错误都把文件留在冲突状态，绝不能 git add 一个仍含冲突标记的文件。
        git.cmd(&["add", "--", path]).map_err(HunkError::Message)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::git_test_support::scratch_repo;

    const TWO_BLOCKS: &str = "top\n<<<<<<< HEAD\nours 1\n=======\ntheirs 1\n>>>>>>> feature\nmid\n<<<<<<< HEAD\nours 2\n=======\ntheirs 2\n>>>>>>> feature\nend\n";

    #[test]
    fn parse_merge_and_diff3_blocks() {
        let m = parse_conflicts(TWO_BLOCKS).unwrap();
        assert_eq!(m.block_count(), 2);
        assert_eq!(m.blocks[0].ours, "ours 1\n");
        assert_eq!(m.blocks[0].theirs, "theirs 1\n");
        assert!(m.blocks[0].base.is_none());
        assert!(m.blocks[1].original.starts_with("<<<<<<< HEAD\n"));

        let diff3 = "<<<<<<< HEAD\nours\n||||||| base\nbase line\n=======\ntheirs\n>>>>>>> other\n";
        let m = parse_conflicts(diff3).unwrap();
        assert_eq!(m.block_count(), 1);
        assert_eq!(m.blocks[0].base.as_deref(), Some("base line\n"));
        assert_eq!(m.blocks[0].ours, "ours\n");
        assert_eq!(m.blocks[0].theirs, "theirs\n");

        // 没有标记 / 只有起始标记都不算冲突
        assert!(parse_conflicts("plain\n").is_none());
        assert!(parse_conflicts("<<<<<<< HEAD\nhalf\n").is_none());
    }

    #[test]
    fn partial_choice_writes_and_full_choice_stages() {
        let dir = scratch_repo("conflict_merge");
        let git = Git::open(&dir).unwrap();
        std::fs::write(dir.join("conflict.txt"), TWO_BLOCKS).unwrap();
        // 第 1 块选远程（Theirs）、第 2 块选两者（Both），一次全部选完 → 写回并暂存
        let staged = apply_conflict_choices(
            &git,
            "conflict.txt",
            TWO_BLOCKS,
            &[Some(ConflictChoice::Theirs), Some(ConflictChoice::Both)],
        )
        .unwrap();
        assert!(staged);
        let final_text = std::fs::read_to_string(dir.join("conflict.txt")).unwrap();
        assert_eq!(
            final_text,
            "top\ntheirs 1\nmid\nours 2\ntheirs 2\nend\n"
        );
        let idx = git.cmd(&["show", ":0:conflict.txt"]).unwrap();
        assert!(idx.contains("theirs 1"));
        assert!(idx.contains("ours 2"));

        // 只解决第 1 块：写入选择，第 2 块保留标记，不暂存
        let dir2 = scratch_repo("conflict_merge_partial");
        let git2 = Git::open(&dir2).unwrap();
        std::fs::write(dir2.join("conflict.txt"), TWO_BLOCKS).unwrap();
        let staged = apply_conflict_choices(
            &git2,
            "conflict.txt",
            TWO_BLOCKS,
            &[Some(ConflictChoice::Ours), None],
        )
        .unwrap();
        assert!(!staged);
        let written = std::fs::read_to_string(dir2.join("conflict.txt")).unwrap();
        assert!(written.contains("ours 1\n"), "{written}");
        assert!(written.contains("<<<<<<< HEAD\nours 2"), "{written}");
        assert!(written.contains("=======\ntheirs 2\n>>>>>>> feature"), "{written}");
        let idx = git2.cmd(&["show", ":0:conflict.txt"]).unwrap_or_default();
        assert!(!idx.contains("ours 1"), "部分选择不应暂存: {idx}");

        // 文件在界面读取后被外部修改：拒绝写入
        std::fs::write(dir.join("conflict.txt"), "changed externally\n").unwrap();
        let err = apply_conflict_choices(
            &git,
            "conflict.txt",
            TWO_BLOCKS,
            &[Some(ConflictChoice::Theirs), Some(ConflictChoice::Theirs)],
        )
        .unwrap_err();
        assert!(matches!(err, HunkError::Stale));
        assert_eq!(
            std::fs::read_to_string(dir.join("conflict.txt")).unwrap(),
            "changed externally\n"
        );
    }

    #[test]
    fn resolves_real_merge_conflict_by_block() {
        let dir = scratch_repo("conflict_real_merge");
        let git = Git::open(&dir).unwrap();
        // 两个相距较远的冲突块，分别位于文件头与文件尾
        let base: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        std::fs::write(dir.join("keep.txt"), &base).unwrap();
        git.commit("base lines", &["keep.txt".into()]).unwrap();

        git.cmd(&["checkout", "-qb", "feature"]).unwrap();
        let theirs = base.replace("line 1\n", "theirs 1\n").replace("line 30\n", "theirs 30\n");
        std::fs::write(dir.join("keep.txt"), &theirs).unwrap();
        git.commit("feature edits", &["keep.txt".into()]).unwrap();

        git.checkout("master").unwrap();
        let ours = base.replace("line 1\n", "ours 1\n").replace("line 30\n", "ours 30\n");
        std::fs::write(dir.join("keep.txt"), &ours).unwrap();
        git.commit("master edits", &["keep.txt".into()]).unwrap();

        // 合并产生冲突：工作区文件带有冲突标记
        assert!(git.merge_with("feature", crate::git::MergeMode::Default).is_err());
        assert_eq!(git.op_in_progress(), Some(crate::git::OpKind::Merge));
        let conflicted = std::fs::read_to_string(dir.join("keep.txt")).unwrap();
        let merge = parse_conflicts(&conflicted).expect("conflict markers");
        assert_eq!(merge.block_count(), 2, "{conflicted}");

        // 第 1 块取本地、第 2 块取远程：全部确定后文件被暂存，冲突消失
        let staged = apply_conflict_choices(
            &git,
            "keep.txt",
            &merge.raw,
            &[Some(ConflictChoice::Ours), Some(ConflictChoice::Theirs)],
        )
        .unwrap();
        assert!(staged);
        let resolved = std::fs::read_to_string(dir.join("keep.txt")).unwrap();
        assert!(resolved.contains("ours 1\n"), "{resolved}");
        assert!(resolved.contains("theirs 30\n"), "{resolved}");
        assert!(!resolved.contains("<<<<<<<"), "{resolved}");

        let st = git.status().unwrap();
        let entry = st.iter().find(|e| e.path == "keep.txt").unwrap();
        assert!(!(entry.index == 'U' || entry.worktree == 'U'), "{st:?}");
        // 冲突全部解决后可以继续合并，生成合并提交
        git.continue_op().unwrap();
        let parents = git.cmd(&["rev-list", "--parents", "-n", "1", "HEAD"]).unwrap();
        assert_eq!(parents.split_whitespace().count(), 3, "{parents}");
    }
}
