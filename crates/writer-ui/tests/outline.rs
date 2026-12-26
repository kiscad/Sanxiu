//! Exercise GPUI key dispatch, hidden prefixes, selection and source ownership.
use gpui_kit::{AppContext, Entity, EntityInputHandler, TestAppContext, VisualTestContext};
use writer_core::{
    ByteOffset, GroupId, InlineObject, ObjectId, ObjectKind, Selection, SheetId, SheetSnapshot,
    SubDocument,
};
use writer_ui::{editor_element::EditorView, editor_session::EditorSession};

fn sheet(text: &str) -> SheetSnapshot {
    let mut snap = SheetSnapshot::new(SheetId("outline".into()), GroupId("g".into()), text);
    for (n, (at, _)) in text.match_indices("(fn)").enumerate() {
        snap.objects.push(InlineObject {
            id: ObjectId(n.to_string()),
            start: ByteOffset(at),
            end: ByteOffset(at + 4),
            kind: ObjectKind::Footnote {
                body: SubDocument::new(format!("注{n}")),
            },
        });
    }
    snap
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
fn jump(v: &mut VisualTestContext, s: &Entity<EditorSession>, needle: &str) {
    v.update(|_, c| {
        s.update(c, |s, c| {
            s.set_selection(Selection::caret(ByteOffset(
                s.snapshot.text_string().find(needle).unwrap(),
            )));
            c.notify();
        })
    });
    draw(v);
}
fn verify_notes(
    v: &mut VisualTestContext,
    s: &Entity<EditorSession>,
    expected: &str,
    ids: &[&str],
) {
    v.update(|_, c| {
        let snap = &s.read(c).snapshot;
        assert_eq!(snap.text_string(), expected);
        assert_eq!(snap.objects.len(), ids.len());
        for (object, id) in snap.objects.iter().zip(ids) {
            assert_eq!(&expected[object.byte_range()], "(fn)");
            assert_eq!(object.id.0, *id);
            assert_eq!(
                object.kind,
                ObjectKind::Footnote {
                    body: SubDocument::new(format!("注{id}"))
                }
            );
        }
    });
}
#[gpui_kit::test]
fn projection_keeps_ime_and_objects_anchored_after_hidden_gutter(cx: &mut TestAppContext) {
    let src = "- [ ] 章🙂\n\t* [X] 节(fn)页\n\t  续行\n\n```\n- [ ] 逐字\n```";
    let (s, _, v) = setup(cx, sheet(src));
    v.simulate_keystrokes("ctrl-a left");
    v.update(|w, c| {
        s.update(c, |s, c| {
            assert_eq!(s.selection.head.0, "- [ ] ".len());
            let p = s.projection();
            assert_eq!(
                p.blocks
                    .iter()
                    .map(|b| b.display_text.as_str())
                    .collect::<Vec<_>>(),
                [
                    "章🙂",
                    "节〔脚注〕页",
                    "续行",
                    "",
                    "```",
                    "- [ ] 逐字",
                    "```"
                ]
            );
            assert_eq!(p.ime_text(src), src.replace("(fn)", "\u{fffc}"));
            for (line, body) in [(0, "章"), (1, "节"), (2, "续行"), (5, "- [ ] 逐字")] {
                let pos = ByteOffset(src.find(body).unwrap());
                assert_eq!(p.source_to_display(pos), (line, 0));
                assert_eq!(p.display_to_source(line, 0), pos);
            }
            let at = src.find('节').unwrap();
            s.set_selection(Selection::caret(ByteOffset(at)));
            s.replace_and_mark_text_in_range(None, "han", None, w, c);
            assert_eq!(s.snapshot.text_string(), src);
            let units = src[..at].encode_utf16().count();
            assert_eq!(s.marked_text_range(w, c), Some(units..units + 3));
            assert_eq!(s.projection().composition_position(2), Some((1, 2)));
            s.replace_text_in_range(None, "汉", w, c);
            assert_eq!(s.selection.head.0, at + "汉".len());
        })
    });
    verify_notes(v, &s, &src.replace("节", "汉节"), &["0"]);
    v.simulate_keystrokes("ctrl-z");
    verify_notes(v, &s, src, &["0"]);
}

#[gpui_kit::test]
fn collapsed_parent_with_continuation_keeps_own_lines_and_reveals_selection(
    cx: &mut TestAppContext,
) {
    let src = "- 章\n  续\n  - 子\n    - 孙\n- 尾";
    let (s, editor, v) = setup(cx, sheet(src));
    v.simulate_keystrokes("ctrl-up");
    draw(v);
    v.update(|_, c| {
        let sess = s.read(c);
        assert_eq!(sess.hit_map.leaves.len(), 3);
        assert!(editor.read(c).folded_headings.contains(&0));
    });
    jump(v, &s, "续");
    v.simulate_keystrokes("end right");
    v.update(|_, c| assert_eq!(s.read(c).selection.head.0, src.find('尾').unwrap()));
    v.simulate_keystrokes("left shift-right");
    draw(v);
    v.update(|_, c| {
        assert!(editor.read(c).folded_headings.is_empty());
        let session = s.read(c);
        assert_eq!(session.selected_text(), "\n  - ");
        assert_eq!(session.hit_map.leaves.len(), 5);
    });
    jump(v, &s, "子");
    v.simulate_keystrokes("ctrl-up");
    draw(v);
    jump(v, &s, "章");
    v.simulate_keystrokes("ctrl-up");
    draw(v);
    jump(v, &s, "孙");
    v.update(|_, c| {
        assert!(editor.read(c).folded_headings.is_empty());
        assert_eq!(s.read(c).snapshot.rev.0, 0);
    });
}

#[gpui_kit::test]
fn move_folded_branch_keeps_identity_notes_and_peer_cursor_through_undo(cx: &mut TestAppContext) {
    let src = "- 重复(fn)\n  - 子(fn)\n- 重复(fn)\n- 尾";
    let moved = "- 重复(fn)\n- 重复(fn)\n  - 子(fn)\n- 尾";
    let peer = cx.new(|c| EditorSession::new(sheet(src), c));
    peer.update(cx, |s, _| {
        s.set_selection(Selection::caret(ByteOffset(src.find('子').unwrap())))
    });
    let (s, editor, v) = setup(cx, sheet(src));
    v.simulate_keystrokes("ctrl-up");
    draw(v);
    for (key, expected, fold, ids) in [
        ("alt-shift-down", moved, 1, ["2", "0", "1"]),
        ("ctrl-z", src, 0, ["0", "1", "2"]),
        ("ctrl-shift-z", moved, 1, ["2", "0", "1"]),
    ] {
        v.simulate_keystrokes(key);
        draw(v);
        verify_notes(v, &s, expected, &ids);
        v.update(|_, c| {
            let primary = s.read(c);
            assert!(editor.read(c).folded_headings.contains(&fold));
            let next = primary.snapshot.clone();
            let hist = primary.history.clone();
            let tx = primary.last_tx.clone().unwrap();
            peer.update(c, |other, _| {
                other.apply_peer_sync(next, hist, &tx);
                assert_eq!(other.selection.head.0, expected.find('子').unwrap());
            });
        });
    }
}

#[gpui_kit::test]
fn split_collapsed_item_moves_suffix_and_note_beyond_descendants(cx: &mut TestAppContext) {
    let src = "- 甲乙(fn)\n  - 子(fn)\n- 尾";
    let (s, _, v) = setup(cx, sheet(src));
    jump(v, &s, "乙");
    v.simulate_keystrokes("ctrl-up");
    draw(v);
    v.simulate_keystrokes("enter");
    verify_notes(v, &s, "- 甲\n  - 子(fn)\n- 乙(fn)\n- 尾", &["1", "0"]);
    v.simulate_keystrokes("ctrl-z");
    verify_notes(v, &s, src, &["0", "1"]);
    v.simulate_keystrokes("ctrl-shift-z");
    verify_notes(v, &s, "- 甲\n  - 子(fn)\n- 乙(fn)\n- 尾", &["1", "0"]);
}

#[gpui_kit::test]
fn backward_selection_carries_unselected_children_of_last_sibling(cx: &mut TestAppContext) {
    let src = "- X\n- A\n- B\n  - b1\n  - b2\n- C";
    let (s, _, v) = setup(cx, sheet(src));
    v.update(|_, c| {
        s.update(c, |s, c| {
            s.set_selection(Selection::range(
                ByteOffset(src.find("b1").unwrap() + 2),
                ByteOffset(src.find('A').unwrap()),
            ));
            c.notify();
        })
    });
    v.simulate_keystrokes("alt-shift-up");
    assert_eq!(text(v, &s), "- A\n- B\n  - b1\n  - b2\n- X\n- C");
    v.simulate_keystrokes("ctrl-z tab");
    assert_eq!(text(v, &s), "- X\n  - A\n  - B\n    - b1\n    - b2\n- C");
    v.update(|_, c| assert!(s.read(c).selection.anchor > s.read(c).selection.head));
    v.simulate_keystrokes("shift-tab");
    assert_eq!(text(v, &s), src);
}

#[gpui_kit::test]
fn block_selection_can_extend_contract_indent_and_move_as_a_unit(cx: &mut TestAppContext) {
    let src = "- X\n- A\n- B\n  - b1\n  - b2\n- C";
    let (s, _, v) = setup(cx, sheet(src));
    jump(v, &s, "A");
    let selected = |v: &mut VisualTestContext| v.update(|_, c| s.read(c).selected_text());
    v.simulate_keystrokes("alt-down alt-down");
    assert_eq!(selected(v), "- A\n- B\n  - b1\n  - b2");
    v.simulate_keystrokes("alt-up");
    assert_eq!(selected(v), "- A");
    v.simulate_keystrokes("alt-down tab");
    assert_eq!(selected(v), "  - A\n  - B\n    - b1\n    - b2");
    v.simulate_keystrokes("shift-tab alt-shift-down");
    assert_eq!(text(v, &s), "- X\n- C\n- A\n- B\n  - b1\n  - b2");
    assert_eq!(selected(v), "- A\n- B\n  - b1\n  - b2");
    v.simulate_keystrokes("escape");
    v.update(|_, c| assert!(s.read(c).selection.is_collapsed()));
}

#[gpui_kit::test]
fn repeated_enter_tab_builds_deep_outline_and_respects_preferences(cx: &mut TestAppContext) {
    let (s, _, v) = setup(cx, sheet("- 根"));
    v.simulate_keystrokes("end");
    let mut expected = "- 根".to_string();
    for i in 1..=12 {
        v.simulate_keystrokes("enter tab");
        v.simulate_input("层");
        expected += &format!("\n{}- 层", "  ".repeat(i));
    }
    assert_eq!(text(v, &s), expected);
    draw(v);
    v.update(|_, c| {
        s.update(c, |s, _| {
            let proj = s.projection();
            let xs = proj
                .blocks
                .iter()
                .map(|b| s.hit_map.leaves[&b.leaf_key].bounds().left())
                .collect::<Vec<_>>();
            assert!(xs.windows(2).all(|p| p[1] - p[0] == gpui_kit::px(18.)));
            s.set_input_preferences(4, false, true);
            assert!(s.insert_newline());
            assert_eq!(s.snapshot.text_string(), expected + "\n");
        })
    });
}

#[gpui_kit::test]
fn real_link_named_x_is_not_a_task_and_survives_task_toggle(cx: &mut TestAppContext) {
    let src = "- [x] 描述";
    let mut snap = sheet(src);
    snap.objects.push(InlineObject {
        id: ObjectId("url".into()),
        start: ByteOffset(2),
        end: ByteOffset(5),
        kind: ObjectKind::Link {
            fallback_label: "x".into(),
            target_heading: None,
            url: Some("https://example.org".into()),
        },
    });
    let (s, _, v) = setup(cx, snap);
    v.simulate_keystrokes("ctrl-enter");
    assert_eq!(text(v, &s), "- [ ] [x] 描述");
    v.simulate_keystrokes("ctrl-enter ctrl-enter ctrl-enter");
    assert_eq!(text(v, &s), src);
    v.update(|_, c| {
        let obj = &s.read(c).snapshot.objects[0];
        assert_eq!(obj.id.0, "url");
        assert_eq!(&src[obj.byte_range()], "[x]");
    });
}

#[gpui_kit::test]
fn cut_and_paste_branch_rebases_indentation_without_duplicate_bullet(cx: &mut TestAppContext) {
    let src = "- 周一\n  - 计划(fn)\n    - 执行(fn)\n- 周二\n- ";
    let (s, _, v) = setup(cx, sheet(src));
    jump(v, &s, "计划");
    v.simulate_keystrokes("alt-down ctrl-x");
    assert_eq!(text(v, &s), "- 周一\n- 周二\n- ");
    v.simulate_keystrokes("ctrl-end ctrl-v");
    let pasted = "- 周一\n- 周二\n- 计划(fn)\n  - 执行(fn)";
    assert_eq!(text(v, &s), pasted);
    v.update(|_, c| {
        let snap = &s.read(c).snapshot;
        assert_eq!(snap.objects.len(), 2);
        for (n, object) in snap.objects.iter().enumerate() {
            assert_eq!(&pasted[object.byte_range()], "(fn)");
            assert_ne!(object.id.0, n.to_string());
            assert_eq!(
                object.kind,
                ObjectKind::Footnote {
                    body: SubDocument::new(format!("注{n}"))
                }
            );
        }
    });
    v.simulate_keystrokes("ctrl-z ctrl-z");
    verify_notes(v, &s, src, &["0", "1"]);
}

#[gpui_kit::test]
fn paste_external_markdown_into_indented_bullet_and_delete_last_branch(cx: &mut TestAppContext) {
    let (s, _, v) = setup(cx, sheet("- 大纲\n  - "));
    v.update(|_, c| {
        c.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
            "- 设计\r\n  - [ ] 实现\r\n- 验证\r\n".to_owned(),
        ))
    });
    v.simulate_keystrokes("ctrl-end ctrl-v");
    assert_eq!(text(v, &s), "- 大纲\n  - 设计\n    - [ ] 实现\n  - 验证");
    v.simulate_keystrokes("alt-up alt-up delete");
    assert_eq!(text(v, &s), "- 大纲");
    v.simulate_keystrokes("ctrl-z ctrl-z");
    assert_eq!(text(v, &s), "- 大纲\n  - ");
}

