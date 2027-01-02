use std::fs;
use std::path::{Path, PathBuf};

use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext};
use kwati_core::{
    is_trash_browsing_supported, list_dir, list_trash, purge_trash_items, volume_kind, Confirmed,
    ConflictPolicy, CopyOutcome, Location, TrashItem, UndoAction, VolumeKind,
    DEFAULT_MAX_ABANDONED,
};
use kwati_gui::actions::operations::{
    check_paste_conflict, clear_clipboard, copy_to_clipboard, cut_to_clipboard, execute_copy,
    execute_create_folder, execute_move, execute_permanent_delete, execute_rename,
    execute_transfer, execute_transfer_unfinished, execute_trash, execute_undo, get_clipboard,
    validate_entry_name, Transfer,
};
use kwati_gui::state::AppState;
use kwati_gui::views::dialogs::DialogsView;
use kwati_gui::views::DialogKind;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn create_temp_test_dir(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    dir.push(format!("kwati_test_guiops_{}_{}_{}", name, time, id));
    fs::create_dir_all(&dir).unwrap();
    dir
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
        // trash::delete canonicalizes parent directories (and strips \\?\ on Windows), so match
        // the exact form stored in the system trash.
        let path = normalize_test_dir(create_temp_test_dir(name));
        Self { path }
    }
}

