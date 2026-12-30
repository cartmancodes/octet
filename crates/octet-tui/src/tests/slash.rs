//! Slash commands, as the user types them.
use super::*;

#[tokio::test]
async fn model_command_rejects_busy_switch_and_preserves_current_session() {
    let mut app = app();
    app.conn.start_turn();
    assert!(matches!(
        command(&mut app, "/model claude example").await,
        Action::Continue
    ));
    assert_eq!(app.conn.engine, octet_core::Engine::CODEX);
    assert_eq!(app.conn.session, "thread-1");
    crate::test_support::idle(&mut app);
    let Action::Exit(Exit::Model(selection)) = command(&mut app, "/model claude example").await
    else {
        panic!("expected a model switch");
    };
    assert_eq!(selection.provider, octet_core::Engine::CLAUDE);
    assert_eq!(selection.model.as_deref(), Some("example"));
}
#[tokio::test]
async fn model_command_refuses_a_mistyped_command_without_reconnecting() {
    let mut app = app();
    crate::test_support::idle(&mut app);
    for bad in [
        "/model /bogus-id",
        "/model claude /bogus-id",
        "/model codex//x",
    ] {
        assert!(
            matches!(command(&mut app, bad).await, Action::Continue),
            "{bad}"
        );
        assert_eq!(app.conn.engine, octet_core::Engine::CODEX, "{bad}");
        assert_eq!(app.conn.session, "thread-1", "{bad}");
        assert_eq!(
            last_note(&app),
            octet_core::SelectionError::InvalidModel.to_string(),
            "{bad}"
        );
    }
    // The provider-qualified form still switches.
    assert!(matches!(
        command(&mut app, "/model claude example").await,
        Action::Exit(Exit::Model(_))
    ));
}
#[tokio::test]
async fn a_switch_to_claude_with_unreadable_settings_is_refused_naming_the_file() {
    let data = octet_testkit::TempDir::new("octet-tui-unreadable-settings");
    std::fs::create_dir_all(data.path()).unwrap();
    let path = data.path().join("settings.json");
    std::fs::write(&path, r#"{"claude_auth": "sk-ant-secret-looking"}"#).unwrap();
    let mut app = app();
    app.conn.data_dir = Some(data.path().to_owned());
    assert!(matches!(
        command(&mut app, "/model claude example").await,
        Action::Continue
    ));
    assert_eq!(app.conn.engine, octet_core::Engine::CODEX);
    let shown = last_note(&app);
    assert!(
        shown.contains("Claude's default sign-in is unknown"),
        "{shown}"
    );
    assert!(shown.contains(&path.display().to_string()), "{shown}");
    assert!(!shown.contains("sk-ant"), "never the contents");
    // Readable again: the switch goes ahead.
    std::fs::write(&path, r#"{"claude_auth": "key"}"#).unwrap();
    assert!(matches!(
        command(&mut app, "/model claude example").await,
        Action::Exit(Exit::Model(_))
    ));
}
#[tokio::test]
async fn aliases_dispatch_like_their_command() {
    let mut app = app();
    assert!(matches!(
        command(&mut app, "/exit").await,
        Action::Exit(Exit::Quit)
    ));
}
#[tokio::test]
async fn model_help_and_invalid_syntax_never_restart_a_session() {
    let mut app = app();
    for input in ["/model", "/model unknown model", "/model claude/"] {
        assert!(matches!(command(&mut app, input).await, Action::Continue));
        assert_eq!(app.conn.session, "thread-1");
    }
}

#[tokio::test]
async fn failed_goal_pause_still_says_the_goal_stopped() {
    let dir = octet_testkit::TempDir::new("octet-tui-goal-unwritable");
    // A file where the store expects its directory makes every save fail.
    std::fs::write(dir.path(), b"not a directory").unwrap();
    let mut app = app();
    let store = octet_core::goal::GoalStore::new(dir.path(), std::path::Path::new("/project"));
    assert!(app.goals.attach(store).await.is_err());
    app.goals.set_goal(Some(
        octet_core::goal::Goal::new("Ship the project").unwrap(),
    ));
    assert!(matches!(
        command(&mut app, "/goal pause").await,
        Action::Continue
    ));
    assert!(
        app.status_line
            .starts_with("Goal paused, but saving it failed:"),
        "{}",
        app.status_line
    );
    assert!(!app.goals.is_active());
}
#[tokio::test]
async fn pausing_a_completed_goal_preserves_completion() {
    let mut app = app();
    let mut goal = octet_core::goal::Goal::new("Ship the project").unwrap();
    goal.finish_turn(
        &octet_core::Outcome::Completed,
        "Verified tests.\n[[OCTET_GOAL_COMPLETE]]",
        true,
    );
    app.goals.set_goal(Some(goal));
    command(&mut app, "/goal pause").await;
    assert_eq!(
        app.goals.goal().unwrap().status(),
        octet_core::goal::Status::Complete
    );
    assert!(matches!(
        command(&mut app, "/goal resume").await,
        Action::Continue
    ));
}
#[tokio::test]
async fn copy_reports_the_size_of_the_last_reply() {
    let mut app = app();
    assert!(matches!(command(&mut app, "/copy").await, Action::Continue));
    assert_eq!(app.status_line, "Nothing to copy yet");
    app.event(octet_core::Event::Started);
    app.event(octet_core::Event::Text("hello".into()));
    app.event(octet_core::Event::Finished {
        outcome: octet_core::Outcome::Completed,
    });
    assert_eq!(app.last_reply(), Some("hello"));
    assert!(matches!(command(&mut app, "/copy").await, Action::Continue));
    assert_eq!(app.status_line, "Copied 5 B to the clipboard");
    // The reply went out as OSC 52, base64 of "hello".
    crate::terminal::WRITTEN.with(|written| {
        assert!(
            written.borrow().ends_with(b"\x1b]52;c;aGVsbG8=\x07"),
            "{:?}",
            written.borrow()
        );
    });
}
/// An interface whose data directory is `dir`, as the journal's parent decides it.
fn app_in(dir: &std::path::Path) -> App {
    let mut app = app();
    app.conn.journal = dir.join("journal.jsonl");
    app
}
#[tokio::test]
async fn remote_control_with_an_unknown_argument_lists_what_it_takes() {
    let mut app = app();
    assert!(matches!(
        command(&mut app, "/remote-control bogus").await,
        Action::Continue
    ));
    let text = app.entries_text();
    assert!(text.contains("/remote-control pair"), "{text}");
}
/// `/remote-control`: the hub's state, and pairing a phone with a question at the desk, against a
/// stand-in hub (on a control socket in a temporary directory, or in process with the clock paused).
mod remote_control {
    use super::*;
    use crate::{
        pairing::{ANSWER_WITHIN, Control, NOT_PAIRED, PHONE_LEFT, POLL_EVERY, TIMED_OUT},
        remote,
    };
    use serde_json::{Value, json};
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    /// The link the stand-in hub opens.
    const LINK: &str =
        "octet://pair/AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyAhIiMkJSYnKCkqKywtLi8w";
    /// The question `octet pair` asks about the stand-in phone.
    const ASKS: &str = "Phone shows 482 913? Pair \"Pixel\" (ios)? [y/N]";

    /// The opening the scripted hub's `pair_secret` names: an id as the hub makes them.
    const ATTEMPT: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90";
    /// The pairing the scripted hub holds, and another it might hold in its place.
    const HELD: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f0";
    const OTHER: &str = "ffeeddccbbaa99887766554433221100";

    /// A hub that answers from a script, keeping every request.
    #[derive(Clone)]
    struct Hub {
        /// Its `status` answer.
        status: Value,
        /// Its `pair_wait` answers in turn; the last one repeats.
        waits: Arc<Mutex<VecDeque<Value>>>,
        /// Its `pair_answer` answer to a yes, then to a no.
        answers: (Value, Value),
        /// Every request so far.
        asked: Arc<Mutex<Vec<Value>>>,
    }

    impl Hub {
        /// A hub holding the phone `waits` tells of, pairing it on a yes.
        fn new(waits: Vec<Value>) -> Self {
            Self {
                status: json!({"relay": "registered", "devices": 1}),
                waits: Arc::new(Mutex::new(waits.into())),
                answers: (
                    json!({"paired": true, "device": "Pixel"}),
                    json!({"paired": false}),
                ),
                asked: Arc::default(),
            }
        }

        /// A hub answering a no with `refusal`.
        fn refusing(waits: Vec<Value>, refusal: Value) -> Self {
            Self {
                answers: (json!({"paired": true, "device": "Pixel"}), refusal),
                ..Self::new(waits)
            }
        }

        /// The `type` of every request so far.
        fn kinds(&self) -> Vec<String> {
            let asked = self.asked.lock().unwrap();
            asked
                .iter()
                .map(|request| request["type"].as_str().unwrap().to_owned())
                .collect()
        }

        /// Every `pair_answer` so far.
        fn answered(&self) -> Vec<Value> {
            let asked = self.asked.lock().unwrap();
            asked
                .iter()
                .filter(|request| request["type"] == "pair_answer")
                .cloned()
                .collect()
        }

        /// Serves this script on the control socket of the hub whose files are in `directory`.
        fn serve(&self, directory: &std::path::Path) -> tokio::task::JoinHandle<()> {
            let run = octet_core::remote::run::run_dir(directory);
            std::fs::create_dir_all(&run).unwrap();
            let listener = tokio::net::UnixListener::bind(run.join("hub.sock")).unwrap();
            let hub = self.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let hub = hub.clone();
                    tokio::spawn(async move {
                        let (read, mut write) = stream.into_split();
                        let mut line = String::new();
                        BufReader::new(read).read_line(&mut line).await.unwrap();
                        let request: Value = serde_json::from_str(&line).unwrap();
                        let reply = hub.call(&request).await.unwrap();
                        let _ = write.write_all(format!("{reply}\n").as_bytes()).await;
                    });
                }
            })
        }
    }

    impl Control for Hub {
        async fn call(&self, request: &Value) -> Option<Value> {
            // Answered after a turn of the runtime, as a socket would be.
            tokio::task::yield_now().await;
            self.asked.lock().unwrap().push(request.clone());
            Some(match request["type"].as_str()? {
                "status" => self.status.clone(),
                "pair_secret" => json!({"link": LINK, "attempt": ATTEMPT}),
                // A wait names the opening it is for, as the hub requires.
                "pair_wait" if request["attempt"] != ATTEMPT => {
                    json!({"error": "pair_wait needs attempt"})
                }
                "pair_wait" => {
                    let mut waits = self.waits.lock().unwrap();
                    if waits.len() > 1 {
                        waits.pop_front().unwrap()
                    } else {
                        waits[0].clone()
                    }
                }
                "pair_answer" if request["accept"] == true => self.answers.0.clone(),
                "pair_answer" => self.answers.1.clone(),
                _ => json!({"error": "Unknown request"}),
            })
        }
    }

    /// The hub's question about the phone called Pixel, held as pairing `pending`.
    fn question(pending: &str, replaces: bool) -> Value {
        json!({"pending": pending, "code": "482913", "name": "Pixel", "platform": "ios", "replaces": replaces})
    }

    /// Opens a pairing on `hub` the way `/remote-control pair` does.
    async fn open(app: &mut App, hub: &Hub) {
        run_job(app, Action::Job(crate::jobs::Job::pair(hub.clone()))).await;
        assert!(app.pairing.is_some(), "{}", app.entries_text());
    }

    /// Waits for what the pairing tells next, and acts on it as the event loop does.
    async fn told(app: &mut App) {
        let told = app
            .pairing
            .as_mut()
            .expect("a pairing is open")
            .next()
            .await;
        remote::apply(app, told);
    }

    /// The open question's prompt.
    fn asking(app: &App) -> Option<String> {
        let wait = app.pairing.as_ref()?;
        wait.question.as_ref().map(crate::pairing::Question::prompt)
    }

    /// The screen, drawn 100 by 40.
    fn screen(app: &mut App) -> String {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
        terminal
            .draw(|frame| crate::view::draw(frame, app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..40)
            .map(|y| {
                (0..100)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The last thing the transcript says.
    fn last_said(app: &App) -> String {
        app.chat
            .entries
            .back()
            .map(|entry| entry.text.clone())
            .unwrap_or_default()
    }

    /// Presses `code`.
    async fn press(app: &mut App, code: KeyCode) {
        key_action(app, &RecordingVendor::default(), KeyEvent::from(code)).await;
    }

    #[tokio::test]
    async fn pair_shows_the_qr_then_asks_with_the_code() {
        let dir = octet_testkit::TempDir::new("octet-rc-ask");
        let hub = Hub::new(vec![question(HELD, false)]);
        let _served = hub.serve(dir.path());
        let mut app = app_in(dir.path());
        let action = command(&mut app, "/remote-control pair").await;
        assert!(matches!(&action, Action::Job(job) if job.label == "Opening a pairing…"));
        run_job(&mut app, action).await;
        let text = app.entries_text();
        assert!(text.contains('█') || text.contains('▀'), "{text}");
        assert!(text.lines().any(|line| line == LINK), "{text}");
        assert!(
            text.contains("Expires in 10 minutes · works once"),
            "{text}"
        );
        assert!(
            text.contains("On the phone: open the Octet app → Pair → scan, or open the link"),
            "{text}"
        );
        // The link carries the secret: it stays off the status line.
        assert!(!app.status_line.contains(LINK), "{}", app.status_line);
        // The QR first; the question once the hub holds a phone.
        assert_eq!(asking(&app), None);
        told(&mut app).await;
        assert_eq!(asking(&app).as_deref(), Some(ASKS));
        let drawn = screen(&mut app);
        assert!(drawn.contains(ASKS), "{drawn}");
        assert_eq!(hub.kinds()[..3], ["status", "pair_secret", "pair_wait"]);
    }

    #[tokio::test]
    async fn remote_control_pair_on_a_narrow_terminal_asks_to_widen_it() {
        let dir = octet_testkit::TempDir::new("octet-rc-narrow");
        let _served = Hub::new(vec![json!({"expired": true})]).serve(dir.path());
        let mut app = app_in(dir.path());
        app.last_width = 40;
        let action = command(&mut app, "/remote-control pair").await;
        run_job(&mut app, action).await;
        let text = app.entries_text();
        assert!(
            text.contains("Widen the terminal to show the QR code"),
            "{text}"
        );
        assert!(text.lines().any(|line| line == LINK), "{text}");
        assert!(!text.contains('█') && !text.contains('▀'), "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn answering_yes_pairs_and_no_does_not() {
        for (code, pairs) in [
            (KeyCode::Char('y'), true),
            (KeyCode::Char('Y'), true),
            (KeyCode::Char('n'), false),
            (KeyCode::Enter, false),
            (KeyCode::Esc, false),
        ] {
            let hub = Hub::new(vec![question(HELD, false)]);
            let mut app = app();
            open(&mut app, &hub).await;
            told(&mut app).await;
            assert_eq!(asking(&app).as_deref(), Some(ASKS));
            // A key typed as the question appears does not answer it.
            press(&mut app, code).await;
            assert_eq!(asking(&app).as_deref(), Some(ASKS), "{code:?}");
            app.pairing.as_mut().unwrap().arm();
            // Nor does any other key, nor does it reach the prompt box.
            press(&mut app, KeyCode::Char('x')).await;
            assert_eq!(asking(&app).as_deref(), Some(ASKS), "{code:?}");
            assert_eq!(app.composer.editor.text(), "");
            // That key was typing: no is one key, yes two in a row, each after a quiet moment.
            app.pairing.as_mut().unwrap().arm();
            if pairs {
                press(&mut app, code).await;
                assert_eq!(asking(&app).as_deref(), Some(ASKS), "{code:?}");
                app.pairing.as_mut().unwrap().arm();
            }
            press(&mut app, code).await;
            assert_eq!(asking(&app), None, "{code:?}");
            told(&mut app).await;
            assert!(app.pairing.is_none(), "{code:?}");
            let said = if pairs {
                "Paired \"Pixel\""
            } else {
                NOT_PAIRED
            };
            assert_eq!(last_said(&app), said, "{code:?}");
            assert_eq!(
                hub.answered(),
                [json!({"type": "pair_answer", "pending": HELD, "accept": pairs})],
                "{code:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_question_that_arrives_over_the_palette_is_seen_and_answered() {
        for (code, said) in [
            (KeyCode::Char('y'), "Paired \"Pixel\""),
            (KeyCode::Char('n'), NOT_PAIRED),
        ] {
            let hub = Hub::new(vec![question(HELD, false)]);
            let mut app = app();
            open(&mut app, &hub).await;
            // The owner opens the palette while waiting for a phone; then the phone comes.
            key_action(&mut app, &RecordingVendor::default(), ctrl('p')).await;
            assert!(app.overlay.palette);
            told(&mut app).await;
            // The question is on top: drawn, and what the keys answer.
            let drawn = screen(&mut app);
            // The dialog's own keys line: the status line repeats the prompt, not these.
            assert!(
                drawn.contains("Y  Yes     N / Enter / Esc  No"),
                "{code:?}: {drawn}"
            );
            assert!(
                !drawn.contains("Commands · ↑ ↓ choose"),
                "{code:?}: {drawn}"
            );
            // Nor can the palette open over it.
            key_action(&mut app, &RecordingVendor::default(), ctrl('p')).await;
            assert!(!app.overlay.palette, "{code:?}");
            app.pairing.as_mut().unwrap().arm();
            // Drawn again, it stays armed: nothing covers it.
            screen(&mut app);
            // Ctrl+P was typing at the question: yes needs Y twice in a row.
            if code == KeyCode::Char('y') {
                press(&mut app, code).await;
                assert_eq!(asking(&app).as_deref(), Some(ASKS));
                app.pairing.as_mut().unwrap().arm();
            }
            press(&mut app, code).await;
            assert_eq!(asking(&app), None, "{code:?}");
            told(&mut app).await;
            assert_eq!(last_said(&app), said, "{code:?}");
            assert_eq!(
                hub.answered(),
                [
                    json!({"type": "pair_answer", "pending": HELD, "accept": code == KeyCode::Char('y')})
                ]
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn typing_at_the_pairing_question_never_says_yes() {
        let quiet = crate::app::APPROVAL_ARM + std::time::Duration::from_millis(50);
        let hub = Hub::new(vec![question(HELD, false)]);
        let mut app = app();
        open(&mut app, &hub).await;
        told(&mut app).await;
        screen(&mut app);
        crate::clock::advance(quiet);
        // A key straight after typing does not answer.
        press(&mut app, KeyCode::Char('m')).await;
        press(&mut app, KeyCode::Char('y')).await;
        assert_eq!(asking(&app).as_deref(), Some(ASKS));
        // Typed into, Yes needs Y twice in a row, each after a quiet moment.
        assert!(screen(&mut app).contains("Yes needs Y twice"));
        crate::clock::advance(quiet);
        press(&mut app, KeyCode::Char('y')).await;
        assert_eq!(asking(&app).as_deref(), Some(ASKS));
        crate::clock::advance(quiet);
        press(&mut app, KeyCode::Char('y')).await;
        assert_eq!(asking(&app), None);
        told(&mut app).await;
        assert_eq!(last_said(&app), "Paired \"Pixel\"");
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_key_refused_as_too_soon_counts_as_typing_at_the_question() {
        let quiet = crate::app::APPROVAL_ARM + std::time::Duration::from_millis(50);
        let hub = Hub::new(vec![question(HELD, false)]);
        let mut app = app();
        open(&mut app, &hub).await;
        told(&mut app).await;
        screen(&mut app);
        // "yn" typed as the question appears: both refused as too soon.
        press(&mut app, KeyCode::Char('y')).await;
        press(&mut app, KeyCode::Char('n')).await;
        crate::clock::advance(quiet);
        press(&mut app, KeyCode::Char('y')).await;
        assert_eq!(asking(&app).as_deref(), Some(ASKS), "one Y said yes");
        crate::clock::advance(quiet);
        press(&mut app, KeyCode::Char('y')).await;
        assert_eq!(asking(&app), None);
    }

    #[tokio::test(start_paused = true)]
    async fn typing_just_before_the_question_appears_counts_as_typing_at_it() {
        let quiet = crate::app::APPROVAL_ARM + std::time::Duration::from_millis(50);
        let hub = Hub::new(vec![question(HELD, false)]);
        let mut app = app();
        open(&mut app, &hub).await;
        // A word typed into the prompt, the question drawn 0.2 s later.
        for c in "hey".chars() {
            press(&mut app, KeyCode::Char(c)).await;
        }
        crate::clock::advance(std::time::Duration::from_millis(200));
        told(&mut app).await;
        assert!(screen(&mut app).contains("Yes needs Y twice"));
        crate::clock::advance(quiet);
        press(&mut app, KeyCode::Char('y')).await;
        assert_eq!(asking(&app).as_deref(), Some(ASKS), "one Y said yes");
    }

    #[tokio::test(start_paused = true)]
    async fn a_paste_at_the_pairing_question_counts_as_typing() {
        let hub = Hub::new(vec![question(HELD, false)]);
        let mut app = app();
        open(&mut app, &hub).await;
        told(&mut app).await;
        screen(&mut app);
        crate::clock::advance(std::time::Duration::from_secs(3));
        crate::input::paste(&mut app, "y");
        crate::clock::advance(std::time::Duration::from_secs(3));
        press(&mut app, KeyCode::Char('y')).await;
        assert_eq!(
            asking(&app).as_deref(),
            Some(ASKS),
            "one Y after a paste said yes"
        );
        assert!(screen(&mut app).contains("Yes needs Y twice"));
    }

    #[tokio::test(start_paused = true)]
    async fn ctrl_y_or_alt_y_at_the_pairing_question_is_typing_not_yes() {
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let hub = Hub::new(vec![question(HELD, false)]);
            let mut app = app();
            open(&mut app, &hub).await;
            told(&mut app).await;
            screen(&mut app);
            crate::clock::advance(std::time::Duration::from_secs(3));
            let typed = KeyEvent::new(KeyCode::Char('y'), modifiers);
            key_action(&mut app, &RecordingVendor::default(), typed).await;
            assert_eq!(asking(&app).as_deref(), Some(ASKS), "{modifiers:?}");
            crate::clock::advance(std::time::Duration::from_secs(1));
            press(&mut app, KeyCode::Char('y')).await;
            assert_eq!(
                asking(&app).as_deref(),
                Some(ASKS),
                "{modifiers:?}: not typing"
            );
        }
    }

    /// The review's sequence: the question seen, an approval drawn over it, prose typed (the
    /// keys go to the approval), the approval gone 0.1 s after the last key, answered with D or
    /// closed by itself (a timeout, a cancel, the phone's answer). Shown again, the question is
    /// a fresh first view: the typing counts, so one Y half a second later does not say yes.
    #[tokio::test(start_paused = true)]
    async fn the_question_shown_again_after_an_approval_counts_the_typing_before_it() {
        use std::time::Duration;
        for answered in [true, false] {
            let hub = Hub::new(vec![question(HELD, false)]);
            let mut app = app();
            open(&mut app, &hub).await;
            told(&mut app).await;
            screen(&mut app);
            crate::clock::advance(Duration::from_secs(3));
            app.event(crate::test_support::approval(9, "rm -rf build"));
            screen(&mut app);
            crate::clock::advance(Duration::from_secs(3));
            for c in "please add a cache".chars() {
                press(&mut app, KeyCode::Char(c)).await;
            }
            if answered {
                crate::clock::advance(Duration::from_secs(1));
                press(&mut app, KeyCode::Char('d')).await;
            } else {
                app.event(octet_core::Event::ApprovalClosed(9));
            }
            assert!(app.overlay.approvals.is_empty(), "answered: {answered}");
            crate::clock::advance(Duration::from_millis(100));
            let shown = screen(&mut app);
            assert!(
                shown.contains("Yes needs Y twice"),
                "answered: {answered}\n{shown}"
            );
            crate::clock::advance(Duration::from_millis(500));
            press(&mut app, KeyCode::Char('y')).await;
            assert_eq!(
                asking(&app).as_deref(),
                Some(ASKS),
                "one Y said yes (answered: {answered})"
            );
        }
    }

    /// An approval that arrives and closes between two frames was never drawn over the question,
    /// but the keys typed meanwhile went to it: the question is covered from the moment the
    /// approval arrives, so one Y afterwards does not say yes.
    #[tokio::test(start_paused = true)]
    async fn an_approval_that_comes_and_goes_between_frames_still_covers_the_question() {
        use std::time::Duration;
        let hub = Hub::new(vec![question(HELD, false)]);
        let mut app = app();
        open(&mut app, &hub).await;
        told(&mut app).await;
        screen(&mut app);
        crate::clock::advance(Duration::from_secs(3));
        // No frame from here until the approval has gone.
        app.event(crate::test_support::approval(9, "rm -rf build"));
        for c in "please add a cache".chars() {
            press(&mut app, KeyCode::Char(c)).await;
        }
        app.event(octet_core::Event::ApprovalClosed(9));
        crate::clock::advance(Duration::from_millis(100));
        screen(&mut app);
        crate::clock::advance(Duration::from_millis(500));
        press(&mut app, KeyCode::Char('y')).await;
        assert_eq!(asking(&app).as_deref(), Some(ASKS), "one Y said yes");
    }

    #[tokio::test(start_paused = true)]
    async fn the_pairing_question_seen_again_after_focus_returns_is_a_fresh_view() {
        let quiet = crate::app::APPROVAL_ARM + std::time::Duration::from_millis(50);
        let hub = Hub::new(vec![question(HELD, false)]);
        let mut app = app();
        open(&mut app, &hub).await;
        told(&mut app).await;
        screen(&mut app);
        crate::clock::advance(std::time::Duration::from_secs(3));
        crate::input::focus(&mut app, false);
        screen(&mut app);
        crate::clock::advance(std::time::Duration::from_secs(3));
        crate::input::focus(&mut app, true);
        screen(&mut app);
        press(&mut app, KeyCode::Char('y')).await;
        assert_eq!(
            asking(&app).as_deref(),
            Some(ASKS),
            "the first key on return said yes"
        );
        crate::clock::advance(quiet);
        press(&mut app, KeyCode::Char('y')).await;
        assert_eq!(asking(&app).as_deref(), Some(ASKS), "one Y said yes");
    }

    #[tokio::test(start_paused = true)]
    async fn the_typed_into_pairing_row_is_whole_at_the_narrowest_width() {
        use ratatui::{Terminal, backend::TestBackend};
        let hub = Hub::new(vec![question(HELD, false)]);
        let mut app = app();
        open(&mut app, &hub).await;
        told(&mut app).await;
        screen(&mut app);
        press(&mut app, KeyCode::Char('x')).await;
        let (width, height) = (38, 16);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| crate::view::draw(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        // Borders of the boxes around the dialog are not words.
        let joined: String = rows
            .join(" ")
            .chars()
            .map(|c| {
                if "│╭╮╰╯─".contains(c) {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let shown = joined.split_whitespace().collect::<Vec<_>>().join(" ");
        for wanted in [
            "Keys were typed here: Yes needs Y twice in a row",
            "Y Y Yes N / Enter / Esc No",
        ] {
            assert!(shown.contains(wanted), "{wanted}\n{}", rows.join("\n"));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_pairing_that_replaces_asks_replace() {
        let hub = Hub::new(vec![question(HELD, true)]);
        let mut app = app();
        open(&mut app, &hub).await;
        told(&mut app).await;
        assert_eq!(
            asking(&app).as_deref(),
            Some(
                "Phone shows 482 913? This REMOVES the paired phone \"Pixel\" and pairs the \
                 phone showing the code (ios) in its place. Replace \"Pixel\"? [y/N]"
            )
        );
        app.pairing.as_mut().unwrap().arm();
        press(&mut app, KeyCode::Char('n')).await;
        told(&mut app).await;
        assert_eq!(last_said(&app), NOT_PAIRED);
    }

    #[tokio::test(start_paused = true)]
    async fn the_prompt_ends_when_the_pairing_times_out() {
        let hub = Hub::new(vec![question(HELD, false)]);
        let mut app = app();
        open(&mut app, &hub).await;
        told(&mut app).await;
        let began = tokio::time::Instant::now();
        // Nobody answers: the prompt ends on its own.
        told(&mut app).await;
        let waited = began.elapsed();
        assert!(app.pairing.is_none());
        assert_eq!(last_said(&app), TIMED_OUT);
        assert!(
            (ANSWER_WITHIN..ANSWER_WITHIN + POLL_EVERY * 2).contains(&waited),
            "{waited:?}"
        );
        // The phone was asked after about once a second, and refused once at the end.
        let polls = hub
            .kinds()
            .iter()
            .filter(|kind| *kind == "pair_wait")
            .count();
        assert!((100..=122).contains(&polls), "{polls} asks");
        assert_eq!(
            hub.answered(),
            [json!({"type": "pair_answer", "pending": HELD, "accept": false})]
        );
        assert_eq!(hub.kinds().last().map(String::as_str), Some("pair_answer"));
    }

    #[tokio::test(start_paused = true)]
    async fn the_prompt_ends_when_the_phone_leaves() {
        let held = || {
            vec![
                question(HELD, false),
                question(HELD, false),
                question(HELD, false),
            ]
        };
        let expired = [held(), vec![json!({"expired": true})]].concat();
        let another = [held(), vec![question(OTHER, false)]].concat();
        let left = json!({"error": "The phone left"});
        let late = json!({"error": "Pairing timed out"});
        for (waits, refusal, said) in [
            (expired.clone(), left.clone(), PHONE_LEFT),
            (
                another,
                json!({"error": "No phone is waiting for that answer"}),
                PHONE_LEFT,
            ),
            // The hub's own two minutes ran out first: it says so.
            (expired, late, TIMED_OUT),
        ] {
            let hub = Hub::refusing(waits, refusal);
            let mut app = app();
            open(&mut app, &hub).await;
            told(&mut app).await;
            let began = tokio::time::Instant::now();
            // Nobody answers: the prompt ends because the phone went.
            told(&mut app).await;
            assert!(began.elapsed() < POLL_EVERY * 5, "{:?}", began.elapsed());
            assert!(app.pairing.is_none());
            assert_eq!(last_said(&app), said);
            // One refusal, for that pairing, after the poll that found it gone.
            assert_eq!(
                hub.answered(),
                [json!({"type": "pair_answer", "pending": HELD, "accept": false})]
            );
            assert_eq!(hub.kinds().last().map(String::as_str), Some("pair_answer"));
        }
    }

    #[tokio::test]
    async fn plain_remote_control_reports_hub_relay_and_phones() {
        let dir = octet_testkit::TempDir::new("octet-rc-report");
        let hub = Hub {
            status: json!({"relay": "registered", "devices": 2}),
            ..Hub::new(vec![])
        };
        let _served = hub.serve(dir.path());
        let mut app = app_in(dir.path());
        let action = command(&mut app, "/remote-control").await;
        assert!(matches!(&action, Action::Job(job) if job.label == "Asking the hub…"));
        run_job(&mut app, action).await;
        assert_eq!(
            last_said(&app),
            "Hub: running\nRelay: has the hub\nPhones paired: 2"
        );
        assert_eq!(hub.kinds(), ["status"]);
        assert_eq!(app.conn.session, "thread-1");
        // With no hub there is nothing to ask.
        let none = octet_testkit::TempDir::new("octet-rc-nohub-report");
        let mut app = app_in(none.path());
        let action = command(&mut app, "/remote-control").await;
        run_job(&mut app, action).await;
        assert_eq!(
            last_said(&app),
            "Hub: not running · run \"octet pair\" in a terminal to start it\nRelay: unknown\nPhones paired: unknown"
        );
    }

    #[tokio::test]
    async fn pair_with_no_hub_says_to_run_octet_pair_and_runs_no_command() {
        let dir = octet_testkit::TempDir::new("octet-rc-nohub");
        let mut app = app_in(dir.path());
        let action = command(&mut app, "/remote-control pair").await;
        run_job(&mut app, action).await;
        assert_eq!(
            last_said(&app),
            "The hub isn't running. Run \"octet pair\" in a terminal first."
        );
        assert!(app.pairing.is_none());
        // Nothing was installed, started or written: the data directory is still not there.
        assert!(!dir.path().exists());
    }

    #[tokio::test]
    async fn a_hub_that_cannot_reach_the_relay_says_so_and_opens_nothing() {
        let mut app = app();
        let action = Action::Job(crate::jobs::Job::pair(Unlinked));
        run_job(&mut app, action).await;
        assert_eq!(last_said(&app), "Can't reach the relay at relay.example");
        assert!(app.pairing.is_none());
    }

    /// A hub that answers `status` but gives no link: the relay does not have it.
    struct Unlinked;

    impl Control for Unlinked {
        async fn call(&self, request: &Value) -> Option<Value> {
            // Answered after a turn of the runtime, as a socket would be.
            tokio::task::yield_now().await;
            Some(match request["type"].as_str()? {
                "status" => json!({"relay": "connecting", "devices": 0}),
                _ => json!({"link": null, "reason": "Can't reach the relay at relay.example"}),
            })
        }
    }

    /// The end-to-end check, with stand-in programs recording any run, is
    /// `no_tailscale_ssh_or_mosh_command_is_run` in crates/octet/tests/terminal.rs.
    #[tokio::test]
    async fn remote_control_only_speaks_to_the_hub() {
        // Nothing behind /remote-control can start a program: it only speaks to the hub.
        for (name, source) in [
            ("remote.rs", include_str!("../remote.rs")),
            ("pairing.rs", include_str!("../pairing.rs")),
        ] {
            let source = source.to_lowercase();
            for banned in [
                "command::new",
                "process::command",
                "tailscale",
                "tailnet",
                "mosh",
                "ssh",
            ] {
                assert!(!source.contains(banned), "{name} mentions {banned}");
            }
        }
        // Both forms ask the stand-in hub only control requests, and say nothing of them either.
        let dir = octet_testkit::TempDir::new("octet-rc-nocmd");
        let hub = Hub::new(vec![json!({"expired": true})]);
        let _served = hub.serve(dir.path());
        let mut app = app_in(dir.path());
        for input in ["/remote-control", "/remote-control pair"] {
            let action = command(&mut app, input).await;
            run_job(&mut app, action).await;
        }
        told(&mut app).await;
        assert_eq!(
            hub.kinds(),
            ["status", "status", "pair_secret", "pair_wait"]
        );
        let text = app.entries_text().to_lowercase();
        for banned in ["tailscale", "tailnet", "mosh", "ssh"] {
            assert!(!text.contains(banned), "{text}");
        }
    }
}
#[tokio::test]
async fn goal_commands_start_pause_resume_and_clear_without_a_vendor_turn() {
    let mut app = app();
    assert!(matches!(
        sends(&mut app, "/goal Ship the project").await[..],
        [Command::PromptWithDisplay { .. }]
    ));
    assert_eq!(app.goals.goal().unwrap().objective(), "Ship the project");
    assert!(matches!(
        command(&mut app, "/goal pause").await,
        Action::Continue
    ));
    assert_eq!(
        app.goals.goal().unwrap().status(),
        octet_core::goal::Status::Paused
    );
    crate::test_support::idle(&mut app);
    assert!(matches!(
        sends(&mut app, "/goal resume").await[..],
        [Command::PromptWithDisplay { .. }]
    ));
    let goal = app.goals.goal_mut().unwrap();
    goal.set_status(octet_core::goal::Status::Paused);
    goal.set_turns(octet_core::goal::MAX_GOAL_TURNS);
    assert!(matches!(
        command(&mut app, "/goal resume").await,
        Action::Continue
    ));
    assert_eq!(
        app.goals.goal().unwrap().status(),
        octet_core::goal::Status::Paused
    );
    assert!(matches!(
        command(&mut app, "/goal clear").await,
        Action::Continue
    ));
    assert!(app.goals.goal().is_none());
}
#[tokio::test]
async fn mode_command_switches_live_modes_and_rejects_unknown() {
    let mut app = app();
    assert_eq!(
        sends(&mut app, "/mode auto").await,
        [Command::SetMode(octet_core::Mode::Auto)]
    );
    assert_eq!(app.conn.mode_pending, Some(octet_core::Mode::Auto));
    app.conn.mode_pending = None;
    app.conn.start_turn();
    assert_eq!(
        sends(&mut app, "/mode accept-edits").await,
        [Command::SetMode(octet_core::Mode::AcceptEdits)]
    );
    app.conn.mode_pending = None;
    assert!(matches!(
        command(&mut app, "/mode yolo").await,
        Action::Continue
    ));
    assert!(app.status_line.contains("Unknown mode"));
    assert!(matches!(command(&mut app, "/mode").await, Action::Continue));
    assert!(app.status_line.contains("auto_review"));
}
#[tokio::test]
async fn full_access_requires_idle_ready_session() {
    let mut app = app();
    app.conn.start_turn();
    assert!(matches!(
        command(&mut app, "/mode full-access").await,
        Action::Continue
    ));
    crate::test_support::idle(&mut app);
    app.overlay
        .approvals
        .push_back(crate::test_support::asked(1, "x"));
    assert!(matches!(
        command(&mut app, "/mode full-access").await,
        Action::Continue
    ));
    app.overlay.approvals.clear();
    // No event returns a live session to connecting without resetting the
    // state under test, so the phase is set.
    app.conn.phase = ConnPhase::Connecting;
    assert!(matches!(
        command(&mut app, "/mode full-access").await,
        Action::Continue
    ));
    crate::test_support::idle(&mut app);
    assert!(matches!(
        command(&mut app, "/mode full-access").await,
        Action::Exit(Exit::Mode(octet_core::Mode::FullAccess))
    ));
    app.conn.mode = octet_core::Mode::FullAccess;
    assert!(matches!(
        command(&mut app, "/mode auto").await,
        Action::Exit(Exit::Mode(octet_core::Mode::Auto))
    ));
    assert!(matches!(
        command(&mut app, "/mode full-access").await,
        Action::Continue
    ));
}
#[tokio::test]
async fn a_switch_opencode_2_cannot_make_live_reconnects_to_the_same_session() {
    use octet_core::Mode;
    let vendor = RecordingVendor::default();
    vendor.asks_anew.set(true);
    let mut app = app();
    crate::test_support::idle(&mut app);
    app.conn.mode = Mode::Auto;
    // Shift+Tab as /mode.
    assert!(matches!(
        cycle_mode(&mut app, &vendor),
        Action::Exit(Exit::Mode(Mode::Ask))
    ));
    for target in [Mode::Ask, Mode::AcceptEdits] {
        let action = crate::commands::mode_command(&mut app, &vendor, target.label());
        assert!(matches!(action, Action::Exit(Exit::Mode(to)) if to == target));
    }
    // A running turn is not cut short, and nothing is sent live.
    app.conn.start_turn();
    assert!(matches!(cycle_mode(&mut app, &vendor), Action::Continue));
    assert!(app.status_line.contains("turn"), "{}", app.status_line);
    assert!(vendor.sent.borrow().is_empty());
    // Refused as it starts in ask, the session can go back to auto.
    app.conn.mode = Mode::Ask;
    app.event(octet_core::Event::Stopped);
    vendor.asks_anew.set(false);
    let action = crate::commands::mode_command(&mut app, &vendor, "auto");
    assert!(matches!(action, Action::Exit(Exit::Mode(Mode::Auto))));
}
#[tokio::test]
async fn a_live_mode_switch_is_remembered_as_the_users_choice() {
    let mut app = app();
    crate::test_support::idle(&mut app);
    command(&mut app, "/mode auto").await;
    assert_eq!(app.mode_chosen, octet_core::Mode::Auto);
    // A vendor that refuses it reports another mode; the choice stays.
    app.event(octet_core::Event::ModeChanged(octet_core::Mode::Ask));
    assert_eq!(app.conn.mode, octet_core::Mode::Ask);
    assert_eq!(app.mode_chosen, octet_core::Mode::Auto);
}
#[tokio::test]
async fn cycle_is_ignored_while_a_switch_is_pending() {
    let mut app = app();
    app.conn.mode_pending = Some(octet_core::Mode::AcceptEdits);
    assert!(matches!(
        cycle_mode(&mut app, &RecordingVendor::default()),
        Action::Continue
    ));
    assert!(app.status_line.contains("pending"));
    assert!(matches!(
        command(&mut app, "/mode auto").await,
        Action::Continue
    ));
    assert!(app.status_line.contains("pending"));
}
#[tokio::test]
async fn stopped_session_can_always_leave_full_access() {
    let mut app = app();
    app.conn.mode = octet_core::Mode::FullAccess;
    // No event returns a live session to connecting without resetting the
    // state under test, so the phase is set.
    app.event(octet_core::Event::Stopped);
    assert!(matches!(
        command(&mut app, "/mode ask").await,
        Action::Exit(Exit::Mode(octet_core::Mode::Ask))
    ));
    app.conn.mode = octet_core::Mode::Ask;
    assert!(matches!(
        command(&mut app, "/mode full-access").await,
        Action::Continue
    ));
}
#[tokio::test]
async fn slash_queue_lists_and_clears() {
    let mut app = app();
    app.composer
        .queue
        .push_back(Prompt::plain("first queued".into()));
    command(&mut app, "/queue").await;
    assert!(app.entries_text().contains("first queued"));
    command(&mut app, "/queue clear").await;
    assert!(app.composer.queue.is_empty());
}
#[tokio::test]
async fn effort_alone_says_it_waits_while_a_mode_switch_is_pending() {
    let mut app = app();
    // The session holds commands behind a pending mode switch: it will answer
    // once the switch resolves, and the line must not just vanish.
    app.conn.mode_pending = Some(octet_core::Mode::Ask);
    assert_eq!(sends(&mut app, "/effort").await, [Command::DescribeEffort]);
    let shown = app.entries_text();
    assert!(
        shown.contains("switch to ask is pending")
            && shown.contains("if a prompt waits on it, /effort answers once it completes"),
        "{shown}"
    );
    // With no switch pending, the session answers at once: nothing is said.
    let mut idle = crate::test_support::app_for(octet_core::Engine::CODEX);
    assert_eq!(sends(&mut idle, "/effort").await, [Command::DescribeEffort]);
    assert!(!idle.entries_text().contains("is pending"));
}
#[tokio::test]
async fn effort_command_shows_and_sets() {
    let mut app = app();
    // A provider that takes effort live is asked what is in force and on offer.
    assert_eq!(sends(&mut app, "/effort").await, [Command::DescribeEffort]);
    // Codex takes effort per turn: no reconnect.
    assert_eq!(
        sends(&mut app, "/effort high").await,
        [Command::SetEffort(Some("high".into()))]
    );
    assert_eq!(app.conn.effort.as_deref(), Some("high"));
    // Claude takes it at launch: reconnect to the same session.
    let mut claude = crate::test_support::app_for(octet_core::Engine::CLAUDE);
    crate::test_support::idle(&mut claude);
    assert!(matches!(
        command(&mut claude, "/effort max").await,
        Action::Exit(Exit::Effort(Some(ref level))) if level == "max"
    ));
    assert!(matches!(
        command(&mut app, "/effort two words").await,
        Action::Continue
    ));
}
#[tokio::test]
async fn fork_needs_an_idle_vendor_session() {
    let mut app = app();
    assert!(matches!(
        command(&mut app, "/fork").await,
        Action::Exit(Exit::Fork)
    ));
    app.conn.start_turn();
    assert!(matches!(command(&mut app, "/fork").await, Action::Continue));
    assert_eq!(app.status_line, TURN_OPEN);
    let mut fresh = self::app();
    fresh.conn.session.clear();
    assert!(matches!(
        command(&mut fresh, "/fork").await,
        Action::Continue
    ));
    assert!(
        fresh
            .entries_text()
            .contains("No vendor session to fork yet")
    );
    let mut demo = crate::test_support::app_for(octet_core::Engine::DEMO);
    crate::test_support::idle(&mut demo);
    assert!(matches!(
        command(&mut demo, "/fork").await,
        Action::Continue
    ));
    assert!(
        demo.entries_text()
            .contains("The offline demo has no context to fork")
    );
}
#[tokio::test]
async fn compact_needs_an_idle_session() {
    let mut app = app();
    assert_eq!(sends(&mut app, "/compact").await, [Command::Compact]);
    assert!(app.conn.is_running());
    app.conn.start_turn();
    assert!(matches!(
        command(&mut app, "/compact").await,
        Action::Continue
    ));
    assert_eq!(app.status_line, TURN_OPEN);
}
#[tokio::test]
async fn image_attaches_and_shows_in_the_title() {
    let dir = image_workspace("octet-image-title", &["shot.png"]);
    let mut app = app();
    app.composer.root = dir.path().to_path_buf();
    command(&mut app, "/image shot.png").await;
    assert_eq!(app.composer.images.len(), 1);
    assert_eq!(
        crate::view::chips(&app).as_deref(),
        Some("+ image shot.png")
    );
    let vendor = RecordingVendor::default();
    app.conn.start_turn();
    assert!(app.composer.editor.insert("look"));
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert!(app.composer.images.is_empty());
    let Some(Prompt::Text {
        wire,
        display,
        images,
    }) = app.composer.queue.front()
    else {
        panic!("a text prompt is queued")
    };
    assert_eq!(wire, "look");
    assert_eq!(display, "look\n[+ image shot.png]");
    assert_eq!(images.len(), 1);
}
#[tokio::test]
async fn oversized_or_unknown_images_are_refused() {
    let dir = image_workspace(
        "octet-image-refuse",
        &["notes.txt", "a.png", "b.png", "c.png", "d.png", "e.png"],
    );
    std::fs::File::create(dir.path().join("big.png"))
        .unwrap()
        .set_len(octet_core::IMAGE_LIMIT + 1)
        .unwrap();
    let mut app = app();
    app.composer.root = dir.path().to_path_buf();
    command(&mut app, "/image notes.txt").await;
    command(&mut app, "/image big.png").await;
    command(&mut app, "/image gone.png").await;
    assert!(app.composer.images.is_empty());
    let text = app.entries_text();
    assert!(text.contains("notes.txt is not a PNG, JPEG, GIF or WebP image"));
    assert!(text.contains("big.png is over 5 MiB"));
    assert!(text.contains("Cannot read gone.png"));
    for file in ["a.png", "b.png", "c.png", "d.png", "e.png"] {
        command(&mut app, &format!("/image {file}")).await;
    }
    assert_eq!(app.composer.images.len(), 4);
    assert!(
        app.entries_text()
            .contains("A prompt takes at most 4 images")
    );
    assert_eq!(crate::view::chips(&app).as_deref(), Some("+4 images"));
    // Esc on an empty prompt drops them.
    let vendor = RecordingVendor::default();
    key_action(&mut app, &vendor, key(KeyCode::Esc)).await;
    assert!(app.composer.images.is_empty());
}
#[test]
fn sessions_show_the_first_prompt_and_the_latest_when_it_differs() {
    let mut app = app();
    let summary = |first: &str, last: &str| octet_core::JournalSummary {
        started: std::time::SystemTime::now(),
        engine: "codex".into(),
        cwd: "/work".into(),
        model: None,
        session: format!("t-{first}"),
        first_prompt: Some(first.into()),
        last_prompt: Some(last.into()),
        auth: None,
    };
    let listed = [
        summary("Reply OK1.", "Reply OK39."),
        summary("Only one.", "Only one."),
    ]
    .into_iter()
    .map(|summary| octet_core::RecentSession {
        engine: Engine::CODEX,
        journal: "/j/session-1-1.jsonl".into(),
        summary,
    })
    .collect();
    crate::commands::show_sessions(&mut app, listed);
    let text = app.entries_text();
    assert!(
        text.contains("   Reply OK1.\n   latest: Reply OK39."),
        "{text}"
    );
    assert!(text.contains("   Only one."), "{text}");
    assert!(!text.contains("latest: Only one."), "{text}");
}
#[tokio::test]
async fn resume_picks_the_listed_session() {
    let temp = octet_testkit::TempDir::new("octet-tui-sessions");
    let dir = temp.path();
    std::fs::create_dir_all(dir).unwrap();
    for (stamp, engine, session, prompt) in [
        (1, "codex", "t-1", "first codex prompt"),
        (2, "claude", "c-1", "first claude prompt"),
    ] {
        let data = serde_json::json!({"engine":engine,"cwd":"/work","resume":null,"model":"m1","mode":"ask"});
        let records = [
            ("session", data),
            ("ready", serde_json::json!(session)),
            ("user", serde_json::json!(prompt)),
        ];
        octet_testkit::write_journal(dir, stamp, &records, "");
    }
    let mut app = App::new(
        &Config::new(Engine::CODEX, "codex", "/work"),
        dir.join("session-3-1.jsonl"),
    );
    crate::test_support::idle(&mut app);
    app.conn.session = "t-1".into();
    assert!(matches!(
        command(&mut app, "/resume 1").await,
        Action::Continue
    ));
    assert!(app.entries_text().contains("Run /sessions first"));
    let action = command(&mut app, "/sessions").await;
    run_job(&mut app, action).await;
    let text = app.entries_text();
    assert!(text.contains("1. claude · c-1"), "{text}");
    assert!(text.contains("first claude prompt"));
    assert!(text.contains("2. codex · t-1 (this session)"), "{text}");
    match command(&mut app, "/resume 1").await {
        Action::Exit(Exit::Resume {
            engine,
            session,
            model,
            auth,
        }) => {
            assert_eq!(engine, Engine::CLAUDE);
            assert_eq!(session, "c-1");
            assert_eq!(model.as_deref(), Some("m1"));
            // A journal from before sign-ins were recorded was a subscription's.
            assert_eq!(auth, Some(octet_core::Auth::Subscription));
        }
        _ => panic!("expected a resume"),
    }
    assert!(matches!(
        command(&mut app, "/resume 2").await,
        Action::Continue
    ));
    assert!(app.entries_text().contains("That is this session"));
    command(&mut app, "/resume 9").await;
    assert!(
        app.entries_text()
            .contains("No session 9; /sessions listed 2")
    );
}
#[tokio::test]
async fn claude_refuses_images_it_cannot_take_inline() {
    let dir = image_workspace("octet-image-inline", &[]);
    for name in ["a.png", "b.png", "big.png"] {
        let size = if name == "big.png" { 4 } else { 3 } * 1024 * 1024;
        std::fs::File::create(dir.path().join(name))
            .unwrap()
            .set_len(size)
            .unwrap();
    }
    let mut app = crate::test_support::app_for(octet_core::Engine::CLAUDE);
    app.composer.root = dir.path().to_path_buf();
    command(&mut app, "/image big.png").await;
    assert!(
        app.entries_text()
            .contains("big.png is over 3.75 MiB, the largest image Claude accepts")
    );
    command(&mut app, "/image a.png").await;
    command(&mut app, "/image b.png").await;
    assert_eq!(app.composer.images.len(), 1);
    assert!(app.entries_text().contains("over 5.25 MiB together"));
    // Codex reads the files itself, so its limit is the file size.
    let mut codex = self::app();
    codex.composer.root = dir.path().to_path_buf();
    command(&mut codex, "/image big.png").await;
    assert_eq!(codex.composer.images.len(), 1);
}
#[tokio::test]
async fn up_recalls_a_prompt_with_its_images() {
    let dir = image_workspace("octet-image-recall", &["shot.png"]);
    let mut app = app();
    app.composer.root = dir.path().to_path_buf();
    let vendor = RecordingVendor::default();
    command(&mut app, "/image shot.png").await;
    app.conn.start_turn();
    assert!(app.composer.editor.insert("look"));
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert!(app.composer.images.is_empty());
    app.recall(true);
    assert_eq!(app.composer.editor.text(), "look");
    assert_eq!(app.composer.images.len(), 1);
    assert_eq!(
        crate::view::chips(&app).as_deref(),
        Some("+ image shot.png · 1 queued")
    );
    // Back down: the empty draft, without the recalled images.
    app.recall(false);
    assert!(app.composer.editor.text().is_empty());
    assert!(app.composer.images.is_empty());
}
#[tokio::test]
async fn effort_refuses_a_level_claude_does_not_take() {
    let mut claude = crate::test_support::app_for(octet_core::Engine::CLAUDE);
    crate::test_support::idle(&mut claude);
    assert!(matches!(
        command(&mut claude, "/effort bogus").await,
        Action::Continue
    ));
    assert!(
        claude
            .entries_text()
            .contains("Claude takes effort low, medium, high, xhigh or max")
    );
}
#[tokio::test]
async fn effort_alone_on_claude_names_its_levels() {
    // Claude takes effort at launch, and its levels are known.
    let mut claude = crate::test_support::app_for(octet_core::Engine::CLAUDE);
    crate::test_support::idle(&mut claude);
    assert!(sends(&mut claude, "/effort").await.is_empty());
    assert!(claude.entries_text().contains(
        "Reasoning effort: vendor default. Use /effort <level> (low, medium, high, xhigh, max)"
    ));
}
#[tokio::test]
async fn opencode_takes_effort_live() {
    let mut opencode = crate::test_support::app_for(octet_core::Engine::OPENCODE);
    crate::test_support::idle(&mut opencode);
    // opencode sets the level in the open session: no reconnect.
    assert_eq!(
        sends(&mut opencode, "/effort high").await,
        [Command::SetEffort(Some("high".into()))]
    );
    assert_eq!(opencode.conn.effort.as_deref(), Some("high"));
    assert_eq!(
        sends(&mut opencode, "/effort").await,
        [Command::DescribeEffort]
    );
    // A session that cannot answer: what the interface knows.
    let stopped = RecordingVendor::default();
    stopped.refuse.set(true);
    commands::command(&mut opencode, &stopped, "/effort").await;
    assert!(
        opencode
            .entries_text()
            .contains("Reasoning effort: high. Use /effort <level> (the levels your model offers)")
    );
    // A level opencode refuses puts back the one in force.
    opencode.event(octet_core::Event::Effort(None));
    assert_eq!(opencode.conn.effort, None);
    assert_eq!(
        sends(&mut opencode, "/effort default").await,
        [Command::SetEffort(None)]
    );
}
#[tokio::test]
async fn every_command_needing_no_open_turn_refuses_the_same_way() {
    let guarded: Vec<&Spec> = COMMANDS
        .iter()
        .filter(|spec| spec.requires != Requires::Nothing)
        .collect();
    assert!(guarded.len() >= 6, "the registry lost its guards");
    for spec in guarded {
        for open in ["running", "approval"] {
            let mut app = app();
            if open == "running" {
                app.conn.start_turn();
            } else {
                app.overlay
                    .approvals
                    .push_back(crate::test_support::asked(1, "x"));
            }
            let vendor = RecordingVendor::default();
            let action = commands::command(&mut app, &vendor, &format!("{} 1", spec.name)).await;
            assert!(matches!(action, Action::Continue), "{} ({open})", spec.name);
            assert_eq!(app.status_line, TURN_OPEN, "{} ({open})", spec.name);
            assert!(vendor.sent.borrow().is_empty(), "{} sent", spec.name);
        }
    }
}
#[tokio::test]
async fn sessions_listing_runs_off_the_loop() {
    let mut app = app();
    let action = command(&mut app, "/sessions").await;
    // Nothing is read yet: the journals are read by the job, not the key.
    assert!(matches!(&action, Action::Job(job) if job.label == "Reading recent sessions…"));
    assert!(app.conn.listed.is_empty());
    assert!(!app.entries_text().contains("No earlier vendor sessions"));
    run_job(&mut app, action).await;
    assert!(app.entries_text().contains("No earlier vendor sessions"));
}

/// A job that ends with `done` after `delay`, or never.
fn job_after(delay: Option<Duration>, done: fn() -> crate::jobs::Done) -> crate::jobs::Job {
    crate::jobs::Job {
        label: "Exporting the journal…",
        must_finish: true,
        asker: None,
        work: Box::pin(async move {
            match delay {
                Some(delay) => tokio::time::sleep(delay).await,
                None => std::future::pending().await,
            }
            done()
        }),
    }
}
fn exported() -> crate::jobs::Done {
    crate::jobs::Done::Exported {
        path: "out.jsonl".into(),
        journals: 1,
        skipped: 0,
        result: Ok(()),
    }
}
#[tokio::test]
async fn a_command_refused_while_a_turn_runs_keeps_the_draft() {
    let mut app = app();
    crate::test_support::idle(&mut app);
    app.conn.start_turn();
    let vendor = RecordingVendor::default();
    // Refused by the command table, by /model's own check, and by /mode's.
    for line in ["/new", "/model claude-sonnet-4-6", "/mode full-access"] {
        app.composer.editor.set(line.into());
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
        assert_eq!(app.composer.editor.text(), line);
        assert_eq!(app.status_line, crate::registry::TURN_OPEN, "{line}");
    }
    // A command that ran still takes its line.
    app.composer.editor.set("/session".into());
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(app.composer.editor.text(), "");
}
#[tokio::test]
async fn a_second_job_keeps_the_draft() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.job = Some(crate::jobs::Running::spawn(job_after(None, exported)));
    assert!(app.composer.editor.insert("/sessions"));
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(app.composer.editor.text(), "/sessions");
    assert_eq!(app.status_line, "Wait for: Exporting the journal…");
}
#[tokio::test(start_paused = true)]
async fn a_session_ending_waits_for_its_job_and_reports_it() {
    let running = crate::jobs::Running::spawn(job_after(Some(Duration::from_millis(50)), exported));
    let ended = crate::jobs::finish(Some(running), Duration::from_secs(5)).await;
    // Shown in whichever interface comes next.
    let mut next = app();
    crate::jobs::apply(&mut next, ended.expect("a job was running"));
    assert!(
        next.entries_text()
            .contains("Exported journal to out.jsonl")
    );
}
#[tokio::test(start_paused = true)]
async fn a_job_that_outlives_its_session_is_stopped_with_a_note() {
    let running = crate::jobs::Running::spawn(job_after(None, exported));
    let started = std::time::Instant::now();
    let ended = crate::jobs::finish(Some(running), Duration::from_millis(50)).await;
    assert!(started.elapsed() < Duration::from_secs(2));
    let mut next = app();
    crate::jobs::apply(&mut next, ended.expect("a job was running"));
    assert!(
        next.entries_text()
            .contains("Exporting the journal… did not finish"),
        "{}",
        next.entries_text()
    );
    assert!(
        crate::jobs::finish(None, Duration::from_secs(5))
            .await
            .is_none()
    );
}
#[tokio::test(start_paused = true)]
async fn a_job_carries_into_the_next_session() {
    // A reconnect opens the next interface while the job still runs; the
    // job moves with it and reports there.
    let mut old = app();
    old.job = Some(crate::jobs::Running::spawn(job_after(
        Some(Duration::from_millis(50)),
        exported,
    )));
    let mut next = app();
    next.job = old.job.take();
    let ended = next.job.as_mut().unwrap().wait().await;
    next.job = None;
    crate::jobs::apply(&mut next, ended);
    assert!(
        next.entries_text()
            .contains("Exported journal to out.jsonl")
    );
}
#[tokio::test(start_paused = true)]
async fn quit_waits_only_for_an_export() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WRITTEN: AtomicBool = AtomicBool::new(false);
    let export = crate::jobs::Job {
        label: "Exporting the journal…",
        must_finish: true,
        asker: None,
        work: Box::pin(async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            WRITTEN.store(true, Ordering::SeqCst);
            exported()
        }),
    };
    crate::jobs::on_quit(Some(crate::jobs::Running::spawn(export))).await;
    assert!(WRITTEN.load(Ordering::SeqCst), "quit cut the export short");
    let listing = crate::jobs::Job {
        label: "Reading recent sessions…",
        must_finish: false,
        asker: None,
        work: Box::pin(async {
            std::future::pending::<()>().await;
            exported()
        }),
    };
    let started = std::time::Instant::now();
    crate::jobs::on_quit(Some(crate::jobs::Running::spawn(listing))).await;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "quit waited for a listing"
    );
}
#[tokio::test]
async fn export_resolves_against_the_workspace() {
    let workspace = octet_testkit::TempDir::new("octet-export-workspace");
    std::fs::create_dir_all(workspace.path()).unwrap();
    let journal = workspace.path().join("journal.jsonl");
    std::fs::write(&journal, b"{}\n").unwrap();
    let mut app = app();
    app.composer.root = workspace.path().to_path_buf();
    app.conn.journal = journal;
    let action = command(&mut app, "/export saved.jsonl").await;
    run_job(&mut app, action).await;
    assert!(
        workspace.path().join("saved.jsonl").exists(),
        "{}",
        app.entries_text()
    );
}
#[tokio::test]
async fn export_after_a_reconnect_holds_the_whole_conversation_shown() {
    let workspace = octet_testkit::TempDir::new("octet-export-reconnected");
    std::fs::create_dir_all(workspace.path()).unwrap();
    let first = workspace.path().join("session-1.jsonl");
    let second = workspace.path().join("session-2.jsonl");
    std::fs::write(
        &first,
        b"{\"type\":\"session\",\"seq\":0}\n{\"type\":\"user\",\"seq\":1}\n",
    )
    .unwrap();
    std::fs::write(&second, b"{\"type\":\"session\",\"seq\":0}\n").unwrap();
    let config = Config::new(Engine::CODEX, "codex", workspace.path());
    let mut app = App::new(&config, first.clone());
    app.composer.root = workspace.path().to_path_buf();
    // `/reconnect` keeps this interface and its transcript, on a new journal.
    app.connection(&config, second.clone());
    let action = command(&mut app, "/export saved.jsonl").await;
    run_job(&mut app, action).await;
    let read = |path: &std::path::Path| std::fs::read_to_string(path).unwrap();
    let saved = read(&workspace.path().join("saved.jsonl"));
    assert_eq!(
        saved,
        read(&first) + &read(&second),
        "{}",
        app.entries_text()
    );
    assert!(
        app.entries_text().contains("2 connections"),
        "{}",
        app.entries_text()
    );
    // A fresh interface (`/new`) shows only its own connection.
    let mut fresh = App::new(&config, second.clone());
    fresh.composer.root = workspace.path().to_path_buf();
    fresh.connection(&config, second.clone());
    let action = command(&mut fresh, "/export fresh.jsonl").await;
    run_job(&mut fresh, action).await;
    assert_eq!(read(&workspace.path().join("fresh.jsonl")), read(&second));
}
#[tokio::test]
async fn a_torn_journal_tail_never_runs_into_the_next_journal() {
    let workspace = octet_testkit::TempDir::new("octet-export-torn");
    std::fs::create_dir_all(workspace.path()).unwrap();
    let torn = workspace.path().join("session-1.jsonl");
    let next = workspace.path().join("session-2.jsonl");
    // A journal cut off mid-record, as a crash can leave it.
    std::fs::write(&torn, "{\"type\":\"session\",\"seq\":0}\n{\"type\":\"te").unwrap();
    std::fs::write(&next, "{\"type\":\"session\",\"seq\":0}\n").unwrap();
    let config = Config::new(Engine::CODEX, "codex", workspace.path());
    let mut app = App::new(&config, torn);
    app.composer.root = workspace.path().to_path_buf();
    app.connection(&config, next);
    let action = command(&mut app, "/export saved.jsonl").await;
    run_job(&mut app, action).await;
    let saved = std::fs::read_to_string(workspace.path().join("saved.jsonl")).unwrap();
    assert_eq!(
        saved,
        "{\"type\":\"session\",\"seq\":0}\n{\"type\":\"te\n{\"type\":\"session\",\"seq\":0}\n"
    );
}
/// Runs `/export` over `journals`, as its job does, and returns what it ended with.
async fn export_job(
    journals: Vec<std::path::PathBuf>,
    path: std::path::PathBuf,
) -> (Result<(), octet_core::ExportError>, usize, usize) {
    let mut running = crate::jobs::Running::spawn(crate::jobs::Job::export(journals, path));
    let crate::jobs::Ended::Done(crate::jobs::Done::Exported {
        journals,
        skipped,
        result,
        ..
    }) = running.wait().await
    else {
        panic!("the export did not end");
    };
    (result, journals, skipped)
}
#[test]
fn an_export_of_many_journals_holds_one_open_at_a_time() {
    let test = "tests::slash::an_export_of_many_journals_holds_one_open_at_a_time";
    let workspace = octet_testkit::TempDir::new("octet-export-many");
    std::fs::create_dir_all(workspace.path()).unwrap();
    let journals: Vec<_> = (0..120)
        .map(|n| {
            let journal = workspace.path().join(format!("session-{n}.jsonl"));
            std::fs::write(&journal, format!("{{\"seq\":{n}}}\n")).unwrap();
            journal
        })
        .collect();
    let saved = workspace.path().join("saved.jsonl");
    // Far fewer open files than journals: a copy that opened them all first
    // would fail with "Too many open files".
    octet_testkit::with_open_file_limit(test, 64, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (result, count, skipped) =
            runtime.block_on(export_job(journals.clone(), saved.clone()));
        result.unwrap();
        assert_eq!((count, skipped), (120, 0));
        let want = (0..120)
            .map(|n| format!("{{\"seq\":{n}}}\n"))
            .collect::<Vec<_>>()
            .concat();
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), want);
    });
}
#[tokio::test]
async fn an_export_skips_an_earlier_journal_that_is_gone_and_says_so() {
    let workspace = octet_testkit::TempDir::new("octet-export-missing");
    std::fs::create_dir_all(workspace.path()).unwrap();
    let at = |n: u32| workspace.path().join(format!("session-{n}.jsonl"));
    std::fs::write(at(1), "{\"seq\":1}\n").unwrap();
    std::fs::write(at(3), "{\"seq\":3}\n").unwrap();
    // The middle one was deleted; the current one is the last.
    let saved = workspace.path().join("saved.jsonl");
    let (result, count, skipped) = export_job(vec![at(1), at(2), at(3)], saved.clone()).await;
    result.unwrap();
    assert_eq!((count, skipped), (2, 1));
    assert_eq!(
        std::fs::read_to_string(&saved).unwrap(),
        "{\"seq\":1}\n{\"seq\":3}\n"
    );
    assert_eq!(
        crate::jobs::skipped_words(skipped),
        ". An earlier journal was missing and is not in it"
    );
    // The journal being written is never skipped: with it gone there is
    // nothing to export, and no file is left.
    let again = workspace.path().join("again.jsonl");
    let (result, ..) = export_job(vec![at(1), at(2)], again.clone()).await;
    assert!(
        matches!(result, Err(octet_core::ExportError::Read { .. })),
        "{result:?}"
    );
    assert!(!again.exists());
}
#[tokio::test]
async fn reconnecting_commands_share_one_guard() {
    for line in ["/model other", "/effort high", "/mode full-access"] {
        let mut busy = app();
        busy.conn.engine = Engine::CLAUDE;
        busy.event(crate::test_support::approval(1, "x"));
        command(&mut busy, line).await;
        assert_eq!(busy.status_line, TURN_OPEN, "{line}");
        let mut connecting = app();
        connecting.conn.engine = Engine::CLAUDE;
        // No event returns a live session to connecting without resetting the
        // state under test, so the phase is set.
        connecting.conn.phase = ConnPhase::Connecting;
        command(&mut connecting, line).await;
        assert_eq!(connecting.status_line, NOT_CONNECTED, "{line}");
    }
}
#[tokio::test]
async fn resume_without_an_argument_shows_usage() {
    let mut app = app();
    let temp = octet_testkit::TempDir::new("octet-resume-usage");
    octet_testkit::write_journal(
        temp.path(),
        1_700_000_000_000_000_000,
        &[
            (
                "session",
                serde_json::json!({"engine":"codex","cwd":"/tmp","resume":null,"model":null,"mode":"ask"}),
            ),
            ("ready", serde_json::json!("old-thread")),
        ],
        "",
    );
    app.conn.listed =
        octet_core::recent_sessions(temp.path(), std::path::Path::new("/tmp"), 20).await;
    assert_eq!(app.conn.listed.len(), 1);
    command(&mut app, "/resume").await;
    assert_eq!(app.status_line, "Use /resume N, from 1 to 1");
}
#[tokio::test]
async fn commands_split_on_any_whitespace() {
    let mut app = app();
    command(&mut app, "/queue\tclear").await;
    assert!(
        !app.status_line.contains("Unknown command"),
        "{}",
        app.status_line
    );
}

fn listed(selection: &str) -> octet_core::ModelInfo {
    octet_core::ModelInfo {
        selection: selection.into(),
        id: Some(selection.into()),
        name: selection.into(),
        description: String::new(),
    }
}
#[tokio::test]
async fn a_bare_model_name_switches_to_the_provider_that_lists_it() {
    let mut app = app();
    crate::test_support::idle(&mut app);
    app.models.catalogs.set(
        octet_core::Engine::CLAUDE,
        octet_core::Auth::Subscription,
        vec![listed("opus")],
        std::time::SystemTime::now(),
    );
    let Action::Exit(Exit::Model(selection)) = command(&mut app, "/model opus").await else {
        panic!("expected a model switch");
    };
    assert_eq!(selection.provider, octet_core::Engine::CLAUDE);
    assert!(
        app.entries_text()
            .contains("opus is in Claude's model list"),
        "{}",
        app.entries_text()
    );
}
#[tokio::test]
async fn model_refresh_without_a_data_directory_says_so() {
    let mut app = app();
    assert!(matches!(
        command(&mut app, "/model refresh").await,
        Action::Continue
    ));
    assert!(
        app.entries_text()
            .contains("No other provider's model list to fetch")
    );
}
#[test]
fn a_live_list_is_cached() {
    let dir = octet_testkit::TempDir::new("octet-live-list");
    std::fs::create_dir_all(dir.path()).unwrap();
    let mut app = crate::test_support::app_for(octet_core::Engine::CLAUDE);
    app.models.attach(
        dir.path(),
        crate::models::Prober {
            cwd: std::env::temp_dir(),
            binaries: std::collections::HashMap::new(),
            limit: octet_core::PROBE_LIMIT,
            plugins: octet_core::Plugins::default(),
            data_dir: None,
            trust_workspace: None,
            auth: octet_core::Auth::default(),
            claude_unknown: None,
        },
    );
    app.event(octet_core::Event::Models(vec![listed("opus")]));
    let cached = octet_core::catalog::Catalogs::load(&dir.path().join(octet_core::catalog::FILE));
    assert_eq!(
        cached
            .get(octet_core::Engine::CLAUDE, octet_core::Auth::Subscription)
            .unwrap()
            .models[0]
            .selection,
        "opus"
    );
}

#[tokio::test]
async fn a_typed_skill_name_runs_on_the_current_provider() {
    let mut app = app(); // Codex
    crate::test_support::idle(&mut app);
    app.conn.skills = vec![skill("imagegen", &[], Some("/s/imagegen/SKILL.md"))];
    let vendor = RecordingVendor::default();
    assert!(matches!(
        commands::try_command(&mut app, &vendor, "/imagegen a cat").await,
        Some(Action::Continue)
    ));
    let sent = vendor.sent.borrow();
    assert!(
        matches!(&sent[0], Command::Skill { name, args, display, .. }
            if name == "imagegen" && args == "a cat" && display == "/imagegen a cat"),
        "{sent:?}"
    );
}
#[tokio::test]
async fn an_alias_runs_its_skill_and_octet_commands_win() {
    let mut app = app();
    crate::test_support::idle(&mut app);
    app.conn.skills = vec![
        skill("superpowers:brainstorming", &["brainstorming"], None),
        skill("model", &[], None),
    ];
    let vendor = RecordingVendor::default();
    commands::try_command(&mut app, &vendor, "/brainstorming").await;
    assert!(matches!(
        &vendor.sent.borrow()[0],
        Command::Skill { name, .. } if name == "superpowers:brainstorming"
    ));
    // `/model` is Octet's: it shows the list, never the skill.
    let before = vendor.sent.borrow().len();
    commands::try_command(&mut app, &vendor, "/model list").await;
    assert_eq!(vendor.sent.borrow().len(), before);
}
#[tokio::test]
async fn another_providers_skill_typed_switches() {
    let mut app = app(); // Codex
    let ws = app.workspace().to_path_buf();
    app.models.skill_catalogs.set(
        Engine::CLAUDE,
        &ws,
        vec![skill("brainstorming", &[], None)],
        std::time::SystemTime::now(),
    );
    let action = commands::try_command(
        &mut app,
        &RecordingVendor::default(),
        "/brainstorming the cache",
    )
    .await;
    assert!(matches!(action, Some(Action::Exit(Exit::Model(s))) if s.provider == Engine::CLAUDE));
    let run = app.pending_skill.as_ref().expect("waits for the switch");
    assert_eq!(run.args, "the cache");
}
#[tokio::test]
async fn another_providers_skill_typed_during_a_turn_is_refused() {
    let mut app = app(); // Codex
    crate::test_support::idle(&mut app);
    let ws = app.workspace().to_path_buf();
    app.models.skill_catalogs.set(
        Engine::CLAUDE,
        &ws,
        vec![skill("brainstorming", &[], None)],
        std::time::SystemTime::now(),
    );
    app.event(octet_core::Event::Started);
    let action =
        commands::try_command(&mut app, &RecordingVendor::default(), "/brainstorming").await;
    assert!(action.is_none(), "the draft stays");
    assert!(app.pending_skill.is_none());
    assert_eq!(app.status_line, crate::registry::TURN_OPEN);
}
#[tokio::test]
async fn an_unknown_name_still_gets_the_helpful_error() {
    let mut app = app();
    let action = commands::try_command(&mut app, &RecordingVendor::default(), "/nope").await;
    assert!(action.is_none());
    assert!(
        app.entries_text()
            .contains("/skills lists what each provider offers"),
        "{}",
        app.entries_text()
    );
}
#[tokio::test]
async fn a_typed_skill_that_cannot_go_keeps_the_draft() {
    let mut app = app();
    crate::test_support::idle(&mut app);
    app.conn.skills = vec![skill("imagegen", &[], Some("/s/imagegen/SKILL.md"))];
    app.conn.start_turn();
    for i in 0..crate::app::QUEUE_LIMIT {
        app.composer.queue.push_back(Prompt::plain(format!("p{i}")));
    }
    let action =
        commands::try_command(&mut app, &RecordingVendor::default(), "/imagegen a cat").await;
    assert!(action.is_none(), "the draft stays to send later");
    assert_eq!(app.composer.queue.len(), crate::app::QUEUE_LIMIT);
}
#[tokio::test]
async fn a_skill_typed_during_a_turn_queues_and_goes_when_it_ends() {
    let mut app = app();
    crate::test_support::idle(&mut app);
    app.conn.skills = vec![skill("imagegen", &[], Some("/s/imagegen/SKILL.md"))];
    app.conn.start_turn();
    let vendor = RecordingVendor::default();
    commands::try_command(&mut app, &vendor, "/imagegen a cat").await;
    assert!(vendor.sent.borrow().is_empty(), "it waits for the turn");
    assert_eq!(app.composer.queue.len(), 1);
    crate::session_event(
        &mut app,
        &vendor,
        octet_core::Event::Finished {
            outcome: octet_core::Outcome::Completed,
        },
    )
    .await;
    assert!(
        matches!(&vendor.sent.borrow()[..], [Command::Skill { name, args, path: Some(_), display, .. }]
            if name == "imagegen" && args == "a cat" && display == "/imagegen a cat"),
        "{:?}",
        vendor.sent.borrow()
    );
}

/// A connected Antigravity interface in workspace `ws`, keeping its files in `data`.
fn antigravity_app(ws: &std::path::Path, data: &std::path::Path) -> App {
    let config = Config {
        data_dir: Some(data.to_owned()),
        ..Config::new(Engine::ANTIGRAVITY, "agy", ws)
    };
    let mut app = App::new(&config, "journal".into());
    app.event(octet_core::Event::Ready {
        session: "agy-1".into(),
    });
    app
}
/// A workspace folder with `.agents/hooks.json`, and a data folder beside it.
fn untrusted_workspace(
    name: &str,
) -> (
    octet_testkit::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let dir = octet_testkit::TempDir::new(name);
    let (ws, data) = (dir.path().join("ws"), dir.path().join("data"));
    std::fs::create_dir_all(ws.join(".agents")).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(ws.join(".agents/hooks.json"), "{}").unwrap();
    (dir, ws, data)
}
#[tokio::test]
async fn fork_is_refused_where_the_provider_cannot_fork() {
    let dir = octet_testkit::TempDir::new("octet-tui-fork-agy");
    std::fs::create_dir_all(dir.path()).unwrap();
    let mut app = antigravity_app(dir.path(), dir.path());
    assert!(matches!(command(&mut app, "/fork").await, Action::Continue));
    assert!(
        app.entries_text()
            .contains("Antigravity cannot fork a session"),
        "{}",
        app.entries_text()
    );
}
#[tokio::test]
async fn a_refused_fork_or_mode_keeps_its_line_in_the_prompt_box() {
    let dir = octet_testkit::TempDir::new("octet-tui-refused-draft");
    std::fs::create_dir_all(dir.path()).unwrap();
    let agy = antigravity_app(dir.path(), dir.path());
    let mut fresh = app();
    fresh.conn.session.clear();
    let mut demo = crate::test_support::app_for(octet_core::Engine::DEMO);
    crate::test_support::idle(&mut demo);
    for (mut app, line, why) in [
        (agy, "/fork", "Antigravity cannot fork a session"),
        (fresh, "/fork", "No vendor session to fork yet"),
        (demo, "/fork", "The offline demo has no context to fork"),
        (app(), "/mode plan", "Unknown mode plan"),
    ] {
        let vendor = RecordingVendor::default();
        app.composer.editor.set(line.into());
        let action = crate::input::key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
        assert!(matches!(action, Action::Continue), "{line}");
        assert!(
            app.entries_text().contains(why),
            "{line}: {}",
            app.entries_text()
        );
        assert_eq!(app.composer.editor.text(), line, "{why}");
    }
    // A pending switch refuses another, and keeps it too.
    let mut app = app();
    app.conn.mode_pending = Some(octet_core::Mode::Auto);
    app.composer.editor.set("/mode ask".into());
    let vendor = RecordingVendor::default();
    let _ = crate::input::key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(app.composer.editor.text(), "/mode ask");
}
#[tokio::test]
async fn trust_records_the_workspace_and_reconnects() {
    let (_dir, ws, data) = untrusted_workspace("octet-tui-trust");
    let found = octet_core::antigravity_workspace_config(&ws)
        .unwrap()
        .unwrap();
    assert!(!octet_core::antigravity_trusted(&data, &ws, &found));
    let mut app = antigravity_app(&ws, &data);
    assert!(matches!(
        command(&mut app, "/trust").await,
        Action::Exit(Exit::Reconnect)
    ));
    assert!(octet_core::antigravity_trusted(&data, &ws, &found));
    assert!(
        app.entries_text()
            .contains("Trusted: .agents/hooks.json. Octet asks again if these change"),
        "{}",
        app.entries_text()
    );
}
#[tokio::test]
async fn trust_works_before_the_session_connects_but_not_during_a_turn() {
    let (_dir, ws, data) = untrusted_workspace("octet-tui-trust-early");
    let config = Config {
        data_dir: Some(data.clone()),
        ..Config::new(Engine::ANTIGRAVITY, "agy", &ws)
    };
    // A refused start is how a session ends up here: not connected.
    let mut app = App::new(&config, "journal".into());
    assert!(matches!(
        command(&mut app, "/trust").await,
        Action::Exit(Exit::Reconnect)
    ));
    let mut running = antigravity_app(&ws, &data);
    running.conn.start_turn();
    assert!(matches!(
        command(&mut running, "/trust").await,
        Action::Continue
    ));
    assert_eq!(running.status_line, TURN_OPEN);
}
#[tokio::test]
async fn trust_says_when_there_is_nothing_to_trust() {
    let dir = octet_testkit::TempDir::new("octet-tui-trust-none");
    std::fs::create_dir_all(dir.path()).unwrap();
    let mut app = antigravity_app(dir.path(), dir.path());
    assert!(matches!(
        command(&mut app, "/trust").await,
        Action::Continue
    ));
    assert!(
        app.entries_text()
            .contains("This workspace has no .agents configuration to trust"),
        "{}",
        app.entries_text()
    );
}
#[tokio::test]
async fn trust_shows_the_error_when_the_configuration_cannot_be_read() {
    let dir = octet_testkit::TempDir::new("octet-tui-trust-unreadable");
    // A folder where the hooks file belongs cannot be read as one.
    std::fs::create_dir_all(dir.path().join(".agents/hooks.json")).unwrap();
    let mut app = antigravity_app(dir.path(), dir.path());
    assert!(matches!(
        command(&mut app, "/trust").await,
        Action::Continue
    ));
    let expected = octet_core::antigravity_workspace_config(dir.path()).unwrap_err();
    assert!(
        app.entries_text().contains(&expected),
        "{}",
        app.entries_text()
    );
}
#[tokio::test]
async fn trust_names_every_file_it_trusts() {
    let (_dir, ws, data) = untrusted_workspace("octet-tui-trust-two");
    std::fs::write(ws.join(".agents/mcp_config.json"), "{}").unwrap();
    let mut app = antigravity_app(&ws, &data);
    assert!(matches!(
        command(&mut app, "/trust").await,
        Action::Exit(Exit::Reconnect)
    ));
    assert!(
        app.entries_text().contains(
            "Trusted: .agents/hooks.json, .agents/mcp_config.json. Octet asks again if these change"
        ),
        "{}",
        app.entries_text()
    );
}
#[tokio::test]
async fn trust_that_cannot_be_recorded_says_so_and_does_not_reconnect() {
    let (dir, ws, _data) = untrusted_workspace("octet-tui-trust-unrecorded");
    // A file where the data folder belongs: the record cannot be written.
    let data = dir.path().join("data-file");
    std::fs::write(&data, "not a folder").unwrap();
    let mut app = antigravity_app(&ws, &data);
    assert!(matches!(
        command(&mut app, "/trust").await,
        Action::Continue
    ));
    assert!(
        app.entries_text()
            .contains("Octet could not record this workspace as trusted ("),
        "{}",
        app.entries_text()
    );
}
#[tokio::test]
async fn trust_without_a_data_directory_says_so_before_reading_the_workspace() {
    let dir = octet_testkit::TempDir::new("octet-tui-trust-no-data");
    // A configuration that cannot be read: the data folder is looked at first.
    std::fs::create_dir_all(dir.path().join(".agents/hooks.json")).unwrap();
    let mut app = App::new(
        &Config::new(Engine::ANTIGRAVITY, "agy", dir.path()),
        "journal".into(),
    );
    app.event(octet_core::Event::Ready {
        session: "agy-1".into(),
    });
    assert!(matches!(
        command(&mut app, "/trust").await,
        Action::Continue
    ));
    assert!(
        app.entries_text()
            .contains("Octet has no data directory to record the trust in"),
        "{}",
        app.entries_text()
    );
}
#[tokio::test]
async fn trust_is_antigravitys_alone() {
    let (_dir, ws, data) = untrusted_workspace("octet-tui-trust-codex");
    let config = Config {
        data_dir: Some(data.clone()),
        ..Config::new(Engine::CODEX, "codex", &ws)
    };
    let mut app = App::new(&config, "journal".into());
    crate::test_support::idle(&mut app);
    assert!(matches!(
        command(&mut app, "/trust").await,
        Action::Continue
    ));
    assert!(
        app.entries_text().contains(
            "Only Antigravity loads a workspace's .agents configuration; nothing to trust"
        ),
        "{}",
        app.entries_text()
    );
    // Nothing was recorded.
    let found = octet_core::antigravity_workspace_config(&ws)
        .unwrap()
        .unwrap();
    assert!(!octet_core::antigravity_trusted(&data, &ws, &found));
}
#[tokio::test]
async fn a_listed_goal_command_does_not_replace_octets_goal() {
    let (_dir, ws, data) = untrusted_workspace("octet-tui-listed-goal");
    let mut app = antigravity_app(&ws, &data);
    app.conn.skills = vec![skill("goal", &[], None), skill("compact", &[], None)];
    let store = octet_core::goal::GoalStore::new(&data, &ws);
    app.goals.attach(store).await.unwrap();
    let vendor = RecordingVendor::default();
    commands::try_command(&mut app, &vendor, "/compact").await;
    // The compaction is a turn; once it is over the goal can start.
    crate::test_support::idle(&mut app);
    commands::try_command(&mut app, &vendor, "/goal x").await;
    assert!(app.goals.goal().is_some(), "Octet's goal did not start");
    let sent = vendor.sent.borrow();
    assert!(
        sent.iter()
            .all(|command| !matches!(command, Command::Skill { .. })),
        "{sent:?}"
    );
    assert!(sent.contains(&Command::Compact), "{sent:?}");
}

/// A key that only looks like one.
const DUMMY: &str = "sk-ant-usr-0123456789abcdefghijklmnopqrstuvwxyz";

/// A connected Claude interface signed in with `auth`, keeping its files in `data`.
fn claude_app(auth: octet_core::Auth, data: Option<&std::path::Path>) -> App {
    let mut config = Config::new(Engine::CLAUDE, "claude", "/tmp");
    config.auth = auth;
    config.data_dir = data.map(std::path::Path::to_path_buf);
    let mut app = App::new(&config, "journal".into());
    crate::test_support::idle(&mut app);
    app
}

/// A data folder whose settings name the file store, holding `key` when given.
/// Never the keychain: the settings say where the key is kept.
fn data_with_file_store(name: &str, key: Option<&str>) -> octet_testkit::TempDir {
    use octet_core::auth::{StoreKind, settings, store};
    let dir = octet_testkit::TempDir::new(name);
    std::fs::create_dir_all(dir.path()).unwrap();
    let mut stored = settings::Settings::default();
    stored.key_store = Some(StoreKind::File);
    settings::save(dir.path(), &stored).unwrap();
    if let Some(key) = key {
        let secret = octet_core::auth::check_key(key).unwrap();
        store::open(StoreKind::File, dir.path())
            .write(&secret)
            .unwrap();
    }
    dir
}

#[tokio::test]
async fn auth_switch_reconnects_the_same_session() {
    use octet_core::Auth;
    let mut app = claude_app(Auth::Subscription, None);
    assert!(matches!(
        command(&mut app, "/auth key").await,
        Action::Exit(Exit::Auth(Auth::Key))
    ));
    let mut app = claude_app(Auth::Key, None);
    assert!(matches!(
        command(&mut app, "/auth subscription").await,
        Action::Exit(Exit::Auth(Auth::Subscription))
    ));
}

#[tokio::test]
async fn auth_is_refused_mid_turn() {
    use octet_core::Auth;
    let refusal = "Wait for the turn to finish, or interrupt it, then /auth";
    let mut app = claude_app(Auth::Subscription, None);
    app.conn.start_turn();
    let action = commands::try_command(&mut app, &RecordingVendor::default(), "/auth key").await;
    // Refused: the draft stays in the prompt box.
    assert!(action.is_none());
    assert_eq!(app.status_line, refusal);
    // Neither does a connection still opening take it.
    let mut connecting = App::new(
        &Config::new(Engine::CLAUDE, "claude", "/tmp"),
        "journal".into(),
    );
    let action =
        commands::try_command(&mut connecting, &RecordingVendor::default(), "/auth key").await;
    assert!(action.is_none());
    assert_eq!(connecting.status_line, refusal);
}

#[tokio::test]
async fn auth_on_codex_says_only_claude() {
    let mut app = app();
    for input in ["/auth", "/auth key", "/auth subscription"] {
        assert!(matches!(command(&mut app, input).await, Action::Continue));
        assert_eq!(
            last_note(&app),
            "Only Claude has a sign-in choice",
            "{input}"
        );
    }
}

#[tokio::test]
async fn auth_to_the_same_sign_in_changes_nothing() {
    use octet_core::Auth;
    let mut app = claude_app(Auth::Key, None);
    assert!(matches!(
        command(&mut app, "/auth key").await,
        Action::Continue
    ));
    assert_eq!(last_note(&app), "Already signed in with key");
    let mut app = claude_app(Auth::Subscription, None);
    assert!(matches!(
        command(&mut app, "/auth subscription").await,
        Action::Continue
    ));
    assert_eq!(last_note(&app), "Already signed in with subscription");
    assert!(matches!(
        command(&mut app, "/auth sideways").await,
        Action::Continue
    ));
    assert_eq!(
        last_note(&app),
        "Use /auth, /auth key or /auth subscription"
    );
}

#[tokio::test]
async fn auth_shows_the_subscription_without_reading_a_store() {
    use octet_core::Auth;
    let mut app = claude_app(Auth::Subscription, None);
    assert!(matches!(command(&mut app, "/auth").await, Action::Continue));
    assert_eq!(last_note(&app), "Claude sign-in: subscription");
}

#[tokio::test]
async fn auth_shows_only_the_redacted_key() {
    use octet_core::Auth;
    let dir = data_with_file_store("octet-tui-auth-shows", Some(DUMMY));
    let mut app = claude_app(Auth::Key, Some(dir.path()));
    let action = command(&mut app, "/auth").await;
    run_job(&mut app, action).await;
    assert_eq!(last_note(&app), "Claude sign-in: key (sk-ant-usr…wxyz)");
    assert!(!app.entries_text().contains(DUMMY));
}

#[tokio::test]
async fn auth_says_when_no_key_is_stored() {
    use octet_core::Auth;
    let dir = data_with_file_store("octet-tui-auth-empty", None);
    let mut app = claude_app(Auth::Key, Some(dir.path()));
    let action = command(&mut app, "/auth").await;
    run_job(&mut app, action).await;
    assert_eq!(
        last_note(&app),
        "Claude sign-in: key. No key stored: run octet auth set-key"
    );
    // Settings that name no store hold no key either: nothing is probed.
    let bare = octet_testkit::TempDir::new("octet-tui-auth-bare");
    std::fs::create_dir_all(bare.path()).unwrap();
    let mut app = claude_app(Auth::Key, Some(bare.path()));
    let action = command(&mut app, "/auth").await;
    run_job(&mut app, action).await;
    assert_eq!(
        last_note(&app),
        "Claude sign-in: key. No key stored: run octet auth set-key"
    );
}

#[tokio::test]
async fn auth_shows_a_store_error_not_a_key() {
    use octet_core::Auth;
    use std::os::unix::fs::PermissionsExt as _;
    let dir = data_with_file_store("octet-tui-auth-open-file", Some(DUMMY));
    let file = octet_core::auth::store::key_file(dir.path());
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut app = claude_app(Auth::Key, Some(dir.path()));
    let action = command(&mut app, "/auth").await;
    run_job(&mut app, action).await;
    let said = last_note(&app);
    assert!(
        said.starts_with("Claude sign-in: key. The key couldn't be read: "),
        "{said}"
    );
    assert!(said.contains("must be readable only by you"), "{said}");
    assert!(!said.contains(DUMMY));
}

#[tokio::test]
async fn resume_takes_the_journaled_auth() {
    use octet_core::Auth;
    let dir = octet_testkit::TempDir::new("octet-tui-resume-auth");
    for (stamp, engine, session, auth) in [
        (1, "claude", "c-key", Some("key")),
        (2, "claude", "c-old", None),
        (3, "claude", "c-odd", Some("something-new")),
        (4, "codex", "t-1", Some("key")),
    ] {
        let mut data = serde_json::json!({"engine":engine,"cwd":"/work","resume":null,"model":"m1","mode":"ask"});
        if let Some(auth) = auth {
            data["auth"] = auth.into();
        }
        let records = [
            ("session", data),
            ("ready", serde_json::json!(session)),
            ("user", serde_json::json!(format!("prompt {session}"))),
        ];
        octet_testkit::write_journal(dir.path(), stamp, &records, "");
    }
    let mut app = App::new(
        &Config::new(Engine::CLAUDE, "claude", "/work"),
        dir.path().join("session-9-1.jsonl"),
    );
    crate::test_support::idle(&mut app);
    app.conn.session = "c-now".into();
    let action = command(&mut app, "/sessions").await;
    run_job(&mut app, action).await;
    let listed: Vec<String> = app
        .conn
        .listed
        .iter()
        .map(|entry| entry.summary.session.clone())
        .collect();
    let mut seen = Vec::new();
    for (n, session) in listed.iter().enumerate() {
        let Action::Exit(Exit::Resume { auth, .. }) =
            command(&mut app, &format!("/resume {}", n + 1)).await
        else {
            panic!("expected a resume of {session}");
        };
        seen.push((session.as_str(), auth));
    }
    seen.sort_by_key(|(session, _)| *session);
    assert_eq!(
        seen,
        [
            ("c-key", Some(Auth::Key)),
            ("c-odd", Some(Auth::Subscription)),
            ("c-old", Some(Auth::Subscription)),
            // Another provider's session has no sign-in.
            ("t-1", None),
        ]
    );
}

#[tokio::test]
async fn status_line_marks_key_mode() {
    use octet_core::Auth;
    let marker = "claude  /  provider default · unconfirmed · key";
    let mut key = claude_app(Auth::Key, None);
    assert!(screen(&mut key).contains(marker), "{}", screen(&mut key));
    let mut subscription = claude_app(Auth::Subscription, None);
    assert!(!screen(&mut subscription).contains(" · key"));
    // Only Claude has the choice: a carried value shows nowhere else.
    let mut config = Config::new(Engine::CODEX, "codex", "/tmp");
    config.auth = Auth::Key;
    let mut codex = App::new(&config, "journal".into());
    assert!(!screen(&mut codex).contains(" · key"));
}

/// The screen, drawn 100 by 40.
fn screen(app: &mut App) -> String {
    use ratatui::{Terminal, backend::TestBackend};
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    terminal
        .draw(|frame| crate::view::draw(frame, app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..40)
        .map(|y| {
            (0..100)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The last note the transcript holds.
fn last_note(app: &App) -> String {
    app.chat
        .entries
        .back()
        .map(|entry| entry.text.clone())
        .unwrap_or_default()
}

#[tokio::test]
async fn auth_waits_for_a_running_job_and_keeps_the_draft() {
    use octet_core::Auth;
    let dir = data_with_file_store("octet-tui-auth-busy", Some(DUMMY));
    let mut app = claude_app(Auth::Key, Some(dir.path()));
    let first = command(&mut app, "/auth").await;
    let Action::Job(job) = first else {
        panic!("expected a job");
    };
    app.job = Some(crate::jobs::Running::spawn(job));
    let again = commands::try_command(&mut app, &RecordingVendor::default(), "/auth").await;
    assert!(again.is_none());
}

/// What a finished `/auth` read says, as the event loop applies it to `app`.
fn apply_auth_read(app: &mut App, journal: &str) {
    crate::jobs::apply(
        app,
        crate::jobs::Ended::Done(crate::jobs::Done::Auth {
            journal: journal.into(),
            note: "Claude sign-in: key (sk-ant-usr…wxyz)".into(),
        }),
    );
}

#[tokio::test]
async fn a_stale_auth_read_says_nothing() {
    use octet_core::Auth;
    // Still the session and sign-in it was read for: it speaks.
    let mut same = claude_app(Auth::Key, None);
    apply_auth_read(&mut same, "journal");
    assert_eq!(last_note(&same), "Claude sign-in: key (sk-ant-usr…wxyz)");
    // The sign-in was switched away while it ran.
    let mut subscription = claude_app(Auth::Subscription, None);
    apply_auth_read(&mut subscription, "journal");
    assert_eq!(last_note(&subscription), "");
    // The job moved to another provider's session.
    let mut codex = app();
    apply_auth_read(&mut codex, "journal");
    assert_eq!(last_note(&codex), "");
    // A reconnect (or /new, /resume) opened another journal in key mode.
    let mut reconnected = claude_app(Auth::Key, None);
    apply_auth_read(&mut reconnected, "older-journal");
    assert_eq!(last_note(&reconnected), "");
}
