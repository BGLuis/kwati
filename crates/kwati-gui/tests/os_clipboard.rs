//! Files exchanged with other applications through the OS clipboard (#132). GPUI's test platform
//! keeps the clipboard in memory, so writing to it here stands for another application copying.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gpui::file_clipboard::{decode_drop_effect, encode_drop_effect, encode_drop_files};
use gpui::{
    point, px, size, AppContext as _, ClipboardItem, Entity, Modifiers, MouseButton,
    TestAppContext, VisualTestContext,
};
use kwati_core::{ConflictPolicy, Location, VolumeKind};
use kwati_gui::actions::operations::{
    can_paste, clear_clipboard, cut_location_set, read_clipboard, start_transfer, write_clipboard,
    Transfer,
};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::{register_text_input_keybindings, TextInput};
use kwati_gui::state::{AppState, NetworkMountStatus};
use kwati_gui::views::{ContextMenuAction, ContextMenuEntry, MainView};

/// Kwatí's side of the clipboard is one per process, so these tests must not overlap.
fn clipboard() -> MutexGuard<'static, ()> {
    static CLIPBOARD_IN_USE: Mutex<()> = Mutex::new(());
    let guard = CLIPBOARD_IN_USE.lock().unwrap_or_else(|e| e.into_inner());
    clear_clipboard();
    guard
}

fn fixture(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("kwati_test_oscb_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("here")).unwrap();
    fs::create_dir_all(root.join("elsewhere")).unwrap();
    fs::write(root.join("here/notes.txt"), "notes").unwrap();
    fs::write(root.join("elsewhere/photo.png"), "photo").unwrap();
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
    cx.simulate_resize(size(px(1024.), px(720.)));
    cx.run_until_parked();
    (main, cx)
}

fn press(cx: &mut VisualTestContext, keys: &str) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

fn status(main: &Entity<MainView>, cx: &mut VisualTestContext) -> String {
    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        state.status_message.clone().unwrap_or_default()
    })
}

fn paste_enabled(main: &Entity<MainView>, cx: &mut VisualTestContext) -> bool {
    main.read_with(cx, |main, cx| {
        let menu = main.context_menu.read(cx);
        let paste = menu.entries().iter().find_map(|entry| match entry {
            ContextMenuEntry::Item {
                action: ContextMenuAction::Paste,
                enabled,
                ..
            } => Some(*enabled),
            _ => None,
        });
        paste.expect("the menu has no Paste item")
    })
}

fn move_into(main: &Entity<MainView>, cx: &mut VisualTestContext, file: PathBuf, dir: PathBuf) {
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            start_transfer(
                state,
                Transfer::moving(vec![file], dir, ConflictPolicy::Skip),
            );
        })
    });
    cx.run_until_parked();
}

fn remote(path: &str) -> Location {
    Location::Remote {
        profile_id: "srv".into(),
        path: PathBuf::from(path),
    }
}

