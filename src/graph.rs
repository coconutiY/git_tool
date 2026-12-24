use crate::git::Commit;
use std::collections::HashSet;

/// 一行里的一条连接线：目标泳道 + 颜色 + 是否虚线（父/子提交被筛选隐藏时用虚线表示）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphLink {
    /// 线在行边界处的泳道（incoming 为行顶泳道，outgoing 为行底泳道）
    pub lane: usize,
    /// 颜色编号（对应调色板下标）
    pub color: usize,
    /// 目标提交被筛选隐藏时为 true，绘制成虚线
    pub dashed: bool,
}

/// 一行提交在分支路线图中的渲染信息
#[derive(Clone, Debug)]
pub struct GraphRow {
    /// 本行提交节点所在泳道
    pub lane: usize,
    /// 节点颜色编号
    pub color: usize,
    /// 是否合并提交（多个父）
    pub merge: bool,
    /// 是否根提交（无父）
    pub root: bool,
    /// 节点上方是否有同泳道的竖线（该泳道从上一行延续到本节点）
    pub above: bool,
    /// 其他泳道在本行汇入本节点（从行顶斜连到节点中心）
    pub incoming: Vec<GraphLink>,
    /// 穿过本行的其他泳道（行顶到行底竖线）
    pub pass: Vec<GraphLink>,
    /// 从节点连向各父提交的线：lane == self.lane 时是从节点到行底的竖线，
    /// 否则是从节点斜连到行底对应泳道的斜线
    pub outgoing: Vec<GraphLink>,
    /// 本行涉及的泳道宽度（含空位，保证行与行之间竖线对齐）
    pub width: usize,
}

impl GraphRow {
    /// 本行所有线涉及的最大泳道下标（用于动态计算路线图列宽）
    pub fn max_lane(&self) -> usize {
        let mut m = self.lane;
        for l in self.incoming.iter().chain(self.pass.iter()).chain(self.outgoing.iter()) {
            m = m.max(l.lane);
        }
        m
    }
}

const MAX_LANES: usize = 24;

#[derive(Clone)]
struct Lane {
    /// 该泳道正在等待的父提交哈希
    target: String,
    color: usize,
    /// 目标提交不在可见集合内：线画成虚线
    dashed: bool,
}

/// 按提交列表（从新到旧、拓扑有序）计算路线图。
#[allow(dead_code)]
pub fn compute_graph(commits: &[Commit]) -> Vec<GraphRow> {
    let raw: Vec<(&str, &[String])> = commits
        .iter()
        .map(|c| (c.hash.as_str(), c.parents.as_slice()))
        .collect();
    compute_graph_raw(&raw)
}

/// 对过滤后的提交（引用列表）计算路线图，便于搜索/筛选时重算。
/// 父提交不在可见列表内时画虚线，且只有真实父子关系才会连接。
pub fn compute_graph_filtered(commits: &[&Commit]) -> Vec<GraphRow> {
    let raw: Vec<(&str, &[String])> = commits
        .iter()
        .map(|c| (c.hash.as_str(), c.parents.as_slice()))
        .collect();
    compute_graph_raw(&raw)
}

