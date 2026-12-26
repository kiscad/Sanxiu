//! Exercise real font fallback and wrapping in GPUI's headless Linux backend.
//! The usual no-op text system gives every scalar the same advance.
#![cfg(target_os = "linux")]
use gpui_kit::{
    AppContext, EntityInputHandler, TestAppContext, TestDispatcher, VisualTestContext, px,
};
use writer_core::{ByteOffset, GroupId, SheetId, SheetSnapshot};
use writer_ui::{editor_element::EditorView, editor_session::EditorSession};

fn draw(v: &mut VisualTestContext) {
    v.run_until_parked();
    v.update(|w, c| w.draw(c).clear(c));
}

#[test]
fn changing_cjk_keeps_latin_advances_and_inherited_fallbacks() {
    use writer_ui::code_highlight::{body_text_style, installed_cjk_fonts, installed_latin_fonts};

    let Some(cjk) = installed_cjk_fonts().first() else {
        // No Chinese font to compare on minimal Linux installations.
        return;
    };
    let inherited = gpui_kit::TextStyle {
        font_fallbacks: Some(gpui_kit::FontFallbacks::from_fonts(vec![
            "Noto Color Emoji".into(),
            cjk.clone(),
        ])),
        ..Default::default()
    };
    let base = body_text_style(inherited.clone(), None, None);
    let mixed = body_text_style(inherited, Some("System Default"), Some(cjk));
    assert_eq!(mixed.font_family, base.font_family);
    assert_eq!(
        mixed.font_fallbacks.as_ref().unwrap().fallback_list(),
        &[cjk.as_str(), "Noto Color Emoji"]
    );
    assert!(!installed_latin_fonts().contains(cjk));

    let backend = gpui_kit::platform::current_platform(true);
    let mut cx =
        TestAppContext::build_with_text_system(TestDispatcher::new(0), None, backend.text_system());
    cx.update(gpui_kit::init);
    let latin = "Designing Text 123";
    let src = format!("中文{latin}排版");
    let snap = SheetSnapshot::new(SheetId("mixed".into()), GroupId("g".into()), &src);
    let session = cx.new(|c| EditorSession::new(snap, c));
    let (editor, v) =
        cx.add_window_view(|_, c| EditorView::new_observing(session.clone(), 600., c));
    let mut advances = |family: Option<String>| {
        v.update(|_, c| {
            editor.update(c, |editor, c| {
                editor.font_cjk = family;
                c.notify();
            })
        });
        draw(v);
        v.update(|_, c| {
            let leaf = &session.read(c).hit_map.leaves[&1000];
            let start = "中文".len();
            (start..start + latin.len())
                .map(|i| leaf.position_for_index(i + 1).x - leaf.position_for_index(i).x)
                .collect::<Vec<_>>()
        })
    };
    let before = advances(None);
    let after = advances(Some(cjk.clone()));
    for (a, b) in before.iter().zip(&after) {
        assert!((*a - *b).abs() < px(0.01), "{a:?} vs {b:?}");
    }
}

