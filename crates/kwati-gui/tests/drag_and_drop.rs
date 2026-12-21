use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    point, px, size, AppContext, ExternalPaths, FileDropEvent, Modifiers, MouseButton, Point,
    TestAppContext,
};
use kwati_core::{Location, PlaceEntry, Settings, ViewMode};
use kwati_gui::state::AppState;
use kwati_gui::views::drag_drop::{
    is_copy_modifier_for_os, mount_point_for, mount_point_for_lexical,
    resolve_drop_operation_for_drag, resolve_drop_operation_for_os, validate_external_drop,
    validate_external_drop_fast, validate_internal_drop, validate_internal_drop_fast,
    DropOperation, DropRejection,
};
use kwati_gui::views::list_view::{DragEntries, DraggedEntry};
use kwati_gui::views::sidebar_view::SidebarVolume;
use kwati_gui::views::{DialogKind, MainView};
use kwati_gui::IconName;

static COUNTER: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "kwati_gui_dnd_{label}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_modifier() -> Modifiers {
    if cfg!(target_os = "macos") {
        Modifiers::alt()
    } else {
        Modifiers::control()
    }
}

fn list_row_center(
    main: &gpui::Entity<MainView>,
    cx: &mut gpui::VisualTestContext,
    name: &str,
) -> Point<gpui::Pixels> {
    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        let ix = state
            .entries
            .iter()
            .position(|e| e.display_name() == name)
            .unwrap_or_else(|| panic!("entry '{name}' not found"));
        let list = main.list.read(cx);
        let scroll = list.scroll_handle.0.borrow();
        let bounds = scroll.base_handle.bounds();
        let offset = scroll.base_handle.offset();
        if state.view_mode == ViewMode::Grid {
            let cols = list.grid_columns().max(1);
            let row = ix / cols;
            let col = ix % cols;
            let x = bounds.left()
                + kwati_gui::views::list_view::GRID_PAD_X
                + (kwati_gui::views::list_view::GRID_TILE_WIDTH
                    + kwati_gui::views::list_view::GRID_GAP)
                    * (col as f32)
                + kwati_gui::views::list_view::GRID_TILE_WIDTH / 2.0;
            let y = bounds.top()
                + kwati_gui::views::list_view::GRID_ROW_HEIGHT * (row as f32)
                + kwati_gui::views::list_view::GRID_GAP / 2.0
                + kwati_gui::views::list_view::GRID_TILE_HEIGHT / 2.0
                + offset.y;
            point(x, y)
        } else {
            let row_h = list.row_height;
            point(
                bounds.left() + px(80.),
                bounds.top() + row_h * (ix as f32) + row_h / 2.0 + offset.y,
            )
        }
    })
}

fn pointer_drag_with_modifiers(
    cx: &mut gpui::VisualTestContext,
    from: Point<gpui::Pixels>,
    to: Point<gpui::Pixels>,
    drop_modifiers: Modifiers,
) {
    cx.simulate_mouse_move(from, None, Modifiers::none());
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(from.x + px(8.), from.y),
        MouseButton::Left,
        drop_modifiers,
    );
    cx.simulate_mouse_move(to, MouseButton::Left, drop_modifiers);
    cx.simulate_mouse_up(to, MouseButton::Left, drop_modifiers);
    cx.run_until_parked();
}