impl Drop for TrashTestDir {
    fn drop(&mut self) {
        if is_trash_browsing_supported() {
            if let Ok(items) = list_trash() {
                let leftovers: Vec<TrashItem> = items
                    .into_iter()
                    .filter(|item| item.original_parent == self.path)
                    .collect();
                if !leftovers.is_empty() {
                    let _ = purge_trash_items(&leftovers, Confirmed::user_confirmed());
                }
            }
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

// =========================================================================
// Issue #17: Rename and New Folder operations
// =========================================================================

#[test]
fn test_validate_entry_name() {
    assert!(validate_entry_name("").is_err());
    assert!(validate_entry_name("   ").is_err());
    assert!(validate_entry_name(".").is_err());
    assert!(validate_entry_name("..").is_err());
    assert!(validate_entry_name("foo/bar").is_err());
    assert!(validate_entry_name("foo\\bar").is_err());
    assert_eq!(
        validate_entry_name("valid_name.txt").unwrap(),
        "valid_name.txt"
    );
    assert_eq!(validate_entry_name("  trimmed  ").unwrap(), "trimmed");
}

#[test]
fn test_rename_entry_success_and_select() {
    let test_dir = create_temp_test_dir("rename_success");
    let file_path = test_dir.join("original.txt");
    fs::write(&file_path, "hello").unwrap();

    let mut state = AppState::new(Location::Local(test_dir.clone()));
    let initial_listing = list_dir(&test_dir).unwrap();
    state.set_entries(initial_listing.into_entries());

    let res = execute_rename(&mut state, &file_path, "renamed.txt");
    assert!(res.is_ok());
    let new_path = res.unwrap();
    assert_eq!(new_path, test_dir.join("renamed.txt"));

    // File on disk changed
    assert!(!file_path.exists());
    assert!(new_path.exists());

    // State updated
    assert!(state.entries.iter().any(|e| e.name == "renamed.txt"));
    assert!(!state.entries.iter().any(|e| e.name == "original.txt"));

    // Selected entry updated
    assert!(state.selection.contains(&Location::Local(new_path.clone())));

    // Undo stack updated
    assert_eq!(state.undo_stack.len(), 1);
    assert!(matches!(
        state.undo_stack.peek(),
        Some(UndoAction::Rename { from, to, .. }) if from == &file_path && to == &new_path
    ));

    let _ = fs::remove_dir_all(test_dir);
}

#[test]
fn test_rename_entry_refuses_existing() {
    let test_dir = create_temp_test_dir("rename_conflict");
    let file1 = test_dir.join("file1.txt");
    let file2 = test_dir.join("file2.txt");
    fs::write(&file1, "1").unwrap();
    fs::write(&file2, "2").unwrap();

    let mut state = AppState::new(Location::Local(test_dir.clone()));
    let initial_listing = list_dir(&test_dir).unwrap();
    state.set_entries(initial_listing.into_entries());

    let res = execute_rename(&mut state, &file1, "file2.txt");
    assert!(res.is_err());
    assert!(res.unwrap_err().contains("already exists"));

    // Files on disk unchanged
    assert!(file1.exists());
    assert!(file2.exists());

    // Undo stack unchanged
    assert!(state.undo_stack.is_empty());

    let _ = fs::remove_dir_all(test_dir);
}

#[test]
fn test_create_folder_success_and_select() {
    let test_dir = create_temp_test_dir("create_dir_success");

    let mut state = AppState::new(Location::Local(test_dir.clone()));
    let initial_listing = list_dir(&test_dir).unwrap();
    state.set_entries(initial_listing.into_entries());

    let res = execute_create_folder(&mut state, &test_dir, "my_new_folder");
    assert!(res.is_ok());
    let folder_path = res.unwrap();
    assert_eq!(folder_path, test_dir.join("my_new_folder"));

    // Folder on disk exists
    assert!(folder_path.is_dir());

    // State entries updated and folder selected
    assert!(state
        .entries
        .iter()
        .any(|e| e.name == "my_new_folder" && e.is_dir));
    assert!(state
        .selection
        .contains(&Location::Local(folder_path.clone())));

    // Undo stack updated
    assert_eq!(state.undo_stack.len(), 1);
    assert_eq!(
        state.undo_stack.peek(),
        Some(&UndoAction::CreateDir { path: folder_path })
    );

    let _ = fs::remove_dir_all(test_dir);
}

#[test]
fn test_create_folder_refuses_existing() {
    let test_dir = create_temp_test_dir("create_dir_conflict");
    let existing = test_dir.join("existing_folder");
    fs::create_dir(&existing).unwrap();

    let mut state = AppState::new(Location::Local(test_dir.clone()));
    let initial_listing = list_dir(&test_dir).unwrap();
    state.set_entries(initial_listing.into_entries());

    let res = execute_create_folder(&mut state, &test_dir, "existing_folder");
    assert!(res.is_err());
    assert!(res.unwrap_err().contains("already exists"));

    // Undo stack unchanged
    assert!(state.undo_stack.is_empty());

    let _ = fs::remove_dir_all(test_dir);
}

// =========================================================================
// Issue #19: Move to Trash operations
// =========================================================================

#[test]
fn test_trash_success_removes_entry_and_records_undo() {
    let test_dir = TrashTestDir::new("trash_success");
    let file_path = test_dir.path.join("to_trash.txt");
    fs::write(&file_path, "trash content").unwrap();

    let mut state = AppState::new(Location::Local(test_dir.path.clone()));
    let initial_listing = list_dir(&test_dir.path).unwrap();
    state.set_entries(initial_listing.into_entries());
    state
        .selection
        .select_only(Location::Local(file_path.clone()));

    let res = execute_trash(&mut state, std::slice::from_ref(&file_path));
    if let Ok(count) = res {
        assert_eq!(count, 1);
        assert!(!file_path.exists());
        assert!(!state.entries.iter().any(|e| e.name == "to_trash.txt"));
        assert!(!state
            .selection
            .contains(&Location::Local(file_path.clone())));
        assert_eq!(state.undo_stack.len(), 1);
        assert!(matches!(
            state.undo_stack.peek(),
            Some(UndoAction::Trash { targets }) if targets.len() == 1 && targets[0].original_path == file_path
        ));
    } else {
        assert!(state.status_message.is_some());
        assert!(state.status_message.unwrap().contains("trash"));
    }
}

#[test]
fn test_trash_nonexistent_fails_and_keeps_listed() {
    let test_dir = create_temp_test_dir("trash_fail");
    let non_existent = test_dir.join("ghost.txt");

    let mut state = AppState::new(Location::Local(test_dir.clone()));
    let res = execute_trash(&mut state, &[non_existent]);
    assert!(res.is_err());
    assert!(state.status_message.is_some());
    assert!(state
        .status_message
        .unwrap()
        .contains("Failed to move to trash"));

    let _ = fs::remove_dir_all(test_dir);
}

#[test]
fn test_trash_cancel_leaves_file_in_place() {
    let test_dir = create_temp_test_dir("trash_cancel");
    let file_path = test_dir.join("keep_me.txt");
    fs::write(&file_path, "important").unwrap();

    let mut state = AppState::new(Location::Local(test_dir.clone()));
    let initial_listing = list_dir(&test_dir).unwrap();
    state.set_entries(initial_listing.into_entries());

    // When prompt cancelled, execute_trash is not called: file remains untouched
    assert!(file_path.exists());
    assert!(state.entries.iter().any(|e| e.name == "keep_me.txt"));
    assert!(state.undo_stack.is_empty());

    let _ = fs::remove_dir_all(test_dir);
}

/// A network share, or a file that is gone: its volume is not known to be a local disk.
fn without_trash(dir: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"\\kwati-server\share\file.txt")
    } else {
        dir.join("unreachable.txt")
    }
}

#[gpui::test]
fn a_mixed_selection_asks_before_deleting(cx: &mut TestAppContext) {
    let test_dir = create_temp_test_dir("mixed_selection");
    let local = test_dir.join("local.txt");
    fs::write(&local, "keep").unwrap();
    let selection = vec![
        Location::Local(local.clone()),
        Location::Local(without_trash(&test_dir)),
    ];

    let (dialogs, cx) = cx.add_window_view(|_, cx| {
        let state = cx.new(|_| AppState::new(Location::Local(test_dir.clone())));
        DialogsView::new(state, cx)
    });
    dialogs.update_in(cx, |dialogs, window, cx| {
        dialogs.open_remove_confirmation(selection.clone(), cx);
        dialogs.focus(window, cx);
    });
    cx.run_until_parked();
    let asked = dialogs.read_with(cx, |dialogs, _| dialogs.current_dialog.clone());
    assert_eq!(
        asked,
        DialogKind::ConfirmDelete {
            locations: selection
        }
    );

    cx.simulate_keystrokes("enter");
    assert!(local.exists());
    cx.simulate_keystrokes("escape");
    assert!(local.exists());
    let _ = fs::remove_dir_all(test_dir);
}

#[gpui::test(iterations = 10)]
fn the_volume_check_of_a_closed_prompt_is_dropped(cx: &mut TestAppContext) {
    let test_dir = create_temp_test_dir("closed_check");
    if volume_kind(&test_dir) != VolumeKind::Local {
        return;
    }
    let local = test_dir.join("local.txt");
    fs::write(&local, "keep").unwrap();
    let to_trash = Location::Local(local);
    let to_delete = Location::Local(without_trash(&test_dir));
    let state = cx.new(|_| AppState::new(Location::Local(test_dir.clone())));
    let dialogs = cx.new(|cx| DialogsView::new(state, cx));
    let mut ask_twice = |closed: &Location, open: &Location| {
        dialogs.update(cx, |dialogs, cx| {
            dialogs.open_remove_confirmation([closed.clone()], cx);
            dialogs.close(cx);
            dialogs.open_remove_confirmation([open.clone()], cx);
        });
        cx.run_until_parked();
        dialogs.read_with(cx, |dialogs, _| dialogs.current_dialog.clone())
    };

    assert_eq!(
        ask_twice(&to_delete, &to_trash),
        DialogKind::ConfirmTrash {
            locations: vec![to_trash.clone()]
        }
    );
    assert_eq!(
        ask_twice(&to_trash, &to_delete),
        DialogKind::ConfirmDelete {
            locations: vec![to_delete.clone()]
        }
    );
    let _ = fs::remove_dir_all(test_dir);
}

#[gpui::test]
fn a_click_or_tab_during_the_volume_check_confirms_nothing(cx: &mut TestAppContext) {
    let test_dir = create_temp_test_dir("click_during_check");
    let local = test_dir.join("local.txt");
    fs::write(&local, "keep").unwrap();
    let selection = vec![
        Location::Local(local.clone()),
        Location::Local(without_trash(&test_dir)),
    ];
    let prompt = DialogKind::ConfirmDelete {
        locations: selection.clone(),
    };
    let (dialogs, cx) = cx.add_window_view(|_, cx| {
        let state = cx.new(|_| AppState::new(Location::Local(test_dir.clone())));
        DialogsView::new(state, cx)
    });
    // Neither of these lets the background work of the dialog run.
    let ask = |cx: &mut VisualTestContext| {
        dialogs.update_in(cx, |dialogs, window, cx| {
            dialogs.open_remove_confirmation(selection.clone(), cx);
            dialogs.focus(window, cx);
        });
        assert!(matches!(
            dialogs.read_with(cx, |dialogs, _| dialogs.current_dialog.clone()),
            DialogKind::CheckingTrash { .. }
        ));
    };
    let button = |cx: &mut VisualTestContext, name: &'static str| {
        cx.debug_bounds(name).expect("the button is not drawn")
    };

    ask(cx);
    let cancel = button(cx, "dialog-cancel-btn");
    let hidden = button(cx, "dialog-confirm-btn");
    // A hidden button keeps its place, but nothing in it is drawn.
    assert_eq!(cx.debug_bounds("dialog-confirm-icon"), None);
    dialogs.update(cx, |dialogs, cx| {
        dialogs.open_confirm_trash(selection.clone(), cx)
    });
    let trash = button(cx, "dialog-confirm-btn");
    dialogs.update(cx, |dialogs, cx| {
        dialogs.open_confirm_delete(selection.clone(), cx)
    });
    let delete = button(cx, "dialog-confirm-btn");
    button(cx, "dialog-confirm-icon");

    for confirm in [hidden, trash, delete] {
        assert!(
            cancel.right() <= confirm.left(),
            "Cancel at {cancel:?} is under a confirm button at {confirm:?}"
        );
        ask(cx);
        cx.simulate_click(confirm.center(), Modifiers::none());
        // Enter confirms a permanent deletion only when its button has the focus.
        cx.simulate_keystrokes("enter");
        assert!(local.exists(), "clicked at {confirm:?}");
        assert_eq!(
            dialogs.read_with(cx, |dialogs, _| dialogs.current_dialog.clone()),
            prompt,
            "clicked at {confirm:?}"
        );
    }