#[test]
fn han_spacing_preserves_wrapping_hit_targets_clipboard_and_composition() {
    let backend = gpui_kit::platform::current_platform(true);
    let mut cx =
        TestAppContext::build_with_text_system(TestDispatcher::new(0), None, backend.text_system());
    cx.update(|c| {
        gpui_kit::init(c);
        writer_ui::editor_element::init_editor_keybindings(c);
    });
    let src = "学学学学 ABC，知识（回顾）学学学学学习知识学习知识学习知识学习知识学习知识学习知识\n学\n学学\n学学 $x$ 学学";
    let snap = SheetSnapshot::new(SheetId("tracking".into()), GroupId("g".into()), src);
    let s = cx.new(|c| EditorSession::new(snap, c));
    let (editor, v) = cx.add_window_view(|_, c| EditorView::new_observing(s.clone(), 260., c));
    v.update(|w, c| w.focus(&s.read(c).focus_handle.clone(), c));
    draw(v);
    v.update(|_, c| {
        let em = editor.read(c).font_size_px;
        let session = s.read(c);
        let p = session.projection();
        assert_eq!(p.ime_text(src), src);
        let leaves = &session.hit_map.leaves;
        let single = &leaves[&1001];
        let pair = &leaves[&1002];
        let width = single.position_for_index(3).x - single.position_for_index(0).x;
        let diff = pair.position_for_index(3).x - pair.position_for_index(0).x - width;
        assert!((diff - px(em * 0.04)).abs() < px(0.035), "{diff:?} at {em}");
        let leaf = &leaves[&1000];
        let mut y = leaf.position_for_index(0).y;
        let mut wraps = 0;
        for (i, ch) in p.blocks[0].display_text.char_indices() {
            let mut pt = leaf.position_for_index(i);
            if y != pt.y {
                wraps += 1;
                assert!(!"）。，".contains(ch));
                assert!(!src[..i].ends_with('（'));
                y = pt.y;
            }
            pt.y += px(2.);
            assert_eq!(leaf.index_for_position(pt), i, "{i} {ch} at {pt:?}");
            assert_eq!(
                session.hit_test(session.hit_map.generation, pt).unwrap().0,
                ByteOffset(i)
            );
        }
        assert!(wraps > 0);
        assert_eq!(leaf.len(), p.blocks[0].display_text.len());
        let eq = &leaves[&1003];
        let mut at = eq.position_for_index(7);
        at.x += px(3.);
        at.y += px(3.);
        assert_eq!(eq.atom_at(at), Some(7..10));
        assert_eq!(eq.len(), p.blocks[3].display_text.len());
    });
    let at = v.update(|_, c| {
        let geometry = &s.read(c).hit_map.leaves[&1000];
        let mut at = geometry.position_for_index(3);
        at.x -= px(0.25);
        at.y += px(4.);
        at
    });
    v.simulate_click(at, Default::default());
    draw(v);
    v.update(|w, c| {
        s.update(c, |s, c| {
            assert_eq!(s.selection.head, ByteOffset(3));
            assert_eq!(s.character_index_for_point(at, w, c), Some(1));
            s.move_right(true);
            s.move_right(true);
            assert_eq!(s.selected_text(), "学学");
            assert!(s.copy_or_cut(false, c));
            assert_eq!(
                c.read_from_clipboard().unwrap().text().as_deref(),
                Some("学学")
            );
            s.move_right(false);
            assert_eq!(s.selection.head, ByteOffset(9));
            s.move_vertical(1, false);
            assert!(s.selection.head.0 > 9);
            s.move_vertical(-1, false);
            assert_eq!(s.selection.head, ByteOffset(9));
            s.replace_and_mark_text_in_range(None, "ni", Some(2..2), w, c);
            assert_eq!(s.marked_text_range(w, c), Some(3..5));
        });
    });
    draw(v);
    v.update(|w, c| {
        s.update(c, |s, c| {
            assert_eq!(
                s.text_for_range(0..5, &mut None, w, c).as_deref(),
                Some("学学学ni")
            );
            let rect = s.bounds_for_range(5..5, Default::default(), w, c).unwrap();
            assert_eq!(rect.origin, s.hit_map.leaves[&1000].position_for_index(11));
            assert_eq!(s.snapshot.text_string(), src);
            s.replace_text_in_range(None, "你", w, c);
            let mut expected = src.to_owned();
            expected.insert(9, '你');
            assert_eq!(s.snapshot.text_string(), expected);
            assert!(s.undo());
            assert_eq!(s.snapshot.text_string(), src);
            c.notify();
        });
    });
    draw(v);
    v.update(|_, c| assert_eq!(s.read(c).projection().ime_text(src), src));
    // Changes to the primary family and to the point size must not lock
    // spacing to the pixel size or fallback chain of the preceding frame.
    v.update(|_, c| {
        editor.update(c, |editor, c| {
            editor.font_cjk = writer_ui::code_highlight::installed_cjk_fonts()
                .first()
                .cloned();
            editor.font_latin = writer_ui::code_highlight::default_body_font();
            editor.font_size_px = 22.;
            c.notify();
        });
    });
    draw(v);
    v.update(|_, c| {
        let leaves = &s.read(c).hit_map.leaves;
        let first_advance =
            |i| leaves[&i].position_for_index(3).x - leaves[&i].position_for_index(0).x;
        assert!((first_advance(1002) - first_advance(1001) - px(0.88)).abs() < px(0.035));
    });
}
