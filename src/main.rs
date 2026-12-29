#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod background;
mod config;
mod dictionary;
mod free_translate;
mod ipc;
mod language;
mod layout;
mod net;
mod screen_clip;
mod secret_store;
mod single_instance;
mod translate;
mod tray;
mod tts;
mod ui;
mod volcengine;
mod windows_ocr;
mod winrt_runtime;

use std::{
    fs,
    path::PathBuf,
    sync::{
        mpsc::{self, Receiver},
        Arc,
    },
    time::Duration,
};

use eframe::egui::{self, RichText, Stroke};

use crate::{
    config::{
        config_path, load_config, volcengine_credentials, AppConfig, CloseBehavior,
        TranslationMode, FONT_SIZE_RANGE,
    },
    translate::{
        compact_error, target_for, translate_image_with_progress, translate_many_cancellable,
        translate_text, validate_image_size, warm_up_translation, with_dictionary, RequestResult,
        TranslationResult,
    },
    ui::{
        popup::{
            discard_provisional_popups, restore_popup_result, retain_pinned_and_provisional_popups,
            PopupActions, PopupSpeech, ResultPopup, POPUP_MARGIN, POPUP_MAX_HEIGHT,
        },
        theme::{
            apply_appearance, card, draw_dictionary, install_system_fonts, primary_button,
            secondary_button, segmented, text_card, Palette,
        },
    },
};

pub(crate) struct OcrTranslateApp {
    client: ipc::Client,
    tray_available: bool,
    lightweight: bool,
    suspending: bool,
    main_visible: bool,
    exit_requested: bool,
    pub(crate) config: AppConfig,
    config_path: PathBuf,
    result: TranslationResult,
    selected_file: Option<PathBuf>,
    temporary_capture: Option<PathBuf>,
    active_task_id: Option<u64>,
    request_rx: Option<Receiver<RequestResult>>,
    pub(crate) active_hotkey: Option<screen_clip::Hotkey>,
    pub(crate) shortcut_draft: screen_clip::Hotkey,
    hotkey_capture_active: bool,
    paste_key_down: bool,
    popups: Vec<ResultPopup>,
    popup_counter: u64,
    pub(crate) volcengine_usage: Option<Result<volcengine::Usage, String>>,
    pub(crate) usage_rx: Option<Receiver<Result<volcengine::Usage, String>>>,
    status: String,
    settings_open: bool,
    pub(crate) show_api_key: bool,
    pub(crate) show_volcengine_keys: bool,
    pub(crate) show_azure_key: bool,
    pub(crate) ocr_languages: Vec<String>,
    /// Languages of the installed Windows voices, listed once the speech settings are shown.
    pub(crate) speech_languages: Option<Vec<String>>,
    pub(crate) speaker: tts::Speaker,
}

impl OcrTranslateApp {
    fn new(cc: &eframe::CreationContext<'_>, config_path: PathBuf) -> Self {
        let ctx = &cc.egui_ctx;
        tray::AppTray::bind_window(cc);
        let client = ipc::Client::connect(ctx.clone());
        let config_existed = config_path.exists();
        let mut config = load_config(&config_path);
        let (plaintext_secrets, undecryptable_secrets) = config.reveal_secrets();
        config.font_size = config
            .font_size
            .clamp(*FONT_SIZE_RANGE.start(), *FONT_SIZE_RANGE.end());
        let shortcut = screen_clip::Hotkey::parse(&config.shortcut).unwrap_or_default();
        config.shortcut = shortcut.to_string();
        apply_appearance(ctx, &config);
        net::set_proxy(config.proxy());
        let ocr_languages = windows_ocr::available_languages();
        if config.ocr_language != "auto"
            && !ocr_languages.iter().any(|tag| tag == &config.ocr_language)
        {
            config.ocr_language = "auto".into();
        }
        let mut app = Self {
            client,
            tray_available: true,
            lightweight: false,
            suspending: false,
            main_visible: false,
            exit_requested: false,
            config,
            config_path,
            result: TranslationResult::default(),
            selected_file: None,
            temporary_capture: None,
            active_task_id: None,
            request_rx: None,
            active_hotkey: None,
            shortcut_draft: shortcut,
            hotkey_capture_active: false,
            paste_key_down: false,
            popups: Vec::new(),
            popup_counter: 0,
            volcengine_usage: None,
            usage_rx: None,
            status: format!("准备就绪。按 {shortcut} 框选屏幕。"),
            // First run lands on settings; afterwards go straight to translating.
            settings_open: !config_existed,
            show_api_key: false,
            show_volcengine_keys: false,
            show_azure_key: false,
            ocr_languages,
            speech_languages: None,
            speaker: tts::Speaker::default(),
        };
        if undecryptable_secrets {
            app.status =
                "已保存的密钥无法解密（可能来自其他电脑或 Windows 账户），请在设置中重新填写。"
                    .into();
        } else if plaintext_secrets {
            // Re-save right away so keys written in plaintext by older versions get encrypted.
            if let Err(error) = app.write_config() {
                app.status = error;
            }
        }
        app
    }

