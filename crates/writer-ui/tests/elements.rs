//! Keep structural markup editable even when the editor paints a rule or label.
use gpui_kit::{AppContext, Entity, TestAppContext, VisualTestContext};
use writer_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, SheetId, SheetSnapshot,
};
use writer_ui::{editor_element::EditorView, editor_session::EditorSession};

fn setup(
    cx: &mut TestAppContext,
    snap: SheetSnapshot,
) -> (
    Entity<EditorSession>,
    Entity<EditorView>,
    &mut VisualTestContext,
) {
    cx.update(|c| {
        gpui_kit::init(c);
        writer_ui::editor_element::init_editor_keybindings(c);
    });
    let s = cx.new(|c| EditorSession::new(snap, c));
    let (editor, v) = cx.add_window_view(|_, c| EditorView::new_observing(s.clone(), 520., c));
    v.update(|w, c| w.focus(&s.read(c).focus_handle.clone(), c));
    draw(v);
    (s, editor, v)
}
fn draw(v: &mut VisualTestContext) {
    v.run_until_parked();
    v.update(|w, c| w.draw(c).clear(c));
}
fn text(v: &mut VisualTestContext, s: &Entity<EditorSession>) -> String {
    v.update(|_, c| s.read(c).snapshot.text_string())
}

fn sheet(text: &str) -> SheetSnapshot {
    SheetSnapshot::new(SheetId("elements".into()), GroupId("g".into()), text)
}

#[gpui_kit::test]
fn divider_is_a_real_row_click_and_arrows_keep_original_positions(cx: &mut TestAppContext) {
    let src = "# 标题\n----\n继续\n---\n--\n正文----\n```\n----\n```\n    - ----\n结束";
    let (s, _, v) = setup(cx, sheet(src));
    let first = v.debug_bounds("divider-1").unwrap();
    let second = v.debug_bounds("divider-3").unwrap();
    assert!(first.size.width > gpui_kit::px(200.));
    for i in ["divider-4", "divider-5", "divider-7", "divider-9"] {
        assert!(v.debug_bounds(i).is_none(), "{i}");
    }
    v.simulate_click(first.center(), Default::default());
    draw(v);
    assert_eq!(v.debug_bounds("divider-3").unwrap(), second);
    v.update(|_, c| {
        let s = s.read(c);
        assert_eq!(s.selection.head.0, src.find("\n继续").unwrap());
        assert_eq!(s.hit_map.leaves[&1001].len(), 4);
        assert_eq!(s.projection().ime_text, src);
    });
    v.simulate_keystrokes("down");
    draw(v);
    v.update(|_, c| {
        assert_eq!(
            s.read(c)
                .projection()
                .source_to_display(s.read(c).selection.head)
                .0,
            2
        )
    });
    v.simulate_keystrokes("up");
    v.update(|_, c| {
        assert_eq!(
            s.read(c)
                .projection()
                .source_to_display(s.read(c).selection.head)
                .0,
            1
        )
    });
    v.simulate_keystrokes("end x");
    draw(v);
    assert!(v.debug_bounds("divider-1").is_none());
    assert_eq!(text(v, &s), src.replacen("----", "----x", 1));
    v.simulate_keystrokes("ctrl-z");
    draw(v);
    assert_eq!(text(v, &s), src);
    assert_eq!(v.debug_bounds("divider-1").unwrap(), first);
}

#[gpui_kit::test]
fn insert_rule_and_contents_from_slash_after_existing_text(cx: &mut TestAppContext) {
    let (s, _, v) = setup(cx, sheet("前言"));
    v.simulate_keystrokes("ctrl-end / down down down down down down down down enter");
    draw(v);
    assert_eq!(text(v, &s), "前言\n----\n");
    assert!(v.debug_bounds("divider-1").is_some());
    v.simulate_keystrokes("/ down down down down down down down down down enter");
    draw(v);
    let mark = "前言\n----\n(toc)\n";
    assert_eq!(text(v, &s), mark);
    let label = v.debug_bounds("toc-2").unwrap();
    v.simulate_click(label.center(), Default::default());
    draw(v);
    assert!(v.debug_bounds("toc-2").is_none());
    assert_eq!(text(v, &s), mark);
    v.simulate_keystrokes("ctrl-home");
    draw(v);
    assert_eq!(v.debug_bounds("toc-2").unwrap(), label);
}

#[gpui_kit::test]
fn hidden_heading_prefix_and_focus_follow_caret_without_reflow(cx: &mut TestAppContext) {
    let src = "# 一级\n###### 六级\n这是用来模拟换行的一段中文，移动光标切换焦点时相邻行不应重新排版。\n- 父级\n  - 子级\n    续行\n- 另一个项目\n> 引用\n> 续段\n----";
    let (s, _, v) = setup(cx, sheet(src));
    let bounds = |v: &mut VisualTestContext| {
        v.update(|_, c| {
            let sess = s.read(c);
            assert_eq!(sess.history.undo_len(), 0);
            (1000..1010)
                .map(|i| sess.hit_map.leaves[&i].bounds())
                .collect::<Vec<_>>()
        })
    };
    let initial = bounds(v);
    for (i, line) in src.lines().enumerate() {
        let at = src.find(line).unwrap();
        v.update(|_, c| {
            s.update(c, |s, c| {
                s.set_selection(writer_core::Selection::caret(ByteOffset(at)));
                c.notify();
            })
        });
        draw(v);
        assert_eq!(bounds(v), initial, "row {i}");
    }
    v.simulate_keystrokes("ctrl-home down home right");
    v.update(|_, c| assert_eq!(s.read(c).selection.head.0, src.find("######").unwrap() + 1));
    assert_eq!(text(v, &s), src);
}

#[gpui_kit::test]
fn inline_objects_have_distinct_badges_and_editable_hit_targets(cx: &mut TestAppContext) {
    let mut snap = sheet("(fn)\n{note}\n[Link]\n(img)\n(vid)");
    let kinds = [
        ObjectKind::Footnote {
            body: writer_core::SubDocument::new("foot"),
        },
        ObjectKind::Annotation {
            note: writer_core::SubDocument::new("annotation"),
        },
        ObjectKind::Link {
            target_heading: None,
            url: Some("#local".into()),
            fallback_label: "Link".into(),
        },
        ObjectKind::Image {
            asset: None,
            caption: "alt".into(),
        },
        ObjectKind::Video {
            url: "video".into(),
            caption: "clip".into(),
        },
    ];
    let mut start = 0;
    for (i, (source, kind)) in snap.text_string().lines().zip(kinds).enumerate() {
        let end = start + source.len();
        snap.objects.push(InlineObject {
            id: ObjectId(i.to_string()),
            start: ByteOffset(start),
            end: ByteOffset(end),
            kind,
        });
        start = end + 1;
    }
    let (s, _, v) = setup(cx, snap);
    v.update(|_, c| {
        let s = s.read(c);
        let p = s.projection();
        for (i, block) in p.blocks.iter().enumerate() {
            let geom = &s.hit_map.leaves[&block.leaf_key];
            assert_eq!(block.display_text, s.snapshot.objects[i].display_badge());
            assert_eq!(geom.len(), block.display_text.len());
            let mut pt = geom.position_for_index(3);
            pt.y += gpui_kit::px(4.);
            assert_eq!(
                s.hit_test(s.hit_map.generation, pt).unwrap().1.as_ref(),
                Some(&s.snapshot.objects[i].id)
            );
        }
    });
}
