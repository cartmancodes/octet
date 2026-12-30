//! Keys, paste and prompt submission.
use super::*;

#[tokio::test]
async fn at_opens_the_file_popup_and_enter_accepts() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.composer.files = crate::files::Files::Ready(crate::files::Index::from_paths(vec![
        "README.md".into(),
        "src/main.rs".into(),
    ]));
    for c in "see @mai".chars() {
        key_action(&mut app, &vendor, key(KeyCode::Char(c))).await;
    }
    let completion = app.composer.completion.as_ref().expect("popup open");
    assert_eq!(completion.items, ["src/main.rs"]);
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(app.composer.editor.text(), "see @src/main.rs ");
    assert!(app.composer.completion.is_none());
    assert!(!app.conn.is_running(), "Enter accepted instead of sending");
}
#[tokio::test]
async fn the_palette_offers_the_editor_mentions_and_shell() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    let open_at = |app: &mut App, index: usize| {
        app.overlay.palette = true;
        app.overlay.selection = index;
    };
    open_at(&mut app, COMMANDS.len() + 1);
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(app.composer.editor.text(), "@");
    assert!(app.composer.completion.is_some(), "@ opens the file popup");
    app.composer.completion = None;
    app.composer.editor.take();
    open_at(&mut app, COMMANDS.len() + 2);
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(app.composer.editor.text(), "!");
    open_at(&mut app, COMMANDS.len());
    assert!(matches!(
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await,
        Action::ExternalEditor
    ));
    app.overlay.palette = true;
    app.overlay.selection = 0;
    for _ in 0..40 {
        key_action(&mut app, &vendor, key(KeyCode::Down)).await;
    }
    assert_eq!(
        app.overlay.selection,
        COMMANDS.len() + view::PALETTE_KEYS.len() - 1
    );
}
#[tokio::test]
async fn a_prompt_too_long_for_its_attachments_says_so() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.attach(ran("echo hi", "hi\n"));
    app.composer
        .editor
        .set("x".repeat(octet_core::PROMPT_LIMIT - 6));
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(
        app.status_line,
        "The prompt and its attachments are over 64 KiB. Shorten the prompt, or press Esc on an empty prompt to drop them"
    );
    assert_eq!(app.composer.attachments.len(), 1, "kept");
    assert!(!app.conn.is_running());
}
#[tokio::test]
async fn the_popup_closes_before_the_editor_and_follows_a_paste() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.composer.files =
        crate::files::Files::Ready(crate::files::Index::from_paths(vec!["src/main.rs".into()]));
    for c in "a long draft @ma".chars() {
        key_action(&mut app, &vendor, key(KeyCode::Char(c))).await;
    }
    assert!(app.composer.completion.is_some());
    assert!(matches!(
        key_action(&mut app, &vendor, ctrl('g')).await,
        Action::ExternalEditor
    ));
    assert!(
        app.composer.completion.is_none(),
        "the edited draft must not meet a stale popup"
    );
    app.composer.editor.set("/re".into());
    app.composer.completion = Some(composer::Completion {
        kind: composer::Kind::Command,
        items: vec!["/reconnect".into()],
        selected: 0,
        moved: false,
        start: 0,
    });
    paste(&mut app, "port the bug");
    assert!(
        app.composer.completion.is_none(),
        "a paste closes a command popup"
    );
    key_action(&mut app, &vendor, key(KeyCode::Char('x'))).await;
    assert_eq!(app.composer.editor.text(), "/report the bugx");
}
#[tokio::test]
async fn the_first_at_asks_for_the_index_and_esc_closes_the_popup() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    key_action(&mut app, &vendor, key(KeyCode::Char('@'))).await;
    assert!(matches!(app.composer.files, crate::files::Files::Wanted));
    assert!(app.composer.completion.is_some());
    key_action(&mut app, &vendor, key(KeyCode::Esc)).await;
    assert!(app.composer.completion.is_none());
    assert_eq!(app.composer.editor.text(), "@");
}
#[tokio::test]
async fn an_at_inside_a_word_opens_nothing() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    for c in "me@host".chars() {
        key_action(&mut app, &vendor, key(KeyCode::Char(c))).await;
    }
    assert!(app.composer.completion.is_none());
}
#[tokio::test]
async fn bang_lines_run_locally_and_double_bang_does_not_attach() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.composer.editor.set("!echo hi".into());
    assert!(matches!(
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await,
        Action::RunShell { ref command, attach: true } if command == "echo hi"
    ));
    assert!(app.composer.editor.text().is_empty());
    assert_eq!(
        app.composer.history.back().map(|sent| sent.text.as_str()),
        Some("!echo hi")
    );
    app.composer.editor.set("!!  pwd ".into());
    assert!(matches!(
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await,
        Action::RunShell { ref command, attach: false } if command == "pwd"
    ));
    app.composer.editor.set("!".into());
    assert!(matches!(
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await,
        Action::Continue
    ));
    assert_eq!(app.status_line, "Type a command after !");
    app.shell = Some(crate::test_support::running_shell(false));
    app.composer.editor.set("!ls".into());
    assert!(matches!(
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await,
        Action::Continue
    ));
    assert_eq!(app.status_line, "A command is already running");
    assert!(matches!(
        key_action(&mut app, &vendor, key(KeyCode::Esc)).await,
        Action::CancelShell
    ));
}
#[tokio::test]
async fn attachments_go_with_the_next_prompt_then_clear() {
    let mut app = app();
    let (_temp, mut session) = demo_session("octet-attach").await;
    app.attach(ran("echo hi", "hi\n"));
    app.composer.editor.set("explain".into());
    key_action(&mut app, &session.handle, key(KeyCode::Enter)).await;
    assert!(app.composer.attachments.is_empty());
    assert_eq!(next_user_text(&mut session).await, "explain\n\n[+ echo hi]");
}
#[tokio::test]
async fn esc_on_an_empty_idle_draft_removes_attachments() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.attach(ran("ls", ""));
    key_action(&mut app, &vendor, key(KeyCode::Esc)).await;
    assert!(app.composer.attachments.is_empty());
    assert_eq!(app.status_line, "Attachments removed");
}
#[tokio::test]
async fn ctrl_c_twice_on_an_idle_empty_prompt_quits() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    assert!(matches!(
        key_action(&mut app, &vendor, ctrl('c')).await,
        Action::Continue
    ));
    assert_eq!(app.status_line, QUIT_HINT);
    assert!(matches!(
        key_action(&mut app, &vendor, ctrl('c')).await,
        Action::Exit(Exit::Quit)
    ));
}
#[tokio::test]
async fn ctrl_c_clears_a_draft_before_it_can_quit() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    assert!(app.composer.editor.insert("half-written prompt"));
    assert!(matches!(
        key_action(&mut app, &vendor, ctrl('c')).await,
        Action::Continue
    ));
    assert!(app.composer.editor.text().is_empty());
    assert_ne!(app.status_line, QUIT_HINT);
    assert!(matches!(
        key_action(&mut app, &vendor, ctrl('c')).await,
        Action::Continue
    ));
    assert!(matches!(
        key_action(&mut app, &vendor, ctrl('c')).await,
        Action::Exit(Exit::Quit)
    ));
}
#[tokio::test]
async fn another_key_or_an_expired_window_disarms_quit() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    key_action(&mut app, &vendor, ctrl('c')).await;
    let left = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
    key_action(&mut app, &vendor, left).await;
    assert_ne!(app.status_line, QUIT_HINT, "another key clears the hint");
    assert!(matches!(
        key_action(&mut app, &vendor, ctrl('c')).await,
        Action::Continue
    ));
    // The window has passed: the press arms again instead of quitting.
    app.quit_armed = Some(tokio::time::Instant::now() - Duration::from_millis(1));
    assert!(matches!(
        key_action(&mut app, &vendor, ctrl('c')).await,
        Action::Continue
    ));
    assert_eq!(app.status_line, QUIT_HINT);
}
#[tokio::test]
async fn ctrl_c_closes_help_and_the_palette_without_quitting() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.overlay.help = true;
    assert!(matches!(
        key_action(&mut app, &vendor, ctrl('c')).await,
        Action::Continue
    ));
    assert!(!app.overlay.help);
    app.overlay.palette = true;
    assert!(matches!(
        key_action(&mut app, &vendor, ctrl('c')).await,
        Action::Continue
    ));
    assert!(!app.overlay.palette);
    assert_ne!(app.status_line, QUIT_HINT);
}
#[tokio::test]
async fn ctrl_c_interrupts_a_running_turn_instead_of_quitting() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.conn.start_turn();
    for _ in 0..2 {
        assert!(matches!(
            key_action(&mut app, &vendor, ctrl('c')).await,
            Action::Continue
        ));
        assert_eq!(app.status_line, crate::app::CANCELLING);
    }
}
#[tokio::test]
async fn ctrl_q_no_longer_quits() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    assert!(matches!(
        key_action(&mut app, &vendor, ctrl('q')).await,
        Action::Continue
    ));
}
#[tokio::test]
async fn ctrl_c_in_approval_dialog_pauses_the_active_goal() {
    let mut app = app();
    app.goals.set_goal(Some(
        octet_core::goal::Goal::new("Ship the project").unwrap(),
    ));
    app.goals.goal_prompt_sent(0);
    app.conn.start_turn();
    app.overlay
        .approvals
        .push_back(crate::test_support::asked(1, "command"));
    let temp = octet_testkit::TempDir::new("octet-goal-cancel");
    let directory = temp.path().to_path_buf();
    let config = Config::new(Engine::DEMO, "demo", directory.clone());
    let session = Session::open(config, directory.clone()).await.unwrap();
    key_action(
        &mut app,
        &session.handle,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    )
    .await;
    session.shutdown().await;
    assert_eq!(
        app.goals.goal().unwrap().status(),
        octet_core::goal::Status::Paused
    );
}
#[test]
fn cycle_follows_order_and_never_reaches_full_access() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    cycle_mode(&mut app, &vendor);
    app.conn.mode_pending = None;
    app.conn.mode = octet_core::Mode::Auto;
    cycle_mode(&mut app, &vendor);
    app.conn.mode_pending = None;
    app.conn.mode = octet_core::Mode::FullAccess;
    cycle_mode(&mut app, &vendor);
    assert!(app.status_line.contains("/mode"));
    assert_eq!(
        vendor.sent.take(),
        [
            Command::SetMode(octet_core::Mode::AcceptEdits),
            Command::SetMode(octet_core::Mode::Ask)
        ]
    );
}
#[tokio::test]
async fn unknown_command_keeps_the_draft() {
    let temp = octet_testkit::TempDir::new("octet-tui-draft");
    let directory = temp.path().to_path_buf();
    let config = Config::new(Engine::DEMO, "demo", directory.clone());
    let session = Session::open(config.clone(), directory.clone())
        .await
        .unwrap();
    let mut app = App::new(&config, session.journal().to_path_buf());
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        app.composer
            .editor
            .insert("/nope is not a command, keep my words")
    );
    assert!(matches!(
        key_action(&mut app, &session.handle, enter).await,
        Action::Continue
    ));
    assert_eq!(
        app.composer.editor.text(),
        "/nope is not a command, keep my words"
    );
    assert!(app.status_line.contains("Unknown command"));
    app.composer.editor.take();
    // A path is a prompt, not a command.
    crate::test_support::idle(&mut app);
    assert!(
        app.composer
            .editor
            .insert("/usr/lib is where this breaks, please look")
    );
    assert!(matches!(
        key_action(&mut app, &session.handle, enter).await,
        Action::Continue
    ));
    assert!(
        app.composer.editor.text().is_empty() && app.conn.is_running(),
        "{}",
        app.status_line
    );
    assert_eq!(
        app.composer.history.back().map(|sent| sent.text.as_str()),
        Some("/usr/lib is where this breaks, please look")
    );
    crate::test_support::idle(&mut app);
    // A prompt starting with a multi-byte character is an ordinary prompt.
    assert!(app.composer.editor.insert("界 means world"));
    assert!(matches!(
        key_action(&mut app, &session.handle, enter).await,
        Action::Continue
    ));
    assert_eq!(
        app.composer.history.back().map(|sent| sent.text.as_str()),
        Some("界 means world")
    );
    crate::test_support::idle(&mut app);
    assert!(app.composer.editor.insert("/session"));
    assert!(matches!(
        key_action(&mut app, &session.handle, enter).await,
        Action::Continue
    ));
    assert!(app.composer.editor.text().is_empty());
    session.shutdown().await;
}
#[tokio::test]
async fn enter_while_running_queues_the_prompt() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.conn.start_turn();
    assert!(app.composer.editor.insert("next please"));
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(app.composer.queue.len(), 1);
    assert!(app.composer.editor.text().is_empty());
    assert_eq!(crate::view::chips(&app).as_deref(), Some("1 queued"));
}
#[tokio::test]
async fn cancel_drops_the_queue() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.conn.start_turn();
    app.composer.queue.push_back(Prompt::plain("a".into()));
    app.composer.queue.push_back(Prompt::plain("b".into()));
    key_action(&mut app, &vendor, key(KeyCode::Esc)).await;
    assert!(app.composer.queue.is_empty());
    assert!(app.entries_text().contains("Dropped 2 queued prompts"));
}
#[tokio::test]
async fn the_queue_is_bounded() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.conn.start_turn();
    for i in 0..8 {
        app.composer.queue.push_back(Prompt::plain(format!("p{i}")));
    }
    assert!(app.composer.editor.insert("one more"));
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(app.composer.queue.len(), 8);
    assert_eq!(app.composer.editor.text(), "one more");
    assert!(
        app.status_line.contains("queue is full"),
        "{}",
        app.status_line
    );
}
#[tokio::test]
async fn a_failed_image_keeps_the_draft() {
    let dir = image_workspace("octet-image-draft", &["notes.txt"]);
    let mut app = app();
    app.composer.root = dir.path().to_path_buf();
    let vendor = RecordingVendor::default();
    assert!(app.composer.editor.insert("/image notes.txt"));
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(app.composer.editor.text(), "/image notes.txt");
    assert!(app.entries_text().contains("not a PNG"));
    app.composer.editor.take();
    std::fs::write(dir.path().join("ok.png"), b"x").unwrap();
    assert!(app.composer.editor.insert("/image ok.png"));
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert!(app.composer.editor.text().is_empty());
}
#[tokio::test]
async fn steer_while_cancelling_queues_it() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.conn.start_turn();
    cancel_turn(&mut app, &vendor).await;
    steer(&mut app, &vendor, "look at the tests".into());
    assert_eq!(
        app.composer.queue.front(),
        Some(&Prompt::plain("look at the tests".into()))
    );
    assert!(app.entries_text().contains("The turn is stopping"));
    // The turn's end clears the state; the queued prompt then goes.
    app.event(octet_core::Event::Finished {
        outcome: octet_core::Outcome::Interrupted,
    });
    assert!(!app.conn.is_cancelling());
}
#[tokio::test]
async fn one_tab_listing_at_a_time() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    // A listing still stuck on a slow folder from an earlier Tab.
    app.composer
        .listing
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(app.composer.editor.insert("/tm"));
    key_action(&mut app, &vendor, key(KeyCode::Tab)).await;
    assert!(
        app.status_line.starts_with("Still reading"),
        "{}",
        app.status_line
    );
    assert_eq!(app.composer.editor.text(), "/tm");
    // A listing that finishes frees the next Tab.
    app.composer
        .listing
        .store(false, std::sync::atomic::Ordering::SeqCst);
    key_action(&mut app, &vendor, key(KeyCode::Tab)).await;
    assert!(
        !app.composer
            .listing
            .load(std::sync::atomic::Ordering::SeqCst)
    );
}
#[tokio::test]
async fn an_answer_key_right_after_an_approval_is_ignored() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.event(crate::test_support::approval(7, "rm -rf build"));
    // A letter typed as the dialog opens must not answer it.
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "{:?}",
        vendor.sent.borrow()
    );
    assert_eq!(app.overlay.approvals.len(), 1);
    // Once the dialog has been up a moment, the same key answers; that early letter was typing,
    // so it takes two.
    // Shown on screen a moment ago, its one-line request whole.
    app.overlay.approval_guard.age();
    app.overlay.approval_read = true;
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "the early letter was typing"
    );
    app.overlay.approval_guard.age();
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(matches!(
        vendor.sent.borrow().as_slice(),
        [Command::Answer { id: 7, allow: true }]
    ));
}
#[tokio::test]
async fn esc_while_connecting_does_not_leave_cancelling() {
    let mut app = app();
    // No event returns a live session to connecting without resetting the
    // state under test, so the phase is set.
    app.conn.phase = ConnPhase::Connecting;
    let vendor = RecordingVendor::default();
    key_action(&mut app, &vendor, key(KeyCode::Esc)).await;
    assert_eq!(app.status_line, crate::app::CANCELLING);
    // The cancelled connection reports an error and stops; no turn finishes.
    app.event(octet_core::Event::Error("Connection cancelled".into()));
    app.event(octet_core::Event::Stopped);
    assert_ne!(app.status_line, crate::app::CANCELLING);
}
#[test]
fn paste_keeps_tabs() {
    let mut app = app();
    paste(&mut app, "all:\n\tmake build");
    assert_eq!(app.composer.editor.text(), "all:\n\tmake build");
}
#[test]
fn paste_into_an_overlay_hints() {
    let mut app = app();
    app.overlay.help = true;
    paste(&mut app, "lost");
    assert!(app.status_line.contains("Close"), "{}", app.status_line);
}
#[test]
fn size_label_says_kib() {
    assert_eq!(size_label(2048), "2.0 KiB");
    assert_eq!(size_label(10), "10 B");
}
#[test]
fn a_queued_prompt_that_fails_to_send_is_kept() {
    let mut app = app();
    app.composer
        .queue
        .push_back(crate::vendor::Prompt::plain("next".into()));
    let vendor = RecordingVendor::default();
    vendor.refuse.set(true);
    crate::send_queued(&mut app, &vendor);
    assert_eq!(app.composer.queue.len(), 1, "the prompt was lost");
}
#[tokio::test]
async fn cancel_interrupts_before_saving_the_goal() {
    /// Notes what the goal file said when the interrupt arrived.
    struct Watching {
        file: std::path::PathBuf,
        seen: std::cell::RefCell<String>,
    }
    impl crate::vendor::Vendor for Watching {
        fn tools_ran(&self) -> u64 {
            0
        }
        fn mode_needs_reconnect(&self, _: octet_core::Mode) -> bool {
            false
        }
        fn send(&self, _: Command) -> Result<(), octet_core::SendError> {
            Ok(())
        }
        fn interrupt(&self) {
            *self.seen.borrow_mut() = std::fs::read_to_string(&self.file).unwrap_or_default();
        }
    }
    let temp = octet_testkit::TempDir::new("octet-cancel-order");
    let mut app = app();
    let store = octet_core::goal::GoalStore::new(temp.path(), std::path::Path::new("/w"));
    app.goals.attach(store).await.unwrap();
    app.goals.start("Ship it").await.unwrap();
    app.goals.goal_prompt_sent(0);
    let file = std::fs::read_dir(temp.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|e| e == "json"))
        .unwrap();
    let vendor = Watching {
        file,
        seen: std::cell::RefCell::default(),
    };
    cancel_turn(&mut app, &vendor).await;
    // The cancel went out before the pause was written.
    assert!(
        vendor.seen.borrow().contains("\"active\""),
        "{}",
        vendor.seen.borrow()
    );
}
#[test]
fn accepting_a_model_suggestion_inserts_only_the_name() {
    let mut app = crate::test_support::app_for(octet_core::Engine::CLAUDE);
    // Codex lists it, so the plain name goes there: no provider needed.
    app.models.catalogs.set(
        octet_core::Engine::CODEX,
        octet_core::Auth::Subscription,
        vec![octet_core::ModelInfo {
            selection: "gpt-6-astra".into(),
            id: None,
            name: "GPT-6-Astra".into(),
            description: String::new(),
        }],
        std::time::SystemTime::now(),
    );
    app.composer.editor.set("/model gpt".into());
    app.composer.completion = Some(composer::Completion {
        kind: composer::Kind::Model,
        items: vec!["gpt-6-astra · codex".into()],
        selected: 0,
        moved: false,
        start: 7,
    });
    crate::input::accept_completion(&mut app);
    assert_eq!(app.composer.editor.text(), "/model gpt-6-astra ");
}

