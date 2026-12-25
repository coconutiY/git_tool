//! 提交日志的搜索与筛选条件。
//!
//! 搜索同时支持「文本」与「哈希」：
//! - 哈希：查询全为十六进制字符且长度 >= 4 时，按前缀匹配提交哈希（短哈希即其前缀）
//! - 文本：在提交说明 / 作者名中做子串匹配
//! 开启正则（`.*`）后，查询串作为正则同时匹配哈希、提交说明、作者。
//!
//! 筛选条件（`LogFilters`）包括分支 / 用户 / 路径的多选与日期范围，和搜索条件是「与」的关系。

use crate::git::Commit;
use regex::RegexBuilder;
use std::collections::HashSet;

/// 日期筛选的快捷选项
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateQuick {
    Today,
    Last24Hours,
    Last7Days,
    Last30Days,
    Last90Days,
    LastYear,
}

impl DateQuick {
    /// 下拉菜单里展示的名称
    pub fn label(self) -> &'static str {
        match self {
            DateQuick::Today => crate::t!(DateToday),
            DateQuick::Last24Hours => crate::t!(DateLast24Hours),
            DateQuick::Last7Days => crate::t!(DateLast7Days),
            DateQuick::Last30Days => crate::t!(DateLast30Days),
            DateQuick::Last90Days => crate::t!(DateLast90Days),
            DateQuick::LastYear => crate::t!(DateLastYear),
        }
    }

    /// 计算 [起始, 结束] 时间戳（Unix 秒，闭区间）；`now` 为当前时间戳
    pub fn bounds(self, now: i64) -> (i64, i64) {
        match self {
            DateQuick::Today => (local_day_start_timestamp(now), now),
            DateQuick::Last24Hours => (now - 24 * 3600, now),
            DateQuick::Last7Days => (now - 7 * 24 * 3600, now),
            DateQuick::Last30Days => (now - 30 * 24 * 3600, now),
            DateQuick::Last90Days => (now - 90 * 24 * 3600, now),
            DateQuick::LastYear => (now - 365 * 24 * 3600, now),
        }
    }
}

fn local_day_start_timestamp(ts: i64) -> i64 {
    use chrono::TimeZone as _;
    let day = chrono::Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|d| d.date_naive());
    day.and_then(|d| d.and_hms_opt(0, 0, 0))
        .and_then(|dt| dt.and_local_timezone(chrono::Local).earliest())
        .map(|dt| dt.timestamp())
        .unwrap_or(ts)
}

/// 日期筛选条件
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DateFilter {
    #[default]
    None,
    /// 快捷时间范围：保存选择时的固定边界，避免每帧随时间漂移
    Quick { quick: DateQuick, from: i64, to: i64 },
    /// 自定义日期范围（本地日期，闭区间，两端均可选）
    Range {
        from: Option<chrono::NaiveDate>,
        to: Option<chrono::NaiveDate>,
    },
}

impl DateFilter {
    /// 是否生效
    pub fn is_active(&self) -> bool {
        match self {
            DateFilter::None => false,
            DateFilter::Quick { .. } => true,
            DateFilter::Range { from, to } => from.is_some() || to.is_some(),
        }
    }

    /// 把条件转换为时间戳闭区间；未设置的端点返回 None
    pub fn bounds(&self) -> (Option<i64>, Option<i64>) {
        match self {
            DateFilter::None => (None, None),
            DateFilter::Quick { from, to, .. } => (Some(*from), Some(*to)),
            DateFilter::Range { from, to } => {
                let start = from.and_then(|d| {
                    d.and_hms_opt(0, 0, 0)
                        .and_then(|dt| dt.and_local_timezone(chrono::Local).earliest())
                        .map(|dt| dt.timestamp())
                });
                // 结束日期取当天 23:59:59（闭区间含当天）
                let end = to.and_then(|d| {
                    d.and_hms_opt(23, 59, 59)
                        .and_then(|dt| dt.and_local_timezone(chrono::Local).earliest())
                        .map(|dt| dt.timestamp())
                });
                (start, end)
            }
        }
    }

    /// 时间戳是否落在范围内
    pub fn contains(&self, ts: i64) -> bool {
        let (from, to) = self.bounds();
        from.is_none_or(|f| ts >= f) && to.is_none_or(|t| ts <= t)
    }

