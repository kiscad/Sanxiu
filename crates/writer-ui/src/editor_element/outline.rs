use super::*;
use crate::{
    editor_session::outline::Placement,
    outline::{Outline, Row, Task},
};

/// A child starts at the edge of its parent's 12 px rail hitbox.
/// Keep the full 24 px bullet target and the source indentation intact.
pub(super) const INDENT: f32 = 18.;

pub(super) struct OutlineDrag {
    origin: gpui_kit::Point<Pixels>,
    index: usize,
    sheet: SheetId,
    rev: Revision,
    moved: bool,
    target: Option<(usize, Placement)>,
}

impl EditorView {
    /// A rail folds one generation below its bullet. Track the folds it
    /// introduced separately so a second click preserves manual/nested folds.
    fn toggle_rail(&mut self, parent: usize, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.session.read(cx);
        let Some(cache) = self.cached_analysis.as_ref() else {
            return;
        };
        if s.child_active()
            || s.ime_state.is_some()
            || s.snapshot.rev != cache.rev
            || s.snapshot.id != cache.sheet_id
        {
            return;
        }
        window.focus(&s.focus_handle.clone(), cx);
        self.dragging_selection = false;
        let s = self.session.read(cx);
        let tree = Outline::new(&s.snapshot.text_string(), &s.snapshot.objects);
        let Some(root) = tree.row(parent) else { return };
        let Some(&owner_id) = s.block_ids.get(parent) else {
            return;
        };
        let mut branches = Vec::new();
        let mut i = tree.after_text(parent);
        while let Some(child) = tree.row(i).filter(|r| r.depth > root.depth) {
            let end = tree.after_branch(i);
            if tree.has_children(i)
                && let Some(&id) = s.block_ids.get(i)
            {
                branches.push((child, end, id));
            }
            i = end;
        }
        let restore = branches
            .iter()
            .any(|(_, _, id)| self.rail_folds.get(id) == Some(&owner_id));
        let expand = branches
            .iter()
            .all(|(_, _, id)| self.folded_keys.contains(id));
        let selection = s.selection.ordered_usize();
        let mut retreat = None;
        for (child, end, id) in branches {
            if restore {
                if self.rail_folds.get(&id) == Some(&owner_id) {
                    self.toggle_heading_fold(child.owner);
                }
            } else if expand {
                // All children were collapsed individually. Reveal them as a group.
                self.toggle_heading_fold(child.owner);
            } else if !self.folded_headings.contains(&child.owner) {
                let first = tree.after_text(child.owner);
                if selection.end >= tree.row(first).unwrap().start
                    && selection.start <= tree.row(end - 1).unwrap().end
                    && (retreat.is_none() || s.selection.head >= s.selection.anchor)
                {
                    retreat = Some(child.end);
                }
                self.toggle_heading_fold(child.owner);
                self.rail_folds.insert(id, owner_id);
            }
        }
        if let Some(pos) = retreat {
            self.session.update(cx, |s, cx| {
                s.set_selection(Selection::caret(ByteOffset(pos)));
                cx.notify();
            });
        }
        cx.notify();
    }

    fn toggle_branch(&mut self, index: usize, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        if session.child_active() || session.ime_state.is_some() {
            return;
        }
        let src = session.snapshot.text_string();
        let outline = Outline::new(&src, &session.snapshot.objects);
        let Some(row) = outline.row(index) else {
            return;
        };
        let child = outline.after_text(index);
        let end = outline.after_branch(index);
        let selection = session.selection.ordered_usize();
        let retreat = outline
            .row(child)
            .is_some_and(|first| selection.end >= first.start)
            && outline
                .row(end - 1)
                .is_some_and(|last| selection.start <= last.end);
        if !outline.has_children(index) || (retreat && !self.folded_headings.contains(&index)) {
            self.session.update(cx, |s, cx| {
                s.set_selection(Selection::caret(ByteOffset(row.end)));
                cx.notify();
            });
        }
        if outline.has_children(index) {
            self.toggle_heading_fold(index);
        }
        cx.notify();
    }

