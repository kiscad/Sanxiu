//! Mermaid previews share the same editable source and selection as code blocks.
use gpui_kit::{AppContext, Entity, TestAppContext, VisualTestContext, px, size};
use sanxiu_core::{ByteOffset, GroupId, Selection, SheetId, SheetSnapshot};
use sanxiu_ui::{
    editor_element::{EditorView, init_editor_keybindings},
    editor_session::EditorSession,
};

fn sheet(id: &str, text: &str) -> SheetSnapshot {
    SheetSnapshot::new(SheetId(id.into()), GroupId("g".into()), text)
}

fn setup<'a>(
    cx: &'a mut TestAppContext,
    text: &str,
) -> (
    Entity<EditorSession>,
    Entity<EditorView>,
    &'a mut VisualTestContext,
) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        init_editor_keybindings(cx);
    });
    let s = cx.new(|cx| EditorSession::new(sheet("s", text), cx));
    let (view, v) = cx.add_window_view(|_, cx| EditorView::new_observing(s.clone(), 520., cx));
    v.simulate_resize(size(px(680.), px(560.)));
    v.update(|w, cx| w.focus(&s.read(cx).focus_handle.clone(), cx));
    redraw(v);
    (s, view, v)
}

fn redraw(v: &mut VisualTestContext) {
    // Allow both the background layout and the resulting editor reflow to settle.
    for _ in 0..3 {
        v.run_until_parked();
        v.update(|w, cx| w.draw(cx).clear(cx));
    }
}

fn click(v: &mut VisualTestContext, selector: &'static str) {
    let bounds = v
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    v.simulate_click(bounds.center(), Default::default());
    redraw(v);
}

#[gpui_kit::test]
fn diagram_only_sheet_previews_at_both_edges_and_refreshes_after_edits(cx: &mut TestAppContext) {
    let src = "```mermaid\nflowchart TD\nA --> B\n```";
    let (s, _, v) = setup(cx, src);
    assert!(v.debug_bounds("mermaid-0").is_some());
    v.simulate_keystrokes("down");
    redraw(v);
    assert!(v.debug_bounds("code-card-0").is_some());
    v.simulate_keystrokes("ctrl-home");
    redraw(v);
    click(v, "mermaid-0");
    assert!(v.debug_bounds("code-card-0").is_some());
    v.update(|_, cx| {
        assert_eq!(
            s.read(cx).selection,
            Selection::caret(ByteOffset(src.find("flowchart").unwrap()))
        );
        assert_eq!(s.read(cx).projection().ime_text(src), src);
    });
    v.simulate_keystrokes("home x ctrl-end");
    redraw(v);
    assert!(v.debug_bounds("mermaid-error-0").is_some());
    assert!(v.debug_bounds("mermaid-0").is_none());
    v.update(|_, cx| {
        assert_eq!(
            s.read(cx).snapshot.text_string(),
            src.replace("flowchart", "xflowchart")
        )
    });
    v.simulate_keystrokes("ctrl-z ctrl-end");
    redraw(v);
    assert!(v.debug_bounds("mermaid-0").is_some());
    v.update(|_, cx| assert_eq!(s.read(cx).snapshot.text_string(), src));
    v.simulate_keystrokes("up");
    redraw(v);
    assert!(v.debug_bounds("code-card-0").is_some());
}

#[gpui_kit::test]
fn expanded_view_fits_and_zooms_without_editing_the_sheet(cx: &mut TestAppContext) {
    let src = "Title\n```mermaid\nflowchart TD\nA --> B --> C --> D --> E --> F --> G --> H --> I --> J\n```";
    let (s, _, v) = setup(cx, src);
    let preview = v.debug_bounds("mermaid-card-1").unwrap();
    assert!(preview.size.width <= px(520.) && preview.size.height < px(450.));
    v.simulate_resize(size(px(440.), px(360.)));
    redraw(v);
    let narrow = v.debug_bounds("mermaid-card-1").unwrap();
    assert!(narrow.size.width < preview.size.width);
    assert!(narrow.size.height < preview.size.height);
    v.simulate_resize(size(px(680.), px(560.)));
    redraw(v);
    click(v, "mermaid-expand-1");
    let fit = v.debug_bounds("mermaid-zoomed").unwrap();
    assert!(fit.left() >= px(0.) && fit.top() >= px(0.));
    assert!(fit.right() <= px(680.) && fit.bottom() <= px(560.));
    v.simulate_keystrokes("x =");
    redraw(v);
    assert!(v.debug_bounds("mermaid-zoomed").unwrap().size.height > fit.size.height);
    v.simulate_keystrokes("0");
    redraw(v);
    assert_eq!(v.debug_bounds("mermaid-zoomed").unwrap().size, fit.size);
    v.simulate_keystrokes("escape");
    redraw(v);
    assert!(v.debug_bounds("mermaid-viewer").is_none());
    v.update(|_, cx| assert_eq!(s.read(cx).snapshot.text_string(), src));
    v.simulate_keystrokes("x");
    v.update(|_, cx| assert_eq!(s.read(cx).snapshot.text_string(), format!("x{src}")));
}

