//! The blocks of the Ícones section for the user's own icons: the image chooser, the icons per
//! extension, "Meus ícones", and the icon sets.

use super::*;

use kwati_core::{library_image_name, normalize_extension};

/// The side of an image shown in the chooser and in "Meus ícones".
const LIBRARY_IMAGE: gpui::Pixels = px(24.);

fn row() -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(space::S8)
        .py(space::S4)
}

fn controls(children: Vec<AnyElement>) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(space::S4)
        .children(children)
}

fn block(theme: &Theme, title: &'static str) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(space::S8)
        .py(space::S8)
        .border_b_1()
        .border_color(theme.border)
        .child(div().text_label().text_color(theme.text_muted).child(title))
}

fn note(text: impl Into<gpui::SharedString>, color: gpui::Rgba) -> gpui::Div {
    div().text_label().text_color(color).child(text.into())
}

impl SettingsView {
    /// The target whose image is being chosen.
    pub fn choosing_icon(&self) -> Option<&IconTarget> {
        self.choosing.as_ref()
    }

    pub fn open_icon_chooser(&mut self, target: IconTarget, cx: &mut Context<Self>) {
        self.choosing = Some(target);
        cx.notify();
    }

    /// Gives an image of the library to the target being chosen for.
    pub fn choose_library_icon(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(target) = self.choosing.take() else {
            return;
        };
        let res = self.app_state.update(cx, |state, cx| {
            state.set_icon_override(&target, Some(IconSource::Image(path)))?;
            cx.notify();
            Ok(())
        });
        self.record_icon_result(&res);
        cx.notify();
    }

    /// Copies `files` into the library, the first one for `target` if given.
    pub fn add_icons(
        &mut self,
        files: Vec<PathBuf>,
        target: Option<IconTarget>,
        cx: &mut Context<Self>,
    ) {
        self.icon_error = None;
        if target.is_some() {
            self.choosing = None;
        }
        self.app_state
            .update(cx, |state, cx| state.add_icons(files, target, cx));
        cx.notify();
    }

    pub fn extension_input(&self) -> &Entity<TextInput> {
        &self.extension_input
    }

    /// Opens the chooser for the extension typed; it is added once it has an icon.
    pub fn add_extension(&mut self, raw: &str, cx: &mut Context<Self>) {
        match normalize_extension(raw) {
            Some(extension) => {
                self.icon_error = None;
                self.extension_input
                    .update(cx, |input, cx| input.set_text(String::new(), cx));
                self.choosing = Some(IconTarget::Extension(extension));
            }
            None => self.icon_error = Some(format!("\"{}\" não é uma extensão.", raw.trim())),
        }
        cx.notify();
    }

    pub fn set_icon_extension_override(
        &mut self,
        extension: &str,
        source: Option<IconSource>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        // A chooser left open would take the removed row for one being added.
        let gone = source.is_none()
            && normalize_extension(extension)
                .is_some_and(|key| self.choosing == Some(IconTarget::Extension(key)));
        if gone {
            self.choosing = None;
        }
        let res = self.app_state.update(cx, |state, cx| {
            state.set_icon_extension_override(extension, source)?;
            cx.notify();
            Ok(())
        });
        self.record_icon_result(&res);
        cx.notify();
        res
    }

    /// The image of the library waiting for the user to confirm its removal.
    pub fn confirming_icon_removal(&self) -> Option<&Path> {
        self.confirming_removal.as_deref()
    }

    /// Removes an image of the library, asking first when the user's choices draw it.
    pub fn request_icon_removal(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let used = !self
            .app_state
            .read(cx)
            .icon_config
            .active
            .uses_of_image(&path)
            .is_empty();
        if used {
            self.confirming_removal = Some(path);
            cx.notify();
        } else {
            self.remove_library_icon(path, cx);
        }
    }

    pub fn remove_library_icon(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.confirming_removal = None;
        self.app_state
            .update(cx, |state, cx| state.remove_library_icon(path, cx));
        cx.notify();
    }

    pub fn save_icon_set(&mut self, name: &str, cx: &mut Context<Self>) {
        if name.trim().is_empty() {
            self.icon_error = Some("O nome do conjunto não pode ficar vazio.".into());
        } else {
            self.icon_error = None;
            let name = name.to_owned();
            self.set_name_input
                .update(cx, |input, cx| input.set_text(String::new(), cx));
            self.app_state
                .update(cx, |state, cx| state.save_icon_set(name, cx));
        }
        cx.notify();
    }