    /// 工具按钮上显示的文字
    pub fn summary(&self) -> String {
        match self {
            DateFilter::None => crate::t!(DateLabel).to_string(),
            DateFilter::Quick { quick, .. } => quick.label().to_string(),
            DateFilter::Range { from, to } => match (from, to) {
                (Some(f), Some(t)) => format!("{f} ~ {t}"),
                (Some(f), None) => crate::tr!(DateFrom, f),
                (None, Some(t)) => crate::tr!(DateUntil, t),
                (None, None) => crate::t!(DateLabel).to_string(),
            },
        }
    }
}

/// 提交日志的全部筛选条件（用户 / 路径多选 + 日期）。
///
/// 分支筛选不再对已加载的 500 条记录做归属判断，而是由 `App` 直接从 Git 获取所选分支的历史
/// （见 `Git::log_for_refs`），因此这里不包含分支集合。
#[derive(Clone, Debug, Default)]
pub struct LogFilters {
    /// 选中的作者；空集表示不限
    pub authors: HashSet<String>,
    /// 选中的路径前缀（如 "src/app.rs" 或目录 "src"）；空集表示不限
    pub paths: HashSet<String>,
    /// 日期条件
    pub date: DateFilter,
}

impl LogFilters {
    /// 是否有任何筛选条件生效
    pub fn is_active(&self) -> bool {
        !self.authors.is_empty()
            || !self.paths.is_empty()
            || self.date.is_active()
    }

    /// 清空全部条件
    pub fn clear(&mut self) {
        self.authors.clear();
        self.paths.clear();
        self.date = DateFilter::None;
    }

    /// 单个提交是否满足全部筛选条件（用户 / 路径 / 日期）
    pub fn matches_commit(&self, c: &Commit) -> bool {
        if !self.authors.is_empty() && !self.authors.contains(&c.author) {
            return false;
        }
        if !self.paths.is_empty() {
            let hit = c
                .files
                .iter()
                .any(|f| self.paths.iter().any(|p| path_matches(f, p)));
            if !hit {
                return false;
            }
        }
        if !self.date.contains(c.timestamp) {
            return false;
        }
        true
    }

    /// 对全部提交应用筛选条件，返回可见提交在 `commits` 中的下标（保持原顺序）。
    pub fn apply(&self, commits: &[Commit]) -> Vec<usize> {
        commits
            .iter()
            .enumerate()
            .filter(|(_, c)| self.matches_commit(c))
            .map(|(i, _)| i)
            .collect()
    }
}

/// 路径前缀匹配：`src` 匹配 `src/app.rs`，`src/app` 也匹配 `src/app.rs`，
/// 但 `src/ap` 不匹配（避免把 `src/apple.rs` 误算进 `src/ap`）。
fn path_matches(file: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    if file == prefix {
        return true;
    }
    match file.strip_prefix(prefix) {
        Some(rest) => rest.starts_with('/'),
        None => false,
    }
}

/// 收集所有提交的作者（去重，按名称不区分大小写排序）
pub fn collect_authors(commits: &[Commit]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for c in commits {
        if seen.insert(c.author.clone()) {
            out.push(c.author.clone());
        }
    }
    out.sort_by_key(|a| a.to_lowercase());
    out
}

/// 从提交改动的文件路径中提取候选路径（文件自身及其所有父目录）：
/// `src/app.rs` 产生 `src` 与 `src/app.rs`，`Cargo.toml` 产生 `Cargo.toml`。
pub fn collect_paths(commits: &[Commit]) -> Vec<String> {
    let files: Vec<String> = commits.iter().flat_map(|c| c.files.iter().cloned()).collect();
    collect_paths_from_files(&files)
}

/// 与 `collect_paths` 相同，但输入是路径字符串列表（供从 Git 一次性取得的全量元数据使用）。
pub fn collect_paths_from_files(files: &[String]) -> Vec<String> {
    let mut set: HashSet<String> = HashSet::new();
    for f in files {
        collect_path_ancestors(f, &mut set);
    }
    let mut out: Vec<String> = set.into_iter().collect();
    out.sort();
    out
}

fn collect_path_ancestors(file: &str, set: &mut HashSet<String>) {
    let mut cur = file;
    set.insert(cur.to_string());
    while let Some(idx) = cur.rfind('/') {
        cur = &cur[..idx];
        if cur.is_empty() {
            break;
        }
        set.insert(cur.to_string());
    }
}

/// 提交日志搜索框的状态
#[derive(Clone, Debug, Default)]
pub struct LogSearch {
    /// 搜索框内容
    pub query: String,
    /// 正则匹配开关（.*）
    pub regex: bool,
    /// 区分大小写开关（Cc）
    pub case_sensitive: bool,
}