#[gpui_kit::test]
fn list_code_is_one_foldable_item_with_individually_editable_lines(cx: &mut TestAppContext) {
    use writer_ui::editor_element::{compute_folded_visibility, has_sublist};
    let src =
        "- Root\n  - ```python\n    if n:\n      print(n)\n    ```\n    - Verify\n  - Next\n- Tail";
    let snap = sheet(src);
    let parsed = writer_core::parse_xl(&snap);
    assert!(has_sublist(&parsed.blocks, 0));
    assert!(has_sublist(&parsed.blocks, 1));
    assert!(!has_sublist(&parsed.blocks, 2));
    let (visible, _) = compute_folded_visibility(&parsed.blocks, &[1].into_iter().collect());
    assert_eq!(visible, [true, true, true, true, true, false, true, true]);

    let (s, _, v) = setup(cx, snap);
    v.update(|_, c| {
        let sess = s.read(c);
        // Preview still has a real editor leaf per code line.
        let p = sess.projection();
        assert_eq!(p.blocks[3].display_text, "  print(n)");
        assert_eq!(sess.hit_map.leaves.len(), 6);
        assert_eq!(
            p.display_to_source(3, 2),
            ByteOffset(src.find("print").unwrap())
        );
        assert_eq!(p.ime_text(src), src);
    });
    v.simulate_keystrokes("ctrl-up");
    draw(v);
    v.update(|_, c| assert_eq!(s.read(c).hit_map.leaves.len(), 2));
    v.simulate_keystrokes("ctrl-down");
    jump(v, &s, "print");
    v.update(|_, c| assert_eq!(s.read(c).hit_map.leaves.len(), 8));
    v.simulate_keystrokes("alt-shift-down");
    assert_eq!(
        text(v, &s),
        "- Root\n  - Next\n  - ```python\n    if n:\n      print(n)\n    ```\n    - Verify\n- Tail"
    );
    v.simulate_keystrokes("ctrl-z");
    assert_eq!(text(v, &s), src);
    jump(v, &s, "```python");
    v.simulate_keystrokes("shift-tab");
    assert_eq!(
        text(v, &s),
        "- Root\n- ```python\n  if n:\n    print(n)\n  ```\n  - Verify\n  - Next\n- Tail"
    );
    v.simulate_keystrokes("ctrl-z");
    assert_eq!(text(v, &s), src);
}

