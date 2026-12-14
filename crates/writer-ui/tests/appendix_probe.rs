use gpui_kit::{
    AnyElement, App, Bounds, Context, Element, ElementId, GlobalElementId, InspectorElementId,
    LayoutId, Pixels, Render, TestAppContext, Window,
    base::input::{InlineToken, InputContent},
    base::text::editor_host::*,
    div,
    prelude::*,
    px,
};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

#[test]
fn appendix_a1_compound_token_boundaries() {
    let s = "中👩‍👧(fn)尾";
    let i = s.find("(fn)").expect("(fn) marker must exist");
    let content = InputContent::new(s)
        .with_token(i..i + 4, InlineToken::new("F1", "(fn)").with_label("＊"))
        .expect("valid grapheme range should accept token");
    assert_eq!(content.tokens().len(), 1);
    assert!(
        InputContent::new(s)
            .with_token(3..7, InlineToken::new("X", "👩"))
            .is_err(),
        "splitting a ZWJ grapheme cluster must be rejected"
    );
}

type Out = Rc<RefCell<HashMap<u64, LeafGeometry>>>;

struct Host(Out);

struct LayoutCapture(Option<AnyElement>, Out);

impl Element for LayoutCapture {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        w: &mut Window,
        c: &mut App,
    ) -> (LayoutId, AnyElement) {
        let mut v = self.0.take().unwrap();
        (v.request_layout(w, c), v)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        v: &mut AnyElement,
        w: &mut Window,
        c: &mut App,
    ) {
        let (_, map) = collect_leaf_geometry(HashMap::new(), || v.prepaint(w, c));
        self.1.replace(map);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        v: &mut AnyElement,
        _: &mut (),
        w: &mut Window,
        c: &mut App,
    ) {
        v.paint(w, c)
    }
}

impl Render for Host {
    fn render(&mut self, w: &mut Window, c: &mut Context<Self>) -> impl IntoElement {
        let mut p = Paragraph::default().with_leaf_key(77);
        p.push(InlineNode::new("中A🙂尾"));
        let b = BlockNode::Paragraph(p);
        let elem = b.render_with_id(
            "para-77",
            FlowPosition::at(&[&b], 0, true),
            &RenderContext::from_app(c),
            w,
            c,
        );
        LayoutCapture(
            Some(div().w(px(400.)).child(elem).into_any_element()),
            self.0.clone(),
        )
    }
}

#[gpui_kit::test]
fn appendix_a2_host_roundtrip(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let out = Out::default();
    let (_, vcx) = cx.add_window_view(|_, _| Host(out.clone()));
    vcx.run_until_parked();
    vcx.update(|w, c| w.draw(c).clear(c));
    vcx.run_until_parked();
    let captured = out.borrow();
    let m = captured
        .get(&77)
        .expect("leaf geometry 77 must be captured");
    assert_eq!(m.len(), 11);
    for i in [0, 3, 4, 8, 11] {
        let xy = m.position_for_index(i);
        assert_eq!(m.index_for_position(xy), i);
    }
}
