use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui::{point, px, AppContext as _, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use kwati_core::Location;
use kwati_gui::actions::OpenSettings;
use kwati_gui::state::AppState;
use kwati_gui::theme::Theme;
use kwati_gui::views::{DialogKind, DialogsView, MainView};
use kwati_gui::windows::WindowRegistry;

#[gpui::test]
fn report_is_saved_beside_the_log_for_the_user_to_review(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("kwati_gui_report_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let log_path = dir.join("kwati.log");
    fs::write(&log_path, "ERROR Copy failed: disk full\n").unwrap();

    let opened: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
    let opener_calls = Arc::clone(&opened);
    let state = cx.new(|_| {
        let mut state = AppState::new(Location::Local(dir.clone()));
        state.set_local_opener_for_test(Arc::new(move |path| {
            opener_calls.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }));
        state
    });
    cx.update(|cx| cx.set_global(Theme::light()));
    let (dialogs, cx) = cx.add_window_view(|_, cx| DialogsView::new(state, cx));

    dialogs.update(cx, |dialogs, cx| {
        dialogs.open_report_problem(Some(log_path), cx)
    });
    cx.run_until_parked();

    let report = dialogs.read_with(cx, |dialogs, _| match &dialogs.current_dialog {
        DialogKind::ReportProblem {
            report: Some(report),
            error: None,
        } => report.clone(),
        other => panic!("{other:?}"),
    });
    let text = fs::read_to_string(&report.path).unwrap();
    assert_eq!(report.path.parent(), Some(dir.as_path()));
    assert!(text.contains(env!("CARGO_PKG_VERSION")), "{text}");
    assert!(text.contains("OS: "), "{text}");
    assert!(text.contains("Copy failed: disk full"), "{text}");
    assert!(!report.issue_url.contains("disk"), "{}", report.issue_url);

    assert!(cx.debug_bounds("dialog-report-issue").is_some());
    let review = cx.debug_bounds("dialog-report-review").unwrap();
    cx.simulate_click(review.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(*opened.lock().unwrap(), [report.path]);

    fs::remove_dir_all(&dir).unwrap();
}

#[gpui::test]
fn report_waits_for_the_dialog_open_in_the_explorer(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("kwati_gui_report_busy_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let state = cx.new(|_| AppState::new(Location::Local(dir.clone())));
    cx.update(|cx| cx.set_global(Theme::light()));
    let (main, cx) = cx.add_window_view(|window, cx| MainView::new(state, window, cx));
    let explorer = cx.update(|window, _| window.window_handle());
    cx.dispatch_action(OpenSettings);
    cx.run_until_parked();
    let new_folder = DialogKind::NewFolder {
        parent: Location::Local(dir.clone()),
        error: None,
    };
    main.update(cx, |main, cx| {
        main.dialogs
            .update(cx, |dialogs, cx| dialogs.show(new_folder.clone(), cx))
    });

    let settings = cx.update(|_, cx| WindowRegistry::settings(cx)).unwrap();
    let mut settings_cx = VisualTestContext::from_window(settings.into(), cx);
    let button = settings_cx.debug_bounds("settings-report-problem").unwrap();
    settings_cx.simulate_mouse_down(button.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    main.read_with(cx, |main, cx| {
        assert_eq!(main.dialogs.read(cx).current_dialog, new_folder);
    });
    assert!(cx.update(|_, cx| cx.active_window()) == Some(explorer));
    assert!(
        cx.windows().contains(&settings.into()),
        "Settings stay open to ask for the report again"
    );
    fs::remove_dir_all(&dir).unwrap();
}

// Elsewhere the log directory cannot be moved away from the one of the user.
#[cfg(target_os = "linux")]
#[gpui::test]
fn settings_window_leads_to_the_report(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("kwati_gui_report_menu_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    std::env::set_var("XDG_STATE_HOME", &dir);

    let state = cx.new(|_| AppState::new(Location::Local(dir.clone())));
    cx.update(|cx| cx.set_global(Theme::light()));
    let (main, cx) = cx.add_window_view(|window, cx| MainView::new(state, window, cx));
    let explorer = cx.update(|window, _| window.window_handle());
    cx.dispatch_action(OpenSettings);
    main.update_in(cx, |main, window, cx| {
        main.context_menu.update(cx, |menu, cx| {
            menu.open_at(point(px(300.), px(300.)), window, cx)
        });
    });
    cx.run_until_parked();

    let settings = cx.update(|_, cx| WindowRegistry::settings(cx)).unwrap();
    let mut settings_cx = VisualTestContext::from_window(settings.into(), cx);
    let button = settings_cx.debug_bounds("settings-report-problem").unwrap();
    settings_cx.simulate_mouse_down(button.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    // The dialog is in the explorer, which comes to the front without Settings over it.
    assert!(cx.windows() == [explorer]);
    assert!(cx.update(|_, cx| cx.active_window()) == Some(explorer));
    main.read_with(cx, |main, cx| {
        let dialog = &main.dialogs.read(cx).current_dialog;
        assert!(
            matches!(dialog, DialogKind::ReportProblem { report: Some(report), .. }
                if report.path.starts_with(&dir)),
            "{dialog:?}"
        );
        assert!(
            !main.context_menu.read(cx).is_open(),
            "the menu would lie over the report"
        );
    });
    cx.simulate_keystrokes("escape");
    main.read_with(cx, |main, cx| {
        let dialog = &main.dialogs.read(cx).current_dialog;
        assert_eq!(*dialog, DialogKind::None, "the report has the keyboard");
    });
    fs::remove_dir_all(&dir).unwrap();
}