#[gpui_kit::test]
fn nested_code_slash_command_and_code_indentation_precede_list_shortcuts(cx: &mut TestAppContext) {
    let src = "- Root\n  12. ";
    let (s, _, v) = setup(cx, sheet(src));
    v.update(|window, cx| {
        s.update(cx, |sess, cx| {
            sess.set_selection(Selection::caret(ByteOffset(sess.snapshot.len_bytes())));
            sess.replace_text_in_range(None, "/", window, cx);
            assert!(
                sess.apply_slash_command(writer_ui::editor_session::SlashCommandKind::CodeBlock)
            );
        });
    });
    let added = "- Root\n  12. ```rust\n      \n      ```";
    assert_eq!(text(v, &s), added);
    v.simulate_keystrokes("backspace delete shift-tab");
    assert_eq!(text(v, &s), added);
    v.simulate_keystrokes("tab / /");
    v.update(|_, c| assert!(s.read(c).slash_menu.is_none()));
    assert_eq!(text(v, &s), "- Root\n  12. ```rust\n        //\n      ```");
    v.simulate_keystrokes("shift-tab enter");
    assert_eq!(
        text(v, &s),
        "- Root\n  12. ```rust\n      //\n      \n      ```"
    );
    v.simulate_keystrokes("ctrl-end enter");
    assert_eq!(
        text(v, &s),
        "- Root\n  12. ```rust\n      //\n      \n      ```\n  13. "
    );
    v.simulate_keystrokes("ctrl-z");
    assert!(text(v, &s).ends_with("```"));
}