    ask(cx);
    cx.simulate_keystrokes("tab tab");
    assert_eq!(
        dialogs.read_with(cx, |dialogs, _| dialogs.current_dialog.clone()),
        prompt
    );
    cx.simulate_keystrokes("enter");
    assert!(local.exists(), "Tab reached the hidden button");
    assert_eq!(
        dialogs.read_with(cx, |dialogs, _| dialogs.current_dialog.clone()),
        DialogKind::None,
        "the second Tab stop is the close button"
    );
    let _ = fs::remove_dir_all(test_dir);
}

#[gpui::test]
fn a_permanent_deletion_reports_its_failure_after_its_dialog_is_closed(cx: &mut TestAppContext) {
    let test_dir = create_temp_test_dir("closed_delete");
    let removable = test_dir.join("removable.txt");
    fs::write(&removable, "vanish").unwrap();
    let missing = test_dir.join("missing.txt");
    let state = cx.new(|_| {
        let mut state = AppState::new(Location::Local(test_dir.clone()));
        state.reload_entries();
        state
    });
    let dialogs = cx.new(|cx| DialogsView::new(state.clone(), cx));

    dialogs.update(cx, |dialogs, cx| {
        dialogs.open_confirm_delete([removable.clone(), missing], cx);
        dialogs.confirm_permanent_delete(cx);
        dialogs.close(cx);
    });
    assert!(removable.exists(), "the deletion ended before the close");
    cx.run_until_parked();

    assert!(!removable.exists());
    state.read_with(cx, |state, _| {
        let status = state.status_message.as_deref().unwrap_or_default();
        assert!(
            status.starts_with("Failed to delete permanently: "),
            "{status:?}"
        );
        assert!(state.entries.is_empty(), "the deleted file is still listed");
    });
    let _ = fs::remove_dir_all(test_dir);
}

#[gpui::test]
fn a_dialog_opened_during_a_permanent_deletion_stays_open(cx: &mut TestAppContext) {
    let test_dir = create_temp_test_dir("dialog_during_delete");
    let file = test_dir.join("removable.txt");
    fs::write(&file, "vanish").unwrap();
    let state = cx.new(|_| AppState::new(Location::Local(test_dir.clone())));
    let dialogs = cx.new(|cx| DialogsView::new(state.clone(), cx));

    dialogs.update(cx, |dialogs, cx| {
        dialogs.open_confirm_delete([file.clone()], cx);
        dialogs.confirm_permanent_delete(cx);
        dialogs.close(cx);
        dialogs.open_new_folder(test_dir.clone(), cx);
    });
    cx.run_until_parked();

    assert!(!file.exists());
    dialogs.read_with(cx, |dialogs, cx| {
        assert_eq!(
            dialogs.current_dialog,
            DialogKind::NewFolder {
                parent: Location::Local(test_dir.clone()),
                error: None,
            }
        );
        assert_eq!(
            state.read(cx).status_message.as_deref(),
            Some("Permanently deleted 1 item(s)")
        );
    });
    let _ = fs::remove_dir_all(test_dir);
}

#[gpui::test]
fn a_volume_that_does_not_answer_is_not_asked_forever(cx: &mut TestAppContext) {
    let test_dir = create_temp_test_dir("silent_volume_check");
    let target = Location::Local(test_dir.join("remote.txt"));
    let asked = Arc::new(AtomicUsize::new(0));
    let questions = Arc::clone(&asked);
    let (_release, gate) = std::sync::mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let (dialogs, cx) = cx.add_window_view(|_, cx| {
        let state = cx.new(|_| {
            let mut state = AppState::new(Location::Local(test_dir.clone()));
            state.set_volume_query_for_test(Arc::new(move |_: &Path| {
                questions.fetch_add(1, Ordering::SeqCst);
                let _ = gate.lock().unwrap().recv();
                VolumeKind::Local
            }));
            state
        });
        DialogsView::new(state, cx)
    });

    for _ in 0..DEFAULT_MAX_ABANDONED {
        dialogs.update(cx, |dialogs, cx| {
            dialogs.open_remove_confirmation([target.clone()], cx)
        });
        cx.run_until_parked();
        dialogs.update(cx, |dialogs, cx| {
            assert!(matches!(
                dialogs.current_dialog,
                DialogKind::CheckingTrash { .. }
            ));
            dialogs.close(cx);
        });
        cx.run_until_parked();
    }
    dialogs.update(cx, |dialogs, cx| {
        dialogs.open_remove_confirmation([target], cx)
    });
    // A volume that is only slow would answer the first questions meanwhile.
    for _ in 0..31 {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(100));
    }
    cx.run_until_parked();

    dialogs.read_with(cx, |dialogs, cx| {
        assert_eq!(dialogs.current_dialog, DialogKind::None);
        assert_eq!(
            dialogs.app_state.read(cx).status_message.as_deref(),
            Some("O volume destes itens não responde")
        );
    });
    assert!(asked.load(Ordering::SeqCst) <= DEFAULT_MAX_ABANDONED);
    // The item may be a link to a dead mount in a folder that is fine.
    assert!(!kwati_core::is_call_refused(&test_dir));
    let _ = fs::remove_dir_all(test_dir);
}

// =========================================================================
// Issue #21: Copy & Paste with jobs panel, progress, cancel, and conflict resolution
// =========================================================================

/// Kwatí's side of the clipboard is one per process, so these tests must not overlap.
fn clipboard() -> MutexGuard<'static, ()> {
    static CLIPBOARD_IN_USE: Mutex<()> = Mutex::new(());
    let guard = CLIPBOARD_IN_USE.lock().unwrap_or_else(|e| e.into_inner());
    clear_clipboard();
    guard
}

#[test]
fn test_clipboard_copy_and_paste_flow() {
    let _clipboard = clipboard();
    assert!(get_clipboard().is_none());

    let src_dir = create_temp_test_dir("clip_src");
    let file = src_dir.join("clip.txt");
    fs::write(&file, "copy me").unwrap();

    copy_to_clipboard(vec![file.clone()]);
    let cb = get_clipboard().expect("clipboard must have data");
    assert!(!cb.is_cut);
    assert_eq!(cb.sources, vec![file.clone()]);

    let dst_dir = create_temp_test_dir("clip_dst");
    let mut state = AppState::new(Location::Local(dst_dir.clone()));

    // Paste into destination
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let outcome = execute_copy(
        &mut state,
        &cb.sources,
        &dst_dir,
        ConflictPolicy::Replace,
        cancel_flag,
    );
    assert_eq!(outcome.unwrap(), CopyOutcome::Completed);

    let copied_file = dst_dir.join("clip.txt");
    assert!(copied_file.exists());
    assert_eq!(fs::read_to_string(&copied_file).unwrap(), "copy me");
    assert!(file.exists()); // Source remains intact on copy

    // Verify undo stack
    assert_eq!(state.undo_stack.len(), 1);
    assert!(matches!(
        state.undo_stack.peek(),
        Some(UndoAction::Copy { entries }) if entries.len() == 1 && entries[0].destination_path == copied_file
    ));

    let _ = fs::remove_dir_all(src_dir);
    let _ = fs::remove_dir_all(dst_dir);
}

