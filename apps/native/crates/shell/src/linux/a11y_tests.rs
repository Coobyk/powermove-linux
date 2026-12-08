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

fn runs_of<'a>(tree: &'a TreeUpdate, parent: &Node) -> Vec<(NodeId, &'a Node)> {
    parent
        .children()
        .iter()
        .filter_map(|id| tree.nodes.iter().find(|(n, _)| n == id).map(|(n, node)| (*n, node)))
        .filter(|(_, node)| node.role() == Role::TextRun)
        .collect()
}

#[gpui::test]
fn text_fields_publish_runs_caret_and_take_selection(cx: &mut TestAppContext) {
    use gpui::accesskit::{TextPosition, TextSelection};
    let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
    let window = cx.add_window(|window, cx| {
        let t = tokens.clone();
        let name = cx.new(|cx| TextField::new(TextKind::Primary, "Project name", "Café trip", t.clone(), window, cx));
        let password = cx.new(|cx| {
            let mut f = TextField::new(TextKind::Primary, "Password", "hunter2", t.clone(), window, cx);
            f.set_secure(true);
            f
        });
        let off = json!(false);
        let switch = cx.new(|cx| NativeControl::new(spec(Kind::Switch, "Snap", "", &off, vec![]), &t, window, cx));
        let half = json!(0.5);
        let slider = cx.new(|cx| NativeControl::new(spec(Kind::Slider, "Volume", "", &half, vec![]), &t, window, cx));
        let first = json!(0);
        let segments = cx.new(|cx| {
            NativeControl::new(spec(Kind::Segmented, "Scale", "", &first, vec![json!({"label": "Fit"})]), &t, window, cx)
        });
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
    let runs = runs_of(&tree, name);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].1.value(), Some("Café trip"));
    assert_eq!(runs[0].1.character_lengths(), [1, 1, 1, 2, 1, 1, 1, 1, 1]);
    assert_eq!(runs[0].1.word_starts(), [0, 5]);
    let caret = |tree: &TreeUpdate| node(tree, "Project name").1.text_selection().copied().expect("a selection");
    assert_eq!(caret(&tree).focus.character_index, 9, "the caret rests at the end");
    let (_, password) = node(&tree, "Password");
    assert_eq!(runs_of(&tree, password)[0].1.value(), Some("•••••••"), "a secure field's runs are masked");

    // The screen reader moves the caret, then selects everything and types.
    let run = runs[0].0;
    let at = |i| TextPosition { node: run, character_index: i };
    cx.update_window(any, |_, window, cx| {
        let selection = TextSelection { anchor: at(4), focus: at(4) };
        window.perform_a11y_action(name_id, Action::SetTextSelection, Some(ActionData::SetTextSelection(selection)), cx)
    })
    .unwrap();
    let tree = draw(cx);
    assert_eq!(caret(&tree).focus.character_index, 4);
    cx.update_window(any, |_, window, cx| {
        window.perform_a11y_action(name_id, Action::ReplaceSelectedText, Some(ActionData::Value(" day".into())), cx)
    })
    .unwrap();
    let tree = draw(cx);
    assert_eq!(node(&tree, "Project name").1.value(), Some("Café day trip"));
    assert_eq!(caret(&tree).focus.character_index, 8);
    let run = runs_of(&tree, node(&tree, "Project name").1)[0].0;
    let at = |i| TextPosition { node: run, character_index: i };
    cx.update_window(any, |_, window, cx| {
        let selection = TextSelection { anchor: at(0), focus: at(13) };
        window.perform_a11y_action(name_id, Action::SetTextSelection, Some(ActionData::SetTextSelection(selection)), cx)
    })
    .unwrap();
    let tree = draw(cx);
    let selection = caret(&tree);
    assert_eq!((selection.anchor.character_index, selection.focus.character_index), (0, 13));
}

#[test]
fn multiline_text_splits_into_line_runs() {
    let runs = crate::text::text_runs_for_tests("one\ntwo\n");
    assert_eq!(runs, ["one\n", "two\n", ""]);
    assert_eq!(crate::text::text_runs_for_tests(""), [""]);
}

#[gpui::test]
fn announcements_are_polite_live_leaves_of_the_root(cx: &mut TestAppContext) {
    let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
    let (_field, cx) = cx.add_window_view(|window, cx| TextField::new(TextKind::Primary, "Title", "", tokens, window, cx));
    let tree = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.a11y_tree().cloned().expect("a tree")
        })
    };
    cx.update(|window, _| window.simulate_a11y_activation());
    gpui::a11y_announce("Moved “Trip” to the Trash");
    let first = tree(cx);
    let (id, spoken) = node(&first, "Moved “Trip” to the Trash");
    assert_eq!(spoken.live(), Some(gpui::accesskit::Live::Polite));
    let root = first.nodes.iter().find(|(n, _)| *n == first.tree.as_ref().unwrap().root).unwrap();
    assert!(root.1.children().contains(&id));
    gpui::a11y_announce("Moved “Trip” to the Trash");
    let again = tree(cx);
    assert_ne!(node(&again, "Moved “Trip” to the Trash").0, id, "a repeat is a new node, so it is spoken again");
}

#[gpui::test]
fn input_method_candidates_follow_the_caret(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler as _;
    let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
    let (field, cx) = cx.add_window_view(|window, cx| TextField::new(TextKind::Primary, "Title", "Caf", tokens, window, cx));
    cx.update(|window, cx| {
        field.update(cx, |f, cx| {
            let element = gpui::Bounds::new(gpui::point(gpui::px(100.), gpui::px(50.)), gpui::size(gpui::px(300.), gpui::px(28.)));
            let start = f.bounds_for_range(0..0, element, window, cx).unwrap();
            let after = f.bounds_for_range(3..3, element, window, cx).unwrap();
            assert!(start.origin.x >= element.origin.x && start.origin.x < after.origin.x, "{start:?} {after:?}");
            assert!(element.contains(&after.origin) && after.bottom() <= element.bottom());
        })
    });
}

#[gpui::test]
fn search_controls_publish_their_text_as_runs(cx: &mut TestAppContext) {
    let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
    let query = json!("road trip");
    let (_search, cx) = cx.add_window_view(|window, cx| {
        NativeControl::new(spec(Kind::Search, "Search projects", "", &query, vec![]), &tokens, window, cx)
    });
    cx.update(|window, _| window.simulate_a11y_activation());
    let tree = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        window.a11y_tree().cloned().expect("a tree")
    });
    let (_, search) = node(&tree, "Search projects");
    assert_eq!(search.role(), Role::SearchInput);
    let runs = runs_of(&tree, search);
    assert_eq!(runs.iter().map(|(_, r)| r.value().unwrap_or_default()).collect::<Vec<_>>(), ["road trip"]);
    assert_eq!(search.text_selection().map(|s| s.focus.character_index), Some(9));
}