impl LogSearch {
    /// 是否没有有效搜索条件（空白查询视为无条件）
    pub fn is_empty(&self) -> bool {
        self.query.trim().is_empty()
    }

    /// 查询是否像哈希（至少 4 位十六进制）：只有这种查询才去匹配 hash 字段
    fn looks_like_hash(q: &str) -> bool {
        q.len() >= 4 && q.chars().all(|c| c.is_ascii_hexdigit())
    }

    /// 在候选下标范围内按当前搜索条件过滤，返回命中提交的下标（保持原顺序）。
    ///
    /// 正则表达式非法时返回 `Err(错误信息)`，调用方应保留候选列表并给出提示。
    pub fn filter_indices(
        &self,
        commits: &[Commit],
        candidates: &[usize],
    ) -> Result<Vec<usize>, String> {
        let q = self.query.trim();
        if q.is_empty() {
            return Ok(candidates.to_vec());
        }
        if self.regex {
            let re = RegexBuilder::new(q)
                .case_insensitive(!self.case_sensitive)
                .build()
                .map_err(|e| crate::tr!(InvalidRegex, e))?;
            return Ok(candidates
                .iter()
                .copied()
                .filter(|&i| {
                    let c = &commits[i];
                    re.is_match(&c.hash)
                        || re.is_match(&c.subject)
                        || re.is_match(&c.author)
                })
                .collect());
        }

        let needle = if self.case_sensitive {
            q.to_string()
        } else {
            q.to_lowercase()
        };
        let hash_query = Self::looks_like_hash(q);
        Ok(candidates
            .iter()
            .copied()
            .filter(|&i| {
                let c = &commits[i];
                let text_match = |s: &str| {
                    if self.case_sensitive {
                        s.contains(&needle)
                    } else {
                        s.to_lowercase().contains(&needle)
                    }
                };
                // git 哈希是小写：区分大小写时大写查询不应命中哈希
                let hash_match = hash_query
                    && if self.case_sensitive {
                        c.hash.starts_with(q)
                    } else {
                        c.hash.to_ascii_lowercase().starts_with(&needle)
                    };
                hash_match || text_match(&c.subject) || text_match(&c.author)
            })
            .collect())
    }