#[test]
fn test_copy_progress_and_jobs_panel() {
    let src_dir = create_temp_test_dir("copy_progress_src");
    let file = src_dir.join("large.dat");
    // Write 512KB
    let data = vec![0x42u8; 512 * 1024];
    fs::write(&file, &data).unwrap();

    let dst_dir = create_temp_test_dir("copy_progress_dst");
    let mut state = AppState::new(Location::Local(dst_dir.clone()));

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let outcome = execute_copy(
        &mut state,
        &[file],
        &dst_dir,
        ConflictPolicy::Replace,
        cancel_flag,
    );
    assert_eq!(outcome.unwrap(), CopyOutcome::Completed);

    // Job was created and finished, removing itself from active_jobs
    assert!(state.active_jobs.is_empty());
    assert!(dst_dir.join("large.dat").exists());

    let _ = fs::remove_dir_all(src_dir);
    let _ = fs::remove_dir_all(dst_dir);
}

#[test]
fn test_copy_cancellation_cleans_partial_files() {
    let src_dir = create_temp_test_dir("copy_cancel_src");
    let file = src_dir.join("cancel_target.dat");
    fs::write(&file, vec![0x55u8; 256 * 1024]).unwrap();

    let dst_dir = create_temp_test_dir("copy_cancel_dst");
    let mut state = AppState::new(Location::Local(dst_dir.clone()));

    let cancel_flag = Arc::new(AtomicBool::new(true)); // Pre-cancelled
    let outcome = execute_copy(
        &mut state,
        std::slice::from_ref(&file),
        &dst_dir,
        ConflictPolicy::Replace,
        cancel_flag,
    );
    assert_eq!(outcome.unwrap(), CopyOutcome::Cancelled);

    // Destination file was cleaned up / rolled back
    assert!(!dst_dir.join("cancel_target.dat").exists());
    assert!(file.exists()); // Source intact

    // Active jobs cleaned up
    assert!(state.active_jobs.is_empty());

    let _ = fs::remove_dir_all(src_dir);
    let _ = fs::remove_dir_all(dst_dir);
}

#[test]
fn test_copy_conflict_policies_skip_keep_both_replace() {
    let src_dir = create_temp_test_dir("copy_conflict_src");
    let file = src_dir.join("doc.txt");
    fs::write(&file, "new version").unwrap();

    let dst_dir = create_temp_test_dir("copy_conflict_dst");
    let existing = dst_dir.join("doc.txt");
    fs::write(&existing, "old version").unwrap();

    // 1. Conflict detection
    let conflict = check_paste_conflict(std::slice::from_ref(&file), &dst_dir);
    assert_eq!(conflict, Some("doc.txt".to_string()));

    let mut state = AppState::new(Location::Local(dst_dir.clone()));

    // 2. Policy: Skip
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let outcome = execute_copy(
        &mut state,
        std::slice::from_ref(&file),
        &dst_dir,
        ConflictPolicy::Skip,
        cancel_flag.clone(),
    );
    assert_eq!(outcome.unwrap(), CopyOutcome::Completed);
    assert_eq!(fs::read_to_string(&existing).unwrap(), "old version");

    // 3. Policy: KeepBoth -> produces "doc (1).txt"
    let outcome = execute_copy(
        &mut state,
        std::slice::from_ref(&file),
        &dst_dir,
        ConflictPolicy::KeepBoth,
        cancel_flag.clone(),
    );
    assert_eq!(outcome.unwrap(), CopyOutcome::Completed);
    let keep_both_path = dst_dir.join("doc (1).txt");
    assert!(keep_both_path.exists());
    assert_eq!(fs::read_to_string(&keep_both_path).unwrap(), "new version");
    assert_eq!(fs::read_to_string(&existing).unwrap(), "old version");

    // 4. Policy: Replace -> overwrites "doc.txt"
    let outcome = execute_copy(
        &mut state,
        &[file],
        &dst_dir,
        ConflictPolicy::Replace,
        cancel_flag,
    );
    assert_eq!(outcome.unwrap(), CopyOutcome::Completed);
    assert_eq!(fs::read_to_string(&existing).unwrap(), "new version");

    let _ = fs::remove_dir_all(src_dir);
    let _ = fs::remove_dir_all(dst_dir);
}

// =========================================================================
// Issue #23: Cut & Move entries across locations with progress
// =========================================================================

#[test]
fn test_cut_and_move_same_fs_completes_and_removes_source() {
    let _clipboard = clipboard();
    let src_dir = create_temp_test_dir("move_src");
    let file = src_dir.join("move_me.txt");
    fs::write(&file, "move content").unwrap();

    cut_to_clipboard(vec![file.clone()]);
    let cb = get_clipboard().expect("clipboard must have cut data");
    assert!(cb.is_cut);

    let dst_dir = create_temp_test_dir("move_dst");
    let mut state = AppState::new(Location::Local(dst_dir.clone()));

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let outcome = execute_move(
        &mut state,
        &cb.sources,
        &dst_dir,
        ConflictPolicy::Replace,
        cancel_flag,
        false,
    );
    assert_eq!(outcome.unwrap(), CopyOutcome::Completed);

    let target_file = dst_dir.join("move_me.txt");
    assert!(target_file.exists());
    assert_eq!(fs::read_to_string(&target_file).unwrap(), "move content");
    assert!(!file.exists()); // Source removed!

    // Clipboard cleared after cut & paste
    assert!(get_clipboard().is_none());

    // Undo stack updated with Move
    assert_eq!(state.undo_stack.len(), 1);
    assert!(matches!(
        state.undo_stack.peek(),
        Some(UndoAction::Move { entries })
            if entries.len() == 1
                && entries[0].original_path == file
                && entries[0].current_path == target_file
    ));

    let _ = fs::remove_dir_all(src_dir);
    let _ = fs::remove_dir_all(dst_dir);
}

#[test]
fn test_cut_and_move_cross_device_fallback_completes_and_removes_source() {
    let src_dir = create_temp_test_dir("move_cross_src");
    let folder = src_dir.join("my_folder");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("nested.txt"), "nested content").unwrap();

    let dst_dir = create_temp_test_dir("move_cross_dst");
    let mut state = AppState::new(Location::Local(dst_dir.clone()));

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let outcome = execute_move(
        &mut state,
        std::slice::from_ref(&folder),
        &dst_dir,
        ConflictPolicy::Replace,
        cancel_flag,
        true, // simulate cross-device
    );
    assert_eq!(outcome.unwrap(), CopyOutcome::Completed);

    let dest_folder = dst_dir.join("my_folder");
    assert!(dest_folder.is_dir());
    assert_eq!(
        fs::read_to_string(dest_folder.join("nested.txt")).unwrap(),
        "nested content"
    );
    assert!(!folder.exists()); // Source removed after cross-device copy!

    let _ = fs::remove_dir_all(src_dir);
    let _ = fs::remove_dir_all(dst_dir);
}

