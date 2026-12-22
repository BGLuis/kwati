//! Drives the real window with key presses, so these fail when a shortcut stops reaching the
//! operation behind it.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use kwati_core::{
    is_trash_browsing_supported, list_trash, purge_trash_items, volume_kind, Confirmed,
    ConflictPolicy, Location, TrashItem, VolumeKind,
};
use kwati_gui::actions::operations::{
    clear_clipboard, execute_copy, execute_undo, start_transfer, Transfer,
};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::register_text_input_keybindings;
use kwati_gui::state::AppState;
use kwati_gui::views::{DialogKind, MainView};

/// The clipboard is one per process, so tests that use it must not overlap.
fn clipboard() -> MutexGuard<'static, ()> {
    static CLIPBOARD_IN_USE: Mutex<()> = Mutex::new(());
    let guard = CLIPBOARD_IN_USE.lock().unwrap_or_else(|e| e.into_inner());
    clear_clipboard();
    guard
}

fn fixture(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("kwati_test_keys_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("notes.txt"), "notes").unwrap();
    fs::write(root.join("other.txt"), "other").unwrap();
    root
}

fn open_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
) -> (Entity<MainView>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });
    let location = Location::Local(dir.to_path_buf());
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(location);
            state.attach(cx);
            state.reload_entries();
            state
        });
        MainView::new(state, window, cx)
    });
    cx.run_until_parked();
    (main, cx)
}

fn select(main: &Entity<MainView>, cx: &mut VisualTestContext, name: &str) {
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            let index = state
                .entries
                .iter()
                .position(|entry| entry.name() == name)
                .unwrap_or_else(|| panic!("{name} is not listed"));
            state.select_index(index);
        })
    });
}

fn go_to(main: &Entity<MainView>, cx: &mut VisualTestContext, dir: &Path) {
    let location = Location::Local(dir.to_path_buf());
    main.update(cx, |main, cx| {
        main.app_state
            .update(cx, |state, _| state.navigate_to(location))
    });
    cx.run_until_parked();
}

fn dialog(main: &Entity<MainView>, cx: &mut VisualTestContext) -> DialogKind {
    main.read_with(cx, |main, cx| main.dialogs.read(cx).current_dialog.clone())
}

fn selected_names(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Vec<String> {
    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        state
            .selection
            .selected_in_order(&state.entries)
            .into_iter()
            .map(|entry| entry.name().to_string_lossy().into_owned())
            .collect()
    })
}

fn status(main: &Entity<MainView>, cx: &mut VisualTestContext) -> String {
    main.read_with(cx, |main, cx| {
        main.app_state
            .read(cx)
            .status_message
            .clone()
            .unwrap_or_default()
    })
}