#[gpui_kit::test]
fn list_item_renders_as_diagram_and_respects_preview_preference(cx: &mut TestAppContext) {
    let src =
        "Intro\n- Parent\n  - ```Mermaid\n    classDiagram\n    Animal <|-- Duck\n    ```\nAfter";
    let (s, view, v) = setup(cx, src);
    assert!(v.debug_bounds("mermaid-2").is_some());
    v.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.show_math_image_preview = false;
            cx.notify();
        });
    });
    redraw(v);
    assert!(v.debug_bounds("mermaid-2").is_none());
    assert!(v.debug_bounds("code-card-2").is_some());
    v.update(|_, cx| assert_eq!(s.read(cx).projection().ime_text(src), src));
}

#[gpui_kit::test]
fn incomplete_invalid_and_unrelated_fences_remain_code(cx: &mut TestAppContext) {
    let src = "Intro\n```mermaid\nflowchart LR\nA -->\n```\n```rust\nfn main() {}\n```\n```mermaid\nflowchart TD\nA --> B";
    let (s, _, v) = setup(cx, src);
    for name in ["code-card-1", "code-card-5", "code-card-8"] {
        assert!(v.debug_bounds(name).is_some());
    }
    assert!(v.debug_bounds("mermaid-error-1").is_some());
    for name in [
        "mermaid-1",
        "mermaid-5",
        "mermaid-8",
        "mermaid-error-5",
        "mermaid-error-8",
    ] {
        assert!(v.debug_bounds(name).is_none());
    }
    v.update(|_, cx| assert_eq!(s.read(cx).projection().ime_text(src), src));
}

#[gpui_kit::test]
fn clicking_neighbor_diagram_activates_its_source_sheet(cx: &mut TestAppContext) {
    let src = "Second\n```mermaid\nflowchart LR\nA --> B\n```";
    let (s, view, v) = setup(cx, "First");
    let second = sheet("second", src);
    v.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.set_stream_snapshots(vec![sheet("s", "First"), second.clone()]);
            let active = s.clone();
            view.set_on_activate_sheet(move |id, above, _, cx| {
                assert_eq!(id, second.id);
                assert!(!above);
                active.update(cx, |s, cx| {
                    s.switch_sheet(second.clone());
                    cx.notify();
                });
            });
            cx.notify();
        });
    });
    redraw(v);
    click(v, "mermaid-1");
    v.update(|_, cx| {
        let active = s.read(cx);
        assert_eq!(active.snapshot.id.0, "second");
        assert_eq!(
            active.selection,
            Selection::caret(ByteOffset(src.find("flowchart").unwrap()))
        );
    });
    assert!(v.debug_bounds("code-card-1").is_some());
}

#[gpui_kit::test]
fn search_keyboard_navigation_and_selection_reveal_source(cx: &mut TestAppContext) {
    let src = "Title\n```mermaid\nflowchart LR\nA --> B\n```\nAfter";
    let (s, _, v) = setup(cx, src);
    assert!(v.debug_bounds("mermaid-1").is_some());
    v.update(|_, cx| {
        s.update(cx, |s, cx| {
            let found = src.find("flowchart").unwrap();
            s.find_ranges.push(found..found + "flowchart".len());
            cx.notify();
        });
    });
    redraw(v);
    assert!(v.debug_bounds("code-card-1").is_some());
    v.update(|_, cx| {
        s.update(cx, |s, cx| {
            s.find_ranges.clear();
            cx.notify();
        });
    });
    redraw(v);
    assert!(v.debug_bounds("mermaid-1").is_some());
    v.simulate_keystrokes("down");
    redraw(v);
    assert!(v.debug_bounds("code-card-1").is_some());
    assert!(v.debug_bounds("mermaid-expand-1").is_some());
    v.update(|_, cx| {
        let editor = s.read(cx);
        assert_eq!(
            editor
                .projection()
                .source_to_display(editor.selection.head)
                .0,
            2
        );
    });
    v.simulate_keystrokes("ctrl-end");
    redraw(v);
    assert!(v.debug_bounds("mermaid-1").is_some());
    v.simulate_keystrokes("ctrl-a");
    redraw(v);
    assert!(v.debug_bounds("mermaid-1").is_none());
    v.update(|_, cx| assert_eq!(s.read(cx).selected_text(), src));
}
