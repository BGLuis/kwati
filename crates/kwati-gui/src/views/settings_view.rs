//! Grouped, data-driven Settings modal view (#29, #34, #50, #52).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use futures::StreamExt;
use gpui::{
    div, point, prelude::*, px, AnyElement, Context, Entity, FocusHandle, KeyDownEvent,
    MouseButton, PathPromptOptions, ScrollHandle, Subscription, Task, Window,
};
use kwati_core::thumbnail::SUPPORTED_THUMBNAIL_EXTENSIONS;
use kwati_core::{
    list_installed_themes, ExecutableOpenPolicy, FolderSettingsScope, IconGroup, IconSource,
    ListDensity, MotionPreference, Settings, SortColumn, SortDirection, ThemeEntry,
    ThemePreference, ViewMode, BUILT_IN_THEME, DEFAULT_WINDOW_SHEET_TRANSPARENCY_OPACITY,
    DEFAULT_WINDOW_TRANSPARENCY_OPACITY, ICON_TYPE_SPECS, MAX_LISTED_THEMES,
};

use crate::actions::open_with::{
    all_applications_for_picker, applications_for_mime_id, clear_default_application,
    disambiguate_app_label, list_default_associations, set_default_application, AppInfo,
    MimeDefaultEntry,
};

use crate::components::thumbnails::{render_app_icon_slot, AppIconCache};
use crate::components::tooltip::Tooltip;
use crate::components::{
    animated_icon, cycle_focus_handles, icon, modal_card_shell, modal_scrim_color,
    resolve_icon_color, resolved_icon, scroll_handle_scrollbar, ui_button, ui_icon_button,
    ui_option_pill, ui_option_pill_disabled, ui_toggle_control, wrap_modal_card_entrance,
    Ellipsize, IconMotion, IconName, ScrollbarDrag, TextInput, UiButtonTone,
};
use crate::motion::{
    is_reduced_motion, request_frame_if_active, Curve, MotionKind, MotionTracker, INSTANT, QUICK,
    SETTLE,
};
use crate::state::AppState;
use crate::theme::{theme_contrast_warnings, Theme, ThemePalettes};
use crate::tokens::{radius, size, space, Fonts, TextRole};

/// Logical groups in the Settings modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsSectionId {
    General,
    Icons,
    Thumbnails,
    NetworkMounts,
    Remote,
    DefaultApps,
}

/// Stable identifier for every setting row rendered by [`SettingsView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingKey {
    ShowHidden,
    ShowSidebar,
    DefaultSortColumn,
    DefaultSortDirection,
    FoldersFirst,
    HiddenLast,
    GroupItems,
    ViewMode,
    ListDensity,
    FolderSettingsScope,
    Theme,
    MotionPreference,
    ListTimeoutSecs,
    RefreshIntervalSecs,
    RemotePollEnabled,
    RemotePollIntervalSecs,
    RemoteSearchDepth,
    RemoteSearchParallel,
    ThumbnailsEnabled,
    ThumbnailExtensions,
    ThumbnailMaxFileSizeMb,
    ThumbnailRemoteEnabled,
    ExecutableOpenPolicy,
}

/// Control variant rendered for a [`SettingRowSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingControlKind {
    Toggle,
    SortColumn,
    SortDirection,
    ViewMode,
    ListDensity,
    FolderSettingsScope,
    Theme,
    MotionPreference,
    ExecutableOpenPolicy,
    Number {
        min: u32,
        max: u32,
        unit: &'static str,
    },
    Text,
}

/// Declarative definition of a settings row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingRowSpec {
    pub key: SettingKey,
    pub section: SettingsSectionId,
    pub label: &'static str,
    pub description: &'static str,
    pub kind: SettingControlKind,
}

pub const SETTINGS_SECTIONS: &[(SettingsSectionId, &str)] = &[
    (SettingsSectionId::General, "Geral"),
    (SettingsSectionId::Icons, "Ícones"),
    (SettingsSectionId::Thumbnails, "Miniaturas"),
    (SettingsSectionId::NetworkMounts, "Montagens de rede"),
    (SettingsSectionId::Remote, "Remoto"),
    (SettingsSectionId::DefaultApps, "Aplicativos padrão"),
];

pub const SETTINGS_ROWS: &[SettingRowSpec] = &[
    SettingRowSpec {
        key: SettingKey::ShowHidden,
        section: SettingsSectionId::General,
        label: "Mostrar arquivos ocultos (padrão)",
        description: "Exibe arquivos e pastas iniciados por ponto nas pastas sem configuração própria.",
        kind: SettingControlKind::Toggle,
    },
    SettingRowSpec {
        key: SettingKey::ShowSidebar,
        section: SettingsSectionId::General,
        label: "Mostrar barra lateral",
        description: "Exibe locais, favoritos e drives à esquerda da lista (F9).",
        kind: SettingControlKind::Toggle,
    },
    SettingRowSpec {
        key: SettingKey::DefaultSortColumn,
        section: SettingsSectionId::General,
        label: "Ordenação padrão (coluna)",
        description: "Critério principal usado ao listar pastas sem configuração própria.",
        kind: SettingControlKind::SortColumn,
    },
    SettingRowSpec {
        key: SettingKey::DefaultSortDirection,
        section: SettingsSectionId::General,
        label: "Ordenação padrão (direção)",
        description: "Ordem crescente ou decrescente padrão da listagem.",
        kind: SettingControlKind::SortDirection,
    },
    SettingRowSpec {
        key: SettingKey::FoldersFirst,
        section: SettingsSectionId::General,
        label: "Pastas primeiro (padrão)",
        description: "Mantém as pastas agrupadas antes dos arquivos na listagem.",
        kind: SettingControlKind::Toggle,
    },
    SettingRowSpec {
        key: SettingKey::HiddenLast,
        section: SettingsSectionId::General,
        label: "Arquivos ocultos por último (padrão)",
        description: "Move arquivos e pastas ocultos para o final da listagem.",
        kind: SettingControlKind::Toggle,
    },
    SettingRowSpec {
        key: SettingKey::ViewMode,
        section: SettingsSectionId::General,
        label: "Modo de visualização (padrão)",
        description: "Exibe arquivos como detalhes, grade de ícones ou lista compacta por padrão.",
        kind: SettingControlKind::ViewMode,
    },
    SettingRowSpec {
        key: SettingKey::ListDensity,
        section: SettingsSectionId::General,
        label: "Densidade da lista",
        description: "Altura das linhas no modo Detalhes, na lixeira e na busca: 24 px na padrão, 28 px na confortável.",
        kind: SettingControlKind::ListDensity,
    },
    SettingRowSpec {
        key: SettingKey::GroupItems,
        section: SettingsSectionId::General,
        label: "Agrupar itens na grade (padrão)",
        description: "Separa itens em grupos (data, nome, tamanho ou tipo) no modo Grade (Ctrl+G).",
        kind: SettingControlKind::Toggle,
    },
    SettingRowSpec {
        key: SettingKey::FolderSettingsScope,
        section: SettingsSectionId::General,
        label: "Escopo das alterações de pasta",
        description: "Define se mudanças de visualização, ordenação e ocultos valem só na pasta atual ou em todas.",
        kind: SettingControlKind::FolderSettingsScope,
    },
    SettingRowSpec {
        key: SettingKey::Theme,
        section: SettingsSectionId::General,
        label: "Tema",
        description: "Segue o tema claro ou escuro do sistema, ou mantém sempre o mesmo.",
        kind: SettingControlKind::Theme,
    },
    SettingRowSpec {
        key: SettingKey::MotionPreference,
        section: SettingsSectionId::General,
        label: "Animações e movimento",
        description: "Controla movimento e escalas; o modo reduzido mantém apenas cor e opacidade.",
        kind: SettingControlKind::MotionPreference,
    },
    SettingRowSpec {
        key: SettingKey::ThumbnailsEnabled,
        section: SettingsSectionId::Thumbnails,
        label: "Mostrar miniaturas na grade",
        description: "Troca o ícone de imagens e PDFs por uma prévia do conteúdo no modo grade.",
        kind: SettingControlKind::Toggle,
    },
    SettingRowSpec {
        key: SettingKey::ThumbnailExtensions,
        section: SettingsSectionId::Thumbnails,
        label: "Tipos com miniatura",
        description: "Extensões separadas por vírgula (ex.: png, jpg, svg, pdf).",
        kind: SettingControlKind::Text,
    },
    SettingRowSpec {
        key: SettingKey::ThumbnailMaxFileSizeMb,
        section: SettingsSectionId::Thumbnails,
        label: "Tamanho máximo do arquivo",
        description: "Arquivos maiores mantêm o ícone (1–1024).",
        kind: SettingControlKind::Number {
            min: 1,
            max: 1024,
            unit: "MB",
        },
    },
    SettingRowSpec {
        key: SettingKey::ThumbnailRemoteEnabled,
        section: SettingsSectionId::Thumbnails,
        label: "Miniaturas em locais remotos",
        description: "Baixa os arquivos remotos até o tamanho máximo para gerar a miniatura.",
        kind: SettingControlKind::Toggle,
    },
    SettingRowSpec {
        key: SettingKey::ListTimeoutSecs,
        section: SettingsSectionId::NetworkMounts,
        label: "Tempo limite de listagem",
        description: "Segundos até abortar a leitura de uma montagem lenta (1–3600).",
        kind: SettingControlKind::Number {
            min: 1,
            max: 3600,
            unit: "s",
        },
    },
    SettingRowSpec {
        key: SettingKey::RefreshIntervalSecs,
        section: SettingsSectionId::NetworkMounts,
        label: "Intervalo de atualização",
        description: "Frequência de atualização para pastas monitoradas (1–3600).",
        kind: SettingControlKind::Number {
            min: 1,
            max: 3600,
            unit: "s",
        },
    },
    SettingRowSpec {
        key: SettingKey::RemotePollEnabled,
        section: SettingsSectionId::Remote,
        label: "Atualização automática remota",
        description: "Reconsulta a pasta remota aberta enquanto a janela estiver em foco.",
        kind: SettingControlKind::Toggle,
    },
    SettingRowSpec {
        key: SettingKey::RemotePollIntervalSecs,
        section: SettingsSectionId::Remote,
        label: "Intervalo de atualização remota",
        description: "Segundos entre atualizações automáticas remotas (mínimo 10).",
        kind: SettingControlKind::Number {
            min: 10,
            max: 3600,
            unit: "s",
        },
    },
    SettingRowSpec {
        key: SettingKey::RemoteSearchDepth,
        section: SettingsSectionId::Remote,
        label: "Profundidade da busca remota",
        description: "Níveis de subpastas percorridos na busca remota (1–64).",
        kind: SettingControlKind::Number {
            min: 1,
            max: 64,
            unit: "níveis",
        },
    },
    SettingRowSpec {
        key: SettingKey::RemoteSearchParallel,
        section: SettingsSectionId::Remote,
        label: "Requisições paralelas na busca",
        description: "Listagens simultâneas durante a busca remota (1–32).",
        kind: SettingControlKind::Number {
            min: 1,
            max: 32,
            unit: "req",
        },
    },
    SettingRowSpec {
        key: SettingKey::ExecutableOpenPolicy,
        section: SettingsSectionId::DefaultApps,
        label: "Ao abrir arquivos executáveis",
        description: "Define o comportamento padrão ao abrir binários, scripts e AppImages.",
        kind: SettingControlKind::ExecutableOpenPolicy,
    },
];

const SECTION_ROW_HEIGHT: gpui::Pixels = px(26.);

const NUMERIC_KEYS: &[SettingKey] = &[
    SettingKey::ListTimeoutSecs,
    SettingKey::RefreshIntervalSecs,
    SettingKey::RemotePollIntervalSecs,
    SettingKey::RemoteSearchDepth,
    SettingKey::RemoteSearchParallel,
    SettingKey::ThumbnailMaxFileSizeMb,
];

const TEXT_KEYS: &[SettingKey] = &[SettingKey::ThumbnailExtensions];

fn numeric_value(settings: &Settings, key: SettingKey) -> Option<u32> {
    match key {
        SettingKey::ListTimeoutSecs => Some(settings.list_timeout_secs),
        SettingKey::RefreshIntervalSecs => Some(settings.refresh_interval_secs),
        SettingKey::RemotePollIntervalSecs => Some(settings.remote_poll_interval_secs),
        SettingKey::RemoteSearchDepth => Some(settings.remote_search_depth),
        SettingKey::RemoteSearchParallel => Some(settings.remote_search_parallel),
        SettingKey::ThumbnailMaxFileSizeMb => Some(settings.thumbnail_max_file_size_mb),
        _ => None,
    }
}

/// The text a settings input shows for `key`, numeric or free text.
fn input_text(settings: &Settings, key: SettingKey) -> Option<String> {
    match key {
        SettingKey::ThumbnailExtensions => Some(settings.thumbnail_extensions.join(", ")),
        _ => numeric_value(settings, key).map(|v| v.to_string()),
    }
}