fn compute_graph_raw(commits: &[(&str, &[String])]) -> Vec<GraphRow> {
    let visible: HashSet<&str> = commits.iter().map(|(h, _)| *h).collect();
    let mut lanes: Vec<Option<Lane>> = Vec::new();
    let mut rows = Vec::with_capacity(commits.len());
    let mut next_color: usize = 0;

    for (hash, parents) in commits {
        // 行顶快照：当前所有活跃泳道（从上到下延续的线）
        let active_before: Vec<(usize, Lane)> = lanes
            .iter()
            .enumerate()
            .filter_map(|(j, l)| l.clone().map(|l| (j, l)))
            .collect();

        // 1) 已指向本提交的泳道：最左一条作为节点泳道，其余斜连汇入
        let targeting: Vec<usize> = active_before
            .iter()
            .filter(|(_, l)| l.target == *hash)
            .map(|(j, _)| *j)
            .collect();

        let (node_lane, node_color, above) = match targeting.first() {
            Some(&j) => {
                let l = lanes[j].as_ref().unwrap();
                (j, l.color, true)
            }
            None => {
                // 分支起点（tip）：复用最左空泳道，没有就新开（不超过上限）
                let color = pick_color(&lanes, &mut next_color);
                let j = match lanes.iter().position(|l| l.is_none()) {
                    Some(i) => i,
                    None => {
                        if lanes.len() < MAX_LANES {
                            lanes.push(None);
                            lanes.len() - 1
                        } else {
                            MAX_LANES - 1
                        }
                    }
                };
                (j, color, false)
            }
        };

        // 其他指向本提交的泳道：斜连汇入后释放
        let mut incoming = Vec::new();
        for &j in targeting.iter().skip(1) {
            if let Some(l) = lanes[j].take() {
                incoming.push(GraphLink {
                    lane: j,
                    color: l.color,
                    dashed: l.dashed,
                });
            }
        }

        // 2) 释放节点泳道，再给父提交分配泳道
        if node_lane < lanes.len() {
            lanes[node_lane] = None;
        }

        let mut outgoing = Vec::new();
        for (pi, p) in parents.iter().enumerate() {
            let dashed = !visible.contains(p.as_str());
            // 第一父提交优先沿用节点泳道（线条连续、颜色不变）；
            // 即使其他泳道也指向同一父提交，也先占住当前泳道，让它们在父提交行斜连汇合。
            if pi == 0 && node_lane < lanes.len() && lanes[node_lane].is_none() {
                lanes[node_lane] = Some(Lane {
                    target: p.clone(),
                    color: node_color,
                    dashed,
                });
                outgoing.push(GraphLink {
                    lane: node_lane,
                    color: node_color,
                    dashed,
                });
                continue;
            }
            // 已有泳道在等待这个父提交：斜连汇入该泳道即可
            if let Some(j) = lanes.iter().position(|l| {
                l.as_ref().is_some_and(|l| l.target == *p)
            }) {
                let l = lanes[j].as_ref().unwrap();
                outgoing.push(GraphLink {
                    lane: j,
                    color: l.color,
                    dashed: l.dashed,
                });
                continue;
            }
            let lane = if let Some(i) = lanes.iter().position(|l| l.is_none()) {
                i
            } else if lanes.len() < MAX_LANES {
                lanes.push(None);
                lanes.len() - 1
            } else {
                continue;
            };
            let color = pick_color(&lanes, &mut next_color);
            lanes[lane] = Some(Lane {
                target: p.clone(),
                color,
                dashed,
            });
            outgoing.push(GraphLink { lane, color, dashed });
        }

        // 3) 穿过本行的其他泳道：行顶活跃、不指向本提交（节点泳道除外）
        let pass: Vec<GraphLink> = active_before
            .iter()
            .filter(|(j, l)| *j != node_lane && l.target != *hash)
            .map(|(j, l)| GraphLink {
                lane: *j,
                color: l.color,
                dashed: l.dashed,
            })
            .collect();

        let mut row = GraphRow {
            lane: node_lane,
            color: node_color,
            merge: parents.len() > 1,
            root: parents.is_empty(),
            above,
            incoming,
            pass,
            outgoing,
            width: 0,
        };
        row.width = row.max_lane() + 1;
        rows.push(row);
    }

    rows
}