#[gpui::test]
fn f2_renames_the_selected_entry_from_the_keyboard(cx: &mut TestAppContext) {
    let root = fixture("rename");
    let (main, cx) = open_window(cx, &root);
    select(&main, cx, "notes.txt");

    cx.simulate_keystrokes("f2");
    assert_eq!(dialog(&main, cx), DialogKind::None);
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert!(list.is_renaming());
        let input = list.rename_input().read(cx);
        assert_eq!(input.text(), "notes.txt");
        assert_eq!(&input.text()[input.selected_range.clone()], "notes");
    });

    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("renamed.txt");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(dialog(&main, cx), DialogKind::None);
    main.read_with(cx, |main, cx| {
        assert!(!main.list.read(cx).is_renaming());
    });
    assert!(root.join("renamed.txt").exists());
    assert!(!root.join("notes.txt").exists());
    assert_eq!(selected_names(&main, cx), ["renamed.txt"]);
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn f2_inline_rename_works_across_views_and_preserves_extension(cx: &mut TestAppContext) {
    let root = fixture("rename_views");
    fs::create_dir(root.join("docs")).unwrap();
    let (main, cx) = open_window(cx, &root);

    // File in Grid mode: typing immediately replaces only the stem.
    cx.simulate_keystrokes("ctrl-2");
    select(&main, cx, "notes.txt");
    cx.simulate_keystrokes("f2");
    cx.simulate_input("draft");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(dialog(&main, cx), DialogKind::None);
    assert!(root.join("draft.txt").exists());
    assert!(!root.join("notes.txt").exists());

    // Folder in Grid mode: full name selected inline inside the folder card.
    select(&main, cx, "docs");
    cx.simulate_keystrokes("f2");
    main.read_with(cx, |main, cx| {
        let input = main.list.read(cx).rename_input().read(cx);
        assert_eq!(&input.text()[input.selected_range.clone()], "docs");
    });
    cx.simulate_input("archive");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(root.join("archive").is_dir());

    // Compact mode inline rename.
    cx.simulate_keystrokes("ctrl-3");
    select(&main, cx, "draft.txt");
    cx.simulate_keystrokes("f2 ctrl-a");
    cx.simulate_input("final.md");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(root.join("final.md").exists());

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn renaming_onto_an_existing_name_reports_and_changes_nothing(cx: &mut TestAppContext) {
    let root = fixture("rename_refused");
    let (main, cx) = open_window(cx, &root);
    select(&main, cx, "notes.txt");

    cx.simulate_keystrokes("f2 ctrl-a");
    cx.simulate_input("other.txt");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(dialog(&main, cx), DialogKind::None);
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert!(list.is_renaming(), "inline rename stays open on error");
        assert!(list.rename_input().read(cx).is_shaking());
    });
    assert!(!status(&main, cx).is_empty());
    assert_eq!(fs::read_to_string(root.join("notes.txt")).unwrap(), "notes");
    assert_eq!(fs::read_to_string(root.join("other.txt")).unwrap(), "other");

    // Escape cancels inline rename and the list takes the keyboard back.
    cx.simulate_keystrokes("escape");
    main.read_with(cx, |main, cx| {
        assert!(!main.list.read(cx).is_renaming());
    });
    cx.simulate_keystrokes("f2");
    main.read_with(cx, |main, cx| {
        assert!(main.list.read(cx).is_renaming());
    });
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn ctrl_shift_n_creates_and_selects_a_folder(cx: &mut TestAppContext) {
    let root = fixture("new_folder");
    let (main, cx) = open_window(cx, &root);

    cx.simulate_keystrokes("ctrl-shift-n");
    assert!(matches!(dialog(&main, cx), DialogKind::NewFolder { .. }));

    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("made");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(root.join("made").is_dir());
    assert_eq!(selected_names(&main, cx), ["made"]);
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn copy_and_paste_runs_as_a_job_and_keeps_the_source(cx: &mut TestAppContext) {
    let root = fixture("copy_paste");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root);
    select(&main, cx, "notes.txt");

    cx.simulate_keystrokes("ctrl-c");
    go_to(&main, cx, &root.join("sub"));
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();

    assert_eq!(
        fs::read_to_string(root.join("sub/notes.txt")).unwrap(),
        "notes"
    );
    assert!(root.join("notes.txt").exists());
    let running = main.read_with(cx, |main, cx| main.app_state.read(cx).active_jobs.len());
    assert_eq!(running, 0);
    assert_eq!(selected_names(&main, cx), ["notes.txt"]);
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn cut_and_paste_moves_the_entry(cx: &mut TestAppContext) {
    let root = fixture("cut_paste");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root);
    select(&main, cx, "notes.txt");

    cx.simulate_keystrokes("ctrl-x");
    go_to(&main, cx, &root.join("sub"));
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();

    assert!(root.join("sub/notes.txt").exists());
    assert!(!root.join("notes.txt").exists());
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn pasting_onto_an_existing_name_asks_for_a_policy_first(cx: &mut TestAppContext) {
    let root = fixture("paste_conflict");
    fs::write(root.join("sub/notes.txt"), "already here").unwrap();
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root);
    select(&main, cx, "notes.txt");

    cx.simulate_keystrokes("ctrl-c");
    go_to(&main, cx, &root.join("sub"));
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();
    assert!(matches!(
        dialog(&main, cx),
        DialogKind::ConflictResolution { .. }
    ));

    // Enter picks no policy for the user.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        fs::read_to_string(root.join("sub/notes.txt")).unwrap(),
        "already here"
    );

    main.update(cx, |main, cx| {
        main.dialogs.update(cx, |dialogs, cx| {
            dialogs.resolve_conflict(ConflictPolicy::KeepBoth, cx)
        })
    });
    cx.run_until_parked();

    assert_eq!(
        fs::read_to_string(root.join("sub/notes.txt")).unwrap(),
        "already here"
    );
    assert_eq!(fs::read_dir(root.join("sub")).unwrap().count(), 2);
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn delete_asks_first_and_escape_leaves_the_file(cx: &mut TestAppContext) {
    let root = fixture("delete_prompt");
    let (main, cx) = open_window(cx, &root);
    select(&main, cx, "notes.txt");

    cx.simulate_keystrokes("delete");
    let asked = dialog(&main, cx);
    if volume_kind(&root) == VolumeKind::Local {
        assert!(matches!(asked, DialogKind::ConfirmTrash { .. }));
    } else {
        // No trash on this volume: only the permanent-deletion prompt is honest, and Enter
        // must not confirm it.
        assert!(matches!(asked, DialogKind::ConfirmDelete { .. }));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(matches!(
            dialog(&main, cx),
            DialogKind::ConfirmDelete { .. }
        ));
    }

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(dialog(&main, cx), DialogKind::None);
    assert!(root.join("notes.txt").exists());
    let _ = fs::remove_dir_all(&root);
}