#[gpui::test]
fn copy_and_cut_offer_the_files_to_other_applications(cx: &mut TestAppContext) {
    let root = fixture("offer");
    let _clipboard = clipboard();
    let (_main, cx) = open_window(cx, &root.join("here"));
    let notes = root.join("here/notes.txt");

    press(cx, "ctrl-a ctrl-c");
    let copied = cx.read_from_clipboard().unwrap();
    assert_eq!(copied.external_paths(), Some([notes.clone()].as_slice()));
    assert!(!copied.is_cut());

    press(cx, "ctrl-x");
    let cut = cx.read_from_clipboard().unwrap();
    assert_eq!(cut.external_paths(), Some([notes].as_slice()));
    assert!(cut.is_cut());
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn files_copied_in_another_application_are_copied(cx: &mut TestAppContext) {
    let root = fixture("copied");
    let _clipboard = clipboard();
    let (_main, cx) = open_window(cx, &root.join("here"));
    let photo = root.join("elsewhere/photo.png");

    // Kwatí's own older copy must not win over the newer one.
    press(cx, "ctrl-a ctrl-c");
    cx.write_to_clipboard(ClipboardItem::new_external_paths([photo.clone()], false));
    press(cx, "ctrl-v");

    assert_eq!(
        fs::read_to_string(root.join("here/photo.png")).unwrap(),
        "photo"
    );
    assert!(photo.exists());
    assert_eq!(fs::read_dir(root.join("here")).unwrap().count(), 2);
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn files_cut_in_another_application_are_moved_once(cx: &mut TestAppContext) {
    let root = fixture("cut");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root.join("here"));
    let photo = root.join("elsewhere/photo.png");

    cx.write_to_clipboard(ClipboardItem::new_external_paths([photo.clone()], true));
    press(cx, "ctrl-v");

    assert!(root.join("here/photo.png").exists());
    assert!(!photo.exists());
    assert_eq!(
        cx.read_from_clipboard(),
        Some(ClipboardItem::empty()),
        "the other application must not offer files that are gone"
    );
    press(cx, "ctrl-v");
    assert_eq!(status(&main, cx), "Nada para colar");
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_paste_that_finds_the_cut_replaced_stops_dimming_it(cx: &mut TestAppContext) {
    let root = fixture("replaced");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root.join("here"));
    let list = main.read_with(cx, |main, _| main.list.clone());
    // The row fades to its new look, and each of its frames asks for the next until it is there.
    let frames =
        |cx: &mut VisualTestContext| list.read_with(cx, |list, _| list.animation_frame_requests());
    let settle = |cx: &mut VisualTestContext| {
        std::thread::sleep(kwati_gui::motion::SETTLE);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    };

    press(cx, "ctrl-a ctrl-x");
    settle(cx);
    cx.write_to_clipboard(ClipboardItem::new_string("text".into()));
    let dimmed = frames(cx);
    press(cx, "f12");
    assert_eq!(frames(cx), dimmed, "the listing was not settled");

    press(cx, "ctrl-v");
    assert_eq!(status(&main, cx), "Nada para colar");
    assert_eq!(cut_location_set(), None);
    assert!(frames(cx) > dimmed, "the row stays dimmed");
    let _ = fs::remove_dir_all(&root);
}

/// On Wayland a clear made without focus does nothing, which writing the cut again stands for.
#[gpui::test]
fn a_cut_moved_without_focus_is_cleared_when_focus_returns(cx: &mut TestAppContext) {
    let root = fixture("unfocused");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root.join("here"));
    let photo = root.join("elsewhere/photo.png");
    let cut = ClipboardItem::new_external_paths([photo.clone()], true);
    cx.deactivate_window();
    cx.write_to_clipboard(cut.clone());
    move_into(&main, cx, photo, root.join("here"));
    assert!(root.join("here/photo.png").exists());
    cx.write_to_clipboard(cut);

    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    assert_eq!(cx.read_from_clipboard(), Some(ClipboardItem::empty()));
    let _ = fs::remove_dir_all(&root);
}