fn spec_for(key: SettingKey) -> Option<&'static SettingRowSpec> {
    SETTINGS_ROWS.iter().find(|r| r.key == key)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SettingsMotionKey {
    ModalOpen,
    Toggle(SettingKey),
    HeaderSettingsIcon,
    MimeRefreshIcon,
    Button(usize),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SettingsFocusKey {
    HeaderClose,
    Section(SettingsSectionId),
    Toggle(SettingKey),
    Choice(SettingKey, usize),
    ColorTheme(String),
    BaseFromTheme,
    BaseBuiltIn,
    BaseTheme(usize),
    BaseThemeDir,
    BackgroundImagePick,
    BackgroundImageRemove,
    BackgroundImageOpacityDec,
    BackgroundImageOpacityInc,
    BackgroundImageOpacityMin,
    WindowTransparencyMode(usize),
    WindowTransparencyScope(usize),
    WindowTransparencyOpacityDec,
    WindowTransparencyOpacityInc,
    WindowTransparencyOpacityDefault,
    WindowSheetTransparencyOpacityDec,
    WindowSheetTransparencyOpacityInc,
    WindowSheetTransparencyOpacityDefault,
    GroupInherit(usize),
    GroupBuiltIn(usize),
    GroupTheme(usize),
    GroupImage(usize),
    TypeInherit(usize),
    TypeBuiltIn(usize),
    TypeTheme(usize),
    TypeImage(usize),
    PresetSave,
    PresetApply(usize),
    PresetRename(usize),
    PresetRenameConfirm(usize),
    PresetRenameCancel(usize),
    PresetDelete(usize),
    MimeRefresh,
    MimeClearFilter,
    MimeChange(usize),
    MimeRemove(usize),
    MimePickerToggleAll,
    MimePickerClose,
    MimePickerApp(usize),
    MimePickerOtherApp(usize),
    ResetDefaults,
    FooterClose,
}

fn section_metadata(section: SettingsSectionId) -> (IconName, &'static str) {
    match section {
        SettingsSectionId::General => (
            IconName::Settings,
            "Listagem, visualização padrão e comportamento geral das pastas.",
        ),
        SettingsSectionId::Icons => (
            IconName::Folder,
            "Tema base, ícones por grupo/tipo e presets personalizados.",
        ),
        SettingsSectionId::Thumbnails => (
            IconName::Image,
            "Geração de prévias de imagens, SVGs e PDFs no modo grade.",
        ),
        SettingsSectionId::NetworkMounts => (
            IconName::Drive,
            "Tempo limite e frequência de atualização para montagens locais e de rede.",
        ),
        SettingsSectionId::Remote => (
            IconName::Network,
            "Atualização automática e limites de busca em servidores SFTP/FTP/SMB.",
        ),
        SettingsSectionId::DefaultApps => (
            IconName::OpenWith,
            "Política de executáveis e associações padrão de tipos de arquivo (MIME).",
        ),
    }
}

fn is_general_listing_key(key: SettingKey) -> bool {
    matches!(
        key,
        SettingKey::ShowHidden
            | SettingKey::DefaultSortColumn
            | SettingKey::DefaultSortDirection
            | SettingKey::FoldersFirst
            | SettingKey::HiddenLast
    )
}

#[derive(Debug, Clone)]
enum IconPickerTarget {
    Group(IconGroup),
    Type(String),
    ThemeDir,
}

struct MimePickerState {
    mime: String,
    loading: bool,
    loading_all: bool,
    show_all: bool,
    apps_for_mime: Vec<AppInfo>,
    all_apps: Option<Vec<AppInfo>>,
    error: Option<String>,
    generation: u64,
    apps_task: Option<Task<()>>,
    all_apps_task: Option<Task<()>>,
}

const SAMPLE_PREVIEW_ICONS: &[(IconName, &str)] = &[
    (IconName::Folder, "Pasta"),
    (IconName::FolderDownloads, "Downloads"),
    (IconName::FileImage, "Imagem"),
    (IconName::FilePdf, "PDF"),
    (IconName::FileCode, "Código"),
    (IconName::FileArchive, "Arquivo"),
    (IconName::FileAudio, "Áudio"),
    (IconName::File, "Outro"),
];

pub struct SettingsView {
    pub app_state: Entity<AppState>,
    pub focus_handle: FocusHandle,
    active_section: SettingsSectionId,
    scroll_handle: ScrollHandle,
    scroll_drag: Rc<RefCell<ScrollbarDrag>>,
    inputs: HashMap<SettingKey, Entity<TextInput>>,
    last_input_texts: HashMap<SettingKey, String>,
    errors: HashMap<SettingKey, String>,
    icon_error: Option<String>,
    frame_bg_error: Option<String>,
    installed_themes: Vec<String>,
    preset_name_input: Entity<TextInput>,
    preset_rename_input: Entity<TextInput>,
    renaming_preset: Option<String>,
    focus_handles: HashMap<SettingsFocusKey, FocusHandle>,
    focus_order: Vec<FocusHandle>,
    picker_task: Option<Task<()>>,
    mime_associations: Vec<MimeDefaultEntry>,
    mime_associations_loaded: bool,
    mime_associations_loading: bool,
    mime_associations_error: Option<String>,
    mime_associations_notice: Option<String>,
    mime_filter_input: Entity<TextInput>,
    mime_generation: u64,
    mime_task: Option<Task<()>>,
    mime_picker: Option<MimePickerState>,
    mime_picker_generation: u64,
    app_icons: AppIconCache,
    app_icon_inflight: Vec<String>,
    app_icon_task: Option<Task<()>>,
    motion: MotionTracker<SettingsMotionKey>,
    last_open: bool,
    is_syncing: bool,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let initial = app_state.read(cx).settings.clone();
        let last_open = app_state.read(cx).settings_open;
        let mut inputs = HashMap::new();
        let mut last_input_texts = HashMap::new();
        let mut subscriptions = Vec::new();

        for &key in NUMERIC_KEYS.iter().chain(TEXT_KEYS) {
            let val = input_text(&initial, key).unwrap_or_default();
            last_input_texts.insert(key, val.clone());
            let input = cx.new(|cx| {
                let mut field = TextInput::with_placeholder("", cx);
                field.set_text(val, cx);
                field
            });
            let sub = cx.observe(&input, move |this, input, cx| {
                if this.is_syncing {
                    return;
                }
                let text = input.read(cx).text().to_string();
                if this.last_input_texts.get(&key) == Some(&text) {
                    return;
                }
                this.last_input_texts.insert(key, text.clone());
                let _ = this.apply_input_text(key, &text, cx);
            });
            inputs.insert(key, input);
            subscriptions.push(sub);
        }

        let preset_name_input = cx.new(|cx| TextInput::with_placeholder("Nome do preset", cx));
        let preset_rename_input = cx.new(|cx| TextInput::with_placeholder("Novo nome", cx));
        let mime_filter_input =
            cx.new(|cx| TextInput::with_placeholder("Filtrar por MIME ou aplicativo…", cx));
        let mime_filter_sub = cx.observe(&mime_filter_input, |_, _, cx| {
            cx.notify();
        });
        subscriptions.push(mime_filter_sub);

        let state_sub = cx.observe(&app_state, |this, app_state, cx| {
            let open = app_state.read(cx).settings_open;
            if open && !this.last_open {
                let now = Instant::now();
                this.errors.clear();
                this.icon_error = None;
                this.frame_bg_error = None;
                this.renaming_preset = None;
                this.mime_associations_error = None;
                this.mime_associations_notice = None;
                this.installed_themes = list_installed_themes();
                app_state.update(cx, |state, cx| state.refresh_color_themes(cx));
                this.sync_inputs_from_state(cx);
                if this.active_section == SettingsSectionId::DefaultApps {
                    this.ensure_mime_associations_loaded(cx);
                }
                this.motion.set_immediate(
                    SettingsMotionKey::ModalOpen,
                    0.0,
                    MotionKind::MovementOrScale,
                );
                this.motion.trigger_pulse(
                    SettingsMotionKey::HeaderSettingsIcon,
                    QUICK,
                    MotionKind::MovementOrScale,
                    now,
                );
            } else if !open && this.last_open {
                this.cancel_mime_tasks();
            }
            this.last_open = open;
            cx.notify();
        });
        subscriptions.push(state_sub);

        Self {
            app_state,
            focus_handle: cx.focus_handle(),
            active_section: SettingsSectionId::General,
            scroll_handle: ScrollHandle::new(),
            scroll_drag: Rc::new(RefCell::new(ScrollbarDrag::default())),
            inputs,
            last_input_texts,
            errors: HashMap::new(),
            icon_error: None,
            frame_bg_error: None,
            installed_themes: list_installed_themes(),
            preset_name_input,
            preset_rename_input,
            renaming_preset: None,
            focus_handles: HashMap::new(),
            focus_order: Vec::new(),
            picker_task: None,
            mime_associations: Vec::new(),
            mime_associations_loaded: false,
            mime_associations_loading: false,
            mime_associations_error: None,
            mime_associations_notice: None,
            mime_filter_input,
            mime_generation: 0,
            mime_task: None,
            mime_picker: None,
            mime_picker_generation: 0,
            app_icons: AppIconCache::default(),
            app_icon_inflight: Vec::new(),
            app_icon_task: None,
            motion: MotionTracker::new(),
            last_open,
            is_syncing: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn active_section(&self) -> SettingsSectionId {
        self.active_section
    }

    pub fn select_section(&mut self, section: SettingsSectionId, cx: &mut Context<Self>) {
        if self.active_section != section {
            self.active_section = section;
            self.scroll_handle.set_offset(point(px(0.), px(0.)));
            if section == SettingsSectionId::DefaultApps {
                self.ensure_mime_associations_loaded(cx);
            }
            cx.notify();
        }
    }

    pub fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.scroll_handle.scroll_to_bottom();
        cx.notify();
    }

    pub fn is_open(&self, cx: &gpui::App) -> bool {
        self.app_state.read(cx).settings_open
    }

    pub fn open(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.errors.clear();
        self.icon_error = None;
        self.frame_bg_error = None;
        self.renaming_preset = None;
        self.mime_associations_error = None;
        self.mime_associations_notice = None;
        self.installed_themes = list_installed_themes();
        self.app_state.update(cx, |state, cx| {
            state.open_settings();
            state.refresh_color_themes(cx);
            cx.notify();
        });
        self.sync_inputs_from_state(cx);
        if self.active_section == SettingsSectionId::DefaultApps {
            self.ensure_mime_associations_loaded(cx);
        }
        self.motion.set_immediate(
            SettingsMotionKey::ModalOpen,
            0.0,
            MotionKind::MovementOrScale,
        );
        self.motion.trigger_pulse(
            SettingsMotionKey::HeaderSettingsIcon,
            QUICK,
            MotionKind::MovementOrScale,
            now,
        );
        self.last_open = true;
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.errors.clear();
        self.icon_error = None;
        self.frame_bg_error = None;
        self.renaming_preset = None;
        self.cancel_mime_tasks();
        self.sync_inputs_from_state(cx);
        self.app_state.update(cx, |state, cx| {
            state.close_settings();
            cx.notify();
        });
        self.last_open = false;
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, _cx: &mut Context<Self>) {
        self.focus_handle.focus(window);
    }

    pub fn field_error(&self, key: SettingKey) -> Option<&str> {
        self.errors.get(&key).map(String::as_str)
    }

    pub fn icon_error(&self) -> Option<&str> {
        self.icon_error.as_deref()
    }

    pub fn frame_background_warning(&self, cx: &gpui::App) -> Option<String> {
        self.frame_bg_error.clone().or_else(|| {
            self.app_state
                .read(cx)
                .frame_background_warning()
                .map(|w| w.message.clone())
        })
    }

    pub fn installed_themes(&self) -> &[String] {
        &self.installed_themes
    }

    /// Overrides the detected system themes list (for platform-independent view tests).
    pub fn set_installed_themes_for_test(&mut self, themes: Vec<String>, cx: &mut Context<Self>) {
        self.installed_themes = themes;
        cx.notify();
    }

    pub fn preset_name_input(&self) -> &Entity<TextInput> {
        &self.preset_name_input
    }

    pub fn preset_rename_input(&self) -> &Entity<TextInput> {
        &self.preset_rename_input
    }

    pub fn renaming_preset(&self) -> Option<&str> {
        self.renaming_preset.as_deref()
    }

    pub fn focus_handles_count(&self) -> usize {
        self.focus_order.len()
    }

    /// Gives the keyboard to the "Do tema" pill of the icons, once it has been drawn.
    #[doc(hidden)]
    pub fn focus_icon_base_from_theme(&self, window: &mut Window) {
        if let Some(handle) = self.focus_handles.get(&SettingsFocusKey::BaseFromTheme) {
            handle.focus(window);
        }
    }

    /// The id of the colour theme card that has the keyboard, if one has it.
    pub fn focused_color_theme(&self, window: &Window) -> Option<&str> {
        self.focus_handles
            .iter()
            .find_map(|(key, handle)| match key {
                SettingsFocusKey::ColorTheme(id) if handle.is_focused(window) => Some(id.as_str()),
                _ => None,
            })
    }

    pub fn is_valid_icon_image_path(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png") || ext.eq_ignore_ascii_case("svg"))
    }

    pub fn input_entity(&self, key: SettingKey) -> Option<&Entity<TextInput>> {
        self.inputs.get(&key)
    }

    /// Synchronizes all text inputs with the currently saved `AppState::settings`.
    pub fn sync_inputs_from_state(&mut self, cx: &mut Context<Self>) {
        let settings = self.app_state.read(cx).settings.clone();
        self.is_syncing = true;
        for &key in NUMERIC_KEYS.iter().chain(TEXT_KEYS) {
            if let (Some(input), Some(text)) = (self.inputs.get(&key), input_text(&settings, key)) {
                self.last_input_texts.insert(key, text.clone());
                input.update(cx, |field, cx| {
                    if field.text() != text {
                        field.set_text(text, cx);
                    }
                });
            }
        }
        self.is_syncing = false;
    }

    /// Updates a numeric text input and validates/persists it immediately.
    pub fn set_numeric_input(
        &mut self,
        key: SettingKey,
        raw: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.last_input_texts.insert(key, raw.to_string());
        if let Some(input) = self.inputs.get(&key) {
            self.is_syncing = true;
            input.update(cx, |field, cx| field.set_text(raw.to_string(), cx));
            self.is_syncing = false;
        }
        self.apply_numeric_text(key, raw, cx)
    }

    /// Updates a free-text input and validates/persists it immediately.
    pub fn set_text_input(
        &mut self,
        key: SettingKey,
        raw: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.last_input_texts.insert(key, raw.to_string());
        if let Some(input) = self.inputs.get(&key) {
            self.is_syncing = true;
            input.update(cx, |field, cx| field.set_text(raw.to_string(), cx));
            self.is_syncing = false;
        }
        self.apply_input_text(key, raw, cx)
    }

    fn apply_input_text(
        &mut self,
        key: SettingKey,
        raw: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !TEXT_KEYS.contains(&key) {
            return self.apply_numeric_text(key, raw, cx);
        }
        let result = self.app_state.update(cx, |state, _| match key {
            SettingKey::ThumbnailExtensions => state.update_settings(|s| {
                s.set_thumbnail_extensions(raw).map_err(|unsupported| {
                    format!(
                        "Sem suporte a miniatura: {}. Use: {}.",
                        unsupported.join(", "),
                        SUPPORTED_THUMBNAIL_EXTENSIONS.join(", ")
                    )
                })
            }),
            _ => Ok(()),
        });
        self.record_input_result(key, result, cx)
    }

    fn apply_numeric_text(
        &mut self,
        key: SettingKey,
        raw: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(spec) = spec_for(key) else {
            return Err("Configuração desconhecida.".into());
        };
        let SettingControlKind::Number { min, max, .. } = spec.kind else {
            return Err("Campo não numérico.".into());
        };

        let trimmed = raw.trim();
        let parsed = match trimmed.parse::<u32>() {
            Ok(v) if (min..=max).contains(&v) => v,
            Ok(_) | Err(_) => {
                let msg = format!("Informe um número inteiro entre {min} e {max}.");
                self.errors.insert(key, msg.clone());
                if let Some(input) = self.inputs.get(&key).cloned() {
                    input.update(cx, |field, cx| field.trigger_shake(cx));
                }
                cx.notify();
                return Err(msg);
            }
        };

        let result = self.app_state.update(cx, |state, _| match key {
            SettingKey::ListTimeoutSecs => state.set_list_timeout_secs(parsed),
            SettingKey::RefreshIntervalSecs => state
                .update_settings(|s| s.set_refresh_interval_secs(parsed).map_err(str::to_owned)),
            SettingKey::RemotePollIntervalSecs => {
                let enabled = state.settings.remote_poll_enabled;
                state.set_remote_poll(enabled, parsed)
            }
            SettingKey::RemoteSearchDepth => {
                let parallel = state.settings.remote_search_parallel;
                state.set_remote_search_limits(parsed, parallel)
            }
            SettingKey::RemoteSearchParallel => {
                let depth = state.settings.remote_search_depth;
                state.set_remote_search_limits(depth, parsed)
            }
            SettingKey::ThumbnailMaxFileSizeMb => state.update_settings(|s| {
                s.set_thumbnail_max_file_size_mb(parsed)
                    .map_err(str::to_owned)
            }),
            _ => Ok(()),
        });
        self.record_input_result(key, result, cx)
    }

    fn record_input_result(
        &mut self,
        key: SettingKey,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match result {
            Ok(()) => {
                self.app_state.update(cx, |_, cx| cx.notify());
                self.errors.remove(&key);
                if let Some(input) = self.inputs.get(&key).cloned() {
                    input.update(cx, |field, cx| field.set_invalid(false, cx));
                }
                cx.notify();
                Ok(())
            }
            Err(err) => {
                self.errors.insert(key, err.clone());
                if let Some(input) = self.inputs.get(&key).cloned() {
                    input.update(cx, |field, cx| field.trigger_shake(cx));
                }
                cx.notify();
                Err(err)
            }
        }
    }

    pub fn toggle_bool_setting(
        &mut self,
        key: SettingKey,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, _| match key {
            SettingKey::ShowHidden => {
                let next = !state.settings.show_hidden;
                state.update_settings(|s| {
                    s.show_hidden = next;
                    Ok(())
                })?;
                state.set_show_hidden(next);
                Ok(())
            }
            SettingKey::ShowSidebar => {
                let next = !state.settings.show_sidebar;
                state.update_settings(|s| {
                    s.show_sidebar = next;
                    Ok(())
                })?;
                state.set_sidebar_open(next);
                Ok(())
            }
            SettingKey::FoldersFirst => {
                let next = !state.settings.folders_first;
                state.set_folders_first(next);
                Ok(())
            }
            SettingKey::HiddenLast => {
                let next = !state.settings.hidden_last;
                state.set_hidden_last(next);
                Ok(())
            }
            SettingKey::GroupItems => {
                let next = !state.settings.group_items;
                state.set_group_items(next);
                Ok(())
            }
            SettingKey::RemotePollEnabled => {
                let next = !state.settings.remote_poll_enabled;
                let interval = state.settings.remote_poll_interval_secs;
                state.set_remote_poll(next, interval)
            }
            SettingKey::ThumbnailsEnabled => state.update_settings(|s| {
                s.thumbnails_enabled = !s.thumbnails_enabled;
                Ok(())
            }),
            SettingKey::ThumbnailRemoteEnabled => state.update_settings(|s| {
                s.thumbnail_remote_enabled = !s.thumbnail_remote_enabled;
                Ok(())
            }),
            _ => Err("Configuração booleana inválida.".into()),
        });
        match &res {
            Ok(()) => {
                self.app_state.update(cx, |_, cx| cx.notify());
                self.errors.remove(&key);
            }
            Err(err) => {
                self.errors.insert(key, err.clone());
            }
        }
        cx.notify();
        res
    }

    pub fn set_sort_column(
        &mut self,
        column: SortColumn,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            let dir = state.settings.default_sort.direction;
            state.update_settings(|s| {
                s.default_sort.column = column;
                Ok(())
            })?;
            state.set_sort(column, dir);
            cx.notify();
            Ok(())
        });
        cx.notify();
        res
    }

    pub fn set_sort_direction(
        &mut self,
        direction: SortDirection,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            let col = state.settings.default_sort.column;
            state.update_settings(|s| {
                s.default_sort.direction = direction;
                Ok(())
            })?;
            state.set_sort(col, direction);
            cx.notify();
            Ok(())
        });
        cx.notify();
        res
    }

    pub fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.set_view_mode(mode);
            cx.notify();
            Ok(())
        });
        cx.notify();
        res
    }

    pub fn set_folder_settings_scope(
        &mut self,
        scope: FolderSettingsScope,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            cx.notify();
            state.set_folder_settings_scope(scope)
        });
        cx.notify();
        res
    }

    pub fn set_list_density(
        &mut self,
        density: ListDensity,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.update_settings(|s| {
                s.list_density = density;
                Ok(())
            })?;
            cx.notify();
            Ok(())
        });
        cx.notify();
        res
    }

    pub fn set_theme(
        &mut self,
        theme: ThemePreference,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.update_settings(|s| {
                s.theme.mode = theme;
                Ok(())
            })?;
            cx.notify();
            Ok(())
        });
        cx.notify();
        res
    }

    pub fn set_color_theme(&mut self, name: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let res = self
            .app_state
            .update(cx, |state, cx| state.set_color_theme(name, cx));
        cx.notify();
        res
    }

    pub fn set_motion_preference(
        &mut self,
        pref: MotionPreference,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            cx.notify();
            state.update_settings(|s| {
                s.motion_preference = pref;
                Ok(())
            })
        });
        cx.notify();
        res
    }

    pub fn set_executable_open_policy(
        &mut self,
        policy: ExecutableOpenPolicy,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self
            .app_state
            .update(cx, |state, _| state.set_executable_open_policy(policy));
        match &res {
            Ok(()) => {
                self.errors.remove(&SettingKey::ExecutableOpenPolicy);
            }
            Err(err) => {
                self.errors
                    .insert(SettingKey::ExecutableOpenPolicy, err.clone());
            }
        }
        cx.notify();
        res
    }

    pub fn mime_associations(&self) -> &[MimeDefaultEntry] {
        &self.mime_associations
    }

    pub fn is_mime_associations_loading(&self) -> bool {
        self.mime_associations_loading
    }

    pub fn mime_associations_error(&self) -> Option<&str> {
        self.mime_associations_error.as_deref()
    }

    pub fn mime_filter_input(&self) -> &Entity<TextInput> {
        &self.mime_filter_input
    }

    fn cancel_mime_tasks(&mut self) {
        self.mime_generation = self.mime_generation.wrapping_add(1);
        self.mime_task = None;
        self.mime_associations_loading = false;
        self.close_mime_picker_internal();
    }

    fn close_mime_picker_internal(&mut self) {
        self.mime_picker_generation = self.mime_picker_generation.wrapping_add(1);
        self.mime_picker = None;
    }

    fn ensure_mime_associations_loaded(&mut self, cx: &mut Context<Self>) {
        if !self.mime_associations_loaded && !self.mime_associations_loading {
            self.reload_mime_associations(cx);
        }
    }

    pub fn reload_mime_associations(&mut self, cx: &mut Context<Self>) {
        self.mime_generation = self.mime_generation.wrapping_add(1);
        let generation = self.mime_generation;
        self.mime_associations_loading = true;
        self.mime_associations_error = None;
        self.motion.trigger_pulse(
            SettingsMotionKey::MimeRefreshIcon,
            QUICK,
            MotionKind::MovementOrScale,
            Instant::now(),
        );
        self.mime_task = Some(cx.spawn(async move |this, cx| {
            let entries = cx
                .background_executor()
                .spawn(async move { list_default_associations() })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.mime_generation != generation {
                    return;
                }
                view.mime_task = None;
                view.mime_associations_loading = false;
                view.mime_associations_loaded = true;
                let refs = entries.iter().map(|e| e.icon.clone()).collect();
                view.mime_associations = entries;
                view.schedule_app_icons(refs, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn schedule_app_icons(&mut self, refs: Vec<Option<String>>, cx: &mut Context<Self>) {
        if !self.app_icon_inflight.is_empty() {
            let old = std::mem::take(&mut self.app_icon_inflight);
            self.app_icons.release_loading(&old);
        }
        let missing = self.app_icons.take_missing(refs);
        if missing.is_empty() {
            return;
        }
        self.app_icon_inflight = missing.clone();
        let gen = self.app_icons.next_generation();
        let mut rx = AppIconCache::decode_batched(missing, gen);
        self.app_icon_task = Some(cx.spawn(async move |this, cx| {
            while let Some(batch) = rx.next().await {
                let updated = this
                    .update(cx, |view, cx| {
                        view.app_icons.insert_batch(batch, cx);
                        cx.notify();
                    })
                    .is_ok();
                if !updated {
                    break;
                }
            }
            let _ = this.update(cx, |view, _| {
                let remaining = std::mem::take(&mut view.app_icon_inflight);
                view.app_icons.release_loading(&remaining);
                view.app_icon_task = None;
            });
        }));
    }

    pub fn open_mime_picker(&mut self, mime: String, cx: &mut Context<Self>) {
        if self.mime_picker.as_ref().is_some_and(|p| p.mime == mime) {
            self.close_mime_picker(cx);
            return;
        }
        self.mime_picker_generation = self.mime_picker_generation.wrapping_add(1);
        let generation = self.mime_picker_generation;
        let query_mime = mime.clone();
        let apps_task = cx.spawn(async move |this, cx| {
            let apps = cx
                .background_executor()
                .spawn(async move { applications_for_mime_id(&query_mime, true) })
                .await;
            let _ = this.update(cx, |view, cx| {
                let Some(picker) = view.mime_picker.as_mut() else {
                    return;
                };
                if picker.generation != generation {
                    return;
                }
                picker.apps_task = None;
                picker.loading = false;
                let refs: Vec<Option<String>> = apps.iter().map(|a| a.icon_name.clone()).collect();
                picker.apps_for_mime = apps;
                view.schedule_app_icons(refs, cx);
                cx.notify();
            });
        });
        self.mime_picker = Some(MimePickerState {
            mime,
            loading: true,
            loading_all: false,
            show_all: false,
            apps_for_mime: Vec::new(),
            all_apps: None,
            error: None,
            generation,
            apps_task: Some(apps_task),
            all_apps_task: None,
        });
        cx.notify();
    }

    pub fn close_mime_picker(&mut self, cx: &mut Context<Self>) {
        self.close_mime_picker_internal();
        cx.notify();
    }

    pub fn toggle_mime_picker_show_all(&mut self, cx: &mut Context<Self>) {
        let Some(picker) = self.mime_picker.as_mut() else {
            return;
        };
        picker.show_all = !picker.show_all;
        if picker.show_all && picker.all_apps.is_none() && !picker.loading_all {
            let generation = picker.generation;
            picker.loading_all = true;
            let task = cx.spawn(async move |this, cx| {
                let apps = cx
                    .background_executor()
                    .spawn(async move { all_applications_for_picker(false) })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    let Some(picker) = view.mime_picker.as_mut() else {
                        return;
                    };
                    if picker.generation != generation {
                        return;
                    }
                    picker.all_apps_task = None;
                    picker.loading_all = false;
                    let refs: Vec<Option<String>> = picker
                        .apps_for_mime
                        .iter()
                        .chain(apps.iter())
                        .map(|a| a.icon_name.clone())
                        .collect();
                    picker.all_apps = Some(apps);
                    view.schedule_app_icons(refs, cx);
                    cx.notify();
                });
            });
            picker.all_apps_task = Some(task);
        }
        cx.notify();
    }

    pub fn assign_mime_default(
        &mut self,
        mime: String,
        desktop_id: String,
        app_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.mime_generation = self.mime_generation.wrapping_add(1);
        let generation = self.mime_generation;
        self.mime_associations_loading = true;
        self.mime_associations_error = None;
        self.mime_associations_notice = None;
        if let Some(picker) = self.mime_picker.as_mut() {
            if picker.mime == mime {
                picker.error = None;
            }
        }
        let mime_bg = mime.clone();
        let desktop_bg = desktop_id.clone();
        let display_name = app_name.unwrap_or_else(|| desktop_id.clone());
        self.mime_task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    set_default_application(&mime_bg, &desktop_bg)?;
                    Ok::<_, std::io::Error>(list_default_associations())
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.mime_generation != generation {
                    return;
                }
                view.mime_task = None;
                view.mime_associations_loading = false;
                match outcome {
                    Ok(entries) => {
                        let refs = entries.iter().map(|e| e.icon.clone()).collect();
                        view.mime_associations = entries;
                        view.mime_associations_loaded = true;
                        view.mime_associations_error = None;
                        if view.mime_picker.as_ref().is_some_and(|p| p.mime == mime) {
                            view.close_mime_picker_internal();
                        }
                        view.schedule_app_icons(refs, cx);
                        let msg = format!("Padrão de {mime} definido como {display_name}.");
                        view.mime_associations_notice = Some(msg.clone());
                        view.app_state
                            .update(cx, |state, _| state.set_completion_status(msg));
                    }
                    Err(err) => {
                        let msg = format!("Não foi possível alterar o padrão de {mime}: {err}");
                        if let Some(picker) = view.mime_picker.as_mut() {
                            if picker.mime == mime {
                                picker.error = Some(msg.clone());
                            }
                        }
                        view.mime_associations_error = Some(msg.clone());
                        view.app_state.update(cx, |state, _| state.set_status(msg));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn clear_mime_default(&mut self, mime: String, cx: &mut Context<Self>) {
        self.mime_generation = self.mime_generation.wrapping_add(1);
        let generation = self.mime_generation;
        self.mime_associations_loading = true;
        self.mime_associations_error = None;
        self.mime_associations_notice = None;
        let mime_bg = mime.clone();
        self.mime_task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    clear_default_application(&mime_bg)?;
                    Ok::<_, std::io::Error>(list_default_associations())
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.mime_generation != generation {
                    return;
                }
                view.mime_task = None;
                view.mime_associations_loading = false;
                match outcome {
                    Ok(entries) => {
                        view.mime_associations = entries;
                        view.mime_associations_loaded = true;
                        view.mime_associations_error = None;
                        if view.mime_picker.as_ref().is_some_and(|p| p.mime == mime) {
                            view.close_mime_picker_internal();
                        }
                        let msg = format!("Associação padrão removida para {mime}.");
                        view.mime_associations_notice = Some(msg.clone());
                        view.app_state
                            .update(cx, |state, _| state.set_completion_status(msg));
                    }
                    Err(err) => {
                        let msg = format!("Não foi possível remover o padrão de {mime}: {err}");
                        view.mime_associations_error = Some(msg.clone());
                        view.app_state.update(cx, |state, _| state.set_status(msg));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn set_window_transparency(
        &mut self,
        enabled: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.set_window_transparency(enabled, window, cx)
        });
        cx.notify();
        res
    }

    pub fn set_window_transparency_opacity(
        &mut self,
        opacity: Option<f32>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.set_window_transparency_opacity(opacity, cx)
        });
        cx.notify();
        res
    }

    pub fn step_window_transparency_opacity(
        &mut self,
        delta: f32,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let current = self
            .app_state
            .read(cx)
            .settings
            .effective_window_transparency_opacity();
        let next = ((current + delta) * 20.0).round() / 20.0;
        self.set_window_transparency_opacity(Some(next.clamp(0.0, 1.0)), cx)
    }

    pub fn set_window_sheet_transparency(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.set_window_sheet_transparency(enabled, cx)
        });
        cx.notify();
        res
    }

    pub fn set_window_sheet_transparency_opacity(
        &mut self,
        opacity: Option<f32>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.set_window_sheet_transparency_opacity(opacity, cx)
        });
        cx.notify();
        res
    }

    pub fn step_window_sheet_transparency_opacity(
        &mut self,
        delta: f32,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let current = self
            .app_state
            .read(cx)
            .settings
            .effective_window_sheet_transparency_opacity();
        let next = ((current + delta) * 20.0).round() / 20.0;
        self.set_window_sheet_transparency_opacity(Some(next.clamp(0.0, 1.0)), cx)
    }

    pub fn set_background_image(
        &mut self,
        path: Option<PathBuf>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.frame_bg_error = None;
        let res = self
            .app_state
            .update(cx, |state, cx| state.set_background_image(path, window, cx));
        if let Err(err) = &res {
            self.frame_bg_error = Some(err.clone());
        }
        cx.notify();
        res
    }

    pub fn set_background_image_opacity(
        &mut self,
        opacity: Option<f32>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let theme = Theme::get(cx);
        let res = self.app_state.update(cx, |state, cx| {
            state.set_background_image_opacity(opacity, &theme, cx)
        });
        cx.notify();
        res
    }

    pub fn step_background_image_opacity(
        &mut self,
        delta: f32,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let theme = Theme::get(cx);
        let (min_safe, current) = {
            let state = self.app_state.read(cx);
            (
                state.min_frame_overlay_opacity(&theme),
                state.effective_frame_overlay_opacity(&theme),
            )
        };
        let next = (current + delta).clamp(min_safe, 1.0);
        let target = if delta < 0.0 && (next - min_safe).abs() < 1e-4 {
            None
        } else {
            Some(next)
        };
        self.set_background_image_opacity(target, cx)
    }

    fn open_background_image_picker(&mut self, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Selecionar imagem de fundo da moldura".into()),
        };
        let rx = cx.prompt_for_paths(options);
        self.picker_task = Some(cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| match outcome {
                Ok(Ok(Some(paths))) => {
                    if let Some(chosen) = paths.into_iter().next() {
                        let _ = view.set_background_image(Some(chosen), None, cx);
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(_)) | Err(_) => {
                    view.frame_bg_error =
                        Some("Não foi possível abrir o seletor de arquivos do sistema.".into());
                    cx.notify();
                }
            });
        }));
    }

    pub fn reset_to_defaults(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.reset_settings()?;
            state.reset_icon_preferences()?;
            state.sync_frame_background(window, cx);
            let defaults = state.settings.clone();
            state.set_show_hidden(defaults.show_hidden);
            state.set_sort(
                defaults.default_sort.column,
                defaults.default_sort.direction,
            );
            state.set_view_mode(defaults.view_mode);
            cx.notify();
            Ok(())
        });
        if res.is_ok() {
            self.errors.clear();
            self.icon_error = None;
            self.frame_bg_error = None;
            self.renaming_preset = None;
            self.sync_inputs_from_state(cx);
        }
        cx.notify();
        res
    }

    pub fn clear_icon_base(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.clear_icon_base()?;
            cx.notify();
            Ok(())
        });
        self.record_icon_result(&res);
        cx.notify();
        res
    }

    pub fn set_icon_base(
        &mut self,
        source: IconSource,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.set_icon_base(source)?;
            cx.notify();
            Ok(())
        });
        self.record_icon_result(&res);
        cx.notify();
        res
    }

    pub fn set_icon_group_override(
        &mut self,
        group: IconGroup,
        source: Option<IconSource>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.set_icon_group_override(group, source)?;
            cx.notify();
            Ok(())
        });
        self.record_icon_result(&res);
        cx.notify();
        res
    }

    pub fn set_icon_type_override(
        &mut self,
        type_key: &str,
        source: Option<IconSource>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.set_icon_type_override(type_key, source)?;
            cx.notify();
            Ok(())
        });
        self.record_icon_result(&res);
        cx.notify();
        res
    }

    pub fn save_icon_preset(&mut self, name: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.save_icon_preset(name)?;
            cx.notify();
            Ok(())
        });
        self.record_icon_result(&res);
        if res.is_ok() {
            self.preset_name_input
                .update(cx, |input, cx| input.set_text(String::new(), cx));
        }
        cx.notify();
        res
    }

    pub fn apply_icon_preset(&mut self, name: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.apply_icon_preset(name)?;
            cx.notify();
            Ok(())
        });
        self.record_icon_result(&res);
        cx.notify();
        res
    }

    pub fn rename_icon_preset(
        &mut self,
        old_name: &str,
        new_name: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let res = self.app_state.update(cx, |state, cx| {
            state.rename_icon_preset(old_name, new_name)?;
            cx.notify();
            Ok(())
        });
        self.record_icon_result(&res);
        if res.is_ok() {
            self.renaming_preset = None;
        }
        cx.notify();
        res
    }

    pub fn delete_icon_preset(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        let res: Result<bool, String> = self.app_state.update(cx, |state, cx| {
            let deleted = state.delete_icon_preset(name)?;
            cx.notify();
            Ok(deleted)
        });
        match &res {
            Ok(_) => {
                self.icon_error = None;
                if self.renaming_preset.as_deref() == Some(name) {
                    self.renaming_preset = None;
                }
            }
            Err(err) => self.icon_error = Some(err.clone()),
        }
        cx.notify();
        res
    }

    fn begin_rename_preset(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.renaming_preset = Some(name.to_string());
        let text = name.to_string();
        self.preset_rename_input.update(cx, |input, cx| {
            input.set_text(text, cx);
        });
        self.preset_rename_input.read(cx).focus_handle.focus(window);
        cx.notify();
    }

    fn commit_rename_preset(&mut self, cx: &mut Context<Self>) {
        let Some(old_name) = self.renaming_preset.clone() else {
            return;
        };
        let new_name = self.preset_rename_input.read(cx).text().to_string();
        let _ = self.rename_icon_preset(&old_name, &new_name, cx);
    }

    fn cancel_rename_preset(&mut self, cx: &mut Context<Self>) {
        self.renaming_preset = None;
        self.icon_error = None;
        cx.notify();
    }

    fn record_icon_result(&mut self, res: &Result<(), String>) {
        match res {
            Ok(()) => self.icon_error = None,
            Err(err) => self.icon_error = Some(err.clone()),
        }
    }

    fn next_theme_choice(
        &self,
        current: Option<&IconSource>,
        base: Option<&IconSource>,
    ) -> Option<String> {
        if self.installed_themes.is_empty() {
            return None;
        }
        if let Some(IconSource::Theme(cur)) = current {
            if let Some(idx) = self.installed_themes.iter().position(|t| t == cur) {
                let next = (idx + 1) % self.installed_themes.len();
                return Some(self.installed_themes[next].clone());
            }
        }
        if let Some(IconSource::Theme(base_theme)) = base {
            if self.installed_themes.iter().any(|t| t == base_theme) {
                return Some(base_theme.clone());
            }
        }
        Some(self.installed_themes[0].clone())
    }

    fn open_icon_picker(&mut self, target: IconPickerTarget, cx: &mut Context<Self>) {
        let options = match target {
            IconPickerTarget::ThemeDir => PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Selecionar pasta do tema de ícones".into()),
            },
            IconPickerTarget::Group(_) | IconPickerTarget::Type(_) => PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Selecionar ícone (PNG ou SVG)".into()),
            },
        };
        let rx = cx.prompt_for_paths(options);
        self.picker_task = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |view, cx| match target {
                IconPickerTarget::ThemeDir => {
                    if chosen.join("index.theme").is_file() {
                        let _ = view.set_icon_base(
                            IconSource::Theme(chosen.to_string_lossy().into_owned()),
                            cx,
                        );
                    } else {
                        view.icon_error =
                            Some("A pasta selecionada não contém index.theme.".into());
                        cx.notify();
                    }
                }
                IconPickerTarget::Group(group) => {
                    if Self::is_valid_icon_image_path(&chosen) {
                        let _ = view.set_icon_group_override(
                            group,
                            Some(IconSource::Image(chosen)),
                            cx,
                        );
                    } else {
                        view.icon_error = Some("Selecione uma imagem PNG ou SVG.".into());
                        cx.notify();
                    }
                }
                IconPickerTarget::Type(key) => {
                    if Self::is_valid_icon_image_path(&chosen) {
                        let _ =
                            view.set_icon_type_override(&key, Some(IconSource::Image(chosen)), cx);
                    } else {
                        view.icon_error = Some("Selecione uma imagem PNG ou SVG.".into());
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn ensure_focus_handle(
        &mut self,
        key: SettingsFocusKey,
        cx: &mut Context<Self>,
    ) -> FocusHandle {
        self.focus_handles
            .entry(key)
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    fn register_focus(&mut self, handle: &FocusHandle) {
        self.focus_order.push(handle.clone());
    }

    fn cycle_focus(&self, reverse: bool, window: &mut Window) {
        cycle_focus_handles(&self.focus_order, reverse, window);
    }

    fn step_section(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let len = SETTINGS_SECTIONS.len() as isize;
        let cur = SETTINGS_SECTIONS
            .iter()
            .position(|(id, _)| *id == self.active_section)
            .unwrap_or(0) as isize;
        let next_ix = (cur + delta).rem_euclid(len) as usize;
        let next_id = SETTINGS_SECTIONS[next_ix].0;
        self.select_section(next_id, cx);
        let handle = self.ensure_focus_handle(SettingsFocusKey::Section(next_id), cx);
        handle.focus(window);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "tab" => {
                cx.stop_propagation();
                self.cycle_focus(event.keystroke.modifiers.shift, window);
                cx.notify();
            }
            "escape" => {
                cx.stop_propagation();
                if self.renaming_preset.is_some() {
                    self.cancel_rename_preset(cx);
                } else if self.active_section == SettingsSectionId::DefaultApps
                    && self.mime_picker.is_some()
                {
                    self.close_mime_picker(cx);
                } else {
                    self.close(cx);
                }
            }
            key @ ("up" | "down") => {
                let on_sidebar = SETTINGS_SECTIONS.iter().any(|(id, _)| {
                    self.focus_handles
                        .get(&SettingsFocusKey::Section(*id))
                        .is_some_and(|h| h.is_focused(window))
                });
                if on_sidebar {
                    cx.stop_propagation();
                    self.step_section(if key == "up" { -1 } else { 1 }, window, cx);
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_choice_group<T: Copy + PartialEq + 'static>(
        &mut self,
        key: SettingKey,
        current: T,
        choices: Vec<(T, &'static str)>,
        wrap: bool,
        window: &Window,
        cx: &mut Context<Self>,
        on_select: impl Fn(&mut Self, T, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let entity = cx.entity();
        let on_select = Rc::new(on_select);
        let mut pills = Vec::with_capacity(choices.len());

        // A theme of one mode leaves nothing to choose.
        let disabled =
            key == SettingKey::Theme && self.app_state.read(cx).theme_palettes().one_mode;

        for (ix, (value, label)) in choices.into_iter().enumerate() {
            if disabled {
                pills.push(
                    ui_option_pill_disabled(
                        ("setting-choice", (key as usize) * 16 + ix),
                        label,
                        current == value,
                        &theme,
                    )
                    .debug_selector(move || format!("theme-mode-disabled-{ix}")),
                );
                continue;
            }
            let handle = self.ensure_focus_handle(SettingsFocusKey::Choice(key, ix), cx);
            self.register_focus(&handle);
            let focused = handle.is_focused(window);
            let selected = current == value;
            let entity = entity.clone();
            let on_select = Rc::clone(&on_select);

            pills.push(ui_option_pill(
                ("setting-choice", (key as usize) * 16 + ix),
                label,
                selected,
                focused,
                &handle,
                &theme,
                move |_, cx| {
                    entity.update(cx, |this, cx| {
                        on_select(this, value, cx);
                    });
                },
            ));
        }

        let row = div().flex().items_center().gap(space::S4);
        if wrap {
            row.flex_wrap()
                .justify_end()
                .children(pills)
                .into_any_element()
        } else {
            row.children(pills).into_any_element()
        }
    }

    fn render_row(
        &mut self,
        spec: &SettingRowSpec,
        now: Instant,
        reduced: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);
        let settings = self.app_state.read(cx).settings.clone();
        let error = self.errors.get(&spec.key).cloned();

        let control = match spec.kind {
            SettingControlKind::Toggle => {
                let active = match spec.key {
                    SettingKey::ShowHidden => settings.show_hidden,
                    SettingKey::ShowSidebar => settings.show_sidebar,
                    SettingKey::FoldersFirst => settings.folders_first,
                    SettingKey::HiddenLast => settings.hidden_last,
                    SettingKey::GroupItems => settings.group_items,
                    SettingKey::RemotePollEnabled => settings.remote_poll_enabled,
                    SettingKey::ThumbnailsEnabled => settings.thumbnails_enabled,
                    SettingKey::ThumbnailRemoteEnabled => settings.thumbnail_remote_enabled,
                    _ => false,
                };
                let key = spec.key;
                let slide_t = self.motion.step_scalar(
                    SettingsMotionKey::Toggle(key),
                    if active { 1.0 } else { 0.0 },
                    if active { 1.0 } else { 0.0 },
                    QUICK,
                    Curve::Spring,
                    MotionKind::OpacityOrColor,
                    now,
                    reduced,
                );
                let press_t = self
                    .motion
                    .pulse_progress(&SettingsMotionKey::Button(key as usize), now, reduced)
                    .map_or(0.0, |p| (p * std::f32::consts::PI).sin());
                let handle = self.ensure_focus_handle(SettingsFocusKey::Toggle(key), cx);
                self.register_focus(&handle);
                let focused = handle.is_focused(window);
                let entity = cx.entity();

                ui_toggle_control(
                    ("setting-toggle-row", key as usize),
                    ("setting-toggle", key as usize),
                    active,
                    slide_t,
                    press_t,
                    &handle,
                    focused,
                    &theme,
                    reduced,
                    move |_, cx| {
                        entity.update(cx, |this, cx| {
                            this.motion.trigger_pulse(
                                SettingsMotionKey::Button(key as usize),
                                INSTANT,
                                MotionKind::MovementOrScale,
                                Instant::now(),
                            );
                            let _ = this.toggle_bool_setting(key, cx);
                        });
                    },
                )
                .into_any_element()
            }
            SettingControlKind::SortColumn => self.render_choice_group(
                spec.key,
                settings.default_sort.column,
                vec![
                    (SortColumn::Name, "Nome"),
                    (SortColumn::Size, "Tamanho"),
                    (SortColumn::Date, "Modificado"),
                    (SortColumn::Created, "Criado em"),
                    (SortColumn::Accessed, "Acessado"),
                    (SortColumn::Type, "Tipo"),
                ],
                true,
                window,
                cx,
                |this, col, cx| {
                    let _ = this.set_sort_column(col, cx);
                },
            ),
            SettingControlKind::SortDirection => self.render_choice_group(
                spec.key,
                settings.default_sort.direction,
                vec![
                    (SortDirection::Ascending, "Crescente"),
                    (SortDirection::Descending, "Decrescente"),
                ],
                false,
                window,
                cx,
                |this, dir, cx| {
                    let _ = this.set_sort_direction(dir, cx);
                },
            ),
            SettingControlKind::ViewMode => self.render_choice_group(
                spec.key,
                settings.view_mode,
                vec![
                    (ViewMode::Details, "Detalhes"),
                    (ViewMode::Grid, "Grade"),
                    (ViewMode::CompactList, "Compacto"),
                ],
                false,
                window,
                cx,
                |this, mode, cx| {
                    let _ = this.set_view_mode(mode, cx);
                },
            ),
            SettingControlKind::ListDensity => self.render_choice_group(
                spec.key,
                settings.list_density,
                vec![
                    (ListDensity::Compact, "Padrão"),
                    (ListDensity::Comfortable, "Confortável"),
                ],
                false,
                window,
                cx,
                |this, density, cx| {
                    let _ = this.set_list_density(density, cx);
                },
            ),
            SettingControlKind::FolderSettingsScope => self.render_choice_group(
                spec.key,
                settings.folder_settings_scope,
                vec![
                    (FolderSettingsScope::PerFolder, "Pasta atual"),
                    (FolderSettingsScope::AllFolders, "Todas as pastas"),
                ],
                false,
                window,
                cx,
                |this, scope, cx| {
                    let _ = this.set_folder_settings_scope(scope, cx);
                },
            ),
            SettingControlKind::Theme => self.render_choice_group(
                spec.key,
                settings.theme.mode,
                vec![
                    (ThemePreference::System, "Sistema"),
                    (ThemePreference::Light, "Claro"),
                    (ThemePreference::Dark, "Escuro"),
                ],
                false,
                window,
                cx,
                |this, theme, cx| {
                    let _ = this.set_theme(theme, cx);
                },
            ),
            SettingControlKind::MotionPreference => self.render_choice_group(
                spec.key,
                settings.motion_preference,
                vec![
                    (MotionPreference::System, "Automático"),
                    (MotionPreference::Full, "Completo"),
                    (MotionPreference::Reduced, "Reduzido"),
                ],
                false,
                window,
                cx,
                |this, pref, cx| {
                    let _ = this.set_motion_preference(pref, cx);
                },
            ),
            SettingControlKind::ExecutableOpenPolicy => self.render_choice_group(
                spec.key,
                self.app_state.read(cx).executable_open_policy(),
                vec![
                    (ExecutableOpenPolicy::Ask, "Perguntar"),
                    (ExecutableOpenPolicy::Run, "Executar"),
                    (ExecutableOpenPolicy::OpenWithDefault, "Abrir com padrão"),
                ],
                true,
                window,
                cx,
                |this, policy, cx| {
                    let _ = this.set_executable_open_policy(policy, cx);
                },
            ),
            SettingControlKind::Number { unit, .. } => {
                let input = self.inputs.get(&spec.key).cloned();
                if let Some(field) = &input {
                    self.register_focus(&field.read(cx).focus_handle);
                }
                div()
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .children(input.map(|field| div().w(px(76.)).text_data(&fonts).child(field)))
                    .child(div().text_label().text_color(theme.text_muted).child(unit))
                    .into_any_element()
            }
            SettingControlKind::Text => {
                let input = self.inputs.get(&spec.key).cloned();
                if let Some(field) = &input {
                    self.register_focus(&field.read(cx).focus_handle);
                }
                div()
                    .children(input.map(|field| div().w(px(220.)).text_data(&fonts).child(field)))
                    .into_any_element()
            }
        };

        div()
            .flex()
            .flex_col()
            .gap(space::S4)
            .py(space::S8)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(space::S12)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(space::S2)
                            .child(div().text_body().text_color(theme.text).child(spec.label))
                            .child(
                                div()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child(spec.description),
                            ),
                    )
                    .child(control),
            )
            .when_some(error, |el, msg| {
                el.child(div().text_label().text_color(theme.danger).child(msg))
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_action_pill(
        &mut self,
        id: impl Into<gpui::ElementId>,
        focus_key: SettingsFocusKey,
        label: impl Into<gpui::SharedString>,
        active: bool,
        primary: bool,
        window: &Window,
        cx: &mut Context<Self>,
        on_activate: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let handle = self.ensure_focus_handle(focus_key, cx);
        self.register_focus(&handle);
        let focused = handle.is_focused(window);
        let entity = cx.entity();

        if primary {
            ui_button(
                id,
                label,
                UiButtonTone::Primary,
                &handle,
                focused,
                &theme,
                move |window, cx| {
                    entity.update(cx, |this, cx| on_activate(this, window, cx));
                },
            )
            .into_any_element()
        } else {
            ui_option_pill(
                id,
                label,
                active,
                focused,
                &handle,
                &theme,
                move |window, cx| {
                    entity.update(cx, |this, cx| on_activate(this, window, cx));
                },
            )
            .into_any_element()
        }
    }

    fn render_icons_section(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx);
        let (prefs, chosen_base, theme_icons, presets, resolver) = {
            let state = self.app_state.read(cx);
            (
                state.icon_preferences().into_owned(),
                state.icon_config.active.base.clone(),
                state.theme_icons().cloned(),
                state.icon_config.presets.clone(),
                state.icon_resolver.clone(),
            )
        };
        let installed_themes = self.installed_themes.clone();
        let has_themes = !installed_themes.is_empty();

        // 1. Base source row
        let from_theme = self.render_action_pill(
            "icon-base-from-theme",
            SettingsFocusKey::BaseFromTheme,
            "Do tema",
            chosen_base.is_none(),
            false,
            window,
            cx,
            |this, _, cx| {
                let _ = this.clear_icon_base(cx);
            },
        );
        let mut base_buttons = vec![
            div()
                .debug_selector(|| "icon-base-from-theme".into())
                .child(from_theme)
                .into_any_element(),
            self.render_action_pill(
                "icon-base-builtin",
                SettingsFocusKey::BaseBuiltIn,
                "Integrado",
                chosen_base == Some(IconSource::BuiltIn),
                false,
                window,
                cx,
                |this, _, cx| {
                    let _ = this.set_icon_base(IconSource::BuiltIn, cx);
                },
            ),
        ];
        for (ix, theme_name) in installed_themes.iter().enumerate() {
            let t_name = theme_name.clone();
            let selected =
                matches!(&chosen_base, Some(IconSource::Theme(cur)) if cur == theme_name);
            base_buttons.push(self.render_action_pill(
                ("icon-base-theme", ix),
                SettingsFocusKey::BaseTheme(ix),
                theme_name.clone(),
                selected,
                false,
                window,
                cx,
                move |this, _, cx| {
                    let _ = this.set_icon_base(IconSource::Theme(t_name.clone()), cx);
                },
            ));
        }
        let custom_theme_active = matches!(
            &chosen_base,
            Some(IconSource::Theme(cur)) if !installed_themes.iter().any(|t| t == cur)
        );
        base_buttons.push(self.render_action_pill(
            "icon-base-theme-dir",
            SettingsFocusKey::BaseThemeDir,
            "Pasta de tema…",
            custom_theme_active,
            false,
            window,
            cx,
            |this, _, cx| {
                this.open_icon_picker(IconPickerTarget::ThemeDir, cx);
            },
        ));

        let base_row = div()
            .flex()
            .flex_col()
            .gap(space::S8)
            .py(space::S8)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(space::S8)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(space::S2)
                            .child(div().text_body().text_color(theme.text).child("Origem base"))
                            .child(
                                div()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child(match &chosen_base {
                                        None => format!(
                                            "Atual: Do tema de cores ({})",
                                            source_summary(Some(
                                                theme_icons.as_ref().unwrap_or(&IconSource::BuiltIn)
                                            ))
                                        ),
                                        Some(_) if !has_themes => "Nenhum tema do sistema encontrado; use Integrado, Pasta de tema… ou imagens.".to_string(),
                                        Some(base) => {
                                            format!("Atual: {}", source_summary(Some(base)))
                                        }
                                    }),
                            ),
                    ),
            )
            .child(div().flex().flex_wrap().gap(space::S4).children(base_buttons));

        // 2. Live preview row
        let preview_items = SAMPLE_PREVIEW_ICONS.iter().map(|&(builtin, label)| {
            let color = resolve_icon_color(builtin.key_name(), &prefs, &theme);
            div()
                .flex()
                .items_center()
                .gap(space::S4)
                .px(space::S8)
                .py(space::S4)
                .rounded(radius::CONTROL)
                .bg(theme.surface)
                .border_1()
                .border_color(theme.border)
                .child(resolved_icon(
                    builtin,
                    IconMotion::Rest,
                    size::ICON,
                    color,
                    &prefs,
                    &resolver,
                ))
                .child(div().text_label().text_color(theme.text_muted).child(label))
        });

        let preview_row = div()
            .flex()
            .flex_col()
            .gap(space::S4)
            .py(space::S8)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_label()
                    .text_color(theme.text_muted)
                    .child("Pré-visualização"),
            )
            .child(
                div()
                    .p(space::S8)
                    .rounded(radius::CONTROL)
                    .bg(theme.surface_raised)
                    .flex()
                    .flex_wrap()
                    .gap(space::S8)
                    .children(preview_items),
            );

        // 3. Group overrides list
        let mut group_rows = Vec::with_capacity(IconGroup::ALL.len());
        for (ix, &group) in IconGroup::ALL.iter().enumerate() {
            let override_src = prefs.groups.get(&group);
            let rep = representative_icon_for_group(group);
            let color = prefs
                .group_colors
                .get(&group)
                .copied()
                .or(prefs.base_color)
                .map(|c| theme.resolve_icon_color(c).into())
                .unwrap_or_else(|| resolve_icon_color(rep.key_name(), &prefs, &theme));
            let mut controls = vec![
                self.render_action_pill(
                    ("icon-grp-inherit", ix),
                    SettingsFocusKey::GroupInherit(ix),
                    "Herdar",
                    override_src.is_none(),
                    false,
                    window,
                    cx,
                    move |this, _, cx| {
                        let _ = this.set_icon_group_override(group, None, cx);
                    },
                ),
                self.render_action_pill(
                    ("icon-grp-builtin", ix),
                    SettingsFocusKey::GroupBuiltIn(ix),
                    "Integrado",
                    matches!(override_src, Some(IconSource::BuiltIn)),
                    false,
                    window,
                    cx,
                    move |this, _, cx| {
                        let _ = this.set_icon_group_override(group, Some(IconSource::BuiltIn), cx);
                    },
                ),
            ];
            if has_themes {
                let next_theme = self.next_theme_choice(override_src, prefs.base.as_ref());
                controls.push(self.render_action_pill(
                    ("icon-grp-theme", ix),
                    SettingsFocusKey::GroupTheme(ix),
                    "Tema",
                    matches!(override_src, Some(IconSource::Theme(_))),
                    false,
                    window,
                    cx,
                    move |this, _, cx| {
                        if let Some(name) = next_theme.clone() {
                            let _ = this.set_icon_group_override(
                                group,
                                Some(IconSource::Theme(name)),
                                cx,
                            );
                        }
                    },
                ));
            }
            controls.push(self.render_action_pill(
                ("icon-grp-image", ix),
                SettingsFocusKey::GroupImage(ix),
                "Imagem…",
                matches!(override_src, Some(IconSource::Image(_))),
                false,
                window,
                cx,
                move |this, _, cx| {
                    this.open_icon_picker(IconPickerTarget::Group(group), cx);
                },
            ));

            group_rows.push(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(space::S8)
                    .py(space::S4)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S8)
                            .flex_1()
                            .min_w_0()
                            .child(resolved_icon(
                                rep,
                                IconMotion::Rest,
                                size::ICON,
                                color,
                                &prefs,
                                &resolver,
                            ))
                            .child(
                                div()
                                    .text_body()
                                    .text_color(theme.text)
                                    .child(group.label()),
                            )
                            .child(
                                div()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child(source_summary(override_src)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .children(controls),
                    ),
            );
        }

        let groups_block = div()
            .flex()
            .flex_col()
            .gap(space::S4)
            .py(space::S8)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_label()
                    .text_color(theme.text_muted)
                    .child("Substituições por grupo"),
            )
            .children(group_rows);

        // 4. Per-type overrides list
        let mut type_rows = Vec::with_capacity(ICON_TYPE_SPECS.len());
        for (ix, spec) in ICON_TYPE_SPECS.iter().enumerate() {
            let builtin = IconName::from_key_name(spec.key).unwrap_or(IconName::File);
            let color = resolve_icon_color(spec.key, &prefs, &theme);
            let override_src = prefs.types.get(spec.key);
            let type_key = spec.key;

            let mut controls = vec![
                self.render_action_pill(
                    ("icon-type-inherit", ix),
                    SettingsFocusKey::TypeInherit(ix),
                    "Herdar",
                    override_src.is_none(),
                    false,
                    window,
                    cx,
                    move |this, _, cx| {
                        let _ = this.set_icon_type_override(type_key, None, cx);
                    },
                ),
                self.render_action_pill(
                    ("icon-type-builtin", ix),
                    SettingsFocusKey::TypeBuiltIn(ix),
                    "Integrado",
                    matches!(override_src, Some(IconSource::BuiltIn)),
                    false,
                    window,
                    cx,
                    move |this, _, cx| {
                        let _ =
                            this.set_icon_type_override(type_key, Some(IconSource::BuiltIn), cx);
                    },
                ),
            ];
            if has_themes {
                let next_theme = self.next_theme_choice(override_src, prefs.base.as_ref());
                controls.push(self.render_action_pill(
                    ("icon-type-theme", ix),
                    SettingsFocusKey::TypeTheme(ix),
                    "Tema",
                    matches!(override_src, Some(IconSource::Theme(_))),
                    false,
                    window,
                    cx,
                    move |this, _, cx| {
                        if let Some(name) = next_theme.clone() {
                            let _ = this.set_icon_type_override(
                                type_key,
                                Some(IconSource::Theme(name)),
                                cx,
                            );
                        }
                    },
                ));
            }
            controls.push(self.render_action_pill(
                ("icon-type-image", ix),
                SettingsFocusKey::TypeImage(ix),
                "Imagem…",
                matches!(override_src, Some(IconSource::Image(_))),
                false,
                window,
                cx,
                move |this, _, cx| {
                    this.open_icon_picker(IconPickerTarget::Type(type_key.to_string()), cx);
                },
            ));

            type_rows.push(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(space::S8)
                    .py(space::S2)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S8)
                            .flex_1()
                            .min_w_0()
                            .child(resolved_icon(
                                builtin,
                                IconMotion::Rest,
                                size::ICON,
                                color,
                                &prefs,
                                &resolver,
                            ))
                            .child(div().text_body().text_color(theme.text).child(spec.label))
                            .child(
                                div()
                                    .px(space::S4)
                                    .py(px(1.))
                                    .rounded(radius::PART)
                                    .bg(theme.surface_raised)
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child(spec.group.label()),
                            )
                            .child(
                                div()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child(source_summary(override_src)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .children(controls),
                    ),
            );
        }

        let types_block = div()
            .flex()
            .flex_col()
            .gap(space::S4)
            .py(space::S8)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_label()
                    .text_color(theme.text_muted)
                    .child("Substituições por tipo"),
            )
            .children(type_rows);

        // 5. Presets block
        let preset_input_handle = self.preset_name_input.read(cx).focus_handle.clone();
        self.register_focus(&preset_input_handle);
        let save_btn = self.render_action_pill(
            "icon-preset-save",
            SettingsFocusKey::PresetSave,
            "Salvar preset",
            false,
            true,
            window,
            cx,
            |this, _, cx| {
                let name = this.preset_name_input.read(cx).text().to_string();
                let _ = this.save_icon_preset(&name, cx);
            },
        );

        let mut preset_rows = Vec::new();
        let renaming = self.renaming_preset.clone();
        for (ix, name) in presets.keys().enumerate() {
            let preset_name = name.clone();
            if renaming.as_deref() == Some(name.as_str()) {
                let rename_handle = self.preset_rename_input.read(cx).focus_handle.clone();
                self.register_focus(&rename_handle);
                let confirm_btn = self.render_action_pill(
                    ("icon-preset-rename-confirm", ix),
                    SettingsFocusKey::PresetRenameConfirm(ix),
                    "Confirmar",
                    false,
                    true,
                    window,
                    cx,
                    |this, _, cx| {
                        this.commit_rename_preset(cx);
                    },
                );
                let cancel_btn = self.render_action_pill(
                    ("icon-preset-rename-cancel", ix),
                    SettingsFocusKey::PresetRenameCancel(ix),
                    "Cancelar",
                    false,
                    false,
                    window,
                    cx,
                    |this, _, cx| {
                        this.cancel_rename_preset(cx);
                    },
                );
                preset_rows.push(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(space::S8)
                        .py(space::S4)
                        .child(
                            div()
                                .flex_1()
                                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                                    if ev.keystroke.key == "enter" {
                                        cx.stop_propagation();
                                        this.commit_rename_preset(cx);
                                    } else if ev.keystroke.key == "escape" {
                                        cx.stop_propagation();
                                        this.cancel_rename_preset(cx);
                                    }
                                }))
                                .child(self.preset_rename_input.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(space::S4)
                                .child(confirm_btn)
                                .child(cancel_btn),
                        )
                        .into_any_element(),
                );
            } else {
                let apply_name = preset_name.clone();
                let rename_name = preset_name.clone();
                let delete_name = preset_name.clone();
                let apply_btn = self.render_action_pill(
                    ("icon-preset-apply", ix),
                    SettingsFocusKey::PresetApply(ix),
                    "Aplicar",
                    false,
                    false,
                    window,
                    cx,
                    move |this, _, cx| {
                        let _ = this.apply_icon_preset(&apply_name, cx);
                    },
                );
                let rename_btn = self.render_action_pill(
                    ("icon-preset-rename", ix),
                    SettingsFocusKey::PresetRename(ix),
                    "Renomear",
                    false,
                    false,
                    window,
                    cx,
                    move |this, window, cx| {
                        this.begin_rename_preset(&rename_name, window, cx);
                    },
                );
                let delete_btn = self.render_action_pill(
                    ("icon-preset-delete", ix),
                    SettingsFocusKey::PresetDelete(ix),
                    "Excluir",
                    false,
                    false,
                    window,
                    cx,
                    move |this, _, cx| {
                        let _ = this.delete_icon_preset(&delete_name, cx);
                    },
                );
                preset_rows.push(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(space::S8)
                        .py(space::S4)
                        .child(div().text_body().text_color(theme.text).child(preset_name))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(space::S4)
                                .child(apply_btn)
                                .child(rename_btn)
                                .child(delete_btn),
                        )
                        .into_any_element(),
                );
            }
        }

        let presets_block = div()
            .flex()
            .flex_col()
            .gap(space::S8)
            .py(space::S8)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_label()
                    .text_color(theme.text_muted)
                    .child("Presets salvos"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .child(
                        div()
                            .flex_1()
                            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                                if ev.keystroke.key == "enter" {
                                    cx.stop_propagation();
                                    let name = this.preset_name_input.read(cx).text().to_string();
                                    let _ = this.save_icon_preset(&name, cx);
                                }
                            }))
                            .child(self.preset_name_input.clone()),
                    )
                    .child(save_btn),
            )
            .when(preset_rows.is_empty(), |el| {
                el.child(
                    div()
                        .text_label()
                        .text_color(theme.text_muted)
                        .child("Nenhum preset salvo."),
                )
            })
            .children(preset_rows);

        div()
            .flex()
            .flex_col()
            .gap(space::S4)
            .child(base_row)
            .child(preview_row)
            .child(groups_block)
            .child(types_block)
            .child(presets_block)
            .when_some(self.icon_error.clone(), |el, msg| {
                el.child(div().text_label().text_color(theme.danger).child(msg))
            })
            .into_any_element()
    }

    fn render_default_apps_section(
        &mut self,
        now: Instant,
        reduced: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);

        let policy_row = spec_for(SettingKey::ExecutableOpenPolicy)
            .map(|spec| self.render_row(spec, now, reduced, window, cx));

        let filter_raw = self.mime_filter_input.read(cx).text().to_string();
        let filter_query = filter_raw.trim().to_lowercase();
        let has_filter = !filter_query.is_empty();

        let total_count = self.mime_associations.len();
        let missing_count = self.mime_associations.iter().filter(|e| e.missing).count();
        let conflict_count = self
            .mime_associations
            .iter()
            .filter(|e| e.candidate_count > 1)
            .count();

        let filtered_entries: Vec<MimeDefaultEntry> = self
            .mime_associations
            .iter()
            .filter(|entry| {
                if !has_filter {
                    return true;
                }
                entry.mime.to_lowercase().contains(&filter_query)
                    || entry.desktop_id.to_lowercase().contains(&filter_query)
                    || entry
                        .app_name
                        .as_deref()
                        .is_some_and(|n| n.to_lowercase().contains(&filter_query))
                    || entry
                        .executable
                        .as_deref()
                        .is_some_and(|e| e.to_lowercase().contains(&filter_query))
            })
            .cloned()
            .collect();

        let refresh_handle = self.ensure_focus_handle(SettingsFocusKey::MimeRefresh, cx);
        self.register_focus(&refresh_handle);
        let refresh_focused = refresh_handle.is_focused(window);
        let refresh_motion = self
            .motion
            .pulse_progress(&SettingsMotionKey::MimeRefreshIcon, now, reduced)
            .map_or(IconMotion::Rest, IconMotion::Pulse);
        let entity_refresh = cx.entity();
        let entity_refresh_key = entity_refresh.clone();
        let is_loading = self.mime_associations_loading;

        let refresh_btn = div()
            .id("settings-mime-refresh")
            .debug_selector(|| "settings-mime-refresh".into())
            .track_focus(&refresh_handle)
            .px(space::S8)
            .py(space::S4)
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(if refresh_focused {
                theme.accent
            } else {
                theme.border
            })
            .bg(theme.surface_raised)
            .flex()
            .items_center()
            .gap(space::S4)
            .text_label()
            .text_color(theme.text)
            .cursor_pointer()
            .hover(|s| s.bg(theme.border))
            .when(is_loading, |el| el.opacity(0.65))
            .child(animated_icon(
                IconName::Refresh,
                refresh_motion,
                theme.text_muted,
            ))
            .child(if is_loading {
                "Atualizando…"
            } else {
                "Atualizar"
            })
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                entity_refresh.update(cx, |this, cx| this.reload_mime_associations(cx));
            })
            .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    entity_refresh_key.update(cx, |this, cx| this.reload_mime_associations(cx));
                }
            });

        let filter_handle = self.mime_filter_input.read(cx).focus_handle.clone();
        self.register_focus(&filter_handle);

        let show_clear_in_bar = has_filter && !filtered_entries.is_empty();
        let clear_filter_btn = has_filter.then(|| {
            self.render_action_pill(
                "settings-mime-clear-filter",
                SettingsFocusKey::MimeClearFilter,
                "Limpar filtro",
                false,
                false,
                window,
                cx,
                |this, _, cx| {
                    this.mime_filter_input
                        .update(cx, |input, cx| input.clear(cx));
                    cx.notify();
                },
            )
        });
        let (bar_clear_btn, empty_clear_btn) = if show_clear_in_bar {
            (clear_filter_btn, None)
        } else {
            (None, clear_filter_btn)
        };

        let mut summary_parts = Vec::new();
        if self.mime_associations_loaded {
            summary_parts.push(if total_count == 1 {
                "1 associação".to_string()
            } else {
                format!("{total_count} associações")
            });
            if missing_count > 0 {
                summary_parts.push(if missing_count == 1 {
                    "1 ausente".to_string()
                } else {
                    format!("{missing_count} ausentes")
                });
            }
            if conflict_count > 0 {
                summary_parts.push(if conflict_count == 1 {
                    "1 com várias opções".to_string()
                } else {
                    format!("{conflict_count} com várias opções")
                });
            }
        }
        let summary_text = summary_parts.join(" · ");

        let list_content: AnyElement = if !self.mime_associations_loaded && is_loading {
            div()
                .py(space::S16)
                .text_body()
                .text_color(theme.text_muted)
                .child("Carregando associações de tipos de arquivo…")
                .into_any_element()
        } else if total_count == 0 {
            div()
                .py(space::S16)
                .flex()
                .flex_col()
                .gap(space::S4)
                .child(
                    div()
                        .text_body()
                        .text_color(theme.text)
                        .child("Nenhuma associação padrão configurada."),
                )
                .child(
                    div()
                        .text_label()
                        .text_color(theme.text_muted)
                        .child(
                            "As associações definidas via \"Abrir com\" aparecem aqui para ajuste ou remoção.",
                        ),
                )
                .into_any_element()
        } else if filtered_entries.is_empty() {
            div()
                .py(space::S16)
                .flex()
                .items_center()
                .justify_between()
                .gap(space::S12)
                .child(
                    div()
                        .text_body()
                        .text_color(theme.text_muted)
                        .child("Nenhuma associação corresponde ao filtro informado."),
                )
                .children(empty_clear_btn)
                .into_any_element()
        } else {
            let mut rows = Vec::with_capacity(filtered_entries.len());
            for (ix, entry) in filtered_entries.iter().enumerate() {
                rows.push(self.render_mime_association_row(ix, entry, &fonts, window, cx));
            }
            div().flex().flex_col().children(rows).into_any_element()
        };

        let notice = self.mime_associations_notice.clone();
        let error = self.mime_associations_error.clone();

        div()
            .flex()
            .flex_col()
            .gap(space::S12)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .child(
                        div()
                            .text_label()
                            .text_color(theme.accent)
                            .child("Arquivos executáveis"),
                    )
                    .children(policy_row),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S8)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(space::S12)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(space::S2)
                                    .child(
                                        div()
                                            .text_label()
                                            .text_color(theme.accent)
                                            .child("Associações de tipos de arquivo (MIME)"),
                                    )
                                    .child(div().text_label().text_color(theme.text_muted).child(
                                        if summary_text.is_empty() {
                                            "Aplicativos padrão definidos em mimeapps.list."
                                                .to_string()
                                        } else {
                                            summary_text
                                        },
                                    )),
                            )
                            .child(refresh_btn),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S8)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .debug_selector(|| "settings-mime-filter".into())
                                    .child(self.mime_filter_input.clone()),
                            )
                            .children(bar_clear_btn),
                    )
                    .when_some(notice, |el, msg| {
                        el.child(
                            div()
                                .debug_selector(|| "settings-mime-notice".into())
                                .flex()
                                .items_center()
                                .gap(space::S8)
                                .px(space::S8)
                                .py(space::S4)
                                .rounded(radius::CONTROL)
                                .bg(theme.surface_raised)
                                .border_1()
                                .border_color(theme.border)
                                .child(icon(IconName::Check).text_color(theme.secondary))
                                .child(div().text_label().text_color(theme.secondary).child(msg)),
                        )
                    })
                    .when_some(error, |el, msg| {
                        el.child(
                            div()
                                .debug_selector(|| "settings-mime-error".into())
                                .flex()
                                .items_center()
                                .gap(space::S8)
                                .px(space::S8)
                                .py(space::S4)
                                .rounded(radius::CONTROL)
                                .bg(theme.surface_raised)
                                .border_1()
                                .border_color(theme.danger)
                                .child(icon(IconName::Alert).text_color(theme.danger))
                                .child(div().text_label().text_color(theme.danger).child(msg)),
                        )
                    })
                    .child(list_content),
            )
            .into_any_element()
    }

    fn render_mime_association_row(
        &mut self,
        ix: usize,
        entry: &MimeDefaultEntry,
        fonts: &Fonts,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let is_expanded = self
            .mime_picker
            .as_ref()
            .is_some_and(|p| p.mime == entry.mime);
        let app_label = entry
            .app_name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&entry.desktop_id)
            .to_string();
        let show_desktop_id = entry
            .app_name
            .as_deref()
            .is_some_and(|n| !n.trim().is_empty() && n != entry.desktop_id);

        let mime_for_change = entry.mime.clone();
        let change_btn = self.render_action_pill(
            ("settings-mime-change", ix),
            SettingsFocusKey::MimeChange(ix),
            if is_expanded { "Fechar" } else { "Alterar" },
            is_expanded,
            false,
            window,
            cx,
            move |this, _, cx| {
                this.open_mime_picker(mime_for_change.clone(), cx);
            },
        );

        let mime_for_remove = entry.mime.clone();
        let remove_btn = self.render_action_pill(
            ("settings-mime-remove", ix),
            SettingsFocusKey::MimeRemove(ix),
            "Remover",
            false,
            false,
            window,
            cx,
            move |this, _, cx| {
                this.clear_mime_default(mime_for_remove.clone(), cx);
            },
        );

        let missing_badge = entry.missing.then(|| {
            div()
                .flex()
                .items_center()
                .gap(space::S4)
                .px(space::S4)
                .py(px(1.))
                .rounded(radius::PART)
                .bg(theme.surface_raised)
                .border_1()
                .border_color(theme.danger)
                .child(icon(IconName::Alert).text_color(theme.danger))
                .child(
                    div()
                        .text_label()
                        .text_color(theme.danger)
                        .child("Padrão ausente"),
                )
        });

        let conflict_badge = (entry.candidate_count > 1).then(|| {
            div()
                .px(space::S4)
                .py(px(1.))
                .rounded(radius::PART)
                .bg(theme.surface_raised)
                .border_1()
                .border_color(theme.warning)
                .text_label()
                .text_color(theme.warning)
                .child(format!("{} opções", entry.candidate_count))
        });

        let picker_panel = is_expanded.then(|| self.render_mime_picker(entry, window, cx));

        div()
            .id(("settings-mime-row", ix))
            .flex()
            .flex_col()
            .gap(space::S8)
            .py(space::S8)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(space::S12)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(space::S2)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(space::S8)
                                    .child(
                                        div()
                                            .text_data(fonts)
                                            .text_color(theme.text)
                                            .ellipsize()
                                            .child(entry.mime.clone()),
                                    )
                                    .children(missing_badge)
                                    .children(conflict_badge),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(space::S8)
                                    .child(render_app_icon_slot(
                                        self.app_icons.get(entry.icon.as_deref()),
                                        px(18.),
                                        &theme,
                                    ))
                                    .child(
                                        div()
                                            .text_body()
                                            .text_color(if entry.missing {
                                                theme.text_muted
                                            } else {
                                                theme.text
                                            })
                                            .child(app_label),
                                    )
                                    .when(show_desktop_id, |el| {
                                        el.child(
                                            div()
                                                .text_label()
                                                .text_color(theme.text_muted)
                                                .ellipsize()
                                                .child(entry.desktop_id.clone()),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .flex_shrink_0()
                            .child(change_btn)
                            .child(remove_btn),
                    ),
            )
            .children(picker_panel)
            .into_any_element()
    }

    fn render_mime_picker(
        &mut self,
        entry: &MimeDefaultEntry,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let (loading, loading_all, show_all, apps_for_mime, all_apps, picker_error) = {
            let Some(picker) = self.mime_picker.as_ref() else {
                return div().into_any_element();
            };
            (
                picker.loading,
                picker.loading_all,
                picker.show_all,
                picker.apps_for_mime.clone(),
                picker.all_apps.clone(),
                picker.error.clone(),
            )
        };

        let mime_ids: HashSet<String> = apps_for_mime.iter().map(|a| a.id.clone()).collect();
        let other_apps: Vec<AppInfo> = all_apps
            .unwrap_or_default()
            .into_iter()
            .filter(|a| !mime_ids.contains(&a.id))
            .collect();

        let mut combined = Vec::with_capacity(apps_for_mime.len() + other_apps.len());
        combined.extend(apps_for_mime.iter().cloned());
        if show_all {
            combined.extend(other_apps.iter().cloned());
        }

        let toggle_all_btn = self.render_action_pill(
            "settings-mime-picker-toggle-all",
            SettingsFocusKey::MimePickerToggleAll,
            if show_all {
                "Ocultar outros aplicativos"
            } else {
                "Outros aplicativos"
            },
            show_all,
            false,
            window,
            cx,
            |this, _, cx| {
                this.toggle_mime_picker_show_all(cx);
            },
        );
        let close_btn = self.render_action_pill(
            "settings-mime-picker-close",
            SettingsFocusKey::MimePickerClose,
            "Fechar",
            false,
            false,
            window,
            cx,
            |this, _, cx| {
                this.close_mime_picker(cx);
            },
        );

        let recommended_block: AnyElement = if loading {
            div()
                .py(space::S4)
                .text_label()
                .text_color(theme.text_muted)
                .child("Carregando aplicativos compatíveis…")
                .into_any_element()
        } else if apps_for_mime.is_empty() {
            div()
                .py(space::S4)
                .text_label()
                .text_color(theme.text_muted)
                .child("Nenhum aplicativo declarado para este tipo MIME.")
                .into_any_element()
        } else {
            let mut items = Vec::with_capacity(apps_for_mime.len());
            for (ix, app) in apps_for_mime.iter().enumerate() {
                items.push(self.render_mime_picker_app_row(
                    ("settings-mime-picker-app", ix),
                    SettingsFocusKey::MimePickerApp(ix),
                    &entry.mime,
                    &entry.desktop_id,
                    app,
                    &combined,
                    window,
                    cx,
                ));
            }
            div()
                .flex()
                .flex_col()
                .gap(space::S2)
                .children(items)
                .into_any_element()
        };

        let other_block = show_all.then(|| {
            let body: AnyElement = if loading_all {
                div()
                    .py(space::S4)
                    .text_label()
                    .text_color(theme.text_muted)
                    .child("Carregando todos os aplicativos…")
                    .into_any_element()
            } else if other_apps.is_empty() {
                div()
                    .py(space::S4)
                    .text_label()
                    .text_color(theme.text_muted)
                    .child("Nenhum outro aplicativo disponível.")
                    .into_any_element()
            } else {
                let mut items = Vec::with_capacity(other_apps.len());
                for (ix, app) in other_apps.iter().enumerate() {
                    items.push(self.render_mime_picker_app_row(
                        ("settings-mime-picker-other", ix),
                        SettingsFocusKey::MimePickerOtherApp(ix),
                        &entry.mime,
                        &entry.desktop_id,
                        app,
                        &combined,
                        window,
                        cx,
                    ));
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .children(items)
                    .into_any_element()
            };

            div()
                .flex()
                .flex_col()
                .gap(space::S4)
                .pt(space::S8)
                .border_t_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_label()
                        .text_color(theme.text_muted)
                        .child("Outros aplicativos"),
                )
                .child(body)
        });

        div()
            .p(space::S8)
            .rounded(radius::CONTROL)
            .bg(theme.surface_raised)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap(space::S8)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(space::S8)
                    .child(
                        div()
                            .text_label()
                            .text_color(theme.text_muted)
                            .child("Selecionar aplicativo padrão"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .child(toggle_all_btn)
                            .child(close_btn),
                    ),
            )
            .when_some(picker_error, |el, msg| {
                el.child(div().text_label().text_color(theme.danger).child(msg))
            })
            .child(recommended_block)
            .children(other_block)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_mime_picker_app_row(
        &mut self,
        id: impl Into<gpui::ElementId>,
        focus_key: SettingsFocusKey,
        mime: &str,
        current_desktop_id: &str,
        app: &AppInfo,
        all_shown: &[AppInfo],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let handle = self.ensure_focus_handle(focus_key, cx);
        self.register_focus(&handle);
        let focused = handle.is_focused(window);
        let is_current = app.id == current_desktop_id;
        let disambig = disambiguate_app_label(app, all_shown);
        let subtitle = match disambig {
            Some(extra) if extra != app.id => format!("{extra} · {}", app.id),
            Some(extra) => extra,
            None => app.id.clone(),
        };

        let entity = cx.entity();
        let entity_key = entity.clone();
        let mime_owned = mime.to_string();
        let mime_key = mime_owned.clone();
        let app_id = app.id.clone();
        let app_id_key = app_id.clone();
        let app_name = Some(app.name.clone());
        let app_name_key = app_name.clone();

        div()
            .id(id)
            .track_focus(&handle)
            .px(space::S8)
            .py(space::S4)
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(if focused {
                if is_current {
                    theme.text
                } else {
                    theme.accent
                }
            } else if is_current {
                theme.accent
            } else {
                gpui::transparent_black().into()
            })
            .bg(if is_current {
                theme.selection
            } else {
                theme.surface
            })
            .flex()
            .items_center()
            .justify_between()
            .gap(space::S8)
            .cursor_pointer()
            .hover(|s| {
                s.bg(if is_current {
                    theme.selection
                } else {
                    theme.border
                })
            })
            .child(render_app_icon_slot(
                self.app_icons.get(app.icon_name.as_deref()),
                px(18.),
                &theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S8)
                            .child(
                                div()
                                    .text_body()
                                    .text_color(theme.text)
                                    .child(app.name.clone()),
                            )
                            .when(is_current, |el| {
                                el.child(
                                    div()
                                        .px(space::S4)
                                        .py(px(1.))
                                        .rounded(radius::PART)
                                        .bg(theme.surface)
                                        .border_1()
                                        .border_color(theme.accent)
                                        .text_label()
                                        .text_color(theme.text)
                                        .child("Atual"),
                                )
                            })
                            .when(app.terminal, |el| {
                                el.child(
                                    div()
                                        .px(space::S4)
                                        .py(px(1.))
                                        .rounded(radius::PART)
                                        .bg(theme.surface_raised)
                                        .text_label()
                                        .text_color(theme.text_muted)
                                        .child("Terminal"),
                                )
                            })
                            .when(app.no_display, |el| {
                                el.child(
                                    div()
                                        .px(space::S4)
                                        .py(px(1.))
                                        .rounded(radius::PART)
                                        .bg(theme.surface_raised)
                                        .text_label()
                                        .text_color(theme.text_muted)
                                        .child("Oculto"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_label()
                            .text_color(if is_current {
                                theme.text
                            } else {
                                theme.text_muted
                            })
                            .ellipsize()
                            .child(subtitle),
                    ),
            )
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                entity.update(cx, |this, cx| {
                    this.assign_mime_default(
                        mime_owned.clone(),
                        app_id.clone(),
                        app_name.clone(),
                        cx,
                    );
                });
            })
            .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    entity_key.update(cx, |this, cx| {
                        this.assign_mime_default(
                            mime_key.clone(),
                            app_id_key.clone(),
                            app_name_key.clone(),
                            cx,
                        );
                    });
                }
            })
            .into_any_element()
    }

    fn render_section_sidebar(
        &mut self,
        sidebar_width: gpui::Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let entity = cx.entity();
        let mut items = Vec::with_capacity(SETTINGS_SECTIONS.len());

        for (ix, &(section_id, title)) in SETTINGS_SECTIONS.iter().enumerate() {
            let handle = self.ensure_focus_handle(SettingsFocusKey::Section(section_id), cx);
            self.register_focus(&handle);
            let focused = handle.is_focused(window);
            let active = self.active_section == section_id;
            let (icon_name, _) = section_metadata(section_id);
            let entity = entity.clone();
            let entity_key = entity.clone();

            items.push(
                div()
                    .id(("settings-nav-item", ix))
                    .track_focus(&handle)
                    .h(SECTION_ROW_HEIGHT)
                    .px(space::S8)
                    .rounded(radius::CONTROL)
                    .border_1()
                    .border_color(if focused {
                        theme.accent
                    } else {
                        gpui::transparent_black().into()
                    })
                    .bg(if active {
                        theme.selection
                    } else {
                        gpui::transparent_black().into()
                    })
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .text_body()
                    .text_color(if active { theme.text } else { theme.text_muted })
                    .cursor_pointer()
                    .hover(|s| {
                        s.bg(if active {
                            theme.selection
                        } else {
                            theme.border
                        })
                        .text_color(theme.text)
                    })
                    .child(icon(icon_name).text_color(if active {
                        theme.accent
                    } else {
                        theme.text_muted
                    }))
                    .child(title)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        entity.update(cx, |this, cx| this.select_section(section_id, cx));
                    })
                    .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                        if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            entity_key.update(cx, |this, cx| this.select_section(section_id, cx));
                        }
                    }),
            );
        }

        div()
            .w(sidebar_width)
            .h_full()
            .flex_none()
            .bg(theme.surface_raised)
            .border_r_1()
            .border_color(theme.border)
            .p(space::S8)
            .flex()
            .flex_col()
            .gap(space::S2)
            .child(
                div()
                    .px(space::S8)
                    .py(space::S4)
                    .text_label()
                    .text_color(theme.text_muted)
                    .child("Seções"),
            )
            .children(items)
            .into_any_element()
    }

    fn render_active_section_body(
        &mut self,
        now: Instant,
        reduced: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let section_id = self.active_section;
        let title = SETTINGS_SECTIONS
            .iter()
            .find(|(id, _)| *id == section_id)
            .map(|(_, t)| *t)
            .unwrap_or("");
        let (_, description) = section_metadata(section_id);

        let header = div()
            .pb(space::S12)
            .border_b_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap(space::S2)
            .child(div().text_title().text_color(theme.text).child(title))
            .child(
                div()
                    .text_label()
                    .text_color(theme.text_muted)
                    .child(description),
            );

        let body = if section_id == SettingsSectionId::Icons {
            self.render_icons_section(window, cx)
        } else if section_id == SettingsSectionId::DefaultApps {
            self.render_default_apps_section(now, reduced, window, cx)
        } else if section_id == SettingsSectionId::General {
            let listing_specs: Vec<&SettingRowSpec> = SETTINGS_ROWS
                .iter()
                .filter(|r| r.section == section_id && is_general_listing_key(r.key))
                .collect();
            let view_specs: Vec<&SettingRowSpec> = SETTINGS_ROWS
                .iter()
                .filter(|r| r.section == section_id && !is_general_listing_key(r.key))
                .collect();

            let listing_rows: Vec<_> = listing_specs
                .into_iter()
                .map(|spec| self.render_row(spec, now, reduced, window, cx))
                .collect();
            let mut view_rows = Vec::new();
            for spec in view_specs {
                view_rows.push(
                    self.render_row(spec, now, reduced, window, cx)
                        .into_any_element(),
                );
                // Right under the mode, and in this place of the focus order.
                if spec.key == SettingKey::Theme {
                    view_rows.push(self.render_color_themes(window, cx));
                }
            }

            div()
                .flex()
                .flex_col()
                .gap(space::S12)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(space::S2)
                        .child(
                            div()
                                .text_label()
                                .text_color(theme.accent)
                                .child("Listagem e ordenação"),
                        )
                        .children(listing_rows),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(space::S2)
                        .child(
                            div()
                                .text_label()
                                .text_color(theme.accent)
                                .child("Visualização e comportamento"),
                        )
                        .children(view_rows)
                        .child(self.render_frame_background_controls(window, cx)),
                )
                .into_any_element()
        } else {
            let rows: Vec<_> = SETTINGS_ROWS
                .iter()
                .filter(|r| r.section == section_id)
                .collect();
            let rendered_rows: Vec<_> = rows
                .into_iter()
                .map(|spec| self.render_row(spec, now, reduced, window, cx))
                .collect();
            div()
                .flex()
                .flex_col()
                .gap(space::S2)
                .children(rendered_rows)
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .gap(space::S12)
            .child(header)
            .child(body)
            .into_any_element()
    }

    fn render_color_themes(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx);
        let state = self.app_state.read(cx);
        let chosen = state.settings.theme.name.clone();
        let mode = state.settings.theme.mode;
        let one_mode = state.theme_palettes().one_mode;
        let has_more = state.color_themes.has_more;
        let active = state.active_color_theme().cloned();
        let mut entries: Vec<ThemeEntry> = state.color_themes.themes.clone();
        // What is applied wins over the list, which may be older or not hold it at all.
        if let Some(active) = &active {
            match entries.iter_mut().find(|entry| entry.id == active.id) {
                Some(listed) => listed.clone_from(active),
                None => entries.push(active.clone()),
            }
        }
        entries.sort_by_cached_key(|entry| (entry.name().to_lowercase(), entry.id.clone()));

        const BUILT_IN_NAME: &str = "Kwatí";
        let mut names = HashMap::from([(BUILT_IN_NAME.to_owned(), 1_usize)]);
        for entry in &entries {
            *names.entry(entry.name().to_owned()).or_default() += 1;
        }

        let mut cards = vec![self.render_theme_card(
            BUILT_IN_THEME,
            BUILT_IN_NAME.to_owned(),
            Ok(Theme::resolve(
                mode,
                &ThemePalettes::default(),
                window.appearance(),
            )),
            chosen == BUILT_IN_THEME,
            window,
            cx,
        )];
        for entry in &entries {
            let preview = match &entry.file {
                Ok(file) => Ok(Theme::resolve(
                    mode,
                    &ThemePalettes::from_file(file),
                    window.appearance(),
                )),
                Err(reason) => Err(reason.clone()),
            };
            let label = if entry.file.is_ok() && names[entry.name()] > 1 {
                format!("{} ({})", entry.name(), entry.id)
            } else {
                entry.name().to_owned()
            };
            cards.push(self.render_theme_card(
                &entry.id,
                label,
                preview,
                chosen == entry.id,
                window,
                cx,
            ));
        }

        let icon_warning = self.app_state.read(cx).icon_theme_warning();
        let warnings = match active.as_ref().map(|entry| &entry.file) {
            Some(Ok(file)) => [
                file.warnings.clone(),
                theme_contrast_warnings(file),
                icon_warning.into_iter().collect(),
            ]
            .concat(),
            Some(Err(reason)) => vec![format!("{chosen}: {reason}")],
            None => Vec::new(),
        };
        let note = |text: String, color| div().text_label().text_color(color).child(text);

        div()
            .flex()
            .flex_col()
            .gap(space::S8)
            .py(space::S8)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .child(
                        div()
                            .text_body()
                            .text_color(theme.text)
                            .child("Tema de cores"),
                    )
                    .child(note(
                        "Kwatí e os temas da pasta themes, ao lado de settings.toml.".into(),
                        theme.text_muted,
                    )),
            )
            .when(one_mode, |el| {
                el.child(
                    note(
                        "Este tema tem um só modo; Tema não muda nada.".into(),
                        theme.text_muted,
                    )
                    .debug_selector(|| "color-theme-one-mode".into()),
                )
            })
            .child(div().flex().flex_wrap().gap(space::S8).children(cards))
            .when(has_more, |el| {
                el.child(
                    note(
                        format!(
                            "Há mais temas na pasta; só os {MAX_LISTED_THEMES} primeiros são listados."
                        ),
                        theme.text_muted,
                    )
                    .debug_selector(|| "color-theme-more".into()),
                )
            })
            .children(warnings.into_iter().enumerate().map(|(ix, warning)| {
                note(warning, theme.warning)
                    .debug_selector(move || format!("color-theme-warning-{ix}"))
            }))
            .into_any_element()
    }

    /// A small window in the theme's own colours, or the reason the theme cannot be used.
    fn render_theme_card(
        &mut self,
        id: &str,
        label: String,
        preview: Result<Theme, String>,
        selected: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let handle = self.ensure_focus_handle(SettingsFocusKey::ColorTheme(id.to_owned()), cx);
        self.register_focus(&handle);
        let border = match (handle.is_focused(window), selected) {
            (true, true) => theme.text,
            (true, false) | (false, true) => theme.accent,
            (false, false) => theme.border,
        };
        let usable = preview.is_ok();
        let thumbnail = div()
            .w_full()
            .h(px(56.))
            .rounded(radius::PART)
            .overflow_hidden();
        let thumbnail = match &preview {
            Ok(colors) => thumbnail
                .bg(colors.bg)
                .pt(space::S8)
                .pl(space::S24)
                .pr(space::S4)
                .child(
                    div()
                        .size_full()
                        .rounded(radius::PART)
                        .bg(colors.surface)
                        .p(space::S8)
                        .flex()
                        .flex_col()
                        .gap(space::S4)
                        .child(div().w(px(48.)).h(px(4.)).bg(colors.text))
                        .child(div().w(px(24.)).h(px(8.)).bg(colors.accent)),
                ),
            Err(_) => thumbnail
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.surface_raised)
                .child(icon(IconName::Alert).text_color(theme.warning)),
        };

        let entity = cx.entity();
        let entity_key = entity.clone();
        let name = id.to_owned();
        let name_key = name.clone();
        let selector = id.to_owned();
        div()
            .id(gpui::SharedString::from(format!("color-theme-{id}")))
            .debug_selector(move || format!("color-theme-{selector}"))
            .track_focus(&handle)
            .w(px(128.))
            .p(space::S4)
            .flex()
            .flex_col()
            .gap(space::S4)
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(border)
            .child(thumbnail)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .when(selected, |row| {
                        let check = id.to_owned();
                        row.child(
                            div()
                                .debug_selector(move || format!("color-theme-check-{check}"))
                                .child(icon(IconName::Check).text_color(theme.accent)),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .text_label()
                            .text_color(theme.text)
                            .child(label)
                            .ellipsize(),
                    ),
            )
            .map(|card| match preview {
                Ok(_) => card,
                Err(reason) => card
                    .child(
                        div()
                            .text_label()
                            .text_color(theme.text_muted)
                            .child(reason.clone())
                            .ellipsize()
                            .line_clamp(2),
                    )
                    .tooltip(Tooltip::wrapping(reason)),
            })
            // Keeps a click from focusing a card that it cannot choose.
            .when(!usable, |card| {
                card.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            })
            .when(usable, |card| {
                card.cursor_pointer()
                    .hover(move |s| s.bg(theme.surface_raised))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        entity.update(cx, |this, cx| {
                            let _ = this.set_color_theme(&name, cx);
                        });
                    })
                    .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                        if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            entity_key.update(cx, |this, cx| {
                                let _ = this.set_color_theme(&name_key, cx);
                            });
                        }
                    })
            })
            .into_any_element()
    }

    fn render_frame_background_controls(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let transparency_controls = self.render_window_transparency_controls(window, cx);
        let using_real_transparency = self.app_state.read(cx).settings.window_transparency;
        if using_real_transparency {
            return div()
                .flex()
                .flex_col()
                .child(transparency_controls)
                .into_any_element();
        }

        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);
        let warning_msg = self.frame_background_warning(cx);
        let (configured_path, has_loaded_bg, is_loading, min_safe, effective_opacity) = {
            let state = self.app_state.read(cx);
            (
                state.settings.background_image.clone(),
                state.frame_background.is_some(),
                state.is_frame_background_loading(),
                state.min_frame_overlay_opacity(&theme),
                state.effective_frame_overlay_opacity(&theme),
            )
        };

        let pick_label = if configured_path.is_some() {
            "Trocar imagem…"
        } else {
            "Escolher imagem…"
        };
        let pick_handle = self.ensure_focus_handle(SettingsFocusKey::BackgroundImagePick, cx);
        self.register_focus(&pick_handle);
        let pick_focused = pick_handle.is_focused(window);
        let entity_pick = cx.entity();
        let pick_btn = ui_option_pill(
            "settings-frame-bg-pick",
            pick_label,
            false,
            pick_focused,
            &pick_handle,
            &theme,
            move |_, cx| {
                entity_pick.update(cx, |this, cx| this.open_background_image_picker(cx));
            },
        )
        .debug_selector(|| "settings-frame-bg-pick".into());

        let remove_btn = configured_path.as_ref().map(|_| {
            let remove_handle =
                self.ensure_focus_handle(SettingsFocusKey::BackgroundImageRemove, cx);
            self.register_focus(&remove_handle);
            let remove_focused = remove_handle.is_focused(window);
            let entity_remove = cx.entity();
            ui_option_pill(
                "settings-frame-bg-remove",
                "Remover",
                false,
                remove_focused,
                &remove_handle,
                &theme,
                move |window, cx| {
                    entity_remove.update(cx, |this, cx| {
                        let _ = this.set_background_image(None, Some(window), cx);
                    });
                },
            )
            .debug_selector(|| "settings-frame-bg-remove".into())
        });

        let summary_text = match &configured_path {
            None => "Nenhuma imagem selecionada".to_string(),
            Some(path) => {
                let file_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                if is_loading {
                    format!("Carregando: {file_name}…")
                } else {
                    format!("Atual: {file_name}")
                }
            }
        };

        let image_row = div()
            .flex()
            .flex_col()
            .gap(space::S4)
            .py(space::S8)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(space::S12)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(space::S2)
                            .child(
                                div()
                                    .text_body()
                                    .text_color(theme.text)
                                    .child("Imagem de fundo da moldura"),
                            )
                            .child(div().text_label().text_color(theme.text_muted).child(
                                "Exibe uma imagem desfocada atrás da barra lateral, topo e rodapé.",
                            ))
                            .child(
                                div()
                                    .debug_selector(|| "settings-frame-bg-current".into())
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .ellipsize()
                                    .child(summary_text),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .flex_shrink_0()
                            .child(pick_btn)
                            .children(remove_btn),
                    ),
            )
            .when_some(warning_msg, |el, msg| {
                el.child(
                    div()
                        .debug_selector(|| "settings-frame-bg-warning".into())
                        .flex()
                        .items_center()
                        .gap(space::S4)
                        .child(icon(IconName::Alert).text_color(theme.warning))
                        .child(div().text_label().text_color(theme.warning).child(msg)),
                )
            });

        let opacity_row = if has_loaded_bg {
            let min_pct = (min_safe * 100.0).ceil().clamp(0.0, 100.0) as u32;
            let effective_pct = (effective_opacity * 100.0).ceil().clamp(0.0, 100.0) as u32;
            let at_min = effective_opacity <= min_safe + 1e-4;
            let at_max = effective_opacity >= 1.0 - 1e-4;

            let dec_handle =
                self.ensure_focus_handle(SettingsFocusKey::BackgroundImageOpacityDec, cx);
            self.register_focus(&dec_handle);
            let dec_focused = dec_handle.is_focused(window);
            let entity_dec = cx.entity();
            let dec_btn = ui_option_pill(
                "settings-frame-bg-opacity-dec",
                "−",
                false,
                dec_focused,
                &dec_handle,
                &theme,
                move |_, cx| {
                    entity_dec.update(cx, |this, cx| {
                        let _ = this.step_background_image_opacity(-0.02, cx);
                    });
                },
            )
            .debug_selector(|| "settings-frame-bg-opacity-dec".into())
            .when(at_min, |el| el.opacity(0.45));

            let inc_handle =
                self.ensure_focus_handle(SettingsFocusKey::BackgroundImageOpacityInc, cx);
            self.register_focus(&inc_handle);
            let inc_focused = inc_handle.is_focused(window);
            let entity_inc = cx.entity();
            let inc_btn = ui_option_pill(
                "settings-frame-bg-opacity-inc",
                "+",
                false,
                inc_focused,
                &inc_handle,
                &theme,
                move |_, cx| {
                    entity_inc.update(cx, |this, cx| {
                        let _ = this.step_background_image_opacity(0.02, cx);
                    });
                },
            )
            .debug_selector(|| "settings-frame-bg-opacity-inc".into())
            .when(at_max, |el| el.opacity(0.45));

            let min_handle =
                self.ensure_focus_handle(SettingsFocusKey::BackgroundImageOpacityMin, cx);
            self.register_focus(&min_handle);
            let min_focused = min_handle.is_focused(window);
            let entity_min = cx.entity();
            let min_btn = ui_option_pill(
                "settings-frame-bg-opacity-min",
                "Mínimo",
                at_min,
                min_focused,
                &min_handle,
                &theme,
                move |_, cx| {
                    entity_min.update(cx, |this, cx| {
                        let _ = this.set_background_image_opacity(None, cx);
                    });
                },
            )
            .debug_selector(|| "settings-frame-bg-opacity-min".into());

            Some(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(space::S12)
                    .py(space::S8)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(space::S2)
                            .child(
                                div()
                                    .text_body()
                                    .text_color(theme.text)
                                    .child("Opacidade sobre a imagem"),
                            )
                            .child(
                                div()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child(format!(
                                        "Cobertura da cor de fundo sobre a imagem (mínimo seguro: {min_pct}%)."
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .flex_shrink_0()
                            .child(dec_btn)
                            .child(
                                div()
                                    .debug_selector(|| "settings-frame-bg-opacity-value".into())
                                    .w(px(44.))
                                    .flex()
                                    .justify_center()
                                    .text_data(&fonts)
                                    .text_color(theme.text)
                                    .child(format!("{effective_pct}%")),
                            )
                            .child(inc_btn)
                            .child(min_btn),
                    ),
            )
        } else {
            None
        };

        div()
            .flex()
            .flex_col()
            .child(transparency_controls)
            .child(image_row)
            .children(opacity_row)
            .into_any_element()
    }

    fn render_window_transparency_controls(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);
        let blur_supported = window.supports_background_blur();
        let (enabled, effective_opacity, sheet_enabled, effective_sheet_opacity) = {
            let state = self.app_state.read(cx);
            (
                state.settings.window_transparency,
                state.settings.effective_window_transparency_opacity(),
                state.settings.window_sheet_transparency,
                state.settings.effective_window_sheet_transparency_opacity(),
            )
        };

        let options = [
            (false, "Desligada", "settings-window-transparency-off"),
            (true, "Ativa", "settings-window-transparency-on"),
        ];
        let mut mode_pills = Vec::with_capacity(options.len());
        for (idx, (target_enabled, label, selector)) in options.into_iter().enumerate() {
            let handle =
                self.ensure_focus_handle(SettingsFocusKey::WindowTransparencyMode(idx), cx);
            self.register_focus(&handle);
            let focused = handle.is_focused(window);
            let entity = cx.entity();
            mode_pills.push(
                ui_option_pill(
                    selector,
                    label,
                    enabled == target_enabled,
                    focused,
                    &handle,
                    &theme,
                    move |window, cx| {
                        entity.update(cx, |this, cx| {
                            let _ = this.set_window_transparency(target_enabled, Some(window), cx);
                        });
                    },
                )
                .debug_selector(move || selector.into()),
            );
        }

        let subtitle = if blur_supported {
            "Usa transparência real do compositor atrás da moldura e, se desejar, da área central, solicitando desfoque automaticamente quando disponível."
        } else {
            "Usa transparência real do compositor atrás da moldura e, se desejar, da área central. O desfoque, se houver, é controlado pelo compositor."
        };

        let mode_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(space::S12)
            .py(space::S8)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(space::S2)
                    .child(
                        div()
                            .text_body()
                            .text_color(theme.text)
                            .child("Transparência da janela"),
                    )
                    .child(
                        div()
                            .text_label()
                            .text_color(theme.text_muted)
                            .child(subtitle),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .flex_shrink_0()
                    .children(mode_pills),
            );

        let scope_row = if enabled {
            let scope_options = [
                (
                    false,
                    "Apenas moldura",
                    "settings-window-transparency-scope-frame",
                ),
                (
                    true,
                    "Moldura e área central",
                    "settings-window-transparency-scope-both",
                ),
            ];
            let mut scope_pills = Vec::with_capacity(scope_options.len());
            for (idx, (target_sheet, label, selector)) in scope_options.into_iter().enumerate() {
                let handle =
                    self.ensure_focus_handle(SettingsFocusKey::WindowTransparencyScope(idx), cx);
                self.register_focus(&handle);
                let focused = handle.is_focused(window);
                let entity = cx.entity();
                scope_pills.push(
                    ui_option_pill(
                        selector,
                        label,
                        sheet_enabled == target_sheet,
                        focused,
                        &handle,
                        &theme,
                        move |_, cx| {
                            entity.update(cx, |this, cx| {
                                let _ = this.set_window_sheet_transparency(target_sheet, cx);
                            });
                        },
                    )
                    .debug_selector(move || selector.into()),
                );
            }

            Some(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(space::S12)
                    .py(space::S8)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(space::S2)
                            .child(
                                div()
                                    .text_body()
                                    .text_color(theme.text)
                                    .child("Área transparente"),
                            )
                            .child(div().text_label().text_color(theme.text_muted).child(
                                "Escolha se apenas a moldura fica transparente ou se a lista e a visualização também usam transparência.",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .flex_shrink_0()
                            .children(scope_pills),
                    ),
            )
        } else {
            None
        };

        let render_opacity_row = |this: &mut Self,
                                  title: &'static str,
                                  description: String,
                                  effective: f32,
                                  dec_key: SettingsFocusKey,
                                  inc_key: SettingsFocusKey,
                                  default_key: SettingsFocusKey,
                                  dec_sel: &'static str,
                                  val_sel: &'static str,
                                  inc_sel: &'static str,
                                  default_sel: &'static str,
                                  default_opacity: f32,
                                  is_sheet: bool,
                                  cx: &mut Context<Self>| {
            let pct = (effective * 100.0).round().clamp(0.0, 100.0) as u32;
            let at_min = effective <= 1e-4;
            let at_max = effective >= 1.0 - 1e-4;
            let at_default = (effective - default_opacity).abs() < 1e-4;

            let dec_handle = this.ensure_focus_handle(dec_key, cx);
            this.register_focus(&dec_handle);
            let dec_focused = dec_handle.is_focused(window);
            let entity_dec = cx.entity();
            let dec_btn = ui_option_pill(
                dec_sel,
                "−",
                false,
                dec_focused,
                &dec_handle,
                &theme,
                move |_, cx| {
                    entity_dec.update(cx, |this, cx| {
                        let _ = if is_sheet {
                            this.step_window_sheet_transparency_opacity(-0.05, cx)
                        } else {
                            this.step_window_transparency_opacity(-0.05, cx)
                        };
                    });
                },
            )
            .debug_selector(move || dec_sel.into())
            .when(at_min, |el| el.opacity(0.45));

            let inc_handle = this.ensure_focus_handle(inc_key, cx);
            this.register_focus(&inc_handle);
            let inc_focused = inc_handle.is_focused(window);
            let entity_inc = cx.entity();
            let inc_btn = ui_option_pill(
                inc_sel,
                "+",
                false,
                inc_focused,
                &inc_handle,
                &theme,
                move |_, cx| {
                    entity_inc.update(cx, |this, cx| {
                        let _ = if is_sheet {
                            this.step_window_sheet_transparency_opacity(0.05, cx)
                        } else {
                            this.step_window_transparency_opacity(0.05, cx)
                        };
                    });
                },
            )
            .debug_selector(move || inc_sel.into())
            .when(at_max, |el| el.opacity(0.45));

            let default_handle = this.ensure_focus_handle(default_key, cx);
            this.register_focus(&default_handle);
            let default_focused = default_handle.is_focused(window);
            let entity_default = cx.entity();
            let default_btn = ui_option_pill(
                default_sel,
                "Padrão",
                at_default,
                default_focused,
                &default_handle,
                &theme,
                move |_, cx| {
                    entity_default.update(cx, |this, cx| {
                        let _ = if is_sheet {
                            this.set_window_sheet_transparency_opacity(None, cx)
                        } else {
                            this.set_window_transparency_opacity(None, cx)
                        };
                    });
                },
            )
            .debug_selector(move || default_sel.into());

            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(space::S12)
                .py(space::S8)
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(space::S2)
                        .child(div().text_body().text_color(theme.text).child(title))
                        .child(
                            div()
                                .text_label()
                                .text_color(theme.text_muted)
                                .child(description),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(space::S4)
                        .flex_shrink_0()
                        .child(dec_btn)
                        .child(
                            div()
                                .debug_selector(move || val_sel.into())
                                .w(px(44.))
                                .flex()
                                .justify_center()
                                .text_data(&fonts)
                                .text_color(theme.text)
                                .child(format!("{pct}%")),
                        )
                        .child(inc_btn)
                        .child(default_btn),
                )
        };

        let opacity_row = enabled.then(|| {
            let default_pct = (DEFAULT_WINDOW_TRANSPARENCY_OPACITY * 100.0).round() as u32;
            render_opacity_row(
                self,
                "Opacidade da moldura",
                format!(
                    "Cobertura da cor de fundo sobre a transparência real (padrão: {default_pct}%). Reduza para ver mais através da moldura."
                ),
                effective_opacity,
                SettingsFocusKey::WindowTransparencyOpacityDec,
                SettingsFocusKey::WindowTransparencyOpacityInc,
                SettingsFocusKey::WindowTransparencyOpacityDefault,
                "settings-window-transparency-opacity-dec",
                "settings-window-transparency-opacity-value",
                "settings-window-transparency-opacity-inc",
                "settings-window-transparency-opacity-default",
                DEFAULT_WINDOW_TRANSPARENCY_OPACITY,
                false,
                cx,
            )
        });

        let sheet_opacity_row = (enabled && sheet_enabled).then(|| {
            let default_pct = (DEFAULT_WINDOW_SHEET_TRANSPARENCY_OPACITY * 100.0).round() as u32;
            render_opacity_row(
                self,
                "Opacidade da área central",
                format!(
                    "Cobertura da cor de fundo da lista e da visualização sobre a transparência real (padrão: {default_pct}%)."
                ),
                effective_sheet_opacity,
                SettingsFocusKey::WindowSheetTransparencyOpacityDec,
                SettingsFocusKey::WindowSheetTransparencyOpacityInc,
                SettingsFocusKey::WindowSheetTransparencyOpacityDefault,
                "settings-window-sheet-transparency-opacity-dec",
                "settings-window-sheet-transparency-opacity-value",
                "settings-window-sheet-transparency-opacity-inc",
                "settings-window-sheet-transparency-opacity-default",
                DEFAULT_WINDOW_SHEET_TRANSPARENCY_OPACITY,
                true,
                cx,
            )
        });

        div()
            .flex()
            .flex_col()
            .child(mode_row)
            .children(scope_row)
            .children(opacity_row)
            .children(sheet_opacity_row)
            .into_any_element()
    }
}

