use serde::{Deserialize, Serialize};
use thiserror::Error;

const MIN_SPLIT_RATIO: f32 = 0.1;
const MAX_SPLIT_RATIO: f32 = 0.9;
const DEFAULT_SPLIT_RATIO: f32 = 0.5;

/// Orientation of a binary split container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDirection {
    /// Left / right split.
    Vertical,
    /// Top / bottom split.
    Horizontal,
}

/// Recursive binary split-tree representing active panes inside a session tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LayoutNode {
    Leaf {
        pane_id: String,
    },
    Split {
        direction: SplitDirection,
        ratio: f32,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
}

impl LayoutNode {
    /// Create a single-pane leaf node.
    pub fn leaf(pane_id: impl Into<String>) -> Self {
        Self::Leaf {
            pane_id: pane_id.into(),
        }
    }
}

/// Descriptor for reinserting a previously closed pane back into a layout tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneInsertion {
    pub pane_id: String,
    pub parent_pane_id: Option<String>,
    pub direction: SplitDirection,
    pub ratio: f32,
}

impl PaneInsertion {
    /// Insert this pane next to its original parent if still open, or fall back to `fallback_focus_pane_id`.
    pub fn apply(&self, node: &LayoutNode, fallback_focus_pane_id: &str) -> LayoutNode {
        reinsert_pane(
            node,
            self.pane_id.clone(),
            self.parent_pane_id.as_deref(),
            fallback_focus_pane_id,
            self.direction,
            self.ratio,
        )
    }
}

/// Errors returned by layout tree mutations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LayoutError {
    #[error("pane `{0}` not found in layout")]
    PaneNotFound(String),
    #[error("pane `{0}` already exists in layout")]
    DuplicatePaneId(String),
    #[error("split node separating `{first}` and `{second}` not found in layout")]
    SplitNotFound { first: String, second: String },
}

/// Split `target_pane_id` into `Split { first: target, second: new_pane_id }`, clamping `ratio` to `[0.1, 0.9]`.
pub fn split_pane(
    node: &LayoutNode,
    target_pane_id: &str,
    new_pane_id: impl Into<String>,
    direction: SplitDirection,
    ratio: f32,
) -> Result<LayoutNode, LayoutError> {
    let new_pane_id = new_pane_id.into();
    if contains_pane(node, &new_pane_id) {
        return Err(LayoutError::DuplicatePaneId(new_pane_id));
    }
    split_pane_inner(
        node,
        target_pane_id,
        &new_pane_id,
        direction,
        clamp_ratio(ratio),
    )
}

/// Remove `target_pane_id` and collapse its parent split to the surviving sibling.
/// Returns `Ok(None)` when the last remaining pane is removed.
pub fn remove_pane(
    node: &LayoutNode,
    target_pane_id: &str,
) -> Result<Option<LayoutNode>, LayoutError> {
    match node {
        LayoutNode::Leaf { pane_id } => {
            if pane_id == target_pane_id {
                Ok(None)
            } else {
                Err(LayoutError::PaneNotFound(target_pane_id.to_string()))
            }
        }
        LayoutNode::Split {
            direction,
            ratio,
            first,
            second,
        } => {
            if contains_pane(first, target_pane_id) {
                match remove_pane(first, target_pane_id)? {
                    None => Ok(Some((**second).clone())),
                    Some(new_first) => Ok(Some(LayoutNode::Split {
                        direction: *direction,
                        ratio: *ratio,
                        first: Box::new(new_first),
                        second: second.clone(),
                    })),
                }
            } else if contains_pane(second, target_pane_id) {
                match remove_pane(second, target_pane_id)? {
                    None => Ok(Some((**first).clone())),
                    Some(new_second) => Ok(Some(LayoutNode::Split {
                        direction: *direction,
                        ratio: *ratio,
                        first: first.clone(),
                        second: Box::new(new_second),
                    })),
                }
            } else {
                Err(LayoutError::PaneNotFound(target_pane_id.to_string()))
            }
        }
    }
}

/// Reinsert a closed pane next to `parent_pane_id` if present, falling back to `fallback_focus_pane_id`.
pub fn reinsert_pane(
    node: &LayoutNode,
    new_pane_id: impl Into<String>,
    parent_pane_id: Option<&str>,
    fallback_focus_pane_id: &str,
    direction: SplitDirection,
    ratio: f32,
) -> LayoutNode {
    let new_pane_id = new_pane_id.into();
    let ratio = clamp_ratio(ratio);

    if contains_pane(node, &new_pane_id) {
        return node.clone();
    }

    if let Some(parent_id) = parent_pane_id {
        if let Ok(updated) = split_pane_inner(node, parent_id, &new_pane_id, direction, ratio) {
            return updated;
        }
    }

    if let Ok(updated) =
        split_pane_inner(node, fallback_focus_pane_id, &new_pane_id, direction, ratio)
    {
        return updated;
    }

    // Defensive fallback if neither parent nor fallback pane exists in `node`.
    LayoutNode::Split {
        direction,
        ratio,
        first: Box::new(node.clone()),
        second: Box::new(LayoutNode::leaf(new_pane_id)),
    }
}