/// Replacing a file with itself and then removing the source would delete the only copy.
#[gpui::test]
fn a_cut_leaves_files_already_in_the_folder_alone(cx: &mut TestAppContext) {
    let root = fixture("mixed");
    let _clipboard = clipboard();
    let here = root.join("here");
    fs::write(here.join("photo.png"), "old photo").unwrap();
    let (main, cx) = open_window(cx, &here);
    let cut = [root.join("elsewhere/photo.png"), here.join("notes.txt")];

    cx.write_to_clipboard(ClipboardItem::new_external_paths(cut, true));
    press(cx, "ctrl-v");
    main.update(cx, |main, cx| {
        main.dialogs.update(cx, |dialogs, cx| {
            dialogs.resolve_conflict(ConflictPolicy::Replace, cx)
        })
    });
    cx.run_until_parked();

    let read = |name| fs::read_to_string(here.join(name)).unwrap();
    assert_eq!(read("notes.txt"), "notes");
    assert_eq!(read("photo.png"), "photo");
    assert!(!root.join("elsewhere/photo.png").exists());
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[gpui::test]
fn a_cut_pasted_through_a_symlink_to_its_own_folder_changes_nothing(cx: &mut TestAppContext) {
    let root = fixture("symlink");
    let _clipboard = clipboard();
    let alias = root.join("alias");
    std::os::unix::fs::symlink(root.join("elsewhere"), &alias).unwrap();
    let (main, cx) = open_window(cx, &alias);
    let photo = root.join("elsewhere/photo.png");

    cx.write_to_clipboard(ClipboardItem::new_external_paths([photo.clone()], true));
    press(cx, "ctrl-v");

    assert_eq!(status(&main, cx), "Os itens já estão nesta pasta");
    assert!(photo.exists());
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_folder_copied_elsewhere_is_not_pasted_into_itself(cx: &mut TestAppContext) {
    let root = fixture("into_itself");
    let _clipboard = clipboard();
    let folder = root.join("elsewhere");
    let (main, cx) = open_window(cx, &folder);

    cx.write_to_clipboard(ClipboardItem::new_external_paths([folder.clone()], false));
    press(cx, "ctrl-v");

    assert!(status(&main, cx).contains("a folder cannot go into itself"));
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    let _ = fs::remove_dir_all(&root);
}

fn type_address(main: &Entity<MainView>, cx: &mut VisualTestContext, typed: &Path) {
    main.update_in(cx, |main, window, cx| {
        main.header.update(cx, |header, cx| {
            header.focus_address(window, cx);
            let typed = typed.to_string_lossy().into_owned();
            header
                .address_input
                .update(cx, |input, cx| input.set_text(typed, cx));
            header.commit_address(window, cx);
        })
    });
}

fn location(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Location {
    main.read_with(cx, |main, cx| {
        main.app_state.read(cx).current_location.clone()
    })
}

fn network_status(main: &Entity<MainView>, cx: &mut VisualTestContext) -> NetworkMountStatus {
    main.read_with(cx, |main, cx| main.app_state.read(cx).network_status)
}

fn names(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Vec<String> {
    main.read_with(cx, |main, cx| {
        let entries = &main.app_state.read(cx).entries;
        entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    })
}

fn address_has_focus(main: &Entity<MainView>, cx: &mut VisualTestContext) -> bool {
    main.update_in(cx, |main, window, cx| {
        let input = main.header.read(cx).address_input.read(cx);
        input.focus_handle.is_focused(window)
    })
}

/// Keeps everything asked about `silent` unanswered until the returned sender is dropped.
fn silence(main: &Entity<MainView>, cx: &mut VisualTestContext, silent: &Path) -> mpsc::Sender<()> {
    let (release, gate) = mpsc::channel::<()>();
    let (gate, silent) = (Mutex::new(gate), silent.to_path_buf());
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.set_volume_query_for_test(Arc::new(move |path| {
                if path == silent {
                    let _ = gate.lock().unwrap().recv();
                }
                VolumeKind::Local
            }));
            state.never_watch_for_test();
        })
    });
    release
}

fn wait_until(
    cx: &mut VisualTestContext,
    what: &str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "{what} never came");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[gpui::test]
fn a_missing_typed_folder_is_reported_without_leaving_the_listing(cx: &mut TestAppContext) {
    let root = fixture("typed_missing");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root.join("here"));
    for typed in [root.join("missing"), root.join("elsewhere/photo.png")] {
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, _| state.clear_status())
        });
        type_address(&main, cx, &typed);
        assert_eq!(status(&main, cx), "", "the disk was asked in the UI thread");

        cx.run_until_parked();
        let report = format!("Pasta não encontrada: {}", typed.display());
        assert_eq!(status(&main, cx), report);
        assert!(address_has_focus(&main, cx));
        assert_eq!(location(&main, cx), Location::Local(root.join("here")));
        assert_eq!(names(&main, cx), ["notes.txt"]);
    }
    let _ = fs::remove_dir_all(&root);
}

