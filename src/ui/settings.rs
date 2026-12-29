//! Settings view cards and Volcengine monthly usage polling.

use std::{sync::mpsc, thread, time::Duration};

use eframe::egui::{self, RichText};

use crate::{
    config::{
        language_name_to_ocr_hint, volcengine_credentials, CloseBehavior, ThemeMode,
        TranslationMode, FONT_SIZE_RANGE,
    },
    free_translate, net, screen_clip, tray, tts,
    ui::theme::{
        apply_appearance, card, draw_about_card, field_label, format_chars, hint, language_field,
        primary_button, secondary_button, section_title, segmented, text_field, two_way_hint,
        Palette,
    },
    volcengine, windows_ocr, OcrTranslateApp,
};

impl OcrTranslateApp {
    pub(crate) fn draw_settings(&mut self, ui: &mut egui::Ui) {
        let palette = Palette::of(self.config.theme);
        let width = ui.available_width().min(680.0);
        ui.horizontal(|ui| {
            ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
            ui.vertical(|ui| {
                ui.set_width(width);
                ui.add_space(4.0);
                self.draw_appearance_card(ui, &palette);
                ui.add_space(14.0);
                self.draw_channel_card(ui, &palette);
                ui.add_space(14.0);
                self.draw_speech_card(ui, &palette);
                ui.add_space(14.0);
                self.draw_shortcut_card(ui, &palette);
                ui.add_space(14.0);
                self.draw_proxy_card(ui, &palette);
                ui.add_space(18.0);
                ui.horizontal(|ui| {
                    if ui.add(primary_button(&palette, "保存设置")).clicked() {
                        self.save_config();
                    }
                    ui.add_space(8.0);
                    hint(
                        ui,
                        &palette,
                        "配置保存在当前用户的应用数据目录，密钥已加密。",
                    );
                });
                ui.add_space(18.0);
                draw_about_card(ui, &palette);
                ui.add_space(12.0);
            });
        });
    }

    fn draw_appearance_card(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        card(ui, palette, |ui| {
            section_title(
                ui,
                palette,
                "外观",
                "主题与字号会立即预览，保存后下次启动仍然生效。",
            );
            egui::Grid::new("appearance")
                .num_columns(2)
                .spacing([24.0, 14.0])
                .show(ui, |ui| {
                    field_label(ui, palette, "主题");
                    if segmented(
                        ui,
                        palette,
                        &mut self.config.theme,
                        &[(ThemeMode::Day, "日间"), (ThemeMode::Night, "夜间")],
                    ) {
                        apply_appearance(ui.ctx(), &self.config);
                    }
                    ui.end_row();

                    field_label(ui, palette, "字号");
                    if ui
                        .add(
                            egui::Slider::new(&mut self.config.font_size, FONT_SIZE_RANGE)
                                .suffix(" px"),
                        )
                        .changed()
                    {
                        apply_appearance(ui.ctx(), &self.config);
                    }
                    ui.end_row();

                    field_label(ui, palette, "关闭主窗口时");
                    egui::ComboBox::from_id_salt("close_behavior")
                        .selected_text(self.config.close_behavior.label())
                        .show_ui(ui, |ui| {
                            for behavior in [CloseBehavior::Tray, CloseBehavior::Exit] {
                                ui.selectable_value(
                                    &mut self.config.close_behavior,
                                    behavior,
                                    behavior.label(),
                                );
                            }
                        });
                    ui.end_row();
                });
        });
    }

