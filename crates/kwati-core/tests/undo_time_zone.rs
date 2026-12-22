//! Alone in its process, because it changes the time zone of all of it.
#![cfg(target_os = "linux")]

use kwati_core::{list_trash, purge_trash_items, Confirmed, TrashItem, UndoStack};
use std::time::Duration;

#[test]
fn undo_restores_an_item_trashed_before_a_time_zone_change() {
    let dir = std::env::temp_dir().join(format!("kwati_undo_time_zone_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let doomed = dir.join("notes.txt");
    std::fs::write(&doomed, b"notes").unwrap();
    let in_trash = || -> Vec<TrashItem> {
        let mut items = list_trash().unwrap();
        items.retain(|item| item.original_path() == doomed);
        items
    };

    std::env::set_var("TZ", "UTC0");
    let mut stack = UndoStack::new();
    stack
        .trash_and_record(std::slice::from_ref(&doomed))
        .unwrap();
    let before = in_trash();
    std::env::set_var("TZ", "XYZ5");
    // The zone is read again at most once a second.
    std::thread::sleep(Duration::from_millis(1_100));
    let after = in_trash();

    let undone = stack.undo();
    let _ = purge_trash_items(&in_trash(), Confirmed::user_confirmed());
    let restored = std::fs::read(&doomed);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(after[0].time_deleted - before[0].time_deleted, 5 * 3600);
    undone.unwrap();
    assert_eq!(restored.unwrap(), b"notes");
}