    pub fn select_icon_set(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        let res = self.app_state.update(cx, |state, cx| {
            state.select_icon_set(id)?;
            cx.notify();
            Ok(())
        });
        self.record_icon_result(&res);
        cx.notify();
    }

    pub fn load_icon_set(&mut self, id: &str, cx: &mut Context<Self>) {
        let id = id.to_owned();
        self.app_state
            .update(cx, |state, cx| state.load_icon_set_choices(id, cx));
        cx.notify();
    }

    pub fn set_name_input(&self) -> &Entity<TextInput> {
        &self.set_name_input
    }

    pub fn set_rename_input(&self) -> &Entity<TextInput> {
        &self.set_rename_input
    }

    pub fn renaming_set(&self) -> Option<&str> {
        self.renaming_set.as_deref()
    }

    pub(super) fn begin_rename_set(
        &mut self,
        id: &str,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.renaming_set = Some(id.to_owned());
        let name = name.to_owned();
        self.set_rename_input
            .update(cx, |input, cx| input.set_text(name, cx));
        self.set_rename_input.read(cx).focus_handle.focus(window);
        cx.notify();
    }

    pub fn commit_rename_set(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.renaming_set.take() else {
            return;
        };
        let name = self.set_rename_input.read(cx).text().to_string();
        self.app_state
            .update(cx, |state, cx| state.rename_icon_set(id, name, cx));
        cx.notify();
    }

    /// The set waiting for the user to confirm its deletion.
    pub fn confirming_set_deletion(&self) -> Option<&str> {
        self.confirming_set_deletion.as_deref()
    }

    pub fn request_set_deletion(&mut self, id: &str, cx: &mut Context<Self>) {
        self.confirming_set_deletion = Some(id.to_owned());
        cx.notify();
    }

    pub fn delete_icon_set(&mut self, id: &str, cx: &mut Context<Self>) {
        self.confirming_set_deletion = None;
        let id = id.to_owned();
        self.app_state
            .update(cx, |state, cx| state.delete_icon_set(id, cx));
        cx.notify();
    }

    /// Closes the innermost open prompt of the icon blocks, if there is one.
    pub(super) fn close_icon_prompt(&mut self, cx: &mut Context<Self>) -> bool {
        let closed = self.choosing.take().is_some()
            || self.confirming_removal.take().is_some()
            || self.confirming_set_deletion.take().is_some()
            || self.renaming_set.take().is_some();
        if closed {
            self.icon_error = None;
            cx.notify();
        }
        closed
    }

    pub(super) fn reset_icon_prompts(&mut self) {
        self.choosing = None;
        self.confirming_removal = None;
        self.confirming_set_deletion = None;
        self.renaming_set = None;
    }

    /// The images of the library and "Arquivo…", when `target` is the one being chosen for.
    pub(super) fn render_icon_chooser(
        &mut self,
        target: &IconTarget,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.choosing.as_ref() != Some(target) {
            return None;
        }
        let theme = Theme::get(cx);
        let library = self.app_state.read(cx).icon_library.clone();
        let mut tiles = Vec::with_capacity(library.len());
        for (ix, path) in library.into_iter().enumerate() {
            let name = library_image_name(&path);
            let image = img(path.clone()).size(LIBRARY_IMAGE).flex_none();
            let pill = self.render_action_pill(
                ("icon-chooser-image", ix),
                SettingsFocusKey::ChooserImage(ix),
                name,
                false,
                false,
                window,
                cx,
                move |this, _, cx| this.choose_library_icon(path.clone(), cx),
            );
            tiles.push(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .child(image)
                    .child(pill)
                    .debug_selector(move || format!("icon-chooser-{ix}"))
                    .into_any_element(),
            );
        }
        let file_target = target.clone();
        tiles.push(self.render_action_pill(
            "icon-chooser-file",
            SettingsFocusKey::ChooserFile,
            "Arquivo…",
            false,
            false,
            window,
            cx,
            move |this, _, cx| {
                this.open_icon_picker(IconPickerTarget::Files(Some(file_target.clone())), cx);
            },
        ));
        tiles.push(self.render_action_pill(
            "icon-chooser-cancel",
            SettingsFocusKey::ChooserCancel,
            "Cancelar",
            false,
            false,
            window,
            cx,
            |this, _, cx| {
                this.close_icon_prompt(cx);
            },
        ));
        Some(
            div()
                .flex()
                .flex_col()
                .gap(space::S4)
                .p(space::S8)
                .rounded(radius::CONTROL)
                .bg(theme.surface_raised)
                .child(note("Escolha um ícone", theme.text_muted))
                .child(controls(tiles))
                .debug_selector(|| "icon-chooser".into())
                .into_any_element(),
        )
    }