    pub(super) fn outline_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let (ctrl, alt, shift) = (mods.control, mods.alt, mods.shift);
        if self.outline_drag.is_some() && key == "escape" {
            self.outline_drag = None;
            cx.notify();
            return true;
        }
        if key == "escape" {
            let s = self.session.read(cx);
            let src = s.snapshot.text_string();
            let model = Outline::new(&src, &s.snapshot.objects);
            if let Some((first, last)) = model.whole_branches(&src, s.selection) {
                let root = if s.selection.head > s.selection.anchor {
                    first
                } else {
                    last
                };
                let p = ByteOffset(model.row(root).unwrap().body);
                self.session.update(cx, |s, cx| {
                    s.set_selection(Selection::caret(p));
                    cx.notify();
                });
                return true;
            }
            return false;
        }
        if !matches!(
            key,
            "up" | "down" | "enter" | "left" | "right" | "backspace" | "delete"
        ) {
            return false;
        }
        let session = self.session.read(cx);
        if !self.folded_headings.is_empty()
            && (session.selection.is_collapsed() || shift)
            && (matches!(key, "left" | "right" | "backspace" | "delete")
                || (shift && !ctrl && matches!(key, "up" | "down")))
            && !alt
        {
            let projection = session.projection();
            let (i, offset) = projection.source_to_display(session.selection.head);
            let forward = matches!(key, "right" | "delete" | "down");
            let block = &projection.blocks[i];
            let edge = if matches!(key, "up" | "down") {
                true
            } else if forward {
                offset == block.display_text.len()
            } else {
                offset == 0
            };
            if edge && let Some(cache) = &self.cached_analysis {
                let (visible, hidden) = visibility(
                    &cache.parsed.blocks,
                    &self.folded_headings,
                    Some(&projection.outline),
                );
                let adjacent = if forward {
                    i.checked_add(1)
                } else {
                    i.checked_sub(1)
                };
                if let Some(j) = adjacent.filter(|&j| visible.get(j) == Some(&false)) {
                    let destructive = matches!(key, "backspace" | "delete");
                    let destination = if destructive || shift {
                        // Reveal a hidden branch before joining or extending a selection.
                        if let Some(&parent) = hidden.keys().filter(|&&k| k < j).max() {
                            self.toggle_heading_fold(parent);
                            cx.notify();
                        }
                        (!destructive).then_some(j)
                    } else if forward {
                        (i + 1..visible.len()).find(|&j| visible[j])
                    } else {
                        (0..i).rev().find(|&j| visible[j])
                    };
                    if let Some(j) = destination {
                        let p = projection.display_to_source(
                            j,
                            if forward {
                                0
                            } else {
                                projection.blocks[j].display_text.len()
                            },
                        );
                        self.session.update(cx, |s, cx| {
                            s.set_selection(if shift {
                                Selection::range(s.selection.anchor, p)
                            } else {
                                Selection::caret(p)
                            });
                            cx.notify();
                        });
                    }
                    return true;
                }
            }
        }
        if !(key == "enter" || matches!(key, "up" | "down") && (ctrl || alt)) {
            return false;
        }
        let src = session.snapshot.text_string();
        let model = Outline::new(&src, &session.snapshot.objects);
        let Some(line) = model.at(&src, session.selection.head.0) else {
            return false;
        };
        let idx = line.owner;
        let folded = self.folded_headings.contains(&idx);
        match (key, ctrl, alt, shift) {
            ("up" | "down", true, false, false) => {
                let index = if model.has_children(idx) {
                    Some(idx)
                } else if key == "up" {
                    (0..idx)
                        .rev()
                        .map_while(|i| model.row(i))
                        .find(|r| r.indent < line.indent)
                        .map(|r| r.owner)
                } else {
                    None
                };
                if let Some(index) = index
                    && (key == "down") == self.folded_headings.contains(&index)
                {
                    self.toggle_branch(index, cx);
                }
            }
            ("up" | "down", false, true, false) => self.session.update(cx, |s, cx| {
                if s.select_branches(&model, &src, key == "down") {
                    cx.notify();
                }
            }),
            ("up" | "down", false, true, true) => self.session.update(cx, |s, cx| {
                if s.move_sibling(key == "down") {
                    cx.notify();
                }
            }),
            ("enter", true, false, false) => self.session.update(cx, |s, cx| {
                if s.outline_task(None) {
                    cx.notify();
                }
            }),
            ("enter", false, false, _) if shift || folded => {
                return self.session.update(cx, |s, cx| {
                    let result = s.outline_enter(shift, folded);
                    if result == Some(true) {
                        cx.notify();
                    }
                    result.is_some()
                });
            }
            _ => return false,
        }
        true
    }

    pub(super) fn track_outline_drag(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(drag) = &mut self.outline_drag else {
            return false;
        };
        let s = self.session.read(cx);
        if event.pressed_button != Some(MouseButton::Left)
            || s.snapshot.id != drag.sheet
            || s.snapshot.rev != drag.rev
        {
            self.outline_drag = None;
            cx.notify();
            return true;
        }
        let pos = event.position;
        if !drag.moved && (pos.x - drag.origin.x).abs() + (pos.y - drag.origin.y).abs() < px(5.) {
            return true;
        }
        drag.moved = true;
        let projection = s.projection();
        let tree = &projection.outline;
        let target = EditorSession::hit_in_projection(&projection, &s.hit_map.leaves, pos)
            .and_then(|(offset, _)| {
                let i = projection.source_to_display(offset).0;
                let row = tree.row(i)?;
                if (drag.index..tree.after_branch(drag.index)).contains(&row.owner) {
                    return None;
                }
                let geom = s.hit_map.leaves.get(&projection.blocks[i].leaf_key)?;
                let rect = geom.bounds();
                if pos.y < rect.top() - px(4.)
                    || pos.y > rect.bottom() + px(4.)
                    || pos.x < rect.left() - px(64.)
                    || pos.x > rect.right() + px(12.)
                {
                    return None;
                }
                let placement = if pos.x > rect.left() + px(INDENT) {
                    Placement::Child
                } else if pos.y < rect.top() + rect.size.height * 0.5 {
                    Placement::Before
                } else {
                    Placement::After
                };
                Some((row.owner, placement))
            });
        if drag.target != target {
            drag.target = target;
            cx.notify();
        }
        true
    }

    pub(super) fn finish_outline_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.outline_drag.take() else {
            return;
        };
        let s = self.session.read(cx);
        if s.snapshot.id != drag.sheet || s.snapshot.rev != drag.rev {
            return;
        }
        if !drag.moved {
            self.toggle_branch(drag.index, cx);
        } else if let Some((target, placement)) = drag.target {
            let changed = self.session.update(cx, |s, cx| {
                let ok = s.drop_branch(drag.index, target, placement);
                if ok {
                    cx.notify();
                }
                ok
            });
            if changed && placement == Placement::Child && self.folded_headings.contains(&target) {
                self.toggle_heading_fold(target);
            }
        }
        cx.notify();
    }

    pub(super) fn render_outline_row(
        &self,
        row: Row,
        item: AnyElement,
        style: &OutlineStyle,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let idx = row.owner;
        let OutlineStyle {
            active,
            folded,
            can_fold,
            bullet,
            step,
            ..
        } = *style;
        let height = (self.font_size_px * self.line_height).round();
        let target = active
            .then(|| self.outline_drag.as_ref().and_then(|drag| drag.target))
            .flatten();
        let selected = target.is_some_and(|(i, _)| i == idx);
        let dark = self.dark_theme;
        let halo = if dark { rgb(0x455751) } else { rgb(0xdbe7df) };
        let mut line = div()
            .relative()
            .w_full()
            .min_w_0()
            .flex()
            .items_start()
            .pb(px(2.))
            .when(style.selected, |d| {
                d.bg(if dark {
                    rgba(0x3685684d)
                } else {
                    rgba(0x75d9b966)
                })
            });
        let offset = step * row.depth.min(style.columns) as f32;
        line = line.pl(px(offset));
        if let Some(tint) = style.tint.filter(|_| !style.selected) {
            line = line.child(decoration::backdrop(
                tint,
                offset,
                0.,
                !row.continued,
                style.last_line,
            ));
        }
        if row.continued {
            line = line.child(
                div()
                    .w(px(if style.task_continuation { 46. } else { 24. }))
                    .flex_shrink_0(),
            );
        } else {
            let label = if can_fold {
                self.tr("Toggle nested items", "展开或折叠子列表")
            } else {
                self.tr("List item", "列表项")
            };
            let mut marker = div()
                .id(("outline-marker", idx))
                .role(Role::Button)
                .aria_label(label)
                .aria_level(row.depth + 1)
                .when(can_fold, |el| el.aria_expanded(!folded))
                .min_w(px(24.))
                .h(px(height))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center();
            if active {
                let action = cx.listener(move |v, _: &(), _, cx| v.toggle_branch(idx, cx));
                marker = marker
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            let s = v.session.read(cx);
                            if s.child_active() || s.ime_state.is_some() {
                                return;
                            }
                            window.focus(&s.focus_handle.clone(), cx);
                            let s = v.session.read(cx);
                            v.dragging_selection = false;
                            v.outline_drag = Some(OutlineDrag {
                                index: idx,
                                origin: event.position,
                                sheet: s.snapshot.id.clone(),
                                rev: s.snapshot.rev,
                                moved: false,
                                target: None,
                            });
                        }),
                    )
                    .on_a11y_action(AccessibleAction::Click, move |_, w, cx| action(&(), w, cx));
            }
            let disk = div()
                .min_w(px(16.))
                .h(px(16.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .when(can_fold && folded, |d| d.bg(halo))
                .when(active, |d| d.hover(move |d| d.bg(halo)));
            let disk = match row.number {
                Some(n) => disk
                    .text_size(px(self.font_size_px * 0.86))
                    .text_color(bullet)
                    .child(format!("{n}.")),
                None => disk.child(div().size(px(6.)).rounded_full().bg(bullet)),
            };
            line = line.child(marker.child(disk));
            if let Some(task) = row.task {
                let ring = match task {
                    Task::Todo => {
                        if dark {
                            0xa1a5ab
                        } else {
                            0x868b92
                        }
                    }
                    Task::Doing => 0xe6a82e,
                    Task::Done => 0x3bac7d,
                };
                let mut toggle = div()
                    .id(("outline-task", idx))
                    .role(Role::Button)
                    .aria_label(match task {
                        Task::Todo => self.tr("To do", "待办"),
                        Task::Doing => self.tr("In progress", "进行中"),
                        Task::Done => self.tr("Completed", "已完成"),
                    })
                    .h(px(height))
                    .w(px(22.))
                    .flex_shrink_0()
                    .flex()
                    .items_center();
                if active {
                    toggle = toggle.cursor_pointer().on_editor_action(cx.listener(
                        move |v, _, w, cx| {
                            cx.stop_propagation();
                            w.focus(&v.session.read(cx).focus_handle.clone(), cx);
                            v.session.update(cx, |s, cx| {
                                if s.outline_task(Some(idx)) {
                                    cx.notify();
                                }
                            });
                        },
                    ));
                }
                let disk = div()
                    .size(px(16.))
                    .rounded_full()
                    .border_2()
                    .border_color(rgb(ring))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(task == Task::Doing, |d| {
                        d.child(
                            div()
                                .w(px(5.))
                                .h(px(10.))
                                .ml(px(5.))
                                .rounded_r_full()
                                .bg(rgb(ring)),
                        )
                    })
                    .when(task == Task::Done, |d| {
                        d.bg(rgb(ring))
                            .text_size(px(11.))
                            .text_color(rgb(0xffffff))
                            .child("✓")
                    });
                line = line.child(toggle.child(disk));
            }
        }
        if selected {
            let placement = target.unwrap().1;
            let inset = if placement == Placement::Child {
                step
            } else {
                0.
            };
            line = line.child(
                div()
                    .absolute()
                    .left(px(offset + inset))
                    .right_0()
                    .h(px(2.))
                    .bg(rgb(0x307e6e))
                    .when(placement == Placement::Before, |d| d.top_0())
                    .when(placement != Placement::Before, |d| d.bottom_0()),
            );
        }
        line.child(div().flex_1().min_w_0().child(item))
    }
}