/// A Claude interface on `opus`, with Claude's live list and Codex's cached one.
fn picker_app() -> App {
    let mut app = crate::test_support::app_for(octet_core::Engine::CLAUDE);
    crate::test_support::idle(&mut app);
    let m = |s: &str, name: &str| octet_core::ModelInfo {
        selection: s.into(),
        id: Some(s.into()),
        name: name.into(),
        description: String::new(),
    };
    app.event(octet_core::Event::Models(vec![
        m("default", "Default"),
        m("opus", "Opus 5.5"),
    ]));
    app.conn.requested_model = Some("opus".into());
    app.models.catalogs.set(
        octet_core::Engine::CODEX,
        octet_core::Auth::Subscription,
        vec![
            m("gpt-6-astra", "GPT-6-Astra"),
            m("gpt-5.6-sol", "GPT-5.6-Sol"),
        ],
        std::time::SystemTime::now(),
    );
    app
}
async fn type_keys(app: &mut App, vendor: &RecordingVendor, text: &str) {
    for c in text.chars() {
        key_action(app, vendor, key(KeyCode::Char(c))).await;
    }
}
fn picker(app: &App) -> &composer::Completion {
    let completion = app.composer.completion.as_ref().expect("picker open");
    assert_eq!(completion.kind, composer::Kind::Model);
    completion
}
#[tokio::test]
async fn model_and_enter_opens_the_picker_on_the_current_model() {
    let mut app = picker_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model").await;
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(app.composer.editor.text(), "/model ");
    let picker = picker(&app);
    assert_eq!(
        picker.items,
        [
            "default · claude · Default",
            "opus · claude · Opus 5.5 ●",
            "gpt-6-astra · codex · GPT-6-Astra",
            "gpt-5.6-sol · codex · GPT-5.6-Sol",
        ]
    );
    assert_eq!(picker.selected, 1, "the current model starts highlighted");
}
#[tokio::test]
async fn typing_after_model_filters_the_picker() {
    let mut app = picker_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model gp").await;
    let picker = picker(&app);
    assert_eq!(
        picker.items,
        [
            "gpt-6-astra · codex · GPT-6-Astra",
            "gpt-5.6-sol · codex · GPT-5.6-Sol"
        ]
    );
    assert_eq!(picker.selected, 0);
}
#[tokio::test]
async fn enter_on_a_picked_model_switches_to_its_provider() {
    let mut app = picker_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model").await;
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    key_action(&mut app, &vendor, key(KeyCode::Down)).await;
    let action = key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    let Action::Exit(Exit::Model(selection)) = action else {
        panic!("expected a model switch");
    };
    assert_eq!(selection.provider, octet_core::Engine::CODEX);
    assert_eq!(selection.model.as_deref(), Some("gpt-6-astra"));
}
#[tokio::test]
async fn a_busy_session_refuses_the_pick_and_keeps_the_picker() {
    let mut app = picker_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model gp").await;
    app.conn.start_turn();
    let action = key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert!(matches!(action, Action::Continue));
    assert!(app.composer.completion.is_some(), "the picker stays open");
    assert!(!app.status_line.is_empty(), "the refusal is shown");
}
#[tokio::test]
async fn esc_closes_the_picker() {
    let mut app = picker_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model op").await;
    assert!(app.composer.completion.is_some());
    key_action(&mut app, &vendor, key(KeyCode::Esc)).await;
    assert!(app.composer.completion.is_none());
}
#[tokio::test]
async fn tab_in_the_picker_inserts_only_the_name() {
    let mut app = picker_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model gp").await;
    key_action(&mut app, &vendor, key(KeyCode::Down)).await;
    let action = key_action(&mut app, &vendor, key(KeyCode::Tab)).await;
    assert!(matches!(action, Action::Continue));
    assert_eq!(app.composer.editor.text(), "/model gpt-5.6-sol ");
}
#[tokio::test]
async fn an_unlisted_name_is_sent_as_typed() {
    let mut app = picker_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model gpt-5.5").await;
    assert!(picker(&app).items.is_empty());
    let Action::Exit(Exit::Model(selection)) =
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await
    else {
        panic!("expected a model switch");
    };
    assert_eq!(
        selection.provider,
        octet_core::Engine::CODEX,
        "by its gpt- prefix"
    );
    assert_eq!(selection.model.as_deref(), Some("gpt-5.5"));
}
#[tokio::test]
async fn a_whole_name_after_a_sub_provider_goes_by_the_prefix_rule() {
    // opencode lists openai/gpt-5.5, so the picker shows it for `gpt-5.5`;
    // Enter must still resolve the name as typed, where Codex's `gpt-`
    // prefix comes before the match after `openai/`.
    let mut app = codex_picker_app();
    let m = |s: &str| octet_core::ModelInfo {
        selection: s.into(),
        id: Some(s.into()),
        name: s.into(),
        description: String::new(),
    };
    app.models.catalogs.set(
        octet_core::Engine::OPENCODE,
        octet_core::Auth::Subscription,
        vec![m("openai/gpt-5.5"), m("opencode/glm-5.3-flash-free")],
        std::time::SystemTime::now(),
    );
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model gpt-5.5").await;
    assert!(
        !picker(&app).items.is_empty(),
        "the picker shows openai/gpt-5.5"
    );
    let Action::Exit(Exit::Model(selection)) =
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await
    else {
        panic!("expected a model switch");
    };
    assert_eq!(selection.provider, octet_core::Engine::CODEX);
    assert_eq!(selection.model.as_deref(), Some("gpt-5.5"));
    // A whole name no prefix claims still goes to the one ID ending in it.
    app.composer.editor.set(String::new());
    type_keys(&mut app, &vendor, "/model glm-5.3-flash-free").await;
    let Action::Exit(Exit::Model(selection)) =
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await
    else {
        panic!("expected a model switch");
    };
    assert_eq!(selection.provider, octet_core::Engine::OPENCODE);
    assert_eq!(
        selection.model.as_deref(),
        Some("opencode/glm-5.3-flash-free")
    );
}
#[tokio::test]
async fn a_partial_name_without_its_provider_prefix_finds_the_model() {
    let mut app = crate::test_support::app_for(octet_core::Engine::OPENCODE);
    crate::test_support::idle(&mut app);
    let m = |id: &str, name: &str| octet_core::ModelInfo {
        selection: id.into(),
        id: Some(id.into()),
        name: name.into(),
        description: String::new(),
    };
    app.event(octet_core::Event::Models(vec![
        m("opencode/deepseek-v4-flash-free", "DeepSeek V4 Flash Free"),
        m(
            "opencode/nemotron-3.5-lightning-free",
            "Nemotron 3.5 Lightning Free",
        ),
    ]));
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model nemotron-3.5-light").await;
    let items = picker(&app).items.clone();
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(items[0].starts_with("opencode/nemotron-3.5-lightning-free"));
    let Action::Exit(Exit::Model(selection)) =
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await
    else {
        panic!("expected a model switch");
    };
    assert_eq!(selection.provider, octet_core::Engine::OPENCODE);
    assert_eq!(
        selection.model.as_deref(),
        Some("opencode/nemotron-3.5-lightning-free")
    );
}
#[tokio::test]
async fn a_row_arrowed_to_after_a_whole_name_is_the_one_picked() {
    // `gpt-5.5` alone goes to Codex by its prefix, but a user who arrows to
    // opencode's row has picked that one.
    let mut app = codex_picker_app();
    let m = |s: &str| octet_core::ModelInfo {
        selection: s.into(),
        id: Some(s.into()),
        name: s.into(),
        description: String::new(),
    };
    app.event(octet_core::Event::Models(vec![
        m("gpt-6-astra"),
        m("gpt-5.5"),
    ]));
    app.models.catalogs.set(
        octet_core::Engine::OPENCODE,
        octet_core::Auth::Subscription,
        vec![m("openai/gpt-5.5")],
        std::time::SystemTime::now(),
    );
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model gpt-5.5").await;
    let items = picker(&app).items.clone();
    let target = items
        .iter()
        .position(|item| item.contains("openai/gpt-5.5"))
        .unwrap_or_else(|| panic!("opencode's row is listed: {items:?}"));
    for _ in 0..items.len() {
        key_action(&mut app, &vendor, key(KeyCode::Up)).await;
    }
    for _ in 0..target {
        key_action(&mut app, &vendor, key(KeyCode::Down)).await;
    }
    assert_eq!(picker(&app).selected, target);
    let Action::Exit(Exit::Model(selection)) =
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await
    else {
        panic!("expected a model switch");
    };
    assert_eq!(selection.provider, octet_core::Engine::OPENCODE);
    assert_eq!(selection.model.as_deref(), Some("openai/gpt-5.5"));
}
/// A Codex interface whose list has no `default`, beside Claude's that does.
fn codex_picker_app() -> App {
    let mut app = crate::test_support::app_for(octet_core::Engine::CODEX);
    crate::test_support::idle(&mut app);
    let m = |s: &str, name: &str| octet_core::ModelInfo {
        selection: s.into(),
        id: Some(s.into()),
        name: name.into(),
        description: String::new(),
    };
    app.event(octet_core::Event::Models(vec![m(
        "gpt-6-astra",
        "GPT-6-Astra",
    )]));
    app.models.catalogs.set(
        octet_core::Engine::CLAUDE,
        octet_core::Auth::Subscription,
        vec![m("default", "Default"), m("opus", "Opus 5.5")],
        std::time::SystemTime::now(),
    );
    app
}
#[tokio::test]
async fn a_typed_default_stays_with_the_current_provider() {
    let mut app = codex_picker_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model default").await;
    let Action::Exit(Exit::Model(selection)) =
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await
    else {
        panic!("expected a model switch");
    };
    assert_eq!(selection.provider, octet_core::Engine::CODEX);
    assert_eq!(selection.model, None);
}
#[tokio::test]
async fn a_partial_name_takes_the_highlighted_model() {
    let mut app = codex_picker_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model op").await;
    let Action::Exit(Exit::Model(selection)) =
        key_action(&mut app, &vendor, key(KeyCode::Enter)).await
    else {
        panic!("expected a model switch");
    };
    assert_eq!(selection.provider, octet_core::Engine::CLAUDE);
    assert_eq!(selection.model.as_deref(), Some("opus"));
}
#[tokio::test]
async fn scrolling_keeps_the_picker_highlight() {
    let mut app = picker_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model").await;
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    key_action(&mut app, &vendor, key(KeyCode::Down)).await;
    key_action(&mut app, &vendor, key(KeyCode::Down)).await;
    key_action(&mut app, &vendor, key(KeyCode::PageUp)).await;
    assert_eq!(picker(&app).selected, 3);
}
#[tokio::test]
async fn tab_on_another_providers_line_keeps_its_provider() {
    let mut app = codex_picker_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/model def").await;
    assert_eq!(picker(&app).items, ["default · claude · Default"]);
    key_action(&mut app, &vendor, key(KeyCode::Tab)).await;
    assert_eq!(app.composer.editor.text(), "/model claude default ");
}

