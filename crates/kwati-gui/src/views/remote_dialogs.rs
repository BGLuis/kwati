//! Remote authentication dialogs and connection profile manager (#45, #47).
//!
//! Renders connection prompts driven by [`AppState::remote_prompt`](crate::state::AppState::remote_prompt)
//! (password/passphrase, unknown host key trust, changed host key refusal, FTP TLS fallback,
//! and invalid TLS certificate) as well as the saved server profile manager.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    div, prelude::*, px, transparent_black, AnyElement, App, Context, Entity, FocusHandle,
    KeyDownEvent, MouseButton, ScrollHandle, Window,
};
use kwati_core::{AuthMethod, ConnectionProfile, Protocol};

use crate::components::{
    animated_checkbox_row, cycle_focus_handles, icon, modal_card_shell, modal_scrim_color,
    scroll_handle_scrollbar, ui_button, ui_icon_button, ui_option_pill, wrap_modal_card_entrance,
    IconName, ScrollbarDrag, TextInput, UiButtonTone,
};
use crate::motion::{
    is_reduced_motion, request_frame_if_active, Curve, MotionKind, MotionTracker, QUICK, SETTLE,
};
use crate::remote::{default_port, new_profile_id, protocol_label};
use crate::state::{AppState, RemotePrompt};
use crate::theme::Theme;
use crate::tokens::{radius, space, Fonts, TextRole};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteDialogKind {
    None,
    TrustFingerprint {
        host: String,
        port: u16,
        algorithm: String,
        fingerprint: String,
    },
    HostKeyChanged {
        host: String,
        port: u16,
        known_fingerprint: String,
        presented_fingerprint: String,
    },
    PasswordPrompt {
        host: String,
        username: String,
        remember: bool,
        error_message: Option<String>,
    },
    ProfileManager {
        profiles: Vec<ConnectionProfile>,
        selected_id: Option<String>,
    },
}

/// Identifies which `RemotePrompt` is currently initialized in view state so unrelated
/// `AppState` updates do not wipe what the user is typing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PromptKey {
    None,
    Password {
        profile_id: String,
        error: Option<String>,
    },
    TrustHostKey {
        profile_id: String,
        fingerprint: String,
    },
    HostKeyChanged {
        host: String,
        port: u16,
        presented: String,
    },
    TlsUnavailable {
        profile_id: String,
        host: String,
        port: u16,
    },
    CertificateInvalid {
        host: String,
        port: u16,
        reason: String,
    },
}

impl PromptKey {
    fn from_prompt(prompt: Option<&RemotePrompt>) -> Self {
        match prompt {
            None => Self::None,
            Some(RemotePrompt::Password { profile_id, error }) => Self::Password {
                profile_id: profile_id.clone(),
                error: error.clone(),
            },
            Some(RemotePrompt::TrustHostKey {
                profile_id,
                unknown,
                ..
            }) => Self::TrustHostKey {
                profile_id: profile_id.clone(),
                fingerprint: unknown.fingerprint.clone(),
            },
            Some(RemotePrompt::HostKeyChanged {
                host,
                port,
                presented,
                ..
            }) => Self::HostKeyChanged {
                host: host.clone(),
                port: *port,
                presented: presented.clone(),
            },
            Some(RemotePrompt::TlsUnavailable {
                profile_id,
                host,
                port,
                ..
            }) => Self::TlsUnavailable {
                profile_id: profile_id.clone(),
                host: host.clone(),
                port: *port,
            },
            Some(RemotePrompt::CertificateInvalid { host, port, reason }) => {
                Self::CertificateInvalid {
                    host: host.clone(),
                    port: *port,
                    reason: reason.clone(),
                }
            }
        }
    }
}

/// Editable fields for adding or modifying a [`ConnectionProfile`].
pub struct ProfileFormState {
    pub editing_id: Option<String>,
    pub protocol: Protocol,
    pub auth: AuthMethod,
    pub allow_insecure: bool,
    pub name_input: Entity<TextInput>,
    pub host_input: Entity<TextInput>,
    pub port_input: Entity<TextInput>,
    pub user_input: Entity<TextInput>,
    pub start_path_input: Entity<TextInput>,
    pub private_key_path_input: Entity<TextInput>,
    /// Always masked via [`TextInput::password`]; persisted only through `Secrets`.
    pub secret_input: Entity<TextInput>,
    pub error: Option<String>,
}

impl ProfileFormState {
    fn new(existing: Option<&ConnectionProfile>, cx: &mut Context<RemoteDialogsView>) -> Self {
        let protocol = existing.map_or(Protocol::Sftp, |p| p.protocol);
        let auth = existing.map_or(AuthMethod::Password, |p| p.auth);
        let allow_insecure = existing.is_some_and(|p| p.allow_insecure);
        let port = existing.map_or_else(|| default_port(protocol), |p| p.port);
        let start_path = existing.map_or_else(|| "/".to_owned(), |p| p.start_path.clone());
        let key_path = existing
            .and_then(|p| p.private_key_path.as_ref())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();

        let name_input = cx.new(|cx| {
            let mut input = TextInput::with_placeholder("Meu servidor", cx);
            if let Some(p) = existing {
                input.set_text(p.name.clone(), cx);
            }
            input
        });
        let host_input = cx.new(|cx| {
            let mut input = TextInput::with_placeholder("exemplo.com", cx);
            if let Some(p) = existing {
                input.set_text(p.host.clone(), cx);
            }
            input
        });
        let port_input = cx.new(|cx| {
            let mut input = TextInput::with_placeholder("22", cx);
            input.set_text(port.to_string(), cx);
            input
        });
        let user_input = cx.new(|cx| {
            let mut input = TextInput::with_placeholder("usuário", cx);
            if let Some(p) = existing {
                input.set_text(p.user.clone(), cx);
            }
            input
        });
        let start_path_input = cx.new(|cx| {
            let mut input = TextInput::with_placeholder("/", cx);
            input.set_text(start_path, cx);
            input
        });
        let private_key_path_input = cx.new(|cx| {
            let mut input = TextInput::with_placeholder("/caminho/para/id_ed25519", cx);
            if !key_path.is_empty() {
                input.set_text(key_path, cx);
            }
            input
        });
        let secret_placeholder = secret_placeholder_for(auth, existing.is_some());
        let secret_input = cx.new(|cx| TextInput::password(secret_placeholder, cx));

        Self {
            editing_id: existing.map(|p| p.id.clone()),
            protocol,
            auth,
            allow_insecure,
            name_input,
            host_input,
            port_input,
            user_input,
            start_path_input,
            private_key_path_input,
            secret_input,
            error: None,
        }
    }
}

