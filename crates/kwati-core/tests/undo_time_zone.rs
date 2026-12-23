//! Alone in its process, because it changes the time zone of all of it.
#![cfg(target_os = "linux")]

use kwati_core::{list_trash, purge_trash_items, Confirmed, TrashItem, UndoStack};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

fn time_zone() -> MutexGuard<'static, ()> {
    static TIME_ZONE_IN_USE: Mutex<()> = Mutex::new(());
    TIME_ZONE_IN_USE.lock().unwrap_or_else(|e| e.into_inner())
}

fn set_time_zone(zone: &str) {
    std::env::set_var("TZ", zone);
    // The zone is read again at most once a second.
    std::thread::sleep(Duration::from_millis(1_100));
}

fn new_file(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kwati_undo_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap().join("notes.txt")
}

fn in_trash(path: &Path) -> Vec<TrashItem> {
    let mut items = list_trash().unwrap();
    items.retain(|item| item.original_path() == path);
    items
}

fn clean_up(path: &Path) {
    let _ = purge_trash_items(&in_trash(path), Confirmed::user_confirmed());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn undo_restores_an_item_trashed_before_a_time_zone_change() {
    let _time_zone = time_zone();
    let doomed = new_file("time_zone");
    std::fs::write(&doomed, b"notes").unwrap();

    set_time_zone("UTC0");
    let mut stack = UndoStack::new();
    stack
        .trash_and_record(std::slice::from_ref(&doomed))
        .unwrap();
    let before = in_trash(&doomed);
    set_time_zone("XYZ5");
    let after = in_trash(&doomed);

    let undone = stack.undo();
    let restored = std::fs::read(&doomed);
    clean_up(&doomed);

    assert_eq!(after[0].time_deleted - before[0].time_deleted, 5 * 3600);
    undone.unwrap();
    assert_eq!(restored.unwrap(), b"notes");
}

#[test]
fn undo_picks_the_item_trashed_last_after_a_move_to_the_west() {
    let _time_zone = time_zone();
    let doomed = new_file("moved_west");
    let mut stack = UndoStack::new();
    for (zone, content) in [("UTC0", "older"), ("XYZ5", "newer")] {
        set_time_zone(zone);
        std::fs::write(&doomed, content).unwrap();
        stack
            .trash_and_record(std::slice::from_ref(&doomed))
            .unwrap();
    }

    let restored = ["newer", "older"].map(|_| {
        stack.undo().map_err(|err| err.to_string())?;
        let content = std::fs::read_to_string(&doomed).map_err(|err| err.to_string())?;
        std::fs::remove_file(&doomed).map_err(|err| err.to_string())?;
        Ok::<_, String>(content)
    });
    clean_up(&doomed);

    assert_eq!(restored, [Ok("newer".into()), Ok("older".into())]);
}
