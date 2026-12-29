//! Keep flat flowchart clusters together when global ranking scatters their members.
//! This runs only on the alternate background render. Never rewrite Markdown.
use anyhow::{Result, ensure};
use mermaid_rs_renderer::{self as m, Graph, Layout, Node, NodeShape};
use std::collections::{HashMap, HashSet};

/// A wide empty band *inside* a group is different from a legitimately wide
/// row of siblings. Look at gaps between projected boxes, not the canvas ratio.
pub(super) fn scattered(layout: &Layout) -> bool {
    // Only flat groups have a unique owner per node. Leave nested diagrams
    // eligible for the existing direction/spacing alternatives.
    let mut seen = HashSet::new();
    if layout
        .subgraphs
        .iter()
        .flat_map(|g| &g.nodes)
        .any(|id| !seen.insert(id))
    {
        return false;
    }
    layout.subgraphs.iter().any(|group| {
        [true, false].into_iter().any(|x| {
            let spans = group
                .nodes
                .iter()
                .filter_map(|id| {
                    let n = layout.nodes.get(id).filter(|n| !n.hidden)?;
                    Some(if x {
                        (n.x, n.x + n.width)
                    } else {
                        (n.y, n.y + n.height)
                    })
                })
                .collect();
            gaps(spans).iter().any(|(lo, hi)| hi - lo > 120.)
        })
    })
}

fn gaps(mut spans: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut result = Vec::new();
    let mut spans = spans.into_iter();
    let Some((_, mut end)) = spans.next() else {
        return result;
    };
    for (a, b) in spans {
        if a > end {
            result.push((end, a));
        }
        end = end.max(b);
    }
    result
}

/// The renderer lays out a group locally when its ID has a hidden anchor.
/// Cross-group edges to individual children are not considered by its outer
/// ranker. Supply one unlabeled rank constraint per distinct pair of owners.
/// All original edges still route to their actual endpoints.
pub(super) fn compute(
    mut graph: Graph,
    theme: &m::Theme,
    cfg: &m::LayoutConfig,
    narrow: bool,
) -> Result<Layout> {
    if narrow {
        // Stack groups down the column. In a horizontal local layout,
        // independent siblings share a column rather than a long row.
        use m::Direction::*;
        if graph.subgraphs.iter().all(|s| s.direction.is_none()) {
            graph.direction = match graph.direction {
                LeftRight => TopDown,
                RightLeft => BottomTop,
                dir => dir,
            };
        }
        for sub in &mut graph.subgraphs {
            sub.direction.get_or_insert(LeftRight);
        }
    }
    let first = graph.node_order.values().max().copied().unwrap_or_default() + 1;
    let mut owners = HashMap::new();
    let mut ids = HashSet::new();
    for (idx, group) in graph.subgraphs.iter().enumerate() {
        let id = group.id.as_ref().unwrap_or(&group.label);
        ensure!(!id.is_empty() && ids.insert(id.clone()));
        for member in &group.nodes {
            ensure!(
                owners.insert(member.clone(), id.clone()).is_none(),
                "nested groups"
            );
        }
        graph.node_order.entry(id.clone()).or_insert(first + idx);
        graph.nodes.entry(id.clone()).or_insert_with(|| Node {
            id: id.clone(),
            label: group.label.clone(),
            shape: NodeShape::Rectangle,
            value: None,
            icon: None,
        });
    }
    ensure!(graph.nodes.len() <= 96 && ids.iter().all(|id| !owners.contains_key(id)));
    let original = graph.edges.len();
    let mut pairs: HashSet<_> = graph
        .edges
        .iter()
        .map(|e| (e.from.clone(), e.to.clone()))
        .collect();
    for i in 0..original {
        let e = &graph.edges[i];
        let from = owners.get(&e.from).unwrap_or(&e.from);
        let to = owners.get(&e.to).unwrap_or(&e.to);
        if from != to && pairs.insert((from.clone(), to.clone())) {
            ensure!(graph.edges.len() < 160);
            graph.edges.push(m::Edge {
                from: from.clone(),
                to: to.clone(),
                label: None,
                start_label: None,
                end_label: None,
                ..e.clone()
            });
        }
    }
    let mut layout = m::compute_layout(&graph, theme, cfg);
    ensure!(
        layout.edges.len() == graph.edges.len()
            && layout
                .edges
                .iter()
                .zip(&graph.edges)
                .all(|(a, b)| a.from == b.from && a.to == b.to)
    );
    layout.edges.truncate(original);
    for edge in &mut layout.edges {
        // Group ports can generate repeated trips along the same border.
        let mut path = Vec::new();
        for p in edge.points.drain(..) {
            while let [.., (x, y), (u, v)] = path.as_slice() {
                if !((*x == *u && *u == p.0) || (*y == *v && *v == p.1)) {
                    break;
                }
                path.pop();
            }
            if path.last() != Some(&p) {
                path.push(p);
            }
        }
        edge.points = path;
    }
    for x in [true, false] {
        compact_bands(&mut layout, x);
    }
    ensure!(m::layout::validate_layout_invariants(&layout).is_ok());
    ensure!(
        m::layout::flowchart_quality_metrics(&layout)
            .is_some_and(|q| q.hard_violation_count() == 0)
    );
    Ok(layout)
}

