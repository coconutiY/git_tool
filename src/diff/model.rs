use crate::git::Snapshot;
use similar::{DiffTag, TextDiff};
use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

pub struct File {
    pub text: String,
    starts: Vec<usize>,
    pub columns: usize,
    pub rich: bool,
    pub inline: HashMap<usize, Vec<Range<usize>>>,
    long: HashMap<usize, Vec<(usize, usize)>>,
}

impl File {
    fn load(snapshot: Snapshot) -> Self {
        let text = match snapshot {
            Snapshot::Text(text) => text,
            _ => String::new(),
        };
        let mut starts = vec![0];
        let mut columns = 0;
        let mut long = HashMap::new();
        for (i, line) in text.split_inclusive('\n').enumerate() {
            starts.push(starts[i] + line.len());
            let mut width = 0;
            let mut chunks = Vec::new();
            for (offset, c) in line.char_indices() {
                if line.len() > 8192 && chunks.last().is_none_or(|&(_, x)| width >= x + 256) {
                    chunks.push((offset, width));
                }
                width += match c {
                    '\t' => 4,
                    '\n' | '\r' => 0,
                    c if c >= '\u{2e80}' => 2,
                    _ => 1,
                };
            }
            if !chunks.is_empty() { long.insert(i, chunks); }
            columns = columns.max(width);
        }
        let rich = text.len() <= 1024 * 1024 && starts.len() <= 20_001 && long.is_empty();
        Self { text, starts, columns, rich, inline: HashMap::new(), long }
    }

    pub fn len(&self) -> usize { self.starts.len() - 1 }
    pub fn start(&self, i: usize) -> usize { self.starts[i] }
    pub fn line_index(&self, byte: usize) -> usize {
        self.starts.partition_point(|&start| start <= byte).saturating_sub(1)
    }
    pub fn raw(&self, i: usize) -> &str { &self.text[self.start(i)..self.start(i + 1)] }
    pub fn line(&self, i: usize) -> &str {
        let raw = self.raw(i);
        raw.strip_suffix("\r\n").or_else(|| raw.strip_suffix('\n')).unwrap_or(raw)
    }

    // 超长行只排版视口附近的一段；起点始终落在 UTF-8 字符边界。
    pub fn window(&self, i: usize, columns: Range<usize>) -> (Range<usize>, usize) {
        let len = self.line(i).len();
        let Some(chunks) = self.long.get(&i) else { return (0..len, 0) };
        let first = chunks.partition_point(|&(_, x)| x <= columns.start).saturating_sub(1);
        let last = chunks.partition_point(|&(_, x)| x <= columns.end);
        let (offset, x) = chunks[first];
        (offset.min(len)..chunks.get(last).map_or(len, |&(b, _)| b.min(len)), x)
    }
}

pub struct Block {
    pub tag: DiffTag,
    pub lines: [Range<usize>; 2],
}

pub struct Document {
    pub files: [File; 2],
    pub binary: bool,
    pub blocks: Vec<Block>,
    pub changes: Vec<usize>,
    /// 计算差异时读取的两侧原文（未脱敏）；写入前用它做版本校验，避免把脱敏文本写回。
    pub raw: [Snapshot; 2],
}

impl Document {
    #[cfg(test)]
    pub fn build(snapshots: [Snapshot; 2], preview: bool, ignore_space: bool) -> Self {
        let raw = snapshots.clone();
        Self::build_with_raw(snapshots, raw, preview, ignore_space)
    }