    fn draw_channel_card(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        card(ui, palette, |ui| {
            section_title(ui, palette, "翻译", "选择翻译渠道和语言。");
            field_label(ui, palette, "翻译渠道");
            egui::ComboBox::from_id_salt("translation_mode")
                .width(ui.available_width())
                .selected_text(self.config.mode.label())
                .show_ui(ui, |ui| {
                    for mode in [
                        TranslationMode::Tencent,
                        TranslationMode::Google,
                        TranslationMode::Volcengine,
                        TranslationMode::Vision,
                    ] {
                        ui.selectable_value(&mut self.config.mode, mode, mode.label());
                    }
                });
            match self.config.mode {
                TranslationMode::Tencent | TranslationMode::Google => {
                    hint(
                        ui,
                        palette,
                        "免 Key 渠道使用第三方网页接口，可用性会随服务方变化。",
                    );
                }
                TranslationMode::Volcengine => {
                    let (access_key, secret_key) = volcengine_credentials(&self.config);
                    let configured = !access_key.trim().is_empty() && !secret_key.trim().is_empty();
                    if configured {
                        ui.add_space(8.0);
                        self.draw_volcengine_usage(ui, palette);
                    } else {
                        hint(ui, palette, "火山凭证尚未配置，填写后点击“保存设置”。");
                    }
                }
                TranslationMode::Vision => {}
            }
            ui.add_space(14.0);

            if self.config.mode == TranslationMode::Vision {
                field_label(ui, palette, "API URL");
                ui.add(text_field(&mut self.config.api_url).desired_width(f32::INFINITY));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    field_label(ui, palette, "API Key");
                    ui.checkbox(&mut self.show_api_key, "显示");
                });
                ui.add(
                    text_field(&mut self.config.api_key)
                        .desired_width(f32::INFINITY)
                        .password(!self.show_api_key),
                );
                ui.add_space(10.0);
                field_label(ui, palette, "模型");
                ui.add(text_field(&mut self.config.model).desired_width(f32::INFINITY));
                ui.add_space(10.0);
            } else {
                if self.config.mode == TranslationMode::Volcengine {
                    ui.horizontal(|ui| {
                        field_label(ui, palette, "Access Key (AK)");
                        ui.checkbox(&mut self.show_volcengine_keys, "显示密钥");
                    });
                    ui.add(
                        text_field(&mut self.config.volcengine_access_key)
                            .desired_width(f32::INFINITY)
                            .password(!self.show_volcengine_keys),
                    );
                    ui.add_space(10.0);
                    field_label(ui, palette, "Secret Key (SK)");
                    ui.add(
                        text_field(&mut self.config.volcengine_secret_key)
                            .desired_width(f32::INFINITY)
                            .password(!self.show_volcengine_keys),
                    );
                    hint(
                        ui,
                        palette,
                        "开发环境也兼容 VOLCENGINE_ACCESS_KEY / VOLCENGINE_SECRET_KEY 环境变量。",
                    );
                    ui.add_space(10.0);
                }

                field_label(ui, palette, "原文识别语言");
                egui::ComboBox::from_id_salt("ocr_language")
                    .width(ui.available_width())
                    .selected_text(if self.config.ocr_language == "auto" {
                        "自动识别（已安装语言）"
                    } else {
                        &self.config.ocr_language
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.config.ocr_language,
                            "auto".into(),
                            "自动识别（已安装语言）",
                        );
                        for language in &self.ocr_languages {
                            ui.selectable_value(
                                &mut self.config.ocr_language,
                                language.clone(),
                                language,
                            );
                        }
                    });
                if self.ocr_languages.is_empty() {
                    hint(
                        ui,
                        palette,
                        "未检测到 Windows OCR 语言包，请在系统语言设置中安装。",
                    );
                } else if self.config.ocr_language == "auto" {
                    hint(
                        ui,
                        palette,
                        &format!(
                            "将在已安装的 OCR 语言（{}）中自动识别匹配。",
                            self.ocr_languages.join("、")
                        ),
                    );
                } else if self.config.two_way {
                    hint(
                        ui,
                        palette,
                        "已开启智能翻译方向，框选截图也会自动结合目标与第二语言对应的已安装 OCR 语言包识别。",
                    );
                }
                if self.config.two_way && !self.ocr_languages.is_empty() {
                    let mut missing: Vec<&str> = Vec::new();
                    for name in [
                        self.config.target_language.as_str(),
                        self.config.second_language.as_str(),
                    ] {
                        let is_missing = language_name_to_ocr_hint(name).is_some_and(|hint_tag| {
                            !windows_ocr::has_installed_language_for_hint(
                                hint_tag,
                                &self.ocr_languages,
                            )
                        });
                        if is_missing && !missing.contains(&name) {
                            missing.push(name);
                        }
                    }
                    if !missing.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "提示：尚未检测到{}对应的 Windows OCR 语言包，框选该语言可能无法识别，请在 Windows 设置 → 时间和语言 中添加。",
                                missing.join("、")
                            ))
                            .small()
                            .color(palette.danger),
                        );
                    }
                }
                ui.add_space(10.0);
            }

            let free_form = self.config.mode == TranslationMode::Vision;
            field_label(ui, palette, "目标语言");
            language_field(
                ui,
                "target_language",
                &mut self.config.target_language,
                free_form,
            );
            ui.add_space(10.0);
            ui.checkbox(&mut self.config.two_way, "智能翻译方向")
                .on_hover_text("中文原文译成英文、外文原文译成中文这类互译，不用来回切换目标语言");
            if self.config.two_way {
                ui.add_space(6.0);
                field_label(ui, palette, "原文已是目标语言时译成");
                language_field(
                    ui,
                    "second_language",
                    &mut self.config.second_language,
                    free_form,
                );
                hint(ui, palette, &two_way_hint(&self.config));
            }
        });
    }

    fn draw_speech_card(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        card(ui, palette, |ui| {
            section_title(
                ui,
                palette,
                "朗读",
                "在悬浮窗或主窗口朗读原文和译文：译文按目标语言、原文按文字和识别语言选择语音。",
            );
            field_label(ui, palette, "朗读引擎");
            egui::ComboBox::from_id_salt("tts_engine")
                .width(ui.available_width())
                .selected_text(self.config.tts_engine.label())
                .show_ui(ui, |ui| {
                    for engine in tts::Engine::ALL {
                        ui.selectable_value(&mut self.config.tts_engine, engine, engine.label());
                    }
                });
            match self.config.tts_engine {
                tts::Engine::Windows => {
                    let languages = self
                        .speech_languages
                        .get_or_insert_with(tts::installed_languages);
                    if languages.is_empty() {
                        hint(
                            ui,
                            palette,
                            "未检测到 Windows 语音，请在 Windows 设置 → 时间和语言 → 语音 中添加。",
                        );
                    } else {
                        hint(
                            ui,
                            palette,
                            &format!(
                                "离线朗读，不上传文字。已安装语音：{}。缺少的语言可在 Windows 设置 → 时间和语言 → 语音 中添加。",
                                languages.join("、")
                            ),
                        );
                    }
                }
                tts::Engine::Google => hint(
                    ui,
                    palette,
                    "免 Key 网页接口，译文会发送到 Google；可能受限流或网络影响，不支持调节语速。",
                ),
                tts::Engine::Azure => {
                    hint(
                        ui,
                        palette,
                        "在 Azure 门户创建“语音服务”资源并选择免费 F0 定价层：每月 50 万字符神经语音，用完后限流，不会扣费。",
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        field_label(ui, palette, "密钥");
                        ui.checkbox(&mut self.show_azure_key, "显示");
                    });
                    ui.add(
                        text_field(&mut self.config.azure_speech_key)
                            .desired_width(f32::INFINITY)
                            .password(!self.show_azure_key),
                    );
                    ui.add_space(10.0);
                    field_label(ui, palette, "区域");
                    ui.add(
                        text_field(&mut self.config.azure_speech_region)
                            .desired_width(f32::INFINITY),
                    );
                    hint(
                        ui,
                        palette,
                        "填写资源所在区域的英文代码，例如 eastasia、eastus。",
                    );
                }
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                field_label(ui, palette, "语速");
                ui.add_enabled(
                    self.config.tts_engine != tts::Engine::Google,
                    egui::Slider::new(&mut self.config.tts_rate, tts::RATE_RANGE)
                        .step_by(0.05)
                        .suffix("×"),
                );
            });
            ui.add_space(10.0);
            let sample = (tts::SAMPLE, tts::Part::Translation);
            let label = match self.speaker.status(sample) {
                tts::Status::Active => "停止试听",
                _ => "试听",
            };
            if ui
                .add(secondary_button(label))
                .on_hover_text("用当前设置（无需先保存）朗读一句目标语言示例")
                .clicked()
            {
                let target = free_translate::target_code(
                    &self.config.target_language,
                    TranslationMode::Google,
                )
                .ok();
                let text = tts::sample_text(tts::voice_for(target, "")).to_owned();
                self.toggle_speech(sample, "", &text, None, ui.ctx());
            }
            if let tts::Status::Failed(error) = self.speaker.status(sample) {
                ui.add(egui::Label::new(RichText::new(error).small().color(palette.danger)).wrap());
            }
        });
    }

    fn refresh_usage(&mut self, ctx: &egui::Context) {
        if self.usage_rx.is_some() {
            return;
        }
        let (access_key, secret_key) = volcengine_credentials(&self.config);
        let (tx, rx) = mpsc::channel();
        self.usage_rx = Some(rx);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(volcengine::query_usage(&access_key, &secret_key));
            tray::wake(&ctx);
        });
    }

    pub(crate) fn poll_usage(&mut self, ctx: &egui::Context) {
        let received = self.usage_rx.as_ref().map(|rx| rx.try_recv());
        match received {
            Some(Ok(result)) => {
                self.usage_rx = None;
                self.volcengine_usage = Some(result);
            }
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.usage_rx = None;
                self.volcengine_usage = Some(Err("费用查询意外结束。".into()));
            }
            Some(Err(mpsc::TryRecvError::Empty)) if tray::main_window_visible() => {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
            _ => {}
        }
    }

    /// Free-tier usage this month and the account balance, queried once when first shown.
    fn draw_volcengine_usage(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        if self.volcengine_usage.is_none() && self.usage_rx.is_none() {
            self.refresh_usage(ui.ctx());
        }
        egui::Frame::new()
            .fill(palette.input)
            .corner_radius(8u8)
            .inner_margin(12i8)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("本月免费额度").strong().color(palette.text));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.usage_rx.is_some() {
                            ui.add(egui::Spinner::new().size(12.0).color(palette.accent));
                        } else if ui
                            .add(
                                egui::Button::new(RichText::new("刷新").color(palette.accent))
                                    .frame(false),
                            )
                            .clicked()
                        {
                            self.refresh_usage(ui.ctx());
                        }
                    });
                });
                match &self.volcengine_usage {
                    None => hint(ui, palette, "正在查询…"),
                    Some(Err(error)) => {
                        ui.label(RichText::new(error).small().color(palette.danger));
                        hint(ui, palette, "查询用量需要该 AK 拥有费用中心的读取权限。");
                    }
                    Some(Ok(usage)) => {
                        let total = volcengine::FREE_CHARS_PER_MONTH;
                        let fraction = (usage.used_chars / total).clamp(0.0, 1.0) as f32;
                        let remaining = (total - usage.used_chars).max(0.0);
                        ui.label(
                            RichText::new(format!(
                                "已用 {} / {} 字符，剩余 {}",
                                format_chars(usage.used_chars),
                                format_chars(total),
                                format_chars(remaining)
                            ))
                            .color(palette.text),
                        );
                        let color = if fraction >= 0.9 {
                            palette.danger
                        } else {
                            palette.accent
                        };
                        // Drawn by hand: the built-in bar's track matches this panel's fill.
                        let (track, _) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), 6.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().rect_filled(track, 3.0, palette.border);
                        let mut filled = track;
                        filled.set_width((track.width() * fraction).max(6.0));
                        ui.painter().rect_filled(filled, 3.0, color);
                        if usage.used_chars > total {
                            ui.label(
                                RichText::new("免费额度已用完，超出部分按量从余额扣费。")
                                    .small()
                                    .color(palette.danger),
                            );
                        }
                        let currency = if usage.currency == "CNY" {
                            "元"
                        } else {
                            usage.currency.as_str()
                        };
                        ui.label(
                            RichText::new(format!("账户可用余额：{} {currency}", usage.balance))
                                .color(palette.text),
                        );
                        hint(
                            ui,
                            palette,
                            "数据来自火山账单，可能延迟数小时；按整个账号统计。",
                        );
                    }
                }
            });
    }

    fn draw_proxy_card(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        card(ui, palette, |ui| {
            section_title(ui, palette, "网络代理", "翻译请求使用的代理，保存后生效。");
            segmented(
                ui,
                palette,
                &mut self.config.proxy_mode,
                &[
                    (net::ProxyMode::System, "跟随系统"),
                    (net::ProxyMode::None, "不使用"),
                    (net::ProxyMode::Custom, "自定义"),
                ],
            );
            ui.add_space(4.0);
            match self.config.proxy_mode {
                net::ProxyMode::System => hint(
                    ui,
                    palette,
                    "使用 Windows 设置中的代理；Clash 等工具开启“系统代理”后会自动生效。",
                ),
                net::ProxyMode::None => hint(ui, palette, "所有翻译请求直接连接，不经过代理。"),
                net::ProxyMode::Custom => {
                    ui.add_space(6.0);
                    field_label(ui, palette, "代理地址");
                    ui.add(text_field(&mut self.config.proxy_url).desired_width(f32::INFINITY));
                    match net::validate_proxy_url(&self.config.proxy_url) {
                        Ok(()) => hint(
                            ui,
                            palette,
                            "支持 http:// 和 socks5://，例如 http://127.0.0.1:7890。",
                        ),
                        Err(error) => {
                            ui.label(RichText::new(error).small().color(palette.danger));
                        }
                    }
                }
            }
        });
    }

    fn draw_shortcut_card(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        card(ui, palette, |ui| {
            section_title(
                ui,
                palette,
                "全局快捷键",
                "在任何窗口按下即可框选屏幕并翻译。",
            );
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.shortcut_draft.ctrl, "Ctrl");
                ui.checkbox(&mut self.shortcut_draft.alt, "Alt");
                ui.checkbox(&mut self.shortcut_draft.shift, "Shift");
                ui.add_space(4.0);
                egui::ComboBox::from_id_salt("shortcut_key")
                    .width(72.0)
                    .selected_text(screen_clip::Hotkey::key_name(self.shortcut_draft.key))
                    .show_ui(ui, |ui| {
                        for key in screen_clip::Hotkey::key_choices() {
                            ui.selectable_value(
                                &mut self.shortcut_draft.key,
                                key,
                                screen_clip::Hotkey::key_name(key),
                            );
                        }
                    });
            });
            ui.add_space(4.0);
            match (self.shortcut_draft.validate(), self.active_hotkey) {
                (Err(error), _) => hint(ui, palette, &error),
                (Ok(()), Some(active)) if active != self.shortcut_draft => hint(
                    ui,
                    palette,
                    &format!(
                        "当前生效：{active}。点击“保存设置”后改为 {}。",
                        self.shortcut_draft
                    ),
                ),
                (Ok(()), Some(active)) => hint(ui, palette, &format!("当前生效：{active}")),
                (Ok(()), None) => hint(
                    ui,
                    palette,
                    "当前没有生效的全局快捷键，点击“保存设置”重试注册。",
                ),
            }
        });
    }
}
