//! GPUI-level regressions from the third UI review, plus edge cases around the same workflows.
use gpui_kit::{AppContext, Entity, EntityInputHandler, TestAppContext, VisualTestContext};
use sanxiu_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, Selection, SheetId, SheetSnapshot,
    SubDocument,
};
use sanxiu_ui::{editor_element::EditorView, editor_session::EditorSession};

fn fixture() -> SheetSnapshot {
    let mut s = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), "A(fn)B");
    s.objects.push(InlineObject {
        id: ObjectId("note".into()),
        start: ByteOffset(1),
        end: ByteOffset(5),
        kind: ObjectKind::Footnote {
            body: SubDocument::new("旁注"),
        },
    });
    s
}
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
        sanxiu_ui::editor_element::init_editor_keybindings(c);
    });
    let session = cx.new(|c| EditorSession::new(snap, c));
    let (v, vcx) = cx.add_window_view(|_, c| EditorView::new_observing(session.clone(), 480., c));
    vcx.run_until_parked();
    vcx.update(|w, c| w.focus(&session.read(c).focus_handle.clone(), c));
    vcx.run_until_parked();
    (session, v, vcx)
}

#[gpui_kit::test]
fn ime_explicit_mark_update_keeps_suffix(cx: &mut TestAppContext) {
    let snap = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), "ABC");
    let (s, _v, vcx) = setup(cx, snap);
    vcx.update(|w, c| {
        s.update(c, |s, c| {
            s.set_selection(Selection::caret(ByteOffset(1)));
            s.replace_and_mark_text_in_range(None, "ni", None, w, c);
            let r = s.marked_text_range(w, c);
            assert_eq!(r, Some(1..3));
            s.replace_and_mark_text_in_range(r, "nih", None, w, c);
            s.replace_text_in_range(None, "你", w, c);
            assert_eq!(s.snapshot.text_string(), "A你BC");
        })
    });
}
#[gpui_kit::test]
fn ime_unmark_in_footnote_never_writes_parent(cx: &mut TestAppContext) {
    let (s, _v, vcx) = setup(cx, fixture());
    vcx.update(|w, c| {
        s.update(c, |s, c| {
            s.set_selection(Selection::caret(ByteOffset(1)));
            assert!(s.open_footnote(&ObjectId("note".into())));
            s.replace_and_mark_text_in_range(None, "ni", None, w, c);
            s.unmark_text(w, c);
            s.close_footnote(false);
            assert_eq!(
                (s.snapshot.text_string(), s.history.undo_len()),
                ("A(fn)B".into(), 0)
            );
        })
    });
}
#[gpui_kit::test]
fn tab_in_footnote_never_indents_parent(cx: &mut TestAppContext) {
    let (s, _v, vcx) = setup(cx, fixture());
    vcx.update(|_, c| {
        s.update(c, |s, c| {
            assert!(s.open_footnote(&ObjectId("note".into())));
            c.notify();
        })
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("tab escape");
    vcx.run_until_parked();
    vcx.update(|_, c| {
        let s = s.read(c);
        assert_eq!(
            (s.snapshot.text_string(), s.history.undo_len()),
            ("A(fn)B".into(), 0)
        );
    });
}
#[gpui_kit::test]
fn local_clipboard_preserves_footnote(cx: &mut TestAppContext) {
    let (s, _v, vcx) = setup(cx, fixture());
    vcx.simulate_keystrokes("ctrl-a ctrl-x ctrl-v");
    vcx.run_until_parked();
    vcx.update(|_, c| {
        let s = s.read(c);
        assert_eq!(s.snapshot.text_string(), "A(fn)B");
        assert_eq!(s.snapshot.objects.len(), 1);
        assert!(
            matches!(&s.snapshot.objects[0].kind,ObjectKind::Footnote{body} if body.source=="旁注")
        );
    });
}

#[gpui_kit::test]
fn split_peer_anchor_for_multi_edit(cx: &mut TestAppContext) {
    let snap = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), "abcd");
    let (left, _v, vcx) = setup(cx, snap.clone());
    vcx.update(|_, c| {
        let right = c.new(|c| EditorSession::new(snap, c));
        let (snap, hist, tx) = left.update(c, |s, _| {
            s.set_selection(Selection::range(ByteOffset(0), ByteOffset(4)));
            assert!(s.toggle_inline_wrapper("**", "**", "bold"));
            (
                s.snapshot.clone(),
                s.history.clone(),
                s.last_tx.take().unwrap(),
            )
        });
        right.update(c, |s, _| {
            s.set_selection(Selection::caret(ByteOffset(2)));
            s.apply_peer_sync(snap, hist, &tx);
            assert!(s.insert_text_plain("X", "peer insert"));
            assert_eq!(s.snapshot.text_string(), "**abXcd**");
        });
    });
}

