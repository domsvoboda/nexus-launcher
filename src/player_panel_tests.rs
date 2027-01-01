// Compiled Slint, production host callbacks and normalized pad frames. No device,
// browser, real profile, credential store or backend process is involved.
mod player_panel {
    use super::*;
    use i_slint_core::{input::TouchPhase, lengths::LogicalPoint, platform::InternalEvent};
    use serde_json::Value;
    use slint::{
        platform::{Key, PointerEventButton, WindowEvent},
        LogicalPosition,
    };

    const SCOPE: &str = "11111111-1111-1111-1111-111111111111:22222222-2222-2222-2222-222222222222:33333333-3333-3333-3333-333333333333";

    fn setup(width: u32, height: u32) -> (Walk, Value) {
        let mut w = Walk::new(width, height);
        let mut data = json!({
            "settings":{"firstRunCompleted":true,"multiAccountEnabled":true,"interfaceLanguage":"en"},
            "credentialStore":{"provider":"portable"},"savedPlayersSupported":true,"savedPlayersProbeOnRead":true,
            "auth":{"stored":true,"username":"OakRidge","player":"profile-a","gamertag":"Pinecone",
                "subscription":{"status":"active","checkedAt":"2026-12-30","productIds":["CFQ7TTC0KGQ8"]},
                "savedAccountsEnabled":true,"savedPlayers":{"enabled":true,"store":"OakRidge","active":"profile-a",
                "scope":SCOPE,"accounts":["Foxbyte","profile-a","NovaPilot","Mintwave"]}},"games":[]
        });
        {
            let mut c = w.host.controller.borrow_mut();
            c.implemented.extend(
                [
                    "update-settings",
                    "saved-accounts",
                    "saved-players",
                    "use-player",
                    "forget-player",
                    "login",
                    "logout",
                    "set-signin-browser",
                    "xbox-social-people",
                ]
                .map(str::to_owned),
            );
            if let Some(dir) = std::env::var_os("NEXUS_PLAYER_ART").map(std::path::PathBuf::from) {
                let image = |name: &str| slint::Image::load_from_path(&dir.join(name)).unwrap();
                c.images().insert_fixture(
                    "nexus-thumb:nexus-avatar:fixture:avatar".into(),
                    image("avatar.png"),
                );
                data["auth"]["avatarDataUrl"] = "fixture:avatar".into();
                for (rank, (i, title)) in [
                    (5, "Grounded"),
                    (7, "Sea of Thieves"),
                    (4, "Gears of War: E-Day"),
                    (3, "Forza Horizon 6"),
                    (0, "A Game About Digging a Hole"),
                ]
                .iter()
                .enumerate()
                {
                    let url = format!("fixture:{i}");
                    c.images()
                        .insert_fixture(format!("nexus-thumb:{url}"), image(&format!("{i}.png")));
                    c.images()
                        .insert_fixture(format!("nexus-blur:{url}"), image("ambient.png"));
                    let mut game = json!({"id":url,"coverUrl":url,"title":title,"installState":"ready","path":"/inert",
                        "lastPlayed":(chrono::Utc::now()-chrono::Duration::days(rank as i64+1)).to_rfc3339()});
                    if *i == 4 {
                        game["heroUrl"] = "fixture:hero".into();
                        c.images()
                            .insert_fixture("fixture:hero".into(), image("gears-hero.png"));
                    }
                    data["games"].as_array_mut().unwrap().push(game);
                }
                let games = [
                    "A Game About Digging a Hole",
                    "Age of Mythology: Retold",
                    "Forza Horizon 5",
                    "Forza Horizon 6",
                    "Gears of War: E-Day",
                    "Grounded",
                    "Minecraft Dungeons",
                    "Sea of Thieves",
                ];
                let products = |order: [usize; 5]| {
                    order.map(|i| {
                        json!({"productId":format!("AAA{i:09}"),
                    "title":games[i], "squareUrl":format!("fixture:{i}")})
                    })
                };
                for i in [1, 2, 6] {
                    c.images().insert_fixture(
                        format!("nexus-thumb:fixture:{i}"),
                        image(&format!("{i}.png")),
                    );
                }
                c.store.featured = Some(crate::domain::json::Json::from_value(
                    &json!({"products":products([3,6,4,0,1])}),
                ));
                c.gamepass.shelf = Some(crate::domain::json::Json::from_value(
                    &json!({"products":products([2,0,1,6,7])}),
                ));
            }
        }
        w.put_players(&data);
        (w, data)
    }

