#[cfg(not(feature = "native-slint"))]
use super::protection::LockScope;
use super::{
    allowances::{daily_command, shared_command},
    *,
};
use chrono::{NaiveTime, Weekday};
use focuser_app::CommandError;
use focuser_core::{BlockEngine, Database};

fn state_with_list() -> (AppState, EntityId) {
    let state =
        AppState::new_headless(BlockEngine::new(Database::open_in_memory().unwrap()).unwrap());
    let result = execute(
        &state,
        Command::CreateBlockList {
            name: "Websites".into(),
        },
    )
    .unwrap();
    let id = result.as_block_list().unwrap().id;
    (state, id)
}

fn daily(state: &AppState) -> EntityId {
    let CommandResult::Allowance(a) = execute(
        state,
        Command::AllowanceCreate {
            target: AllowanceMatch::Domain("example.com".into()),
            daily_limit_secs: 300,
            strict_mode: true,
        },
    )
    .unwrap() else {
        panic!("unexpected allowance response");
    };
    a.id
}

fn assert_protected(state: &AppState, command: Command) {
    assert!(matches!(
        execute(state, command),
        Err(CommandError::Protected)
    ));
}

#[test]
fn weekly_slots_round_trip_without_losing_overnight_or_second_precision() {
    let (state, id) = state_with_list();
    let draft = "Fri 23:59:30 01:00\r\nSun 00:00 00:00";
    execute(&state, schedule_command(id, draft, false).unwrap()).unwrap();
    let schedule = read_list(&state, id).unwrap().schedule.unwrap();
    assert_eq!(schedule.time_slots.len(), 2);
    assert_eq!(schedule.time_slots[0].day, Weekday::Fri);
    assert_eq!(
        schedule.time_slots[0].start,
        NaiveTime::from_hms_opt(23, 59, 30).unwrap()
    );
    assert_eq!(schedule.time_slots[1].day, Weekday::Sun);
    let rendered = schedule_text(&schedule.time_slots);
    assert!(schedule_command(id, &rendered, false).is_ok());
    assert!(schedule_command(id, "", false).is_err());
    assert!(schedule_command(id, "Fri 25:00 01:00", false).is_err());
    execute(&state, schedule_command(id, "", true).unwrap()).unwrap();
    assert!(read_list(&state, id).unwrap().schedule.is_none());
}

fn protect_list(state: &AppState, id: EntityId) {
    execute(
        state,
        Command::EnableProtection {
            list_id: id,
            duration_minutes: Some(60),
            lock: None,
            prevent_uninstall: true,
            prevent_service_stop: true,
            prevent_modification: true,
        },
    )
    .unwrap();
}

#[test]
fn engine_refuses_locked_schedule_allowance_and_protection_edits() {
    use chrono::Datelike;
    let (state, id) = state_with_list();
    let allowance = daily(&state);
    let tomorrow = chrono::Local::now().weekday().succ();
    execute(
        &state,
        schedule_command(id, &format!("{tomorrow} 10:00 11:00"), false).unwrap(),
    )
    .unwrap();
    execute(&state, shared_command(id, "15").unwrap()).unwrap();
    execute(
        &state,
        Command::ConfigureScheduledProtection {
            list_id: id,
            enabled: true,
            lock: None,
        },
    )
    .unwrap();
    protect_list(&state, id);

    let operations = [
        (
            "change schedule",
            schedule_command(id, &format!("{tomorrow} 12:00 13:00"), false).unwrap(),
        ),
        ("remove schedule", schedule_command(id, "", true).unwrap()),
        ("raise shared allowance", shared_command(id, "25").unwrap()),
        ("remove shared allowance", shared_command(id, "").unwrap()),
        (
            "disable scheduled protection",
            Command::ConfigureScheduledProtection {
                list_id: id,
                enabled: false,
                lock: None,
            },
        ),
    ];
    for (operation, command) in operations {
        let result = execute(&state, command);
        assert!(
            matches!(result, Err(CommandError::Protected)),
            "{operation}: {result:?}"
        );
    }

    // The locked list has no rule that can match example.com. Updating and
    // resetting that budget must remain independent of the list's locks.
    state
        .engine
        .lock()
        .unwrap()
        .db()
        .increment_allowance_usage(allowance, 25)
        .unwrap();
    execute(
        &state,
        daily_command(allowance, UPDATE, "600", false, false).unwrap(),
    )
    .unwrap();
    execute(
        &state,
        daily_command(allowance, UPDATE, "600", false, true).unwrap(),
    )
    .unwrap();
    execute(
        &state,
        daily_command(allowance, RESET, "", false, false).unwrap(),
    )
    .unwrap();

    let list = read_list(&state, id).unwrap();
    assert!(list.is_modification_protected());
    assert_eq!(list.schedule.unwrap().time_slots[0].day, tomorrow);
    assert_eq!(list.shared_allowance.unwrap().minutes, 15);
    assert!(list.scheduled_protection.is_some());
    let CommandResult::Allowances(rows) = execute(&state, Command::AllowanceList).unwrap() else {
        panic!("unexpected allowance response");
    };
    assert_eq!(rows[0].allowance.id, allowance);
    assert_eq!(rows[0].allowance.daily_limit_secs, 600);
    assert!(!rows[0].allowance.strict_mode);
    assert!(rows[0].allowance.enabled);
    assert_eq!(rows[0].used_today_secs, 0);
}