pub(super) struct OutlineStyle {
    pub active: bool,
    pub selected: bool,
    pub tint: Option<Hsla>,
    pub last_line: bool,
    pub task_continuation: bool,
    pub folded: bool,
    pub can_fold: bool,
    pub bullet: Hsla,
    pub step: f32,
    pub columns: usize,
}

struct Rail {
    parent: usize,
    depth: usize,
    lines: Range<usize>,
    interactive: bool,
    expanded: bool,
}

/// Keep layout flat even for very deep outlines. A single guide covers all
/// visual rows of a branch, including wrapped text and embedded blocks.
#[derive(Default)]
pub(super) struct ListColumn {
    rows: Vec<gpui_kit::Div>,
    rails: Vec<Rail>,
    open: Vec<usize>,
    last: usize,
}

impl ListColumn {
    pub(super) fn push(&mut self, item: Row, row: gpui_kit::Div, style: &OutlineStyle) {
        let depth = item.depth.min(style.columns);
        let line = self.rows.len();
        while self.open.len() > depth {
            self.rails[self.open.pop().unwrap()].lines.end = line;
        }
        if depth > self.open.len() {
            self.open.push(self.rails.len());
            self.rails.push(Rail {
                parent: self.last,
                depth: depth - 1,
                lines: line..line,
                interactive: false,
                expanded: false,
            });
        }
        if style.can_fold
            && item.depth == depth
            && let Some(&i) = self.open.last()
        {
            self.rails[i].interactive = true;
            self.rails[i].expanded |= !style.folded;
        }
        self.last = item.owner;
        self.rows.push(row);
    }