    impl Walk {
        fn put_players(&mut self, data: &Value) {
            self.host
                .controller
                .borrow_mut()
                .apply_snapshot(&self.ui, data);
            self.draw();
        }
        fn tick_players(&mut self) {
            self.host
                .controller
                .borrow_mut()
                .frame(&self.ui, &self.host.wire);
            self.draw();
        }
        fn packet(&self, method: &str, args: Value) -> String {
            let message: Value =
                serde_json::from_slice(&self._requests.try_recv().unwrap()[4..]).unwrap();
            assert_eq!(message["method"], method);
            assert_eq!(message["args"], args);
            assert!(
                self._requests.try_recv().is_err(),
                "unexpected extra request"
            );
            message["id"].as_str().unwrap().to_owned()
        }
        fn reply_players(&mut self, id: &str, result: &Value) {
            self.host.wire.complete_request(id);
            self.host.controller.borrow_mut().response(
                &self.ui,
                &self.host.wire,
                id,
                true,
                result,
                None,
            );
            self.draw();
        }
        fn load_players(&mut self, data: &Value) {
            self.tick_players();
            let id = self.packet("saved-players", json!([]));
            assert_eq!(self.ui.get_player_panel().saved.row_count(), 0);
            let mut pending = data.clone();
            pending["savedPlayersSupported"] = false.into();
            pending["auth"]["savedPlayers"] = Value::Null;
            self.put_players(&pending);
            self.reply_players(&id, &data["auth"]["savedPlayers"]);
            assert_eq!(self.ui.get_player_panel().saved.row_count(), 0);
            self.put_players(data);
            assert!(self.ui.get_player_panel().can_switch);
        }
        fn tap_player(&mut self, x: f32, y: f32) {
            let position = LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            for event in [
                WindowEvent::PointerPressed { position, button },
                WindowEvent::PointerReleased { position, button },
            ] {
                self.ui.window().dispatch_event(event);
            }
            self.draw();
        }
        fn player_key(&mut self, key: Key) {
            let text: slint::SharedString = key.into();
            self.ui
                .window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            self.ui
                .window()
                .dispatch_event(WindowEvent::KeyReleased { text });
            self.draw();
        }
        fn finger(&mut self, points: &[(f32, f32)], end: TouchPhase) {
            // Same InternalEvent and pre-dispatch cancellation flag as Winit.
            let dispatch = |&(x, y): &(f32, f32), phase| {
                self.clock.set(self.clock.get() + Duration::from_millis(16));
                slint::platform::update_timers_and_animations();
                self.ui
                    .global::<Focus>()
                    .set_touch_cancelled(phase == TouchPhase::Cancelled);
                self.ui
                    .window()
                    .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                        id: 0,
                        position: LogicalPoint::new(x, y),
                        phase,
                    }));
            };
            dispatch(&points[0], TouchPhase::Started);
            for p in &points[1..] {
                dispatch(p, TouchPhase::Moved);
            }
            dispatch(points.last().unwrap(), end);
            self.draw();
        }
        fn cancelled_and_dragged(&mut self, point: (f32, f32)) {
            self.finger(&[point], TouchPhase::Cancelled);
            self.finger(&[point, (point.0 + 15., point.1), point], TouchPhase::Ended);
        }
        fn center(&self, id: i32) -> (f32, f32) {
            let r = self.host.controller.borrow().registry.rect(id).unwrap();
            ((r.left + r.right) / 2., (r.top + r.bottom) / 2.)
        }
    }

    #[test]
    fn sidebar_switch_confirmation_and_back_are_single_owner() {
        let (mut w, data) = setup(1520, 1080);
        w.expect("home", 1101);
        w.press(UP);
        w.expect("home", 1001);
        let mut held = PadFrame::default();
        held.buttons[ACCEPT] = true;
        w.sample(held.clone(), Duration::from_millis(16));
        w.sample(held, Duration::from_secs(1));
        w.sample(PadFrame::default(), Duration::from_millis(16));
        w.expect("home", 18701);
        assert!(w.ui.get_players_open() && !w.ui.get_expanded_profile());
        w.load_players(&data);
        let panel = w.ui.get_player_panel();
        assert_eq!(panel.saved.row_count(), 3);
        assert_eq!(panel.store, "OakRidge");
        assert_eq!(panel.subscription, "PC GAME PASS");
        assert_eq!(w.ui.get_account_name(), "Pinecone");
        w.press(DOWN);
        w.expect("home", 18702);
        assert!(w.ui.get_player_panel().active);
        assert_eq!(
            w.ui.get_player_panel().saved.row_data(0).unwrap().name,
            "Foxbyte"
        );
        w.capture("players-pad");
        for key in [LEFT, RIGHT, SEARCH, OPTIONS, SOCIAL, 4, 5] {
            w.press(key);
            w.expect("home", 18702);
        }
        w.press(ACCEPT);
        assert!(w.ui.get_dialog_detail().contains("Foxbyte"));
        w.expect("home", 8800);
        w.capture("players-confirm");
        let mut back = PadFrame::default();
        back.buttons[BACK] = true;
        w.sample(back.clone(), Duration::from_millis(16));
        w.sample(back, Duration::from_secs(1));
        w.expect("home", 18702);
        assert!(!w.ui.get_dialog_open() && w.ui.get_players_open());
        w.sample(PadFrame::default(), Duration::from_millis(16));
        w.press(BACK);
        w.expect("home", 1001);
        assert!(!w.ui.get_players_open() && w._requests.try_recv().is_err());
        assert_eq!(
            w.host.controller.borrow().snapshot(),
            &crate::domain::json::Json::from_value(&data)
        );
        w.press(ACCEPT);
        w.load_players(&data);
        w.press(DOWN);
        w.press(ACCEPT);
        w.press(RIGHT);
        w.expect("home", 8830);
        w.press(ACCEPT);
        w.packet("use-player", json!(["Foxbyte", SCOPE]));
        assert!(!w.ui.get_players_open() && !w.ui.get_dialog_open());
        w.expect("home", 1001);
    }

    #[test]
    fn keyboard_pointer_and_stale_scope() {
        let (mut w, mut data) = setup(1520, 1080);
        w.host
            .controller
            .borrow_mut()
            .input_mode_changed(&w.ui, false);
        w.tap_player(45., 45.);
        w.load_players(&data);
        w.player_key(Key::Tab);
        w.expect("home", 18702);
        w.capture("players-desktop");
        w.player_key(Key::Return);
        w.expect("home", 8800);
        w.player_key(Key::Tab);
        w.expect("home", 8830);
        w.player_key(Key::Escape);
        w.expect("home", 18702);
        assert!(
            w.ui.get_players_open() && !w.ui.get_dialog_open() && w._requests.try_recv().is_err()
        );
        w.player_key(Key::Escape);
        w.expect("home", 1001);
        w.player_key(Key::Return);
        w.expect("home", 18701);
        w.tap_player(78., 167.); // Library behind the scrim
        w.expect("home", 1001);
        assert!(w._requests.try_recv().is_err());
        w.tap_player(45., 45.);
        w.load_players(&data);
        w.tap_player(330., 191.);
        assert!(w.ui.get_dialog_detail().contains("Foxbyte"));
        data["auth"]["savedPlayers"]["scope"] = SCOPE.replace('3', "4").into();
        w.put_players(&data);
        let button = w.host.controller.borrow().registry.rect(8830).unwrap();
        w.tap_player(button.left + 10., button.top + 10.);
        assert!(!w.ui.get_dialog_open() && w._requests.try_recv().is_err());
        w.tap_player(548., 50.);
        w.expect("home", 1001);
    }

    #[test]
    fn finger_cancellation_and_swipe_never_count_as_a_tap() {
        let (mut w, data) = setup(1280, 800);
        w.host
            .controller
            .borrow_mut()
            .input_mode_changed(&w.ui, false);
        let trigger = w.center(1001);
        w.cancelled_and_dragged(trigger);
        assert!(!w.ui.get_players_open());
        w.finger(&[trigger], TouchPhase::Ended);
        w.load_players(&data);
        let outside = (85., 165.);
        for target in [
            w.center(18701),
            w.center(18702),
            w.center(18766),
            w.center(18767),
            w.center(18700),
            outside,
        ] {
            w.cancelled_and_dragged(target);
            assert_eq!(w.ui.get_page(), "home");
            assert!(
                w.ui.get_players_open() && !w.ui.get_expanded_profile() && !w.ui.get_dialog_open(),
                "{target:?}"
            );
            assert!(
                w.host.controller.borrow().browser_request.is_none()
                    && w._requests.try_recv().is_err()
            );
        }
        w.finger(&[w.center(18702)], TouchPhase::Ended);
        assert!(w.ui.get_dialog_detail().contains("Foxbyte"));
        for target in [w.center(8830), w.center(8800), outside] {
            w.cancelled_and_dragged(target);
            assert!(w.ui.get_dialog_open() && w._requests.try_recv().is_err());
        }
        w.finger(&[w.center(8800)], TouchPhase::Ended);
        assert!(!w.ui.get_dialog_open() && w.ui.get_players_open());
        w.finger(&[w.center(18766)], TouchPhase::Ended);
        assert_eq!(
            w.host.controller.borrow_mut().browser_request.take(),
            Some(vec![json!(true), json!("OakRidge"), json!("profile-a")])
        );
        w.finger(&[outside], TouchPhase::Ended);
        w.expect("home", 1001);
        assert!(!w.ui.get_players_open() && w._requests.try_recv().is_err());
    }

    #[test]
    fn finger_drag_and_wheel_scroll_without_activating_hidden_row() {
        let (mut w, mut data) = setup(800, 480);
        data["auth"]["savedPlayers"]["accounts"] =
            json!((0..64).map(|i| format!("Player {i}")).collect::<Vec<_>>());
        w.put_players(&data);
        w.host
            .controller
            .borrow_mut()
            .input_mode_changed(&w.ui, false);
        w.finger(&[w.center(1001)], TouchPhase::Ended);
        w.load_players(&data);
        let top = w.center(18701).1;
        w.finger(
            &[(220., 255.), (220., 225.), (220., 175.), (220., 125.)],
            TouchPhase::Ended,
        );
        assert!(w.center(18701).1 < top);
        assert!(
            !w.ui.get_dialog_open() && w.ui.get_players_open() && w._requests.try_recv().is_err()
        );
        w.draw();
        let before_wheel = w.center(18701).1;
        w.ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(220., 170.),
            delta_x: 0.,
            delta_y: -240.,
        });
        w.draw();
        assert!(w.center(18701).1 < before_wheel && w.ui.get_players_selection_clipped());
        w.host
            .controller
            .borrow_mut()
            .input_mode_changed(&w.ui, true);
        w.press(ACCEPT);
        w.expect("home", 18701);
        assert!(!w.ui.get_players_selection_clipped() && !w.ui.get_expanded_profile());
        w.press(DOWN);
        w.expect("home", 18702);
        assert!(
            w.ui.get_players_open() && !w.ui.get_dialog_open() && w._requests.try_recv().is_err()
        );
    }

    #[test]
    fn narrow_analog_repeat_scroll_and_busy_skip() {
        let (mut w, mut data) = setup(800, 480);
        data["auth"]["gamertag"] = "Very long name ".repeat(7).into();
        data["auth"]["savedPlayers"]["accounts"] =
            json!((0..64).map(|i| format!("Player {i}")).collect::<Vec<_>>());
        w.put_players(&data);
        w.press(UP);
        if w.at() == 1002 {
            w.press(UP);
        }
        w.expect("home", 1001);
        w.press(ACCEPT);
        w.load_players(&data);
        let stick = PadFrame {
            left_y: 0.9,
            ..Default::default()
        };
        w.sample(stick.clone(), Duration::ZERO);
        w.sample(stick.clone(), REPEAT_FIRST - Duration::from_millis(1));
        w.expect("home", 18702);
        w.sample(stick.clone(), Duration::from_millis(1));
        w.expect("home", 18703);
        for i in 4..=12 {
            w.sample(stick.clone(), REPEAT_NEXT);
            w.expect("home", 18700 + i);
            assert!(w.rect().top >= 82. && w.rect().bottom < 300.);
        }
        w.capture("players-scroll");
        w.sample(PadFrame::default(), Duration::ZERO);
        w.press(ACCEPT);
        assert!(w.ui.get_dialog_detail().contains("Player 10"));
        w.press(BACK);
        w.expect("home", 18712);
        let y = w.rect().top;
        w.sample(
            PadFrame {
                right_y: 0.8,
                ..Default::default()
            },
            Duration::from_millis(80),
        );
        assert!(w.rect().top < y);
        w.sample(
            PadFrame {
                right_y: 1.,
                ..Default::default()
            },
            Duration::from_millis(500),
        );
        assert!(w.ui.get_players_selection_clipped() && w.rect().bottom < 83.);
        w.press(ACCEPT);
        w.expect("home", 18712);
        assert!(
            w.ui.get_players_open()
                && !w.ui.get_dialog_open()
                && !w.ui.get_players_selection_clipped()
        );
        w.press(DOWN);
        w.expect("home", 18713);
        assert!(w.rect().top >= 82. && w.rect().bottom < 300.);
        data["gameOperation"] = json!({"kind":"launch","status":"running"});
        w.put_players(&data);
        w.expect("home", 18701);
        assert!(!w.ui.get_player_panel().can_add && !w.ui.get_player_panel().can_switch);
        w.press(DOWN);
        w.expect("home", 18767);
        w.press(BACK);
        w.expect("home", 1001);
        assert!(w._requests.try_recv().is_err());
    }

    #[test]
    fn explicit_add_uses_player_role_and_manage_opens_accounts() {
        let (mut w, data) = setup(1280, 800);
        w.press(UP);
        w.press(ACCEPT);
        w.load_players(&data);
        for _ in 0..4 {
            w.press(DOWN);
        }
        w.expect("home", 18766);
        w.press(ACCEPT);
        let args = w
            .host
            .controller
            .borrow_mut()
            .browser_request
            .take()
            .unwrap();
        assert_eq!(
            args,
            vec![json!(true), json!("OakRidge"), json!("profile-a")]
        );
        assert!(w._requests.try_recv().is_err());
        // Dismiss the external chooser without selecting a browser.
        w.press(DOWN);
        w.expect("home", 18767);
        w.press(ACCEPT);
        w.expect("settings", 6203);
        let manage = w.host.controller.borrow().registry.rect(6137).unwrap();
        assert!(
            manage.top > 62. && manage.bottom < 800.,
            "account section: {manage:?}"
        );
        w.press(BACK);
        w.expect("settings", 1104);
        assert!(!w.ui.get_players_open() && w._requests.try_recv().is_err());
        // Reopening here must not restore the Manage button from Home.
        w.tap_player(45., 45.);
        w.expect("settings", 18701);
        w.press(BACK);
        w.expect("settings", 1001);
        assert!(w._requests.try_recv().is_err());
    }

    #[test]
    fn consented_cold_start_reads_only_and_add_revalidates_browser_scope() {
        let (mut w, data) = setup(1280, 800);
        let mut cold = data.clone();
        cold["auth"]["savedAccountsEnabled"] = Value::Null;
        cold["auth"]["savedPlayers"] = Value::Null;
        cold["savedPlayersSupported"] = false.into();
        w.put_players(&cold);
        w.press(UP);
        w.press(ACCEPT);
        w.tick_players();
        let read = w.packet("saved-accounts", json!([]));
        w.reply_players(&read, &json!({"enabled":true}));
        w.tick_players();
        assert!(w._requests.try_recv().is_err());
        cold["auth"]["savedAccountsEnabled"] = true.into();
        w.put_players(&cold);
        w.load_players(&data);
        for _ in 0..4 {
            w.press(DOWN);
        }
        w.press(ACCEPT);
        let args = w
            .host
            .controller
            .borrow_mut()
            .browser_request
            .take()
            .unwrap();
        w.host.controller.borrow_mut().save_signin_browser(
            &w.ui,
            &w.host.wire,
            "fixture-browser",
            args,
        );
        let save = w.packet("set-signin-browser", json!(["fixture-browser"]));
        w.reply_players(&save, &json!({}));
        w.packet("login", json!([true, "OakRidge", "profile-a"]));
        w.expect("home", 1001);
        assert!(!w.ui.get_players_open());
    }

    #[test]
    fn pending_startup_offer_waits_for_panel_close() {
        let (mut w, mut data) = setup(1280, 800);
        data["settings"]["multiAccountEnabled"] = false.into();
        w.put_players(&data);
        let preview = crate::core_save_import::PREVIEW;
        w.host
            .controller
            .borrow_mut()
            .implemented
            .extend([preview.to_owned()]);
        w.tick_players();
        let id = w.packet(preview, json!([true]));
        w.press(UP);
        w.press(ACCEPT);
        w.reply_players(
            &id,
            &json!({"gameCount":1,"review":"fixture","destination":"/inert"}),
        );
        w.tick_players();
        w.expect("home", 18701);
        assert!(w.ui.get_players_open() && !w.ui.get_dialog_open());
        w.press(BACK);
        w.tick_players();
        assert!(!w.ui.get_players_open() && w.ui.get_dialog_open());
        assert!(w._requests.try_recv().is_err());
    }

    #[test]
    fn signed_out_unknown_and_legacy_backend_do_not_offer_stale_players() {
        let (mut w, mut data) = setup(1280, 800);
        data["savedPlayersSupported"] = false.into();
        data["savedPlayersProbeOnRead"] = false.into();
        w.put_players(&data);
        w.press(UP);
        w.press(ACCEPT);
        w.tick_players();
        assert_eq!(
            w.ui.get_player_panel().note,
            Lang::new("en").t("auth.players_unsupported")
        );
        assert!(w.ui.get_player_panel().can_add && !w.ui.get_player_panel().can_switch);
        for stored in [json!(false), Value::Null] {
            data["auth"] = json!({"stored":stored,"savedAccountsEnabled":true});
            w.put_players(&data);
            w.tick_players();
            let panel = w.ui.get_player_panel();
            assert!(
                !panel.active
                    && !panel.can_add
                    && !panel.can_switch
                    && panel.subscription.is_empty()
            );
            assert_eq!(panel.saved.row_count(), 0);
            assert!(!panel.note.is_empty());
        }
        w.press(DOWN);
        w.expect("home", 18767);
        w.press(BACK);
        assert!(w._requests.try_recv().is_err());
        assert_eq!(Lang::new("cs").t("players.title"), "Kdo hraje?");
        assert_eq!(Lang::new("de").t("players.title"), "Who’s playing?");
    }

    #[test]
    fn single_account_never_opts_in_and_profile_is_reachable() {
        let (mut w, mut data) = setup(1280, 800);
        data["settings"]["multiAccountEnabled"] = false.into();
        data["auth"]["savedAccountsEnabled"] = Value::Null;
        data["auth"]["player"] = Value::Null;
        data["auth"]["subscription"]["status"] = "expired".into();
        w.put_players(&data);
        w.press(UP);
        w.press(ACCEPT);
        w.tick_players();
        assert!(w.ui.get_player_panel().subscription.is_empty());
        assert_eq!(w.ui.get_player_panel().saved.row_count(), 0);
        w.press(BACK);
        w.expect("home", 1001);
        assert!(w._requests.try_recv().is_err());
        w.press(ACCEPT);
        w.press(ACCEPT);
        assert!(w.ui.get_expanded_profile() && !w.ui.get_players_open());
        let mut reads = 0;
        for frame in w._requests.try_iter() {
            let packet: Value = serde_json::from_slice(&frame[4..]).unwrap();
            assert_eq!(packet["method"], "xbox-social-people");
            assert_eq!(packet["args"][1], "me");
            reads += 1;
        }
        assert!(reads > 0);
        w.press(BACK);
        if w.ui.get_social_open() {
            w.press(BACK);
        }
        w.expect("home", 1001);
        w.press(ACCEPT);
        w.press(DOWN);
        w.expect("home", 18766);
        w.press(ACCEPT);
        w.expect("settings", 6203);
        w.tick_players();
        assert!(
            w._requests.try_recv().is_err() && w.host.controller.borrow().browser_request.is_none()
        );
        assert_eq!(
            w.host.controller.borrow().snapshot(),
            &crate::domain::json::Json::from_value(&data)
        );
    }
}