fn normalize_test_dir(raw: PathBuf) -> PathBuf {
    let canon = raw.canonicalize().unwrap_or(raw);
    #[cfg(windows)]
    {
        let s = canon.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    canon
}

struct TrashTestDir {
    path: PathBuf,
}

impl TrashTestDir {
    fn new(name: &str) -> Self {
        let path = normalize_test_dir(fixture(name));
        Self { path }
    }
}

impl Drop for TrashTestDir {
    fn drop(&mut self) {
        if is_trash_browsing_supported() {
            if let Ok(items) = list_trash() {
                let leftovers: Vec<TrashItem> = items
                    .into_iter()
                    .filter(|item| item.original_path().starts_with(&self.path))
                    .collect();
                if !leftovers.is_empty() {
                    let _ = purge_trash_items(&leftovers, Confirmed::user_confirmed());
                }
            }
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn undo_shortcut() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    }
}

#[gpui::test]
fn closing_the_dialog_while_items_are_trashed_keeps_the_undo(cx: &mut TestAppContext) {
    let test_dir = TrashTestDir::new("trash_escape");
    let root = test_dir.path.clone();
    if volume_kind(&root) != VolumeKind::Local {
        return;
    }
    let (main, cx) = open_window(cx, &root);
    select(&main, cx, "notes.txt");
    cx.simulate_keystrokes("delete");
    assert!(matches!(dialog(&main, cx), DialogKind::ConfirmTrash { .. }));

    cx.simulate_keystrokes("enter escape");

    assert_eq!(dialog(&main, cx), DialogKind::None);
    assert!(!root.join("notes.txt").exists());
    assert_eq!(status(&main, cx), "Moved 1 item(s) to trash");
    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        assert_eq!(state.undo_stack.len(), 1);
        assert!(!state
            .entries
            .iter()
            .any(|entry| entry.name() == "notes.txt"));
    });
    if is_trash_browsing_supported() {
        cx.simulate_keystrokes(undo_shortcut());
        assert_eq!(fs::read_to_string(root.join("notes.txt")).unwrap(), "notes");
    }
}

/// The keys of one call are all handled before the volumes are known.
#[gpui::test]
fn keys_pressed_before_the_deletion_prompt_do_not_reach_the_list(cx: &mut TestAppContext) {
    let test_dir = TrashTestDir::new("delete_early_keys");
    let root = test_dir.path.clone();
    let (main, cx) = open_window(cx, &root);
    select(&main, cx, "sub");

    cx.simulate_keystrokes("delete enter down delete");
    match dialog(&main, cx) {
        DialogKind::ConfirmTrash { locations } | DialogKind::ConfirmDelete { locations } => {
            assert_eq!(locations, [Location::Local(root.join("sub"))]);
        }
        other => panic!("expected the deletion prompt, got {other:?}"),
    }
    assert!(root.join("sub").exists());
    assert_eq!(selected_names(&main, cx), ["sub"]);
    main.read_with(cx, |main, cx| {
        assert_eq!(
            main.app_state.read(cx).current_location,
            Location::Local(root.clone()),
            "Enter opened the folder"
        );
    });

    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes("delete escape");
    assert_eq!(dialog(&main, cx), DialogKind::None);
    cx.simulate_keystrokes("down");
    assert_eq!(selected_names(&main, cx), ["notes.txt"]);
}

