//! Preserve the submitted order and relationships. Missing or contradictory
//! evidence may demote a claim, but proximity and display names alone can
//! never establish an author's continuation or ownership of a picture.
use super::*;
use std::collections::{HashMap, HashSet};

const MISSING_ORIGINAL: &str = "原博未收录，仅存转发语";
const UNVERIFIED_RELATION: &str = "帖子作者或关系未核对";
fn gap_for(id: &str) -> Block {
    Block {
        kind: "gap".into(),
        post_id: id.into(),
        text: if id.is_empty() {
            "缺少上文，帖子关系未核对".into()
        } else {
            format!("缺少上文 {id}，帖子关系未核对")
        },
        ..Default::default()
    }
}
fn report(gaps: &mut Vec<String>, label: &str) -> Result<()> {
    if !gaps.iter().any(|g| g == label) {
        if gaps.len() >= 100 {
            return Err(invalid("too many capture gaps"));
        }
        gaps.push(label.into());
    }
    Ok(())
}

/// An old reading copy must keep the indexes used by existing anchors. New
/// copies receive inline gap markers. Validating an older copy never splices
/// blocks into its layout, including when a missing parent had only a banner.
pub(super) fn prepare(input: &mut CaptureInput, new_copy: bool) -> Result<()> {
    let posts = input.blocks.iter().filter(|b| b.kind == "post");
    let count = posts.clone().count();
    if count == 0 && !matches!(input.platform.as_str(), "x" | "weibo") {
        return Ok(());
    }
    let mut originals = posts
        .clone()
        .filter(|b| b.relation == "original" && b.parent_id.is_empty());
    let original = originals.next();
    let has_original = original.is_some();
    let repost_only = !has_original && posts.clone().any(|b| b.relation == "repost");
    if new_copy
        && input.author.is_empty()
        && let Some(b) = original
        && originals.next().is_none()
    {
        input.author = b.author.clone();
    }
    let authors: HashMap<_, _> = posts
        .filter(|b| !b.post_id.is_empty())
        .map(|b| (b.post_id.clone(), b.author.clone()))
        .collect();
    if new_copy {
        // A template may have replaced the auto gap in place with its
        // newly supplied parent. Remove the corresponding banner too.
        input.gaps.retain(|label| {
            if label == MISSING_ORIGINAL && has_original {
                return false;
            }
            !label
                .strip_prefix("缺少上文 ")
                .and_then(|s| s.strip_suffix("，帖子关系未核对"))
                .is_some_and(|id| authors.contains_key(id))
        });
    }
    let mut main = HashSet::new();
    let mut original_missing = false;
    let mut out: Vec<Block> = Vec::with_capacity(input.blocks.len());
    for mut b in std::mem::take(&mut input.blocks) {
        if b.kind == "gap"
            && new_copy
            && ((authors.contains_key(&b.post_id) && b == gap_for(&b.post_id))
                || (has_original
                    && b == Block {
                        kind: "gap".into(),
                        text: MISSING_ORIGINAL.into(),
                        ..Default::default()
                    }))
        {
            // Only remove the exact generated marker. Free-text explanations
            // remain user data, even after a parent is supplied.
            continue;
        }
        if b.kind == "post" {
            let parent = authors.get(&b.parent_id);
            if new_copy && b.relation == "original" && !b.parent_id.is_empty() {
                // A post with an explicit parent cannot also establish a root.
                b.relation.clear();
            }
            // A reply or quotation supplied without its target is useful
            // but cannot stand in for the complete discussion. An older
            // copy can predate this explicit inline representation.
            let missing = parent.is_none()
                && (b.relation == "continuation"
                    || !b.parent_id.is_empty()
                    || (new_copy && matches!(b.relation.as_str(), "reply" | "quote" | "comment")));
            if missing && !new_copy && input.gaps.is_empty() {
                return Err(invalid("missing parent without gap"));
            }
            if missing && new_copy {
                original_missing |= b.relation == "repost";
                let marker = gap_for(&b.parent_id);
                report(&mut input.gaps, &marker.text)?;
                if let Some(existing) = out.last_mut().filter(|prior| {
                    prior.kind == "gap"
                        && (prior.post_id.is_empty() || prior.post_id == b.parent_id)
                }) {
                    existing.post_id = b.parent_id.clone();
                    if existing.text.trim().is_empty() {
                        existing.text = marker.text;
                    }
                } else {
                    out.push(marker);
                }
                if b.relation == "continuation" {
                    b.relation.clear();
                }
            }
            if new_copy && parent.is_some() && b.relation.is_empty() {
                report(&mut input.gaps, UNVERIFIED_RELATION)?;
            }
            if b.relation == "continuation"
                && (b.author.is_empty()
                    || parent != Some(&b.author)
                    || (new_copy && (!main.contains(&b.parent_id) || b.post_id.is_empty())))
            {
                if !new_copy {
                    return Err(invalid("unverified continuation"));
                }
                report(&mut input.gaps, UNVERIFIED_RELATION)?;
                b.relation = if parent.is_some() && !b.author.is_empty() {
                    "reply".into()
                } else {
                    String::new()
                };
            }
            // A later post can explicitly refer to A3 even when its own
            // parent A2 is missing. That does not prove a link from A1 to A3.
            if !b.post_id.is_empty()
                && (matches!(b.relation.as_str(), "original" | "continuation")
                    || (b.relation.is_empty()
                        && out.last().is_some_and(|prior| {
                            prior.kind == "gap" && prior.post_id == b.parent_id
                        })))
            {
                main.insert(b.post_id.clone());
            }
        } else if b.kind == "image" || (b.kind != "gap" && !b.post_id.is_empty()) {
            if new_copy && b.kind == "image" && (!b.parent_id.is_empty() || !b.relation.is_empty())
            {
                return Err(invalid(
                    "an image must identify its containing post with post_id",
                ));
            }
            if new_copy
                && count == 1
                && b.post_id.is_empty()
                && let Some((id, owner)) = authors.iter().next()
                && !owner.is_empty()
                && (b.author.is_empty() || b.author == *owner)
            {
                b.post_id = id.clone();
            }
            if let Some(owner) = authors.get(&b.post_id) {
                if !owner.is_empty() && !b.author.is_empty() && b.author != *owner {
                    return Err(invalid(
                        "post attribution conflict · 配图或段落作者与所属帖子不一致",
                    ));
                }
                if new_copy && b.author.is_empty() {
                    b.author = owner.clone();
                }
            } else if new_copy && (!b.post_id.is_empty() || count > 0) {
                report(
                    &mut input.gaps,
                    if b.kind == "image" {
                        "配图所属帖子未核对"
                    } else {
                        "段落所属帖子未核对"
                    },
                )?;
            }
        }
        out.push(b);
    }
    if new_copy
        && repost_only
        && !original_missing
        && !out
            .iter()
            .any(|b| b.kind == "gap" && b.text == MISSING_ORIGINAL)
    {
        let label = MISSING_ORIGINAL;
        report(&mut input.gaps, label)?;
        out.push(Block {
            kind: "gap".into(),
            text: label.into(),
            ..Default::default()
        });
    }
    input.blocks = out;
    Ok(())
}
