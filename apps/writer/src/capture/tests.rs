use super::*;
use gpui_kit::{Modifiers, TestAppContext};

fn sample(text: &str) -> CaptureInput {
    CaptureInput {
        title: "论证中的条件".into(),
        url: "https://example.org/article".into(),
        author: "林青".into(),
        text: text.into(),
        scope: "full".into(),
        note: "不要外发的说明".into(),
        request_id: event_id(),
        ..Default::default()
    }
}

#[test]
fn reverse_drag_snaps_graphemes_and_skips_missing_blocks() {
    let blocks = ["e\u{301}中文", "未保存", "🌱条件"].map(|s| Block {
        kind: if s == "未保存" { "gap" } else { "paragraph" }.into(),
        text: s.into(),
        ..Default::default()
    });
    assert_eq!(
        reader::ranges(&blocks, (2, 4), (0, 1)),
        [
            Span {
                block: 0,
                start: 0,
                end: 9
            },
            Span {
                block: 2,
                start: 0,
                end: 4
            }
        ]
    );
    assert!(reader::ranges(&blocks, (2, 2), (2, 3)).is_empty())
}

#[gpui_kit::test]
fn quote_return_after_revision_change_and_undo(cx: &mut TestAppContext) {
    let (ws, v, _root) = crate::tests::interaction::setup(cx);
    let (db, r, original) = v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            let db = CaptureStore::open(&s.data_root).unwrap();
            let r = db
                .save(sample(
                    "开头不引用\n\n条件是 31 天。条件是 31 天。\n\n结尾不引用",
                ))
                .unwrap();
            let original = s.editor_session.read(cx).snapshot.text_string();
            s.open_captures(w, cx);
            (db, r, original)
        })
    });
    v.run_until_parked();
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.simulate_keystrokes("backspace delete ctrl-v ctrl-z");
    let sentence = "条件是 31 天。";
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            assert_eq!(s.editor_session.read(cx).snapshot.text_string(), original);
            assert_eq!(s.capture.article().summary.revision_id, r.revision_id);
            s.capture.select(vec![Span {
                block: 1,
                start: sentence.len(),
                end: sentence.len() * 2,
            }]);
            s.capture
                .comment
                .as_ref()
                .unwrap()
                .update(cx, |i, cx| i.set_value("核对样本量", w, cx));
            s.capture_mark(w, cx);
            let mark = s.capture.marks[0].clone();
            assert_eq!(mark.comment, "核对样本量");
            s.capture.select(mark.ranges);
        })
    });
    v.simulate_keystrokes("ctrl-enter");
    v.run_until_parked();
    v.simulate_keystrokes("escape escape");
    v.run_until_parked();
    let (point, selection, ids) = v.update(|_, cx| {
        let s = ws.read(cx);
        let e = s.editor_session.read(cx);
        let src = e.snapshot.text_string();
        assert!(src.contains(&original) && src.contains(sentence), "{src}");
        assert_eq!(src.matches(sentence).count(), 1);
        let anchors = db.citations(&r.source_id).unwrap();
        assert_eq!(anchors.len(), 1);
        let ids = HashSet::from([anchors[0].id.clone()]);
        assert_eq!(s.repo.citation_backlinks(&ids).unwrap().len(), 1);
        let md = writer_store::documents::read_document(s.repo.db_path(), &e.snapshot.id)
            .unwrap()
            .markdown;
        let export = delivery::export_cli(&s.repo, e.snapshot.id.clone()).unwrap();
        for text in [md, export] {
            assert!(text.contains(sentence) && text.contains("林青"), "{text}");
            for banned in [
                "writer-local://citation/",
                "核对样本量",
                "不要外发的说明",
                "开头不引用",
                "结尾不引用",
            ] {
                assert!(!text.contains(banned), "{text}")
            }
        }
        let proj = e.projection();
        let pos = ByteOffset(src.find("回到原句").unwrap() + 3);
        let (block, byte) = proj.source_to_display(pos);
        let leaf = &e.hit_map.leaves[&proj.blocks[block].leaf_key];
        let mut pt = leaf.position_for_index(byte);
        pt.y += leaf.line_height() * 0.5;
        (pt, e.selection, ids)
    });
    db.save(sample("条件是 39 天。")).unwrap();
    v.simulate_click(
        point,
        Modifiers {
            control: true,
            ..Default::default()
        },
    );
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert_eq!(s.capture.article().summary.revision_id, r.revision_id);
        assert_eq!(s.capture.selection[0].start, sentence.len());
    });
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert_eq!(s.overlay, OverlayMode::None);
        assert_eq!(s.editor_session.read(cx).selection, selection);
    });
    v.simulate_keystrokes("ctrl-z");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert_eq!(s.editor_session.read(cx).snapshot.text_string(), original);
        s.store.flush().unwrap();
        assert!(s.repo.citation_backlinks(&ids).unwrap().is_empty());
    });
}