#[gpui_kit::test]
fn split_peer_deleted_note_cannot_leave_invalid_caret(cx: &mut TestAppContext) {
    let (left, _v, vcx) = setup(cx, fixture());
    vcx.update(|_, c| {
        let right = c.new(|c| EditorSession::new(fixture(), c));
        let (snap, hist, tx) = left.update(c, |s, _| {
            s.set_selection(Selection::range(ByteOffset(0), ByteOffset(6)));
            assert!(s.backspace());
            (
                s.snapshot.clone(),
                s.history.clone(),
                s.last_tx.take().unwrap(),
            )
        });
        right.update(c, |s, _| {
            assert!(s.open_footnote(&ObjectId("note".into())));
            s.apply_peer_sync(snap, hist, &tx);
            s.close_footnote(true);
            s.move_line_boundary(false, false);
            assert_eq!(s.selection.head, ByteOffset(0));
        });
    });
}

#[gpui_kit::test]
fn duplicate_titles_fold_independently(cx: &mut TestAppContext) {
    let snap = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), "# H\na\n# H\nb");
    let (s, v, vcx) = setup(cx, snap);
    vcx.update(|_, c| {
        v.update(c, |v, c| {
            v.toggle_fold_with_key(2, "# H".into());
            c.notify();
        });
    });
    vcx.run_until_parked();
    vcx.update(|_, c| {
        s.update(c, |s, c| {
            assert!(s.insert_text_plain("x\n", "header"));
            c.notify();
        })
    });
    vcx.run_until_parked();
    vcx.update(|_, c| {
        assert_eq!(
            v.read(c).folded_headings,
            std::collections::HashSet::from([3])
        );
    });
}

#[gpui_kit::test]
fn right_after_one_grapheme_must_not_eat_footnote(cx: &mut TestAppContext) {
    let (s, _v, vcx) = setup(cx, fixture());
    vcx.simulate_keystrokes("right backspace");
    vcx.run_until_parked();
    vcx.update(|_, c| {
        let s = s.read(c);
        assert_eq!(
            (s.snapshot.text_string(), s.snapshot.objects.len()),
            ("(fn)B".into(), 1)
        );
    });
}

#[gpui_kit::test]
fn undo_combining_mark_must_not_consume_history_on_failure(cx: &mut TestAppContext) {
    let snap = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), "e");
    let (s, _v, vcx) = setup(cx, snap);
    vcx.update(|_, c| {
        s.update(c, |s, _| {
            s.set_selection(Selection::caret(ByteOffset(1)));
            assert!(s.insert_text_plain("\u{0301}", "combining acute"));
            let ok = s.undo();
            assert_eq!(
                (ok, s.snapshot.text_string(), s.history.undo_len()),
                (true, "e".into(), 0)
            );
        })
    });
}