    fn capture_busy(&self) -> bool {
        self.hotkey_capture_active
    }

    fn busy(&self) -> bool {
        self.request_rx.is_some() || self.capture_busy()
    }

    /// Add a new result popup at the current cursor, or at `anchor` when the capture
    /// reported where the selection ended.
    fn spawn_popup(&mut self, anchor: Option<[i32; 2]>, pending: bool, provisional: bool) {
        self.popup_counter += 1;
        let mut popup = ResultPopup::at_cursor(self.popup_counter);
        if let Some(anchor) = anchor {
            popup.anchor = anchor;
            popup.work_area = screen_clip::work_area_at(anchor);
        }
        popup.pending = pending;
        popup.provisional = provisional;
        popup.status = self.status.clone();
        self.popups.push(popup);
    }

    fn reveal_main_window(&mut self, ctx: &egui::Context) {
        self.main_visible = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn apply_close_behavior(&mut self, behavior: CloseBehavior, ctx: &egui::Context) {
        self.popups.clear();
        match behavior {
            CloseBehavior::Tray => {
                self.main_visible = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
            CloseBehavior::Exit => {
                let _ = self.client.send(ipc::Command::Quit);
                self.exit_requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn begin_remote_request(&mut self) {
        let (_tx, rx) = mpsc::channel();
        self.request_rx = Some(rx);
        // Completion arrives through the private IPC channel, not this receiver.
        self.result = TranslationResult::default();
    }

    fn show_view(&mut self, view: ipc::View, ctx: &egui::Context) {
        match view {
            ipc::View::Main | ipc::View::Settings => {
                self.lightweight = false;
                self.settings_open = matches!(view, ipc::View::Settings);
                self.reveal_main_window(ctx);
            }
            ipc::View::Popup => match self.popups.last_mut() {
                // A provisional popup is still waiting for this capture's outcome event;
                // refresh its anchor instead of opening a second window.
                Some(popup) if popup.provisional => {
                    popup.anchor = screen_clip::cursor_position();
                    popup.work_area = screen_clip::work_area_at(popup.anchor);
                }
                _ => self.spawn_popup(None, true, true),
            },
        }
    }

    fn restore_pixels(&mut self) {
        if let (Some(page), Some(path)) = (&mut self.result.layout, &self.selected_file) {
            match image::open(path).map(|image| image.to_rgba8()) {
                Ok(image) if image.dimensions() == (page.width, page.height) => {
                    Arc::make_mut(page).rgba = image.into_raw();
                }
                _ => {
                    self.result.layout = None;
                    self.status = "图片无法重新加载，已保留文字翻译。".into();
                }
            }
        }
    }

    fn poll_backend(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.client.events.try_recv() {
            match event {
                ipc::Event::Init {
                    session,
                    view,
                    lightweight,
                    tray_available,
                    active_hotkey,
                    busy,
                } => {
                    if let Some(config) = session.config {
                        self.config = config;
                        apply_appearance(ctx, &self.config);
                        net::set_proxy(self.config.proxy());
                    }
                    self.shortcut_draft =
                        screen_clip::Hotkey::parse(&self.config.shortcut).unwrap_or_default();
                    self.active_hotkey = active_hotkey;
                    self.active_task_id = session.task_id;
                    self.result = session.result;
                    self.selected_file = session.selected_file;
                    self.temporary_capture = session.temporary_capture;
                    if !session.status.is_empty() {
                        self.status = session.status;
                    }
                    self.lightweight = lightweight;
                    self.tray_available = tray_available;
                    self.restore_pixels();
                    self.show_view(view, ctx);
                    if let (Some(anchor), Some(popup)) = (session.anchor, self.popups.last_mut()) {
                        popup.anchor = anchor;
                        popup.work_area = screen_clip::work_area_at(anchor);
                    }
                    if !busy && matches!(view, ipc::View::Popup) {
                        if let Some(popup) =
                            self.popups.last_mut().filter(|popup| popup.provisional)
                        {
                            restore_popup_result(popup, self.result.clone(), &self.status);
                        }
                    }
                    if busy {
                        let (_tx, rx) = mpsc::channel();
                        self.request_rx = Some(rx);
                        for popup in &mut self.popups {
                            popup.pending = true;
                            popup.task_id = self.active_task_id;
                        }
                    }
                }
                ipc::Event::Show(view) => {
                    self.suspending = false;
                    self.show_view(view, ctx);
                }
                ipc::Event::Lightweight(enabled) => {
                    self.suspending = false;
                    self.lightweight = enabled;
                }
                ipc::Event::Hotkey(event) => self.handle_hotkey(event),
                ipc::Event::TaskStarted(task_id) => {
                    self.active_task_id = Some(task_id);
                }
                ipc::Event::Accepted {
                    task_id,
                    path,
                    popup,
                    anchor,
                } => {
                    self.active_task_id = Some(task_id);
                    self.hotkey_capture_active = false;
                    self.selected_file = Some(path.clone());
                    self.temporary_capture = Some(path);
                    self.begin_remote_request();
                    self.status = "正在识别并翻译…".into();
                    if popup {
                        retain_pinned_and_provisional_popups(&mut self.popups);
                        match self.popups.iter_mut().rev().find(|popup| popup.provisional) {
                            Some(popup) => {
                                popup.task_id = Some(task_id);
                                popup.anchor = anchor;
                                popup.work_area = screen_clip::work_area_at(anchor);
                                popup.pending = true;
                                popup.provisional = false;
                                popup.status = self.status.clone();
                            }
                            None => {
                                self.spawn_popup(Some(anchor), true, false);
                                if let Some(popup) = self.popups.last_mut() {
                                    popup.task_id = Some(task_id);
                                }
                            }
                        }
                    } else {
                        self.reveal_main_window(ctx);
                    }
                }
                ipc::Event::Request { task_id, result } if self.active_task_id == Some(task_id) => {
                    match result {
                        RequestResult::Source(source) => {
                            self.result.source_text = source.clone();
                            self.status = "识别完成，正在翻译…".into();
                            for popup in self
                                .popups
                                .iter_mut()
                                .filter(|popup| popup.task_id == Some(task_id) && popup.pending)
                            {
                                popup.result.source_text = source.clone();
                                popup.status = self.status.clone();
                            }
                        }
                        RequestResult::Success(result) => {
                            self.request_rx = None;
                            self.result = result;
                            self.restore_pixels();
                            self.status = "翻译完成。".into();
                            if let Some(popup) = self
                                .popups
                                .iter_mut()
                                .find(|popup| popup.task_id == Some(task_id))
                            {
                                popup.pending = false;
                                popup.provisional = false;
                                popup.result = self.result.clone();
                                popup.status = self.status.clone();
                            }
                            self.active_task_id = None;
                        }
                        RequestResult::Error(error) => {
                            self.request_rx = None;
                            self.status = error.clone();
                            if let Some(popup) = self
                                .popups
                                .iter_mut()
                                .find(|popup| popup.task_id == Some(task_id))
                            {
                                popup.pending = false;
                                popup.provisional = false;
                                popup.status = error;
                            }
                            self.active_task_id = None;
                        }
                    }
                }
                ipc::Event::Request { .. } => {}
                ipc::Event::Quit => {
                    self.exit_requested = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn finish_frame(&mut self, ctx: &egui::Context) {
        let busy = self.busy();
        self.result
            .release_unused_image(!self.popups.is_empty(), busy);
        let popups = &self.popups;
        self.speaker.retain(|window| {
            window == tts::MAIN
                || window == tts::SAMPLE
                || popups.iter().any(|popup| popup.id == window)
        });
        // Reading aloud keeps the interface alive; it suspends once the speech has ended.
        if self.lightweight
            && !busy
            && self.popups.is_empty()
            && !self.speaker.active()
            && !self.suspending
        {
            let session = ipc::Session {
                config: Some(self.config.clone()),
                result: self.result.clone(),
                selected_file: self.selected_file.clone(),
                temporary_capture: self.temporary_capture.clone(),
                status: self.status.clone(),
                anchor: None,
                task_id: self.active_task_id,
            };
            if let Err(error) = self.client.send(ipc::Command::Suspend(Box::new(session))) {
                self.status = error;
            } else {
                self.suspending = true;
            }
        }
        if self.suspending {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    /// Reads aloud the part of a result the button `key` belongs to, `source` or its
    /// `translation`, or stops it when that button is already speaking.
    pub(crate) fn toggle_speech(
        &mut self,
        key: tts::Key,
        source: &str,
        translation: &str,
        ocr_language: Option<&str>,
        ctx: &egui::Context,
    ) {
        let (text, voice) = match key.1 {
            tts::Part::Source => (
                source,
                tts::source_voice(ocr_language.unwrap_or(&self.config.ocr_language), source),
            ),
            tts::Part::Translation => {
                // The source tells which way it was translated; Google's translation codes
                // double as the voice table's language keys.
                let target =
                    target_for(&self.config, source).unwrap_or(&self.config.target_language);
                let code = free_translate::target_code(target, TranslationMode::Google).ok();
                (translation, tts::voice_for(code, translation))
            }
        };
        let request = tts::Request {
            engine: self.config.tts_engine,
            voice,
            text: text.trim().to_owned(),
            rate: self
                .config
                .tts_rate
                .clamp(*tts::RATE_RANGE.start(), *tts::RATE_RANGE.end()),
            azure_key: self.config.azure_speech_key.clone(),
            azure_region: self.config.azure_speech_region.clone(),
        };
        let ctx = ctx.clone();
        self.speaker.toggle(key, request, move || tray::wake(&ctx));
    }

    fn shortcut_label(&self) -> String {
        self.active_hotkey
            .map_or_else(|| "全局快捷键".into(), |hotkey| hotkey.to_string())
    }

    fn write_config(&self) -> Result<(), String> {
        const FAILED: &str = "设置保存失败，请检查应用数据目录权限。";
        let json = serde_json::to_string_pretty(&self.config.protected()?)
            .map_err(|_| FAILED.to_string())?;
        if let Some(directory) = self.config_path.parent() {
            fs::create_dir_all(directory).map_err(|_| FAILED.to_string())?;
        }
        fs::write(&self.config_path, json).map_err(|_| FAILED.to_string())
    }

    pub(crate) fn save_config(&mut self) {
        if let Err(error) = self.shortcut_draft.validate() {
            self.status = error;
            return;
        }
        if self.config.proxy_mode == net::ProxyMode::Custom {
            if let Err(error) = net::validate_proxy_url(&self.config.proxy_url) {
                self.status = error;
                return;
            }
        }
        net::set_proxy(self.config.proxy());
        self.config.shortcut = self.shortcut_draft.to_string();
        self.status = match self.write_config() {
            Ok(()) => "设置已保存。".into(),
            Err(error) => error,
        };
        if let Err(error) = self
            .client
            .send(ipc::Command::Config(Box::new(self.config.clone())))
        {
            self.status = error;
        }
    }

    fn choose_image(&mut self, ctx: &egui::Context) {
        let picked = rfd::FileDialog::new()
            .add_filter("图片", &["png", "jpg", "jpeg", "webp", "bmp"])
            .pick_file();
        if let Some(path) = picked {
            self.temporary_capture = None;
            self.selected_file = Some(path.clone());
            self.start_translation(path, ctx);
        }
    }

    fn start_screen_capture(&mut self, ctx: &egui::Context) {
        if self.capture_busy() {
            return;
        }
        self.status = "请在屏幕上拖动鼠标，框选需要翻译的区域。按 Esc 取消。".into();
        self.hotkey_capture_active = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        if let Err(error) = self
            .client
            .send(ipc::Command::Capture(Box::new(self.config.clone())))
        {
            self.hotkey_capture_active = false;
            self.status = error;
            self.reveal_main_window(ctx);
        }
    }

    fn handle_hotkey(&mut self, event: screen_clip::HotkeyEvent) {
        match event {
            screen_clip::HotkeyEvent::Ready(hotkey) => {
                let previous = self.active_hotkey.replace(hotkey);
                if previous.is_some_and(|previous| previous != hotkey) {
                    self.status = format!("全局快捷键已更新为 {hotkey}。");
                }
            }
            screen_clip::HotkeyEvent::Busy => {
                self.status = "截图选择器仍在运行，请先完成或取消当前框选。".into();
            }
            screen_clip::HotkeyEvent::Started => {
                self.hotkey_capture_active = true;
                self.status = "请在屏幕上拖动鼠标，框选需要翻译的区域。按 Esc 取消。".into();
            }
            screen_clip::HotkeyEvent::Captured(Ok(path)) => {
                self.selected_file = Some(path);
            }
            screen_clip::HotkeyEvent::Captured(Err(error)) => {
                self.hotkey_capture_active = false;
                if error == screen_clip::CANCELLED {
                    discard_provisional_popups(&mut self.popups);
                } else {
                    self.status = error.clone();
                    match self.popups.last_mut() {
                        Some(popup) if popup.provisional => {
                            popup.pending = false;
                            popup.provisional = false;
                            popup.status = self.status.clone();
                        }
                        _ => self.spawn_popup(None, false, false),
                    }
                }
                self.status = error;
            }
            screen_clip::HotkeyEvent::Failed { message, active } => {
                self.status = message;
                self.active_hotkey = active;
                // The listener fell back to the previous shortcut; keep the saved setting
                // in step so the next launch does not retry the rejected one.
                if let Some(active) = active {
                    if self.config.shortcut != active.to_string() {
                        self.config.shortcut = active.to_string();
                        self.shortcut_draft = active;
                        let _ = self.write_config();
                    }
                }
            }
        }
    }

    /// Hotkey captures leave the main window alone and show their result in the popup.
    fn accept_capture(&mut self, path: PathBuf, reveal_main_window: bool, ctx: &egui::Context) {
        self.temporary_capture = Some(path.clone());
        self.selected_file = Some(path.clone());
        self.settings_open = false;
        if reveal_main_window {
            self.reveal_main_window(ctx);
        }
        self.start_translation(path, ctx);
    }

    fn paste_image(&mut self, ctx: &egui::Context) {
        if self.busy() {
            return;
        }
        match screen_clip::paste_clipboard_image() {
            Ok(Some(path)) => self.accept_capture(path, true, ctx),
            Ok(None) => {}
            Err(error) => self.status = error,
        }
    }

    /// Returns false and opens the settings page when the selected channel lacks credentials.
    fn ensure_credentials(&mut self) -> bool {
        let config = &self.config;
        let missing = match config.mode {
            TranslationMode::Vision if config.api_key.trim().is_empty() => {
                Some("请先填写 API Key。")
            }
            TranslationMode::Vision
                if config.api_url.trim().is_empty() || config.model.trim().is_empty() =>
            {
                Some("请先填写 API URL 和模型名称。")
            }
            TranslationMode::Volcengine => {
                let (access_key, secret_key) = volcengine_credentials(config);
                (access_key.trim().is_empty() || secret_key.trim().is_empty())
                    .then_some("请先在设置中填写火山引擎 Access Key 和 Secret Key。")
            }
            _ => None,
        };
        if let Some(message) = missing {
            self.status = message.into();
            self.settings_open = true;
        }
        missing.is_none()
    }

    fn start_translation(&mut self, path: PathBuf, ctx: &egui::Context) {
        if !self.ensure_credentials() {
            return;
        }

        self.begin_remote_request();
        self.status = "正在识别并翻译…".into();
        ctx.request_repaint();

        let temporary = self.temporary_capture.as_ref() == Some(&path);
        if let Err(error) = self.client.send(ipc::Command::Image {
            config: Box::new(self.config.clone()),
            path,
            temporary,
        }) {
            self.request_rx = None;
            self.status = error;
        }
    }

    fn start_text_translation(&mut self, ctx: &egui::Context) {
        let source = self.result.source_text.trim().to_owned();
        if source.is_empty() {
            self.status = "请先在原文框输入或粘贴文字。".into();
            return;
        }
        if !self.ensure_credentials() {
            return;
        }

        self.begin_remote_request();
        self.result.source_text = source.clone();
        self.result.layout = None;
        self.result.translated_text.clear();
        self.status = "正在翻译…".into();
        ctx.request_repaint();

        if let Err(error) = self.client.send(ipc::Command::Text {
            config: Box::new(self.config.clone()),
            source,
        }) {
            self.request_rx = None;
            self.status = error;
        }
    }

    fn draw_result(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let palette = Palette::of(self.config.theme);
        let idle = !self.busy();
        let capture_idle = !self.capture_busy();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(capture_idle, primary_button(&palette, "框选屏幕"))
                .on_hover_text(format!("快捷键：{}", self.shortcut_label()))
                .clicked()
            {
                self.start_screen_capture(ctx);
            }
            if ui.add_enabled(idle, secondary_button("选择图片")).clicked() {
                self.choose_image(ctx);
            }
            if ui
                .add_enabled(idle, secondary_button("翻译原文"))
                .on_hover_text("翻译原文框中输入或修改过的文字")
                .clicked()
            {
                self.start_text_translation(ctx);
            }
            if ui
                .add_enabled(
                    idle && self.selected_file.is_some(),
                    secondary_button("重新翻译"),
                )
                .on_hover_text("对当前图片重新识别并翻译")
                .clicked()
            {
                if let Some(path) = self.selected_file.clone() {
                    self.start_translation(path, ctx);
                }
            }
            if let Some(path) = &self.selected_file {
                let name = if self.temporary_capture.as_ref() == Some(path) {
                    "截图"
                } else {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("已选择图片")
                };
                ui.add_space(6.0);
                ui.label(RichText::new(format!("当前图片：{name}")).color(palette.muted));
            }
        });
        ui.add_space(14.0);
        if let Some(entry) = self.result.dictionary.clone() {
            card(ui, &palette, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("dictionary")
                    .max_height(220.0)
                    .show(ui, |ui| draw_dictionary(ui, &palette, &entry));
            });
            ui.add_space(14.0);
        }

        let paste_released = ui.input(|input| {
            input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key: egui::Key::V,
                        pressed: false,
                        modifiers,
                        ..
                    } if modifiers.ctrl
                )
            })
        });
        let paste_keys_down = screen_clip::paste_keys_down();
        let source_hint = format!(
            "输入或粘贴文字，Ctrl+V 可直接粘贴图片\n也可以按 {} 框选屏幕",
            self.shortcut_label()
        );
        let mut source_focused = false;
        let mut source_action = None;
        let mut translation_action = None;
        let speak_label = |part| match self.speaker.status((tts::MAIN, part)) {
            tts::Status::Active => "停止朗读",
            _ => "朗读",
        };
        let speak_source = speak_label(tts::Part::Source);
        let speak_translation = speak_label(tts::Part::Translation);
        ui.columns(2, |columns| {
            (source_focused, source_action) = text_card(
                &mut columns[0],
                &palette,
                "原文",
                &mut self.result.source_text,
                &source_hint,
                &["清空", speak_source],
            );
            (_, translation_action) = text_card(
                &mut columns[1],
                &palette,
                "译文",
                &mut self.result.translated_text,
                "翻译结果会显示在这里",
                &["复制", speak_translation],
            );
        });
        match source_action {
            Some(0) => self.result.source_text.clear(),
            Some(_) => {
                let source = self.result.source_text.clone();
                let ocr_language = self.result.ocr_language.clone();
                self.toggle_speech(
                    (tts::MAIN, tts::Part::Source),
                    &source,
                    "",
                    ocr_language.as_deref(),
                    ctx,
                );
            }
            None => {}
        }
        match translation_action {
            Some(0) => {
                ctx.copy_text(self.result.translated_text.clone());
                self.status = "译文已复制到剪贴板。".into();
            }
            Some(_) => {
                let source = self.result.source_text.clone();
                let translation = self.result.translated_text.clone();
                let key = (tts::MAIN, tts::Part::Translation);
                self.toggle_speech(key, &source, &translation, None, ctx);
            }
            None => {}
        }
        if source_focused && ((paste_keys_down || paste_released) && !self.paste_key_down) {
            self.paste_image(ctx);
        }
        self.paste_key_down = paste_keys_down;
    }

    fn show_popups(&mut self, ctx: &egui::Context) {
        if self.popups.is_empty() {
            return;
        }
        let mut popups = std::mem::take(&mut self.popups);
        // One click that lands in any popup window keeps all of them open.
        let [x, y] = screen_clip::cursor_position();
        let cursor = egui::pos2(x as f32, y as f32);
        let click_inside_any = popups
            .iter()
            .any(|popup| popup.placed.is_some_and(|rect| rect.contains(cursor)));
        for index in 0..popups.len() {
            let occupied: Vec<_> = popups
                .iter()
                .enumerate()
                .filter(|(other_index, _)| *other_index != index)
                .filter_map(|(_, popup)| popup.placed)
                .collect();
            self.show_one_popup(ctx, &mut popups[index], click_inside_any, &occupied);
        }
        popups.retain(|popup| !popup.close_requested);
        if popups.iter().any(|popup| !popup.shown) {
            // A hidden popup appears on the next frame; do not wait for the polling interval.
            ctx.request_repaint();
        } else if popups.iter().any(|popup| !popup.pinned) {
            // Unpinned popups poll for dismissal; pinned ones repaint on input events.
            ctx.request_repaint_after(Duration::from_millis(30));
        }
        self.popups = popups;
    }

    fn show_one_popup(
        &mut self,
        ctx: &egui::Context,
        popup: &mut ResultPopup,
        click_inside_any: bool,
        occupied: &[egui::Rect],
    ) {
        if popup.dismissed(click_inside_any) {
            // Not showing the viewport this frame closes its window.
            popup.close_requested = true;
            ctx.request_repaint();
            return;
        }
        let palette = Palette::of(self.config.theme);
        let vision_mode = self.config.mode == TranslationMode::Vision;
        let root_scale = ctx.pixels_per_point();
        let page = popup.result.layout.clone().filter(|_| !popup.pending);
        if let Some(page) = &page {
            // Vision captures open as images; OCR prose retains its compact text default.
            popup
                .image_view
                .get_or_insert(vision_mode || page.dispersed);
        }
        let image_view = page.is_some() && popup.image_view == Some(true);
        let (_, width, _) = popup.layout_for_scale(page.as_ref(), image_view, root_scale);
        let first_placement = popup.placed.is_none();
        let initial = popup.place_avoiding(egui::vec2(width, popup.height) * root_scale, occupied);
        let mut builder = egui::ViewportBuilder::default()
            .with_title("OCR Translate 译文")
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_active(false);
        if first_placement {
            // Windows shows a new window at its default size and place before it takes the
            // requested ones, so the popup starts hidden instead of flashing there.
            builder = builder
                .with_visible(false)
                .with_inner_size([width, popup.height])
                .with_position([initial.x / root_scale, initial.y / root_scale]);
        }
        let id = egui::ViewportId::from_hash_of(egui::Id::new(("result_popup", popup.id)));
        let speech = PopupSpeech {
            translation: self.speaker.status((popup.id, tts::Part::Translation)),
            source: self.speaker.status((popup.id, tts::Part::Source)),
        };
        // With two-way translation the direction depends on the text, so say which it took.
        let target = self
            .config
            .two_way
            .then(|| target_for(&self.config, &popup.result.source_text))
            .flatten()
            .map(str::to_owned);
        let target = target.as_deref();
        let mut actions = PopupActions::default();
        ctx.show_viewport_immediate(id, builder, |ctx, _| {
            let scale = ctx.pixels_per_point();
            let (image_size, width, monitor_height) =
                popup.layout_for_scale(page.as_ref(), image_view, scale);
            let max_height = if image_view {
                monitor_height * 0.9
            } else {
                POPUP_MAX_HEIGHT
            };
            let content_height = egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(palette.surface)
                        .stroke(Stroke::new(1.0_f32, palette.border))
                        .inner_margin(POPUP_MARGIN),
                )
                .show(ctx, |ui| {
                    ui.scope(|ui| {
                        popup.draw(ui, &palette, image_size, target, &speech, &mut actions)
                    })
                    .response
                    .rect
                    .height()
                })
                .inner;

            // Fit the window to its content unless the user took over its geometry.
            let height = (content_height + 2.0 * f32::from(POPUP_MARGIN)).clamp(80.0, max_height);
            let size = if popup.user_sized {
                popup
                    .placed
                    .map_or(egui::vec2(width, height) * scale, |rect| rect.size())
            } else {
                egui::vec2(width, height) * scale
            };
            let first_frame = popup.placed.is_none();
            let corner = match popup.placed {
                Some(rect) if popup.moved || popup.shown => popup.settle(rect.min, size),
                _ => popup.place_avoiding(size, occupied),
            };
            let rect = egui::Rect::from_min_size(corner, size);
            let settled = popup.placed == Some(rect);
            if !settled {
                popup.placed = Some(rect);
                popup.width = size.x / scale;
                popup.height = size.y / scale;
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size / scale));
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                    corner.x / scale,
                    corner.y / scale,
                )));
            }
            // The hidden window took its size and place after the first frame; from the
            // second on it is shown, and later content changes grow it where it stands.
            if !popup.shown && !first_frame {
                popup.shown = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            if ctx.input(|input| input.viewport().close_requested()) {
                actions.close = true;
            }
        });
        if let Some(part) = actions.toggle_speech {
            let result = &popup.result;
            self.toggle_speech(
                (popup.id, part),
                &result.source_text,
                &result.translated_text,
                result.ocr_language.as_deref(),
                ctx,
            );
        }
        if actions.open_main_window {
            self.lightweight = false;
            let _ = self.client.send(ipc::Command::Open(ipc::View::Main));
            self.settings_open = false;
            self.reveal_main_window(ctx);
            actions.close = true;
        }
        if actions.close {
            popup.close_requested = true;
        }
    }

    fn draw_status_bar(&self, ui: &mut egui::Ui, palette: &Palette) {
        egui::Sides::new().shrink_left().show(
            ui,
            |ui| {
                if self.busy() {
                    ui.add(egui::Spinner::new().size(12.0).color(palette.accent));
                } else {
                    let (dot, _) =
                        ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                    ui.painter()
                        .circle_filled(dot.center(), 3.5, palette.accent);
                }
                ui.add(
                    egui::Label::new(RichText::new(&self.status).color(palette.text)).truncate(),
                );
            },
            |ui| {
                let shortcut = self
                    .active_hotkey
                    .map_or_else(|| "快捷键未注册".into(), |hotkey| hotkey.to_string());
                ui.label(
                    RichText::new(format!("{}  ·  {shortcut}", self.config.mode.short_label()))
                        .color(palette.muted),
                );
            },
        );
    }
}