fn secret_placeholder_for(auth: AuthMethod, is_editing: bool) -> &'static str {
    match (auth, is_editing) {
        (AuthMethod::Password, true) => "Senha (deixe em branco para manter a atual)",
        (AuthMethod::Password, false) => "Senha (opcional; pede ao conectar se vazia)",
        (AuthMethod::PrivateKey, true) => "Frase secreta (deixe em branco para manter)",
        (AuthMethod::PrivateKey, false) => "Frase secreta da chave (opcional)",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum RemoteMotionKey {
    ModalOpen,
    RememberCheckbox,
    InsecureFtpCheckbox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum RemoteFocusKey {
    HeaderClose,
    RememberCheckbox,
    PromptCancel,
    PromptConfirm,
    ProfileAdd,
    ProfileRow(usize),
    ProfileEdit,
    ProfileRemove,
    ProfileClose,
    ProfileConnect,
    FormProtocol(usize),
    FormInsecureCheckbox,
    FormAuth(usize),
    FormCancel,
    FormSave,
}

pub struct RemoteDialogsView {
    pub app_state: Entity<AppState>,
    pub password_input: Entity<TextInput>,
    pub current_dialog: RemoteDialogKind,
    pub remember_password: bool,
    pub profile_manager_open: bool,
    pub selected_profile_id: Option<String>,
    pub profile_form: Option<ProfileFormState>,
    pub manager_error: Option<String>,
    pub focus_handle: FocusHandle,
    focus_handles: HashMap<RemoteFocusKey, FocusHandle>,
    focus_order: Vec<FocusHandle>,
    list_scroll: ScrollHandle,
    list_scroll_drag: Rc<RefCell<ScrollbarDrag>>,
    form_scroll: ScrollHandle,
    form_scroll_drag: Rc<RefCell<ScrollbarDrag>>,
    active_prompt_key: PromptKey,
    needs_focus: bool,
    was_open: bool,
    motion: MotionTracker<RemoteMotionKey>,
}

impl RemoteDialogsView {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let password_input = cx.new(|cx| TextInput::password("Senha", cx));
        cx.observe(&app_state, |this, app_state, cx| {
            this.sync_from_state(&app_state, cx);
        })
        .detach();

        let mut view = Self {
            app_state: app_state.clone(),
            password_input,
            current_dialog: RemoteDialogKind::None,
            remember_password: false,
            profile_manager_open: false,
            selected_profile_id: None,
            profile_form: None,
            manager_error: None,
            focus_handle: cx.focus_handle(),
            focus_handles: HashMap::new(),
            focus_order: Vec::new(),
            list_scroll: ScrollHandle::new(),
            list_scroll_drag: Rc::new(RefCell::new(ScrollbarDrag::default())),
            form_scroll: ScrollHandle::new(),
            form_scroll_drag: Rc::new(RefCell::new(ScrollbarDrag::default())),
            active_prompt_key: PromptKey::None,
            needs_focus: false,
            was_open: false,
            motion: MotionTracker::new(),
        };
        view.sync_from_state(&app_state, cx);
        view
    }

    fn ensure_focus_handle(&mut self, key: RemoteFocusKey, cx: &mut Context<Self>) -> FocusHandle {
        self.focus_handles
            .entry(key)
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    fn register_focus(&mut self, handle: &FocusHandle) {
        self.focus_order.push(handle.clone());
    }

    /// Synchronizes view state with `AppState.remote_prompt` and profile list.
    pub fn sync_from_state(&mut self, app_state: &Entity<AppState>, cx: &mut Context<Self>) {
        let (prompt, profiles) = {
            let state = app_state.read(cx);
            (
                state.remote_prompt.clone(),
                state.remote.profiles().to_vec(),
            )
        };
        let next_key = PromptKey::from_prompt(prompt.as_ref());

        if next_key != self.active_prompt_key {
            let prev_profile = match &self.active_prompt_key {
                PromptKey::Password { profile_id, .. } => Some(profile_id.clone()),
                _ => None,
            };
            self.active_prompt_key = next_key;

            match &prompt {
                Some(RemotePrompt::Password { profile_id, error }) => {
                    if prev_profile.as_deref() != Some(profile_id.as_str()) {
                        self.remember_password = false;
                    }
                    let has_err = error.is_some();
                    self.password_input.update(cx, |input, cx| {
                        input.clear(cx);
                        if has_err {
                            input.trigger_shake(cx);
                        }
                    });
                    self.needs_focus = true;
                }
                Some(_) => {
                    self.needs_focus = true;
                }
                None => {}
            }
        }

        if let Some(selected) = &self.selected_profile_id {
            if !profiles.iter().any(|p| &p.id == selected) {
                self.selected_profile_id = profiles.first().map(|p| p.id.clone());
            }
        } else if self.profile_manager_open {
            self.selected_profile_id = profiles.first().map(|p| p.id.clone());
        }

        self.current_dialog = match prompt.as_ref() {
            Some(RemotePrompt::Password { profile_id, error }) => {
                let (host, username) = app_state.read(cx).remote.profile(profile_id).map_or_else(
                    || (profile_id.clone(), String::new()),
                    |p| (p.host.clone(), p.user.clone()),
                );
                RemoteDialogKind::PasswordPrompt {
                    host,
                    username,
                    remember: self.remember_password,
                    error_message: error.clone(),
                }
            }
            Some(RemotePrompt::TrustHostKey { unknown, .. }) => {
                RemoteDialogKind::TrustFingerprint {
                    host: unknown.host.clone(),
                    port: unknown.port,
                    algorithm: "SSH".into(),
                    fingerprint: unknown.fingerprint.clone(),
                }
            }
            Some(RemotePrompt::HostKeyChanged {
                host,
                port,
                presented,
                stored,
            }) => RemoteDialogKind::HostKeyChanged {
                host: host.clone(),
                port: *port,
                known_fingerprint: stored.join("\n"),
                presented_fingerprint: presented.clone(),
            },
            Some(RemotePrompt::TlsUnavailable { .. })
            | Some(RemotePrompt::CertificateInvalid { .. }) => RemoteDialogKind::None,
            None if self.profile_manager_open => RemoteDialogKind::ProfileManager {
                profiles,
                selected_id: self.selected_profile_id.clone(),
            },
            None => RemoteDialogKind::None,
        };

        cx.notify();
    }

    pub fn is_open(&self, cx: &App) -> bool {
        self.app_state.read(cx).remote_prompt.is_some()
            || self.profile_manager_open
            || self.current_dialog != RemoteDialogKind::None
    }

    /// Focuses the primary control of whichever remote dialog is currently active.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self.app_state.read(cx).remote_prompt.clone();
        match prompt {
            Some(RemotePrompt::Password { .. }) => {
                self.password_input.read(cx).focus_handle.focus(window);
                return;
            }
            Some(_) => {
                self.focus_handle.focus(window);
                return;
            }
            None => {}
        }

        if let Some(form) = &self.profile_form {
            form.name_input.read(cx).focus_handle.focus(window);
        } else if self.profile_manager_open {
            self.focus_handle.focus(window);
        } else if matches!(self.current_dialog, RemoteDialogKind::PasswordPrompt { .. }) {
            self.password_input.read(cx).focus_handle.focus(window);
        } else if self.current_dialog != RemoteDialogKind::None {
            self.focus_handle.focus(window);
        }
    }

    pub fn show(&mut self, dialog: RemoteDialogKind, cx: &mut Context<Self>) {
        match &dialog {
            RemoteDialogKind::PasswordPrompt { remember, .. } => {
                self.remember_password = *remember;
                self.password_input.update(cx, |input, cx| input.clear(cx));
            }
            RemoteDialogKind::ProfileManager { selected_id, .. } => {
                self.profile_manager_open = true;
                self.profile_form = None;
                self.manager_error = None;
                self.selected_profile_id = selected_id.clone().or_else(|| {
                    self.app_state
                        .read(cx)
                        .remote
                        .profiles()
                        .first()
                        .map(|p| p.id.clone())
                });
            }
            RemoteDialogKind::None => {
                self.profile_manager_open = false;
                self.profile_form = None;
            }
            _ => {}
        }
        self.current_dialog = dialog;
        self.needs_focus = true;
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.app_state.read(cx).remote_prompt.is_some() {
            self.app_state.update(cx, |state, cx| {
                state.dismiss_remote_prompt();
                cx.notify();
            });
        }
        self.profile_manager_open = false;
        self.profile_form = None;
        self.manager_error = None;
        self.current_dialog = RemoteDialogKind::None;
        cx.notify();
    }

    /// Returns whether the currently active modal displays an action to connect or proceed.
    /// Returns `false` for `HostKeyChanged` and `CertificateInvalid`, where no connect/bypass
    /// action may ever be offered.
    pub fn has_connect_button(&self, cx: &App) -> bool {
        if let Some(prompt) = &self.app_state.read(cx).remote_prompt {
            return match prompt {
                RemotePrompt::Password { .. } => true,
                RemotePrompt::TrustHostKey { .. } => true,
                RemotePrompt::TlsUnavailable { .. } => true,
                RemotePrompt::HostKeyChanged { .. } => false,
                RemotePrompt::CertificateInvalid { .. } => false,
            };
        }
        match &self.current_dialog {
            RemoteDialogKind::TrustFingerprint { .. } => true,
            RemoteDialogKind::PasswordPrompt { .. } => true,
            RemoteDialogKind::ProfileManager { .. } => true,
            RemoteDialogKind::HostKeyChanged { .. } => false,
            RemoteDialogKind::None => false,
        }
    }

    pub fn toggle_remember_password(&mut self) {
        self.remember_password = !self.remember_password;
    }

    /// Returns `(progress, is_active)` for the "Save password" checkbox transition.
    pub fn remember_checkbox_motion(&self, now: Instant, reduced: bool) -> (f32, bool) {
        let default = if self.remember_password { 1.0 } else { 0.0 };
        (
            self.motion
                .scalar_or(&RemoteMotionKey::RememberCheckbox, default, now, reduced),
            self.motion
                .is_scalar_active(&RemoteMotionKey::RememberCheckbox, now, reduced),
        )
    }

    /// Returns `(progress, is_active)` for the "Allow insecure FTP" checkbox transition.
    pub fn insecure_ftp_checkbox_motion(&self, now: Instant, reduced: bool) -> (f32, bool) {
        let default = if self.profile_form.as_ref().is_some_and(|f| f.allow_insecure) {
            1.0
        } else {
            0.0
        };
        (
            self.motion
                .scalar_or(&RemoteMotionKey::InsecureFtpCheckbox, default, now, reduced),
            self.motion
                .is_scalar_active(&RemoteMotionKey::InsecureFtpCheckbox, now, reduced),
        )
    }

    /// Submits the active password prompt to [`AppState::submit_password`].
    pub fn submit_active_password(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(RemotePrompt::Password { profile_id, .. }) =
            self.app_state.read(cx).remote_prompt.clone()
        else {
            return false;
        };
        let password = self.password_input.read(cx).text().to_string();
        let remember = self.remember_password;
        self.password_input.update(cx, |input, cx| input.clear(cx));
        self.app_state.update(cx, |state, cx| {
            state.submit_password(&profile_id, password, remember);
            cx.notify();
        });
        true
    }

    /// Trusts the presented unknown host key via [`AppState::trust_and_connect`].
    pub fn trust_active_host_key(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(RemotePrompt::TrustHostKey {
            profile_id,
            unknown,
            password,
            remember,
        }) = self.app_state.read(cx).remote_prompt.clone()
        else {
            return false;
        };
        self.app_state.update(cx, |state, cx| {
            state.trust_and_connect(&profile_id, &unknown, password, remember);
            cx.notify();
        });
        true
    }

    /// Proceeds with unencrypted FTP via [`AppState::allow_insecure_and_connect`].
    pub fn allow_insecure_active(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(RemotePrompt::TlsUnavailable {
            profile_id,
            password,
            remember,
            ..
        }) = self.app_state.read(cx).remote_prompt.clone()
        else {
            return false;
        };
        self.app_state.update(cx, |state, cx| {
            state.allow_insecure_and_connect(&profile_id, password, remember);
            cx.notify();
        });
        true
    }

    /// Dismisses the active [`AppState::remote_prompt`] via [`AppState::dismiss_remote_prompt`].
    pub fn dismiss_prompt(&mut self, cx: &mut Context<Self>) {
        self.password_input.update(cx, |input, cx| input.clear(cx));
        self.app_state.update(cx, |state, cx| {
            state.dismiss_remote_prompt();
            cx.notify();
        });
        if self.current_dialog != RemoteDialogKind::None && !self.profile_manager_open {
            self.current_dialog = RemoteDialogKind::None;
            cx.notify();
        }
    }

    /// Opens the connection profile manager modal.
    pub fn open_profile_manager(&mut self, cx: &mut Context<Self>) {
        let profiles = self.app_state.read(cx).remote.profiles().to_vec();
        self.profile_manager_open = true;
        self.profile_form = None;
        self.manager_error = None;
        if self
            .selected_profile_id
            .as_ref()
            .is_none_or(|id| !profiles.iter().any(|p| &p.id == id))
        {
            self.selected_profile_id = profiles.first().map(|p| p.id.clone());
        }
        self.current_dialog = RemoteDialogKind::ProfileManager {
            profiles,
            selected_id: self.selected_profile_id.clone(),
        };
        self.needs_focus = true;
        cx.notify();
    }

    pub fn select_profile(&mut self, profile_id: &str, cx: &mut Context<Self>) {
        self.selected_profile_id = Some(profile_id.to_owned());
        if let RemoteDialogKind::ProfileManager {
            ref mut selected_id,
            ..
        } = self.current_dialog
        {
            *selected_id = self.selected_profile_id.clone();
        }
        cx.notify();
    }

    /// Opens the profile form for creating a new profile.
    pub fn open_add_profile(&mut self, cx: &mut Context<Self>) {
        self.profile_manager_open = true;
        self.manager_error = None;
        self.profile_form = Some(ProfileFormState::new(None, cx));
        self.needs_focus = true;
        cx.notify();
    }

    /// Opens the profile form pre-populated from an existing profile.
    pub fn open_edit_profile(&mut self, profile_id: &str, cx: &mut Context<Self>) {
        let existing = self.app_state.read(cx).remote.profile(profile_id).cloned();
        let Some(profile) = existing else {
            return;
        };
        self.profile_manager_open = true;
        self.manager_error = None;
        self.selected_profile_id = Some(profile.id.clone());
        self.profile_form = Some(ProfileFormState::new(Some(&profile), cx));
        self.needs_focus = true;
        cx.notify();
    }

    pub fn cancel_profile_form(&mut self, cx: &mut Context<Self>) {
        self.profile_form = None;
        self.needs_focus = true;
        cx.notify();
    }

    /// Switches the form's protocol and updates `port` to the new protocol's default when the
    /// current port is empty or still equal to the previous protocol's default.
    pub fn set_form_protocol(&mut self, protocol: Protocol, cx: &mut Context<Self>) {
        let Some(form) = &mut self.profile_form else {
            return;
        };
        let old_default = default_port(form.protocol).to_string();
        let current_port = form.port_input.read(cx).text().trim().to_owned();
        if current_port.is_empty() || current_port == old_default {
            let new_default = default_port(protocol).to_string();
            form.port_input
                .update(cx, |input, cx| input.set_text(new_default, cx));
        }
        form.protocol = protocol;
        if protocol != Protocol::Ftp {
            form.allow_insecure = false;
        }
        if protocol != Protocol::Sftp && form.auth == AuthMethod::PrivateKey {
            form.auth = AuthMethod::Password;
            let placeholder = secret_placeholder_for(form.auth, form.editing_id.is_some());
            form.secret_input
                .update(cx, |input, cx| input.set_placeholder(placeholder, cx));
        }
        form.error = None;
        cx.notify();
    }

    pub fn set_form_auth(&mut self, auth: AuthMethod, cx: &mut Context<Self>) {
        let Some(form) = &mut self.profile_form else {
            return;
        };
        form.auth = auth;
        let placeholder = secret_placeholder_for(auth, form.editing_id.is_some());
        form.secret_input
            .update(cx, |input, cx| input.set_placeholder(placeholder, cx));
        form.error = None;
        cx.notify();
    }

    pub fn toggle_form_allow_insecure(&mut self, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.profile_form {
            form.allow_insecure = !form.allow_insecure;
            cx.notify();
        }
    }

    /// Validates and saves the current profile form via [`RemoteSessions::save_profile`].
    /// Returns `true` when saved.
    pub fn save_profile_form(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(form) = &self.profile_form else {
            return false;
        };
        let name = form.name_input.read(cx).text().trim().to_owned();
        let host = form.host_input.read(cx).text().trim().to_owned();
        let port_text = form.port_input.read(cx).text().trim().to_owned();
        let user = form.user_input.read(cx).text().trim().to_owned();
        let raw_start_path = form.start_path_input.read(cx).text().trim().to_owned();
        let key_path_text = form
            .private_key_path_input
            .read(cx)
            .text()
            .trim()
            .to_owned();
        let secret_text = form.secret_input.read(cx).text().to_owned();

        let (validation_err, bad_input) = if name.is_empty() {
            (
                "Informe um nome para o perfil.",
                Some(form.name_input.clone()),
            )
        } else if host.is_empty() {
            ("Informe o servidor (host).", Some(form.host_input.clone()))
        } else if port_text.parse::<u16>().ok().filter(|&p| p > 0).is_none() {
            (
                "A porta deve ser um número entre 1 e 65535.",
                Some(form.port_input.clone()),
            )
        } else if user.is_empty() {
            ("Informe o usuário.", Some(form.user_input.clone()))
        } else if form.auth == AuthMethod::PrivateKey && key_path_text.is_empty() {
            (
                "Informe o caminho da chave privada.",
                Some(form.private_key_path_input.clone()),
            )
        } else if form.protocol == Protocol::Smb
            && (raw_start_path.is_empty() || raw_start_path == "/")
        {
            (
                "O caminho inicial SMB deve começar com o compartilhamento (ex.: /share).",
                Some(form.start_path_input.clone()),
            )
        } else {
            ("", None)
        };

        if let Some(field) = bad_input {
            if let Some(form) = &mut self.profile_form {
                form.error = Some(validation_err.to_owned());
            }
            field.update(cx, |input, cx| input.trigger_shake(cx));
            cx.notify();
            return false;
        }

        let port = port_text.parse::<u16>().expect("validated above");
        let start_path = if raw_start_path.is_empty() {
            "/".to_owned()
        } else {
            raw_start_path
        };
        let private_key_path = if form.auth == AuthMethod::PrivateKey {
            Some(PathBuf::from(key_path_text))
        } else {
            None
        };
        let id = form.editing_id.clone().unwrap_or_else(new_profile_id);
        let profile = ConnectionProfile {
            id: id.clone(),
            name,
            protocol: form.protocol,
            host,
            port,
            user,
            start_path,
            auth: form.auth,
            private_key_path,
            allow_insecure: form.protocol == Protocol::Ftp && form.allow_insecure,
        };
        let secret = (!secret_text.is_empty()).then_some(secret_text);

        let save_res = self.app_state.update(cx, |state, cx| {
            let res = state.remote.save_profile(profile, secret);
            if res.is_ok() {
                state.clear_status();
            }
            cx.notify();
            res
        });

        match save_res {
            Ok(()) => {
                self.selected_profile_id = Some(id);
                self.profile_form = None;
                self.manager_error = None;
                self.sync_manager_dialog(cx);
                self.needs_focus = true;
                cx.notify();
                true
            }
            Err(err) => {
                if let Some(form) = &mut self.profile_form {
                    form.error = Some(err);
                }
                cx.notify();
                false
            }
        }
    }

    /// Removes `profile_id` and its saved secret via [`RemoteSessions::remove_profile`].
    pub fn remove_profile(&mut self, profile_id: &str, cx: &mut Context<Self>) -> bool {
        let res = self.app_state.update(cx, |state, cx| {
            let res = state.remote.remove_profile(profile_id);
            if let Err(ref err) = res {
                state.set_status(err.clone());
            }
            cx.notify();
            res
        });
        match res {
            Ok(()) => {
                self.manager_error = None;
                if self.selected_profile_id.as_deref() == Some(profile_id) {
                    self.selected_profile_id = self
                        .app_state
                        .read(cx)
                        .remote
                        .profiles()
                        .first()
                        .map(|p| p.id.clone());
                }
                self.sync_manager_dialog(cx);
                cx.notify();
                true
            }
            Err(err) => {
                self.manager_error = Some(err);
                cx.notify();
                false
            }
        }
    }

    /// Closes the profile manager and initiates connection to `profile_id` via [`AppState::connect`].
    pub fn connect_profile(&mut self, profile_id: &str, cx: &mut Context<Self>) {
        self.profile_manager_open = false;
        self.profile_form = None;
        self.manager_error = None;
        self.current_dialog = RemoteDialogKind::None;
        self.app_state.update(cx, |state, cx| {
            state.connect(profile_id, None, false);
            cx.notify();
        });
        cx.notify();
    }

    fn sync_manager_dialog(&mut self, cx: &App) {
        if self.profile_manager_open {
            let profiles = self.app_state.read(cx).remote.profiles().to_vec();
            self.current_dialog = RemoteDialogKind::ProfileManager {
                profiles,
                selected_id: self.selected_profile_id.clone(),
            };
        }
    }

    fn cycle_focus(&self, reverse: bool, window: &mut Window, _cx: &App) {
        cycle_focus_handles(&self.focus_order, reverse, window);
    }

    fn step_selected_profile(&mut self, delta: isize, cx: &mut Context<Self>) {
        let profiles = self.app_state.read(cx).remote.profiles().to_vec();
        if profiles.is_empty() {
            return;
        }
        let len = profiles.len() as isize;
        let cur = self
            .selected_profile_id
            .as_deref()
            .and_then(|id| profiles.iter().position(|p| p.id == id))
            .unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(len) as usize;
        let next_id = profiles[next].id.clone();
        self.select_profile(&next_id, cx);
        self.list_scroll.scroll_to_item(next);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match key {
            "tab" => {
                cx.stop_propagation();
                self.cycle_focus(event.keystroke.modifiers.shift, window, cx);
                cx.notify();
            }
            "escape" => {
                cx.stop_propagation();
                if self.app_state.read(cx).remote_prompt.is_some() {
                    self.dismiss_prompt(cx);
                } else if self.profile_form.is_some() {
                    self.cancel_profile_form(cx);
                } else {
                    self.close(cx);
                }
            }
            "up" | "down"
                if self.app_state.read(cx).remote_prompt.is_none()
                    && self.profile_manager_open
                    && self.profile_form.is_none() =>
            {
                cx.stop_propagation();
                self.step_selected_profile(if key == "up" { -1 } else { 1 }, cx);
            }
            "enter" => {
                cx.stop_propagation();
                let prompt = self.app_state.read(cx).remote_prompt.clone();
                match prompt {
                    Some(RemotePrompt::Password { .. }) => {
                        self.submit_active_password(cx);
                    }
                    Some(RemotePrompt::TrustHostKey { .. }) => {
                        self.trust_active_host_key(cx);
                    }
                    // HostKeyChanged, CertificateInvalid, and TlsUnavailable must never
                    // proceed or auto-accept on an accidental Enter keypress.
                    Some(_) => {}
                    None if self.profile_form.is_some() => {
                        self.save_profile_form(cx);
                    }
                    None if self.profile_manager_open => {
                        if let Some(id) = self.selected_profile_id.clone() {
                            self.connect_profile(&id, cx);
                        }
                    }
                    None => {}
                }
            }
            _ => {}
        }
    }
}

impl Render for RemoteDialogsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let prompt = self.app_state.read(cx).remote_prompt.clone();
        let is_open = !prompt.is_none()
            || self.profile_manager_open
            || self.current_dialog != RemoteDialogKind::None;
        if !is_open {
            self.was_open = false;
            return div();
        }

        let now = Instant::now();
        let reduced = is_reduced_motion(self.app_state.read(cx).settings.motion_preference);
        if !self.was_open {
            self.was_open = true;
            self.motion
                .set_immediate(RemoteMotionKey::ModalOpen, 0.0, MotionKind::MovementOrScale);
        }

        if self.needs_focus {
            self.needs_focus = false;
            self.focus(window, cx);
        }

        let open_t = self.motion.step_scalar(
            RemoteMotionKey::ModalOpen,
            0.0,
            1.0,
            SETTLE,
            Curve::Linear,
            MotionKind::OpacityOrColor,
            now,
            reduced,
        );
        self.motion.step_scalar(
            RemoteMotionKey::RememberCheckbox,
            if self.remember_password { 1.0 } else { 0.0 },
            if self.remember_password { 1.0 } else { 0.0 },
            QUICK,
            Curve::Spring,
            MotionKind::OpacityOrColor,
            now,
            reduced,
        );
        let insecure_checked = self.profile_form.as_ref().is_some_and(|f| f.allow_insecure);
        self.motion.step_scalar(
            RemoteMotionKey::InsecureFtpCheckbox,
            if insecure_checked { 1.0 } else { 0.0 },
            if insecure_checked { 1.0 } else { 0.0 },
            QUICK,
            Curve::Spring,
            MotionKind::OpacityOrColor,
            now,
            reduced,
        );

        let target_w = if let Some(p) = &prompt {
            match p {
                RemotePrompt::Password { .. } => px(420.),
                RemotePrompt::HostKeyChanged { .. } => px(520.),
                _ => px(480.),
            }
        } else if self.profile_manager_open {
            px(560.)
        } else {
            match &self.current_dialog {
                RemoteDialogKind::PasswordPrompt { .. } => px(420.),
                RemoteDialogKind::HostKeyChanged { .. } => px(520.),
                RemoteDialogKind::ProfileManager { .. } => px(560.),
                _ => px(480.),
            }
        };

        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);
        self.focus_order.clear();

        let content: AnyElement = if let Some(prompt) = prompt {
            self.render_prompt(prompt, &theme, &fonts, window, cx)
        } else if self.profile_manager_open {
            self.render_profile_manager(&theme, &fonts, window, cx)
        } else {
            self.render_legacy_dialog(&theme, &fonts, window, cx)
        };

        request_frame_if_active(self.motion.has_active(now, reduced), window);

        div()
            .absolute()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(modal_scrim_color(&theme, open_t))
            .occlude()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(wrap_modal_card_entrance(content, target_w, open_t, reduced))
    }
}