    pub(super) fn finish(
        mut self,
        view: &EditorView,
        active: bool,
        step: f32,
        guide: Hsla,
        cx: &mut Context<EditorView>,
    ) -> gpui_kit::Div {
        let end = self.rows.len();
        let rows = div().w_full().flex().flex_col().children(self.rows);
        if self.rails.is_empty() {
            return rows;
        }
        // Close the rightmost path at the end of this list.
        for i in self.open {
            self.rails[i].lines.end = end;
        }
        let count = self.rails.len();
        let mut rails = Vec::with_capacity(count);
        for rail in self.rails {
            let element = rail.element(view, active, step, guide, cx);
            rails.push((rail, element));
        }
        let bounds = Rc::new(RefCell::new(Vec::new()));
        let capture = bounds.clone();
        let rows = rows.on_children_prepainted(move |lines, _, _| *capture.borrow_mut() = lines);
        let overlay = gpui_kit::canvas(
            move |_, window, cx| {
                let lines = bounds.borrow();
                let mut painted = Vec::with_capacity(count);
                let clip = window.content_mask().bounds;
                for (rail, mut element) in rails {
                    let Some(range) = lines.get(rail.lines) else {
                        continue;
                    };
                    let top = range[0];
                    let bottom = range[range.len() - 1].bottom();
                    if top.top() >= clip.bottom() || bottom <= clip.top() {
                        continue;
                    }
                    let left = top.left() + px(12. + step * rail.depth as f32);
                    let width = px(step.min(12.));
                    let origin = gpui_kit::point(left - width * 0.5, top.top());
                    element.prepaint_as_root(
                        origin,
                        size(width, bottom - top.top()).into(),
                        window,
                        cx,
                    );
                    painted.push(element);
                }
                painted
            },
            |_, elements, window, cx| {
                for mut element in elements {
                    element.paint(window, cx);
                }
            },
        )
        .absolute()
        .size_full();
        div().relative().w_full().child(rows).child(overlay)
    }
}

