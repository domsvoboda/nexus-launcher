mod pad_walk_tests {
    use super::*;
    include!("console_walk_tests.rs");
    use crate::{
        generated::Focus,
        input::{PadFrame, PadInput, Rect, REPEAT_FIRST, REPEAT_NEXT},
    };
    use serde_json::json;
    use slint::{Model, PhysicalSize, Rgb8Pixel};

    // Normalized pad slots, not the physical legends printed on a controller.
    const ACCEPT: usize = 0;
    const BACK: usize = 1;
    const OPTIONS: usize = 2;
    const SEARCH: usize = 3;
    const SOCIAL: usize = 8;
    const UP: usize = 12;
    const DOWN: usize = 13;
    const LEFT: usize = 14;
    const RIGHT: usize = 15;

    struct Walk {
        ui: App,
        host: Rc<Host>,
        window: Rc<MinimalSoftwareWindow>,
        clock: Rc<Cell<Duration>>,
        pixels: Vec<Rgb8Pixel>,
        pad: PadInput,
        time: Instant,
        _requests: std::sync::mpsc::Receiver<Vec<u8>>,
    }

    impl Walk {
        fn new(width: u32, height: u32) -> Self {
            let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            let clock = Rc::new(Cell::new(Duration::ZERO));
            slint::platform::set_platform(Box::new(FixturePlatform(window.clone(), clock.clone())))
                .unwrap();
            let ui = App::new().unwrap();
            let (host, requests) = fixture_host(Connection::Ready);
            wire_host_callbacks(&ui, &host);
            window.set_size(PhysicalSize::new(width, height));
            ui.show().unwrap();
            let games = (0..23).map(|i|json!({"id":format!("game-{i:02}"),"title":format!("Game {i:02}"),"path":format!("/inert/game-{i:02}"),"installState":"ready"})).collect::<Vec<_>>();
            {
                let mut c = host.controller.borrow_mut();
                c.companion_note.clear();
                c.implemented.extend(
                    ["update-game", "create-game-shortcut", "remove-game"].map(str::to_owned),
                );
                c.input_mode_changed(&ui, true);
                c.apply_snapshot(
                    &ui,
                    &json!({"settings":{"firstRunCompleted":true},"games":games}),
                );
            }
            let mut walk = Self {
                ui,
                host,
                window,
                clock,
                pixels: vec![Rgb8Pixel::default(); (width * height) as usize],
                pad: PadInput::new(),
                time: Instant::now(),
                _requests: requests,
            };
            walk.draw();
            walk.sample(PadFrame::default(), Duration::ZERO);
            walk
        }

        fn draw(&mut self) {
            for _ in 0..7 {
                self.clock.set(self.clock.get() + Duration::from_millis(32));
                slint::platform::update_timers_and_animations();
                let width = self.window.size().width as usize;
                self.window.draw_if_needed(|r| {
                    r.render(&mut self.pixels, width);
                });
                let reveal = {
                    let mut c = self.host.controller.borrow_mut();
                    GEOMETRY_QUEUE.with(|slot| {
                        for rect in slot.borrow().as_ref().unwrap().lock().unwrap().drain(..) {
                            c.publish_geometry(rect);
                        }
                    });
                    c.flush_geometry();
                    self.ui.global::<Focus>().set_focused(c.focused);
                    c.take_focus_reveal(&self.ui)
                };
                self.host.apply_input_from(&self.ui, reveal, true);
            }
        }

        fn sample(&mut self, frame: PadFrame, elapsed: Duration) {
            self.time += elapsed;
            let (action, stick) = self
                .pad
                .poll(&frame, self.time, self.ui.get_text_entry_active());
            if let Some(action) = action {
                let effect =
                    self.host
                        .controller
                        .borrow_mut()
                        .pad_action(&self.ui, &self.host.wire, action);
                self.host.apply_input_from(&self.ui, effect, true);
                self.draw();
                eprintln!("{action:?} -> {} {}", self.ui.get_page(), self.at());
            }
            if stick != 0. {
                assert!(self
                    .host
                    .controller
                    .borrow()
                    .scroll_pad_view(&self.ui, stick * elapsed.as_secs_f32() * 750.));
                self.draw();
            }
        }

        fn press(&mut self, button: usize) {
            let mut frame = PadFrame::default();
            frame.buttons[button] = true;
            self.sample(frame, Duration::from_millis(16));
            self.sample(PadFrame::default(), Duration::from_millis(16));
        }
        fn at(&self) -> i32 {
            self.host.controller.borrow().focused
        }
        fn rect(&self) -> Rect {
            let id = self.at();
            self.host
                .controller
                .borrow()
                .registry
                .rect(id)
                .unwrap_or_else(|| panic!("no target for {id}"))
        }
        fn visible(&self) {
            let r = self.rect();
            assert_eq!(self.ui.global::<Focus>().get_focused(), self.at());
            assert!(
                r.left >= -1.
                    && r.top >= -1.
                    && r.right <= self.ui.get_rendered_width() + 1.
                    && r.bottom <= self.ui.get_rendered_height() + 1.,
                "clipped {}: {r:?}",
                self.at()
            );
        }
        fn expect(&self, page: &str, id: i32) {
            assert_eq!(self.ui.get_page(), page);
            assert_eq!(self.at(), id);
            self.visible();
        }
        fn capture(&self, name: &str) {
            if let Some(dir) = std::env::var_os("NEXUS_WALK_CAPTURE") {
                let size = self.window.size();
                let rgb = self.pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
                image::RgbImage::from_raw(size.width, size.height, rgb)
                    .unwrap()
                    .save(std::path::PathBuf::from(dir).join(format!("{}-{name}.png", size.width)))
                    .unwrap();
            }
        }
        fn to_footer(&mut self) {
            self.expect("home", 1101);
            self.press(DOWN);
            self.expect("library", 1102);
            self.press(DOWN);
            self.expect("store", 1103);
            for _ in 0..=self.ui.get_recents().row_count() {
                self.press(DOWN);
                if self.at() == 1104 {
                    break;
                }
                self.visible();
                assert_eq!(self.ui.get_page(), "store");
                assert!(!self.ui.get_detail_open());
            }
            assert_eq!(self.at(), 1104);
        }
    }

    #[test]
    fn shoulder_cycle_wraps_and_restores_focus() {
        const LB: usize = 4;
        const RB: usize = 5;
        let mut w = Walk::new(1280, 800);
        let pages = [("home", 1101), ("library", 1102), ("store", 1103),
                     ("settings", 1104), ("downloads", 1003)];
        w.expect("home", 1101);
        for (button, order) in [(RB, [1, 2, 3, 4, 0]), (LB, [4, 3, 2, 1, 0])] {
            for index in order {
                let (page, id) = pages[index];
                w.press(button);
                w.expect(page, id);
                if page == "downloads" {
                    assert!(!w.ui.get_queue_updates());
                    w.capture(if button == RB { "queue-rb" } else { "queue-lb" });
                }
            }
        }
        let mut held = PadFrame::default();
        held.buttons[LB] = true;
        w.sample(held.clone(), Duration::from_millis(16));
        w.sample(held, REPEAT_FIRST + REPEAT_NEXT);
        w.expect("downloads", 1003);
        w.sample(PadFrame::default(), Duration::from_millis(16));
        w.press(RIGHT);
        w.expect("downloads", 5097);
        w.press(RIGHT);
        w.expect("downloads", 5098);
        assert!(w.ui.get_queue_updates());
        w.press(LB);
        w.expect("settings", 1104);
        w.press(RB);
        w.expect("downloads", 5098);
        assert!(w.ui.get_queue_updates());
        w.capture("queue-updates-restored");
        w.press(LEFT);
        w.expect("downloads", 5097);
        assert!(!w.ui.get_queue_updates());
        w.press(LB);
        w.press(RB);
        w.expect("downloads", 5097);
        assert!(!w.ui.get_queue_updates());
        w.capture("queue-downloads-restored");
        w.host.show_download_close_warning(&w.ui, "inert");
        w.draw();
        for button in [LB, RB] {
            w.press(button);
            assert!(w.ui.get_dialog_open());
            w.expect("downloads", 8800);
        }
        w.press(BACK);
        w.expect("downloads", 5097);
    }

    fn footer(width: u32, height: u32) {
        let mut w = Walk::new(width, height);
        w.to_footer();
        w.capture("settings-direction");
        let settings = w.ui.get_page();
        w.press(DOWN);
        w.capture("queue-direction");
        let queue = w.ui.get_page();
        assert_eq!(w.at(), 1003);
        w.press(ACCEPT);
        w.capture("queue-confirm");
        w.expect("downloads", 1003);
        assert!(!w.ui.get_editing_search());
        assert_eq!(settings, "settings");
        assert_eq!(queue, "downloads");
        w.press(OPTIONS);
        w.expect("downloads", 1003);
        w.press(SEARCH);
        w.expect("downloads", 1010);
        assert!(w.ui.get_editing_search());
        w.press(BACK);
        w.expect("downloads", 1003);
        assert!(!w.ui.get_editing_search());
        w.press(RIGHT);
        w.expect("downloads", 5097);
        w.press(RIGHT);
        w.expect("downloads", 5098);
        w.press(ACCEPT);
        w.expect("downloads", 5098);
        assert!(w.ui.get_queue_updates());
        w.press(LEFT);
        w.expect("downloads", 5097);
        w.press(ACCEPT);
        assert!(!w.ui.get_queue_updates());
        w.press(LEFT);
        w.expect("downloads",5097);
        w.press(BACK);
        w.expect("downloads", 1003);
        w.press(UP);
        w.expect("settings", 1104);
        w.press(RIGHT);
        w.visible();
        w.press(DOWN);
        w.visible();
        w.press(RIGHT);
        w.visible();
        w.capture("settings-form");
        w.press(BACK);
        w.expect("settings",1104);
        w.press(BACK);
        w.expect("home", 1101);
    }
    #[test]
    fn pad_walk_footer_desktop() {
        footer(1440, 900);
    }
    #[test]
    fn pad_walk_footer_narrow() {
        footer(800, 720);
    }

    #[test]
    fn pad_walk_non_directional_focus_is_not_navigation() {
        use slint::platform::{Key, WindowEvent};
        let mut w = Walk::new(1280, 800);
        w.host.controller.borrow_mut().focus_moved(&w.ui, 1104);
        w.draw();
        w.expect("home", 1104);
        w.host
            .controller
            .borrow_mut()
            .input_mode_changed(&w.ui, false);
        w.ui.invoke_focus_navigation();
        w.draw();
        for key in [Key::DownArrow, Key::Return] {
            let text: slint::SharedString = key.into();
            w.ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            w.ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text: text.clone() });
            w.draw();
            if text == slint::SharedString::from(Key::DownArrow) {
                w.expect("home", 1003);
            }
        }
        assert_eq!(w.ui.get_page(), "downloads");
    }

    fn cards(width: u32, height: u32) {
        let mut w = Walk::new(width, height);
        w.press(DOWN);
        w.expect("library", 1102);
        w.press(RIGHT);
        let card =
            w.ui.get_library_rows()
                .row_data(0)
                .unwrap()
                .cards
                .row_data(0)
                .unwrap();
        w.expect("library", card.focus_id);
        w.press(ACCEPT);
        assert!(w.ui.get_detail_open());
        w.visible();
        w.press(BACK);
        w.expect("library", card.focus_id);
        w.capture("card");
        let r = w.rect();
        let x = ((r.left + r.right) / 2.) as usize;
        let edge = |y: f32| {
            ((y as usize - 3)..(y as usize + 4))
                .filter(|&row| {
                    w.pixels[row * width as usize + x]
                        == Rgb8Pixel {
                            r: 255,
                            g: 255,
                            b: 255,
                        }
                })
                .count()
        };
        assert_eq!(edge(r.top), 2);
        assert_eq!(edge(r.top + r.right - r.left), 2, "cover bottom");
        assert_eq!(edge(r.bottom), 0, "no outline under title");
        w.press(OPTIONS);
        assert!(w.ui.get_menu_open());
        w.visible();
        let first = w.at();
        w.press(DOWN);
        assert_ne!(w.at(), first);
        w.visible();
        w.press(BACK);
        w.expect("library", card.focus_id);
        w.press(RIGHT);
        w.visible();
        assert_ne!(w.at(), card.focus_id);
        w.capture("neighbor");
        let top = w.rect().top;
        w.sample(
            PadFrame {
                right_y: 0.9,
                ..Default::default()
            },
            Duration::from_millis(100),
        );
        assert!(w.rect().top < top - 20.);
        for _ in 0..4 {
            w.press(DOWN);
            w.visible();
        }
        w.capture("grid-scroll");
        let origin = w.at();
        let position = w.rect().top;
        w.press(ACCEPT);
        assert!(w.ui.get_detail_open());
        w.press(BACK);
        w.expect("library", origin);
        assert!(
            (w.rect().top - position).abs() < 3.,
            "scroll changed: {position} -> {}",
            w.rect().top
        );
    }
    #[test]
    fn pad_walk_incomplete_row() {
        let mut w = Walk::new(1440, 900);
        w.press(DOWN);
        let rows = w.ui.get_library_rows();
        let columns = rows.row_data(0).unwrap().cards.row_count();
        let last = rows.row_count() - 1;
        let tail = rows.row_data(last).unwrap().cards.row_count();
        assert!(tail > 0 && tail < columns);
        for _ in 0..columns {
            w.press(RIGHT);
        }
        for row in 0..=last {
            let cells = rows.row_data(row).unwrap().cards;
            w.expect(
                "library",
                cells.row_data(cells.row_count() - 1).unwrap().focus_id,
            );
            w.press(DOWN);
        }
        w.expect(
            "library",
            rows.row_data(last)
                .unwrap()
                .cards
                .row_data(tail - 1)
                .unwrap()
                .focus_id,
        );
        w.press(UP);
        w.expect(
            "library",
            rows.row_data(last - 1)
                .unwrap()
                .cards
                .row_data(tail - 1)
                .unwrap()
                .focus_id,
        );
    }

    #[test]
    fn pad_walk_cards_desktop() {
        cards(1440, 900);
    }
    #[test]
    fn pad_walk_cards_narrow() {
        cards(800, 720);
    }

    #[test]
    fn pad_walk_menu_rows() {
        let mut w = Walk::new(1280, 800);
        {
            let mut c = w.host.controller.borrow_mut();
            c.implemented.extend(
                ["game-content", "account-library", "check-game-updates"].map(str::to_owned),
            );
            c.apply_snapshot(&w.ui,&json!({"auth":{"stored":true,"username":"fixture"},"credentialStore":{"provider":"portable"},"settings":{"firstRunCompleted":true},"games":[{"id":"game","path":"/inert/game","title":"Game","installState":"ready","storeId":"AAA000000001"}]}));
        }
        w.draw();
        w.press(DOWN);
        w.press(RIGHT);
        let card = w.at();
        w.press(OPTIONS);
        let items = w.ui.get_menu_items();
        let target = |name: &str| {
            items
                .iter()
                .find(|row| row.action == name && row.enabled)
                .unwrap()
                .focus_id
        };
        let first = target("settings");
        let second = target("content");
        let below = items
            .iter()
            .skip(2)
            .find(|row| row.enabled)
            .unwrap()
            .focus_id;
        w.expect("library", first);
        w.capture("menu-origin");
        let bottom = w.rect().bottom;
        w.press(DOWN);
        w.capture("menu-step");
        w.expect("library", below);
        assert!(w.rect().top >= bottom - 1.);
        w.press(UP);
        w.expect("library", first);
        w.press(RIGHT);
        w.expect("library", second);
        w.sample(
            PadFrame {
                left_x: -0.22,
                left_y: 0.87,
                ..Default::default()
            },
            Duration::from_millis(16),
        );
        w.expect("library", below);
        w.sample(
            PadFrame {
                left_x: 0.15,
                left_y: -0.85,
                ..Default::default()
            },
            Duration::from_millis(16),
        );
        w.expect("library", first);
        w.sample(PadFrame::default(), REPEAT_FIRST);
        w.expect("library", first);
        w.press(BACK);
        w.expect("library", card);
    }

    #[test]
    fn dropdown_settings_input_handoff() {
        use slint::platform::{Key, WindowEvent};
        let mut w = Walk::new(1280, 800);
        {
            let mut c = w.host.controller.borrow_mut();
            c.implemented.push("update-settings".into());
            c.page = "settings".into();
            c.paint(&w.ui);
        }
        w.draw();
        let language = w.ui.get_settings_language_value();
        let scale = w.ui.get_settings_scale_value();
        for id in [6100, 6102] {
            w.host.controller.borrow_mut().focus_moved(&w.ui, id);
            w.press(ACCEPT);
            assert!(w.ui.get_picker_open());
            w.press(DOWN);
            w.host.controller.borrow_mut().input_mode_changed(&w.ui, false);
            w.draw();
            w.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
            w.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
            w.draw();
            assert!(!w.ui.get_picker_open());
            w.expect("settings", id);
            w.host.controller.borrow_mut().input_mode_changed(&w.ui, true);
            w.draw();
        }
        assert_eq!(w.ui.get_settings_language_value(), language);
        assert_eq!(w.ui.get_settings_scale_value(), scale);
        assert!(w._requests.try_recv().is_err());
    }

    #[test]
    fn dropdown_social_menu_and_cancel() {
        use crate::social_relationship::{CHANGE, READ};
        use slint::platform::{Key, WindowEvent};
        let mut w = Walk::new(1280, 800);
        {
            let mut c = w.host.controller.borrow_mut();
            c.implemented.extend(["xbox-social-people", "xbox-social-conversation", READ, CHANGE,
                crate::core_social::PARTY_ACTIVE, crate::core_social::PARTY_INVITES].map(str::to_owned));
            c.apply_snapshot(&w.ui, &json!({"settings":{"firstRunCompleted":true},
                "auth":{"stored":true,"username":"fixture","player":"fixture"}}));
            c.social_open = true;
            c.social.identity = Some("fixture".into());
            c.social.initialized = true;
            c.social.tab = "friends".into();
            c.social.inbox = Some(crate::domain::json::Json::from_value(&json!([{
                "id":"12345", "type":"OneToOne", "participants":["49"], "gamertag":"Example player",
                "lastMessage":{"text":"Meet on Friday"}
            }])));
            c.paint(&w.ui);
        }
        w.draw();
        w.host.controller.borrow_mut().focus_moved(&w.ui, 9450);
        w.press(ACCEPT);
        assert!(w.ui.get_picker_open());
        w.capture("people");
        w.press(DOWN);
        assert_eq!(w.ui.get_picker_focus_id(), 4101);
        assert_eq!(w.ui.get_people_list_key(), "friends");
        w.press(BACK);
        w.expect("home", 9450);
        assert!(w.ui.get_social_open() && !w.ui.get_picker_open());
        let menu = w.ui.get_social_inbox().row_data(0).unwrap().menu_id;
        w.host.controller.borrow_mut().focus_moved(&w.ui, menu);
        w.press(ACCEPT);
        assert!(w.ui.get_menu_open());
        for bytes in w._requests.try_iter() {
            let request: serde_json::Value = serde_json::from_slice(&bytes[4..]).unwrap();
            assert_eq!(request["method"], READ);
            let id = request["id"].as_str().unwrap();
            w.host.wire.complete_request(id);
            w.host.controller.borrow_mut().response(&w.ui, &w.host.wire, id, true,
                &json!({"xuid":"49","isFriend":true,"favorite":true,"blocked":false,
                    "requestState":"none","isFollowing":true,"isFollower":true}), None);
        }
        w.draw();
        w.expect("home", 4510);
        w.capture("social-actions");
        let enabled: Vec<_> = w.ui.get_menu_items().iter().filter(|item| item.enabled).map(|item| item.focus_id).collect();
        assert!(enabled.len() < w.ui.get_menu_items().row_count());
        for id in enabled.into_iter().skip(1) {
            w.press(DOWN);
            w.expect("home", id);
        }
        w.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
        w.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
        w.draw();
        w.expect("home", menu);
        assert!(w.ui.get_social_open() && !w.ui.get_menu_open());
        assert!(w._requests.try_recv().is_err());
    }

    #[test]
    fn dropdown_game_settings_navigation() {
        use slint::platform::{Key, WindowEvent};
        let mut w = Walk::new(800, 720);
        w.press(DOWN);
        w.press(RIGHT);
        w.press(OPTIONS);
        w.press(ACCEPT);
        assert!(w.ui.get_dialog_game_settings());
        for bytes in w._requests.try_iter() {
            let request: serde_json::Value = serde_json::from_slice(&bytes[4..]).unwrap();
            if request["method"] == "game-locales" {
                let id = request["id"].as_str().unwrap();
                w.host.wire.complete_request(id);
                w.host.controller.borrow_mut().response(&w.ui, &w.host.wire, id, true, &json!(["cs-CZ", "de-DE"]), None);
            }
        }
        w.draw();
        w.press(DOWN);
        w.expect("library", 5302);
        let field = w.rect();
        w.press(ACCEPT);
        assert!(w.ui.get_picker_open());
        w.capture("language");
        let row = w.host.controller.borrow().registry.rect(4100).unwrap();
        assert!((row.left-field.left).abs() < 12. && (row.top-field.bottom).abs() < 16., "{row:?} vs {field:?}");
        let options = w.ui.get_picker_options();
        assert!(!options.row_data(1).unwrap().enabled);
        w.press(DOWN);
        assert_eq!(w.ui.get_picker_focus_id(), 4102);
        let original = w.ui.get_game_settings_locale();
        let key = |ui: &App, key: Key| {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        };
        key(&w.ui, Key::End);
        w.draw();
        let last = options.iter().filter(|row| row.enabled).last().unwrap();
        assert_eq!(w.ui.get_picker_focus_id(), last.focus_id);
        let rect = w.host.controller.borrow().registry.rect(last.focus_id).unwrap();
        assert!(rect.top >= 0. && rect.bottom < 720. - w.ui.get_pad_bottom_inset());
        w.capture("language-end");
        key(&w.ui, Key::Escape);
        w.draw();
        assert!(!w.ui.get_picker_open() && w.ui.get_dialog_game_settings());
        assert_eq!(w.ui.get_game_settings_locale(), original);
        w.expect("library", 5302);
        w.press(ACCEPT);
        w.press(DOWN);
        w.press(ACCEPT);
        assert_eq!(w.host.controller.borrow().game_settings.as_ref().unwrap().locale, options.row_data(2).unwrap().key.as_str());
        w.expect("library", 5302);
        w.press(DOWN);
        w.expect("library", 5305);
        w.press(ACCEPT);
        assert!(w.ui.get_picker_open());
        w.capture("runtime");
        w.press(BACK);
        w.expect("library", 5305);
        assert!(!w.ui.get_picker_open() && w.ui.get_dialog_game_settings());
        assert!(w._requests.try_recv().is_err());
    }

    #[test]
    fn hdr_switch_selects_the_cachyos_runtime() {
        let mut w = Walk::new(1440, 1000);
        let state = |variants: serde_json::Value| json!({"settings":{"firstRunCompleted":true,"interfaceLanguage":"es"},
            "credentialStore":{"provider":"portable"},"runtime":{"variants":variants},
            "auth":{"stored":true,"running":false,"username":"tienda@example.invalid"},
            "games":[{"id":"game-0","title":"Game 0","path":"/inert/game-0","installState":"ready"}]});
        let edit = |w: &mut Walk, value: &str| {
            w.host.controller.borrow_mut().intent(&w.ui, &w.host.wire, "fixture", &Connection::Ready, "game-settings-edit", "hdr", value);
            w.draw();
        };
        {
            let mut c = w.host.controller.borrow_mut();
            c.implemented.extend(["login", "logout", "saved-accounts", "saved-players", "update-settings", crate::domain::wire::SET_SIGNIN_BROWSER].map(str::to_owned));
            c.apply_snapshot(&w.ui, &state(json!([{"id":"nexus"}])));
            c.open_game_settings(&w.ui, &w.host.wire, "game-0");
        }
        w.draw();
        edit(&mut w, "true");
        assert!(!w.ui.get_game_settings_launch_tools().hdr, "HDR needs the CachyOS runtime");
        w.host.controller.borrow_mut().apply_snapshot(&w.ui, &state(json!([{"id":"nexus"},{"id":"nexus-cachyos"}])));
        w.draw();
        edit(&mut w, "true");
        assert!(w.ui.get_game_settings_launch_tools().hdr);
        assert_eq!(w.host.controller.borrow().game_settings.as_ref().unwrap().runtime, "nexus-cachyos");
        w.capture("hdr");
        edit(&mut w, "false");
        assert!(!w.ui.get_game_settings_launch_tools().hdr);
        assert!(w.host.controller.borrow().game_settings.as_ref().unwrap().launch_tools.launch_options.is_empty());
    }

    #[test]
    fn pad_walk_narrow_stacked_games_and_settings_footer() {
        let mut w = Walk::new(800, 720);
        {
            let mut c = w.host.controller.borrow_mut();
            c.implemented.push("launch-game".into());
            let games=(0..3).map(|i|json!({"id":format!("game-{i}"),"title":format!("Game {i}"),"path":format!("/inert/game-{i}"),"lastPlayed":format!("2026-11-{}T08:00:00Z",27-i),"installState":"ready"})).collect::<Vec<_>>();
            c.apply_snapshot(
                &w.ui,
                &json!({"settings":{"firstRunCompleted":true},"games":games}),
            );
        }
        w.draw();
        w.press(RIGHT);
        w.expect("home", 1021);
        w.press(DOWN);
        w.expect("home", 1020);
        w.press(RIGHT);
        w.expect("home", 1202);
        w.press(LEFT);
        w.expect("home", 1021);
        w.press(LEFT);
        w.expect("home",1021);
        w.press(BACK);
        w.expect("home", 1101);
        w.press(DOWN);
        w.press(RIGHT);
        let origin = w.at();
        w.press(OPTIONS);
        w.press(ACCEPT);
        assert!(w.ui.get_dialog_game_settings());
        w.expect("library", 5301);
        for id in [5302, 5305, 5307, 5310, 5311, 5313, 5315, 5303] {
            w.press(DOWN);
            w.expect("library", id);
            if id == 5307 {
                assert!(!w.ui.get_game_settings_launch_tools().xbox_compatibility);
                w.press(ACCEPT);
                assert!(w.ui.get_game_settings_launch_tools().xbox_compatibility);
            }
            if id == 5315 {
                assert!(w.rect().bottom <= 630.);
                w.capture("field-revealed");
            }
        }
        w.press(RIGHT);
        w.expect("library", 5304);
        w.press(UP);
        w.expect("library", 5315);
        w.press(UP);
        w.expect("library", 5313);
        w.press(LEFT);
        w.expect("library", 5312);
        w.press(BACK);
        w.expect("library", origin);
    }

    #[test]
    fn pad_walk_repeat_and_surfaces() {
        let mut w = Walk::new(1280, 800);
        let down = || PadFrame {
            left_y: 0.9,
            ..Default::default()
        };
        w.sample(down(), Duration::from_millis(16));
        w.expect("library", 1102);
        w.sample(down(), REPEAT_FIRST - Duration::from_millis(1));
        w.expect("library", 1102);
        w.sample(down(), Duration::from_millis(1));
        w.expect("store", 1103);
        w.sample(down(), REPEAT_NEXT);
        assert_ne!(w.at(), 1103);
        w.sample(PadFrame::default(), Duration::from_millis(16));
        w.press(UP);
        w.expect("store", 1103);
        {
            let mut c = w.host.controller.borrow_mut();
            c.store.browse = Some(crate::domain::json::Json::from_value(
                &json!({"products":[{"productId":"AAA000000001","title":"First Store card"},{"productId":"AAA000000002","title":"Second Store card"}]}),
            ));
            c.paint(&w.ui);
        }
        w.draw();
        w.press(RIGHT);
        let first =
            w.ui.get_store_rows()
                .row_data(0)
                .unwrap()
                .cards
                .row_data(0)
                .unwrap();
        w.expect("store", first.focus_id);
        w.press(ACCEPT);
        assert!(w.ui.get_detail_open());
        w.visible();
        w.press(BACK);
        w.expect("store", first.focus_id);
        w.press(SOCIAL);
        assert!(w.host.controller.borrow().social_open);
        w.visible();
        w.press(RIGHT);
        w.visible();
        w.capture("social");
        w.press(BACK);
        w.expect("store", first.focus_id);
        w.host.show_download_close_warning(&w.ui, "inert");
        w.draw();
        w.expect("store", 8800);
        w.press(RIGHT);
        w.visible();
        w.press(BACK);
        assert!(!w.ui.get_dialog_open());
        w.expect("store", first.focus_id);
        w.press(LEFT);
        w.expect("store",first.focus_id);
        w.press(BACK);
        w.expect("store", 1103);
        w.press(UP);
        w.expect("library", 1102);
        w.press(UP);
        w.expect("home", 1101);
        w.press(RIGHT);
        w.expect("home", 1023);
        w.capture("home");
        w.press(LEFT);
        w.expect("home",1023);
        w.press(BACK);
        w.expect("home", 1101);
    }
}