/// Collapse only strips containing no box or label. The same monotonic map
/// moves borders, ports, bends and label centers without scaling any glyphs.
fn compact_bands(layout: &mut Layout, x: bool) {
    let mut spans = Vec::new();
    let mut cover = |left: f32, top: f32, w: f32, h: f32| {
        spans.push(if x { (left, left + w) } else { (top, top + h) })
    };
    for n in layout.nodes.values().filter(|n| !n.hidden) {
        cover(n.x, n.y, n.width, n.height);
    }
    for g in &layout.subgraphs {
        cover(g.x, g.y, g.width, g.height);
    }
    for e in &layout.edges {
        for (label, anchor) in [
            (&e.label, e.label_anchor),
            (&e.start_label, e.start_label_anchor),
            (&e.end_label, e.end_label_anchor),
        ] {
            if let (Some(l), Some((a, b))) = (label, anchor) {
                cover(
                    a - l.width / 2. - 6.,
                    b - l.height / 2. - 6.,
                    l.width + 12.,
                    l.height + 12.,
                );
            }
        }
    }
    const CLEARANCE: f32 = 52.;
    let cuts: Vec<_> = gaps(spans)
        .into_iter()
        .filter(|(a, b)| b - a > CLEARANCE)
        .collect();
    if cuts.is_empty() {
        return;
    }
    let shift = |p: &mut f32| {
        let mut delta = 0.;
        for &(a, b) in &cuts {
            delta += (*p - a).clamp(0., b - a) * (1. - CLEARANCE / (b - a));
        }
        *p -= delta;
    };
    for n in layout.nodes.values_mut() {
        shift(if x { &mut n.x } else { &mut n.y });
    }
    for g in &mut layout.subgraphs {
        shift(if x { &mut g.x } else { &mut g.y });
    }
    for e in &mut layout.edges {
        for p in e
            .points
            .iter_mut()
            .chain(&mut e.label_anchor)
            .chain(&mut e.start_label_anchor)
            .chain(&mut e.end_label_anchor)
        {
            shift(if x { &mut p.0 } else { &mut p.1 });
        }
    }
    shift(if x {
        &mut layout.width
    } else {
        &mut layout.height
    });
}

#[cfg(test)]
pub(in crate::view::conversation::rich) const SAMPLE: &str = r#"flowchart TB
  U["Browser / Phone / Desktop"]
  subgraph APP["业务平台"]
    PC["Provider"]
    DB[("用户、号码、订单、计费")]
    PC --- DB
  end
  subgraph ROUTES["控制面"]
    LB["统一调度查询入口"]
    D1["Worker A"]
    D2["Worker B"]
    REG[("统一节点目录")]
    MON["节点状态管理"]
    LB --> D1
    LB --> D2
    REG --> D1
    REG --> D2
    MON --> D1
    MON --> D2
  end
  subgraph PEERS["执行面"]
    N1["Host 01<br/>网关 + 服务端"]
    N2["Host 02<br/>网关 + 服务端"]
    N3["Host 03<br/>网关 + 服务端"]
    NN["Host N<br/>网关 + 服务端"]
  end
  subgraph OPS["管理面"]
    MQ["消息队列"]
    O["Operations"]
    AI["Monitor"]
    AI --> O
  end
  U --> PC
  PC -->|服务查询| LB
  PC -->|按归属执行任务| PEERS
  PEERS -->|心跳| MQ
  MQ --> MON
  O -->|只读诊断| ROUTES"#;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mermaid_groups_keep_every_real_endpoint_and_shrink_sparse_members() {
        let g = m::parse_mermaid(SAMPLE).unwrap().graph;
        use super::super::{Arrangement::*, flow_layout};
        for theme in [m::Theme::modern(), m::Theme::dark()] {
            let layout = |mode| {
                flow_layout(
                    g.clone(),
                    &theme,
                    &mut m::RenderOptions::modern().layout,
                    mode,
                )
                .unwrap()
            };
            let before = layout(Original);
            assert!(scattered(&before));
            for mode in [Grouped, GroupedNarrow] {
                let l = layout(mode);
                assert_eq!(l.nodes.values().filter(|n| !n.hidden).count(), 15);
                assert_eq!(l.edges.len(), g.edges.len());
                for (edge, authored) in l.edges.iter().zip(&g.edges) {
                    assert_eq!((&edge.from, &edge.to), (&authored.from, &authored.to));
                    assert_eq!(edge.label.is_some(), authored.label.is_some());
                    assert_eq!(edge.arrow_end, authored.arrow_end);
                }
                let ops = l.subgraphs.iter().find(|s| s.label == "管理面").unwrap();
                assert!(ops.width < 500. && ops.height < 300., "{ops:?}");
                assert!(l.width * l.height < before.width * before.height * 0.6);
                assert!(!scattered(&l));
            }
        }
    }

    #[test]
    fn mermaid_empty_band_excludes_overlapping_or_adjacent_boxes() {
        assert_eq!(
            gaps(vec![(80., 100.), (0., 20.), (12., 40.), (40., 60.)]),
            [(60., 80.)]
        );
        assert!(gaps(vec![]).is_empty());
    }
}
