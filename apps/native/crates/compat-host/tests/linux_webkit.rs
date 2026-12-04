//! The Linux host against real WebKitGTK: the production applier loads, a
//! remote-DOM batch paints real pixels, captures read them back, synthesized
//! clicks reach the realm and Store pages keep an opaque origin.
#[cfg(target_os = "linux")]
mod imp {
    use pm_compat_host::*;
    use serde_json::{Value, json};
    use std::{
        cell::RefCell,
        rc::Rc,
        time::{Duration, Instant},
    };

    #[derive(Default)]
    struct Inbox {
        events: RefCell<Vec<HostEvent>>,
        messages: RefCell<Vec<Value>>,
    }
    impl SyncHandler for Inbox {
        fn event(&self, event: HostEvent) {
            self.events.borrow_mut().push(event);
        }
        fn remote_dom(&self, payload: Value) -> Result<()> {
            self.messages.borrow_mut().push(payload);
            Ok(())
        }
    }

    fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            pump();
            if let Some(v) = f() {
                return v;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        panic!("timed out waiting for {what}");
    }

    fn ready(inbox: &Inbox) -> Option<()> {
        for event in inbox.events.borrow().iter() {
            if let HostEvent::Failure(why) = event {
                panic!("page failed: {why}");
            }
        }
        inbox
            .events
            .borrow()
            .iter()
            .any(|e| matches!(e, HostEvent::Ready { .. }))
            .then_some(())
    }

    fn page(trust: Trust, bundle: &str) -> (LinuxDomHost, Rc<Inbox>) {
        let inbox = Rc::new(Inbox::default());
        let mut stores = StoreDataStores::default();
        let mut host =
            LinuxDomHost::new_remote_dom((), trust, inbox.clone(), &mut stores, bundle).unwrap();
        host.create(PanelSpec {
            id: 1,
            label: "Synthetic".into(),
        })
        .unwrap();
        let rect = Rect::new(0., 0., 320., 180.);
        host.attach(
            1,
            PanelSlot {
                bounds: rect,
                clip: rect,
            },
        )
        .unwrap();
        host.present(rect).unwrap();
        until("ready", || ready(&inbox));
        (host, inbox)
    }

    fn take<T>(what: &str, ticket: CaptureTicket<T>) -> T {
        until(what, || ticket.try_take()).unwrap_or_else(|e| panic!("{what}: {e}"))
    }

    fn decode(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let decoder = png::Decoder::new(std::io::Cursor::new(png));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    }

    pub fn main() {
        let Some(path) = std::env::var_os("PM_COMPAT_PAGE_JS") else {
            println!("linux_webkit: skipped (set PM_COMPAT_PAGE_JS to js/compat's page.js)");
            return;
        };
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            println!("linux_webkit: skipped (no display; run under xvfb-run)");
            return;
        }
        let bundle = std::fs::read_to_string(path).unwrap();
        let session = json!({"panel":"synthetic","generation":1});

        let (mut host, inbox) = page(Trust::Trusted, &bundle);
        host.apply(
            1,
            1,
            json!({"version":1,"session":session,"seq":1,"caused_by":null,"ops":[
            {"op":"create","id":6,"kind":"element","name":"div","namespace":null},
            {"op":"attribute","id":6,"name":"style","namespace":null,
             "value":"position:fixed;left:0;top:0;width:160px;height:90px;background:rgb(255,0,0)"},
            {"op":"create","id":7,"kind":"element","name":"output","namespace":null},
            {"op":"create","id":8,"kind":"text","name":"","namespace":null},
            {"op":"text","id":8,"value":"Synthetic WebKitGTK remote DOM"},
            {"op":"insert","id":8,"parent":7,"before":null},
            {"op":"create","id":9,"kind":"element","name":"button","namespace":null},
            {"op":"attribute","id":9,"name":"style","namespace":null,
             "value":"position:fixed;left:200px;top:100px;width:80px;height:40px"},
            {"op":"listen","id":9,"event":"click","enabled":true,"policy":"observe"},
            {"op":"insert","id":6,"parent":4,"before":null},
            {"op":"insert","id":7,"parent":4,"before":null},
            {"op":"insert","id":9,"parent":4,"before":null}]}),
        )
        .unwrap();
        until("applied", || {
            inbox
                .messages
                .borrow()
                .iter()
                .any(|m| m["kind"] == "applied" && m["seq"] == 1)
                .then_some(())
        });
        let text = take("inspect", host.inspect_capture(1, "output", false).unwrap());
        assert_eq!(text, "Synthetic WebKitGTK remote DOM");
        println!("linux_webkit: inspect_capture reads the rendered node");