#[test]
fn daily_allowance_matching_locked_rule_rejects_weakening_and_preserves_usage() {
    let (state, id) = state_with_list();
    let allowance = daily(&state);
    execute(
        &state,
        Command::AddWebsiteRule {
            list_id: id,
            rule: focuser_common::types::WebsiteMatchType::Domain("example.com".into()),
        },
    )
    .unwrap();
    state
        .engine
        .lock()
        .unwrap()
        .db()
        .increment_allowance_usage(allowance, 25)
        .unwrap();
    protect_list(&state, id);

    let operations = [
        (
            "raise matching budget",
            daily_command(allowance, UPDATE, "600", true, true).unwrap(),
        ),
        (
            "relax focused accounting",
            daily_command(allowance, UPDATE, "300", false, true).unwrap(),
        ),
        (
            "reset matching usage",
            daily_command(allowance, RESET, "", false, false).unwrap(),
        ),
    ];
    for (operation, command) in operations {
        let result = execute(&state, command);
        assert!(
            matches!(result, Err(CommandError::AllowanceConflict(_))),
            "{operation}: {result:?}"
        );
    }
    let CommandResult::Allowances(rows) = execute(&state, Command::AllowanceList).unwrap() else {
        panic!("unexpected allowance response");
    };
    assert_eq!(rows[0].allowance.daily_limit_secs, 300);
    assert_eq!(rows[0].used_today_secs, 25);

    execute(
        &state,
        daily_command(allowance, UPDATE, "240", true, true).unwrap(),
    )
    .unwrap();
    let CommandResult::Allowances(rows) = execute(&state, Command::AllowanceList).unwrap() else {
        panic!("unexpected allowance response");
    };
    let row = &rows[0];
    assert_eq!(row.allowance.id, allowance);
    assert_eq!(row.allowance.daily_limit_secs, 240);
    assert!(row.allowance.strict_mode);
    assert!(row.allowance.enabled);
    assert_eq!(row.used_today_secs, 25);
    let list = read_list(&state, id).unwrap();
    assert!(list.is_modification_protected());
    assert_eq!(list.websites.len(), 1);
}