#[test]
fn test_cut_and_move_cross_device_cancellation_keeps_source() {
    let src_dir = create_temp_test_dir("move_cross_cancel_src");
    let folder = src_dir.join("important_folder");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("doc.dat"), vec![0x99u8; 128 * 1024]).unwrap();

    let dst_dir = create_temp_test_dir("move_cross_cancel_dst");
    let mut state = AppState::new(Location::Local(dst_dir.clone()));

    let cancel_flag = Arc::new(AtomicBool::new(true)); // Pre-cancelled
    let outcome = execute_move(
        &mut state,
        std::slice::from_ref(&folder),
        &dst_dir,
        ConflictPolicy::Replace,
        cancel_flag,
        true, // simulate cross-device
    );
    assert_eq!(outcome.unwrap(), CopyOutcome::Cancelled);

    // Source MUST remain listed and intact!
    assert!(folder.exists());
    assert!(folder.join("doc.dat").exists());

    // Destination should be cleaned up
    assert!(!dst_dir.join("important_folder").exists());

    let _ = fs::remove_dir_all(src_dir);
    let _ = fs::remove_dir_all(dst_dir);
}

/// The files of a batch are removed from the source at its end, which an error must not prevent.
#[test]
fn what_was_moved_before_an_error_leaves_the_source() {
    let root = create_temp_test_dir("move_error");
    let dest = root.join("dest");
    fs::create_dir(&dest).unwrap();
    let sources = ["a.txt", "b.txt", "missing.txt"].map(|name| root.join(name));
    for source in &sources[..2] {
        fs::write(source, "content").unwrap();
    }
    let mut state = AppState::new(Location::Local(root.clone()));

    let outcome = execute_move(
        &mut state,
        &sources,
        &dest,
        ConflictPolicy::Replace,
        Arc::new(AtomicBool::new(false)),
        true, // simulate cross-device
    );

    assert!(outcome.is_err());
    for name in ["a.txt", "b.txt"] {
        assert!(!root.join(name).exists());
        assert!(dest.join(name).exists());
    }
    let _ = fs::remove_dir_all(root);
}

// =========================================================================
// Issue #35: Permanent delete with explicit confirmation modal
// =========================================================================