#[gpui_kit::test]
fn listing_can_continue_text_or_be_started_by_a_handwritten_fence(cx: &mut TestAppContext) {
    let built = "- Root\n  - 说明\n    ```rust\n    \n    ```";
    let (s, _, v) = setup(cx, sheet("- Root\n  - 说明"));
    v.update(|window, cx| {
        s.update(cx, |sess, cx| {
            sess.set_selection(Selection::caret(ByteOffset(sess.snapshot.len_bytes())));
            sess.replace_text_in_range(None, "/", window, cx);
            assert!(
                sess.apply_slash_command(writer_ui::editor_session::SlashCommandKind::CodeBlock)
            );
        });
    });
    assert_eq!(text(v, &s), built);
    v.simulate_keystrokes("ctrl-z ctrl-z");
    assert_eq!(text(v, &s), "- Root\n  - 说明");
    v.update(|_, c| {
        s.update(c, |s, c| {
            s.insert_text_plain("\n  - ```rust", "type fence");
            c.notify();
        });
    });
    v.simulate_keystrokes("enter x");
    assert_eq!(text(v, &s), "- Root\n  - 说明\n  - ```rust\n    x\n    ```");
    v.simulate_keystrokes("ctrl-end enter");
    v.update(|_, c| {
        c.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
            "code\n   ```\n  end".to_owned(),
        ))
    });
    v.simulate_keystrokes("ctrl-shift-v up enter");
    assert!(text(v, &s).ends_with("\n  - ````\n    code\n       ```\n      end\n    ````"));
}

