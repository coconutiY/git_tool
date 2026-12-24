use crate::git::Commit;

/// 一行提交在分支图中的渲染信息
#[derive(Clone, Debug)]
pub struct GraphRow {
    /// 本行提交所在的泳道
    pub lane: usize,
    /// 每列泳道的状态：Some(颜色编号) = 该列有活动分支线，None = 空白
    pub cells: Vec<Option<usize>>,
    /// 本行是否合并提交（有多个父）
    pub merge: bool,
}

const MAX_LANES: usize = 16;

/// 按提交列表（从新到旧）计算泳道图。
pub fn compute_graph(commits: &[Commit]) -> Vec<GraphRow> {
    let mut lanes: Vec<Option<String>> = Vec::new();
    let mut rows = Vec::with_capacity(commits.len());

    for c in commits {
        // 找已为本提交预留的泳道；多条泳道指向同一提交时只保留最左一条（它们在此汇合）
        let mut lane = None;
        for (j, l) in lanes.iter_mut().enumerate() {
            if l.as_deref() == Some(c.hash.as_str()) {
                if lane.is_none() {
                    lane = Some(j);
                } else {
                    *l = None;
                }
            }
        }
        let lane = match lane {
            Some(j) => j,
            None => {
                // 分支起点：塞进第一个空泳道，没有就新开
                match lanes.iter().position(|l| l.is_none()) {
                    Some(i) => {
                        lanes[i] = Some(c.hash.clone());
                        i
                    }
                    None => {
                        lanes.push(Some(c.hash.clone()));
                        lanes.len() - 1
                    }
                }
            }
        };

        // 本行各列状态
        let width = lanes.len().min(MAX_LANES);
        let cells: Vec<Option<usize>> = (0..width)
            .map(|j| {
                if j == lane {
                    Some(j)
                } else {
                    lanes[j].as_ref().map(|_| j).filter(|_| j < MAX_LANES)
                }
            })
            .collect();

        rows.push(GraphRow {
            lane,
            cells,
            merge: c.parents.len() > 1,
        });

        // 先释放当前泳道，再把父提交放进泳道
        lanes[lane] = None;
        for (pi, p) in c.parents.iter().enumerate() {
            if lanes.iter().any(|l| l.as_deref() == Some(p.as_str())) {
                continue; // 已有泳道指向该父提交，本行线条汇入即可
            }
            if pi == 0 {
                lanes[lane] = Some(p.clone()); // 第一父提交保持当前泳道，线条连续
            } else if let Some(i) = lanes.iter().position(|l| l.is_none()) {
                lanes[i] = Some(p.clone());
            } else if lanes.len() < MAX_LANES {
                lanes.push(Some(p.clone()));
            }
        }

        // 压缩：把空泳道去掉，后面的泳道左移，避免出现空洞
        lanes.retain(|l| l.is_some());
    }

    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(hash: &str, parents: &[&str]) -> Commit {
        Commit {
            hash: hash.into(),
            short: hash.into(),
            author: "a".into(),
            time: "t".into(),
            subject: "s".into(),
            refs: String::new(),
            parents: parents.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn linear_history_single_lane() {
        let commits = vec![mk("3", &["2"]), mk("2", &["1"]), mk("1", &[])];
        let rows = compute_graph(&commits);
        assert!(rows.iter().all(|r| r.lane == 0));
        assert!(rows.iter().all(|r| r.cells == vec![Some(0)]));
        assert!(!rows.iter().any(|r| r.merge));
    }

    #[test]
    fn branch_and_merge() {
        // M 合并 F2，F2 父 F1，F1 父 R；master1 父 R
        let commits = vec![
            mk("M", &["master1", "F2"]),
            mk("F2", &["F1"]),
            mk("F1", &["R"]),
            mk("master1", &["R"]),
            mk("R", &[]),
        ];
        let rows = compute_graph(&commits);
        // M 在 lane 0，F2/F1 在 lane 1，master1 回到 lane 0，R 在 lane 0
        assert_eq!(rows[0].lane, 0);
        assert!(rows[0].merge);
        assert_eq!(rows[1].lane, 1);
        assert_eq!(rows[2].lane, 1);
        assert_eq!(rows[3].lane, 0);
        assert_eq!(rows[4].lane, 0);
        // F2 行 lane0 仍有活动线（master1 还在等待）
        assert_eq!(rows[1].cells[0], Some(0));
        assert_eq!(rows[1].cells[1], Some(1));
        // master1 行 lane1 仍有活动线（F1 还在等待）
        assert_eq!(rows[3].cells[1], Some(1));
        // R 行两条线汇合后只有 lane0
        assert_eq!(rows[4].cells, vec![Some(0)]);
    }

    #[test]
    fn two_tips_get_separate_lanes() {
        let commits = vec![mk("A", &["R"]), mk("B", &["R"]), mk("R", &[])];
        let rows = compute_graph(&commits);
        assert_eq!(rows[0].lane, 0);
        assert_eq!(rows[1].lane, 1);
        assert_eq!(rows[2].lane, 0);
        // R 行只剩汇合后的一条泳道
        assert_eq!(rows[2].cells, vec![Some(0)]);
    }
}