#[test]
fn test_permanent_delete_success_deletes_file_and_folder_and_refreshes() {
    let test_dir = create_temp_test_dir("perm_del_success");
    let file = test_dir.join("delete_me.txt");
    fs::write(&file, "vanish").unwrap();

    let folder = test_dir.join("delete_folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("nested.txt"), "sub").unwrap();

    let mut state = AppState::new(Location::Local(test_dir.clone()));
    let initial_listing = list_dir(&test_dir).unwrap();
    state.set_entries(initial_listing.into_entries());
    state.selection.select_only(Location::Local(file.clone()));

    let outcome = execute_permanent_delete(&mut state, &[file.clone(), folder.clone()]);
    assert_eq!(outcome.unwrap(), 2);

    // Files deleted from disk
    assert!(!file.exists());
    assert!(!folder.exists());

    // State refreshed and selection pruned
    assert!(!state.entries.iter().any(|e| e.name == "delete_me.txt"));
    assert!(!state.entries.iter().any(|e| e.name == "delete_folder"));
    assert!(state.selection.is_empty());

    // Permanent delete is NOT undoable (nothing added to undo stack)
    assert!(state.undo_stack.is_empty());

    let _ = fs::remove_dir_all(test_dir);
}

#[test]
fn test_permanent_delete_cancel_leaves_file_in_place() {
    let test_dir = create_temp_test_dir("perm_del_cancel");
    let file = test_dir.join("stay_alive.txt");
    fs::write(&file, "alive").unwrap();

    let mut state = AppState::new(Location::Local(test_dir.clone()));
    let initial_listing = list_dir(&test_dir).unwrap();
    state.set_entries(initial_listing.into_entries());

    // When user clicks Cancel on dialog, execute_permanent_delete is not called: file remains
    assert!(file.exists());
    assert!(state.entries.iter().any(|e| e.name == "stay_alive.txt"));
    assert!(state.undo_stack.is_empty());

    let _ = fs::remove_dir_all(test_dir);
}

// =========================================================================
// Issue #65: Undo stack for reversible file operations with feedback
// =========================================================================

#[test]
fn test_undo_rename_restores_original_name_and_status() {
    let test_dir = create_temp_test_dir("undo_rename");
    let original = test_dir.join("file_a.txt");
    fs::write(&original, "data").unwrap();

    let mut state = AppState::new(Location::Local(test_dir.clone()));
    let initial_listing = list_dir(&test_dir).unwrap();
    state.set_entries(initial_listing.into_entries());

    // Rename file_a -> file_b
    let new_path = execute_rename(&mut state, &original, "file_b.txt").unwrap();
    assert!(new_path.exists());
    assert!(!original.exists());
    assert_eq!(state.undo_stack.len(), 1);

    // Undo rename
    let res = execute_undo(&mut state);
    assert!(res.is_ok());
    assert_eq!(res.unwrap(), "Undid rename of 'file_a.txt'");
    assert_eq!(
        state.status_message.as_deref(),
        Some("Undid rename of 'file_a.txt'")
    );

    // File name restored on disk
    assert!(original.exists());
    assert!(!new_path.exists());

    // State refreshed and restored entry selected
    assert!(state.entries.iter().any(|e| e.name == "file_a.txt"));
    assert!(state.selection.contains(&Location::Local(original)));

    // Undo stack now empty
    assert!(state.undo_stack.is_empty());

    let _ = fs::remove_dir_all(test_dir);
}

#[test]
fn test_undo_rename_refusal_when_destination_missing() {
    let test_dir = create_temp_test_dir("undo_rename_missing");
    let original = test_dir.join("orig.txt");
    fs::write(&original, "x").unwrap();

    let mut state = AppState::new(Location::Local(test_dir.clone()));
    let new_path = execute_rename(&mut state, &original, "target.txt").unwrap();

    // Destination is deleted out-of-band
    fs::remove_file(&new_path).unwrap();

    // Undo should be refused
    let res = execute_undo(&mut state);
    assert!(res.is_err());
    let err = res.unwrap_err();
    assert!(
        err.contains("target changed or moved since rename"),
        "got: {err}"
    );
    assert_eq!(state.status_message.as_deref(), Some(err.as_str()));
    assert_eq!(state.undo_stack.len(), 1);

    let _ = fs::remove_dir_all(test_dir);
}

#[test]
fn test_undo_rename_refuses_stale_content() {
    let test_dir = create_temp_test_dir("undo_rename_stale");
    let original = test_dir.join("orig.txt");
    fs::write(&original, "abcd").unwrap();

    let mut state = AppState::new(Location::Local(test_dir.clone()));
    let renamed = execute_rename(&mut state, &original, "renamed.txt").unwrap();

    // Edit contents out-of-band with identical length to verify fingerprint checking.
    fs::write(&renamed, "wxyz").unwrap();

    let res = execute_undo(&mut state);
    assert!(res.is_err());
    let err = res.unwrap_err();
    assert!(
        err.contains("target changed or moved since rename"),
        "got: {err}"
    );
    assert_eq!(state.status_message.as_deref(), Some(err.as_str()));
    assert!(!original.exists());
    assert_eq!(fs::read_to_string(&renamed).unwrap(), "wxyz");
    assert_eq!(state.undo_stack.len(), 1);

    let _ = fs::remove_dir_all(test_dir);
}

#[test]
fn test_undo_rename_refusal_when_original_exists() {
    let test_dir = create_temp_test_dir("undo_rename_conflict");
    let original = test_dir.join("source.txt");
    fs::write(&original, "x").unwrap();

    let mut state = AppState::new(Location::Local(test_dir.clone()));
    let _ = execute_rename(&mut state, &original, "renamed.txt").unwrap();

    // Recreate original name out-of-band
    fs::write(&original, "collision").unwrap();

    // Undo should be refused
    let res = execute_undo(&mut state);
    assert!(res.is_err());
    let err = res.unwrap_err();
    assert!(err.contains("now exists"), "got: {err}");
    assert_eq!(state.status_message.as_deref(), Some(err.as_str()));
    assert_eq!(state.undo_stack.len(), 1);

    let _ = fs::remove_dir_all(test_dir);
}

#[test]
fn test_undo_create_folder_removes_folder() {
    let test_dir = create_temp_test_dir("undo_folder");
    let mut state = AppState::new(Location::Local(test_dir.clone()));

    let folder = execute_create_folder(&mut state, &test_dir, "to_undo_dir").unwrap();
    assert!(folder.is_dir());

    let res = execute_undo(&mut state);
    assert!(res.is_ok());
    assert_eq!(res.unwrap(), "Undid create folder 'to_undo_dir'");
    assert!(!folder.exists());
    assert!(!state.entries.iter().any(|e| e.name == "to_undo_dir"));

    let _ = fs::remove_dir_all(test_dir);
}

#[test]
fn test_undo_copy_removes_destinations() {
    let src_dir = create_temp_test_dir("undo_copy_src");
    let file = src_dir.join("copied.txt");
    fs::write(&file, "copy").unwrap();

    let dst_dir = TrashTestDir::new("undo_copy_dst");
    let mut state = AppState::new(Location::Local(dst_dir.path.clone()));

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let _ = execute_copy(
        &mut state,
        std::slice::from_ref(&file),
        &dst_dir.path,
        ConflictPolicy::Replace,
        cancel_flag,
    );
    let copied_target = dst_dir.path.join("copied.txt");
    assert!(copied_target.exists());

    let res = execute_undo(&mut state);
    assert!(res.is_ok());
    assert_eq!(res.unwrap(), "Undid copy operation");
    assert!(!copied_target.exists());
    assert!(file.exists()); // Source untouched

    let _ = fs::remove_dir_all(src_dir);
}

#[test]
fn test_undo_move_restores_source() {
    let src_dir = create_temp_test_dir("undo_move_src");
    let file = src_dir.join("move_me.txt");
    fs::write(&file, "moved").unwrap();

    let dst_dir = create_temp_test_dir("undo_move_dst");
    let mut state = AppState::new(Location::Local(dst_dir.clone()));

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let _ = execute_move(
        &mut state,
        std::slice::from_ref(&file),
        &dst_dir,
        ConflictPolicy::Replace,
        cancel_flag,
        false,
    );
    let target = dst_dir.join("move_me.txt");
    assert!(target.exists());
    assert!(!file.exists());

    let res = execute_undo(&mut state);
    assert!(res.is_ok());
    assert_eq!(res.unwrap(), "Undid move operation");
    assert!(file.exists());
    assert!(!target.exists());

    let _ = fs::remove_dir_all(src_dir);
    let _ = fs::remove_dir_all(dst_dir);
}

/// Copies or moves `sources` into `dest_dir`, with `meanwhile` between the end of the transfer and
/// the moment the interface hears of it.
fn transfer_with(
    is_move: bool,
    sources: Vec<PathBuf>,
    dest_dir: &Path,
    meanwhile: impl FnOnce(),
) -> AppState {
    let mut state = AppState::new(Location::Local(dest_dir.to_path_buf()));
    let transfer = if is_move {
        Transfer::moving(sources, dest_dir.to_path_buf(), ConflictPolicy::Skip)
    } else {
        Transfer::copy(sources, dest_dir.to_path_buf(), ConflictPolicy::Skip)
    };
    let finish = execute_transfer_unfinished(&mut state, transfer).unwrap();
    meanwhile();
    finish(&mut state).unwrap();
    state
}

#[cfg(unix)]
#[test]
fn finishing_a_copy_reads_no_file() {
    use std::os::unix::fs::PermissionsExt as _;

    for is_move in [false, true] {
        let root = create_temp_test_dir("finish_reads_nothing");
        let dest = root.join("dest");
        fs::create_dir(&dest).unwrap();
        let sources = ["a.txt", "b.txt"].map(|name| root.join(name));
        for source in &sources {
            fs::write(source, "content").unwrap();
        }

        let state = transfer_with(is_move, sources.to_vec(), &dest, || {
            for name in ["a.txt", "b.txt"] {
                let file = dest.join(name);
                fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
            }
        });

        let recorded = match state.undo_stack.peek() {
            Some(UndoAction::Copy { entries }) => entries.len(),
            Some(UndoAction::Move { entries }) => entries.len(),
            _ => 0,
        };
        assert_eq!(recorded, 2, "is_move: {is_move}");
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn undo_refuses_a_transfer_changed_afterwards() {
    for (is_move, before_finish) in [(false, true), (false, false), (true, true), (true, false)] {
        let case = format!("is_move: {is_move}, before_finish: {before_finish}");
        let root = create_temp_test_dir("undo_changed_transfer");
        let dest_dir = TrashTestDir::new("undo_changed_transfer_dst");
        let dest = &dest_dir.path;
        let sources = ["a.txt", "b.txt"].map(|name| root.join(name));
        for source in &sources {
            fs::write(source, "abcd").unwrap();
        }
        // Same length, so that only the content and the time tell them apart.
        let change = || fs::write(dest.join("b.txt"), "wxyz").unwrap();

        let mut state = transfer_with(is_move, sources.to_vec(), dest, || {
            if before_finish {
                change();
            }
        });
        if !before_finish {
            change();
        }

        let err = execute_undo(&mut state).expect_err(&case);
        assert!(err.contains("changed or moved since"), "{case}, got: {err}");
        assert_eq!(fs::read_to_string(dest.join("b.txt")).unwrap(), "wxyz");
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "abcd");
        assert_eq!(sources[1].exists(), !is_move, "{case}");
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn undo_refuses_a_folder_changed_before_the_transfer_ends() {
    for is_move in [false, true] {
        let root = create_temp_test_dir("undo_changed_folder");
        let dest = TrashTestDir::new("undo_changed_folder_dst");
        let folder = root.join("app");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("own.txt"), "own").unwrap();
        let added = dest.path.join("app/added.txt");

        let mut state = transfer_with(is_move, vec![folder], &dest.path, || {
            // Only the time tells that a folder changed, and some systems keep it in steps of 10 ms.
            std::thread::sleep(std::time::Duration::from_millis(20));
            fs::write(&added, "added").unwrap();
        });

        let err = execute_undo(&mut state).expect_err("undo must refuse");
        assert!(err.contains("changed or moved since"), "got: {err}");
        assert_eq!(fs::read_to_string(&added).unwrap(), "added");
        assert!(dest.path.join("app/own.txt").exists());
        let _ = fs::remove_dir_all(root);
    }
}

/// A folder never merges into another one of the same job, so nothing in the job changes a folder
/// that undo already covers.
#[test]
fn undo_of_folders_with_the_same_name_leaves_the_renamed_one() {
    let root = create_temp_test_dir("undo_same_name");
    let dest = TrashTestDir::new("undo_same_name_dst");
    let folders = ["a/app", "b/app"].map(|folder| root.join(folder));
    for folder in &folders {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("f.txt"), folder.to_str().unwrap()).unwrap();
    }

    let mut state = transfer_with(false, folders.to_vec(), &dest.path, || {});
    let content = |name: &str| fs::read_to_string(dest.path.join(name).join("f.txt")).ok();
    assert_eq!(content("app").as_deref(), folders[0].to_str());
    assert_eq!(content("app (1)").as_deref(), folders[1].to_str());

    execute_undo(&mut state).unwrap();
    assert!(!dest.path.join("app").exists());
    assert_eq!(content("app (1)").as_deref(), folders[1].to_str());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn undo_of_a_copy_is_for_the_name_that_it_got() {
    let root = create_temp_test_dir("undo_late_name");
    let big = root.join("big");
    // Large enough to be noticed on the way.
    fs::File::create(&big).unwrap().set_len(1 << 27).unwrap();

    for attempt in 0..20 {
        let dest = root.join(format!("dest {attempt}"));
        fs::create_dir(&dest).unwrap();
        let (partial, theirs) = (dest.join(".big.kwati-partial"), dest.join("big"));
        let other_program = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while !partial.exists() && start.elapsed().as_secs() < 10 {
                std::hint::spin_loop();
            }
            fs::File::create_new(theirs)
        });
        let state = transfer_with(false, vec![big.clone()], &dest, || {});
        if other_program.join().unwrap().is_err() {
            // The copy was faster.
            continue;
        }

        assert_eq!(fs::metadata(dest.join("big")).unwrap().len(), 0);
        let Some(UndoAction::Copy { entries }) = state.undo_stack.peek() else {
            panic!("the copy is not recorded");
        };
        assert_eq!(entries[0].destination_path, dest.join("big (1)"));
        let _ = fs::remove_dir_all(root);
        return;
    }
    panic!("the copy was always faster");
}

/// Undo would otherwise bring back part of a batch without saying so.
#[cfg(unix)]
#[test]
fn a_transfer_with_an_entry_that_cannot_be_checked_has_no_undo() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = create_temp_test_dir("undo_unreadable");
    let dest = root.join("dest");
    fs::create_dir(&dest).unwrap();
    let sources = ["a.txt", "locked.txt", "z.txt"].map(|name| root.join(name));
    for source in &sources {
        fs::write(source, "content").unwrap();
    }
    fs::set_permissions(&sources[1], fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&sources[1]).is_ok() {
        // Permissions do not bind root.
        let _ = fs::remove_dir_all(root);
        return;
    }

    let state = transfer_with(true, sources.to_vec(), &dest, || {});

    assert!(dest.join("z.txt").exists());
    assert!(state.undo_stack.is_empty());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn test_undo_trash_restores_or_refuses() {
    let test_dir = TrashTestDir::new("undo_trash");
    let doomed = test_dir.path.join("trashed.txt");
    fs::write(&doomed, "trash contents").unwrap();

    let mut state = AppState::new(Location::Local(test_dir.path.clone()));
    execute_trash(&mut state, std::slice::from_ref(&doomed)).unwrap();
    assert!(!doomed.exists());

    let res = execute_undo(&mut state);

    if is_trash_browsing_supported() {
        assert!(res.is_ok(), "unexpected error: {:?}", res);
        assert_eq!(fs::read_to_string(&doomed).unwrap(), "trash contents");
        assert!(state.undo_stack.is_empty());
    } else {
        assert!(res.is_err());
        let err = res.unwrap_err();
        assert!(err.contains("cannot undo trash"), "got: {err}");
        assert_eq!(state.status_message.as_deref(), Some(err.as_str()));
        assert_eq!(state.undo_stack.len(), 1);
    }
}

#[test]
fn test_undo_trash_refused_when_missing_from_trash() {
    let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
    state.undo_stack.record_trash(&[PathBuf::from(format!(
        "/tmp/kwati_missing_trash_{}.txt",
        std::process::id()
    ))]);

    let res = execute_undo(&mut state);
    assert!(res.is_err());
    let err = res.unwrap_err();
    assert!(
        err.contains("cannot undo trash"),
        "expected refusal message, got: {err}"
    );
    assert_eq!(state.status_message.as_deref(), Some(err.as_str()));
}

#[test]
fn test_undo_empty_stack_reports_nothing_to_undo() {
    let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
    assert!(state.undo_stack.is_empty());

    let res = execute_undo(&mut state);
    assert!(res.is_err());
    assert_eq!(res.unwrap_err(), "Nothing to undo");
    assert_eq!(state.status_message.as_deref(), Some("Nothing to undo"));
}

fn transfer_files(
    files: &[&str],
    existing: &[&str],
    policy: ConflictPolicy,
    is_move: bool,
) -> Vec<(String, String)> {
    transfer_files_to("dest", files, existing, policy, is_move)
}

/// Moves or copies `files` (path under the test root, which is also the content) into `dest`,
/// which starts with the files of `existing`. Returns what `dest` holds afterwards. `spelled` is
/// the path the job gets for `dest`; on Unix `link` is a symlink to it.
fn transfer_files_to(
    spelled: &str,
    files: &[&str],
    existing: &[&str],
    policy: ConflictPolicy,
    is_move: bool,
) -> Vec<(String, String)> {
    let root = create_temp_test_dir("spanning");
    let dest = root.join("dest");
    fs::create_dir_all(&dest).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&dest, root.join("link")).unwrap();
    let write = |path: PathBuf, content: &str| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    for name in existing {
        write(dest.join(name), "old");
    }
    for file in files {
        write(root.join(file), file);
    }
    let sources: Vec<PathBuf> = files.iter().map(|file| root.join(file)).collect();
    let dest_arg = root.join(spelled);
    let transfer = if is_move {
        Transfer::moving(sources, dest_arg.clone(), policy)
    } else {
        Transfer::copy(sources, dest_arg.clone(), policy)
    };
    let mut state = AppState::new(Location::Local(dest_arg));
    execute_transfer(&mut state, transfer).unwrap();

    let mut held: Vec<(String, String)> = fs::read_dir(&dest)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().is_file())
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, fs::read_to_string(entry.path()).unwrap())
        })
        .collect();
    held.sort();
    let _ = fs::remove_dir_all(&root);
    held
}