#[gpui_kit::test]
fn external_code_paste_and_copy_round_trip_without_the_list_padding(cx: &mut TestAppContext) {
    let (s, _, v) = setup(cx, sheet("- 根\n  - ```python\n    \n    ```\n- 末"));
    v.update(|_, c| {
        c.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
            "if 甲:\r\n    print(甲)".into(),
        ));
    });
    jump(v, &s, "\n    ```");
    v.simulate_keystrokes("ctrl-v");
    let pasted = "- 根\n  - ```python\n    if 甲:\n        print(甲)\n    ```\n- 末";
    assert_eq!(text(v, &s), pasted);
    v.update(|_, c| {
        s.update(c, |s, c| {
            let start = pasted.find("if").unwrap();
            let end = pasted.find("\n    ```").unwrap();
            s.set_selection(Selection::range(ByteOffset(start), ByteOffset(end)));
            assert!(s.copy_or_cut(false, c));
            assert_eq!(
                c.read_from_clipboard().unwrap().text().as_deref(),
                Some("if 甲:\n    print(甲)")
            );
            assert!(s.paste(false, c));
            assert_eq!(s.snapshot.text_string(), pasted);
        });
    });
}

#[gpui_kit::test]
fn ordered_levels_restart_and_resume_without_counting_grandchildren(cx: &mut TestAppContext) {
    let (s, _, v) = setup(cx, sheet("6. 根\n7. 尾(fn)"));
    v.simulate_keystrokes("end enter tab a enter tab b enter shift-tab c enter tab d");
    let nested = "6. 根\n  1. a\n    1. b\n  2. c\n    1. d";
    verify_notes(v, &s, &format!("{nested}\n7. 尾(fn)"), &["0"]);
    v.simulate_keystrokes("enter enter enter e");
    verify_notes(v, &s, &format!("{nested}\n7. e\n8. 尾(fn)"), &["0"]);
    jump(v, &s, "a");
    v.simulate_keystrokes("enter");
    verify_notes(
        v,
        &s,
        "6. 根\n  1. \n  2. a\n    1. b\n  3. c\n    1. d\n7. e\n8. 尾(fn)",
        &["0"],
    );
    v.simulate_keystrokes("ctrl-z");
    verify_notes(v, &s, &format!("{nested}\n7. e\n8. 尾(fn)"), &["0"]);
}