#[gpui_kit::test]
fn fail_closed_on_changed_target_and_missing_source(cx: &mut TestAppContext) {
    let (ws, v, _root) = crate::tests::interaction::setup(cx);
    let db = v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            let db = CaptureStore::open(&s.data_root).unwrap();
            db.save(sample("原文")).unwrap();
            s.open_captures(w, cx);
            db
        })
    });
    v.run_until_parked();
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            let snap = s.editor_session.read(cx).snapshot.text_string();
            s.editor_session
                .update(cx, |e, _| e.set_selection(Selection::caret(ByteOffset(1))));
            s.capture.select(vec![Span {
                block: 0,
                start: 0,
                end: 6,
            }]);
            s.cite_here(w, cx);
            assert_eq!(snap, s.editor_session.read(cx).snapshot.text_string());
            assert!(s.capture.status.contains("变动"));
            let r = s.capture.article();
            let a = db
                .cite(&r.summary.revision_id, &s.capture.selection)
                .unwrap();
            s.leave_overlay(w, cx);
            db.set_trashed(&r.summary.source_id, true).unwrap();
            s.follow_capture(&a.id, w, cx);
            assert_eq!(s.overlay, OverlayMode::None);
            assert!(s.status_banner.contains("本机没有"));
        })
    });
}

#[gpui_kit::test]
fn literal_capture_cannot_forge_a_second_internal_link(cx: &mut TestAppContext) {
    let (ws, v, _root) = crate::tests::interaction::setup(cx);
    v.update(|w, cx| ws.update(cx, |s, cx| s.open_captures(w, cx)));
    v.run_until_parked();
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            let text = "++可见++ ||可见|| [假](writer-local://sheet/not-me) $fake$ (fn)";
            let r = s.capture.db().save(sample(text)).unwrap();
            let cleaned = s.capture.db().get(&r.source_id, None).unwrap();
            let text = &cleaned.blocks[0].text;
            assert!(!text.contains("writer-local://sheet/"));
            s.read_capture(
                &r.source_id,
                None,
                vec![Span {
                    block: 0,
                    start: 0,
                    end: text.len(),
                }],
                w,
                cx,
            )
        })
    });
    v.run_until_parked();
    v.simulate_keystrokes("ctrl-enter");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        let src = s.editor_session.read(cx).snapshot.text_string();
        let links = writer_core::xl::markdown_destinations(&src);
        assert_eq!(links.len(), 1, "{src}");
        assert!(src[links[0].clone()].starts_with("writer-local://citation/"));
    });
}

#[gpui_kit::test]
fn quote_to_a_new_inbox_note_is_one_edit(cx: &mut TestAppContext) {
    let (ws, v, _root) = crate::tests::interaction::setup(cx);
    let initial = v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            let db = CaptureStore::open(&s.data_root).unwrap();
            db.save(sample("可以单独引用的一句。")).unwrap();
            s.open_captures(w, cx);
            s.active_sheet_id.clone()
        })
    });
    v.run_until_parked();
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            s.capture.select(vec![Span {
                block: 0,
                start: 0,
                end: "可以单独引用".len(),
            }]);
            s.choose_note(w, cx)
        })
    });
    v.run_until_parked();
    let point = v.debug_bounds("cap-new-note").unwrap().center();
    v.simulate_click(point, Modifiers::default());
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert_ne!(initial, s.active_sheet_id);
        let note = &s.editor_session.read(cx).snapshot;
        assert_eq!(note.group_id.0, "inbox");
        assert!(note.text_string().contains("可以单独引用"));
        assert!(!note.text_string().contains("的一句"));
        assert_eq!(s.capture.citations.len(), 1);
    });
    v.simulate_keystrokes("escape escape ctrl-z");
    v.run_until_parked();
    v.update(|_, cx| {
        let s = ws.read(cx);
        assert_eq!(s.editor_session.read(cx).snapshot.text_string(), "");
    });
}

#[gpui_kit::test]
fn resume_and_reset_keep_returning_reader_on_the_same_row(cx: &mut TestAppContext) {
    let (ws, v, _root) = crate::tests::interaction::setup(cx);
    v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            let db = CaptureStore::open(&s.data_root).unwrap();
            let r = db.save(sample("上次读到这里")).unwrap();
            db.set_progress_at(&r.source_id, &r.revision_id, "reading", 0, 0)
                .unwrap();
            let mut newer = sample("另一篇");
            newer.url.push_str("-2");
            db.save(newer).unwrap();
            s.open_captures(w, cx);
        })
    });
    v.run_until_parked();
    for id in ["cap-view-unread", "cap-reset", "cap-resume"] {
        let button = v.debug_bounds(id).expect(id);
        v.simulate_click(button.center(), Modifiers::default());
        v.run_until_parked();
    }
    let id = v.update(|_, cx| {
        let a = ws.read(cx).capture.article();
        assert_eq!(a.blocks[0].text, "上次读到这里");
        a.summary.source_id.clone()
    });
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    v.update(|_, cx| {
        let p = &ws.read(cx).capture;
        assert_eq!(p.rows[p.selected].source_id, id);
        assert_eq!(p.rows.len(), 2)
    })
}