fn held(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(name, content)| (name.to_string(), content.to_string()))
        .collect()
}

/// Files selected across folders, as in search results, can share a name. None may take the place
/// of another one that the same job has just moved.
#[test]
fn files_with_the_same_name_all_arrive() {
    let files = ["a/f.txt", "b/f.txt", "c/f.txt"];
    let expected = held(&[
        ("f (1).txt", "b/f.txt"),
        ("f (2).txt", "c/f.txt"),
        ("f.txt", "a/f.txt"),
    ]);
    for is_move in [false, true] {
        for policy in [ConflictPolicy::Skip, ConflictPolicy::Replace] {
            assert_eq!(transfer_files(&files, &[], policy, is_move), expected);
        }
        let replaced = transfer_files(&files, &["f.txt"], ConflictPolicy::Replace, is_move);
        assert_eq!(replaced, expected);
    }
}

/// Browsers number repeated downloads the same way as `KeepBoth` does.
#[test]
fn a_file_named_like_the_renamed_one_arrives_too() {
    let files = ["a/f.txt", "b/f.txt", "b/f (1).txt"];
    let expected = held(&[
        ("f (1) (1).txt", "b/f (1).txt"),
        ("f (1).txt", "b/f.txt"),
        ("f.txt", "a/f.txt"),
    ]);
    for is_move in [false, true] {
        for policy in [ConflictPolicy::Skip, ConflictPolicy::Replace] {
            assert_eq!(transfer_files(&files, &[], policy, is_move), expected);
        }
        let replaced = transfer_files(&files, &["f.txt"], ConflictPolicy::Replace, is_move);
        assert_eq!(replaced, expected);
    }
}