/// The first listing is abandoned for the typed folder, and nothing else would read it again.
#[gpui::test]
fn a_missing_typed_folder_does_not_lose_a_reload_still_running(cx: &mut TestAppContext) {
    let root = fixture("typed_during_reload");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root.join("here"));
    fs::write(root.join("here/new.txt"), "new").unwrap();
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.never_watch_for_test();
            state.reload_entries();
        })
    });
    type_address(&main, cx, &root.join("missing"));
    cx.run_until_parked();

    assert_eq!(names(&main, cx), ["new.txt", "notes.txt"]);
    assert!(status(&main, cx).starts_with("Pasta não encontrada"));
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_typed_folder_that_answers_late_does_not_replace_the_one_opened_since(cx: &mut TestAppContext) {
    let root = fixture("typed_late");
    fs::create_dir(root.join("slow")).unwrap();
    let _clipboard = clipboard();
    for name in ["slow", "missing"] {
        let typed = root.join(name);
        let (main, cx) = open_window(cx, &root.join("here"));
        let release = silence(&main, cx, &typed);
        type_address(&main, cx, &typed);
        cx.run_until_parked();

        let elsewhere = Location::Local(root.join("elsewhere"));
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                state.navigate_to(elsewhere.clone());
                cx.notify();
            })
        });
        wait_until(cx, "the other folder", |cx| {
            location(&main, cx) == elsewhere
        });

        drop(release);
        for _ in 0..20 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(location(&main, cx), elsewhere, "{name}");
        assert_eq!(status(&main, cx), "", "{name}");
    }
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_typed_folder_opens_once_its_disk_answers(cx: &mut TestAppContext) {
    let root = fixture("typed_slow");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root.join("here"));
    let typed = root.join("elsewhere");
    let release = silence(&main, cx, &typed);
    type_address(&main, cx, &typed);
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    assert_eq!(network_status(&main, cx), NetworkMountStatus::Connecting);

    // Neither a refresh nor a change in the open folder gives up on the typed one.
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.reload_entries();
            state.reload_entries_from_background();
        })
    });
    cx.run_until_parked();
    assert!(address_has_focus(&main, cx));
    assert_eq!(location(&main, cx), Location::Local(root.join("here")));

    drop(release);
    wait_until(cx, "the typed folder", |cx| {
        location(&main, cx) == Location::Local(typed.clone())
    });
    assert!(!address_has_focus(&main, cx));
    assert_eq!(network_status(&main, cx), NetworkMountStatus::Disconnected);
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_late_answer_does_not_disturb_the_next_path_being_typed(cx: &mut TestAppContext) {
    let root = fixture("typed_again");
    let _clipboard = clipboard();
    for name in ["elsewhere", "missing"] {
        let (main, cx) = open_window(cx, &root.join("here"));
        let typed = root.join(name);
        let release = silence(&main, cx, &typed);
        type_address(&main, cx, &typed);
        cx.run_until_parked();
        cx.simulate_input("x");

        drop(release);
        for _ in 0..20 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(2));
        }
        cx.simulate_input("y");
        let address = main.read_with(cx, |main, cx| {
            let header = main.header.read(cx);
            header.address_input.read(cx).text().to_string()
        });
        assert_eq!(address, format!("{}xy", typed.display()));
        assert!(address_has_focus(&main, cx), "{name}");
        assert_eq!(location(&main, cx), Location::Local(root.join("here")));
        assert_eq!(status(&main, cx), "", "{name}");
    }
    let _ = fs::remove_dir_all(&root);
}

fn open(main: &Entity<MainView>, cx: &mut VisualTestContext, folder: &Path) {
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.navigate_to(folder.to_path_buf().into());
            cx.notify();
        })
    });
    cx.run_until_parked();
}

fn click_on(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector);
    let center = bounds.expect("nothing to click on").center();
    cx.simulate_click(center, Modifiers::default());
    cx.run_until_parked();
}

