use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui::{AppContext as _, Modifiers, TestAppContext};
use kwati_core::Location;
use kwati_gui::state::AppState;
use kwati_gui::theme::Theme;
use kwati_gui::views::{DialogKind, DialogsView, MainView};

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
    main.update_in(cx, |main, window, cx| {
        main.settings.update(cx, |settings, cx| {
            settings.open(cx);
            settings.focus(window, cx);
        });
    });
    cx.run_until_parked();

    let button = cx.debug_bounds("settings-report-problem").unwrap();
    cx.simulate_click(button.center(), Modifiers::default());
    cx.run_until_parked();

    main.read_with(cx, |main, cx| {
        assert!(!main.settings.read(cx).is_open(cx));
        let dialog = &main.dialogs.read(cx).current_dialog;
        assert!(
            matches!(dialog, DialogKind::ReportProblem { report: Some(report), .. }
                if report.path.starts_with(&dir)),
            "{dialog:?}"
        );
    });
    fs::remove_dir_all(&dir).unwrap();
}