/// 选一个当前未被活跃泳道占用的颜色编号
fn pick_color(lanes: &[Option<Lane>], next: &mut usize) -> usize {
    let used: HashSet<usize> = lanes.iter().filter_map(|l| l.as_ref().map(|l| l.color)).collect();
    for k in 0..8 {
        let c = (*next + k) % 8;
        if !used.contains(&c) {
            *next = (c + 1) % 8;
            return c;
        }
    }
    let c = *next % 8;
    *next = (c + 1) % 8;
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(hash: &str, parents: &[&str]) -> Commit {
        Commit {
            hash: hash.into(),
            short: hash.into(),
            author: "a".into(),
            timestamp: 0,
            subject: "s".into(),
            refs: Vec::new(),
            parents: parents.iter().map(|s| s.to_string()).collect(),
            files: Vec::new(),
        }
    }

    #[test]
    fn linear_history_single_lane() {
        let commits = vec![mk("3", &["2"]), mk("2", &["1"]), mk("1", &[])];
        let rows = compute_graph(&commits);
        assert!(rows.iter().all(|r| r.lane == 0));
        assert_eq!(rows[0].outgoing.len(), 1);
        assert_eq!(rows[0].outgoing[0].lane, 0);
        assert!(rows[1].above);
        assert!(!rows[1].merge);
        assert!(rows[2].root);
        assert_eq!(rows[2].outgoing.len(), 0);
        // 全程只有一条路线，颜色连续
        assert!(rows.iter().all(|r| r.color == rows[0].color));
    }

    #[test]
    fn branch_and_merge_has_diagonal_links() {
        // M 合并 master1 与 F2；F2 父 F1；F1 父 R；master1 父 R
        let commits = vec![
            mk("M", &["master1", "F2"]),
            mk("F2", &["F1"]),
            mk("F1", &["R"]),
            mk("master1", &["R"]),
            mk("R", &[]),
        ];
        let rows = compute_graph(&commits);
        assert_eq!(rows[0].lane, 0);
        assert!(rows[0].merge);
        // 第二父 F2 分到另一泳道：节点到行底是斜线
        let second = rows[0].outgoing.iter().find(|l| l.lane != 0).expect("second parent lane");
        assert!(second.lane > 0);
        // F2、F1 在第二泳道
        assert_eq!(rows[1].lane, second.lane);
        assert_eq!(rows[2].lane, second.lane);
        // master1 回到节点泳道 0
        assert_eq!(rows[3].lane, 0);
        assert!(rows[3].above);
        // R 行：F1 的线（泳道 1）斜连汇入 R
        assert_eq!(rows[4].lane, 0);
        assert_eq!(rows[4].incoming.len(), 1);
        assert_eq!(rows[4].incoming[0].lane, second.lane);
        // F2 行：泳道 0 是等待 master1 的过路线
        assert!(rows[1].pass.iter().any(|l| l.lane == 0));
    }

    #[test]
    fn two_tips_get_separate_lanes_and_merge_at_root() {
        let commits = vec![mk("A", &["R"]), mk("B", &["R"]), mk("R", &[])];
        let rows = compute_graph(&commits);
        assert_eq!(rows[0].lane, 0);
        assert_eq!(rows[1].lane, 1);
        assert_eq!(rows[2].lane, 0);
        // B 的线斜连汇入 R
        assert_eq!(rows[2].incoming.len(), 1);
        assert_eq!(rows[2].incoming[0].lane, 1);
        // 两条分支颜色不同
        assert_ne!(rows[0].color, rows[1].color);
    }

    #[test]
    fn filtered_parent_drawn_as_dashed() {
        // 完整：A -> B -> C；过滤后只剩 A 与 C（B 被隐藏）
        let a = mk("A", &["B"]);
        let c = mk("C", &[]);
        let visible = vec![&a, &c];
        let rows = compute_graph_filtered(&visible);
        assert_eq!(rows.len(), 2);
        // A 的父 B 不在可见列表：虚线，且不连接到 C
        assert_eq!(rows[0].outgoing.len(), 1);
        assert!(rows[0].outgoing[0].dashed);
        // C 行没有从 A 来的线
        assert!(rows[1].incoming.is_empty());
        assert!(!rows[1].above);
    }
}