/// Update the ratio of the split node containing `first_pane` in its `first` subtree and `second_pane`
/// in its `second` subtree, clamping the ratio to `[0.1, 0.9]`.
pub fn resize_split(
    node: &LayoutNode,
    first_pane: &str,
    second_pane: &str,
    ratio: f32,
) -> Result<LayoutNode, LayoutError> {
    let clamped = clamp_ratio(ratio);
    match node {
        LayoutNode::Leaf { .. } => Err(LayoutError::SplitNotFound {
            first: first_pane.to_string(),
            second: second_pane.to_string(),
        }),
        LayoutNode::Split {
            direction,
            ratio: current_ratio,
            first,
            second,
        } => {
            if contains_pane(first, first_pane) && contains_pane(second, second_pane) {
                Ok(LayoutNode::Split {
                    direction: *direction,
                    ratio: clamped,
                    first: first.clone(),
                    second: second.clone(),
                })
            } else if contains_pane(first, first_pane) && contains_pane(first, second_pane) {
                Ok(LayoutNode::Split {
                    direction: *direction,
                    ratio: *current_ratio,
                    first: Box::new(resize_split(first, first_pane, second_pane, clamped)?),
                    second: second.clone(),
                })
            } else if contains_pane(second, first_pane) && contains_pane(second, second_pane) {
                Ok(LayoutNode::Split {
                    direction: *direction,
                    ratio: *current_ratio,
                    first: first.clone(),
                    second: Box::new(resize_split(second, first_pane, second_pane, clamped)?),
                })
            } else {
                Err(LayoutError::SplitNotFound {
                    first: first_pane.to_string(),
                    second: second_pane.to_string(),
                })
            }
        }
    }
}

/// Return all active leaf pane IDs in left-to-right / top-to-bottom depth-first order.
pub fn active_pane_ids(node: &LayoutNode) -> Vec<String> {
    let mut ids = Vec::new();
    collect_pane_ids(node, &mut ids);
    ids
}

fn split_pane_inner(
    node: &LayoutNode,
    target_pane_id: &str,
    new_pane_id: &str,
    direction: SplitDirection,
    ratio: f32,
) -> Result<LayoutNode, LayoutError> {
    match node {
        LayoutNode::Leaf { pane_id } => {
            if pane_id == target_pane_id {
                Ok(LayoutNode::Split {
                    direction,
                    ratio,
                    first: Box::new(LayoutNode::leaf(pane_id.clone())),
                    second: Box::new(LayoutNode::leaf(new_pane_id)),
                })
            } else {
                Err(LayoutError::PaneNotFound(target_pane_id.to_string()))
            }
        }
        LayoutNode::Split {
            direction: dir,
            ratio: existing_ratio,
            first,
            second,
        } => {
            if contains_pane(first, target_pane_id) {
                Ok(LayoutNode::Split {
                    direction: *dir,
                    ratio: *existing_ratio,
                    first: Box::new(split_pane_inner(
                        first,
                        target_pane_id,
                        new_pane_id,
                        direction,
                        ratio,
                    )?),
                    second: second.clone(),
                })
            } else if contains_pane(second, target_pane_id) {
                Ok(LayoutNode::Split {
                    direction: *dir,
                    ratio: *existing_ratio,
                    first: first.clone(),
                    second: Box::new(split_pane_inner(
                        second,
                        target_pane_id,
                        new_pane_id,
                        direction,
                        ratio,
                    )?),
                })
            } else {
                Err(LayoutError::PaneNotFound(target_pane_id.to_string()))
            }
        }
    }
}

fn contains_pane(node: &LayoutNode, target_pane_id: &str) -> bool {
    match node {
        LayoutNode::Leaf { pane_id } => pane_id == target_pane_id,
        LayoutNode::Split { first, second, .. } => {
            contains_pane(first, target_pane_id) || contains_pane(second, target_pane_id)
        }
    }
}

fn collect_pane_ids(node: &LayoutNode, out: &mut Vec<String>) {
    match node {
        LayoutNode::Leaf { pane_id } => out.push(pane_id.clone()),
        LayoutNode::Split { first, second, .. } => {
            collect_pane_ids(first, out);
            collect_pane_ids(second, out);
        }
    }
}

fn clamp_ratio(ratio: f32) -> f32 {
    if ratio.is_nan() {
        DEFAULT_SPLIT_RATIO
    } else {
        ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)
    }
}