impl RemoteDialogsView {
    fn render_prompt(
        &mut self,
        prompt: RemotePrompt,
        theme: &Theme,
        fonts: &Fonts,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match prompt {
            RemotePrompt::Password { profile_id, error } => {
                self.render_password_prompt(&profile_id, error, theme, window, cx)
            }
            RemotePrompt::TrustHostKey { unknown, .. } => self.render_trust_host_key(
                &unknown.host,
                unknown.port,
                &unknown.fingerprint,
                theme,
                fonts,
                window,
                cx,
            ),
            RemotePrompt::HostKeyChanged {
                host,
                port,
                presented,
                stored,
            } => self.render_host_key_changed(&host, port, &presented, &stored, window, cx),
            RemotePrompt::TlsUnavailable {
                host, port, reply, ..
            } => self.render_tls_unavailable(&host, port, &reply, theme, fonts, window, cx),
            RemotePrompt::CertificateInvalid { host, port, reason } => {
                self.render_certificate_invalid(&host, port, &reason, theme, window, cx)
            }
        }
    }

    fn render_legacy_dialog(
        &mut self,
        theme: &Theme,
        fonts: &Fonts,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match self.current_dialog.clone() {
            RemoteDialogKind::TrustFingerprint {
                host,
                port,
                fingerprint,
                ..
            } => self.render_trust_host_key(&host, port, &fingerprint, theme, fonts, window, cx),
            RemoteDialogKind::HostKeyChanged {
                host,
                port,
                known_fingerprint,
                presented_fingerprint,
            } => {
                let stored: Vec<String> = known_fingerprint
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                self.render_host_key_changed(
                    &host,
                    port,
                    &presented_fingerprint,
                    &stored,
                    window,
                    cx,
                )
            }
            RemoteDialogKind::PasswordPrompt {
                host,
                error_message,
                ..
            } => self.render_password_prompt(&host, error_message, theme, window, cx),
            RemoteDialogKind::ProfileManager { .. } => {
                self.render_profile_manager(theme, fonts, window, cx)
            }
            RemoteDialogKind::None => div().into_any_element(),
        }
    }

