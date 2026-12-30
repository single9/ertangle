//! Layout of the Sessions sidebar rows: the tree lines of spawned workers and the blank rows
//! between trees. [`App::sidebar_rows`] is the one list of rows that drawing, the mouse and the
//! keyboard all index into.

use std::collections::HashMap;

use crate::app::SidebarRow;
use crate::remote_tree::Row;

/// Deepest level that still indents further.
const MAX_DRAWN_DEPTH: usize = 3;

/// Columns of one tree level.
pub(crate) const TREE_STEP: usize = 3;

/// Where a session sits in the tree of the rows that are shown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TreeNode {
    /// Levels below the top of its tree, capped.
    pub(crate) depth: usize,
    /// Lines drawn before the row, [`TREE_STEP`] columns per level.
    pub(crate) prefix: String,
    /// Session index of the top of its tree (its own for a top-level row).
    pub(crate) root: usize,
}

/// The tree position of every session, indexed like `App::visible_sessions`. `parents` holds the
/// parent of each. A parent only counts when it is shown in the same block of rows (the live
/// list, the ended list or one project group), so that no line leads to an absent row.
pub(crate) fn tree_nodes(
    rows: &[SidebarRow],
    sessions: &[Row],
    parents: &[Option<Row>],
) -> Vec<TreeNode> {
    let mut nodes: Vec<TreeNode> = (0..sessions.len())
        .map(|root| TreeNode {
            root,
            ..TreeNode::default()
        })
        .collect();
    let blocks = rows.split(|r| matches!(r, SidebarRow::LogicalProject(_) | SidebarRow::EndedFold));
    for block in blocks {
        let shown: Vec<usize> = block
            .iter()
            .filter_map(|r| match r {
                SidebarRow::Session(i) => Some(*i),
                _ => None,
            })
            .collect();
        place_block(&shown, sessions, parents, &mut nodes);
    }
    nodes
}

/// Fill in the nodes of one block, whose rows are `shown` (session indices, in screen order).
fn place_block(shown: &[usize], sessions: &[Row], parents: &[Option<Row>], nodes: &mut [TreeNode]) {
    let index: HashMap<&Row, usize> = shown
        .iter()
        .filter_map(|&i| sessions.get(i).map(|row| (row, i)))
        .collect();
    let parent_of = |i: usize| {
        parents
            .get(i)
            .and_then(Option::as_ref)
            .and_then(|p| index.get(p).copied())
    };
    let mut depths = Vec::with_capacity(shown.len());
    for &i in shown {
        // Bounded by the number of rows, so a cycle of parents cannot loop.
        let chain: Vec<usize> = std::iter::successors(parent_of(i), |&p| parent_of(p))
            .take(shown.len())
            .collect();
        let depth = chain.len().min(MAX_DRAWN_DEPTH);
        depths.push(depth);
        if let Some(node) = nodes.get_mut(i) {
            node.depth = depth;
            node.root = chain.last().copied().unwrap_or(i);
        }
    }
    for (pos, &i) in shown.iter().enumerate() {
        let depth = depths.get(pos).copied().unwrap_or(0);
        let later = depths.get(pos.saturating_add(1)..).unwrap_or_default();
        // Whether another row hangs off the same vertical line at `level` further down.
        let continues = |level: usize| later.iter().find(|&&d| d <= level) == Some(&level);
        let mut prefix = String::new();
        for level in 1..depth {
            prefix.push_str(if continues(level) { "│  " } else { "   " });
        }
        if depth > 0 {
            prefix.push_str(if continues(depth) {
                "├─ "
            } else {
                "└─ "
            });
        }
        if let Some(node) = nodes.get_mut(i) {
            node.prefix = prefix;
        }
    }
}