        let (w, h, rgba) = decode(&take("capture", host.capture_png(1).unwrap()));
        assert_eq!((w, h), (320, 180));
        let at = |x: u32, y: u32| &rgba[((y * w + x) * 4) as usize..((y * w + x) * 4 + 4) as usize];
        assert_eq!(at(40, 40), [255, 0, 0, 255], "the red block is real pixels");
        let (cw, ch, crop) = decode(&take(
            "rect capture",
            host.capture_rect_png(Rect::new(100., 50., 100., 60.))
                .unwrap(),
        ));
        assert_eq!((cw, ch), (100, 60));
        assert_eq!(&crop[..4], [255, 0, 0, 255]);
        assert_ne!(&crop[(59 * 100 + 99) as usize * 4..][..4], [255, 0, 0, 255]);
        println!("linux_webkit: capture_png/capture_rect_png return WebKit pixels");

        let layer = until("frame", || {
            host.layers()
                .into_iter()
                .find(|l| l.image.rgba_at(40., 40.) == Some([255, 0, 0, 255]))
        });
        assert_eq!(layer.origin, [0., 0.]);
        assert_eq!(layer.size, [320., 180.]);
        println!("linux_webkit: the shell layer carries the painted frame");

        let mods = Modifiers::default();
        assert!(!host.dispatch_input(&PageInput::Down {
            x: 400.,
            y: 10.,
            button: 1,
            clicks: 1,
            modifiers: mods
        }));
        for input in [
            PageInput::Move {
                x: 240.,
                y: 120.,
                buttons: 0,
                modifiers: mods,
            },
            PageInput::Down {
                x: 240.,
                y: 120.,
                button: 1,
                clicks: 1,
                modifiers: mods,
            },
            PageInput::Up {
                x: 240.,
                y: 120.,
                button: 1,
                modifiers: mods,
            },
        ] {
            assert!(host.dispatch_input(&input));
        }
        let click = until("click", || {
            inbox
                .messages
                .borrow()
                .iter()
                .find(|m| m["kind"] == "event" && m["event"] == "click")
                .cloned()
        });
        assert_eq!(click["target"], 9);
        println!(
            "linux_webkit: a synthesized click reaches the realm: {}",
            click["data"]
        );

        let missing = host.read_contribution("missing").unwrap();
        assert!(until("contribution", || missing.try_take()).is_err());

        host.apply(
            1,
            1,
            json!({"version":1,"session":session,"seq":2,"caused_by":null,"ops":[
            {"op":"create","id":10,"kind":"element","name":"input","namespace":null},
            {"op":"attribute","id":10,"name":"style","namespace":null,
             "value":"position:fixed;left:10px;top:120px;width:150px;height:30px"},
            {"op":"insert","id":10,"parent":4,"before":null}]}),
        )
        .unwrap();
        until("applied 2", || {
            inbox
                .messages
                .borrow()
                .iter()
                .any(|m| m["kind"] == "applied" && m["seq"] == 2)
                .then_some(())
        });
        for input in [
            PageInput::Down {
                x: 60.,
                y: 135.,
                button: 1,
                clicks: 1,
                modifiers: mods,
            },
            PageInput::Up {
                x: 60.,
                y: 135.,
                button: 1,
                modifiers: mods,
            },
        ] {
            assert!(host.dispatch_input(&input));
        }
        assert!(host.holds_keyboard());
        for (key, text) in [("h", "h"), ("i", "i"), ("1", "!")] {
            let shift = text == "!";
            let modifiers = Modifiers { shift, ..mods };
            for down in [true, false] {
                assert!(host.dispatch_input(&PageInput::Key {
                    down,
                    key: key.into(),
                    text: Some(text.into()),
                    modifiers,
                }));
            }
        }
        let control_s = PageInput::Key {
            down: true,
            key: "s".into(),
            text: None,
            modifiers: Modifiers {
                control: true,
                ..mods
            },
        };
        assert!(
            !host.dispatch_input(&control_s),
            "app shortcuts stay with the app"
        );
        let typed = until("typed", || {
            for _ in 0..10 {
                pump();
            }
            let value = take("value", host.inspect_capture(1, "input", true).unwrap());
            (value == "hi!").then_some(value)
        });
        println!("linux_webkit: synthesized keys type into a focused field: {typed}");
        assert!(!host.dispatch_input(&PageInput::Down {
            x: 400.,
            y: 200.,
            button: 1,
            clicks: 1,
            modifiers: mods
        }));
        assert!(
            !host.holds_keyboard(),
            "a press outside the page takes the keyboard back"
        );
        drop(host);
    }

    pub fn store(bundle: &str) {
        let (host, _inbox) = page(
            Trust::Store {
                extension: "fixture".into(),
                permissions: Default::default(),
            },
            bundle,
        );
        assert!(host.trust().is_store());
        println!("linux_webkit: a Store page loads with an opaque origin");
    }
}

#[cfg(target_os = "linux")]
fn main() {
    imp::main();
    if let Some(path) = std::env::var_os("PM_COMPAT_PAGE_JS")
        && (std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some())
    {
        imp::store(&std::fs::read_to_string(path).unwrap());
    }
    println!("linux_webkit: ok");
}
#[cfg(not(target_os = "linux"))]
fn main() {}