#[gpui_kit::test]
fn mixed_list_markers_switch_by_typing_or_slash_without_duplication(cx: &mut TestAppContext) {
    let (s, _, v) = setup(cx, sheet("1. 方案"));
    v.simulate_keystrokes("end enter tab");
    v.simulate_input("-");
    v.simulate_input(" ");
    v.simulate_keystrokes("a enter b enter shift-tab c");
    assert_eq!(text(v, &s), "1. 方案\n  - a\n  - b\n2. c");
    v.simulate_keystrokes("enter tab");
    v.simulate_input("* ");
    v.simulate_keystrokes("x enter y enter enter z");
    assert_eq!(
        text(v, &s),
        "1. 方案\n  - a\n  - b\n2. c\n  * x\n  * y\n3. z"
    );
    jump(v, &s, "a");
    v.simulate_input("1. ");
    assert!(text(v, &s).contains("\n  1. a\n  - b"));
    jump(v, &s, "b");
    v.simulate_keystrokes("ctrl-enter");
    v.simulate_input("1. ");
    assert!(text(v, &s).contains("\n  1. a\n  2. [ ] b"));
    v.simulate_input("- ");
    assert!(text(v, &s).contains("\n  1. a\n  - [ ] b"));
    v.simulate_keystrokes("end");
    v.simulate_input(" - ");
    assert!(text(v, &s).contains("  - [ ] b - "));
}

#[gpui_kit::test]
fn ordered_edits_keep_code_notes_and_undo_at_digit_boundaries(cx: &mut TestAppContext) {
    let src =
        "8. 甲(fn)\n9. ```md\n   9. literal\n     more\n   ```\n10. 乙(fn)\n\n3. 另起\n6. 不动";
    let (s, _, v) = setup(cx, sheet(src));
    v.simulate_keystrokes("end enter");
    let inserted = "8. 甲(fn)\n9. \n10. ```md\n    9. literal\n      more\n    ```\n11. 乙(fn)\n\n3. 另起\n6. 不动";
    verify_notes(v, &s, inserted, &["0", "1"]);
    v.simulate_keystrokes("ctrl-z");
    verify_notes(v, &s, src, &["0", "1"]);
    v.simulate_keystrokes("ctrl-shift-z alt-down delete");
    verify_notes(v, &s, src, &["0", "1"]);
    v.simulate_keystrokes("ctrl-home alt-down delete");
    verify_notes(
        v,
        &s,
        "8. ```md\n   9. literal\n     more\n   ```\n9. 乙(fn)\n\n3. 另起\n6. 不动",
        &["1"],
    );
    v.simulate_keystrokes("ctrl-z");
    verify_notes(v, &s, src, &["0", "1"]);
}