#[gpui_kit::test]
fn attaching_a_source_in_details_keeps_the_original_and_can_be_undone(cx: &mut TestAppContext) {
    let (ws, v, _root) = crate::tests::interaction::setup(cx);
    let (db, r) = v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            let db = CaptureStore::open(&s.data_root).unwrap();
            let mut saved = sample("临时收集的文字");
            saved.url.clear();
            let r = db.save(saved).unwrap();
            s.open_captures(w, cx);
            s.read_capture(&r.source_id, None, vec![], w, cx);
            (db, r)
        })
    });
    v.run_until_parked();
    let click = |v: &mut gpui_kit::VisualTestContext, id: &'static str| {
        let target = v.debug_bounds(id).expect(id).center();
        v.simulate_click(target, Modifiers::default());
        v.run_until_parked();
    };
    click(v, "cap-info");
    let url = "https://example.org/the-article";
    for address in ["https://t.cn/not-confirmed", url] {
        v.update(|w, cx| {
            ws.update(cx, |s, cx| {
                s.capture
                    .source_url
                    .as_ref()
                    .unwrap()
                    .update(cx, |f, cx| f.set_value(address, w, cx));
            })
        });
        v.run_until_parked();
        click(v, "cap-source-url");
        if address != url {
            v.update(|_, cx| {
                let p = &ws.read(cx).capture;
                assert!(p.page == Page::Details);
                assert!(p.status.contains("短链"), "{}", p.status);
                assert_eq!(&*p.source_url.as_ref().unwrap().read(cx).value(), address);
            });
        }
    }
    v.update(|_, cx| {
        let p = &ws.read(cx).capture;
        assert!(p.page == Page::Read, "{}", p.status);
        assert_eq!(p.article().summary.source_id, r.source_id);
        assert_eq!(p.article().summary.url, url);
        assert_eq!(p.article().summary.versions, 2);
        assert!(
            db.get(&r.source_id, Some(&r.revision_id))
                .unwrap()
                .summary
                .url
                .is_empty()
        );
    });
    click(v, "cap-info");
    click(v, "cap-undo");
    let original = db.get(&r.source_id, None).unwrap();
    assert_eq!(original.summary.revision_id, r.revision_id);
    assert!(original.summary.url.is_empty());
}

#[gpui_kit::test]
fn resume_uses_device_recency_even_beyond_the_first_page(cx: &mut TestAppContext) {
    let (ws, v, _root) = crate::tests::interaction::setup(cx);
    let (db, a, b) = v.update(|w, cx| {
        ws.update(cx, |s, cx| {
            let db = CaptureStore::open(&s.data_root).unwrap();
            let a = db.save(sample("上次实际读的文章")).unwrap();
            db.set_progress_at(&a.source_id, &a.revision_id, "reading", 0, 3)
                .unwrap();
            let mut later = sample("后来收藏");
            later.url.push_str("-new");
            let b = db.save(later).unwrap();
            db.set_progress_at(&b.source_id, &b.revision_id, "reading", 0, 3)
                .unwrap();
            for i in 0..PAGE_SIZE - 1 {
                let mut other = sample("未读");
                other.url.push_str(&format!("-{i}"));
                db.save(other).unwrap();
            }
            s.navigation.recent_captures = vec![a.source_id.clone(), b.source_id.clone()];
            s.open_captures(w, cx);
            (db, a, b)
        })
    });
    v.run_until_parked();
    v.update(|_, cx| {
        let p = &ws.read(cx).capture;
        assert!(p.has_next);
        assert_eq!(p.rows.len(), PAGE_SIZE);
        assert!(!p.rows.iter().any(|r| r.source_id == a.source_id));
        assert_eq!(p.resume.as_ref().unwrap().source_id, a.source_id);
    });
    let pos = v.debug_bounds("cap-resume").unwrap().center();
    v.simulate_click(pos, Modifiers::default());
    v.run_until_parked();
    v.update(|_, cx| assert_eq!(ws.read(cx).capture.article().summary.source_id, a.source_id));
    db.set_archived(&a.source_id, true).unwrap();
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    v.update(|_, cx| {
        let p = &ws.read(cx).capture;
        assert_eq!(p.rows.len(), PAGE_SIZE);
        assert!(!p.has_next);
        assert_eq!(p.resume.as_ref().unwrap().source_id, b.source_id);
    });
}