/// A Codex interface with a live Codex skill and a cached Claude skill.
fn skills_app() -> App {
    let mut app = app();
    crate::test_support::idle(&mut app);
    app.conn.skills = vec![skill("imagegen", &[], Some("/s/imagegen/SKILL.md"))];
    let ws = app.workspace().to_path_buf();
    app.models.skill_catalogs.set(
        Engine::CLAUDE,
        &ws,
        vec![skill("brainstorming", &[], None)],
        std::time::SystemTime::now(),
    );
    app
}
/// `skills_app` with its model and skill lists kept in `dir`, and probes
/// allowed in its workspace.
fn skills_app_attached(dir: &std::path::Path) -> App {
    let mut app = skills_app();
    let cwd = app.workspace().to_path_buf();
    app.models.attach(
        dir,
        crate::models::Prober {
            cwd,
            binaries: std::collections::HashMap::new(),
            limit: octet_core::PROBE_LIMIT,
            plugins: octet_core::Plugins::default(),
            data_dir: None,
            trust_workspace: None,
            auth: octet_core::Auth::default(),
            claude_unknown: None,
        },
    );
    // Attaching loaded the (empty) cache: Claude's list again.
    let ws = app.workspace().to_path_buf();
    app.models.skill_catalogs.set(
        Engine::CLAUDE,
        &ws,
        vec![skill("brainstorming", &[], None)],
        std::time::SystemTime::now(),
    );
    app
}
/// The `/skills` picker as drawn, 100 by 40.
async fn skills_picker(app: &mut App, vendor: &RecordingVendor) -> String {
    use ratatui::{Terminal, backend::TestBackend};
    type_keys(app, vendor, "/skills").await;
    key_action(app, vendor, key(KeyCode::Enter)).await;
    assert!(app.composer.completion.is_some(), "picker open");
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    terminal
        .draw(|frame| crate::view::draw(frame, app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let text = (0..40)
        .map(|y| {
            (0..100)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    key_action(app, vendor, key(KeyCode::Esc)).await;
    text
}
#[tokio::test]
async fn the_skills_picker_names_a_provider_whose_skills_could_not_be_listed() {
    let dir = octet_testkit::TempDir::new("octet-skills-probe-failed");
    std::fs::create_dir_all(dir.path()).unwrap();
    let mut app = skills_app_attached(dir.path());
    let vendor = RecordingVendor::default();
    // opencode's probe gave up under load, as `octet_core::probe` does past
    // its time limit: its skills are unknown, not "none".
    let failed = crate::models::Probed {
        engine: Engine::OPENCODE,
        auth: octet_core::Auth::default(),
        result: Err("opencode did not list its models within 20 s".into()),
    };
    assert!(
        app.models
            .probed(failed, std::time::SystemTime::now())
            .is_empty()
    );
    let shown = skills_picker(&mut app, &vendor).await;
    assert!(shown.contains("brainstorming · claude"), "{shown}");
    assert!(
        shown.contains("opencode: skills not listed · /model refresh tries again · opencode did"),
        "{shown}"
    );
}
#[tokio::test]
async fn the_skills_picker_says_nothing_of_a_provider_whose_cli_could_not_start() {
    // Not installed: `/model list` says so; the picker adds no line for it.
    let dir = octet_testkit::TempDir::new("octet-skills-probe-not-installed");
    std::fs::create_dir_all(dir.path()).unwrap();
    let mut app = skills_app_attached(dir.path());
    let vendor = RecordingVendor::default();
    let failed = crate::models::Probed {
        engine: Engine::OPENCODE,
        auth: octet_core::Auth::default(),
        // The driver's text when the CLI cannot be started.
        result: Err(
            "Cannot start opencode: process I/O failed: No such file or directory \
             (os error 2). Install the CLI and sign in first."
                .into(),
        ),
    };
    assert!(
        app.models
            .probed(failed, std::time::SystemTime::now())
            .is_empty()
    );
    assert!(app.skill_gaps().is_empty(), "{:?}", app.skill_gaps());
    let shown = skills_picker(&mut app, &vendor).await;
    assert!(shown.contains("brainstorming · claude"), "{shown}");
    assert!(!shown.contains("opencode:"), "{shown}");
}
#[tokio::test]
async fn the_skills_picker_names_a_provider_that_listed_its_models_but_not_its_skills() {
    let dir = octet_testkit::TempDir::new("octet-skills-probe-unlisted");
    std::fs::create_dir_all(dir.path()).unwrap();
    let mut app = skills_app_attached(dir.path());
    let vendor = RecordingVendor::default();
    let unlisted = crate::models::Probed {
        engine: Engine::OPENCODE,
        auth: octet_core::Auth::default(),
        result: Ok(octet_core::Listing {
            models: vec![octet_core::ModelInfo {
                selection: "a/b".into(),
                id: Some("a/b".into()),
                name: "A B".into(),
                description: String::new(),
            }],
            skills: None,
        }),
    };
    assert!(
        app.models
            .probed(unlisted, std::time::SystemTime::now())
            .is_empty()
    );
    let shown = skills_picker(&mut app, &vendor).await;
    assert!(
        shown.contains("opencode: skills not listed · /model refresh tries again · it listed"),
        "{shown}"
    );
}
#[tokio::test]
async fn a_long_skills_list_keeps_the_line_about_a_provider_whose_skills_are_missing() {
    let dir = octet_testkit::TempDir::new("octet-skills-probe-failed-long");
    std::fs::create_dir_all(dir.path()).unwrap();
    let mut app = skills_app_attached(dir.path());
    // Many more skills than the popup has rows, as Claude lists.
    let ws = app.workspace().to_path_buf();
    let many = (0..80)
        .map(|n| skill(&format!("skill-{n:02}"), &[], None))
        .collect();
    app.models
        .skill_catalogs
        .set(Engine::CLAUDE, &ws, many, std::time::SystemTime::now());
    let vendor = RecordingVendor::default();
    let failed = crate::models::Probed {
        engine: Engine::OPENCODE,
        auth: octet_core::Auth::default(),
        result: Err("opencode did not list its models within 20 s".into()),
    };
    assert!(
        app.models
            .probed(failed, std::time::SystemTime::now())
            .is_empty()
    );
    let shown = skills_picker(&mut app, &vendor).await;
    assert!(shown.contains("skill-00 · claude"), "{shown}");
    assert!(
        shown.contains("opencode: skills not listed · /model refresh tries again"),
        "{shown}"
    );
}
#[tokio::test]
async fn a_skills_list_that_lands_after_the_picker_opened_shows_the_next_time() {
    let dir = octet_testkit::TempDir::new("octet-skills-probe-late");
    std::fs::create_dir_all(dir.path()).unwrap();
    let mut app = skills_app_attached(dir.path());
    let vendor = RecordingVendor::default();
    // opencode's probe is still running when the picker opens.
    app.models.probing.insert(Engine::OPENCODE);
    let shown = skills_picker(&mut app, &vendor).await;
    assert!(
        shown.contains("opencode: still listing its skills"),
        "{shown}"
    );
    assert!(!shown.contains("review · opencode"), "{shown}");
    let listed = crate::models::Probed {
        engine: Engine::OPENCODE,
        auth: octet_core::Auth::default(),
        result: Ok(octet_core::Listing {
            models: Vec::new(),
            skills: Some(vec![skill("review", &[], None)]),
        }),
    };
    assert!(
        app.models
            .probed(listed, std::time::SystemTime::now())
            .is_empty()
    );
    let shown = skills_picker(&mut app, &vendor).await;
    assert!(shown.contains("review · opencode"), "{shown}");
    assert!(!shown.contains("opencode: "), "{shown}");
}
#[tokio::test]
async fn enter_in_the_skills_picker_prepares_the_skill() {
    let mut app = skills_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/skills").await;
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    let picker = app.composer.completion.as_ref().expect("picker open");
    assert_eq!(picker.kind, composer::Kind::Skill);
    assert!(
        picker.items[0].starts_with("imagegen · codex"),
        "{:?}",
        picker.items
    );
    assert!(
        picker.items[1].starts_with("brainstorming · claude"),
        "{:?}",
        picker.items
    );
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(app.composer.editor.text(), "/imagegen ");
    assert!(app.composer.completion.is_none());
    assert!(
        vendor.sent.borrow().is_empty(),
        "nothing runs until the draft is sent"
    );
    type_keys(&mut app, &vendor, "a cat").await;
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert!(matches!(
        &vendor.sent.borrow()[0],
        Command::Skill { name, args, .. } if name == "imagegen" && args == "a cat"
    ));
}
#[tokio::test]
async fn esc_from_the_skills_picker_leaves_an_empty_prompt() {
    let mut app = skills_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/skills").await;
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert!(app.composer.completion.is_some(), "picker open");
    key_action(&mut app, &vendor, key(KeyCode::Esc)).await;
    // The `/skills ` line was only the picker's: it goes with it, so what
    // is typed next is a prompt, not a filter.
    assert_eq!(app.composer.editor.text(), "");
    assert!(app.composer.completion.is_none());
    type_keys(&mut app, &vendor, "Reply RED.").await;
    assert!(app.composer.completion.is_none());
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert!(
        matches!(vendor.sent.borrow().first(), Some(Command::Prompt(text)) if text == "Reply RED."),
        "{:?}",
        vendor.sent.borrow()
    );
}
#[tokio::test]
async fn enter_on_a_skills_filter_that_matches_nothing_says_so() {
    let mut app = skills_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/skills zzz").await;
    assert!(picker_items(&app).is_empty());
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(app.composer.editor.text(), "/skills zzz");
    assert_eq!(app.status_line, "No skill matches zzz; Esc clears the line");
    assert!(vendor.sent.borrow().is_empty());
}
/// The open popup's lines.
fn picker_items(app: &App) -> Vec<String> {
    app.composer
        .completion
        .as_ref()
        .map(|c| c.items.clone())
        .unwrap_or_default()
}
#[tokio::test]
async fn the_skills_picker_filters_and_tab_inserts() {
    let mut app = skills_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/skills image").await;
    let skills = app.composer.completion.as_ref().expect("picker open");
    assert_eq!(skills.kind, composer::Kind::Skill);
    assert_eq!(skills.items.len(), 1, "{:?}", skills.items);
    key_action(&mut app, &vendor, key(KeyCode::Tab)).await;
    assert_eq!(app.composer.editor.text(), "/imagegen ");
    assert!(vendor.sent.borrow().is_empty());
}
#[tokio::test]
async fn a_codex_skill_picked_from_claude_only_prepares_a_draft() {
    let mut app = crate::test_support::app_for(Engine::CLAUDE);
    crate::test_support::idle(&mut app);
    let ws = app.workspace().to_path_buf();
    app.models.skill_catalogs.set(
        Engine::CODEX,
        &ws,
        vec![skill(
            "documents:documents",
            &[],
            Some("/s/documents/SKILL.md"),
        )],
        std::time::SystemTime::now(),
    );
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/skills documents:documents").await;
    let picker = app.composer.completion.as_ref().expect("skill picker open");
    assert_eq!(picker.kind, composer::Kind::Skill);
    assert_eq!(picker.items, ["documents:documents · codex"]);
    key_action(&mut app, &vendor, key(KeyCode::Tab)).await;
    assert_eq!(app.composer.editor.text(), "/documents:documents ");
    assert_eq!(app.composer.chosen_skill.as_ref().unwrap().0, Engine::CODEX);
    assert!(app.pending_skill.is_none());
    assert!(
        vendor.sent.borrow().is_empty(),
        "picking never runs a skill"
    );
    assert_eq!(
        view::composer_hint(&app, 100),
        (
            "Enter switches to codex, then runs /documents:documents".into(),
            view::AMBER
        )
    );
}
#[tokio::test]
async fn another_providers_skill_is_prepared_then_switches_with_its_arguments() {
    let mut app = skills_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/skills").await;
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    key_action(&mut app, &vendor, key(KeyCode::Down)).await;
    key_action(&mut app, &vendor, key(KeyCode::Tab)).await;
    assert_eq!(
        app.composer.editor.text(),
        "/brainstorming ",
        "Tab prepares another provider's too"
    );
    type_keys(&mut app, &vendor, "the cache").await;
    assert_eq!(
        crate::commands::foreign_skill(&app, app.composer.editor.text()),
        Some(Engine::CLAUDE)
    );
    let action = key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert!(matches!(&action, Action::Exit(Exit::Model(s)) if s.provider == Engine::CLAUDE));
    let run = app.pending_skill.as_ref().expect("waits for the switch");
    assert_eq!(
        (run.skill.name.as_str(), run.args.as_str()),
        ("brainstorming", "the cache")
    );
    assert!(app.composer.editor.text().is_empty());
}
#[tokio::test]
async fn enter_on_another_providers_line_prepares_it_too() {
    let mut app = skills_app();
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/skills").await;
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    key_action(&mut app, &vendor, key(KeyCode::Down)).await;
    let action = key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert!(matches!(action, Action::Continue));
    assert_eq!(app.composer.editor.text(), "/brainstorming ");
    assert!(app.pending_skill.is_none());
}
#[tokio::test]
async fn a_picked_skill_named_like_an_octet_command_says_it_cannot_run() {
    let mut app = skills_app();
    let ws = app.workspace().to_path_buf();
    app.models.skill_catalogs.set(
        Engine::CLAUDE,
        &ws,
        vec![skill("model", &[], None)],
        std::time::SystemTime::now(),
    );
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/skills model").await;
    let skills = app.composer.completion.as_ref().expect("picker open");
    assert!(
        skills.items[0].starts_with("model · claude"),
        "{:?}",
        skills.items
    );
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert_eq!(
        app.composer.editor.text(),
        "/skills model",
        "the draft stays"
    );
    assert_eq!(
        app.status_line,
        "/model is an Octet command; the claude skill of that name cannot run from Octet"
    );
    assert!(vendor.sent.borrow().is_empty());
}
#[tokio::test]
async fn an_octet_command_never_switches_provider() {
    let mut app = skills_app();
    let ws = app.workspace().to_path_buf();
    app.models.skill_catalogs.set(
        Engine::CLAUDE,
        &ws,
        vec![skill("model", &[], None)],
        std::time::SystemTime::now(),
    );
    assert_eq!(crate::commands::foreign_skill(&app, "/model list"), None);
    assert_eq!(
        crate::commands::foreign_skill(&app, "/imagegen x"),
        None,
        "the current provider's"
    );
    assert_eq!(
        crate::commands::foreign_skill(&app, "hello /brainstorming"),
        None,
        "not a slash draft"
    );
}
#[tokio::test]
async fn a_pending_skill_runs_once_the_switch_is_ready() {
    let mut app = skills_app();
    app.pending_skill = Some(crate::app::SkillRun {
        engine: Engine::CLAUDE,
        skill: skill("brainstorming", &[], None),
        args: "the cache".into(),
    });
    // The kept interface connects to Claude; on ready, the skill runs there.
    app.connection(
        &octet_core::Config::new(Engine::CLAUDE, "claude", "/tmp"),
        "journal".into(),
    );
    let claude = RecordingVendor::default();
    crate::session_event(
        &mut app,
        &claude,
        octet_core::Event::Ready {
            session: String::new(),
        },
    )
    .await;
    assert!(matches!(
        &claude.sent.borrow()[0],
        Command::Skill { name, args, .. } if name == "brainstorming" && args == "the cache"
    ));
    assert!(app.pending_skill.is_none());
}
#[tokio::test]
async fn a_failed_switch_drops_the_pending_skill() {
    let mut app = skills_app();
    app.pending_skill = Some(crate::app::SkillRun {
        engine: Engine::CLAUDE,
        skill: skill("brainstorming", &[], None),
        args: String::new(),
    });
    app.connection(
        &octet_core::Config::new(Engine::CLAUDE, "claude", "/tmp"),
        "journal".into(),
    );
    let claude = RecordingVendor::default();
    crate::session_event(
        &mut app,
        &claude,
        octet_core::Event::Error("claude: not found".into()),
    )
    .await;
    crate::session_event(&mut app, &claude, octet_core::Event::Stopped).await;
    assert!(app.pending_skill.is_none());
    assert!(
        app.entries_text()
            .contains("The skill /brainstorming was not run: the switch to claude failed"),
        "{}",
        app.entries_text()
    );
    // A later ready (after /reconnect) runs nothing.
    app.connection(
        &octet_core::Config::new(Engine::CLAUDE, "claude", "/tmp"),
        "journal".into(),
    );
    crate::session_event(
        &mut app,
        &claude,
        octet_core::Event::Ready {
            session: String::new(),
        },
    )
    .await;
    assert!(claude.sent.borrow().is_empty());
}
#[tokio::test]
async fn ctrl_o_flips_tool_details_for_every_tools_entry() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.event(crate::test_support::tool(
        "1",
        "Read",
        "a.rs",
        octet_core::ToolPhase::Done,
    ));
    app.event(octet_core::Event::Text("x".into()));
    app.event(crate::test_support::tool(
        "2",
        "Read",
        "b.rs",
        octet_core::ToolPhase::Done,
    ));
    key_action(&mut app, &vendor, ctrl('o')).await;
    assert!(app.chat.tools_expanded);
    assert!(
        app.chat
            .entries
            .iter()
            .filter(|e| e.role == crate::app::Role::Tool)
            .all(|e| e.expanded)
    );
    assert_eq!(app.status_line, "Tool details shown");
    key_action(&mut app, &vendor, ctrl('o')).await;
    assert!(!app.chat.tools_expanded);
    assert_eq!(app.status_line, "Tool details hidden");
    app.event(crate::test_support::tool(
        "3",
        "Read",
        "c.rs",
        octet_core::ToolPhase::Done,
    ));
    assert!(
        !app.chat.entries.back().unwrap().expanded,
        "a new entry follows the setting"
    );
}
#[tokio::test]
async fn typing_filters_the_palette_and_enter_runs_the_match() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    key_action(
        &mut app,
        &vendor,
        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
    )
    .await;
    type_keys(&mut app, &vendor, "edit").await;
    assert_eq!(app.overlay.palette_query, "edit");
    let names: Vec<&str> = view::palette_matches(&app.overlay.palette_query)
        .into_iter()
        .map(|i| view::palette_entries().nth(i).unwrap().0)
        .collect();
    assert!(names.contains(&"Ctrl+G"), "{names:?}");
    assert!(names.iter().all(|n| {
        let (name, summary) = view::palette_entries().find(|(k, _)| k == n).unwrap();
        format!("{name} {summary}").to_lowercase().contains("edit")
    }));
    key_action(&mut app, &vendor, key(KeyCode::Backspace)).await;
    assert_eq!(app.overlay.palette_query, "edi");
    assert_eq!(app.overlay.selection, 0, "a change selects the first match");
}
#[test]
fn the_palette_filter_finds_model_and_mode_from_mod() {
    let names: Vec<&str> = view::palette_matches("mod")
        .into_iter()
        .map(|i| view::palette_entries().nth(i).unwrap().0)
        .collect();
    assert!(names.contains(&"/model"), "{names:?}");
    assert!(names.contains(&"/mode"), "{names:?}");
}
#[tokio::test]
async fn opening_the_palette_starts_unfiltered() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.overlay.palette_query = "zz".into();
    key_action(
        &mut app,
        &vendor,
        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
    )
    .await;
    assert!(app.overlay.palette_query.is_empty());
}
#[tokio::test]
async fn f2_hides_and_shows_the_task_sidebar() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    assert!(app.sidebar);
    key_action(&mut app, &vendor, key(KeyCode::F(2))).await;
    assert!(!app.sidebar);
    key_action(&mut app, &vendor, key(KeyCode::F(2))).await;
    assert!(app.sidebar);
}
#[tokio::test]
async fn f2_on_a_narrow_terminal_says_when_the_sidebar_shows() {
    let vendor = RecordingVendor::default();
    for (width, hint) in [(100, "The Task sidebar shows from 112 columns"), (120, "")] {
        let mut app = app();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 30)).unwrap();
        terminal
            .draw(|frame| crate::view::draw(frame, &mut app))
            .unwrap();
        key_action(&mut app, &vendor, key(KeyCode::F(2))).await;
        assert!(!app.sidebar, "the state flips either way");
        assert_eq!(app.status_line, hint, "{width} columns");
    }
}