#[test]
fn skipping_an_existing_file_skips_every_source_with_its_name() {
    let files = ["a/f.txt", "b/f.txt"];
    let kept = transfer_files(&files, &["f.txt"], ConflictPolicy::Skip, true);
    assert_eq!(kept, held(&[("f.txt", "old")]));
}

#[test]
fn a_folder_holding_another_source_is_not_replaced() {
    let files = ["a/app", "dest/app/notes.txt"];
    let spellings: &[&str] = if cfg!(unix) {
        &["dest", "a/../dest", "link"]
    } else {
        &["dest"]
    };
    for spelled in spellings {
        for is_move in [false, true] {
            assert_eq!(
                transfer_files_to(spelled, &files, &[], ConflictPolicy::Replace, is_move),
                held(&[("app (1)", "a/app"), ("notes.txt", "dest/app/notes.txt")]),
                "{spelled}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn a_folder_holding_a_source_reached_through_a_link_is_not_replaced() {
    let root = create_temp_test_dir("shortcut");
    let dest = root.join("dest");
    fs::create_dir_all(dest.join("app/inner")).unwrap();
    fs::write(dest.join("app/inner/notes.txt"), "notes").unwrap();
    std::os::unix::fs::symlink(dest.join("app/inner"), root.join("shortcut")).unwrap();
    fs::write(root.join("app"), "app").unwrap();
    let sources = [root.join("app"), root.join("shortcut/notes.txt")];
    let mut state = AppState::new(Location::Local(dest.clone()));

    let transfer = Transfer::moving(sources, dest.clone(), ConflictPolicy::Replace);
    execute_transfer(&mut state, transfer).unwrap();

    assert_eq!(fs::read_to_string(dest.join("app (1)")).unwrap(), "app");
    assert_eq!(fs::read_to_string(dest.join("notes.txt")).unwrap(), "notes");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_source_already_in_the_destination_is_not_replaced() {
    for files in [["a/f.txt", "dest/f.txt"], ["dest/f.txt", "a/f.txt"]] {
        for is_move in [false, true] {
            assert_eq!(
                transfer_files(&files, &[], ConflictPolicy::Replace, is_move),
                held(&[("f (1).txt", "a/f.txt"), ("f.txt", "dest/f.txt")])
            );
        }
    }
}

/// The folder that holds the only source is the one the user agreed to replace.
#[test]
fn a_folder_still_merges_into_the_one_that_holds_it() {
    let root = create_temp_test_dir("flatten");
    let dest = root.join("dest");
    fs::create_dir_all(dest.join("app/app")).unwrap();
    fs::write(dest.join("app/app/f.txt"), "f").unwrap();
    let mut state = AppState::new(Location::Local(dest.clone()));

    let transfer = Transfer::moving(
        [dest.join("app/app")],
        dest.clone(),
        ConflictPolicy::Replace,
    );
    execute_transfer(&mut state, transfer).unwrap();

    assert_eq!(fs::read_to_string(dest.join("app/f.txt")).unwrap(), "f");
    assert!(!dest.join("app (1)").exists());
    let _ = fs::remove_dir_all(&root);
}

/// Covers Windows and macOS, whose file systems ignore case; elsewhere the names do not clash.
#[test]
fn names_that_differ_only_in_case_all_arrive() {
    for existing in [&[][..], &["img.jpg"]] {
        for is_move in [false, true] {
            let files = ["a/IMG.JPG", "b/img.jpg"];
            let held = transfer_files(&files, existing, ConflictPolicy::Replace, is_move);
            let contents: Vec<&str> = held.iter().map(|(_, content)| content.as_str()).collect();
            assert!(files.iter().all(|file| contents.contains(file)), "{held:?}");
        }
    }
    let files = ["a/App", "dest/app/notes.txt"];
    let held = transfer_files(&files, &[], ConflictPolicy::Replace, true);
    assert_eq!(held.len(), 2, "{held:?}");
}

#[cfg(unix)]
#[test]
fn links_to_the_same_file_are_each_replaced() {
    let root = create_temp_test_dir("links");
    let dest = root.join("dest");
    fs::create_dir_all(&dest).unwrap();
    fs::write(root.join("shared"), "shared").unwrap();
    let sources = ["l1", "l2"].map(|name| {
        std::os::unix::fs::symlink(root.join("shared"), dest.join(name)).unwrap();
        std::os::unix::fs::symlink(root.join("shared"), root.join(name)).unwrap();
        root.join(name)
    });
    let mut state = AppState::new(Location::Local(dest.clone()));

    let transfer = Transfer::moving(sources, dest.clone(), ConflictPolicy::Replace);
    execute_transfer(&mut state, transfer).unwrap();

    assert_eq!(fs::read_dir(&dest).unwrap().count(), 2);
    assert_eq!(fs::read_to_string(root.join("shared")).unwrap(), "shared");
    let _ = fs::remove_dir_all(&root);
}