/// Clicks on `button` in `here`, opened after `elsewhere` and before `here/next`, while a typed
/// folder does not answer. The header writes the address again as it navigates, which is not the
/// user typing another path.
fn assert_first_click_leads_to(cx: &mut TestAppContext, button: &'static str, opened: &str) {
    let root = fixture(button);
    let here = root.join("here");
    for dir in ["slow", "here/next"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    let _clipboard = clipboard();
    for is_bar_focused in [true, false] {
        let (main, cx) = open_window(cx, &root.join("elsewhere"));
        open(&main, cx, &here);
        open(&main, cx, &here.join("next"));
        press(cx, "alt-left");
        assert_eq!(location(&main, cx), Location::Local(here.clone()));

        let _release = silence(&main, cx, &root.join("slow"));
        type_address(&main, cx, &root.join("slow"));
        if !is_bar_focused {
            main.update_in(cx, |main, window, cx| {
                main.list.read(cx).focus_handle.focus(window)
            });
        }
        cx.run_until_parked();
        click_on(cx, button);
        wait_until(cx, "the folder of the button", |cx| {
            location(&main, cx) == Location::Local(root.join(opened))
        });
        assert_eq!(status(&main, cx), "");
    }
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn up_leaves_a_typed_folder_that_does_not_answer(cx: &mut TestAppContext) {
    assert_first_click_leads_to(cx, "header-up", "");
}

#[gpui::test]
fn back_leaves_a_typed_folder_that_does_not_answer(cx: &mut TestAppContext) {
    assert_first_click_leads_to(cx, "header-back", "elsewhere");
}

#[gpui::test]
fn forward_leaves_a_typed_folder_that_does_not_answer(cx: &mut TestAppContext) {
    assert_first_click_leads_to(cx, "header-forward", "here/next");
}

/// The folder under the trash is not navigated to, so nothing takes the place of the typed one.
#[gpui::test]
fn leaving_the_trash_gives_up_on_a_typed_folder_that_does_not_answer(cx: &mut TestAppContext) {
    let root = fixture("typed_in_trash");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root.join("here"));
    let typed = root.join("elsewhere");
    let release = silence(&main, cx, &typed);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.open_trash();
            cx.notify();
        })
    });
    cx.run_until_parked();
    type_address(&main, cx, &typed);
    cx.run_until_parked();

    click_on(cx, "header-back");
    drop(release);
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(2));
    }
    main.read_with(cx, |main, cx| {
        assert!(!main.app_state.read(cx).trash_active);
    });
    assert_eq!(location(&main, cx), Location::Local(root.join("here")));
    assert_eq!(names(&main, cx), ["notes.txt"]);
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_typed_folder_that_never_answers_is_given_up_on(cx: &mut TestAppContext) {
    let root = fixture("typed_silent");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root.join("here"));
    let typed = root.join("elsewhere");
    let _release = silence(&main, cx, &typed);

    type_address(&main, cx, &typed);
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    press(cx, "escape");
    assert_eq!(network_status(&main, cx), NetworkMountStatus::Disconnected);

    type_address(&main, cx, &typed);
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    assert_eq!(network_status(&main, cx), NetworkMountStatus::TimedOut);
    assert!(status(&main, cx).starts_with("Cannot open"));
    assert_eq!(location(&main, cx), Location::Local(root.join("here")));
    assert_eq!(names(&main, cx), ["notes.txt"]);
    let _ = fs::remove_dir_all(&root);
}

/// A relative path means nothing to the application that pastes it.
#[gpui::test]
fn a_relative_folder_typed_in_the_address_bar_becomes_absolute(cx: &mut TestAppContext) {
    let root = fixture("relative");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root);

    main.update_in(cx, |main, window, cx| {
        main.header.update(cx, |header, cx| {
            header
                .address_input
                .update(cx, |input, cx| input.set_text("tests", cx));
            header.commit_address(window, cx);
        })
    });
    cx.run_until_parked();

    main.read_with(cx, |main, cx| {
        let expected = std::env::current_dir().unwrap().join("tests");
        let location = &main.app_state.read(cx).current_location;
        assert_eq!(*location, Location::Local(expected));
    });
    let _ = fs::remove_dir_all(&root);
}