impl eframe::App for OcrTranslateApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_backend(ctx);
        if ctx.input(|input| input.viewport().close_requested())
            && !self.exit_requested
            && self.tray_available
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.apply_close_behavior(self.config.close_behavior, ctx);
        }
        if self.exit_requested {
            return;
        }
        self.poll_usage(ctx);
        if let Some(((window, _), error)) = self.speaker.poll() {
            if window == tts::MAIN || window == tts::SAMPLE {
                self.status = error;
            }
        }
        if !self.main_visible || !tray::main_window_visible() {
            // Workers and native tray/hotkey events wake the root window when needed.
            self.show_popups(ctx);
            self.finish_frame(ctx);
            return;
        }
        let palette = Palette::of(self.config.theme);

        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::new()
                    .fill(palette.surface)
                    .inner_margin(egui::Margin::symmetric(20, 12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("OCR Translate")
                            .heading()
                            .strong()
                            .color(palette.text),
                    );
                    ui.add_space(6.0);
                    ui.label(RichText::new("截图识别 · 即时翻译").color(palette.muted));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        segmented(
                            ui,
                            &palette,
                            &mut self.settings_open,
                            &[(false, "翻译"), (true, "设置")],
                        );
                    });
                });
            });

        egui::TopBottomPanel::bottom("status_bar")
            .frame(
                egui::Frame::new()
                    .fill(palette.surface)
                    .inner_margin(egui::Margin::symmetric(20, 8)),
            )
            .show(ctx, |ui| self.draw_status_bar(ui, &palette));

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(palette.background)
                    .inner_margin(egui::Margin::same(20)),
            )
            .show(ctx, |ui| {
                if self.settings_open {
                    egui::ScrollArea::vertical()
                        .auto_shrink(false)
                        .show(ui, |ui| self.draw_settings(ui));
                } else {
                    self.draw_result(ui, ctx);
                }
            });
        self.show_popups(ctx);
        self.finish_frame(ctx);
    }
}