#[test]
fn daily_and_shared_allowance_edits_use_engine_validation() {
    let (state, id) = state_with_list();
    let allowance = daily(&state);
    assert!(
        execute(
            &state,
            daily_command(allowance, UPDATE, "1", true, true).unwrap()
        )
        .is_err()
    );
    assert!(matches!(
        execute(&state, shared_command(id, "0").unwrap()),
        Err(CommandError::Validation(_))
    ));
    // A list without weekly hours is All Time and can have a shared budget.
    execute(&state, shared_command(id, "10").unwrap()).unwrap();
    let list = read_list(&state, id).unwrap();
    assert!(list.schedule.is_none());
    assert_eq!(list.shared_allowance.unwrap().minutes, 10);
    execute(
        &state,
        schedule_command(id, "Tue 14:30 15:45", false).unwrap(),
    )
    .unwrap();
    execute(&state, shared_command(id, "15").unwrap()).unwrap();
    execute(&state, schedule_command(id, "", true).unwrap()).unwrap();
    let list = read_list(&state, id).unwrap();
    assert!(list.schedule.is_none());
    assert_eq!(list.shared_allowance.unwrap().minutes, 15);
    execute(
        &state,
        daily_command(allowance, UPDATE, "901", false, false).unwrap(),
    )
    .unwrap();
    let CommandResult::Allowances(rows) = execute(&state, Command::AllowanceList).unwrap() else {
        panic!("unexpected allowance response");
    };
    assert_eq!(rows[0].allowance.daily_limit_secs, 901);
    assert!(!rows[0].allowance.enabled);
    execute(
        &state,
        daily_command(allowance, DELETE, "", false, false).unwrap(),
    )
    .unwrap();
    execute(&state, shared_command(id, "").unwrap()).unwrap();
    assert!(read_list(&state, id).unwrap().shared_allowance.is_none());
}

#[cfg(not(feature = "native-slint"))]
#[test]
fn override_protection_uses_engine_challenges_and_preserves_the_answer() {
    let (state, id) = state_with_list();
    execute(
        &state,
        super::super::override_command(id, true, "Why?".into(), "Reading".into()),
    )
    .unwrap();
    let scope = LockScope::Override;
    execute(
        &state,
        scope.protect(id, None, Some(LockSetup::RandomText { length: 12 })),
    )
    .unwrap();
    let change = || super::super::override_command(id, false, "Changed?".into(), String::new());
    assert_protected(&state, change());
    let CommandResult::Text(challenge) = execute(&state, scope.challenge(id)).unwrap() else {
        panic!("unexpected challenge response");
    };
    assert!(matches!(
        execute(&state, scope.unlock(id, "wrong".into())),
        Err(CommandError::WrongUnlockResponse)
    ));
    assert!(execute(&state, scope.unlock(id, challenge)).is_err());
    assert_protected(&state, change());
    let CommandResult::Text(challenge) = execute(&state, scope.challenge(id)).unwrap() else {
        panic!("unexpected challenge response");
    };
    execute(&state, scope.unlock(id, challenge)).unwrap();
    execute(&state, change()).unwrap();
    let config = read_list(&state, id).unwrap().intentional_override.unwrap();
    assert!(!config.enabled);
    assert!(config.accepts("Reading"));
}

#[test]
fn native_policy_dialogs_apply_controls_and_destroy_their_windows() {
    let (state, id) = state_with_list();
    // SAFETY: The test creates and destroys the controls on this thread.
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
    super::super::register_for_test(instance);
    let owner = super::super::WebsiteWindow::open(HWND::default(), &state).unwrap();
    for kind in [
        PolicyKind::Schedule,
        PolicyKind::Allowances,
        #[cfg(not(feature = "native-slint"))]
        PolicyKind::Protection,
    ] {
        let mut editor = PolicyWindow::open(owner.window, &state, Some(id), kind).unwrap();
        let hwnd = editor.window;
        // SAFETY: The owner remains live throughout the loop.
        assert!(
            !unsafe { windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(owner.window) }
                .as_bool()
        );
        match &editor.form {
            Form::Schedule(input) => {
                set_text(*input, "Tue 08:30 09:00");
                editor.apply(&state, SAVE_SCHEDULE).unwrap();
                assert!(read_list(&state, id).unwrap().schedule.is_some());
            }
            Form::Allowances(form) => {
                set_text(form.shared, "7");
                editor.apply(&state, SHARED).unwrap();
                assert_eq!(
                    read_list(&state, id)
                        .unwrap()
                        .shared_allowance
                        .unwrap()
                        .minutes,
                    7
                );
            }
            #[cfg(not(feature = "native-slint"))]
            Form::Protection(form) => {
                send(form.method, CB_SETCURSEL, 1);
                editor.apply(&state, PROTECT).unwrap();
                assert!(read_list(&state, id).unwrap().is_modification_protected());
            }
        }
        let message = MSG {
            hwnd,
            message: CLOSE,
            ..Default::default()
        };
        assert!(editor.handle(&message, &state));
        assert!(!editor.is_open());
        // SAFETY: These functions query handle state without dereferencing pointers.
        unsafe {
            assert!(!IsWindow(hwnd).as_bool());
            assert!(
                windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(owner.window)
                    .as_bool()
            );
        }
    }
}