#[gpui::test]
fn the_deletion_prompt_does_not_open_for_a_folder_already_left(cx: &mut TestAppContext) {
    let root = fixture("delete_left");
    let (main, cx) = open_window(cx, &root);
    let ask = |main: &mut MainView, cx: &mut gpui::Context<MainView>| {
        let target = Location::Local(root.join("notes.txt"));
        main.dialogs.update(cx, |dialogs, cx| {
            dialogs.open_remove_confirmation([target], cx)
        });
    };

    main.update(cx, |main, cx| {
        ask(main, cx);
        main.app_state.update(cx, |state, _| {
            state.current_location = Location::Local(root.join("sub"))
        });
    });
    cx.run_until_parked();
    assert_eq!(dialog(&main, cx), DialogKind::None);

    main.update(cx, |main, cx| {
        ask(main, cx);
        main.dialogs
            .update(cx, |dialogs, cx| dialogs.open_new_folder(root.clone(), cx));
    });
    cx.run_until_parked();
    assert!(matches!(dialog(&main, cx), DialogKind::NewFolder { .. }));

    assert!(root.join("notes.txt").exists());
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn ctrl_z_undoes_the_last_rename_and_says_so(cx: &mut TestAppContext) {
    let root = fixture("undo");
    let (main, cx) = open_window(cx, &root);
    select(&main, cx, "notes.txt");
    cx.simulate_keystrokes("f2 ctrl-a");
    cx.simulate_input("renamed.txt");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(root.join("renamed.txt").exists());

    let shortcut = if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    };
    cx.simulate_keystrokes(shortcut);
    cx.run_until_parked();

    assert!(root.join("notes.txt").exists());
    assert!(!root.join("renamed.txt").exists());
    assert!(status(&main, cx).contains("Undid rename"));

    // Nothing is left to undo: the refusal is reported and nothing changes.
    cx.simulate_keystrokes(shortcut);
    cx.run_until_parked();
    assert!(status(&main, cx).contains("Nada para desfazer"));
    assert!(root.join("notes.txt").exists());
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn ctrl_z_refuses_stale_rename_and_reports_reason_in_status_bar(cx: &mut TestAppContext) {
    let root = fixture("undo_stale");
    let (main, cx) = open_window(cx, &root);
    select(&main, cx, "notes.txt");
    cx.simulate_keystrokes("f2 ctrl-a");
    cx.simulate_input("renamed.txt");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(root.join("renamed.txt").exists());

    // Edit the renamed file out-of-band so undo is refused cleanly.
    fs::write(root.join("renamed.txt"), "edited").unwrap();

    let shortcut = if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    };
    cx.simulate_keystrokes(shortcut);
    cx.run_until_parked();

    assert!(!root.join("notes.txt").exists());
    assert_eq!(
        fs::read_to_string(root.join("renamed.txt")).unwrap(),
        "edited"
    );
    let msg = status(&main, cx);
    assert!(
        msg.contains("target changed or moved since rename"),
        "expected refusal reason in status bar, got: {msg}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn file_shortcuts_are_ignored_while_typing_in_the_address_bar(cx: &mut TestAppContext) {
    let root = fixture("address_bar");
    let (main, cx) = open_window(cx, &root);
    select(&main, cx, "notes.txt");
    main.update_in(cx, |main, window, cx| {
        main.header
            .update(cx, |header, cx| header.focus_address(window, cx))
    });

    cx.simulate_keystrokes("f2");
    assert_eq!(dialog(&main, cx), DialogKind::None);
    cx.simulate_keystrokes("ctrl-shift-n");
    assert_eq!(dialog(&main, cx), DialogKind::None);
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_transfer_is_queued_as_a_job_instead_of_blocking_the_window(cx: &mut TestAppContext) {
    let root = fixture("queued_job");
    let (main, cx) = open_window(cx, &root);
    let transfer = Transfer::copy(
        vec![root.join("notes.txt")],
        root.join("sub"),
        ConflictPolicy::Skip,
    );

    let running = main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            start_transfer(state, transfer);
            state.active_jobs.len()
        })
    });
    assert_eq!(running, 1);
    assert!(!root.join("sub/notes.txt").exists());

    cx.run_until_parked();

    assert!(root.join("sub/notes.txt").exists());
    let running = main.read_with(cx, |main, cx| main.app_state.read(cx).active_jobs.len());
    assert_eq!(running, 0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn undoing_a_copy_never_deletes_a_file_that_was_already_there() {
    let dir = TrashTestDir::new("undo_copy_existing");
    let root = &dir.path;
    fs::write(root.join("sub/notes.txt"), "already here").unwrap();
    let mut state = AppState::new(Location::Local(root.join("sub")));

    let sources = [root.join("notes.txt"), root.join("other.txt")];
    execute_copy(
        &mut state,
        &sources,
        &root.join("sub"),
        ConflictPolicy::Skip,
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert!(root.join("sub/other.txt").exists());

    execute_undo(&mut state).unwrap();

    assert!(!root.join("sub/other.txt").exists());
    assert_eq!(
        fs::read_to_string(root.join("sub/notes.txt")).unwrap(),
        "already here"
    );
}
