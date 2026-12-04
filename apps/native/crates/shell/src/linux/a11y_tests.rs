//! The Linux fallback controls in GPUI's accessibility tree (what AT-SPI
//! clients read through AccessKit): roles, names, states and actions.
use crate::{
    native_control::{ControlSpec, Kind, NativeControl},
    text::{TextEvent, TextField, TextKind},
};
use gpui::{
    AnyWindowHandle, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, TestAppContext, Window,
    accesskit::{Action, ActionData, Node, NodeId, Role, Toggled, TreeUpdate},
    div,
};
use serde_json::{Value, json};
use std::{cell::RefCell, rc::Rc};

struct Form {
    name: Entity<TextField>,
    password: Entity<TextField>,
    switch: Entity<NativeControl>,
    slider: Entity<NativeControl>,
    segments: Entity<NativeControl>,
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.name.clone())
            .child(self.password.clone())
            .child(self.switch.clone())
            .child(self.slider.clone())
            .child(self.segments.clone())
    }
}

fn spec<'a>(kind: Kind, label: &'a str, id: &'a str, value: &'a Value, options: Vec<Value>) -> ControlSpec<'a> {
    ControlSpec {
        kind,
        label,
        identifier: id,
        value,
        options,
        disabled: false,
        default: false,
        destructive: false,
        inline: false,
        quiet: false,
        pull: false,
        tint: None,
        symbol: None,
        glass: false,
        well: false,
    }
}

fn node<'a>(tree: &'a TreeUpdate, label: &str) -> (NodeId, &'a Node) {
    tree.nodes
        .iter()
        .find(|(_, node)| node.label() == Some(label))
        .map(|(id, node)| (*id, node))
        .unwrap_or_else(|| panic!("no node labelled {label}"))
}