#[tokio::test]
async fn a_picked_skill_keeps_its_provider_when_both_have_the_name() {
    let mut app = skills_app();
    app.conn.skills = vec![skill("brainstorming", &[], Some("/s/codex/SKILL.md"))];
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/skills").await;
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    key_action(&mut app, &vendor, key(KeyCode::Down)).await;
    let selected = &app.composer.completion.as_ref().unwrap().items[1];
    assert!(selected.contains("claude"), "{selected}");
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    type_keys(&mut app, &vendor, "the cache").await;
    let action = key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    assert!(
        matches!(action, Action::Exit(Exit::Model(s)) if s.provider == Engine::CLAUDE),
        "selected Claude but sent to current provider: {:?}",
        vendor.sent.borrow()
    );
}
#[tokio::test]
async fn a_picked_skill_shows_its_switch_and_is_forgotten_when_the_draft_changes() {
    let mut app = skills_app();
    app.conn.skills = vec![skill("brainstorming", &[], Some("/s/codex/SKILL.md"))];
    let vendor = RecordingVendor::default();
    type_keys(&mut app, &vendor, "/skills").await;
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    key_action(&mut app, &vendor, key(KeyCode::Down)).await;
    key_action(&mut app, &vendor, key(KeyCode::Enter)).await;
    // The current provider has the name too, but the pick was Claude's: the hint says so.
    assert_eq!(
        crate::commands::foreign_skill(&app, app.composer.editor.text()),
        Some(Engine::CLAUDE)
    );
    key_action(&mut app, &vendor, ctrl('u')).await;
    assert!(
        app.composer.chosen_skill.is_none(),
        "an emptied draft forgets the pick"
    );
    type_keys(&mut app, &vendor, "/brainstorming").await;
    assert_eq!(
        crate::commands::foreign_skill(&app, app.composer.editor.text()),
        None,
        "typed again by hand, the current provider's runs"
    );
}
#[tokio::test]
async fn tab_on_a_name_two_providers_list_shows_the_bracketed_row() {
    // Codex lists gpt-5.5 and opencode lists openai/gpt-5.5, the same model.
    let mut app = crate::test_support::app_for(Engine::CODEX);
    crate::test_support::idle(&mut app);
    let m = |s: &str, name: &str| octet_core::ModelInfo {
        selection: s.into(),
        id: Some(s.into()),
        name: name.into(),
        description: String::new(),
    };
    app.event(octet_core::Event::Models(vec![
        m("gpt-5.5", "GPT-5.5"),
        m("gpt-5.4", "GPT-5.4"),
    ]));
    app.models.catalogs.set(
        Engine::OPENCODE,
        octet_core::Auth::Subscription,
        vec![m("openai/gpt-5.5", "OpenAI/GPT-5.5")],
        std::time::SystemTime::now(),
    );
    let vendor = RecordingVendor::default();
    // The provider form has no picker: Tab offers that provider's names.
    app.insert_or_warn("/model codex gpt-5.");
    assert!(app.composer.completion.is_none());
    key_action(&mut app, &vendor, key(KeyCode::Tab)).await;
    let popup = app.composer.completion.as_ref().expect("Tab offers names");
    assert_eq!(popup.items, ["gpt-5.5 (codex)", "gpt-5.4 · codex"]);
    // Typing on narrows it; a draft that leaves the form closes it.
    key_action(&mut app, &vendor, key(KeyCode::Char('5'))).await;
    let popup = app.composer.completion.as_ref().expect("still open");
    assert_eq!(popup.items, ["gpt-5.5 (codex)"]);
    // Backspace widens it again, from the provider's whole list.
    key_action(&mut app, &vendor, key(KeyCode::Backspace)).await;
    let popup = app.composer.completion.as_ref().expect("still open");
    assert_eq!(popup.items, ["gpt-5.5 (codex)", "gpt-5.4 · codex"]);
    key_action(&mut app, &vendor, key(KeyCode::Char('5'))).await;
    key_action(&mut app, &vendor, key(KeyCode::Char(' '))).await;
    assert!(app.composer.completion.is_none());
}
#[tokio::test]
async fn a_tab_line_in_the_provider_form_never_names_the_provider_twice() {
    // Codex and opencode both list shared-x, so the name alone is
    // ambiguous from Claude; the draft already names Codex.
    let mut app = crate::test_support::app_for(Engine::CLAUDE);
    crate::test_support::idle(&mut app);
    let m = |s: &str| octet_core::ModelInfo {
        selection: s.into(),
        id: Some(s.into()),
        name: s.into(),
        description: String::new(),
    };
    app.event(octet_core::Event::Models(vec![m("opus")]));
    let now = std::time::SystemTime::now();
    app.models.catalogs.set(
        Engine::CODEX,
        octet_core::Auth::Subscription,
        vec![m("shared-x"), m("shared-y")],
        now,
    );
    app.models.catalogs.set(
        Engine::OPENCODE,
        octet_core::Auth::Subscription,
        vec![m("shared-x")],
        now,
    );
    let vendor = RecordingVendor::default();
    app.insert_or_warn("/model codex shared-");
    key_action(&mut app, &vendor, key(KeyCode::Tab)).await;
    assert_eq!(
        app.composer
            .completion
            .as_ref()
            .expect("Tab offers names")
            .items,
        ["shared-x (codex)", "shared-y · codex"]
    );
    key_action(&mut app, &vendor, key(KeyCode::Tab)).await;
    assert_eq!(app.composer.editor.text(), "/model codex shared-x ");
}
#[tokio::test]
async fn the_composer_never_shows_a_stale_layout_after_an_edit() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.remember("from history".into());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 20)).unwrap();
    // Draws a frame; the composer's rows are the draft laid out afresh.
    let mut drawn = |app: &mut App, what: &str| {
        terminal.draw(|frame| view::draw(frame, app)).unwrap();
        let width = 60 - 6;
        assert_eq!(
            *app.composer.editor.laid_out(width),
            app.composer.editor.layout(width),
            "after {what}"
        );
        let buffer = terminal.backend().buffer();
        (0..20)
            .map(|y| (0..60).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };
    drawn(&mut app, "nothing");
    for c in "typed".chars() {
        key_action(&mut app, &vendor, key(KeyCode::Char(c))).await;
    }
    assert!(drawn(&mut app, "typing").contains("typed"));
    key_action(&mut app, &vendor, key(KeyCode::Backspace)).await;
    let screen = drawn(&mut app, "a deletion");
    assert!(screen.contains("type") && !screen.contains("typed"));
    key_action(&mut app, &vendor, key(KeyCode::Left)).await;
    drawn(&mut app, "a cursor move");
    // Delete keeps the cursor where it was: only the text changed.
    key_action(&mut app, &vendor, key(KeyCode::Delete)).await;
    let screen = drawn(&mut app, "a deletion after the cursor");
    assert!(screen.contains("typ") && !screen.contains("type"));
    key_action(&mut app, &vendor, key(KeyCode::Char('e'))).await;
    paste(&mut app, " and pasted");
    assert!(drawn(&mut app, "a paste").contains("type and pasted"));
    key_action(&mut app, &vendor, ctrl('u')).await;
    assert!(!drawn(&mut app, "a clear").contains("pasted"));
    app.recall(true);
    assert!(drawn(&mut app, "history recall").contains("from history"));
    // What the external editor hands back replaces the draft.
    app.composer.editor.set("edited outside".into());
    let screen = drawn(&mut app, "the external editor");
    assert!(screen.contains("edited outside") && !screen.contains("from history"));
}
#[tokio::test]
async fn allow_waits_until_the_end_of_a_long_request_was_on_screen() {
    use ratatui::{Terminal, backend::TestBackend};
    let draw = |app: &mut crate::app::App| {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::view::draw(frame, app))
            .unwrap();
    };
    let mut app = app();
    let vendor = RecordingVendor::default();
    let detail = (0..60)
        .map(|n| format!("L{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.event(crate::test_support::approval(7, &detail));
    draw(&mut app);
    app.overlay.approval_guard.age();
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(vendor.sent.borrow().is_empty(), "allowed unread");
    assert!(app.status_line.contains("PgDn"), "{}", app.status_line);
    // Read to its end, it can be allowed.
    for _ in 0..20 {
        key_action(&mut app, &vendor, key(KeyCode::PageDown)).await;
        draw(&mut app);
    }
    assert!(app.overlay.approval_read);
    app.overlay.approval_guard.age();
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(matches!(
        vendor.sent.borrow().as_slice(),
        [Command::Answer { id: 7, allow: true }]
    ));
    // Deny never needs reading.
    app.event(crate::test_support::approval(8, &detail));
    draw(&mut app);
    app.overlay.approval_guard.age();
    key_action(&mut app, &vendor, key(KeyCode::Char('d'))).await;
    assert_eq!(vendor.sent.borrow().len(), 2);
    assert!(app.overlay.approvals.is_empty());
}
/// Draws `app` once, as the event loop does after each key.
fn drawn(app: &mut crate::app::App) {
    use ratatui::{Terminal, backend::TestBackend};
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| crate::view::draw(frame, app))
        .unwrap();
}
/// Types `text` into `app`, one key every `gap`, drawing after each.
async fn type_slowly(
    app: &mut crate::app::App,
    vendor: &RecordingVendor,
    text: &str,
    gap: Duration,
) {
    for c in text.chars() {
        key_action(app, vendor, key(KeyCode::Char(c))).await;
        drawn(app);
        crate::clock::advance(gap);
    }
}
#[tokio::test]
async fn typing_at_the_dialog_never_allows_it() {
    let quiet = crate::app::APPROVAL_ARM + Duration::from_millis(50);
    let gap = Duration::from_millis(125);
    // At 8 characters a second, a sentence typed across the request's arrival.
    let mut app = app();
    let vendor = RecordingVendor::default();
    type_slowly(&mut app, &vendor, "please ", gap).await;
    app.event(crate::test_support::approval(7, "rm -rf build"));
    drawn(&mut app);
    type_slowly(&mut app, &vendor, "add a cache and run all", gap).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "{:?}",
        vendor.sent.borrow()
    );
    // With a pause of a second before a word that starts with "a".
    crate::clock::advance(Duration::from_secs(1));
    type_slowly(&mut app, &vendor, "again", gap).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "{:?}",
        vendor.sent.borrow()
    );
    // Typed into, the dialog says Allow needs A twice; each after a quiet moment, it allows.
    let text = {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| crate::view::draw(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..30)
            .map(|y| {
                (0..100)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(text.contains("Allow needs A twice"), "{text}");
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "one A after typing allowed"
    );
    assert!(app.status_line.contains("A again"), "{}", app.status_line);
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(matches!(
        vendor.sent.borrow().as_slice(),
        [Command::Answer { id: 7, allow: true }]
    ));
}
/// An interface whose front approval, 7, shows a guard hint; 8 waits behind it when `two`.
async fn hinted(
    detail: &str,
    typed: bool,
    two: bool,
) -> (crate::app::App, RecordingVendor, String) {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.conn.start_turn();
    app.event(crate::test_support::approval(7, detail));
    if two {
        app.event(crate::test_support::approval(8, "ls"));
    }
    drawn(&mut app);
    if typed {
        key_action(&mut app, &vendor, key(KeyCode::Char('x'))).await;
    }
    app.overlay.approval_guard.age();
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert_eq!(app.overlay.approvals.front().unwrap().id, 7);
    let hint = app.status_line.clone();
    assert!(!hint.is_empty());
    (app, vendor, hint)
}
#[tokio::test]
async fn a_guard_hint_goes_when_its_dialog_closes() {
    use octet_core::Event;
    type Close = fn(&mut crate::app::App, &RecordingVendor);
    let closings: [(&str, Close); 6] = [
        ("allowed", |app, vendor| {
            crate::input::answer_approval(app, vendor, 7, true).unwrap();
        }),
        ("denied", |app, vendor| {
            crate::input::answer_approval(app, vendor, 7, false).unwrap();
        }),
        // It timed out, the vendor withdrew it, or the turn ended, failed or was cancelled: the
        // session closes each waiting approval before it says so.
        ("closed by the session", |app, _| {
            app.event(Event::ApprovalClosed(7));
        }),
        ("the turn ended", |app, _| {
            app.event(Event::ApprovalClosed(7));
            app.event(Event::Finished {
                outcome: octet_core::Outcome::Failed,
            });
        }),
        ("the session stopped", |app, _| app.event(Event::Stopped)),
        ("the session reconnected", |app, _| {
            let config = octet_core::Config::new(octet_core::Engine::CODEX, "codex", "/tmp");
            app.connection(&config, "journal-2".into());
        }),
    ];
    let long = "line\n".repeat(60);
    for (how, close) in closings {
        for (detail, typed) in [("rm -rf build", true), (long.as_str(), false)] {
            for two in [false, true] {
                let (mut app, vendor, hint) = hinted(detail, typed, two).await;
                close(&mut app, &vendor);
                assert_eq!(app.status_line, "", "{how}, {two}: {hint}");
            }
        }
    }
}
#[tokio::test]
async fn answering_with_the_key_clears_the_too_soon_hint() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.event(crate::test_support::approval(7, "rm -rf build"));
    drawn(&mut app);
    key_action(&mut app, &vendor, key(KeyCode::Char('d'))).await;
    assert!(
        app.status_line.contains("stop typing"),
        "{}",
        app.status_line
    );
    app.overlay.approval_guard.age();
    key_action(&mut app, &vendor, key(KeyCode::Char('d'))).await;
    assert!(app.overlay.approvals.is_empty());
    assert_eq!(app.status_line, "");
}
#[tokio::test]
async fn a_guard_hint_stays_while_its_dialog_does_and_other_messages_outlive_it() {
    // Another approval, waiting behind it, closes.
    let (mut app, _, hint) = hinted("rm -rf build", true, true).await;
    app.event(octet_core::Event::ApprovalClosed(8));
    assert_eq!(app.status_line, hint);
    // A later message is not the dialog's.
    app.note("Something else");
    app.event(octet_core::Event::ApprovalClosed(7));
    assert_eq!(app.status_line, "Something else");
}
#[tokio::test]
async fn every_key_at_the_dialog_restarts_its_quiet_period() {
    let quiet = crate::app::APPROVAL_ARM + Duration::from_millis(50);
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.event(crate::test_support::approval(7, "rm -rf build"));
    drawn(&mut app);
    crate::clock::advance(quiet);
    // A scroll key is not typing, but the keyboard was not quiet: the answer right after waits.
    key_action(&mut app, &vendor, key(KeyCode::PageDown)).await;
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "allowed straight after a key"
    );
    // So does the refused answer key, which counts as typing: after a quiet moment Allow needs
    // A twice. With no typing, one A after a quiet moment allows (the scroll key was not typing).
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(vendor.sent.borrow().is_empty(), "one A after a refused A");
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(matches!(
        vendor.sent.borrow().as_slice(),
        [Command::Answer { id: 7, allow: true }]
    ));
    // A scroll key alone is not typing: one A after a quiet moment allows.
    let mut fresh = super::app();
    let vendor = RecordingVendor::default();
    fresh.event(crate::test_support::approval(8, "rm -rf build"));
    drawn(&mut fresh);
    key_action(&mut fresh, &vendor, key(KeyCode::PageDown)).await;
    crate::clock::advance(quiet);
    key_action(&mut fresh, &vendor, key(KeyCode::Char('a'))).await;
    assert!(matches!(
        vendor.sent.borrow().as_slice(),
        [Command::Answer { id: 8, allow: true }]
    ));
}
#[tokio::test]
async fn after_stray_typing_deny_is_one_key_and_allow_two_in_a_row() {
    let quiet = crate::app::APPROVAL_ARM + Duration::from_millis(50);
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.event(crate::test_support::approval(7, "rm -rf build"));
    // A key that reaches the dialog before it is first drawn is typing too.
    key_action(&mut app, &vendor, key(KeyCode::Char('x'))).await;
    drawn(&mut app);
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    crate::clock::advance(quiet);
    // Another key between the two As starts over.
    key_action(&mut app, &vendor, key(KeyCode::PageUp)).await;
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "{:?}",
        vendor.sent.borrow()
    );
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('d'))).await;
    assert!(matches!(
        vendor.sent.borrow().as_slice(),
        [Command::Answer {
            id: 7,
            allow: false
        }]
    ));
}
#[tokio::test]
async fn an_answer_key_refused_as_too_soon_counts_as_typing() {
    let quiet = crate::app::APPROVAL_ARM + Duration::from_millis(50);
    for early in ["a", "d", "ad", "Dad"] {
        let mut app = app();
        let vendor = RecordingVendor::default();
        app.event(crate::test_support::approval(7, "rm -rf build"));
        drawn(&mut app);
        // Typed as the dialog appeared: every key is an answer key, each refused as too soon.
        for c in early.chars() {
            key_action(&mut app, &vendor, key(KeyCode::Char(c))).await;
        }
        assert!(vendor.sent.borrow().is_empty(), "{early}");
        // After a pause, one A only primes: those keys were typing.
        crate::clock::advance(quiet);
        key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
        assert!(vendor.sent.borrow().is_empty(), "{early}: one A allowed");
        crate::clock::advance(quiet);
        key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
        assert_eq!(vendor.sent.borrow().len(), 1, "{early}");
    }
}
/// The interface's screen, 100 by 30, as text.
fn screen_text(app: &mut crate::app::App) -> String {
    use ratatui::{Terminal, backend::TestBackend};
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| crate::view::draw(frame, app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..30)
        .map(|y| {
            (0..100)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}
#[tokio::test]
async fn typing_just_before_the_dialog_appears_counts_as_typing_at_it() {
    let gap = Duration::from_millis(125);
    let mut app = app();
    let vendor = RecordingVendor::default();
    // "please " into the prompt, then a one-second pause, 0.2 s into which the approval is drawn.
    // (`type_slowly` already waited 125 ms after the last key.)
    type_slowly(&mut app, &vendor, "please ", gap).await;
    crate::clock::advance(Duration::from_millis(75));
    app.event(crate::test_support::approval(7, "rm -rf build"));
    let text = screen_text(&mut app);
    assert!(text.contains("Allow needs A twice"), "{text}");
    crate::clock::advance(Duration::from_millis(800));
    type_slowly(&mut app, &vendor, "add a cache", gap).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "{:?}",
        vendor.sent.borrow()
    );
    // With no key in the two seconds before it is drawn, a dialog is not typed into.
    let mut quiet = super::app();
    type_slowly(&mut quiet, &vendor, "please", gap).await;
    crate::clock::advance(Duration::from_secs(2));
    quiet.event(crate::test_support::approval(8, "rm -rf build"));
    assert!(!screen_text(&mut quiet).contains("Allow needs A twice"));
    crate::clock::advance(Duration::from_millis(450));
    key_action(&mut quiet, &vendor, key(KeyCode::Char('a'))).await;
    assert!(matches!(
        vendor.sent.borrow().as_slice(),
        [Command::Answer { id: 8, allow: true }]
    ));
}
#[tokio::test]
async fn the_next_approval_keeps_the_evidence_of_typing_at_the_last() {
    let quiet = crate::app::APPROVAL_ARM + Duration::from_millis(50);
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.event(crate::test_support::approval(1, "rm -rf build"));
    app.event(crate::test_support::approval(2, "rm -rf dist"));
    drawn(&mut app);
    // Typed into approval 1, which then expires (or the phone answers it) 1.5 s later.
    key_action(&mut app, &vendor, key(KeyCode::Char('x'))).await;
    crate::clock::advance(Duration::from_millis(1500));
    app.event(octet_core::Event::ApprovalClosed(1));
    // Approval 2 is in front; even first drawn a second later, it was typed into.
    crate::clock::advance(Duration::from_secs(1));
    drawn(&mut app);
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "{:?}",
        vendor.sent.borrow()
    );
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(matches!(
        vendor.sent.borrow().as_slice(),
        [Command::Answer { id: 2, allow: true }]
    ));
}
#[tokio::test]
async fn a_paste_at_an_approval_counts_as_typing() {
    let quiet = crate::app::APPROVAL_ARM + Duration::from_millis(50);
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.event(crate::test_support::approval(7, "rm -rf build"));
    drawn(&mut app);
    crate::clock::advance(Duration::from_secs(3));
    crate::input::paste(&mut app, "pasted words");
    // The paste restarted the quiet period: an A straight after waits.
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(vendor.sent.borrow().is_empty());
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "one A after a paste allowed"
    );
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert_eq!(vendor.sent.borrow().len(), 1);
    // Marked typed-into by the paste alone, and quiet again: one A only primes.
    let mut pasted = super::app();
    let vendor = RecordingVendor::default();
    pasted.event(crate::test_support::approval(8, "rm -rf build"));
    drawn(&mut pasted);
    crate::clock::advance(Duration::from_secs(3));
    crate::input::paste(&mut pasted, "x");
    crate::clock::advance(Duration::from_secs(3));
    key_action(&mut pasted, &vendor, key(KeyCode::Char('a'))).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "one A after a paste allowed"
    );
}
#[tokio::test]
async fn an_answer_letter_with_control_or_alt_is_typing_not_an_answer() {
    use crossterm::event::{KeyEvent, KeyModifiers};
    let quiet = crate::app::APPROVAL_ARM + Duration::from_millis(50);
    for (c, modifiers) in [
        ('a', KeyModifiers::CONTROL),
        ('a', KeyModifiers::ALT),
        ('A', KeyModifiers::ALT | KeyModifiers::SHIFT),
        ('d', KeyModifiers::CONTROL),
    ] {
        let mut app = app();
        let vendor = RecordingVendor::default();
        app.event(crate::test_support::approval(7, "rm -rf build"));
        drawn(&mut app);
        crate::clock::advance(Duration::from_secs(3));
        key_action(
            &mut app,
            &vendor,
            KeyEvent::new(KeyCode::Char(c), modifiers),
        )
        .await;
        assert!(
            vendor.sent.borrow().is_empty(),
            "{c} {modifiers:?} answered"
        );
        crate::clock::advance(quiet);
        key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
        assert!(
            vendor.sent.borrow().is_empty(),
            "{c} {modifiers:?}: not typing"
        );
    }
}
#[tokio::test]
async fn a_dialog_seen_again_after_the_window_regains_focus_is_a_fresh_view() {
    let quiet = crate::app::APPROVAL_ARM + Duration::from_millis(50);
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.event(crate::test_support::approval(7, "rm -rf build"));
    drawn(&mut app);
    crate::clock::advance(Duration::from_secs(3));
    // The user switches away and back; the first key on return does not answer.
    crate::input::focus(&mut app, false);
    drawn(&mut app);
    crate::clock::advance(Duration::from_secs(5));
    crate::input::focus(&mut app, true);
    drawn(&mut app);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "the first key on return allowed"
    );
    // Open across the focus loss (a frame was drawn while away), and a key straight after the
    // return: typed into, so Allow needs A twice.
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(vendor.sent.borrow().is_empty(), "one A allowed");
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert_eq!(vendor.sent.borrow().len(), 1);
}
#[tokio::test]
async fn a_dialog_open_across_a_focus_loss_counts_as_typed_into() {
    let quiet = crate::app::APPROVAL_ARM + Duration::from_millis(50);
    // First drawn while the window was away: not seen, and typed into once focus returns.
    let mut app = app();
    let vendor = RecordingVendor::default();
    crate::input::focus(&mut app, false);
    app.event(crate::test_support::approval(7, "rm -rf build"));
    drawn(&mut app);
    crate::clock::advance(Duration::from_secs(10));
    assert!(!app.overlay.approval_armed(), "armed while away");
    crate::input::focus(&mut app, true);
    drawn(&mut app);
    crate::clock::advance(quiet);
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(vendor.sent.borrow().is_empty(), "one A allowed");
    // Seen, then the window loses focus. The loop draws a frame after the loss (the input marks
    // the screen dirty), and that frame is drawn away: on return, Allow needs `A` twice.
    let mut seen = super::app();
    let vendor = RecordingVendor::default();
    seen.event(crate::test_support::approval(8, "rm -rf build"));
    drawn(&mut seen);
    crate::clock::advance(Duration::from_secs(3));
    crate::input::focus(&mut seen, false);
    drawn(&mut seen);
    crate::clock::advance(Duration::from_secs(3));
    crate::input::focus(&mut seen, true);
    drawn(&mut seen);
    crate::clock::advance(quiet);
    key_action(&mut seen, &vendor, key(KeyCode::Char('a'))).await;
    assert!(
        vendor.sent.borrow().is_empty(),
        "one A allowed after a focus loss"
    );
    crate::clock::advance(quiet);
    key_action(&mut seen, &vendor, key(KeyCode::Char('a'))).await;
    assert_eq!(vendor.sent.borrow().len(), 1);
}
#[tokio::test]
async fn a_new_front_approval_starts_with_a_full_page() {
    let mut app = app();
    app.event(crate::test_support::approval(1, "rm -rf build"));
    // The last dialog was drawn in a one-row box.
    app.overlay.approval_page = 1;
    app.event(octet_core::Event::ApprovalClosed(1));
    app.event(crate::test_support::approval(2, "rm -rf dist"));
    assert_eq!(app.overlay.approval_page, crate::app::APPROVAL_PAGE);
}
#[tokio::test]
async fn the_typed_into_keys_row_is_whole_at_the_narrowest_width() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.event(crate::test_support::approval(7, "rm -rf build"));
    drawn(&mut app);
    key_action(&mut app, &vendor, key(KeyCode::Char('x'))).await;
    let (width, height) = (38, 16);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| crate::view::draw(frame, &mut app))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows: Vec<String> = (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect();
    let text = rows.join("\n");
    // Every word of the warning and the keys is on screen, none cut at the edge.
    // Borders of the boxes around the dialog are not words.
    let words: String = rows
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
    let words: Vec<&str> = words.split_whitespace().collect();
    let shown = words.join(" ");
    for wanted in [
        "Keys were typed here: Allow needs A twice in a row",
        "A A Allow once",
        "D / Esc Deny",
        "Ctrl+C Cancel turn",
    ] {
        assert!(shown.contains(wanted), "{wanted}\n{text}");
    }
}
/// The mirror: an approval seen, then covered (help, as `/help` opens it), keys typed while it is
/// covered (they go to help), then shown again: a fresh first view, so the typing counts.
#[tokio::test]
async fn an_approval_shown_again_after_being_covered_counts_the_typing_before_it() {
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.event(crate::test_support::approval(7, "rm -rf build"));
    drawn(&mut app);
    crate::clock::advance(Duration::from_secs(3));
    app.overlay.help = true;
    drawn(&mut app);
    for c in "please add a cache".chars() {
        key_action(&mut app, &vendor, key(KeyCode::Char(c))).await;
    }
    key_action(&mut app, &vendor, key(KeyCode::Esc)).await;
    assert!(!app.overlay.help);
    crate::clock::advance(Duration::from_millis(100));
    let text = screen_text(&mut app);
    assert!(text.contains("Allow needs A twice"), "{text}");
    crate::clock::advance(Duration::from_millis(500));
    key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
    assert!(vendor.sent.borrow().is_empty(), "one A allowed");
    // Shown again with no key in the two seconds before, it is not typed into.
    let mut quiet = super::app();
    quiet.event(crate::test_support::approval(8, "rm -rf build"));
    drawn(&mut quiet);
    quiet.overlay.help = true;
    drawn(&mut quiet);
    quiet.overlay.help = false;
    crate::clock::advance(Duration::from_secs(3));
    assert!(!screen_text(&mut quiet).contains("Allow needs A twice"));
}
/// A terminal too small to draw the dialog hides it: shown again, it waits its quiet period
/// anew, and keys typed while it could not be seen count.
#[tokio::test]
async fn a_terminal_too_small_for_the_dialog_hides_it() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = app();
    let vendor = RecordingVendor::default();
    app.event(crate::test_support::approval(7, "rm -rf build"));
    drawn(&mut app);
    crate::clock::advance(Duration::from_secs(3));
    assert!(app.overlay.approval_armed());
    let mut small = Terminal::new(TestBackend::new(30, 10)).unwrap();
    small
        .draw(|frame| crate::view::draw(frame, &mut app))
        .unwrap();
    assert!(!app.overlay.approval_armed(), "armed while not drawn");
    crate::clock::advance(Duration::from_secs(1));
    // Drawn again after a key: typed into, and waiting anew.
    key_action(&mut app, &vendor, key(KeyCode::PageDown)).await;
    crate::clock::advance(Duration::from_millis(100));
    let text = screen_text(&mut app);
    assert!(text.contains("Allow needs A twice"), "{text}");
    assert!(!app.overlay.approval_armed());
}
/// A terminal that reports focus lost and never focus regained (a tmux pane switch, a dropped
/// report) does not lock the dialog: a key or a paste while out of focus counts as focus
/// regained, and the dialog is then a fresh view that was typed into.
#[tokio::test]
async fn a_key_after_focus_lost_with_no_focus_regained_counts_as_regaining_it() {
    let quiet = crate::app::APPROVAL_ARM + Duration::from_millis(50);
    for deny in [true, false] {
        let mut app = app();
        let vendor = RecordingVendor::default();
        app.event(crate::test_support::approval(7, "rm -rf build"));
        drawn(&mut app);
        crate::input::focus(&mut app, false);
        drawn(&mut app);
        crate::clock::advance(Duration::from_secs(3));
        let answer = if deny { 'd' } else { 'a' };
        // The first key comes back to a dialog not seen yet: refused, and typing.
        key_action(&mut app, &vendor, key(KeyCode::Char(answer))).await;
        assert!(vendor.sent.borrow().is_empty(), "deny: {deny}");
        assert!(app.focused);
        drawn(&mut app);
        crate::clock::advance(quiet);
        key_action(&mut app, &vendor, key(KeyCode::Char(answer))).await;
        if !deny {
            assert!(vendor.sent.borrow().is_empty(), "one A allowed");
            crate::clock::advance(quiet);
            key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
        }
        assert!(
            matches!(
                vendor.sent.borrow().as_slice(),
                [Command::Answer { id: 7, allow }] if *allow != deny
            ),
            "deny: {deny}: {:?}",
            vendor.sent.borrow()
        );
    }
    // A paste out of focus counts as focus regained too.
    let mut app = app();
    app.event(crate::test_support::approval(8, "rm -rf build"));
    drawn(&mut app);
    crate::input::focus(&mut app, false);
    drawn(&mut app);
    crate::input::paste(&mut app, "x");
    assert!(app.focused);
}
/// An `A` at a request not read to its end, while the keyboard is not quiet, is typing (as an
/// answer key refused as too soon is): after reading, Allow needs `A` twice. Once the keyboard
/// was quiet, the same `A` only asks for the reading.
#[tokio::test]
async fn an_a_too_soon_at_an_unread_request_counts_as_typing() {
    use ratatui::{Terminal, backend::TestBackend};
    let quiet = crate::app::APPROVAL_ARM + Duration::from_millis(50);
    let draw = |app: &mut crate::app::App| {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::view::draw(frame, app))
            .unwrap();
    };
    let detail = (0..60)
        .map(|n| format!("L{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    for armed in [false, true] {
        let mut app = app();
        let vendor = RecordingVendor::default();
        app.event(crate::test_support::approval(7, &detail));
        crate::clock::advance(Duration::from_secs(3));
        draw(&mut app);
        if armed {
            crate::clock::advance(quiet);
        }
        key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
        assert_eq!(
            app.overlay.approval_guard.typed_into(),
            !armed,
            "armed: {armed}"
        );
        for _ in 0..20 {
            key_action(&mut app, &vendor, key(KeyCode::PageDown)).await;
            draw(&mut app);
        }
        assert!(app.overlay.approval_read);
        crate::clock::advance(quiet);
        key_action(&mut app, &vendor, key(KeyCode::Char('a'))).await;
        assert_eq!(vendor.sent.borrow().is_empty(), !armed, "armed: {armed}");
    }
}
