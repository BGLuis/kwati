//! Resident memory is of the whole process, so this file holds a single test.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::{env, fs, process};

use gpui::{AppContext as _, TestAppContext};
use kwati_core::{Location, SortColumn};
use kwati_gui::state::AppState;

fn resident_pages() -> usize {
    let statm = fs::read_to_string("/proc/self/statm").unwrap();
    statm.split(' ').nth(1).unwrap().parse().unwrap()
}

#[gpui::test]
fn a_large_folder_keeps_the_memory_of_one_listing(cx: &mut TestAppContext) {
    let root = env::temp_dir().join(format!("kwati_test_listing_memory_{}", process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    for ix in 0..20_000 {
        fs::write(root.join(format!("{ix:0>200}")), "").unwrap();
    }
    let state = cx.new(|cx| {
        let mut state = AppState::new(Location::Local(root.clone()));
        state.attach(cx);
        state
    });

    let before = resident_pages();
    let used = || resident_pages().saturating_sub(before);
    state.update(cx, |state, _| state.reload_entries());
    cx.run_until_parked();
    state.read_with(cx, |state, _| assert_eq!(state.entries.len(), 20_000));
    let one_listing = used();

    state.update(cx, |state, _| state.reload_entries());
    cx.run_until_parked();
    let reloaded = used();

    state.update(cx, |state, _| state.toggle_sort(SortColumn::Name));
    cx.run_until_parked();
    let sorted = used();
    let _ = fs::remove_dir_all(&root);

    // Huge pages round up what is in use; a second listing that is kept still passes the limit.
    let limit = one_listing * 3 / 2;
    assert!(
        reloaded < limit && sorted < limit,
        "pages of one listing: {one_listing}, after a reload: {reloaded}, after a sort: {sorted}"
    );
}