#[gpui::test]
fn fallback_controls_are_named_roled_and_operable(cx: &mut TestAppContext) {
    let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
    let sent: Rc<RefCell<Vec<(&'static str, Value)>>> = Rc::default();
    let typed: Rc<RefCell<Vec<String>>> = Rc::default();
    let window = cx.add_window(|window, cx| {
        let t = tokens.clone();
        let name = cx.new(|cx| {
            let mut f = TextField::new(TextKind::Primary, "Project name", "Trip", t.clone(), window, cx);
            f.set_placeholder("Untitled");
            f
        });
        let password = cx.new(|cx| {
            let mut f = TextField::new(TextKind::Primary, "Password", "hunter2", t.clone(), window, cx);
            f.set_secure(true);
            f
        });
        let off = json!(false);
        let switch = cx.new(|cx| NativeControl::new(spec(Kind::Switch, "Snap", "settings.snap", &off, vec![]), &t, window, cx));
        let half = json!(0.5);
        let slider = cx.new(|cx| {
            NativeControl::new(spec(Kind::Slider, "Volume", "", &half, vec![json!({"min": 0, "max": 1, "step": 0.25})]), &t, window, cx)
        });
        let first = json!(0);
        let segments = cx.new(|cx| {
            let options = vec![json!({"label": "Fit"}), json!({"label": "Fill"})];
            NativeControl::new(spec(Kind::Segmented, "Scale", "", &first, options), &t, window, cx)
        });
        for (which, control) in [("switch", &switch), ("slider", &slider), ("segments", &segments)] {
            let sent = sent.clone();
            cx.subscribe(control, move |_, _, value: &Value, _| sent.borrow_mut().push((which, value.clone())))
                .detach();
        }
        let typed = typed.clone();
        cx.subscribe(&name, move |_, _, event: &TextEvent, _| {
            if let TextEvent::Committed(text) = event {
                typed.borrow_mut().push(text.clone())
            }
        })
        .detach();
        Form { name, password, switch, slider, segments }
    });
    let any: AnyWindowHandle = window.into();
    let draw = |cx: &mut TestAppContext| {
        cx.update_window(any, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.a11y_tree().cloned().expect("a tree")
        })
        .unwrap()
    };
    cx.update_window(any, |_, window, _| window.simulate_a11y_activation()).unwrap();
    let tree = draw(cx);

    let (name_id, name) = node(&tree, "Project name");
    assert_eq!(name.role(), Role::TextInput);
    assert_eq!(name.value(), Some("Trip"));
    assert_eq!(name.placeholder(), Some("Untitled"));
    assert!(name.supports_action(Action::Focus));
    let (_, password) = node(&tree, "Password");
    assert_eq!(password.role(), Role::PasswordInput);
    assert_eq!(password.value(), Some("•••••••"), "a secure field never speaks its text");

    let (switch_id, switch) = node(&tree, "Snap");
    assert_eq!(switch.role(), Role::Switch);
    assert_eq!(switch.toggled(), Some(Toggled::False));
    assert_eq!(switch.author_id(), Some("settings.snap"));
    assert!(switch.supports_action(Action::Click));
    let (slider_id, slider) = node(&tree, "Volume");
    assert_eq!(slider.role(), Role::Slider);
    assert_eq!((slider.min_numeric_value(), slider.numeric_value(), slider.max_numeric_value()), (Some(0.), Some(0.5), Some(1.)));
    let (_, segments) = node(&tree, "Scale");
    assert_eq!(segments.role(), Role::RadioGroup);
    assert_eq!(segments.value(), Some("Fit"));

    // A screen reader presses the switch and steps the slider.
    cx.update_window(any, |_, window, cx| {
        window.perform_a11y_action(switch_id, Action::Click, None, cx);
        window.perform_a11y_action(slider_id, Action::Increment, None, cx);
    })
    .unwrap();
    assert_eq!(*sent.borrow(), [("switch", json!(true)), ("slider", json!(0.75))]);
    let tree = draw(cx);
    assert_eq!(node(&tree, "Snap").1.toggled(), Some(Toggled::True));
    assert_eq!(node(&tree, "Volume").1.numeric_value(), Some(0.75));

    // Focus by the screen reader starts editing; Set Value commits.
    cx.update_window(any, |_, window, cx| window.perform_a11y_action(name_id, Action::Focus, None, cx)).unwrap();
    let tree = draw(cx);
    assert_eq!(tree.focus, name_id);
    cx.update_window(any, |_, window, cx| {
        window.perform_a11y_action(name_id, Action::SetValue, Some(ActionData::Value("Road trip".into())), cx)
    })
    .unwrap();
    assert_eq!(*typed.borrow(), ["Road trip"]);
    assert_eq!(node(&draw(cx), "Project name").1.value(), Some("Road trip"));

    // Tab walks the fields and controls in reading order.
    let mut order = vec![];
    for _ in 0..5 {
        cx.update_window(any, |_, window, cx| window.focus_next(cx)).unwrap();
        let tree = draw(cx);
        let focused = tree.nodes.iter().find(|(id, _)| *id == tree.focus).and_then(|(_, n)| n.label().map(str::to_owned));
        order.push(focused.unwrap_or_default());
    }
    assert_eq!(order, ["Password", "Snap", "Volume", "Scale", "Project name"]);
}

#[gpui::test]
fn input_methods_compose_in_place(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler as _;
    let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
    let (field, cx) = cx.add_window_view(|window, cx| TextField::new(TextKind::Primary, "Title", "Caf", tokens, window, cx));
    cx.update(|window, cx| {
        field.update(cx, |f, cx| {
            f.begin_editing(cx);
            f.replace_and_mark_text_in_range(None, "´", None, window, cx);
            assert_eq!(f.value(), "Caf´");
            assert_eq!(f.marked_text_range(window, cx), Some(3..4));
            f.replace_text_in_range(None, "é", window, cx);
            assert_eq!(f.value(), "Café");
            assert_eq!(f.marked_text_range(window, cx), None);
            f.replace_text_in_range(None, "😀", window, cx);
            let mut adjusted = None;
            assert_eq!(f.text_for_range(4..6, &mut adjusted, window, cx).as_deref(), Some("😀"));
            assert_eq!(adjusted, Some(4..6));
        })
    });
}