    fn render_modal_header(
        &mut self,
        title_el: AnyElement,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
        on_close: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> gpui::Div {
        let close_h = self.ensure_focus_handle(RemoteFocusKey::HeaderClose, cx);
        self.register_focus(&close_h);
        let close_focused = close_h.is_focused(window);
        let entity = cx.entity();

        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(space::S8)
            .child(div().flex_1().min_w_0().child(title_el))
            .child(ui_icon_button(
                "remote-header-close",
                IconName::Close,
                theme.text_muted,
                &close_h,
                close_focused,
                theme,
                move |_, cx| {
                    entity.update(cx, |this, cx| on_close(this, cx));
                },
            ))
    }

    fn render_password_prompt(
        &mut self,
        profile_id: &str,
        error: Option<String>,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let profile = self.app_state.read(cx).remote.profile(profile_id).cloned();
        let title = match &profile {
            Some(p) => format!("Autenticar em {}", p.name),
            None => format!("Autenticar em {}", profile_id),
        };
        let subtitle = match &profile {
            Some(p) => format!(
                "{}: {}@{}:{}",
                protocol_label(p.protocol),
                p.user,
                p.host,
                p.port
            ),
            None => "Informe as credenciais para continuar a conexão.".to_owned(),
        };

        let header = self.render_modal_header(
            div()
                .text_title()
                .text_color(theme.text)
                .child(title)
                .into_any_element(),
            theme,
            window,
            cx,
            |this, cx| this.dismiss_prompt(cx),
        );

        self.register_focus(&self.password_input.read(cx).focus_handle);

        let remember_h = self.ensure_focus_handle(RemoteFocusKey::RememberCheckbox, cx);
        self.register_focus(&remember_h);
        let remember_focused = remember_h.is_focused(window);

        let cancel_h = self.ensure_focus_handle(RemoteFocusKey::PromptCancel, cx);
        self.register_focus(&cancel_h);
        let cancel_focused = cancel_h.is_focused(window);

        let confirm_h = self.ensure_focus_handle(RemoteFocusKey::PromptConfirm, cx);
        self.register_focus(&confirm_h);
        let confirm_focused = confirm_h.is_focused(window);

        let reduced = is_reduced_motion(self.app_state.read(cx).settings.motion_preference);
        let check_t = self.motion.scalar_or(
            &RemoteMotionKey::RememberCheckbox,
            if self.remember_password { 1.0 } else { 0.0 },
            Instant::now(),
            reduced,
        );
        let e_rem = cx.entity();
        let e_rem_key = e_rem.clone();
        let e_cancel = cx.entity();
        let e_connect = cx.entity();

        modal_card_shell("remote-password-card", px(420.), theme.border, theme)
            .p(space::S16)
            .gap(space::S12)
            .child(header)
            .child(
                div()
                    .text_body()
                    .text_color(theme.text_muted)
                    .child(subtitle),
            )
            .child(self.password_input.clone())
            .when_some(error, |parent, err| {
                parent.child(div().text_label().text_color(theme.danger).child(err))
            })
            .child(
                div()
                    .track_focus(&remember_h)
                    .p(space::S4)
                    .rounded(radius::CONTROL)
                    .border_1()
                    .border_color(if remember_focused {
                        theme.accent
                    } else {
                        transparent_black().into()
                    })
                    .child(
                        animated_checkbox_row(
                            "remember-password-checkbox",
                            check_t,
                            "Salvar senha",
                            theme,
                            reduced,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            move |_, _, cx| {
                                cx.stop_propagation();
                                e_rem.update(cx, |this, cx| {
                                    this.toggle_remember_password();
                                    cx.notify();
                                });
                            },
                        ),
                    )
                    .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                        if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            e_rem_key.update(cx, |this, cx| {
                                this.toggle_remember_password();
                                cx.notify();
                            });
                        }
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(space::S8)
                    .child(ui_button(
                        "remote-pw-cancel",
                        "Cancelar",
                        UiButtonTone::Ghost,
                        &cancel_h,
                        cancel_focused,
                        theme,
                        move |_, cx| {
                            e_cancel.update(cx, |this, cx| this.dismiss_prompt(cx));
                        },
                    ))
                    .child(ui_button(
                        "remote-pw-connect",
                        "Conectar",
                        UiButtonTone::Primary,
                        &confirm_h,
                        confirm_focused,
                        theme,
                        move |_, cx| {
                            e_connect.update(cx, |this, cx| {
                                this.submit_active_password(cx);
                            });
                        },
                    )),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_trust_host_key(
        &mut self,
        host: &str,
        port: u16,
        fingerprint: &str,
        theme: &Theme,
        fonts: &Fonts,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let host_label = format!("{host}:{port}");
        let header = self.render_modal_header(
            div()
                .flex()
                .items_center()
                .gap(space::S8)
                .child(icon(IconName::Alert).text_color(theme.warning))
                .child(
                    div()
                        .text_title()
                        .text_color(theme.text)
                        .child("Chave do servidor desconhecida"),
                )
                .into_any_element(),
            theme,
            window,
            cx,
            |this, cx| this.dismiss_prompt(cx),
        );

        let cancel_h = self.ensure_focus_handle(RemoteFocusKey::PromptCancel, cx);
        self.register_focus(&cancel_h);
        let confirm_h = self.ensure_focus_handle(RemoteFocusKey::PromptConfirm, cx);
        self.register_focus(&confirm_h);
        let e_cancel = cx.entity();
        let e_trust = cx.entity();

        modal_card_shell("remote-trust-card", px(480.), theme.border, theme)
            .p(space::S16)
            .gap(space::S12)
            .child(header)
            .child(
                div()
                    .text_body()
                    .text_color(theme.text_muted)
                    .child(format!(
                        "Não foi possível confirmar a autenticidade do servidor \"{host_label}\"."
                    )),
            )
            .child(
                div()
                    .p(space::S12)
                    .rounded(radius::CONTROL)
                    .bg(theme.surface_raised)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .flex_col()
                    .gap(space::S4)
                    .child(
                        div()
                            .text_label()
                            .text_color(theme.text_muted)
                            .child("Impressão digital SHA256"),
                    )
                    .child(
                        div()
                            .text_data(fonts)
                            .text_color(theme.text)
                            .child(fingerprint.to_owned()),
                    ),
            )
            .child(
                div()
                    .text_body()
                    .text_color(theme.text_muted)
                    .child("Deseja confiar nesta chave e continuar a conexão?"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(space::S8)
                    .child(ui_button(
                        "remote-trust-cancel",
                        "Cancelar",
                        UiButtonTone::Ghost,
                        &cancel_h,
                        cancel_h.is_focused(window),
                        theme,
                        move |_, cx| {
                            e_cancel.update(cx, |this, cx| this.dismiss_prompt(cx));
                        },
                    ))
                    .child(ui_button(
                        "remote-trust-confirm",
                        "Confiar e conectar",
                        UiButtonTone::Primary,
                        &confirm_h,
                        confirm_h.is_focused(window),
                        theme,
                        move |_, cx| {
                            e_trust.update(cx, |this, cx| {
                                this.trust_active_host_key(cx);
                            });
                        },
                    )),
            )
            .into_any_element()
    }

    fn render_host_key_changed(
        &mut self,
        host: &str,
        port: u16,
        presented: &str,
        stored: &[String],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);
        let host_label = format!("{host}:{port}");
        let stored_rows: Vec<AnyElement> = if stored.is_empty() {
            vec![div()
                .text_data(&fonts)
                .text_color(theme.text_muted)
                .child("(nenhuma registrada)")
                .into_any_element()]
        } else {
            stored
                .iter()
                .map(|fp| {
                    div()
                        .text_data(&fonts)
                        .text_color(theme.text)
                        .child(fp.clone())
                        .into_any_element()
                })
                .collect()
        };

        let header = self.render_modal_header(
            div()
                .flex()
                .items_center()
                .gap(space::S8)
                .child(icon(IconName::Alert).text_color(theme.danger))
                .child(
                    div()
                        .text_title()
                        .text_color(theme.danger)
                        .child("Chave do servidor alterada — Conexão recusada"),
                )
                .into_any_element(),
            &theme,
            window,
            cx,
            |this, cx| this.dismiss_prompt(cx),
        );

        let close_h = self.ensure_focus_handle(RemoteFocusKey::PromptCancel, cx);
        self.register_focus(&close_h);
        let e_close = cx.entity();

        modal_card_shell("remote-key-changed-card", px(520.), theme.danger, &theme)
            .border_2()
            .p(space::S16)
            .gap(space::S12)
            .child(header)
            .child(div().text_body().text_color(theme.text).child(format!(
                "A chave apresentada por \"{host_label}\" não confere com a(s) chave(s) armazenada(s)."
            )))
            .child(
                div()
                    .p(space::S12)
                    .rounded(radius::CONTROL)
                    .bg(theme.surface_raised)
                    .border_1()
                    .border_color(theme.danger)
                    .flex()
                    .flex_col()
                    .gap(space::S8)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(space::S2)
                            .child(
                                div()
                                    .text_label()
                                    .text_color(theme.danger)
                                    .child("Impressão digital apresentada pelo servidor"),
                            )
                            .child(
                                div()
                                    .text_data(&fonts)
                                    .text_color(theme.danger)
                                    .child(presented.to_owned()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(space::S2)
                            .child(
                                div()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child("Impressão(ões) digital(is) armazenada(s)"),
                            )
                            .children(stored_rows),
                    ),
            )
            .child(
                div().text_body().text_color(theme.text_muted).child(
                    "AVISO: Alguém pode estar interceptando ou falsificando este servidor. \
                     Por segurança, a conexão foi recusada e não pode ser ignorada aqui.",
                ),
            )
            .child(
                div().flex().flex_row().justify_end().child(ui_button(
                    "remote-key-changed-close",
                    "Fechar",
                    UiButtonTone::Secondary,
                    &close_h,
                    close_h.is_focused(window),
                    &theme,
                    move |_, cx| {
                        e_close.update(cx, |this, cx| this.dismiss_prompt(cx));
                    },
                )),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_tls_unavailable(
        &mut self,
        host: &str,
        port: u16,
        reply: &str,
        theme: &Theme,
        fonts: &Fonts,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = self.render_modal_header(
            div()
                .flex()
                .items_center()
                .gap(space::S8)
                .child(icon(IconName::Alert).text_color(theme.warning))
                .child(
                    div()
                        .text_title()
                        .text_color(theme.warning)
                        .child("TLS indisponível no servidor FTP"),
                )
                .into_any_element(),
            theme,
            window,
            cx,
            |this, cx| this.dismiss_prompt(cx),
        );

        let cancel_h = self.ensure_focus_handle(RemoteFocusKey::PromptCancel, cx);
        self.register_focus(&cancel_h);
        let confirm_h = self.ensure_focus_handle(RemoteFocusKey::PromptConfirm, cx);
        self.register_focus(&confirm_h);
        let e_cancel = cx.entity();
        let e_allow = cx.entity();

        modal_card_shell("remote-tls-card", px(480.), theme.warning, theme)
            .p(space::S16)
            .gap(space::S12)
            .child(header)
            .child(div().text_body().text_color(theme.text).child(format!(
                "O servidor {host}:{port} não oferece TLS ({reply})."
            )))
            .child(
                div()
                    .p(space::S12)
                    .rounded(radius::CONTROL)
                    .bg(theme.surface_raised)
                    .border_1()
                    .border_color(theme.warning)
                    .text_data(fonts)
                    .text_color(theme.warning)
                    .child(
                        "Aviso: Continuar com FTP simples envia usuário, senha e arquivos sem \
                         criptografia pela rede.",
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(space::S8)
                    .child(ui_button(
                        "remote-tls-cancel",
                        "Cancelar",
                        UiButtonTone::Ghost,
                        &cancel_h,
                        cancel_h.is_focused(window),
                        theme,
                        move |_, cx| {
                            e_cancel.update(cx, |this, cx| this.dismiss_prompt(cx));
                        },
                    ))
                    .child(ui_button(
                        "remote-tls-allow",
                        "Permitir FTP simples e conectar",
                        UiButtonTone::Danger,
                        &confirm_h,
                        confirm_h.is_focused(window),
                        theme,
                        move |_, cx| {
                            e_allow.update(cx, |this, cx| {
                                this.allow_insecure_active(cx);
                            });
                        },
                    )),
            )
            .into_any_element()
    }

    fn render_certificate_invalid(
        &mut self,
        host: &str,
        port: u16,
        reason: &str,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = self.render_modal_header(
            div()
                .flex()
                .items_center()
                .gap(space::S8)
                .child(icon(IconName::Alert).text_color(theme.danger))
                .child(
                    div()
                        .text_title()
                        .text_color(theme.danger)
                        .child("Certificado TLS inválido — Conexão recusada"),
                )
                .into_any_element(),
            theme,
            window,
            cx,
            |this, cx| this.dismiss_prompt(cx),
        );

        let close_h = self.ensure_focus_handle(RemoteFocusKey::PromptCancel, cx);
        self.register_focus(&close_h);
        let e_close = cx.entity();

        modal_card_shell("remote-cert-invalid-card", px(480.), theme.danger, theme)
            .p(space::S16)
            .gap(space::S12)
            .child(header)
            .child(div().text_body().text_color(theme.text).child(format!(
                "O certificado TLS apresentado por {host}:{port} foi rejeitado:"
            )))
            .child(
                div()
                    .p(space::S12)
                    .rounded(radius::CONTROL)
                    .bg(theme.surface_raised)
                    .border_1()
                    .border_color(theme.danger)
                    .text_body()
                    .text_color(theme.danger)
                    .child(reason.to_owned()),
            )
            .child(
                div()
                    .text_body()
                    .text_color(theme.text_muted)
                    .child("Por segurança, certificados inválidos não podem ser ignorados."),
            )
            .child(div().flex().flex_row().justify_end().child(ui_button(
                "remote-cert-close",
                "Fechar",
                UiButtonTone::Secondary,
                &close_h,
                close_h.is_focused(window),
                theme,
                move |_, cx| {
                    e_close.update(cx, |this, cx| this.dismiss_prompt(cx));
                },
            )))
            .into_any_element()
    }

    fn render_profile_manager(
        &mut self,
        theme: &Theme,
        fonts: &Fonts,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.profile_form.is_some() {
            self.render_profile_form(theme, fonts, window, cx)
        } else {
            self.render_profile_list(theme, fonts, window, cx)
        }
    }

    fn render_profile_list(
        &mut self,
        theme: &Theme,
        fonts: &Fonts,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (profiles, connected_ids): (Vec<ConnectionProfile>, Vec<String>) = {
            let state = self.app_state.read(cx);
            let profiles = state.remote.profiles().to_vec();
            let connected = profiles
                .iter()
                .filter(|p| state.remote.is_connected(&p.id))
                .map(|p| p.id.clone())
                .collect();
            (profiles, connected)
        };
        let selected_id = self.selected_profile_id.clone();
        let has_selection = selected_id
            .as_ref()
            .is_some_and(|id| profiles.iter().any(|p| &p.id == id));

        let header = self.render_modal_header(
            div()
                .text_title()
                .text_color(theme.text)
                .child("Perfis de conexão")
                .into_any_element(),
            theme,
            window,
            cx,
            |this, cx| this.close(cx),
        );

        let add_h = self.ensure_focus_handle(RemoteFocusKey::ProfileAdd, cx);
        self.register_focus(&add_h);
        let e_add = cx.entity();

        let rows: Vec<AnyElement> = if profiles.is_empty() {
            vec![div()
                .p(space::S16)
                .rounded(radius::CONTROL)
                .bg(theme.surface_raised)
                .border_1()
                .border_color(theme.border)
                .text_body()
                .text_color(theme.text_muted)
                .child("Nenhum perfil de conexão salvo. Clique em Adicionar para criar um.")
                .into_any_element()]
        } else {
            profiles
                .into_iter()
                .enumerate()
                .map(|(ix, p)| {
                    let is_selected = selected_id.as_deref() == Some(p.id.as_str());
                    let is_connected = connected_ids.iter().any(|id| id == &p.id);
                    let row_h = self.ensure_focus_handle(RemoteFocusKey::ProfileRow(ix), cx);
                    self.register_focus(&row_h);
                    let row_focused = row_h.is_focused(window);
                    let id_select = p.id.clone();
                    let id_key = p.id.clone();
                    let entity = cx.entity();
                    let entity_key = entity.clone();

                    div()
                        .id(("profile-row", ix))
                        .track_focus(&row_h)
                        .px(space::S12)
                        .py(space::S8)
                        .rounded(radius::CONTROL)
                        .cursor_pointer()
                        .bg(if is_selected {
                            theme.selection
                        } else {
                            transparent_black().into()
                        })
                        .hover(|s| {
                            s.bg(if is_selected {
                                theme.selection
                            } else {
                                theme.surface_raised
                            })
                        })
                        .border_1()
                        .border_color(if row_focused || is_selected {
                            theme.accent
                        } else {
                            theme.border
                        })
                        .flex()
                        .justify_between()
                        .items_center()
                        .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
                            cx.stop_propagation();
                            let id_click = id_select.clone();
                            entity.update(cx, |this, cx| {
                                this.select_profile(&id_click, cx);
                                if ev.click_count >= 2 {
                                    this.connect_profile(&id_click, cx);
                                }
                            });
                        })
                        .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                            if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                let id_k = id_key.clone();
                                entity_key.update(cx, |this, cx| {
                                    this.select_profile(&id_k, cx);
                                    if ev.keystroke.key == "enter" {
                                        this.connect_profile(&id_k, cx);
                                    }
                                });
                            }
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(space::S2)
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(space::S8)
                                        .child(
                                            div()
                                                .text_body()
                                                .text_color(theme.text)
                                                .child(p.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .px(space::S4)
                                                .py(space::S2)
                                                .rounded(radius::CONTROL)
                                                .bg(theme.surface_raised)
                                                .text_label()
                                                .text_color(theme.text_muted)
                                                .child(protocol_label(p.protocol)),
                                        )
                                        .when(is_connected, |row| {
                                            row.child(
                                                div()
                                                    .px(space::S4)
                                                    .py(space::S2)
                                                    .rounded(radius::CONTROL)
                                                    .bg(theme.surface_raised)
                                                    .text_label()
                                                    .text_color(theme.secondary)
                                                    .child("Conectado"),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .text_data(fonts)
                                        .text_color(if is_selected {
                                            theme.text
                                        } else {
                                            theme.text_muted
                                        })
                                        .child(format!(
                                            "{}@{}:{}{}",
                                            p.user, p.host, p.port, p.start_path
                                        )),
                                ),
                        )
                        .into_any_element()
                })
                .collect()
        };

        let sel_for_edit = selected_id.clone();
        let sel_for_remove = selected_id.clone();
        let sel_for_connect = selected_id;

        let edit_h = if has_selection {
            let h = self.ensure_focus_handle(RemoteFocusKey::ProfileEdit, cx);
            self.register_focus(&h);
            Some(h)
        } else {
            None
        };
        let remove_h = if has_selection {
            let h = self.ensure_focus_handle(RemoteFocusKey::ProfileRemove, cx);
            self.register_focus(&h);
            Some(h)
        } else {
            None
        };
        let close_h = self.ensure_focus_handle(RemoteFocusKey::ProfileClose, cx);
        self.register_focus(&close_h);
        let connect_h = if has_selection {
            let h = self.ensure_focus_handle(RemoteFocusKey::ProfileConnect, cx);
            self.register_focus(&h);
            Some(h)
        } else {
            None
        };

        let e_edit = cx.entity();
        let e_remove = cx.entity();
        let e_close = cx.entity();
        let e_connect = cx.entity();

        modal_card_shell("remote-profiles-card", px(560.), theme.border, theme)
            .p(space::S16)
            .gap(space::S12)
            .child(header)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_label()
                            .text_color(theme.text_muted)
                            .child("Servidores salvos (↑↓ para selecionar, Enter para conectar)"),
                    )
                    .child(ui_button(
                        "remote-profile-add",
                        "+ Adicionar",
                        UiButtonTone::Secondary,
                        &add_h,
                        add_h.is_focused(window),
                        theme,
                        move |_, cx| {
                            e_add.update(cx, |this, cx| this.open_add_profile(cx));
                        },
                    )),
            )
            .child(
                div()
                    .max_h(px(280.))
                    .flex()
                    .flex_row()
                    .rounded(radius::CONTROL)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.bg)
                    .overflow_hidden()
                    .child(
                        div()
                            .id("profile-list-scroll")
                            .flex_1()
                            .min_w_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.list_scroll)
                            .p(space::S4)
                            .flex()
                            .flex_col()
                            .gap(space::S4)
                            .children(rows),
                    )
                    .child(scroll_handle_scrollbar(
                        self.list_scroll.clone(),
                        Rc::clone(&self.list_scroll_drag),
                        px(10.),
                        theme,
                    )),
            )
            .when_some(self.manager_error.clone(), |parent, err| {
                parent.child(div().text_label().text_color(theme.danger).child(err))
            })
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .flex()
                            .gap(space::S8)
                            .when_some(edit_h.zip(sel_for_edit), |row, (h, edit_id)| {
                                let focused = h.is_focused(window);
                                row.child(ui_button(
                                    "remote-profile-edit",
                                    "Editar",
                                    UiButtonTone::Secondary,
                                    &h,
                                    focused,
                                    theme,
                                    move |_, cx| {
                                        let id = edit_id.clone();
                                        e_edit.update(cx, |this, cx| {
                                            this.open_edit_profile(&id, cx);
                                        });
                                    },
                                ))
                            })
                            .when_some(remove_h.zip(sel_for_remove), |row, (h, remove_id)| {
                                let focused = h.is_focused(window);
                                row.child(ui_button(
                                    "remote-profile-remove",
                                    "Remover",
                                    UiButtonTone::Danger,
                                    &h,
                                    focused,
                                    theme,
                                    move |_, cx| {
                                        let id = remove_id.clone();
                                        e_remove.update(cx, |this, cx| {
                                            this.remove_profile(&id, cx);
                                        });
                                    },
                                ))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(space::S8)
                            .child(ui_button(
                                "remote-profile-close",
                                "Fechar",
                                UiButtonTone::Ghost,
                                &close_h,
                                close_h.is_focused(window),
                                theme,
                                move |_, cx| {
                                    e_close.update(cx, |this, cx| this.close(cx));
                                },
                            ))
                            .when_some(connect_h.zip(sel_for_connect), |row, (h, conn_id)| {
                                let focused = h.is_focused(window);
                                row.child(ui_button(
                                    "remote-profile-connect",
                                    "Conectar",
                                    UiButtonTone::Primary,
                                    &h,
                                    focused,
                                    theme,
                                    move |_, cx| {
                                        let id = conn_id.clone();
                                        e_connect.update(cx, |this, cx| {
                                            this.connect_profile(&id, cx);
                                        });
                                    },
                                ))
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_profile_form(
        &mut self,
        theme: &Theme,
        _fonts: &Fonts,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(form) = self.profile_form.as_ref() else {
            return div().into_any_element();
        };
        let is_editing = form.editing_id.is_some();
        let form_protocol = form.protocol;
        let form_auth = form.auth;
        let form_allow_insecure = form.allow_insecure;
        let form_error = form.error.clone();
        let name_input = form.name_input.clone();
        let host_input = form.host_input.clone();
        let port_input = form.port_input.clone();
        let user_input = form.user_input.clone();
        let start_path_input = form.start_path_input.clone();
        let private_key_path_input = form.private_key_path_input.clone();
        let secret_input = form.secret_input.clone();

        let title = if is_editing {
            "Editar perfil de conexão"
        } else {
            "Novo perfil de conexão"
        };
        let is_plain_ftp = form_protocol == Protocol::Ftp;
        let is_sftp = form_protocol == Protocol::Sftp;
        let is_key_auth = form_auth == AuthMethod::PrivateKey;
        let secret_label = if is_key_auth {
            "Frase secreta"
        } else {
            "Senha"
        };

        let header = self.render_modal_header(
            div()
                .text_title()
                .text_color(theme.text)
                .child(title)
                .into_any_element(),
            theme,
            window,
            cx,
            |this, cx| this.cancel_profile_form(cx),
        );

        self.register_focus(&name_input.read(cx).focus_handle);

        let protocols = [Protocol::Sftp, Protocol::Ftp, Protocol::Ftps, Protocol::Smb];
        let mut proto_pills = Vec::with_capacity(protocols.len());
        for (ix, proto) in protocols.into_iter().enumerate() {
            let p_handle = self.ensure_focus_handle(RemoteFocusKey::FormProtocol(ix), cx);
            self.register_focus(&p_handle);
            let p_focused = p_handle.is_focused(window);
            let entity = cx.entity();
            proto_pills.push(ui_option_pill(
                ("remote-proto-pill", ix),
                protocol_label(proto),
                form_protocol == proto,
                p_focused,
                &p_handle,
                theme,
                move |_, cx| {
                    entity.update(cx, |this, cx| this.set_form_protocol(proto, cx));
                },
            ));
        }

        let insecure_block = if is_plain_ftp {
            let cb_h = self.ensure_focus_handle(RemoteFocusKey::FormInsecureCheckbox, cx);
            self.register_focus(&cb_h);
            let cb_focused = cb_h.is_focused(window);
            let reduced = is_reduced_motion(self.app_state.read(cx).settings.motion_preference);
            let check_t = self.motion.scalar_or(
                &RemoteMotionKey::InsecureFtpCheckbox,
                if form_allow_insecure { 1.0 } else { 0.0 },
                Instant::now(),
                reduced,
            );
            let e_toggle = cx.entity();
            let e_toggle_key = e_toggle.clone();
            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S8)
                    .child(
                        div()
                            .p(space::S8)
                            .rounded(radius::CONTROL)
                            .bg(theme.surface_raised)
                            .border_1()
                            .border_color(theme.warning)
                            .flex()
                            .items_center()
                            .gap(space::S8)
                            .child(icon(IconName::Alert).text_color(theme.warning))
                            .child(
                                div()
                                    .text_label()
                                    .text_color(theme.warning)
                                    .child(
                                        "Aviso de credenciais sem criptografia: FTP simples envia usuário, \
                                         senha e arquivos em texto claro caso TLS não seja negociado.",
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .track_focus(&cb_h)
                            .p(space::S4)
                            .rounded(radius::CONTROL)
                            .border_1()
                            .border_color(if cb_focused {
                                theme.accent
                            } else {
                                transparent_black().into()
                            })
                            .child(
                                animated_checkbox_row(
                                    "allow-insecure-ftp-checkbox",
                                    check_t,
                                    "Permitir fallback para FTP simples sem criptografia quando TLS estiver indisponível",
                                    theme,
                                    reduced,
                                )
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    cx.stop_propagation();
                                    e_toggle
                                        .update(cx, |this, cx| this.toggle_form_allow_insecure(cx));
                                }),
                            )
                            .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                                    cx.stop_propagation();
                                    e_toggle_key
                                        .update(cx, |this, cx| this.toggle_form_allow_insecure(cx));
                                }
                            }),
                    ),
            )
        } else {
            None
        };

        self.register_focus(&host_input.read(cx).focus_handle);
        self.register_focus(&port_input.read(cx).focus_handle);
        self.register_focus(&user_input.read(cx).focus_handle);
        self.register_focus(&start_path_input.read(cx).focus_handle);

        let auth_block = if is_sftp {
            let methods = [
                (AuthMethod::Password, "Senha"),
                (AuthMethod::PrivateKey, "Chave privada"),
            ];
            let mut pills = Vec::with_capacity(methods.len());
            for (ix, (method, label)) in methods.into_iter().enumerate() {
                let a_h = self.ensure_focus_handle(RemoteFocusKey::FormAuth(ix), cx);
                self.register_focus(&a_h);
                let a_focused = a_h.is_focused(window);
                let entity = cx.entity();
                pills.push(ui_option_pill(
                    ("remote-auth-pill", ix),
                    label,
                    form_auth == method,
                    a_focused,
                    &a_h,
                    theme,
                    move |_, cx| {
                        entity.update(cx, |this, cx| this.set_form_auth(method, cx));
                    },
                ));
            }
            Some(
                field_group("Método de autenticação", theme)
                    .child(div().flex().gap(space::S8).children(pills)),
            )
        } else {
            None
        };

        if is_key_auth {
            self.register_focus(&private_key_path_input.read(cx).focus_handle);
        }
        self.register_focus(&secret_input.read(cx).focus_handle);

        let cancel_h = self.ensure_focus_handle(RemoteFocusKey::FormCancel, cx);
        self.register_focus(&cancel_h);
        let save_h = self.ensure_focus_handle(RemoteFocusKey::FormSave, cx);
        self.register_focus(&save_h);
        let e_cancel = cx.entity();
        let e_save = cx.entity();

        let max_card_h = (window.viewport_size().height - px(32.)).max(px(300.));

        modal_card_shell("remote-form-card", px(560.), theme.border, theme)
            .max_h(max_card_h)
            .child(
                div()
                    .px(space::S16)
                    .py(space::S12)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(header),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(
                        div()
                            .id("remote-form-scroll")
                            .flex_1()
                            .min_w_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.form_scroll)
                            .p(space::S16)
                            .flex()
                            .flex_col()
                            .gap(space::S12)
                            .child(field_group("Nome do perfil", theme).child(name_input))
                            .child(
                                field_group("Protocolo", theme)
                                    .child(div().flex().gap(space::S8).children(proto_pills)),
                            )
                            .children(insecure_block)
                            .child(
                                div()
                                    .flex()
                                    .gap(space::S8)
                                    .child(
                                        div().flex_1().child(
                                            field_group("Servidor", theme).child(host_input),
                                        ),
                                    )
                                    .child(
                                        div()
                                            .w(px(96.))
                                            .child(field_group("Porta", theme).child(port_input)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(space::S8)
                                    .child(
                                        div()
                                            .flex_1()
                                            .child(field_group("Usuário", theme).child(user_input)),
                                    )
                                    .child(
                                        div().flex_1().child(
                                            field_group("Caminho inicial", theme)
                                                .child(start_path_input),
                                        ),
                                    ),
                            )
                            .children(auth_block)
                            .when(is_key_auth, |card| {
                                card.child(
                                    field_group("Caminho da chave privada", theme)
                                        .child(private_key_path_input),
                                )
                            })
                            .child(field_group(secret_label, theme).child(secret_input))
                            .when_some(form_error, |card, err| {
                                card.child(div().text_label().text_color(theme.danger).child(err))
                            }),
                    )
                    .child(scroll_handle_scrollbar(
                        self.form_scroll.clone(),
                        Rc::clone(&self.form_scroll_drag),
                        px(10.),
                        theme,
                    )),
            )
            .child(
                div()
                    .px(space::S16)
                    .py(space::S12)
                    .border_t_1()
                    .border_color(theme.border)
                    .flex()
                    .justify_end()
                    .gap(space::S8)
                    .child(ui_button(
                        "remote-form-cancel",
                        "Cancelar",
                        UiButtonTone::Ghost,
                        &cancel_h,
                        cancel_h.is_focused(window),
                        theme,
                        move |_, cx| {
                            e_cancel.update(cx, |this, cx| this.cancel_profile_form(cx));
                        },
                    ))
                    .child(ui_button(
                        "remote-form-save",
                        "Salvar",
                        UiButtonTone::Primary,
                        &save_h,
                        save_h.is_focused(window),
                        theme,
                        move |_, cx| {
                            e_save.update(cx, |this, cx| {
                                this.save_profile_form(cx);
                            });
                        },
                    )),
            )
            .into_any_element()
    }
}

fn field_group(label: &str, theme: &Theme) -> gpui::Div {
    div().flex().flex_col().gap(space::S4).child(
        div()
            .text_label()
            .text_color(theme.text_muted)
            .child(label.to_owned()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Arc;

    use gpui::{ClipboardItem, TestAppContext, VisualTestContext};
    use kwati_core::{ConnectionProfiles, KnownHosts, Location};

    use crate::components::register_text_input_keybindings;
    use crate::remote::{RemoteSessions, SessionSecrets};

    fn test_temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kwati_remote_dialogs_{name}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn open_dialog_window(
        cx: &mut TestAppContext,
        state: AppState,
    ) -> (
        Entity<AppState>,
        Entity<RemoteDialogsView>,
        &mut VisualTestContext,
    ) {
        cx.update(register_text_input_keybindings);
        let state_entity = cx.new(|_| state);
        let state_for_view = state_entity.clone();
        let (view, cx) = cx.add_window_view(|_, cx| RemoteDialogsView::new(state_for_view, cx));
        cx.run_until_parked();
        (state_entity, view, cx)
    }

    #[gpui::test]
    fn host_key_changed_offers_no_connect_button_and_dismisses(cx: &mut TestAppContext) {
        let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
        state.remote_prompt = Some(RemotePrompt::HostKeyChanged {
            host: "sftp.example.com".into(),
            port: 22,
            presented: "SHA256:presented-key-999".into(),
            stored: vec![
                "SHA256:stored-key-111".into(),
                "SHA256:stored-key-222".into(),
            ],
        });

        let (state_entity, view, cx) = open_dialog_window(cx, state);

        view.read_with(cx, |view, cx| {
            assert!(view.is_open(cx));
            assert!(!view.has_connect_button(cx));
            assert!(matches!(
                view.current_dialog,
                RemoteDialogKind::HostKeyChanged {
                    ref known_fingerprint,
                    ref presented_fingerprint,
                    ..
                } if presented_fingerprint == "SHA256:presented-key-999"
                    && known_fingerprint.contains("SHA256:stored-key-111")
                    && known_fingerprint.contains("SHA256:stored-key-222")
            ));
        });

        // Pressing Enter must NOT connect or bypass HostKeyChanged.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        state_entity.read_with(cx, |s, _| {
            assert!(matches!(
                s.remote_prompt,
                Some(RemotePrompt::HostKeyChanged { .. })
            ));
        });

        // Escape dismisses the prompt.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        state_entity.read_with(cx, |s, _| assert!(s.remote_prompt.is_none()));
        view.read_with(cx, |view, cx| assert!(!view.is_open(cx)));
    }

    #[gpui::test]
    fn password_prompt_masks_blocks_clipboard_and_unsaved_password_reprompts(
        cx: &mut TestAppContext,
    ) {
        let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
        let profile = ConnectionProfile {
            id: "sftp-1".into(),
            name: "Prod SFTP".into(),
            protocol: Protocol::Sftp,
            host: "127.0.0.1".into(),
            port: 9,
            user: "deploy".into(),
            start_path: "/".into(),
            auth: AuthMethod::Password,
            private_key_path: None,
            allow_insecure: false,
        };
        state.remote.save_profile(profile, None).unwrap();
        state.connect("sftp-1", None, false);
        assert!(matches!(
            state.remote_prompt,
            Some(RemotePrompt::Password { .. })
        ));

        let (state_entity, view, cx) = open_dialog_window(cx, state);

        view.read_with(cx, |view, cx| {
            assert!(view.password_input.read(cx).masked);
            assert!(view.has_connect_button(cx));
        });

        cx.write_to_clipboard(ClipboardItem::new_string("unrelated".into()));
        cx.simulate_input("hunter2");
        cx.simulate_keystrokes("ctrl-a ctrl-c ctrl-x");
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("unrelated".into()),
            "password input must block copy and cut"
        );

        // Submit without "Save password" checked: connection fails on closed port 9,
        // and the unsaved password must NOT be persisted in RemoteSessions.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        state_entity.update(cx, |state, cx| {
            assert!(!state.remote.has_secret("sftp-1"));
            assert!(state.remote.needs_password("sftp-1"));
            // Connecting again must re-prompt for a password.
            state.connect("sftp-1", None, false);
            assert!(matches!(
                state.remote_prompt,
                Some(RemotePrompt::Password { .. })
            ));
            cx.notify();
        });
        cx.run_until_parked();