#[gpui_kit::test]
fn ordered_move_and_reindent_keep_fold_selection_and_anchors(cx: &mut TestAppContext) {
    let src = "9. 甲(fn)\n  1. 子(fn)\n10. 乙(fn)\n11. 丙";
    let (s, editor, v) = setup(cx, sheet(src));
    v.simulate_keystrokes("ctrl-up alt-shift-down");
    draw(v);
    verify_notes(
        v,
        &s,
        "9. 乙(fn)\n10. 甲(fn)\n  1. 子(fn)\n11. 丙",
        &["2", "0", "1"],
    );
    v.update(|_, c| assert!(editor.read(c).folded_headings.contains(&1)));
    v.simulate_keystrokes("ctrl-z ctrl-down");
    verify_notes(v, &s, src, &["0", "1", "2"]);
    jump(v, &s, "乙");
    v.simulate_keystrokes("alt-down tab");
    verify_notes(
        v,
        &s,
        "9. 甲(fn)\n  1. 子(fn)\n  2. 乙(fn)\n10. 丙",
        &["0", "1", "2"],
    );
    v.update(|_, c| assert_eq!(s.read(c).selected_text(), "  2. 乙(fn)"));
    v.simulate_keystrokes("shift-tab");
    verify_notes(v, &s, src, &["0", "1", "2"]);
    v.update(|_, c| assert_eq!(s.read(c).selected_text(), "10. 乙(fn)"));
}

#[gpui_kit::test]
fn pasted_branch_adopts_destination_numbers_and_relocates_notes(cx: &mut TestAppContext) {
    let src = "1. 源(fn)\n  1. 子(fn)\n\n9. 目标\n10. \n11. 末";
    let (s, _, v) = setup(cx, sheet(src));
    v.simulate_keystrokes("alt-down ctrl-c");
    jump(v, &s, "\n11.");
    v.simulate_keystrokes("ctrl-v");
    let dst = "1. 源(fn)\n  1. 子(fn)\n\n9. 目标\n10. 源(fn)\n  1. 子(fn)\n11. 末";
    assert_eq!(text(v, &s), dst);
    v.update(|_, c| {
        let sess = s.read(c);
        assert_eq!(sess.snapshot.objects.len(), 4);
        assert_eq!(sess.selection.head.0, dst.find("\n11.").unwrap());
        for obj in &sess.snapshot.objects {
            assert_eq!(&dst[obj.byte_range()], "(fn)");
        }
    });
    v.simulate_keystrokes("ctrl-z");
    verify_notes(v, &s, src, &["0", "1"]);
}

#[gpui_kit::test]
fn outdenting_first_child_restarts_its_new_children_and_join_closes_gaps(cx: &mut TestAppContext) {
    let src = "6. 根\n  1. 甲\n  2. 乙\n  3. 丙\n7. 尾";
    let (s, _, v) = setup(cx, sheet(src));
    jump(v, &s, "甲");
    v.simulate_keystrokes("shift-tab");
    assert_eq!(text(v, &s), "6. 根\n7. 甲\n  1. 乙\n  2. 丙\n8. 尾");
    v.simulate_keystrokes("ctrl-z backspace");
    assert_eq!(text(v, &s), "6. 根甲\n  1. 乙\n  2. 丙\n7. 尾");
    v.simulate_keystrokes("ctrl-z ctrl-home end delete");
    assert_eq!(text(v, &s), "6. 根甲\n  1. 乙\n  2. 丙\n7. 尾");
}

#[gpui_kit::test]
fn mixed_list_batch_input_and_empty_indent_use_the_sibling_style(cx: &mut TestAppContext) {
    let (s, _, v) = setup(cx, sheet("1. 甲\n\t- 乙\n2. "));
    v.simulate_keystrokes("ctrl-end tab");
    assert_eq!(text(v, &s), "1. 甲\n\t- 乙\n  - ");
    v.simulate_input("丙");
    v.simulate_keystrokes("enter enter d enter tab");
    v.update(|w, c| s.update(c, |s, c| s.replace_text_in_range(None, "- 方案", w, c)));
    assert_eq!(text(v, &s), "1. 甲\n\t- 乙\n  - 丙\n2. d\n  - 方案");
    v.simulate_keystrokes("ctrl-z");
    assert_eq!(text(v, &s), "1. 甲\n\t- 乙\n  - 丙\n2. d\n  1. ");
    v.simulate_keystrokes("ctrl-shift-z enter enter e");
    assert!(text(v, &s).ends_with("\n  - 方案\n3. e"));
}