impl Rail {
    fn element(
        &self,
        view: &EditorView,
        active: bool,
        step: f32,
        guide: Hsla,
        cx: &mut Context<EditorView>,
    ) -> AnyElement {
        let index = self.parent;
        let line = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(step.min(12.) * 0.5 - 1.))
            .w(px(1.))
            .bg(guide);
        let base = div().relative().size_full().child(line);
        if !self.interactive || !active {
            return base.into_any_element();
        }
        let hover = if view.high_contrast {
            guide
        } else if view.dark_theme {
            rgb(0x888d97).into()
        } else {
            rgb(0xa3a6aa).into()
        };
        base.id(("outline-rail", index))
            .debug_selector(|| format!("outline-rail-{index}"))
            .role(Role::Button)
            .aria_label(view.tr("Toggle grandchildren", "折叠或还原各子项下的内容"))
            .aria_expanded(self.expanded)
            .cursor_pointer()
            .group("outline-rail")
            .on_editor_action(cx.listener(move |v, _, w, cx| {
                cx.stop_propagation();
                v.toggle_rail(index, w, cx);
            }))
            .child(
                div()
                    .absolute()
                    .top(px(-2.))
                    .bottom(px(-2.))
                    .left(px(step.min(12.) * 0.5 - 2.))
                    .w(px(4.))
                    .rounded_full()
                    .group_hover("outline-rail", move |d| d.bg(hover)),
            )
            .into_any_element()
    }
}