        view.read_with(cx, |view, cx| {
            assert_eq!(view.password_input.read(cx).text(), "");
        });
    }

    #[gpui::test]
    fn profile_manager_crud_ftp_warning_port_defaults_and_secret_isolation(
        cx: &mut TestAppContext,
    ) {
        let dir = test_temp_dir("crud");
        let profiles_path = dir.join("connections.toml");
        let secrets = Arc::new(SessionSecrets::default());
        let remote = RemoteSessions::new(
            Some(profiles_path.clone()),
            ConnectionProfiles::default(),
            secrets.clone(),
            KnownHosts::new(dir.join("known_hosts")),
        );
        let mut state = AppState::new(Location::Local(dir.clone()));
        state.remote = remote;

        let (state_entity, view, cx) = open_dialog_window(cx, state);

        // Open ProfileManager -> Add Profile.
        view.update(cx, |view, cx| {
            view.open_profile_manager(cx);
            view.open_add_profile(cx);
        });
        cx.run_until_parked();

        // Default protocol is SFTP on port 22.
        view.read_with(cx, |view, cx| {
            let form = view.profile_form.as_ref().unwrap();
            assert_eq!(form.protocol, Protocol::Sftp);
            assert_eq!(form.port_input.read(cx).text(), "22");
            assert!(form.secret_input.read(cx).masked);
        });

        // Switching to FTP auto-updates unchanged port to 21; switching to SMB updates to 445.
        view.update(cx, |view, cx| view.set_form_protocol(Protocol::Ftp, cx));
        view.read_with(cx, |view, cx| {
            let form = view.profile_form.as_ref().unwrap();
            assert_eq!(form.port_input.read(cx).text(), "21");
        });

        // Custom port is preserved when switching protocol.
        view.update(cx, |view, cx| {
            let form = view.profile_form.as_ref().unwrap();
            form.port_input
                .update(cx, |input, cx| input.set_text("2121", cx));
            view.set_form_protocol(Protocol::Smb, cx);
        });
        view.read_with(cx, |view, cx| {
            let form = view.profile_form.as_ref().unwrap();
            assert_eq!(form.port_input.read(cx).text(), "2121");
        });

        // Switch back to FTP with default port 21 and fill out profile fields.
        view.update(cx, |view, cx| {
            let form = view.profile_form.as_ref().unwrap();
            form.port_input
                .update(cx, |input, cx| input.set_text("21", cx));
            view.set_form_protocol(Protocol::Ftp, cx);
            let form = view.profile_form.as_ref().unwrap();
            form.name_input
                .update(cx, |input, cx| input.set_text("Legacy FTP", cx));
            form.host_input
                .update(cx, |input, cx| input.set_text("ftp.example.com", cx));
            form.user_input
                .update(cx, |input, cx| input.set_text("alice", cx));
            form.start_path_input
                .update(cx, |input, cx| input.set_text("/pub", cx));
            form.secret_input
                .update(cx, |input, cx| input.set_text("super-secret-pw", cx));
            view.toggle_form_allow_insecure(cx);
            assert!(view.save_profile_form(cx));
        });
        cx.run_until_parked();

        // Verify profile persisted to connections.toml WITHOUT the secret,
        // and the secret is stored ONLY in Secrets.
        let saved_toml = fs::read_to_string(&profiles_path).unwrap();
        assert!(saved_toml.contains("Legacy FTP"));
        assert!(!saved_toml.contains("super-secret-pw"));

        let created_id = state_entity.read_with(cx, |state, _| {
            assert_eq!(state.remote.profiles().len(), 1);
            let p = &state.remote.profiles()[0];
            assert_eq!(p.protocol, Protocol::Ftp);
            assert_eq!(p.port, 21);
            assert!(p.allow_insecure);
            assert!(state.remote.has_secret(&p.id));
            p.id.clone()
        });

        // Edit profile to SFTP PrivateKey without typing a new secret -> keeps existing secret.
        view.update(cx, |view, cx| {
            view.open_edit_profile(&created_id, cx);
            view.set_form_protocol(Protocol::Sftp, cx);
            view.set_form_auth(AuthMethod::PrivateKey, cx);
            let form = view.profile_form.as_ref().unwrap();
            form.private_key_path_input.update(cx, |input, cx| {
                input.set_text("/home/alice/.ssh/id_ed25519", cx)
            });
            assert!(view.save_profile_form(cx));
        });

        state_entity.read_with(cx, |state, _| {
            let p = state.remote.profile(&created_id).unwrap();
            assert_eq!(p.protocol, Protocol::Sftp);
            assert_eq!(p.port, 22);
            assert_eq!(p.auth, AuthMethod::PrivateKey);
            assert!(!p.allow_insecure);
            assert_eq!(
                p.private_key_path.as_deref(),
                Some(PathBuf::from("/home/alice/.ssh/id_ed25519").as_path())
            );
            assert!(state.remote.has_secret(&created_id));
        });

        // Remove profile -> deletes BOTH profile and stored secret.
        view.update(cx, |view, cx| {
            assert!(view.remove_profile(&created_id, cx));
        });
        state_entity.read_with(cx, |state, _| {
            assert!(state.remote.profiles().is_empty());
            assert!(!state.remote.has_secret(&created_id));
        });

        let _ = fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn tab_cycles_focus_and_tls_unavailable_allows_explicit_insecure_retry(
        cx: &mut TestAppContext,
    ) {
        let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
        let profile = ConnectionProfile {
            id: "ftp-1".into(),
            name: "FTP Server".into(),
            protocol: Protocol::Ftp,
            host: "127.0.0.1".into(),
            port: 9,
            user: "bob".into(),
            start_path: "/".into(),
            auth: AuthMethod::Password,
            private_key_path: None,
            allow_insecure: false,
        };
        state
            .remote
            .save_profile(profile, Some("pw".into()))
            .unwrap();
        state.remote_prompt = Some(RemotePrompt::TlsUnavailable {
            profile_id: "ftp-1".into(),
            host: "127.0.0.1".into(),
            port: 9,
            reply: "500 AUTH not understood".into(),
            password: None,
            remember: false,
        });

        let (state_entity, view, cx) = open_dialog_window(cx, state);

        // Enter must NOT silently accept plain FTP fallback.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        state_entity.read_with(cx, |s, _| {
            assert!(matches!(
                s.remote_prompt,
                Some(RemotePrompt::TlsUnavailable { .. })
            ));
            assert!(!s.remote.profile("ftp-1").unwrap().allow_insecure);
        });

        // Explicit action sets allow_insecure = true and clears the prompt.
        view.update(cx, |view, cx| {
            assert!(view.allow_insecure_active(cx));
        });
        cx.run_until_parked();
        state_entity.read_with(cx, |s, _| {
            assert!(s.remote.profile("ftp-1").unwrap().allow_insecure);
            assert!(s.remote_prompt.is_none());
        });

        // Verify Tab cycles focus through ProfileManager form controls (name -> 4 protocol pills -> host).
        view.update(cx, |view, cx| view.open_add_profile(cx));
        cx.run_until_parked();
        view.update_in(cx, |view, window, cx| {
            let form = view.profile_form.as_ref().unwrap();
            assert!(form.name_input.read(cx).focus_handle.is_focused(window));
        });
        cx.simulate_keystrokes("tab tab tab tab tab");
        cx.run_until_parked();
        view.update_in(cx, |view, window, cx| {
            let form = view.profile_form.as_ref().unwrap();
            assert!(form.host_input.read(cx).focus_handle.is_focused(window));
        });
    }
}