#[test]
fn same_volume_moves_and_cross_volume_copies() {
    let dir = temp_dir("policy_volumes");
    let disk_a = dir.join("disk_a");
    let disk_b = dir.join("disk_b");
    let sub_a = disk_a.join("sub");
    std::fs::create_dir_all(&sub_a).unwrap();
    std::fs::create_dir_all(&disk_b).unwrap();
    let file_a = disk_a.join("file.txt");
    std::fs::write(&file_a, "x").unwrap();

    let mounts = vec![dir.clone(), disk_a.clone(), disk_b.clone()];
    assert_eq!(
        mount_point_for(&file_a, &mounts),
        disk_a.canonicalize().unwrap()
    );
    assert_eq!(
        mount_point_for(&disk_b, &mounts),
        disk_b.canonicalize().unwrap()
    );

    let sources = vec![Location::Local(file_a.clone())];
    assert_eq!(
        resolve_drop_operation_for_os(
            &sources,
            &Location::Local(sub_a.clone()),
            Modifiers::none(),
            false,
            &mounts
        ),
        DropOperation::Move
    );
    assert_eq!(
        resolve_drop_operation_for_os(
            &sources,
            &Location::Local(disk_b.clone()),
            Modifiers::none(),
            false,
            &mounts
        ),
        DropOperation::Copy
    );

    // Remote <-> Local and Remote(A) <-> Remote(B) default to Copy; same Remote profile defaults to Move.
    let remote_a_file = Location::Remote {
        profile_id: "srv-a".into(),
        path: PathBuf::from("/docs/a.txt"),
    };
    let remote_a_dir = Location::Remote {
        profile_id: "srv-a".into(),
        path: PathBuf::from("/archive"),
    };
    let remote_b_dir = Location::Remote {
        profile_id: "srv-b".into(),
        path: PathBuf::from("/archive"),
    };
    assert_eq!(
        resolve_drop_operation_for_os(
            std::slice::from_ref(&remote_a_file),
            &remote_a_dir,
            Modifiers::none(),
            false,
            &mounts
        ),
        DropOperation::Move
    );
    assert_eq!(
        resolve_drop_operation_for_os(
            std::slice::from_ref(&remote_a_file),
            &remote_b_dir,
            Modifiers::none(),
            false,
            &mounts
        ),
        DropOperation::Copy
    );
    assert_eq!(
        resolve_drop_operation_for_os(
            &[remote_a_file],
            &Location::Local(disk_a.clone()),
            Modifiers::none(),
            false,
            &mounts
        ),
        DropOperation::Copy
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn copy_modifier_respects_os_conventions() {
    assert!(is_copy_modifier_for_os(Modifiers::control(), false));
    assert!(!is_copy_modifier_for_os(Modifiers::alt(), false));
    assert!(is_copy_modifier_for_os(Modifiers::alt(), true));
    assert!(!is_copy_modifier_for_os(Modifiers::control(), true));

    let dir = temp_dir("policy_modifiers");
    let sub = dir.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let src = vec![Location::Local(dir.join("a.txt"))];
    let mounts = vec![dir.clone()];

    assert_eq!(
        resolve_drop_operation_for_os(
            &src,
            &Location::Local(sub.clone()),
            Modifiers::control(),
            false,
            &mounts
        ),
        DropOperation::Copy
    );
    assert_eq!(
        resolve_drop_operation_for_os(&src, &Location::Local(sub), Modifiers::alt(), true, &mounts),
        DropOperation::Copy
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn validate_internal_and_external_drop_refuses_self_and_subfolders() {
    let dir = temp_dir("policy_self_sub");
    let parent = dir.join("parent");
    let child = parent.join("child");
    let grandchild = child.join("grandchild");
    let sibling = dir.join("sibling");
    std::fs::create_dir_all(&grandchild).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();

    let dragged_parent = DragEntries::from_items(vec![DraggedEntry {
        location: Location::Local(parent.clone()),
        is_dir: true,
        name: "parent".into(),
        icon: IconName::Folder,
    }]);

    for op in [DropOperation::Move, DropOperation::Copy] {
        assert_eq!(
            validate_internal_drop(&dragged_parent, &Location::Local(parent.clone()), op),
            Err(DropRejection::IntoSelfOrSubfolder)
        );
        assert_eq!(
            validate_internal_drop(&dragged_parent, &Location::Local(child.clone()), op),
            Err(DropRejection::IntoSelfOrSubfolder)
        );
        assert_eq!(
            validate_internal_drop(&dragged_parent, &Location::Local(grandchild.clone()), op),
            Err(DropRejection::IntoSelfOrSubfolder)
        );
        assert_eq!(
            validate_internal_drop(&dragged_parent, &Location::Local(sibling.clone()), op),
            Ok(())
        );
    }

    // Dropping into the same parent folder is refused for Move, allowed for Copy.
    assert_eq!(
        validate_internal_drop(
            &dragged_parent,
            &Location::Local(dir.clone()),
            DropOperation::Move
        ),
        Err(DropRejection::AlreadyInFolder)
    );
    assert_eq!(
        validate_internal_drop(
            &dragged_parent,
            &Location::Local(dir.clone()),
            DropOperation::Copy
        ),
        Ok(())
    );

    // External folder drops also refuse self and subfolders.
    assert_eq!(
        validate_external_drop(
            std::slice::from_ref(&parent),
            &Location::Local(parent.clone())
        ),
        Err(DropRejection::IntoSelfOrSubfolder)
    );
    assert_eq!(
        validate_external_drop(std::slice::from_ref(&parent), &Location::Local(grandchild)),
        Err(DropRejection::IntoSelfOrSubfolder)
    );
    assert_eq!(
        validate_external_drop(&[parent], &Location::Local(sibling)),
        Ok(())
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn drag_two_selected_files_onto_folder_row_moves_on_same_volume(cx: &mut TestAppContext) {
    let dir = temp_dir("multi_move_row");
    let dest = dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");
    let keep = dir.join("keep.txt");
    std::fs::write(&a, "alpha").unwrap();
    std::fs::write(&b, "beta").unwrap();
    std::fs::write(&keep, "stay").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.set_volume_mounts_for_test(vec![dir.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.selection.clear();
            state.toggle_select_location(Location::Local(a.clone()));
            state.toggle_select_location(Location::Local(b.clone()));
            cx.notify();
        });
    });
    cx.run_until_parked();

    let from = list_row_center(&main, cx, "a.txt");
    let to = list_row_center(&main, cx, "dest");
    pointer_drag_with_modifiers(cx, from, to, Modifiers::none());

    assert_eq!(
        std::fs::read_to_string(dest.join("a.txt")).unwrap(),
        "alpha"
    );
    assert_eq!(std::fs::read_to_string(dest.join("b.txt")).unwrap(), "beta");
    assert!(!a.exists(), "a.txt must have moved out of workspace");
    assert!(!b.exists(), "b.txt must have moved out of workspace");
    assert!(keep.exists(), "unselected file must remain untouched");

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn drag_two_selected_files_with_copy_modifier_copies_on_same_volume(cx: &mut TestAppContext) {
    let dir = temp_dir("multi_copy_modifier");
    let dest = dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");
    std::fs::write(&a, "alpha").unwrap();
    std::fs::write(&b, "beta").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.set_volume_mounts_for_test(vec![dir.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.selection.clear();
            state.toggle_select_location(Location::Local(a.clone()));
            state.toggle_select_location(Location::Local(b.clone()));
            cx.notify();
        });
    });
    cx.run_until_parked();

    let from = list_row_center(&main, cx, "a.txt");
    let to = list_row_center(&main, cx, "dest");
    pointer_drag_with_modifiers(cx, from, to, copy_modifier());

    assert_eq!(
        std::fs::read_to_string(dest.join("a.txt")).unwrap(),
        "alpha"
    );
    assert_eq!(std::fs::read_to_string(dest.join("b.txt")).unwrap(), "beta");
    assert!(
        a.exists(),
        "original a.txt must stay when copy modifier is held"
    );
    assert!(
        b.exists(),
        "original b.txt must stay when copy modifier is held"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn drag_two_selected_files_onto_other_volume_sidebar_drive_copies(cx: &mut TestAppContext) {
    let dir = temp_dir("cross_volume_drive");
    let disk_a = dir.join("disk_a");
    let disk_b = dir.join("disk_b");
    std::fs::create_dir_all(&disk_a).unwrap();
    std::fs::create_dir_all(&disk_b).unwrap();
    let a = disk_a.join("a.txt");
    let b = disk_a.join("b.txt");
    std::fs::write(&a, "one").unwrap();
    std::fs::write(&b, "two").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let mut settings = Settings::default();
        settings.places = Some(vec![PlaceEntry::Trash]);
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(disk_a.clone()));
            s.settings = settings;
            s.set_volume_mounts_for_test(vec![disk_a.clone(), disk_b.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    main.update(cx, |main, cx| {
        main.sidebar.update(cx, |sidebar, cx| {
            sidebar.volumes = vec![SidebarVolume::new(
                "usb-1",
                "USB Drive",
                disk_b.clone(),
                10_000_000,
                5_000_000,
                true,
            )];
            cx.notify();
        });
        main.app_state.update(cx, |state, cx| {
            state.selection.clear();
            state.toggle_select_location(Location::Local(a.clone()));
            state.toggle_select_location(Location::Local(b.clone()));
            cx.notify();
        });
    });
    cx.run_until_parked();

    let from = list_row_center(&main, cx, "a.txt");
    let drive_pos = cx
        .debug_bounds("drive-row-0")
        .expect("drive-row-0 bounds")
        .center();
    pointer_drag_with_modifiers(cx, from, drive_pos, Modifiers::none());

    assert_eq!(
        std::fs::read_to_string(disk_b.join("a.txt")).unwrap(),
        "one"
    );
    assert_eq!(
        std::fs::read_to_string(disk_b.join("b.txt")).unwrap(),
        "two"
    );
    assert!(
        a.exists(),
        "cross-volume drag must copy, leaving source a.txt intact"
    );
    assert!(
        b.exists(),
        "cross-volume drag must copy, leaving source b.txt intact"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn drag_onto_place_on_other_volume_copies_and_same_volume_moves(cx: &mut TestAppContext) {
    let dir = temp_dir("cross_volume_place");
    let disk_a = dir.join("disk_a");
    let same_place = disk_a.join("same_place");
    let disk_b = dir.join("disk_b");
    std::fs::create_dir_all(&same_place).unwrap();
    std::fs::create_dir_all(&disk_b).unwrap();
    let f_move = disk_a.join("move_me.txt");
    let f_copy = disk_a.join("copy_me.txt");
    std::fs::write(&f_move, "mv").unwrap();
    std::fs::write(&f_copy, "cp").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let mut settings = Settings::default();
        settings.places = Some(vec![
            PlaceEntry::folder("SameDisk", same_place.clone()),
            PlaceEntry::folder("OtherDisk", disk_b.clone()),
            PlaceEntry::Trash,
        ]);
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(disk_a.clone()));
            s.settings = settings;
            s.set_volume_mounts_for_test(vec![disk_a.clone(), disk_b.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let same_pos = cx
        .debug_bounds("place-row-0")
        .expect("place-row-0 bounds")
        .center();
    let other_pos = cx
        .debug_bounds("place-row-1")
        .expect("place-row-1 bounds")
        .center();

    let move_from = list_row_center(&main, cx, "move_me.txt");
    pointer_drag_with_modifiers(cx, move_from, same_pos, Modifiers::none());
    assert!(same_place.join("move_me.txt").exists());
    assert!(!f_move.exists(), "same-volume drop on Place must move");

    let copy_from = list_row_center(&main, cx, "copy_me.txt");
    pointer_drag_with_modifiers(cx, copy_from, other_pos, Modifiers::none());
    assert!(disk_b.join("copy_me.txt").exists());
    assert!(f_copy.exists(), "cross-volume drop on Place must copy");

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn drop_folder_onto_itself_or_subfolder_is_refused_and_nothing_moves(cx: &mut TestAppContext) {
    let dir = temp_dir("refuse_self_and_sub");
    let workspace = dir.join("workspace");
    let parent = workspace.join("parent");
    let child = parent.join("child");
    std::fs::create_dir_all(&child).unwrap();
    let note = child.join("note.txt");
    std::fs::write(&note, "keep me").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let mut settings = Settings::default();
        settings.places = Some(vec![
            PlaceEntry::folder("ChildSubfolder", child.clone()),
            PlaceEntry::Trash,
        ]);
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(workspace.clone()));
            s.settings = settings;
            s.set_volume_mounts_for_test(vec![dir.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    // 1. Dragging `parent` onto itself in ListView is refused and does not bubble to list-drop-zone.
    let parent_pos = list_row_center(&main, cx, "parent");
    cx.simulate_mouse_move(parent_pos, None, Modifiers::none());
    cx.simulate_mouse_down(parent_pos, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(parent_pos.x + px(12.), parent_pos.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_up(
        point(parent_pos.x + px(12.), parent_pos.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();

    assert!(parent.exists());
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep me");
    assert!(!parent.join("parent").exists());
    let status = main.read_with(cx, |main, cx| {
        main.app_state.read(cx).status_message.clone()
    });
    assert_eq!(
        status.as_deref(),
        Some("Não é possível soltar uma pasta dentro dela mesma ou de uma subpasta")
    );

    // 2. Dragging `parent` onto its own subfolder pinned in Places is refused (even with copy modifier).
    let place_pos = cx
        .debug_bounds("place-row-0")
        .expect("place-row-0 bounds")
        .center();
    pointer_drag_with_modifiers(cx, parent_pos, place_pos, Modifiers::none());
    assert!(parent.exists());
    assert!(!child.join("parent").exists());

    pointer_drag_with_modifiers(cx, parent_pos, place_pos, copy_modifier());
    assert!(parent.exists());
    assert!(!child.join("parent").exists());
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep me");

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn drop_onto_empty_space_in_same_folder_is_noop_without_modifier(cx: &mut TestAppContext) {
    let dir = temp_dir("empty_space_noop");
    let doc = dir.join("doc.txt");
    std::fs::write(&doc, "hello").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.set_volume_mounts_for_test(vec![dir.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let from = list_row_center(&main, cx, "doc.txt");
    let empty_pos = {
        let bounds = cx
            .debug_bounds("list-drop-zone")
            .expect("list-drop-zone bounds");
        point(bounds.center().x, bounds.bottom() - px(40.))
    };
    pointer_drag_with_modifiers(cx, from, empty_pos, Modifiers::none());

    assert!(doc.exists());
    let dialog = main.read_with(cx, |main, cx| main.dialogs.read(cx).current_dialog.clone());
    assert_eq!(dialog, DialogKind::None);

    let _ = std::fs::remove_dir_all(&dir);
}

// The folder row ends 6 px before the sheet's edge: a drop on the row moves the file into it,
// and a drop beside the row goes to the folder on screen, where the file already is.
#[gpui::test]
fn a_drop_lands_on_the_row_under_the_pointer_or_beside_it(cx: &mut TestAppContext) {
    let dir = temp_dir("row_gutter_drop");
    let sub = dir.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(dir.join("doc.txt"), "hello").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.set_volume_mounts_for_test(vec![dir.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let list = cx.debug_bounds("list-drop-zone").unwrap();
    let row_y = list_row_center(&main, cx, "sub").y;
    for x in [list.left() + px(5.), list.right() - px(5.)] {
        let from = list_row_center(&main, cx, "doc.txt");
        pointer_drag_with_modifiers(cx, from, point(x, row_y), Modifiers::none());
        assert!(dir.join("doc.txt").exists(), "dropped at {x:?}");
        assert!(!sub.join("doc.txt").exists(), "dropped at {x:?}");
    }

    let from = list_row_center(&main, cx, "doc.txt");
    let on_row = point(list.right() - px(7.), row_y);
    pointer_drag_with_modifiers(cx, from, on_row, Modifiers::none());
    assert!(sub.join("doc.txt").exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn external_file_drop_copies_into_current_folder_and_refuses_self(cx: &mut TestAppContext) {
    let dir = temp_dir("external_drop");
    let workspace = dir.join("workspace");
    let sub = workspace.join("sub");
    let place_dir = dir.join("place_dir");
    let external_src = dir.join("outside");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&place_dir).unwrap();
    std::fs::create_dir_all(&external_src).unwrap();
    let ext_file = external_src.join("from_other_app.txt");
    let ext_sub_file = external_src.join("for_sub.txt");
    let ext_place_file = external_src.join("for_place.txt");
    std::fs::write(&ext_file, "external content").unwrap();
    std::fs::write(&ext_sub_file, "into sub").unwrap();
    std::fs::write(&ext_place_file, "into place").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let mut settings = Settings::default();
        settings.places = Some(vec![
            PlaceEntry::folder("DestPlace", place_dir.clone()),
            PlaceEntry::Trash,
        ]);
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(workspace.clone()));
            s.settings = settings;
            s.set_volume_mounts_for_test(vec![dir.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    // 1. Exercise GPUI FileDropEvent -> ExternalPaths dispatch over list-drop-zone.
    let drop_pt = cx
        .debug_bounds("list-drop-zone")
        .expect("list-drop-zone bounds")
        .center();
    cx.simulate_event(FileDropEvent::Entered {
        position: drop_pt,
        paths: ExternalPaths::default(),
    });
    cx.simulate_event(FileDropEvent::Pending { position: drop_pt });
    cx.simulate_event(FileDropEvent::Submit { position: drop_pt });
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| cx.has_active_drag()));

    // 2. External file dropped into current folder copies it and leaves original intact.
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.handle_external_paths_drop(
                std::slice::from_ref(&ext_file),
                Location::Local(workspace.clone()),
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(workspace.join("from_other_app.txt")).unwrap(),
        "external content"
    );
    assert!(ext_file.exists(), "external file must be copied, not moved");

    // 3. External file dropped onto a subfolder copies it into that subfolder.
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.handle_external_paths_drop(
                std::slice::from_ref(&ext_sub_file),
                Location::Local(sub.clone()),
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(sub.join("for_sub.txt")).unwrap(),
        "into sub"
    );
    assert!(ext_sub_file.exists());

    // 4. External file dropped onto a sidebar target copies it there.
    main.update(cx, |main, cx| {
        main.sidebar.update(cx, |sidebar, cx| {
            sidebar.handle_external_paths_drop(
                std::slice::from_ref(&ext_place_file),
                &place_dir,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(place_dir.join("for_place.txt")).unwrap(),
        "into place"
    );
    assert!(ext_place_file.exists());

    // 5. External/self drop of a file back into its own folder cancels silently (no copy/conflict).
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.clear_status();
        });
    });
    let own_file = workspace.join("already_here.txt");
    std::fs::write(&own_file, "same dir").unwrap();
    assert_eq!(
        validate_external_drop(
            std::slice::from_ref(&own_file),
            &Location::Local(workspace.clone())
        ),
        Err(DropRejection::AlreadyInFolder)
    );
    assert_eq!(
        validate_external_drop_fast(
            std::slice::from_ref(&own_file),
            &Location::Local(workspace.clone())
        ),
        Err(DropRejection::AlreadyInFolder)
    );
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.handle_external_paths_drop(
                std::slice::from_ref(&own_file),
                Location::Local(workspace.clone()),
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(std::fs::read_to_string(&own_file).unwrap(), "same dir");
    assert!(main.read_with(cx, |main, cx| main
        .app_state
        .read(cx)
        .status_message
        .is_none()));
    assert!(main.read_with(cx, |main, cx| matches!(
        main.dialogs.read(cx).current_dialog,
        DialogKind::None
    )));

    // 6. External drop of a folder onto itself or its subfolder is refused.
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.handle_external_paths_drop(
                std::slice::from_ref(&workspace),
                Location::Local(sub.clone()),
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(!sub.join("workspace").exists());
    let status = main.read_with(cx, |main, cx| {
        main.app_state.read(cx).status_message.clone()
    });
    assert_eq!(
        status.as_deref(),
        Some("Não é possível soltar uma pasta dentro dela mesma ou de uma subpasta")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn drag_onto_folder_works_in_compact_and_grid_modes(cx: &mut TestAppContext) {
    let dir = temp_dir("view_modes_dnd");
    let dest = dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    let compact_file = dir.join("compact.txt");
    let grid_file = dir.join("grid.txt");
    std::fs::write(&compact_file, "c").unwrap();
    std::fs::write(&grid_file, "g").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.set_volume_mounts_for_test(vec![dir.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    // CompactList mode
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_view_mode(ViewMode::CompactList);
            cx.notify();
        });
    });
    cx.run_until_parked();
    let from = list_row_center(&main, cx, "compact.txt");
    let to = list_row_center(&main, cx, "dest");
    pointer_drag_with_modifiers(cx, from, to, Modifiers::none());
    assert!(dest.join("compact.txt").exists());
    assert!(!compact_file.exists());

    // Grid mode
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_view_mode(ViewMode::Grid);
            cx.notify();
        });
    });
    cx.run_until_parked();
    let from = list_row_center(&main, cx, "grid.txt");
    let to = list_row_center(&main, cx, "dest");
    pointer_drag_with_modifiers(cx, from, to, Modifiers::none());
    assert!(dest.join("grid.txt").exists());
    assert!(!grid_file.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fast_drag_over_helpers_match_drop_policy_without_syscalls() {
    let dir = temp_dir("fast_drag_over");
    let vol_a = dir.join("vol_a");
    let vol_b = dir.join("vol_b");
    let sub_a = vol_a.join("sub");
    std::fs::create_dir_all(&sub_a).unwrap();
    std::fs::create_dir_all(&vol_b).unwrap();
    let file_a = vol_a.join("item.txt");
    std::fs::write(&file_a, "x").unwrap();

    let mounts = vec![dir.clone(), vol_a.clone(), vol_b.clone()];
    assert_eq!(mount_point_for_lexical(&file_a, &mounts), vol_a.as_path());
    assert_eq!(mount_point_for_lexical(&vol_b, &mounts), vol_b.as_path());

    let dragged_file = DragEntries::from_items(vec![DraggedEntry {
        location: Location::Local(file_a.clone()),
        is_dir: false,
        name: "item.txt".into(),
        icon: IconName::File,
    }]);
    let sub_loc = Location::Local(sub_a.clone());
    let vol_b_loc = Location::Local(vol_b.clone());
    let vol_a_loc = Location::Local(vol_a.clone());

    assert_eq!(
        resolve_drop_operation_for_drag(&dragged_file, &sub_loc, Modifiers::none(), &mounts),
        DropOperation::Move
    );
    assert_eq!(
        resolve_drop_operation_for_drag(&dragged_file, &vol_b_loc, Modifiers::none(), &mounts),
        DropOperation::Copy
    );
    assert_eq!(
        resolve_drop_operation_for_drag(&dragged_file, &sub_loc, copy_modifier(), &mounts),
        DropOperation::Copy
    );

    assert_eq!(
        validate_internal_drop_fast(&dragged_file, &vol_a_loc, DropOperation::Move),
        Err(DropRejection::AlreadyInFolder)
    );
    assert_eq!(
        validate_internal_drop_fast(&dragged_file, &vol_a_loc, DropOperation::Copy),
        Ok(())
    );

    let dragged_dir = DragEntries::from_items(vec![DraggedEntry {
        location: Location::Local(vol_a.clone()),
        is_dir: true,
        name: "vol_a".into(),
        icon: IconName::Folder,
    }]);
    assert_eq!(
        validate_internal_drop_fast(&dragged_dir, &sub_loc, DropOperation::Move),
        Err(DropRejection::IntoSelfOrSubfolder)
    );
    assert_eq!(
        validate_external_drop_fast(std::slice::from_ref(&vol_a), &sub_loc),
        Err(DropRejection::IntoSelfOrSubfolder)
    );
    assert_eq!(validate_external_drop_fast(&[file_a], &sub_loc), Ok(()));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn large_multi_selection_drag_and_drop_policy_and_child_mount_checks() {
    let root = temp_dir("large_multi_policy");
    let vol_a = root.join("vol_a");
    let vol_b = root.join("vol_b");
    let sub_dir = vol_a.join("dragged_dir");
    let nested_dir = sub_dir.join("nested");
    let sibling_dir = vol_a.join("sibling_dir");
    let child_mount = vol_a.join("child_mount");
    std::fs::create_dir_all(&nested_dir).unwrap();
    std::fs::create_dir_all(&sibling_dir).unwrap();
    std::fs::create_dir_all(&vol_b).unwrap();
    std::fs::create_dir_all(&child_mount).unwrap();

    let mut items = Vec::with_capacity(5_000);
    items.push(DraggedEntry {
        location: Location::Local(sub_dir.clone()),
        is_dir: true,
        name: "dragged_dir".into(),
        icon: IconName::Folder,
    });
    for i in 0..4_999 {
        items.push(DraggedEntry {
            location: Location::Local(vol_a.join(format!("file_{i:04}.txt"))),
            is_dir: false,
            name: format!("file_{i:04}.txt"),
            icon: IconName::File,
        });
    }
    let dragged = DragEntries::from_items(items.clone());

    let mounts = vec![
        root.clone(),
        vol_a.clone(),
        vol_b.clone(),
        child_mount.clone(),
    ];
    let vol_a_loc = Location::Local(vol_a.clone());
    let vol_b_loc = Location::Local(vol_b.clone());
    let sibling_loc = Location::Local(sibling_dir.clone());
    let sub_loc = Location::Local(sub_dir.clone());
    let nested_loc = Location::Local(nested_dir.clone());

    assert_eq!(
        resolve_drop_operation_for_drag(&dragged, &sibling_loc, Modifiers::none(), &mounts),
        DropOperation::Move
    );
    assert_eq!(
        resolve_drop_operation_for_drag(&dragged, &vol_b_loc, Modifiers::none(), &mounts),
        DropOperation::Copy
    );
    assert_eq!(
        validate_internal_drop_fast(&dragged, &vol_a_loc, DropOperation::Move),
        Err(DropRejection::AlreadyInFolder)
    );
    assert_eq!(
        validate_internal_drop_fast(&dragged, &vol_a_loc, DropOperation::Copy),
        Ok(())
    );
    assert_eq!(
        validate_internal_drop_fast(&dragged, &sub_loc, DropOperation::Move),
        Err(DropRejection::IntoSelfOrSubfolder)
    );
    assert_eq!(
        validate_internal_drop_fast(&dragged, &nested_loc, DropOperation::Copy),
        Err(DropRejection::IntoSelfOrSubfolder)
    );
    assert_eq!(
        validate_internal_drop_fast(&dragged, &sibling_loc, DropOperation::Move),
        Ok(())
    );

    let sources = dragged.locations();
    let op =
        resolve_drop_operation_for_os(&sources, &sibling_loc, Modifiers::none(), false, &mounts);
    assert_eq!(op, DropOperation::Move);
    assert_eq!(validate_internal_drop(&dragged, &sibling_loc, op), Ok(()));
    assert_eq!(
        validate_internal_drop(&dragged, &nested_loc, op),
        Err(DropRejection::IntoSelfOrSubfolder)
    );
    assert_eq!(
        validate_internal_drop(&dragged, &vol_a_loc, DropOperation::Move),
        Err(DropRejection::AlreadyInFolder)
    );

    // If a dragged child under `vol_a` is itself a separate mount point, moving onto `sibling_loc`
    // must become a cross-volume `Copy`.
    items.push(DraggedEntry {
        location: Location::Local(child_mount),
        is_dir: true,
        name: "child_mount".into(),
        icon: IconName::Folder,
    });
    let dragged_with_mount = DragEntries::from_items(items);
    assert_eq!(
        resolve_drop_operation_for_drag(
            &dragged_with_mount,
            &sibling_loc,
            Modifiers::none(),
            &mounts
        ),
        DropOperation::Copy
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn small_pointer_jitter_does_not_start_drag_and_collapses_multi_selection(cx: &mut TestAppContext) {
    let dir = temp_dir("jitter_click");
    let folder = dir.join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    let file_a = dir.join("alpha.txt");
    let file_b = dir.join("beta.txt");
    std::fs::write(&file_a, "a").unwrap();
    std::fs::write(&file_b, "b").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.set_volume_mounts_for_test(vec![dir.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    // A 4 px jitter on a folder must stay a click (no drag, no self-drop status error).
    let folder_pos = list_row_center(&main, cx, "folder");
    cx.simulate_mouse_move(folder_pos, None, Modifiers::none());
    cx.simulate_mouse_down(folder_pos, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(folder_pos.x + px(4.), folder_pos.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    assert!(cx.debug_bounds("drag-entries-preview").is_none());
    cx.simulate_mouse_up(
        point(folder_pos.x + px(4.), folder_pos.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    let status = main.read_with(cx, |main, cx| {
        main.app_state.read(cx).status_message.clone()
    });
    assert!(
        status.is_none(),
        "unexpected status after jitter click: {status:?}"
    );

    // With two files selected, a 4 px jitter click on one of them collapses the selection.
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.selection.select_only(Location::Local(file_a.clone()));
            state.selection.toggle(Location::Local(file_b.clone()));
            cx.notify();
        });
    });
    cx.run_until_parked();

    let a_pos = list_row_center(&main, cx, "alpha.txt");
    cx.simulate_mouse_move(a_pos, None, Modifiers::none());
    cx.simulate_mouse_down(a_pos, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(a_pos.x + px(4.), a_pos.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_up(
        point(a_pos.x + px(4.), a_pos.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();

    let selected_count = main.read_with(cx, |main, cx| main.app_state.read(cx).selection.len());
    assert_eq!(selected_count, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn dropping_folder_on_itself_clears_pressed_location(cx: &mut TestAppContext) {
    let dir = temp_dir("pressed_reset");
    let folder = dir.join("folder");
    std::fs::create_dir_all(&folder).unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.set_volume_mounts_for_test(vec![dir.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let from = list_row_center(&main, cx, "folder");
    let to = point(from.x + px(14.), from.y);
    pointer_drag_with_modifiers(cx, from, to, Modifiers::none());

    let pressed = main.read_with(cx, |main, cx| {
        main.list.read(cx).pressed_location().cloned()
    });
    assert!(
        pressed.is_none(),
        "pressed_location remained stuck after self-drop: {pressed:?}"
    );
    let status = main.read_with(cx, |main, cx| {
        main.app_state.read(cx).status_message.clone()
    });
    assert_eq!(
        status.as_deref(),
        Some("Não é possível soltar uma pasta dentro dela mesma ou de uma subpasta")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn double_click_followed_by_drag_motion_does_not_start_phantom_drag(cx: &mut TestAppContext) {
    let dir = temp_dir("dblclick_drag");
    let target = dir.join("sub");
    std::fs::create_dir_all(&target).unwrap();
    let inside = target.join("inside.txt");
    std::fs::write(&inside, "hello").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.set_volume_mounts_for_test(vec![dir.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let pos = list_row_center(&main, cx, "sub");
    cx.simulate_mouse_move(pos, None, Modifiers::none());
    cx.simulate_mouse_down(pos, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(pos, MouseButton::Left, Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        position: pos,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.run_until_parked();
    cx.simulate_mouse_move(
        point(pos.x + px(24.), pos.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("drag-entries-preview").is_none(),
        "double-click + drag motion must not start a phantom drag"
    );
    cx.simulate_mouse_up(
        point(pos.x + px(24.), pos.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn drag_preview_renders_icon_near_cursor_for_files_and_folders(cx: &mut TestAppContext) {
    let dir = temp_dir("preview_icon");
    let folder = dir.join("docs");
    std::fs::create_dir_all(&folder).unwrap();
    let note = dir.join("note.txt");
    std::fs::write(&note, "hello").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.set_volume_mounts_for_test(vec![dir.clone()]);
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let from = list_row_center(&main, cx, "note.txt");
    let moved = point(from.x + px(180.), from.y);
    cx.simulate_mouse_move(from, None, Modifiers::none());
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(moved, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    let preview = cx
        .debug_bounds("drag-entries-preview")
        .expect("drag-entries-preview should be rendered while dragging");
    let icon = cx
        .debug_bounds("drag-entries-preview-icon")
        .expect("drag-entries-preview-icon should be rendered while dragging");
    assert!(icon.size.width >= px(16.) && icon.size.height >= px(16.));
    assert!(preview.contains(&icon.center()));
    assert!(
        (preview.left() - moved.x).abs() < px(32.),
        "drag preview should stay anchored near cursor; preview={preview:?}, moved={moved:?}"
    );

    cx.simulate_mouse_up(moved, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    // Same check for a folder card in Grid mode.
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_view_mode(ViewMode::Grid);
            cx.notify();
        });
    });
    cx.run_until_parked();

    let folder_pos = list_row_center(&main, cx, "docs");
    let folder_moved = point(folder_pos.x + px(40.), folder_pos.y + px(40.));
    cx.simulate_mouse_move(folder_pos, None, Modifiers::none());
    cx.simulate_mouse_down(folder_pos, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(folder_moved, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    let preview = cx
        .debug_bounds("drag-entries-preview")
        .expect("folder drag preview should be rendered");
    let icon = cx
        .debug_bounds("drag-entries-preview-icon")
        .expect("folder drag preview icon should be rendered");
    assert!(
        preview.size.height >= px(80.) && preview.size.width >= px(80.),
        "Grid folder drag preview should preserve grid card size; preview={preview:?}"
    );
    assert!(icon.size.width >= px(60.) && icon.size.height >= px(56.));
    assert!(preview.contains(&icon.center()));
    assert!(
        (preview.center().x - folder_moved.x).abs() < px(8.)
            && (preview.center().y - folder_moved.y).abs() < px(8.),
        "Grid drag preview should stay centered on cursor; preview={preview:?}, moved={folder_moved:?}"
    );

    cx.simulate_mouse_up(folder_moved, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    // Same check for a file tile in Grid mode.
    let file_pos = list_row_center(&main, cx, "note.txt");
    let file_moved = point(file_pos.x + px(40.), file_pos.y + px(40.));
    cx.simulate_mouse_move(file_pos, None, Modifiers::none());
    cx.simulate_mouse_down(file_pos, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(file_moved, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    let preview = cx
        .debug_bounds("drag-entries-preview")
        .expect("file drag preview should be rendered in grid");
    let icon = cx
        .debug_bounds("drag-entries-preview-icon")
        .expect("file drag preview icon should be rendered in grid");
    assert!(
        preview.size.height >= px(80.) && preview.size.width >= px(80.),
        "Grid file drag preview should preserve grid tile size; preview={preview:?}"
    );
    assert!(icon.size.width >= px(40.) && icon.size.height >= px(40.));
    assert!(preview.contains(&icon.center()));
    assert!(
        (preview.center().x - file_moved.x).abs() < px(8.)
            && (preview.center().y - file_moved.y).abs() < px(8.),
        "Grid file drag preview should stay centered on cursor; preview={preview:?}, moved={file_moved:?}"
    );

    cx.simulate_mouse_up(file_moved, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn grouped_grid_drag_moves_file_into_folder(cx: &mut TestAppContext) {
    let dir = temp_dir("grouped_grid_dnd");
    let dest = dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    let file = dir.join("item.txt");
    std::fs::write(&file, "grouped").unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.set_volume_mounts_for_test(vec![dir.clone()]);
            s.attach(cx);
            s.set_view_mode(ViewMode::Grid);
            s.set_group_items(true);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    main.read_with(cx, |main, cx| {
        assert!(main.app_state.read(cx).is_grouped_grid());
    });

    // Confirm drag_over / handle_entries_drop works cleanly with grouped grid active.
    let dragged = DragEntries::from_items(vec![DraggedEntry {
        location: Location::Local(file.clone()),
        is_dir: false,
        name: "item.txt".into(),
        icon: IconName::FileText,
    }]);
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.handle_entries_drop(
                &dragged,
                Location::Local(dest.clone()),
                Modifiers::none(),
                true,
                cx,
            );
        });
    });
    cx.run_until_parked();

    assert!(dest.join("item.txt").exists());
    assert!(!file.exists());

    let _ = std::fs::remove_dir_all(&dir);
}