fn main() -> eframe::Result {
    if !std::env::args().any(|arg| arg == "--ui-child") {
        return background::run()
            .map_err(|error| eframe::Error::AppCreation(Box::new(std::io::Error::other(error))));
    }
    run_ui()
}

// Private UI-child test hook. Unlike APPDATA overrides, an explicit path does not depend on
// Windows Known Folder resolution and cannot accidentally load the user's real credentials.
fn ui_test_config_path(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<Option<PathBuf>, String> {
    let mut args = args.into_iter();
    let mut path = None;
    while let Some(arg) = args.next() {
        if arg == "--ui-test-config" {
            if path.is_some() {
                return Err("测试配置路径不能重复指定。".into());
            }
            let value = args.next().map(PathBuf::from).ok_or("缺少测试配置路径。")?;
            if !value.is_absolute() {
                return Err("测试配置必须使用绝对路径。".into());
            }
            path = Some(value);
        }
    }
    Ok(path)
}

fn run_ui() -> eframe::Result {
    let config_path = ui_test_config_path(std::env::args_os().skip(1))
        .map_err(|error| eframe::Error::AppCreation(Box::new(std::io::Error::other(error))))?
        .unwrap_or_else(config_path);
    // winit/file dialogs expect the UI thread to be STA; its runtime is independent of the parent.
    let _apartment = winrt_runtime::Apartment::sta()
        .map_err(|error| eframe::Error::AppCreation(Box::new(std::io::Error::other(error))))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_visible(false)
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon_256.png"))
                    .expect("invalid application icon"),
            )
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([760.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "OCR Translate",
        options,
        Box::new(move |cc| {
            install_system_fonts(&cc.egui_ctx);
            Ok(Box::new(OcrTranslateApp::new(cc, config_path)))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_test_config_override_requires_one_absolute_path() {
        let parse = |args: &[&str]| ui_test_config_path(args.iter().map(std::ffi::OsString::from));
        assert_eq!(parse(&["--ui-child"]).unwrap(), None);
        assert!(parse(&["--ui-child", "--ui-test-config"]).is_err());
        assert!(parse(&["--ui-test-config", "relative.json"]).is_err());
        let path = r"C:\isolated test\config.json";
        assert_eq!(
            parse(&["--ui-child", "--ui-test-config", path]).unwrap(),
            Some(PathBuf::from(path))
        );
        assert!(parse(&["--ui-test-config", path, "--ui-test-config", path]).is_err());
    }
}
