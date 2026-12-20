use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{AppContext, TestAppContext};
use kwati_core::{ArchiveFormat, ConflictPolicy, Location};
use kwati_gui::actions::archive::{start_compress, start_extract};
use kwati_gui::state::{AppState, JobKind};
use kwati_gui::views::{DialogKind, DialogsView};

fn temp_dir(name: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("kwati_gui_archive_{name}_{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn compress_and_extract_round_trip_headless() {
    let root = temp_dir("round_trip");
    let src = root.join("hello.txt");
    fs::write(&src, b"ola kwati").unwrap();

    let mut state = AppState::new(Location::Local(root.clone()));
    state.reload_entries();

    let zip_path = root.join("hello.zip");
    start_compress(
        &mut state,
        vec![src.clone()],
        zip_path.clone(),
        ArchiveFormat::Zip,
        None,
    );

    assert!(zip_path.exists());
    assert!(state.active_jobs.is_empty());
    assert_eq!(state.completed_jobs.len(), 1);
    assert_eq!(state.completed_jobs[0].kind, JobKind::Compress);
    assert!(state.status_is_completion);
    assert!(state
        .status_message
        .as_deref()
        .is_some_and(|m| m.contains("Compactado em")));

    let extract_dir = root.join("extracted");
    start_extract(
        &mut state,
        zip_path,
        extract_dir.clone(),
        ConflictPolicy::KeepBoth,
        None,
        Some(extract_dir.clone()),
    );

    assert_eq!(
        fs::read_to_string(extract_dir.join("hello.txt")).unwrap(),
        "ola kwati"
    );
    assert!(state.active_jobs.is_empty());
    assert_eq!(state.completed_jobs.len(), 2);
    assert_eq!(state.completed_jobs[1].kind, JobKind::Extract);
    assert!(state
        .status_message
        .as_deref()
        .is_some_and(|m| m.contains("Extraído")));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn encrypted_zip_prompts_for_password_and_retries_cleanly() {
    let root = temp_dir("encrypted");
    let src = root.join("secret.txt");
    fs::write(&src, b"dados secretos").unwrap();

    let mut state = AppState::new(Location::Local(root.clone()));
    let zip_path = root.join("secret.zip");
    start_compress(
        &mut state,
        vec![src],
        zip_path.clone(),
        ArchiveFormat::Zip,
        Some("s3nha-teste".to_string()),
    );
    assert!(zip_path.exists());

    let extract_dir = root.join("out");
    start_extract(
        &mut state,
        zip_path.clone(),
        extract_dir.clone(),
        ConflictPolicy::KeepBoth,
        None,
        Some(extract_dir.clone()),
    );

    assert!(state.active_jobs.is_empty());
    let prompt = state
        .archive_password_prompt
        .take()
        .expect("password prompt should be queued");
    assert_eq!(prompt.archive, zip_path);
    assert_eq!(prompt.dest_dir, extract_dir);
    assert_eq!(prompt.policy, ConflictPolicy::KeepBoth);
    assert_eq!(prompt.select_target, Some(extract_dir.clone()));
    assert!(prompt
        .error
        .as_deref()
        .is_some_and(|m| m.to_lowercase().contains("senha")));

    start_extract(
        &mut state,
        zip_path.clone(),
        extract_dir.clone(),
        ConflictPolicy::KeepBoth,
        Some("errada".to_string()),
        Some(extract_dir.clone()),
    );
    let retry_prompt = state
        .archive_password_prompt
        .take()
        .expect("wrong password should re-queue prompt");
    assert!(retry_prompt
        .error
        .as_deref()
        .is_some_and(|m| m.to_lowercase().contains("incorreta")));

    start_extract(
        &mut state,
        zip_path,
        extract_dir.clone(),
        ConflictPolicy::KeepBoth,
        Some("s3nha-teste".to_string()),
        Some(extract_dir.clone()),
    );
    assert!(state.archive_password_prompt.is_none());
    assert_eq!(
        fs::read_to_string(extract_dir.join("secret.txt")).unwrap(),
        "dados secretos"
    );

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn compress_dialog_switches_format_and_clears_password(cx: &mut TestAppContext) {
    let root = temp_dir("dialog_compress");
    let file = root.join("relatorio.pdf");
    fs::write(&file, b"pdf").unwrap();

    let app_state = cx.new(|_| AppState::new(Location::Local(root.clone())));
    let dialogs = cx.new(|cx| DialogsView::new(app_state.clone(), cx));

    dialogs.update(cx, |dialogs, cx| {
        dialogs.open_compress(vec![file.clone()], root.clone(), cx);
        assert!(matches!(
            dialogs.current_dialog,
            DialogKind::Compress {
                format: ArchiveFormat::Zip,
                ..
            }
        ));
        assert_eq!(dialogs.input.read(cx).text(), "relatorio.zip");

        dialogs.password_input.update(cx, |input, cx| {
            input.set_text("segredo", cx);
        });
        dialogs.set_compress_format(ArchiveFormat::TarGz, cx);
        assert_eq!(dialogs.input.read(cx).text(), "relatorio.tar.gz");
        assert!(dialogs.password_input.read(cx).text().is_empty());

        dialogs.set_compress_format(ArchiveFormat::SevenZ, cx);
        assert_eq!(dialogs.input.read(cx).text(), "relatorio.7z");

        dialogs.password_input.update(cx, |input, cx| {
            input.set_text("outro-segredo", cx);
        });
        dialogs.close(cx);
        assert!(dialogs.password_input.read(cx).text().is_empty());
        assert_eq!(dialogs.current_dialog, DialogKind::None);
    });

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn archive_password_dialog_rejects_empty_and_clears_on_submit(cx: &mut TestAppContext) {
    let root = temp_dir("dialog_password");
    let src = root.join("doc.txt");
    fs::write(&src, b"conteudo").unwrap();
    let zip_path = root.join("doc.zip");

    let app_state = cx.new(|_| AppState::new(Location::Local(root.clone())));
    app_state.update(cx, |state, _| {
        start_compress(
            state,
            vec![src],
            zip_path.clone(),
            ArchiveFormat::Zip,
            Some("pass123".to_string()),
        );
    });

    let dialogs = cx.new(|cx| DialogsView::new(app_state.clone(), cx));
    let out_dir = root.join("out");

    dialogs.update(cx, |dialogs, cx| {
        dialogs.open_archive_password(
            zip_path.clone(),
            out_dir.clone(),
            ConflictPolicy::KeepBoth,
            Some(out_dir.clone()),
            Some("Este arquivo é protegido por senha.".to_string()),
            cx,
        );
        // Empty submit keeps the dialog open with an error.
        dialogs.submit(cx);
        assert!(matches!(
            dialogs.current_dialog,
            DialogKind::ArchivePassword { error: Some(_), .. }
        ));

        dialogs.password_input.update(cx, |input, cx| {
            input.set_text("pass123", cx);
        });
        dialogs.submit(cx);
        assert_eq!(dialogs.current_dialog, DialogKind::None);
        assert!(dialogs.password_input.read(cx).text().is_empty());
    });

    assert_eq!(
        fs::read_to_string(out_dir.join("doc.txt")).unwrap(),
        "conteudo"
    );

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn compress_dialog_refuses_to_overwrite_existing_file(cx: &mut TestAppContext) {
    let root = temp_dir("dialog_compress_exists");
    let src = root.join("relatorio.txt");
    fs::write(&src, b"novo conteudo").unwrap();
    let existing = root.join("relatorio.zip");
    fs::write(&existing, b"arquivo original").unwrap();

    let app_state = cx.new(|_| AppState::new(Location::Local(root.clone())));
    let dialogs = cx.new(|cx| DialogsView::new(app_state.clone(), cx));

    dialogs.update(cx, |dialogs, cx| {
        dialogs.open_compress(vec![src.clone()], root.clone(), cx);
        dialogs.submit(cx);
    });
    cx.run_until_parked();

    dialogs.read_with(cx, |dialogs, _| {
        assert!(matches!(
            &dialogs.current_dialog,
            DialogKind::Compress {
                error: Some(msg),
                ..
            } if msg.contains("Já existe")
        ));
    });
    assert_eq!(fs::read(&existing).unwrap(), b"arquivo original");

    let _ = fs::remove_dir_all(&root);
}