    /// `display` 是界面展示的快照（已脱敏），`raw` 是未脱敏的原文（写入前做版本校验）。
    /// 脱敏逐行进行、不改变行数，因此两者共用同一套行号与差异块范围。
    pub fn build_with_raw(display: [Snapshot; 2], raw: [Snapshot; 2], preview: bool, ignore_space: bool) -> Self {
        let snapshots = display;
        let binary = snapshots.iter().any(|s| matches!(s, Snapshot::Binary));
        let files = snapshots.map(File::load);
        let mut doc = Self { files, binary, blocks: Vec::new(), changes: Vec::new(), raw };
        if binary { return doc; }
        if preview {
            doc.blocks.push(Block { tag: DiffTag::Equal, lines: [0..0, 0..doc.files[1].len()] });
            return doc;
        }
        // 比较键与复制原文分离，保留末行有无换行的区别。
        let keys = doc.files.each_ref().map(|f| {
            let mut key = f.text.replace("\r\n", "\n");
            if ignore_space { key.retain(|c| c == '\n' || !c.is_whitespace()); }
            key
        });
        let lines = keys.each_ref().map(|key| key.split_inclusive('\n').collect::<Vec<_>>());
        let diff = TextDiff::configure().timeout(Duration::from_secs(2)).diff_slices(&lines[0], &lines[1]);
        let rich = !ignore_space && doc.files.iter().all(|f| f.rich);
        let deadline = Instant::now() + Duration::from_millis(250);
        for op in diff.ops() {
            let (tag, old, new) = op.as_tag_tuple();
            if tag != DiffTag::Equal { doc.changes.push(doc.blocks.len()); }
            if rich && tag == DiffTag::Replace && Instant::now() < deadline {
                if old.len() == 1 && new.len() == 1 {
                    let a = doc.files[0].line(old.start);
                    let b = doc.files[1].line(new.start);
                    let chars = TextDiff::configure().deadline(deadline).diff_chars(a, b);
                    if chars.ratio() >= 0.4 {
                        let mut offsets = [0, 0];
                        let mut marks = [Vec::new(), Vec::new()];
                        for part in chars.iter_all_changes() {
                            for (side, present) in [part.old_index(), part.new_index()].into_iter().enumerate() {
                                if present.is_some() {
                                    let start = offsets[side];
                                    offsets[side] += part.value().len();
                                    if part.tag() != similar::ChangeTag::Equal {
                                        marks[side].push(start..offsets[side]);
                                    }
                                }
                            }
                        }
                        let [left, right] = marks;
                        doc.files[0].inline.insert(old.start, left);
                        doc.files[1].inline.insert(new.start, right);
                    }
                } else if old.len() + new.len() <= 256 {
                    for change in diff.iter_inline_changes_deadline(op, Some(deadline)) {
                        let side = usize::from(change.new_index().is_some());
                        let Some(line) = change.old_index().or(change.new_index()) else { continue };
                        let mut offset = 0;
                        for &(marked, part) in change.values() {
                            if marked {
                                doc.files[side].inline.entry(line).or_default().push(offset..offset + part.len());
                            }
                            offset += part.len();
                        }
                    }
                }
            }
            doc.blocks.push(Block { tag, lines: [old, new] });
        }
        doc
    }
}

impl Document {
    /// 供按差异块写入使用的块列表（仅行范围，不含行内变化）。
    pub fn hunks(&self) -> Vec<crate::git::Hunk> {
        self.blocks.iter().map(|b| crate::git::Hunk { old: b.lines[0].clone(), new: b.lines[1].clone() }).collect()
    }
}

#[cfg(test)]
pub(super) fn sample(a: &str, b: &str, ignore: bool) -> Document {
    Document::build([a, b].map(|s| Snapshot::Text(s.into())), false, ignore)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_endings_and_empty_files() {
        let doc = sample("a\nb\n", "a\r\nb\r\n", false);
        assert!(doc.changes.is_empty());
        assert_eq!(doc.files[1].raw(0), "a\r\n");
        assert_eq!(doc.files[1].line(0), "a");
        assert_eq!(sample("a\n", "a", false).changes.len(), 1);
        assert!(sample("", "", false).changes.is_empty());
        assert_eq!(sample("", "\n", false).files[1].len(), 1);
        assert!(sample("a = 1;\n", "a=1;\n", true).changes.is_empty());
    }

    #[test]
    fn inline_ranges_are_in_utf8_bytes() {
        let doc = sample("超时 = 30;\n", "超时 = 60;\n", false);
        let f = &doc.files[1];
        assert_eq!(&f.line(0)[f.inline[&0][0].clone()], "6");
    }

    #[test]
    fn large_inputs_retain_line_mapping_without_full_line_layout() {
        let long = "界".repeat(100_000);
        let doc = sample("short\n", &long, false);
        let file = &doc.files[1];
        assert!(!file.rich);
        assert_eq!(doc.changes.len(), 1);
        let (window, x) = file.window(0, 99_900..100_000);
        assert!(file.line(0)[window].len() < 2048);
        assert!(x <= 99_900 && x > 99_500);
    }

    #[test]
    fn rebuild_from_cached_raw_matches_fresh_build_for_ignore_space() {
        // 同一份原文分别以原文/脱敏展示按两种忽略空白设置重建，结果应与直接构建一致
        let left = "a = 1;\nb = 2;\n";
        let right = "a=1;\nb = 22;\n";
        let raw = [Snapshot::Text(left.into()), Snapshot::Text(right.into())];
        for ignore in [false, true] {
            let fresh = Document::build([Snapshot::Text(left.into()), Snapshot::Text(right.into())], false, ignore);
            let display = raw.clone().map(|s| match s {
                Snapshot::Text(t) => Snapshot::Text(crate::git::redact_text(&t)),
                other => other,
            });
            let rebuilt = Document::build_with_raw(display, raw.clone(), false, ignore);
            assert_eq!(rebuilt.changes, fresh.changes, "ignore={ignore}");
            assert_eq!(rebuilt.blocks.len(), fresh.blocks.len(), "ignore={ignore}");
            assert_eq!(rebuilt.raw, raw);
        }
    }
}