#[gpui_kit::test]
fn footnote_typing_via_keyboard(cx: &mut TestAppContext) {
    let (s, _v, vcx) = setup(cx, fixture());
    vcx.update(|_, c| {
        s.update(c, |s, c| {
            assert!(s.open_footnote(&ObjectId("note".into())));
            c.notify();
        })
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("x y z ctrl-enter");
    vcx.run_until_parked();
    vcx.update(|_, c| {
        let s = s.read(c);
        assert_eq!(s.snapshot.text_string(), "A(fn)B");
        let ObjectKind::Footnote { body } = &s.snapshot.objects[0].kind else {
            panic!("missing note")
        };
        assert_eq!(body.source, "旁注xyz");
    });
}

#[gpui_kit::test]
fn table_typing_via_keyboard(cx: &mut TestAppContext) {
    let mut snap = SheetSnapshot::new(SheetId("s".into()), GroupId("g".into()), "(tbl)");
    let id = ObjectId("table".into());
    snap.objects.push(InlineObject::default_table(
        id.clone(),
        ByteOffset(0),
        ByteOffset(5),
    ));
    let (s, _v, vcx) = setup(cx, snap);
    vcx.update(|_, c| {
        s.update(c, |s, c| {
            assert!(s.open_table(&id));
            c.notify();
        })
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("a b right tab c d shift-tab ctrl-enter");
    vcx.run_until_parked();
    vcx.update(|_, c| {
        let s = s.read(c);
        assert_eq!(s.snapshot.text_string(), "(tbl)");
        let ObjectKind::Table { rows, .. } = &s.snapshot.objects[0].kind else {
            panic!("missing table")
        };
        assert_eq!((&*rows[0][0].text, &*rows[0][1].text), ("ab", "cd"));
    });
}

fn redraw(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.run_until_parked();
        cx.update(|w, c| w.draw(c).clear(c));
    }
}

fn sheet(id: &str, body: &str) -> SheetSnapshot {
    SheetSnapshot::new(SheetId(id.into()), GroupId("g".into()), body)
}

#[gpui_kit::test]
fn last_sheet_reveals_caret_and_wrap_spacing_is_measurable(cx: &mut TestAppContext) {
    use gpui_kit::{px, size};
    let text = "星光隐去，江面宽阔，只有两艘渡船在远处慢慢行驶。".repeat(14);
    let snap = sheet("last", &text);
    let (s, v, vcx) = setup(cx, snap.clone());
    vcx.simulate_resize(size(px(740.), px(420.)));
    vcx.update(|_, c| {
        v.update(c, |v, c| {
            v.set_stream_snapshots(vec![sheet("first", &"a line of text\n".repeat(40)), snap]);
            c.notify();
        })
    });
    redraw(vcx);
    vcx.update(|_, c| {
        let leaf = &s.read(c).hit_map.leaves[&1000];
        let y = f32::from(leaf.position_for_index(0).y);
        assert!(
            y > 0. && y < 400.,
            "cursor y = {y}, viewport offset {}",
            v.read(c).scroll_offset()
        );
    });
    let mut previous = 0.;
    for factor in [1.4, 1.6, 1.8] {
        vcx.update(|_, c| {
            v.update(c, |v, c| {
                v.line_height = factor;
                c.notify();
            })
        });
        redraw(vcx);
        vcx.update(|_, c| {
            let leaf = &s.read(c).hit_map.leaves[&1000];
            let spacing = f32::from(leaf.line_height());
            assert!(
                spacing > previous && (spacing - 16.5 * factor).abs() < 1.,
                "measured {spacing}, expected {}",
                16.5 * factor
            );
            assert!(
                leaf.position_for_index(leaf.len()).y
                    > leaf.position_for_index(0).y + px(spacing * 2.)
            );
            previous = spacing;
        });
    }
}

#[gpui_kit::test]
fn neighbor_click_keeps_glyph_and_position(cx: &mut TestAppContext) {
    use gpui_kit::{point, px, size};
    let first = sheet("first", "abcdefgh");
    let second = sheet("second", "abcdefgh");
    let (s, v, vcx) = setup(cx, first.clone());
    vcx.simulate_resize(size(px(740.), px(420.)));
    vcx.update(|_, c| {
        v.update(c, |v, c| {
            v.set_stream_snapshots(vec![first, second.clone()]);
            let active = s.clone();
            v.set_on_activate_sheet(move |id, _, _, c| {
                assert_eq!(id, second.id);
                active.update(c, |s, c| {
                    s.switch_sheet(second.clone());
                    c.notify();
                });
            });
            c.notify();
        })
    });
    redraw(vcx);
    let click = vcx.update(|_, c| {
        let leaf = &s.read(c).hit_map.leaves[&1000];
        let p = leaf.position_for_index(4);
        point(p.x + px(1.), p.y + leaf.line_height() + px(72.))
    });
    vcx.simulate_click(click, Default::default());
    redraw(vcx);
    vcx.update(|_, c| {
        let active = s.read(c);
        assert_eq!(active.snapshot.id.0, "second");
        assert_eq!(active.selection.head, ByteOffset(4));
        let leaf = &active.hit_map.leaves[&1000];
        let pos = leaf.position_for_index(4);
        assert!(
            pos.y <= click.y && pos.y + leaf.line_height() >= click.y,
            "glyph {pos:?}, click {click:?}"
        );
    });
    vcx.simulate_keystrokes("x");
    vcx.run_until_parked();
    vcx.update(|_, c| assert_eq!(s.read(c).snapshot.text_string(), "abcdxefgh"));
}

#[gpui_kit::test]
fn multi_line_format_preserves_block_structure_and_note_identity(cx: &mut TestAppContext) {
    let original = "# Heading\n- A(fn)B\n  10. one  \n> two\n\n```rust\nlet a = 1;\n```";
    let mut snap = sheet("s", original);
    let mut note = fixture().objects.remove(0);
    let start = original.find("(fn)").unwrap();
    note.start = ByteOffset(start);
    note.end = ByteOffset(start + 4);
    snap.objects.push(note.clone());
    let (s, _, vcx) = setup(cx, snap);
    vcx.simulate_keystrokes("ctrl-a ctrl-b");
    vcx.update(|_, c| {
        let session = s.read(c);
        assert_eq!(
            session.snapshot.text_string(),
            "# **Heading**\n- **A(fn)B**\n  10. **one**  \n> **two**\n\n```rust\nlet a = 1;\n```"
        );
        assert_eq!(session.history.undo_len(), 1);
        assert_eq!(session.snapshot.objects[0].id, note.id);
    });
    vcx.simulate_keystrokes("ctrl-b");
    vcx.update(|_, c| {
        s.update(c, |s, _| {
            assert_eq!(s.snapshot.text_string(), original);
            assert_eq!(s.snapshot.objects[0], note);
            s.set_selection(Selection::caret(ByteOffset(2)));
            assert!(s.toggle_line_prefix("## ", "H2"));
            assert!(s.snapshot.text_string().starts_with("## Heading\n"));
            assert!(s.undo());
            assert_eq!(s.snapshot.text_string(), original);
        })
    });
}

#[gpui_kit::test]
fn smart_paste_plain_and_clipboard_ownership(cx: &mut TestAppContext) {
    let (s, _, vcx) = setup(cx, fixture());
    vcx.simulate_keystrokes("ctrl-a ctrl-x ctrl-shift-v escape");
    vcx.update(|_, c| assert_eq!(s.read(c).snapshot.text_string(), ""));
    vcx.simulate_keystrokes("ctrl-shift-v down enter");
    vcx.update(|_, c| {
        assert_eq!(s.read(c).snapshot.text_string(), "A(fn)B");
        assert!(s.read(c).snapshot.objects.is_empty());
        c.write_to_clipboard(gpui_kit::ClipboardItem::new_string("A(fn)B".to_owned()));
    });
    vcx.simulate_keystrokes("ctrl-a ctrl-v");
    vcx.update(|_, c| assert!(s.read(c).snapshot.objects.is_empty()));
}

#[gpui_kit::test]
fn child_draft_has_local_undo_and_ime_geometry(cx: &mut TestAppContext) {
    use gpui_kit::{Bounds, px};
    let (s, _, vcx) = setup(cx, fixture());
    vcx.update(|_, c| {
        s.update(c, |s, c| {
            s.open_footnote(&ObjectId("note".into()));
            c.notify();
        })
    });
    vcx.simulate_keystrokes("a b ctrl-z");
    redraw(vcx);
    vcx.update(|w, c| {
        s.update(c, |s, c| {
            assert_eq!(s.active_footnote.as_ref().unwrap().draft_body, "旁注a");
            assert_eq!(s.history.undo_len(), 0);
            s.replace_and_mark_text_in_range(None, "ni", None, w, c);
        })
    });
    redraw(vcx);
    vcx.update(|w, c| {
        s.update(c, |s, c| {
            let bounds = s.bounds_for_range(5..5, Bounds::default(), w, c).unwrap();
            assert!(bounds.origin.x > px(0.) && bounds.size.height > px(0.));
            s.replace_text_in_range(Some(3..5), "你", w, c);
        })
    });
    vcx.simulate_keystrokes("ctrl-enter");
    vcx.update(|_,c|{
        assert_eq!(s.read(c).history.undo_len(),1);
        assert!(matches!(&s.read(c).snapshot.objects[0].kind,ObjectKind::Footnote{body} if body.source=="旁注a你"));
    });
}

#[gpui_kit::test]
fn zwj_roundtrip_preserves_caret_and_ordered_save_events(cx: &mut TestAppContext) {
    let initial = sheet("emoji", "👩👧!");
    let (s, _, vcx) = setup(cx, initial.clone());
    vcx.update(|w, c| {
        s.update(c, |s, c| {
            s.set_selection(Selection::caret(ByteOffset("👩".len())));
            s.replace_text_in_range(None, "\u{200d}", w, c);
            assert_eq!(s.snapshot.text_string(), "👩‍👧!");
            assert_eq!(s.selection.head.0, "👩‍👧".len());
            assert!(s.undo());
            assert_eq!(s.snapshot.text_string(), "👩👧!");
            s.read_only = true;
            assert!(!s.redo());
            s.replace_text_in_range(None, "x", w, c);
            assert_eq!(s.snapshot.text_string(), "👩👧!");
            s.read_only = false;
            assert!(s.redo());
            assert_eq!(s.selection.head.0, "👩‍👧".len());
            s.read_only = true;
            assert!(!s.undo());
            s.read_only = false;
            assert!(s.undo());
            assert!(s.insert_text_plain("x", "test"));
            assert!(!s.redo());
            let mut replay = initial;
            let pending = s.take_pending_transactions();
            assert_eq!(pending.len(), 5);
            for (id, tx) in pending {
                assert_eq!(id, replay.id);
                replay = sanxiu_core::apply_transaction(&replay, &tx).unwrap().0;
            }
            assert_eq!(replay.text_string(), "👩x👧!");
            assert_eq!(replay.rev, s.snapshot.rev);
            assert!(s.take_pending_transactions().is_empty());
        });
    });
}

#[gpui_kit::test]
fn nested_annotation_clipboard_and_local_undo_preserve_object_ownership(cx: &mut TestAppContext) {
    let mut snap = fixture();
    let original_id = snap.objects[0].id.clone();
    let child = InlineObject {
        id: ObjectId("inner".into()),
        start: ByteOffset(1),
        end: ByteOffset(5),
        kind: ObjectKind::Equation {
            latex: "α+β".into(),
            is_block: false,
        },
    };
    snap.objects[0].kind = ObjectKind::Annotation {
        note: SubDocument {
            source: "x(eq)y".into(),
            objects: vec![child.clone()],
        },
    };
    let (s, _, vcx) = setup(cx, snap);
    vcx.update(|_, c| {
        s.update(c, |s, c| {
            assert!(s.open_footnote(&original_id));
            c.notify();
        })
    });
    vcx.simulate_keystrokes("left backspace ctrl-z ctrl-a ctrl-x ctrl-v ctrl-enter");
    vcx.update(|_, c| {
        let s = s.read(c);
        assert_eq!(s.history.undo_len(), 1);
        let ObjectKind::Annotation { note } = &s.snapshot.objects[0].kind else {
            panic!()
        };
        assert_eq!(note.source, "x(eq)y");
        assert_eq!(note.objects.len(), 1);
        assert_ne!(note.objects[0].id, child.id);
        assert_eq!(note.objects[0].kind, child.kind);
    });
    vcx.simulate_keystrokes("ctrl-a ctrl-x ctrl-v");
    vcx.update(|_, c| {
        s.update(c, |s, _| {
            let pasted = &s.snapshot.objects[0];
            assert_ne!(pasted.id, original_id);
            let ObjectKind::Annotation { note } = &pasted.kind else {
                panic!()
            };
            assert_eq!(note.source, "x(eq)y");
            let nested_id = note.objects[0].id.clone();
            assert!(s.undo());
            assert!(s.undo());
            assert_eq!(s.snapshot.objects[0].id, original_id);
            let ObjectKind::Annotation { note } = &s.snapshot.objects[0].kind else {
                panic!()
            };
            assert_ne!(note.objects[0].id, nested_id);
            assert!(s.undo());
            let ObjectKind::Annotation { note } = &s.snapshot.objects[0].kind else {
                panic!()
            };
            assert_eq!(note.objects[0], child);
        });
    });
}

#[gpui_kit::test]
fn link_draft_cancel_and_copy_across_vaults(cx: &mut TestAppContext) {
    let (s, _, vcx) = setup(cx, sheet("links", "跳转"));
    vcx.update(|w, c| {
        s.update(c, |s, c| {
            s.clipboard_scope = "home".into();
            s.set_selection(Selection::range(ByteOffset::ZERO, ByteOffset("跳转".len())));
            assert!(s.insert_link());
            s.replace_text_in_range(None, "#Section", w, c);
        });
    });
    vcx.simulate_keystrokes("ctrl-enter");
    vcx.update(|_, c| {
        s.update(c, |s, c| {
            let obj = &s.snapshot.objects[0];
            let ObjectKind::Link {
                url,
                fallback_label,
                ..
            } = &obj.kind
            else {
                panic!()
            };
            assert_eq!(url.as_deref(), Some("#Section"));
            assert_eq!(fallback_label, "跳转");
            assert!(s.open_footnote(&obj.id.clone()));
            c.notify();
        })
    });
    vcx.simulate_keystrokes("ctrl-a x escape ctrl-a ctrl-c");
    vcx.update(|_, c| {
        s.update(c, |s, c| {
            s.clipboard_scope = "remote".into();
            s.switch_sheet(sheet("blank", ""));
            assert!(s.paste(false, c));
            let ObjectKind::Link { url, .. } = &s.snapshot.objects[0].kind else {
                panic!()
            };
            assert_eq!(url.as_deref(), Some("#Section"));
            let mut snap = fixture();
            snap.objects[0].kind = ObjectKind::Image {
                asset: Some(sanxiu_core::AssetHash("private".into())),
                caption: "Caption".into(),
            };
            s.switch_sheet(snap);
            s.set_selection(Selection::range(ByteOffset(1), ByteOffset(5)));
            assert!(s.copy_or_cut(false, c));
            s.clipboard_scope = "home".into();
            s.switch_sheet(sheet("destination", ""));
            assert!(s.paste(false, c));
            assert_eq!(s.snapshot.text_string(), "(fn)");
            assert!(s.snapshot.objects.is_empty());
        });
    });
}

#[gpui_kit::test]
fn shrinking_restored_window_reveals_caret_before_first_key(cx: &mut TestAppContext) {
    use gpui_kit::{px, size};
    let body = "雨停了，码头的人们收起了伞。".repeat(90);
    let (session, _view, vcx) = setup(cx, sheet("long", &body));
    vcx.simulate_resize(size(px(900.), px(760.)));
    redraw(vcx);
    vcx.update(|_, c| {
        session.update(c, |s, c| {
            s.set_selection(Selection::caret(ByteOffset(body.len())));
            c.notify();
        })
    });
    redraw(vcx);
    // The compositor may deliver the smaller window after the restoration
    // frame. No keyboard event or selection change should be necessary.
    vcx.simulate_resize(size(px(640.), px(360.)));
    redraw(vcx);
    vcx.update(|_, c| {
        let s = session.read(c);
        assert_eq!(s.selection.head, ByteOffset(body.len()));
        let leaf = &s.hit_map.leaves[&1000];
        let y = leaf.position_for_index(leaf.len()).y;
        assert!(y >= px(0.) && y + leaf.line_height() <= px(360.), "{y:?}");
    });
    vcx.simulate_keystrokes("q");
    redraw(vcx);
    vcx.update(|_, c| {
        assert_eq!(session.read(c).snapshot.text_string(), format!("{body}q"));
    });
}

#[gpui_kit::test]
fn provisional_tall_window_cannot_lose_saved_bottom_offset(cx: &mut TestAppContext) {
    use gpui_kit::{px, size};
    let body = "The ferry waits for the tide. ".repeat(120);
    let (s, view, vcx) = setup(cx, sheet("long", &body));
    let compact = size(px(640.), px(360.));
    vcx.simulate_resize(compact);
    redraw(vcx);
    vcx.update(|_, c| {
        s.update(c, |s, c| {
            s.set_selection(Selection::caret(ByteOffset(body.len())));
            c.notify();
        });
    });
    redraw(vcx);
    // Leave the caret a few lines above the bottom. A plain caret reveal
    // on resize would now lose the saved offset by those same lines.
    let saved = vcx.update(|_, c| view.read(c).scroll_offset());
    vcx.simulate_keystrokes("up up up");
    redraw(vcx);
    vcx.update(|_, c| {
        assert!(s.read(c).selection.head.0 < body.len());
        assert!((view.read(c).scroll_offset() - saved).abs() <= 1.);
    });
    vcx.simulate_resize(size(px(640.), px(840.)));
    vcx.update(|_, c| {
        view.update(c, |v, c| {
            v.restore_scroll_offset(saved);
            c.notify();
        });
    });
    redraw(vcx);
    vcx.update(|_, c| assert!(view.read(c).scroll_offset() < saved - 1.));
    vcx.simulate_resize(compact);
    redraw(vcx);
    vcx.update(|_, c| {
        let actual = view.read(c).scroll_offset();
        assert!((actual - saved).abs() <= 1., "{actual} vs {saved}");
    });
}

#[gpui_kit::test]
fn child_clipboard_shortcuts_do_not_mutate_ime_selection(cx: &mut TestAppContext) {
    use sanxiu_ui::editor_session::SlashCommandKind::*;
    let (session, _view, v) = setup(cx, sheet("ime", ""));
    let original = "中文e\u{301}";
    for kind in [Footnote, Annotation, Table] {
        v.update(|w, cx| {
            session.update(cx, |s, cx| {
                s.insert_newline();
                s.replace_text_in_range(None, "/", w, cx);
                assert!(s.apply_slash_command(kind));
                s.replace_text_in_range(None, original, w, cx);
                s.select_child_range(0..original.len());
                s.replace_and_mark_text_in_range(None, "pinyin", None, w, cx);
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("sentinel".into()));
            })
        });
        redraw(v);
        v.simulate_keystrokes("ctrl-x ctrl-c ctrl-v ctrl-shift-v");
        redraw(v);
        v.update(|w, cx| {
            session.update(cx, |s, cx| {
                assert_eq!(
                    cx.read_from_clipboard().unwrap().text().as_deref(),
                    Some("sentinel")
                );
                assert_eq!(s.marked_text_range(w, cx), Some(0..6));
                assert_eq!(
                    s.text_for_range(0..99, &mut None, w, cx).as_deref(),
                    Some("pinyin")
                );
                s.replace_text_in_range(None, "新", w, cx);
                assert_eq!(
                    s.text_for_range(0..99, &mut None, w, cx).as_deref(),
                    Some("新")
                );
            })
        });
        v.simulate_keystrokes("ctrl-z");
        v.update(|w, cx| {
            session.update(cx, |s, cx| {
                assert_eq!(
                    s.text_for_range(0..99, &mut None, w, cx).as_deref(),
                    Some(original)
                );
                s.select_child_range(original.len()..original.len());
                s.replace_and_mark_text_in_range(None, "ni", None, w, cx);
            })
        });
        v.simulate_keystrokes("ctrl-x ctrl-v escape");
        redraw(v);
        v.update(|w, cx| {
            session.update(cx, |s, cx| {
                assert_eq!(s.marked_text_range(w, cx), None);
                s.unmark_text(w, cx);
                assert_eq!(
                    s.text_for_range(0..99, &mut None, w, cx).as_deref(),
                    Some(original)
                );
                if s.active_table.is_some() {
                    s.close_table(true);
                } else {
                    s.close_footnote(true);
                }
                cx.notify();
            })
        });
    }
}

#[gpui_kit::test]
fn interrupted_table_draft_keeps_shape_and_never_overwrites_the_peer(cx: &mut TestAppContext) {
    let mut snap = sheet("table", "(tbl)");
    let id = ObjectId("table".into());
    snap.objects.push(InlineObject::default_editor_table(
        id.clone(),
        ByteOffset(0),
        ByteOffset(5),
    ));
    let (session, _view, v) = setup(cx, snap.clone());
    v.update(|_, cx| {
        let other = cx.new(|cx| EditorSession::new(snap, cx));
        let (updated, history, tx) = other.update(cx, |peer, _| {
            assert!(peer.open_table(&id));
            assert!(peer.table_input_text("对方"));
            peer.close_table(true);
            (
                peer.snapshot.clone(),
                peer.history.clone(),
                peer.last_tx.take().unwrap(),
            )
        });
        session.update(cx, |s, cx| {
            assert!(s.open_table(&id));
            assert!(s.table_input_text("这边"));
            s.table_add_row();
            assert!(s.table_input_text("末行"));
            s.apply_peer_sync(updated.clone(), history, &tx);
            s.read_only = true;
            assert!(!s.restore_interrupted());
            assert!(s.interrupted_draft.is_some());
            s.read_only = false;
            s.set_selection(Selection::caret(ByteOffset(5)));
            assert!(s.restore_interrupted());
            assert_eq!(s.snapshot.objects[0], updated.objects[0]);
            assert_ne!(s.snapshot.objects[1].id, id);
            let ObjectKind::Table { rows, .. } = &s.snapshot.objects[1].kind else {
                panic!()
            };
            assert_eq!(rows[0][0].text, "这边");
            assert_eq!(rows.last().unwrap()[0].text, "末行");
            assert!(s.undo());
            assert_eq!(s.snapshot.objects, updated.objects);
            cx.notify();
        });
    });
}

#[gpui_kit::test]
fn stale_preedit_range_cannot_panic_during_redraw_or_input_query(cx: &mut TestAppContext) {
    let (session, _view, v) = setup(cx, fixture());
    v.update(|w, c| {
        session.update(c, |s, c| {
            assert!(s.open_footnote(&ObjectId("note".into())));
            s.replace_and_mark_text_in_range(None, "ni", None, w, c);
        });
    });
    for range in [1..3, 0..100] {
        v.update(|w, c| {
            session.update(c, |s, c| {
                s.ime_state.as_mut().unwrap().overlay.replace_source_range = range;
                assert_eq!(
                    s.text_for_range(0..99, &mut None, w, c).as_deref(),
                    Some("旁注")
                );
                c.notify();
            })
        });
        redraw(v);
    }
}
