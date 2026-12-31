pub mod archive;
pub mod navigation;
pub mod open_with;
pub mod operations;
pub mod remote_files;
pub mod remote_sync;
mod replaceable;

pub use archive::*;
pub use navigation::*;
pub use open_with::*;
pub use operations::*;
pub use remote_files::*;
pub use remote_sync::*;

use gpui::{actions, App, KeyBinding};

actions!(
    kwati,
    [
        OpenSettings,
        OpenProperties,
        ReconnectRemote,
        DisconnectRemote,
        RefreshListing,
        ManageServers,
        ReportProblem,
    ]
);

/// Registers key bindings for global explorer navigation and operations.
pub fn register_keybindings(cx: &mut App) {
    cx.bind_keys([
        // Navigation keybindings
        KeyBinding::new("backspace", navigation::GoUp, None),
        KeyBinding::new("alt-left", navigation::GoBack, None),
        KeyBinding::new("alt-right", navigation::GoForward, None),
        KeyBinding::new("enter", navigation::OpenSelected, None),
        KeyBinding::new("down", navigation::SelectNext, None),
        KeyBinding::new("up", navigation::SelectPrevious, None),
        KeyBinding::new("ctrl-a", navigation::SelectAll, Some("ListView")),
        KeyBinding::new("cmd-a", navigation::SelectAll, Some("ListView")),
        KeyBinding::new("escape", navigation::ClearSelection, Some("ListView")),
        KeyBinding::new("ctrl-a", navigation::SelectAll, Some("TrashView")),
        KeyBinding::new("cmd-a", navigation::SelectAll, Some("TrashView")),
        KeyBinding::new("escape", navigation::ClearSelection, Some("TrashView")),
        KeyBinding::new("shift-f10", navigation::OpenContextMenu, Some("ListView")),
        KeyBinding::new("menu", navigation::OpenContextMenu, Some("ListView")),
        KeyBinding::new("f5", navigation::Refresh, None),
        KeyBinding::new("alt-p", navigation::TogglePreview, None),
        KeyBinding::new("f9", navigation::ToggleSidebar, None),
        KeyBinding::new("ctrl-l", navigation::FocusAddress, None),
        KeyBinding::new("cmd-l", navigation::FocusAddress, None),
        KeyBinding::new("alt-d", navigation::FocusAddress, None),
        // View modes
        KeyBinding::new("ctrl-1", navigation::SetViewDetails, None),
        KeyBinding::new("cmd-1", navigation::SetViewDetails, None),
        KeyBinding::new("ctrl-2", navigation::SetViewGrid, None),
        KeyBinding::new("cmd-2", navigation::SetViewGrid, None),
        KeyBinding::new("ctrl-3", navigation::SetViewCompact, None),
        KeyBinding::new("cmd-3", navigation::SetViewCompact, None),
        KeyBinding::new("ctrl-g", navigation::ToggleGroupItems, None),
        KeyBinding::new("cmd-g", navigation::ToggleGroupItems, None),
        // File operations
        KeyBinding::new("ctrl-c", operations::Copy, Some("ListView")),
        KeyBinding::new("cmd-c", operations::Copy, Some("ListView")),
        KeyBinding::new("ctrl-x", operations::Cut, Some("ListView")),
        KeyBinding::new("cmd-x", operations::Cut, Some("ListView")),
        KeyBinding::new("ctrl-v", operations::Paste, Some("ListView")),
        KeyBinding::new("cmd-v", operations::Paste, Some("ListView")),
        KeyBinding::new("ctrl-z", operations::Undo, None),
        KeyBinding::new("cmd-z", operations::Undo, None),
        KeyBinding::new("delete", operations::Trash, None),
        KeyBinding::new("shift-delete", operations::Delete, None),
        KeyBinding::new("f2", operations::Rename, None),
        KeyBinding::new("ctrl-shift-n", operations::NewFolder, None),
        KeyBinding::new("cmd-shift-n", operations::NewFolder, None),
        // Settings & remote
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("alt-enter", OpenProperties, None),
        KeyBinding::new("cmd-i", OpenProperties, None),
    ]);
    crate::views::search_view::register_search_keybindings(cx);
}

/// Spawns an external application detached from Kwati's stdio and reaps it on exit.
pub(crate) fn spawn_detached(cmd: &mut std::process::Command) -> std::io::Result<()> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