#[cfg(feature = "native-slint")]
#[test]
fn modern_requests_target_the_selected_list_and_never_retarget_an_open_dialog() {
    use super::super::ClassicPage;

    let (state, first) = state_with_list();
    let CommandResult::BlockList(second) = execute(
        &state,
        Command::CreateBlockList {
            name: "Second list".into(),
        },
    )
    .unwrap() else {
        panic!("second list")
    };
    let second = second.id;
    // SAFETY: The test owns both windows and their controls on this thread.
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
    super::super::register_for_test(instance);
    let mut owner = super::super::WebsiteWindow::open(HWND::default(), &state).unwrap();

    owner.open_from_modern(&state, second, ClassicPage::Schedule);
    assert_eq!(owner.selected().unwrap().id, second);
    owner.open_from_modern(&state, first, ClassicPage::Schedule);
    let editor = owner.policy.as_mut().unwrap();
    assert_eq!(editor.list_id, Some(second));
    assert!(long_text(editor.status).contains("Close this dialog"));
    let Form::Schedule(input) = editor.form else {
        panic!("schedule dialog")
    };
    set_text(input, "Tue 08:30 09:00");
    editor.apply(&state, SAVE_SCHEDULE).unwrap();
    assert!(read_list(&state, second).unwrap().schedule.is_some());
    assert!(read_list(&state, first).unwrap().schedule.is_none());
    let hwnd = editor.window;
    assert!(owner.handle(
        &MSG {
            hwnd,
            message: CLOSE,
            ..Default::default()
        },
        &state
    ));

    owner.open_from_modern(&state, first, ClassicPage::Schedule);
    let editor = owner.policy.as_ref().unwrap();
    assert!(editor.matches_modern_target(first, &ClassicPage::Schedule));
    let hwnd = editor.window;
    assert!(owner.handle(
        &MSG {
            hwnd,
            message: CLOSE,
            ..Default::default()
        },
        &state
    ));
    owner.reload(&state, Some(second));
    owner.apply(&state, super::super::SAVE_OVERRIDE).unwrap();
    assert_eq!(owner.take_override_settings_request(), Some(second));
    assert_eq!(owner.take_override_settings_request(), None);
}

#[test]
fn native_protection_restarts_on_wrong_character_and_keeps_override_editing() {
    let (state, id) = state_with_list();
    // SAFETY: Use this module's instance to register and create test controls.
    let instance = unsafe { HINSTANCE(GetModuleHandleW(None).unwrap().0) };
    super::super::register_for_test(instance);
    let panel =
        PolicyWindow::open(HWND::default(), &state, Some(id), PolicyKind::Protection).unwrap();
    let Form::Protection(form) = &panel.form else {
        panic!("expected the protection form");
    };
    set_text(form.challenge, "aB1");
    let type_char = |character: char| {
        // SAFETY: Send a single typed character to this thread's live edit control.
        unsafe {
            SendMessageW(
                form.response,
                WM_CHAR,
                WPARAM(character as usize),
                LPARAM(1),
            )
        };
    };
    type_char('a');
    type_char('B');
    assert_eq!(long_text(form.response), "aB");
    type_char('\u{8}');
    assert_eq!(long_text(form.response), "a");
    type_char('b');
    assert!(long_text(form.response).is_empty());
    type_char('a');
    type_char('B');
    type_char('1');
    assert_eq!(long_text(form.response), "aB1");

    // The Intentional Override settings challenge keeps its original edit behavior.
    set_text(form.response, "");
    send(form.scope, CB_SETCURSEL, 2);
    type_char('x');
    assert_eq!(long_text(form.response), "x");
}