/// `link/..` is the folder above the link's target. Applications that resolve `..` as text would
/// take it for the folder that holds the link, and paste other files.
#[cfg(unix)]
#[gpui::test]
fn a_typed_folder_above_a_link_is_resolved(cx: &mut TestAppContext) {
    let root = fixture("above_link").canonicalize().unwrap();
    let _clipboard = clipboard();
    std::os::unix::fs::symlink(root.join("elsewhere"), root.join("here/link")).unwrap();
    let (main, cx) = open_window(cx, &root.join("here"));
    let mut go_to = |typed: PathBuf| {
        main.update_in(cx, |main, window, cx| {
            main.header.update(cx, |header, cx| {
                let typed = typed.to_string_lossy().into_owned();
                header
                    .address_input
                    .update(cx, |input, cx| input.set_text(typed, cx));
                header.commit_address(window, cx);
            })
        });
        cx.run_until_parked();
        main.read_with(cx, |main, cx| {
            main.app_state.read(cx).current_location.clone()
        })
    };

    let link = root.join("here/link");
    assert_eq!(go_to(link.join("..")), Location::Local(root.clone()));
    assert_eq!(go_to(link.clone()), Location::Local(link));
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn text_copied_after_a_cut_replaces_it(cx: &mut TestAppContext) {
    let root = fixture("text");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root.join("here"));

    press(cx, "ctrl-a ctrl-x");
    assert!(cut_location_set().is_some());
    cx.write_to_clipboard(ClipboardItem::new_string("a sentence".into()));
    press(cx, "ctrl-v");

    assert_eq!(status(&main, cx), "Nada para colar");
    assert!(
        cut_location_set().is_none(),
        "the rows must stop looking cut"
    );
    assert!(root.join("here/notes.txt").exists());
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn moving_other_files_keeps_the_cut(cx: &mut TestAppContext) {
    let root = fixture("other_move");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root.join("here"));
    press(cx, "ctrl-a ctrl-x");

    move_into(&main, cx, root.join("elsewhere/photo.png"), root.clone());

    assert!(root.join("photo.png").exists());
    assert!(cut_location_set().is_some());
    assert!(cx.read_from_clipboard().unwrap().is_cut());
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn remote_entries_never_reach_other_applications_as_files(cx: &mut TestAppContext) {
    let _clipboard = clipboard();
    let sources = vec![remote("/srv/a.txt"), remote("/srv/b.txt")];
    for is_cut in [false, true] {
        // Files another application copied earlier must not be pasted instead of the remote ones.
        cx.write_to_clipboard(ClipboardItem::new_external_paths(
            [PathBuf::from("/tmp/old")],
            false,
        ));
        cx.update(|cx| write_clipboard(sources.clone(), is_cut, cx));

        let item = cx.read_from_clipboard().unwrap();
        assert_eq!(item.external_paths(), None);
        assert_eq!(item.text().as_deref(), Some("/srv/a.txt\n/srv/b.txt"));

        cx.update(|cx| {
            assert!(can_paste(cx));
            let pasted = read_clipboard(cx).unwrap();
            assert_eq!(pasted.sources, sources);
            assert_eq!(pasted.is_cut, is_cut);
        });
    }

    cx.write_to_clipboard(ClipboardItem::new_string("newer".into()));
    cx.update(|cx| assert_eq!(read_clipboard(cx), None));
}

/// Pasted in a terminal, a line break in a file name would run the rest of the name.
#[gpui::test]
fn control_characters_in_names_never_reach_other_applications_as_text(cx: &mut TestAppContext) {
    let _clipboard = clipboard();
    let path = "/srv/a\nrun\r\u{1b}[201~.txt";
    let text = "/srv/a\u{FFFD}run\u{FFFD}\u{FFFD}[201~.txt";
    for source in [remote(path), Location::Local(path.into())] {
        cx.update(|cx| write_clipboard(vec![source.clone()], false, cx));

        let item = cx.read_from_clipboard().unwrap();
        assert_eq!(item.text().as_deref(), Some(text));
        let pasted = cx.update(|cx| read_clipboard(cx)).unwrap();
        assert_eq!(pasted.sources, [source]);
    }
}

#[gpui::test]
fn menu_paste_follows_the_os_clipboard(cx: &mut TestAppContext) {
    let root = fixture("menu");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root.join("here"));
    let empty_space = point(px(500.), px(400.));
    let open_menu = |cx: &mut VisualTestContext| {
        cx.simulate_mouse_down(empty_space, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(empty_space, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        let enabled = paste_enabled(&main, cx);
        press(cx, "escape");
        enabled
    };

    cx.write_to_clipboard(ClipboardItem::new_string("text".into()));
    assert!(!open_menu(cx));
    let photo = root.join("elsewhere/photo.png");
    cx.write_to_clipboard(ClipboardItem::new_external_paths([photo], false));
    assert!(open_menu(cx));
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn pasting_files_into_a_text_field_inserts_their_paths(cx: &mut TestAppContext) {
    cx.update(register_text_input_keybindings);
    let (input, cx) = cx.add_window_view(|_, cx| TextInput::new(cx));
    input.update_in(cx, |input, window, _| input.focus_handle.focus(window));
    cx.write_to_clipboard(ClipboardItem::new_external_paths(
        [PathBuf::from("/home/ana/notes.txt")],
        false,
    ));

    press(cx, "ctrl-v");

    input.read_with(cx, |input, _| {
        assert_eq!(input.text(), "/home/ana/notes.txt")
    });
}

#[cfg(unix)]
mod uri_encodings {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::PathBuf;

    use gpui::file_clipboard::*;

    fn awkward_paths() -> Vec<PathBuf> {
        vec![
            PathBuf::from("/tmp/with space.txt"),
            PathBuf::from("/tmp/férias 100%/#1?.txt"),
            PathBuf::from("/tmp/two\nlines\r.txt"),
            PathBuf::from(OsStr::from_bytes(b"/tmp/not-utf8-\xff")),
        ]
    }

    #[test]
    fn uri_list_keeps_every_file_name() {
        let encoded = encode_uri_list(&awkward_paths());
        assert!(encoded.starts_with("file:///tmp/with%20space.txt\r\n"));
        assert_eq!(decode_uri_list(encoded.as_bytes()), awkward_paths());
    }

    #[test]
    fn uri_list_skips_comments_and_remote_files() {
        let list =
            b"# comment\r\nsftp://host/a\r\nfile://otherhost/b\r\nfile:///c\r\nnot a uri\r\n";
        assert_eq!(decode_uri_list(list), [PathBuf::from("/c")]);
    }

    #[test]
    fn gnome_list_has_the_shape_nautilus_accepts() {
        let paths = [PathBuf::from("/a b"), PathBuf::from("/c")];
        assert_eq!(
            encode_gnome_copied_files(&paths, true),
            "cut\nfile:///a%20b\nfile:///c"
        );
        assert_eq!(
            encode_gnome_copied_files(&paths[1..], false),
            "copy\nfile:///c"
        );
    }

    #[test]
    fn gnome_list_round_trips_the_operation() {
        for is_cut in [false, true] {
            let encoded = encode_gnome_copied_files(&awkward_paths(), is_cut);
            assert_eq!(
                decode_gnome_copied_files(encoded.as_bytes()),
                Some((awkward_paths(), is_cut))
            );
        }
        assert_eq!(decode_gnome_copied_files(b"link\nfile:///c"), None);
    }

    #[test]
    fn kde_marks_a_cut_with_one() {
        assert_eq!(encode_kde_cut_selection(true), "1");
        assert_eq!(encode_kde_cut_selection(false), "0");
        assert!(decode_kde_cut_selection(b"1"));
        assert!(!decode_kde_cut_selection(b"0"));
        assert!(!decode_kde_cut_selection(b""));
    }
}

/// Layout from <https://learn.microsoft.com/en-us/windows/win32/shell/clipboard#cf_hdrop>.
#[test]
fn drop_files_hold_double_null_terminated_wide_names() {
    let names = ["C:\\a", "D:\\é"].map(|name| name.encode_utf16().collect());
    let bytes = encode_drop_files(names);

    let field = |index: usize| {
        let bytes = bytes[index * 4..][..4].try_into().unwrap();
        u32::from_le_bytes(bytes)
    };
    assert_eq!(field(0), 20, "pFiles is the offset of the names");
    assert_eq!(field(4), 1, "fWide marks UTF-16 names");
    let wide: Vec<u16> = bytes[20..]
        .chunks(2)
        .map(|unit| u16::from_le_bytes(unit.try_into().unwrap()))
        .collect();
    assert_eq!(String::from_utf16(&wide).unwrap(), "C:\\a\0D:\\é\0\0");
}

#[test]
fn drop_effect_tells_a_cut_from_a_copy() {
    const COPY_OR_LINK: u32 = 5;
    assert!(decode_drop_effect(&encode_drop_effect(true)));
    assert!(!decode_drop_effect(&encode_drop_effect(false)));
    assert!(!decode_drop_effect(&COPY_OR_LINK.to_le_bytes()));
    assert!(!decode_drop_effect(&[2]), "truncated data is not a cut");
}