    /// 按当前条件过滤提交，保持原有顺序。
    ///
    /// 正则表达式非法时返回 `Err(错误信息)`，调用方应保留完整列表并给出提示。
    #[allow(dead_code)]
    pub fn filter<'a>(&self, commits: &'a [Commit]) -> Result<Vec<&'a Commit>, String> {
        let all: Vec<usize> = (0..commits.len()).collect();
        let idx = self.filter_indices(commits, &all)?;
        Ok(idx.into_iter().map(|i| &commits[i]).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(hash: &str, subject: &str, author: &str) -> Commit {
        Commit {
            hash: hash.to_string(),
            short: hash.chars().take(7).collect(),
            author: author.to_string(),
            timestamp: 0,
            subject: subject.to_string(),
            refs: Vec::new(),
            parents: Vec::new(),
            files: Vec::new(),
        }
    }

    fn sample() -> Vec<Commit> {
        vec![
            commit("01299d83cb0d224e", "feat(ui): 完善应用界面", "qiaqiao"),
            commit("4f000b59290345cb", "chore(deps): 引入 notify", "Alice"),
            commit("84bb82fe8a590472", "feat(ui): 新增主题模块", "bob"),
            commit("aaaa1111bbbb2222", "fix: 修复搜索", "qiaqiao"),
        ]
    }

    fn subjects(v: &[&Commit]) -> Vec<String> {
        v.iter().map(|c| c.subject.clone()).collect()
    }

    #[test]
    fn empty_query_returns_all() {
        let commits = sample();
        let s = LogSearch::default();
        assert!(s.is_empty());
        assert_eq!(s.filter(&commits).unwrap().len(), 4);
        let s = LogSearch { query: "  ".into(), ..Default::default() };
        assert_eq!(s.filter(&commits).unwrap().len(), 4);
    }

    #[test]
    fn text_is_case_insensitive_by_default() {
        let commits = sample();
        let s = LogSearch { query: "NOTIFY".into(), ..Default::default() };
        assert_eq!(subjects(&s.filter(&commits).unwrap()), vec!["chore(deps): 引入 notify"]);
    }

    #[test]
    fn case_sensitive_switch_works() {
        let commits = sample();
        let s = LogSearch {
            query: "notify".into(),
            case_sensitive: true,
            ..Default::default()
        };
        assert_eq!(s.filter(&commits).unwrap().len(), 1);
        let s = LogSearch { query: "Notify".into(), case_sensitive: true, ..Default::default() };
        assert!(s.filter(&commits).unwrap().is_empty());
    }

    #[test]
    fn text_matches_author_and_chinese() {
        let commits = sample();
        let s = LogSearch { query: "alice".into(), ..Default::default() };
        assert_eq!(subjects(&s.filter(&commits).unwrap()), vec!["chore(deps): 引入 notify"]);
        let s = LogSearch { query: "新增主题".into(), ..Default::default() };
        assert_eq!(subjects(&s.filter(&commits).unwrap()), vec!["feat(ui): 新增主题模块"]);
        // 作者名命中多个提交
        let s = LogSearch { query: "QIAQIAO".into(), ..Default::default() };
        assert_eq!(s.filter(&commits).unwrap().len(), 2);
    }

    #[test]
    fn hash_prefix_search() {
        let commits = sample();
        // 短哈希（7 位）和更长前缀都应命中
        for q in ["01299d8", "01299D8", "01299d83cb"] {
            let s = LogSearch { query: q.into(), ..Default::default() };
            assert_eq!(subjects(&s.filter(&commits).unwrap()), vec!["feat(ui): 完善应用界面"], "query={q}");
        }
        // 区分大小写时大写哈希不命中小写哈希
        let s = LogSearch { query: "01299D8".into(), case_sensitive: true, ..Default::default() };
        assert!(s.filter(&commits).unwrap().is_empty());
    }

    #[test]
    fn short_non_hash_query_does_not_match_hash() {
        let commits = sample();
        // "012" 只有 3 位，不按哈希处理；不应命中 01299d8 的提交
        let s = LogSearch { query: "012".into(), ..Default::default() };
        assert!(s.filter(&commits).unwrap().is_empty());
    }

    #[test]
    fn regex_mode_and_errors() {
        let commits = sample();
        let s = LogSearch { query: "^feat.*主题".into(), regex: true, ..Default::default() };
        assert_eq!(subjects(&s.filter(&commits).unwrap()), vec!["feat(ui): 新增主题模块"]);

        // 正则默认不区分大小写
        let s = LogSearch { query: "^FEAT".into(), regex: true, ..Default::default() };
        assert_eq!(s.filter(&commits).unwrap().len(), 2);
        // 开启区分大小写后不命中
        let s = LogSearch {
            query: "^FEAT".into(),
            regex: true,
            case_sensitive: true,
            ..Default::default()
        };
        assert!(s.filter(&commits).unwrap().is_empty());

        // 正则也能匹配哈希前缀
        let s = LogSearch { query: "^4f00".into(), regex: true, ..Default::default() };
        assert_eq!(subjects(&s.filter(&commits).unwrap()), vec!["chore(deps): 引入 notify"]);

        // 非法正则返回可读错误
        let s = LogSearch { query: "(".into(), regex: true, ..Default::default() };
        let err = s.filter(&commits).unwrap_err();
        assert!(err.contains("正则"), "{err}");
    }

    #[test]
    fn search_subset_recomputes_graph_order() {
        // 搜索过滤后应保持原顺序并只包含命中项
        let commits = sample();
        let s = LogSearch { query: "feat(ui)".into(), ..Default::default() };
        let got = s.filter(&commits).unwrap();
        assert_eq!(subjects(&got), vec!["feat(ui): 完善应用界面", "feat(ui): 新增主题模块"]);
    }

    fn dated(mut c: Commit, ts: i64, files: &[&str]) -> Commit {
        c.timestamp = ts;
        c.files = files.iter().map(|s| s.to_string()).collect();
        c
    }

    #[test]
    fn date_filter_quick_and_range() {
        use chrono::NaiveDate;
        let now = 2_000_000_000_i64;
        let day = 86_400_i64;

        // 快捷：过去 24 小时
        let f = DateFilter::Quick {
            quick: DateQuick::Last24Hours,
            from: now - 24 * 3600,
            to: now,
        };
        assert!(f.is_active());
        assert!(f.contains(now));
        assert!(f.contains(now - 23 * 3600));
        assert!(!f.contains(now - 25 * 3600));
        assert_eq!(f.summary(), "过去 24 小时");

        // 快捷：过去 7 天
        let f7 = DateFilter::Quick { quick: DateQuick::Last7Days, from: now - 7 * day, to: now };
        assert!(f7.contains(now - 6 * day));
        assert!(!f7.contains(now - 8 * day));

        // 自定义范围：只设起始日期
        let d_from = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let f = DateFilter::Range { from: Some(d_from), to: None };
        assert!(f.is_active());
        let (from, to) = f.bounds();
        assert!(from.is_some() && to.is_none());
        assert_eq!(f.summary(), "2026-01-01 起");

        // 自定义范围：只设结束日期
        let d_to = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
        let f = DateFilter::Range { from: None, to: Some(d_to) };
        assert!(f.is_active());
        assert_eq!(f.summary(), "截至 2026-12-31");

        // 空范围不生效
        let f = DateFilter::Range { from: None, to: None };
        assert!(!f.is_active());
        assert_eq!(f.summary(), "日期");
    }

    #[test]
    fn date_quick_bounds() {
        let now = 2_000_000_000_i64;
        let (from, to) = DateQuick::Last24Hours.bounds(now);
        assert_eq!(to, now);
        assert_eq!(from, now - 24 * 3600);
        let (from, to) = DateQuick::Last7Days.bounds(now);
        assert_eq!(to - from, 7 * 24 * 3600);
        let (from, _) = DateQuick::Today.bounds(now);
        assert!(from <= now);
        assert!(from > now - 2 * 24 * 3600, "today start={from}");
        assert_eq!(DateQuick::Last24Hours.label(), "过去 24 小时");
    }

    #[test]
    fn path_prefix_matching() {
        assert!(path_matches("src/app.rs", "src"));
        assert!(path_matches("src/app.rs", "src/app.rs"));
        assert!(path_matches("src/app.rs", ""));
        assert!(!path_matches("src/apple.rs", "src/ap"));
        assert!(!path_matches("src/apple.rs", "src/app"));
        assert!(path_matches("src", "src"));
    }

    #[test]
    fn filters_match_author_paths_date() {
        let commits = vec![
            dated(commit("a", "init", "alice"), 100, &["src/app.rs", "Cargo.toml"]),
            dated(commit("b", "ui", "bob"), 200, &["src/ui.rs"]),
            dated(commit("c", "docs", "alice"), 300, &["docs/开发规范.md"]),
        ];

        // 用户多选
        let mut f = LogFilters::default();
        f.authors.insert("alice".into());
        assert_eq!(f.apply(&commits), vec![0, 2]);
        f.authors.insert("bob".into());
        assert_eq!(f.apply(&commits), vec![0, 1, 2]);

        // 路径前缀：选目录 src 应命中 a、b，不命中 docs
        let mut f = LogFilters::default();
        f.paths.insert("src".into());
        assert_eq!(f.apply(&commits), vec![0, 1]);
        // 精确文件路径
        f.paths.clear();
        f.paths.insert("src/app.rs".into());
        assert_eq!(f.apply(&commits), vec![0]);

        // 日期范围：只保留 150..=250
        let mut f = LogFilters::default();
        f.date = DateFilter::Quick { quick: DateQuick::Last7Days, from: 150, to: 250 };
        assert_eq!(f.apply(&commits), vec![1]);

        // 多条件 AND
        let mut f = LogFilters::default();
        f.authors.insert("alice".into());
        f.paths.insert("src".into());
        f.date = DateFilter::Quick { quick: DateQuick::Last7Days, from: 50, to: 150 };
        assert_eq!(f.apply(&commits), vec![0]);
        assert!(f.is_active());
        f.clear();
        assert!(!f.is_active());
    }

    #[test]
    fn collect_authors_and_paths() {
        let commits = vec![
            dated(commit("a", "1", "bob"), 0, &["src/app.rs", "src/ui.rs"]),
            dated(commit("b", "2", "alice"), 0, &["Cargo.toml", "src/app.rs"]),
            dated(commit("c", "3", "bob"), 0, &["docs/a/b.md"]),
        ];
        assert_eq!(collect_authors(&commits), vec!["alice", "bob"]);
        let paths = collect_paths(&commits);
        assert!(paths.contains(&"src".to_string()));
        assert!(paths.contains(&"src/app.rs".to_string()));
        assert!(paths.contains(&"Cargo.toml".to_string()));
        assert!(paths.contains(&"docs/a".to_string()));
        assert!(!paths.contains(&"src/app".to_string()));
    }

}