/// `rows` with a blank row between neighbouring top-level trees when either has children, and
/// one before the ended fold. Returns `rows` unchanged when the result would be taller than
/// `height`.
pub(crate) fn space_out(
    rows: Vec<SidebarRow>,
    nodes: &[TreeNode],
    height: usize,
) -> Vec<SidebarRow> {
    let has_children = |root: usize| {
        nodes
            .iter()
            .enumerate()
            .any(|(i, n)| n.root == root && i != root)
    };
    let top_of_tree = |row: &SidebarRow| match row {
        SidebarRow::Session(i) if nodes.get(*i).is_some_and(|n| n.depth == 0) => Some(*i),
        _ => None,
    };
    let mut out: Vec<SidebarRow> = Vec::with_capacity(rows.len());
    // Whether the tree above the current row has children; `None` before the first tree.
    let mut above: Option<bool> = None;
    for (pos, row) in rows.iter().enumerate() {
        let after_session = matches!(out.last(), Some(SidebarRow::Session(_)));
        let gap = match row {
            SidebarRow::EndedFold => !out.is_empty(),
            SidebarRow::LogicalProject(_) => {
                let below = rows
                    .get(pos.saturating_add(1))
                    .and_then(top_of_tree)
                    .is_some_and(has_children);
                !out.is_empty() && (above == Some(true) || below)
            }
            _ => top_of_tree(row)
                .is_some_and(|i| after_session && above.is_some_and(|a| a || has_children(i))),
        };
        if gap {
            out.push(SidebarRow::Blank);
        }
        match row {
            SidebarRow::LogicalProject(_) | SidebarRow::EndedFold => above = None,
            _ => {
                if let Some(i) = top_of_tree(row) {
                    above = Some(has_children(i));
                }
            }
        }
        out.push(row.clone());
    }
    if out.len() <= height {
        out
    } else {
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str) -> Row {
        ("local".to_string(), id.into())
    }

    /// Sessions given as `(id, parent id)` in screen order.
    fn layout(list: &[(&str, &str)]) -> (Vec<SidebarRow>, Vec<TreeNode>) {
        let sessions: Vec<Row> = list.iter().map(|(id, _)| row(id)).collect();
        let parents: Vec<Option<Row>> = list
            .iter()
            .map(|(_, p)| (!p.is_empty()).then(|| row(p)))
            .collect();
        let rows: Vec<SidebarRow> = (0..list.len()).map(SidebarRow::Session).collect();
        let nodes = tree_nodes(&rows, &sessions, &parents);
        (rows, nodes)
    }

    fn prefixes(nodes: &[TreeNode]) -> Vec<&str> {
        nodes.iter().map(|n| n.prefix.as_str()).collect()
    }

    #[test]
    fn the_last_child_closes_the_line_and_nested_levels_continue_it() {
        let (_, nodes) = layout(&[("a", ""), ("b", "a"), ("c", "b"), ("d", "a"), ("e", "")]);
        assert_eq!(prefixes(&nodes), ["", "├─ ", "│  └─ ", "└─ ", ""]);
    }

    #[test]
    fn depth_is_capped() {
        let (_, nodes) = layout(&[("a", ""), ("b", "a"), ("c", "b"), ("d", "c"), ("e", "d")]);
        assert_eq!(nodes.iter().map(|n| n.depth).max(), Some(3));
        assert!(nodes.last().is_some_and(|n| !n.prefix.is_empty()));
    }

    #[test]
    fn a_parent_outside_the_block_gets_no_line() {
        let sessions = [row("a"), row("b"), row("c")];
        let parents = [None, Some(row("a")), Some(row("a"))];
        // `c` is listed under the ended fold, its parent above it.
        let rows = [
            SidebarRow::Session(0),
            SidebarRow::Session(1),
            SidebarRow::EndedFold,
            SidebarRow::Session(2),
        ];
        let nodes = tree_nodes(&rows, &sessions, &parents);
        assert_eq!(prefixes(&nodes), ["", "└─ ", ""]);
    }

    #[test]
    fn blank_rows_surround_trees_with_children_only_while_the_list_fits() {
        let (rows, nodes) = layout(&[("a", ""), ("b", "a"), ("c", ""), ("d", "")]);
        let spaced = space_out(rows.clone(), &nodes, 10);
        assert_eq!(
            spaced,
            [
                SidebarRow::Session(0),
                SidebarRow::Session(1),
                SidebarRow::Blank,
                SidebarRow::Session(2),
                SidebarRow::Session(3),
            ]
        );
        assert_eq!(space_out(rows.clone(), &nodes, 4), rows);
    }
}