    pub(super) fn render_extensions_block(
        &mut self,
        prefs: &IconPreferences,
        resolver: &IconResolver,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let extensions: BTreeSet<&String> = prefs
            .extensions
            .keys()
            .chain(prefs.extension_colors.keys())
            .collect();
        let input_handle = self.extension_input.read(cx).focus_handle.clone();
        self.register_focus(&input_handle);
        let add = self.render_action_pill(
            "icon-extension-add",
            SettingsFocusKey::ExtensionAdd,
            "Adicionar",
            false,
            true,
            window,
            cx,
            |this, _, cx| {
                let raw = this.extension_input.read(cx).text().to_string();
                this.add_extension(&raw, cx);
            },
        );
        let input_row = div()
            .flex()
            .items_center()
            .gap(space::S8)
            .child(
                div()
                    .flex_1()
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                        if ev.keystroke.key == "enter" {
                            cx.stop_propagation();
                            let raw = this.extension_input.read(cx).text().to_string();
                            this.add_extension(&raw, cx);
                        }
                    }))
                    .child(self.extension_input.clone()),
            )
            .child(add);
        let mut block = block(&theme, "Ícones por extensão").child(input_row);

        // One being added has no row yet.
        if let Some(IconTarget::Extension(new)) = self.choosing.clone() {
            if !extensions.contains(&new) {
                let target = IconTarget::Extension(new.clone());
                block = block
                    .child(note(format!("Ícone para .{new}"), theme.text))
                    .children(self.render_icon_chooser(&target, window, cx));
            }
        }

        for (ix, extension) in extensions.into_iter().enumerate() {
            let type_key = kwati_core::type_key_for_extension(extension).unwrap_or("file");
            let builtin = IconName::from_key_name(type_key).unwrap_or(IconName::File);
            let source = prefs.extensions.get(extension);
            let color = theme.resolve_icon_color(prefs.color_for(type_key, Some(extension)));
            let shown = resolver.resolve_entry(
                prefs,
                type_key,
                Some(extension),
                (size::ICON / px(1.0)) as u16,
            );
            let mut pills = Vec::new();
            let key = extension.clone();
            pills.push(self.render_action_pill(
                ("icon-ext-builtin", ix),
                SettingsFocusKey::ExtensionBuiltIn(extension.clone()),
                "Integrado",
                matches!(source, Some(IconSource::BuiltIn)),
                false,
                window,
                cx,
                move |this, _, cx| {
                    let _ = this.set_icon_extension_override(&key, Some(IconSource::BuiltIn), cx);
                },
            ));
            if !self.installed_themes.is_empty() {
                let next = self.next_theme_choice(source, prefs.base.as_ref());
                let key = extension.clone();
                pills.push(self.render_action_pill(
                    ("icon-ext-theme", ix),
                    SettingsFocusKey::ExtensionTheme(extension.clone()),
                    "Tema",
                    matches!(source, Some(IconSource::Theme(_))),
                    false,
                    window,
                    cx,
                    move |this, _, cx| {
                        if let Some(name) = next.clone() {
                            let _ = this.set_icon_extension_override(
                                &key,
                                Some(IconSource::Theme(name)),
                                cx,
                            );
                        }
                    },
                ));
            }
            let target = IconTarget::Extension(extension.clone());
            let chosen = target.clone();
            pills.push(self.render_action_pill(
                ("icon-ext-image", ix),
                SettingsFocusKey::ExtensionImage(extension.clone()),
                "Imagem…",
                matches!(source, Some(IconSource::Image(_))),
                false,
                window,
                cx,
                move |this, _, cx| this.open_icon_chooser(chosen.clone(), cx),
            ));
            let key = extension.clone();
            pills.push(self.render_action_pill(
                ("icon-ext-remove", ix),
                SettingsFocusKey::ExtensionRemove(extension.clone()),
                "Remover",
                false,
                false,
                window,
                cx,
                move |this, _, cx| {
                    let _ = this.set_icon_extension_override(&key, None, cx);
                },
            ));
            block = block
                .child(
                    row()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(space::S8)
                                .flex_1()
                                .min_w_0()
                                .child(render_resolved_icon(
                                    &shown,
                                    builtin,
                                    IconMotion::Rest,
                                    size::ICON,
                                    color,
                                ))
                                .child(note(format!(".{extension}"), theme.text))
                                .child(note(source_summary(source), theme.text_muted)),
                        )
                        .child(controls(pills))
                        .debug_selector(move || format!("icon-extension-{ix}")),
                )
                .children(self.render_icon_chooser(&target, window, cx));
        }
        block.into_any_element()
    }

    pub(super) fn render_library_block(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let library = self.app_state.read(cx).icon_library.clone();
        let add = self.render_action_pill(
            "icon-library-add",
            SettingsFocusKey::LibraryAdd,
            "Adicionar…",
            false,
            true,
            window,
            cx,
            |this, _, cx| this.open_icon_picker(IconPickerTarget::Files(None), cx),
        );
        let mut block =
            block(&theme, "Meus ícones").child(div().flex().child(add).child(div().flex_1()));
        if library.is_empty() {
            block = block.child(note("Nenhum ícone adicionado.", theme.text_muted));
        }
        for (ix, path) in library.into_iter().enumerate() {
            let remove_path = path.clone();
            let remove = self.render_action_pill(
                ("icon-library-remove", ix),
                SettingsFocusKey::LibraryRemove(ix),
                "Remover",
                false,
                false,
                window,
                cx,
                move |this, _, cx| this.request_icon_removal(remove_path.clone(), cx),
            );
            block = block.child(
                row()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S8)
                            .flex_1()
                            .min_w_0()
                            .child(img(path.clone()).size(LIBRARY_IMAGE).flex_none())
                            .child(note(library_image_name(&path), theme.text)),
                    )
                    .child(remove)
                    .debug_selector(move || format!("icon-library-{ix}")),
            );
            if self.confirming_removal.as_deref() == Some(path.as_path()) {
                let uses = self
                    .app_state
                    .read(cx)
                    .icon_config
                    .active
                    .uses_of_image(&path)
                    .join(", ");
                let confirmed = path.clone();
                let confirm = self.render_action_pill(
                    "icon-library-confirm",
                    SettingsFocusKey::LibraryConfirm,
                    "Remover mesmo assim",
                    false,
                    false,
                    window,
                    cx,
                    move |this, _, cx| this.remove_library_icon(confirmed.clone(), cx),
                );
                let cancel = self.render_action_pill(
                    "icon-library-cancel",
                    SettingsFocusKey::LibraryCancel,
                    "Cancelar",
                    false,
                    false,
                    window,
                    cx,
                    |this, _, cx| {
                        this.close_icon_prompt(cx);
                    },
                );
                block = block.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(space::S4)
                        .child(note(format!("Em uso por: {uses}."), theme.warning))
                        .child(controls(vec![confirm, cancel]))
                        .debug_selector(|| "icon-library-in-use".into()),
                );
            }
        }
        block.into_any_element()
    }

    pub(super) fn render_sets_block(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let (list, selected) = {
            let state = self.app_state.read(cx);
            (
                state.icon_sets.clone(),
                state.icon_config.selected_set.clone(),
            )
        };
        let input_handle = self.set_name_input.read(cx).focus_handle.clone();
        self.register_focus(&input_handle);
        let save = self.render_action_pill(
            "icon-set-save",
            SettingsFocusKey::SetSave,
            "Salvar como conjunto",
            false,
            true,
            window,
            cx,
            |this, _, cx| {
                let name = this.set_name_input.read(cx).text().to_string();
                this.save_icon_set(&name, cx);
            },
        );
        let input_row = div()
            .flex()
            .items_center()
            .gap(space::S8)
            .child(
                div()
                    .flex_1()
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                        if ev.keystroke.key == "enter" {
                            cx.stop_propagation();
                            let name = this.set_name_input.read(cx).text().to_string();
                            this.save_icon_set(&name, cx);
                        }
                    }))
                    .child(self.set_name_input.clone()),
            )
            .child(save);
        let mut block = block(&theme, "Conjuntos de ícones")
            .child(note(
                "O conjunto em uso vale abaixo das suas escolhas e acima do tema de cores.",
                theme.text_muted,
            ))
            .child(input_row);
        if list.sets.is_empty() {
            block = block.child(note("Nenhum conjunto.", theme.text_muted));
        }
        // A selected set that is gone can still be deselected.
        if let Some(id) = selected
            .as_ref()
            .filter(|id| !list.sets.iter().any(|set| &set.id == *id))
        {
            let clear = self.render_action_pill(
                "icon-set-clear",
                SettingsFocusKey::SetClear,
                "Deixar de usar",
                false,
                false,
                window,
                cx,
                |this, _, cx| this.select_icon_set(None, cx),
            );
            block = block.child(row().child(note(id.clone(), theme.text)).child(clear));
        }
        for (ix, entry) in list.sets.iter().enumerate() {
            let id = entry.id.clone();
            let name = entry.name().to_owned();
            let in_use = selected.as_deref() == Some(id.as_str());
            if self.renaming_set.as_deref() == Some(id.as_str()) {
                block = block.child(self.render_set_rename(window, cx));
                continue;
            }
            let mut pills = Vec::new();
            if entry.file.is_ok() || in_use {
                let chosen = (!in_use).then(|| id.clone());
                pills.push(self.render_action_pill(
                    ("icon-set-use", ix),
                    SettingsFocusKey::SetUse(id.clone()),
                    if in_use { "Em uso" } else { "Usar" },
                    in_use,
                    false,
                    window,
                    cx,
                    move |this, _, cx| this.select_icon_set(chosen.clone(), cx),
                ));
            }
            if entry.file.is_ok() {
                let loaded = id.clone();
                pills.push(self.render_action_pill(
                    ("icon-set-load", ix),
                    SettingsFocusKey::SetLoad(id.clone()),
                    "Carregar",
                    false,
                    false,
                    window,
                    cx,
                    move |this, _, cx| this.load_icon_set(&loaded, cx),
                ));
                let renamed = (id.clone(), name.clone());
                pills.push(self.render_action_pill(
                    ("icon-set-rename", ix),
                    SettingsFocusKey::SetRename(id.clone()),
                    "Renomear",
                    false,
                    false,
                    window,
                    cx,
                    move |this, window, cx| {
                        this.begin_rename_set(&renamed.0, &renamed.1, window, cx)
                    },
                ));
            }
            let deleted = id.clone();
            pills.push(self.render_action_pill(
                ("icon-set-delete", ix),
                SettingsFocusKey::SetDelete(id.clone()),
                "Excluir",
                false,
                false,
                window,
                cx,
                move |this, _, cx| this.request_set_deletion(&deleted, cx),
            ));
            let problem = match &entry.file {
                Ok(set) => set.warnings.join(" "),
                Err(reason) => reason.clone(),
            };
            block = block.child(
                row()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_body().text_color(theme.text).child(name))
                            .when(!problem.is_empty(), |el| {
                                el.child(note(problem, theme.warning))
                            }),
                    )
                    .child(controls(pills))
                    .debug_selector(move || format!("icon-set-{ix}")),
            );
            if self.confirming_set_deletion.as_deref() == Some(id.as_str()) {
                let confirmed = id.clone();
                let confirm = self.render_action_pill(
                    "icon-set-delete-confirm",
                    SettingsFocusKey::SetDeleteConfirm,
                    "Excluir a pasta",
                    false,
                    false,
                    window,
                    cx,
                    move |this, _, cx| this.delete_icon_set(&confirmed, cx),
                );
                let cancel = self.render_action_pill(
                    "icon-set-delete-cancel",
                    SettingsFocusKey::SetDeleteCancel,
                    "Cancelar",
                    false,
                    false,
                    window,
                    cx,
                    |this, _, cx| {
                        this.close_icon_prompt(cx);
                    },
                );
                block = block.child(controls(vec![confirm, cancel]));
            }
        }
        if list.has_more {
            block = block.child(note(
                format!("Há mais conjuntos na pasta; só {MAX_LISTED_ICON_SETS} são listados."),
                theme.text_muted,
            ));
        }
        block.into_any_element()
    }

    fn render_set_rename(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let handle = self.set_rename_input.read(cx).focus_handle.clone();
        self.register_focus(&handle);
        let confirm = self.render_action_pill(
            "icon-set-rename-confirm",
            SettingsFocusKey::SetRenameConfirm,
            "Confirmar",
            false,
            true,
            window,
            cx,
            |this, _, cx| this.commit_rename_set(cx),
        );
        let cancel = self.render_action_pill(
            "icon-set-rename-cancel",
            SettingsFocusKey::SetRenameCancel,
            "Cancelar",
            false,
            false,
            window,
            cx,
            |this, _, cx| {
                this.close_icon_prompt(cx);
            },
        );
        row()
            .child(
                div()
                    .flex_1()
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                        if ev.keystroke.key == "enter" {
                            cx.stop_propagation();
                            this.commit_rename_set(cx);
                        }
                    }))
                    .child(self.set_rename_input.clone()),
            )
            .child(controls(vec![confirm, cancel]))
            .into_any_element()
    }
}