fn representative_icon_for_group(group: IconGroup) -> IconName {
    match group {
        IconGroup::Folders => IconName::Folder,
        IconGroup::SpecialFolders => IconName::FolderDownloads,
        IconGroup::Images => IconName::FileImage,
        IconGroup::Documents => IconName::FilePdf,
        IconGroup::Code => IconName::FileCode,
        IconGroup::Archives => IconName::FileArchive,
        IconGroup::AudioVideo => IconName::FileAudio,
        IconGroup::Other => IconName::File,
    }
}

fn source_summary(source: Option<&IconSource>) -> String {
    match source {
        None => "Herdando".to_string(),
        Some(IconSource::BuiltIn) => "Integrado".to_string(),
        Some(IconSource::Theme(name)) => format!("Tema: {name}"),
        Some(IconSource::Image(path)) => {
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            format!("Imagem: {file_name}")
        }
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_open(cx) {
            return div().into_any_element();
        }

        let now = Instant::now();
        let theme = Theme::get(cx);
        let reduced = is_reduced_motion(self.app_state.read(cx).settings.motion_preference);

        // The `Tema` pills lose their focus when disabled, which would leave the keyboard on
        // an element that is not drawn.
        let pill_lost = self.app_state.read(cx).theme_palettes().one_mode
            && self.focus_handles.iter().any(|(key, handle)| {
                matches!(key, SettingsFocusKey::Choice(SettingKey::Theme, _))
                    && handle.is_focused(window)
            });
        if pill_lost {
            self.focus_handle.focus(window);
        }

        let open_t = self.motion.step_scalar(
            SettingsMotionKey::ModalOpen,
            0.0,
            1.0,
            SETTLE,
            Curve::Linear,
            MotionKind::OpacityOrColor,
            now,
            reduced,
        );
        let icon_motion = self
            .motion
            .pulse_progress(&SettingsMotionKey::HeaderSettingsIcon, now, reduced)
            .map_or(IconMotion::Rest, IconMotion::Pulse);

        self.focus_order.clear();
        let header_close_handle = self.ensure_focus_handle(SettingsFocusKey::HeaderClose, cx);
        self.register_focus(&header_close_handle);
        let header_close_focused = header_close_handle.is_focused(window);

        let viewport = window.viewport_size();
        let card_w = (viewport.width - px(32.)).min(px(760.)).max(px(460.));
        let card_h = (viewport.height - px(32.)).min(px(560.)).max(px(300.));
        let sidebar_w = if viewport.width < px(640.) {
            px(172.)
        } else {
            px(200.)
        };

        let sidebar = self.render_section_sidebar(sidebar_w, window, cx);
        let active_content = self.render_active_section_body(now, reduced, window, cx);

        let reset_handle = self.ensure_focus_handle(SettingsFocusKey::ResetDefaults, cx);
        self.register_focus(&reset_handle);
        let reset_focused = reset_handle.is_focused(window);

        let footer_close_handle = self.ensure_focus_handle(SettingsFocusKey::FooterClose, cx);
        self.register_focus(&footer_close_handle);
        let footer_close_focused = footer_close_handle.is_focused(window);

        let entity = cx.entity();
        let entity_reset = entity.clone();
        let entity_close = entity.clone();

        let card = modal_card_shell("settings-modal-card", card_w, theme.border, &theme)
            .h(card_h)
            // Header
            .child(
                div()
                    .px(space::S16)
                    .py(space::S12)
                    .border_b_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S8)
                            .child(animated_icon(IconName::Settings, icon_motion, theme.accent))
                            .child(
                                div()
                                    .text_title()
                                    .text_color(theme.text)
                                    .child("Configurações"),
                            ),
                    )
                    .child(ui_icon_button(
                        "settings-header-close",
                        IconName::Close,
                        theme.text_muted,
                        &header_close_handle,
                        header_close_focused,
                        &theme,
                        move |_, cx| {
                            entity.update(cx, |this, cx| this.close(cx));
                        },
                    )),
            )
            // Sidebar + active section content + scrollbar
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(sidebar)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_row()
                            .child(
                                div()
                                    .id("settings-scroll-body")
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll_handle)
                                    .px(space::S16)
                                    .py(space::S16)
                                    .child(active_content),
                            )
                            .child(scroll_handle_scrollbar(
                                self.scroll_handle.clone(),
                                Rc::clone(&self.scroll_drag),
                                px(10.),
                                &theme,
                            )),
                    ),
            )
            // Footer
            .child(
                div()
                    .px(space::S16)
                    .py(space::S12)
                    .border_t_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        ui_button(
                            "settings-reset",
                            "Restaurar padrões",
                            UiButtonTone::Ghost,
                            &reset_handle,
                            reset_focused,
                            &theme,
                            move |window, cx| {
                                entity_reset.update(cx, |this, cx| {
                                    let _ = this.reset_to_defaults(Some(window), cx);
                                });
                            },
                        )
                        .debug_selector(|| "settings-reset".into()),
                    )
                    .child(ui_button(
                        "settings-close",
                        "Fechar",
                        UiButtonTone::Primary,
                        &footer_close_handle,
                        footer_close_focused,
                        &theme,
                        move |_, cx| {
                            entity_close.update(cx, |this, cx| this.close(cx));
                        },
                    )),
            )
            .into_any_element();

        request_frame_if_active(self.motion.has_active(now, reduced), window);

        div()
            .id("settings-modal-scrim")
            .absolute()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(modal_scrim_color(&theme, open_t))
            .occlude()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(wrap_modal_card_entrance(card, card_w, open_t, reduced))
            .into_any_element()
    }
}
