//! Visual theme palette, shared egui widgets, capture overlay painter, and system font fallback.

use std::{fs, path::PathBuf, sync::Arc};

use eframe::egui::{self, Color32, RichText, Stroke};

use crate::{
    config::{
        AppConfig, ThemeMode, TranslationMode, APP_VERSION, FONT_SIZE_RANGE, OFFICIAL_WEBSITE,
        TARGET_LANGUAGES,
    },
    dictionary, free_translate, language, layout,
};

/// Colours shared by the custom widgets and the egui visuals for one theme.
pub struct Palette {
    pub background: Color32,
    pub surface: Color32,
    pub input: Color32,
    pub hover: Color32,
    pub pressed: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub danger: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
}

impl Palette {
    pub fn of(theme: ThemeMode) -> Self {
        match theme {
            ThemeMode::Day => Self {
                background: Color32::from_rgb(0xF3, 0xF4, 0xF7),
                surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                input: Color32::from_rgb(0xF6, 0xF7, 0xF9),
                hover: Color32::from_rgb(0xEC, 0xEE, 0xF2),
                pressed: Color32::from_rgb(0xE2, 0xE5, 0xEB),
                border: Color32::from_rgb(0xE1, 0xE4, 0xEA),
                text: Color32::from_rgb(0x1F, 0x23, 0x29),
                muted: Color32::from_rgb(0x6B, 0x72, 0x80),
                danger: Color32::from_rgb(0xD9, 0x3F, 0x3F),
                accent: Color32::from_rgb(0x3B, 0x6E, 0xF5),
                on_accent: Color32::WHITE,
            },
            ThemeMode::Night => Self {
                background: Color32::from_rgb(0x14, 0x16, 0x1B),
                surface: Color32::from_rgb(0x1C, 0x1F, 0x26),
                input: Color32::from_rgb(0x23, 0x27, 0x2F),
                hover: Color32::from_rgb(0x2B, 0x30, 0x3A),
                pressed: Color32::from_rgb(0x33, 0x39, 0x45),
                border: Color32::from_rgb(0x2D, 0x32, 0x3C),
                text: Color32::from_rgb(0xE6, 0xE8, 0xEC),
                muted: Color32::from_rgb(0x8B, 0x93, 0xA1),
                danger: Color32::from_rgb(0xF2, 0x6D, 0x6D),
                accent: Color32::from_rgb(0x5B, 0x8C, 0xFF),
                on_accent: Color32::WHITE,
            },
        }
    }
}

pub fn apply_appearance(ctx: &egui::Context, config: &AppConfig) {
    let palette = Palette::of(config.theme);
    let mut visuals = match config.theme {
        ThemeMode::Day => egui::Visuals::light(),
        ThemeMode::Night => egui::Visuals::dark(),
    };
    visuals.panel_fill = palette.background;
    visuals.window_fill = palette.surface;
    visuals.window_stroke = Stroke::new(1.0_f32, palette.border);
    visuals.extreme_bg_color = palette.input;
    visuals.text_edit_bg_color = Some(palette.input);
    visuals.faint_bg_color = palette.input;
    visuals.hyperlink_color = palette.accent;
    visuals.selection.bg_fill = palette.accent.gamma_multiply(0.45);
    visuals.selection.stroke = Stroke::new(1.0_f32, palette.accent);
    visuals.window_corner_radius = egui::CornerRadius::same(12);
    visuals.menu_corner_radius = egui::CornerRadius::same(8);
    let shadow = egui::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(match config.theme {
            ThemeMode::Day => 30,
            ThemeMode::Night => 90,
        }),
    };
    visuals.window_shadow = shadow;
    visuals.popup_shadow = shadow;

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = palette.surface;
    widgets.noninteractive.weak_bg_fill = palette.surface;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, palette.border);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.noninteractive.corner_radius = egui::CornerRadius::same(8);
    for (state, fill, stroke) in [
        (&mut widgets.inactive, palette.input, palette.border),
        (
            &mut widgets.hovered,
            palette.hover,
            palette.accent.gamma_multiply(0.6),
        ),
        (&mut widgets.active, palette.pressed, palette.accent),
        (&mut widgets.open, palette.input, palette.border),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0_f32, stroke);
        state.fg_stroke = Stroke::new(1.0_f32, palette.text);
        state.corner_radius = egui::CornerRadius::same(8);
        state.expansion = 0.0;
    }
    ctx.set_visuals(visuals);

    let size = config
        .font_size
        .clamp(*FONT_SIZE_RANGE.start(), *FONT_SIZE_RANGE.end()) as f32;
    let mut style = (*ctx.style()).clone();
    for (text_style, font_size) in [
        (egui::TextStyle::Body, size),
        (egui::TextStyle::Button, size),
        (egui::TextStyle::Monospace, size),
        (egui::TextStyle::Heading, size + 5.0),
        (egui::TextStyle::Small, (size - 2.0).max(10.0)),
    ] {
        if let Some(font) = style.text_styles.get_mut(&text_style) {
            font.size = font_size;
        }
    }
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(14.0, 6.0);
    style.spacing.interact_size.y = size + 16.0;
    style.spacing.slider_width = 260.0;
    style.visuals.slider_trailing_fill = true;
    ctx.set_style(style);
    ctx.request_repaint();
}

/// Draws the capture and, unless `original` is set, paints each translated block over its
/// source text in the sampled colours. Hovering a block shows its source text.
pub fn paint_translated_capture(
    ui: &mut egui::Ui,
    texture: &egui::TextureHandle,
    page: &layout::ImageLayout,
    size: egui::Vec2,
    original: bool,
) {
    const MIN_FONT: f32 = 7.0;
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    painter.image(texture.id(), rect, uv, Color32::WHITE);
    let scale = size.x / page.width as f32;
    let mut hovered = None;
    for block in &page.blocks {
        let [x, y, width, height] = block.rect;
        let area = egui::Rect::from_min_size(
            rect.min + egui::vec2(x, y) * scale,
            egui::vec2(width, height) * scale,
        );
        if response
            .hover_pos()
            .is_some_and(|pointer| area.contains(pointer))
        {
            hovered = Some(block.source.clone());
        }
        let Some(text) = block.translated.as_ref().filter(|_| !original) else {
            continue;
        };
        let [r, g, b] = block.background;
        painter.rect_filled(area.expand(2.0), 2.0, Color32::from_rgb(r, g, b));
        let [r, g, b] = block.foreground;
        let color = Color32::from_rgb(r, g, b);
        // Start near the source font size and shrink until the text fits the source box.
        let mut font_size = (block.line_height * scale * 0.95).max(MIN_FONT);
        let galley = loop {
            let galley = painter.layout(
                text.clone(),
                egui::FontId::proportional(font_size),
                color,
                area.width().max(1.0),
            );
            if galley.size().y <= area.height() * 1.15 || font_size <= MIN_FONT {
                break galley;
            }
            font_size = (font_size * 0.9).max(MIN_FONT);
        };
        let top = area.center().y - galley.size().y / 2.0;
        painter.galley(egui::pos2(area.left(), top), galley, color);
    }
    if let Some(source) = hovered {
        response.on_hover_text(source);
    }
}

pub fn draw_dictionary(ui: &mut egui::Ui, palette: &Palette, entry: &dictionary::Entry) {
    ui.horizontal_wrapped(|ui| {
        let size = ui.style().text_styles[&egui::TextStyle::Body].size + 4.0;
        ui.label(
            RichText::new(&entry.word)
                .size(size)
                .strong()
                .color(palette.text),
        );
        for (label, phonetic) in [("英", &entry.uk_phonetic), ("美", &entry.us_phonetic)] {
            if let Some(phonetic) = phonetic {
                ui.label(RichText::new(format!("{label} /{phonetic}/")).color(palette.muted));
            }
        }
    });
    for (pos, meaning) in &entry.senses {
        ui.horizontal_top(|ui| {
            if !pos.is_empty() {
                ui.label(RichText::new(pos).strong().color(palette.accent));
            }
            ui.add(
                egui::Label::new(RichText::new(meaning).color(palette.text))
                    .wrap()
                    .selectable(true),
            );
        });
    }
    if !entry.forms.is_empty() {
        let forms: Vec<String> = entry
            .forms
            .iter()
            .map(|(name, value)| format!("{name} {value}"))
            .collect();
        hint(ui, palette, &forms.join(" · "));
    }
    if !entry.examples.is_empty() {
        egui::CollapsingHeader::new(
            RichText::new(format!("例句（{}）", entry.examples.len())).color(palette.accent),
        )
        .id_salt(("examples", &entry.word))
        .show(ui, |ui| {
            for (english, chinese) in &entry.examples {
                ui.add(
                    egui::Label::new(RichText::new(english).color(palette.text))
                        .wrap()
                        .selectable(true),
                );
                ui.add(egui::Label::new(RichText::new(chinese).color(palette.muted)).wrap());
                ui.add_space(4.0);
            }
        });
    }
}

/// `16207` → "1.6 万", `2000000` → "200 万", small numbers as they are.
pub fn format_chars(chars: f64) -> String {
    if chars >= 10_000.0 {
        let wan = chars / 10_000.0;
        if (wan - wan.round()).abs() < 0.05 {
            format!("{} 万", wan.round())
        } else {
            format!("{wan:.1} 万")
        }
    } else {
        format!("{}", chars.round())
    }
}

pub fn card<R>(
    ui: &mut egui::Ui,
    palette: &Palette,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    egui::Frame::new()
        .fill(palette.surface)
        .stroke(Stroke::new(1.0_f32, palette.border))
        .corner_radius(12u8)
        .inner_margin(18i8)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui)
        })
}

pub fn draw_about_card(
    ui: &mut egui::Ui,
    palette: &Palette,
) -> egui::InnerResponse<egui::Response> {
    card(ui, palette, |ui| {
        section_title(ui, palette, "关于", "应用信息与官方入口。");
        ui.horizontal_wrapped(|ui| {
            let size = ui.style().text_styles[&egui::TextStyle::Body].size + 3.0;
            ui.label(
                RichText::new("OCR Translate")
                    .size(size)
                    .strong()
                    .color(palette.text),
            );
            egui::Frame::new()
                .fill(palette.input)
                .corner_radius(6u8)
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!("v{APP_VERSION}"))
                            .small()
                            .color(palette.muted),
                    );
                });
        });
        hint(ui, palette, "轻量的 Windows 截图 OCR 与翻译工具。");
        ui.add_space(12.0);
        field_label(ui, palette, "官方网站 · GitHub 仓库");
        ui.add(
            egui::Label::new(RichText::new(OFFICIAL_WEBSITE).color(palette.text))
                .wrap()
                .selectable(true),
        );
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            let response = ui
                .add(secondary_button("访问官方网站"))
                .on_hover_text("在默认浏览器中打开官方 GitHub 仓库");
            if response.clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(OFFICIAL_WEBSITE));
            }
            hint(ui, palette, "查看项目说明、下载版本与反馈问题。");
            response
        })
        .inner
    })
}

pub fn section_title(ui: &mut egui::Ui, palette: &Palette, title: &str, subtitle: &str) {
    let size = ui.style().text_styles[&egui::TextStyle::Body].size + 3.0;
    ui.label(RichText::new(title).size(size).strong().color(palette.text));
    hint(ui, palette, subtitle);
    ui.add_space(10.0);
}

pub fn field_label(ui: &mut egui::Ui, palette: &Palette, text: &str) {
    ui.label(RichText::new(text).color(palette.muted));
}

pub fn hint(ui: &mut egui::Ui, palette: &Palette, text: &str) {
    ui.label(RichText::new(text).small().color(palette.muted));
}

pub fn primary_button(palette: &Palette, text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).strong().color(palette.on_accent))
        .fill(palette.accent)
        .stroke(Stroke::NONE)
}

pub fn text_field(text: &mut String) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).margin(egui::vec2(10.0, 7.0))
}

/// A choice of the supported target languages, or any language typed in for a vision model.
pub fn language_field(ui: &mut egui::Ui, id: &str, language: &mut String, free_form: bool) {
    if free_form {
        ui.add(text_field(language).desired_width(f32::INFINITY));
        return;
    }
    egui::ComboBox::from_id_salt(id)
        .width(ui.available_width())
        .selected_text(language.as_str())
        .show_ui(ui, |ui| {
            for option in TARGET_LANGUAGES {
                ui.selectable_value(language, option.into(), option);
            }
        });
}

/// Explains which way two-way translation goes with the chosen pair of languages.
pub fn two_way_hint(config: &AppConfig) -> String {
    let (target, second) = (config.target_language.trim(), config.second_language.trim());
    let script = |name| {
        free_translate::target_code(name, TranslationMode::Google)
            .ok()
            .map(language::Script::of)
    };
    let rule = format!("原文是{target}时译成{second}，其他语言都译成{target}。");
    match (script(target), script(second)) {
        (Some(main), Some(other)) if main == other => format!(
            "{target}和{second}都使用{}，无法按文字区分：这种文字的原文都会译成{second}。",
            main.label()
        ),
        (Some(language::Script::Latin), _) => {
            format!("{rule}按文字判断，英、法、西、德等拉丁字母的原文都会当作{target}。")
        }
        (Some(_), _) => format!("{rule}按原文的文字判断。"),
        (None, _) => format!("{rule}由视觉模型判断原文语言。"),
    }
}

pub fn secondary_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(text.to_owned())
}

/// A pill-shaped switch between a few options. Returns true when the value changed.
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    palette: &Palette,
    value: &mut T,
    options: &[(T, &str)],
) -> bool {
    let mut changed = false;
    egui::Frame::new()
        .fill(palette.input)
        .corner_radius(9u8)
        .inner_margin(3i8)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.horizontal(|ui| {
                let mut ordered: Vec<&(T, &str)> = options.iter().collect();
                // In a right-to-left layout, add in reverse so the options still read left to right.
                if ui.layout().prefer_right_to_left() {
                    ordered.reverse();
                }
                for (option, label) in ordered {
                    let selected = *value == *option;
                    let text = RichText::new(*label).color(if selected {
                        palette.on_accent
                    } else {
                        palette.muted
                    });
                    let button = egui::Button::new(text)
                        .fill(if selected {
                            palette.accent
                        } else {
                            Color32::TRANSPARENT
                        })
                        .stroke(Stroke::NONE)
                        .corner_radius(7u8)
                        .min_size(egui::vec2(64.0, 0.0));
                    if ui.add(button).clicked() && !selected {
                        *value = *option;
                        changed = true;
                    }
                }
            });
        });
    changed
}

/// A titled card with a borderless editor filling the rest of the column.
/// Returns whether the editor has focus and which header action, if any, was clicked;
/// the actions are laid out right to left starting with the first.
pub fn text_card(
    ui: &mut egui::Ui,
    palette: &Palette,
    title: &str,
    text: &mut String,
    hint_text: &str,
    actions: &[&str],
) -> (bool, Option<usize>) {
    let mut action_clicked = None;
    let focused = card(ui, palette, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).strong().color(palette.text));
            let count = text.chars().filter(|c| !c.is_whitespace()).count();
            if count > 0 {
                ui.label(
                    RichText::new(format!("{count} 字"))
                        .small()
                        .color(palette.muted),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for (index, action) in actions.iter().enumerate() {
                    if ui
                        .add_enabled(
                            !text.is_empty(),
                            egui::Button::new(RichText::new(*action).color(palette.accent))
                                .frame(false),
                        )
                        .clicked()
                    {
                        action_clicked = Some(index);
                    }
                }
            });
        });
        ui.add_space(4.0);
        let height = ui.available_height().max(140.0);
        egui::ScrollArea::vertical()
            .id_salt(title)
            .auto_shrink(false)
            .max_height(height)
            .show(ui, |ui| {
                ui.add_sized(
                    [ui.available_width(), height],
                    egui::TextEdit::multiline(text)
                        .frame(false)
                        .hint_text(hint_text)
                        .desired_width(f32::INFINITY),
                )
                .has_focus()
            })
            .inner
    })
    .inner;
    (focused, action_clicked)
}

/// System fonts tried after egui's built-in Latin font, in order. Each entry is a list of
/// alternatives; the first one present is used. Microsoft YaHei has no Hangul, so Malgun Gothic
/// follows it to cover Korean; Segoe UI covers the IPA symbols in dictionary phonetics.
const FALLBACK_FONTS: [(&str, &[&str]); 3] = [
    ("Windows CJK", &["msyh.ttc", "Deng.ttf", "simhei.ttf"]),
    ("Windows Korean", &["malgun.ttf", "gulim.ttc"]),
    ("Windows Latin", &["segoeui.ttf", "arial.ttf"]),
];

pub fn install_system_fonts(ctx: &egui::Context) {
    let font_dir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("Fonts");
    let mut fonts = egui::FontDefinitions::default();
    let mut position = 1;
    for (name, files) in FALLBACK_FONTS {
        let Some(bytes) = files
            .iter()
            .find_map(|file| fs::read(font_dir.join(file)).ok())
        else {
            continue;
        };
        fonts
            .font_data
            .insert(name.to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            if let Some(names) = fonts.families.get_mut(&family) {
                names.insert(position.min(names.len()), name.to_owned());
            }
        }
        position += 1;
    }
    ctx.set_fonts(fonts);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::DEFAULT_FONT_SIZE,
        translate::{
            parse_image_translation_response,
            test_helpers::{model_response, vision_page},
        },
    };

    fn render_about_card(
        ctx: &egui::Context,
        width: f32,
        events: Vec<egui::Event>,
    ) -> (egui::FullOutput, egui::Rect, egui::Rect) {
        let mut card_rect = egui::Rect::NOTHING;
        let mut button_rect = egui::Rect::NOTHING;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 1000.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                let theme = if ctx.style().visuals.dark_mode {
                    ThemeMode::Night
                } else {
                    ThemeMode::Day
                };
                egui::CentralPanel::default().show(ctx, |ui| {
                    let response = draw_about_card(ui, &Palette::of(theme));
                    card_rect = response.response.rect;
                    button_rect = response.inner.rect;
                });
            },
        );
        (output, card_rect, button_rect)
    }

    #[test]
    fn about_card_shows_version_and_website_without_horizontal_overflow() {
        for theme in [ThemeMode::Day, ThemeMode::Night] {
            for width in [375.0, 680.0] {
                for font_size in [DEFAULT_FONT_SIZE, *FONT_SIZE_RANGE.end()] {
                    let ctx = egui::Context::default();
                    install_system_fonts(&ctx);
                    apply_appearance(
                        &ctx,
                        &AppConfig {
                            theme,
                            font_size,
                            ..Default::default()
                        },
                    );
                    let _ = render_about_card(&ctx, width, Vec::new());
                    let (output, card_rect, button_rect) =
                        render_about_card(&ctx, width, Vec::new());
                    let rendered_text: Vec<_> = output
                        .shapes
                        .iter()
                        .filter_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
                            _ => None,
                        })
                        .collect();
                    for expected in [
                        "关于",
                        "OCR Translate",
                        &format!("v{APP_VERSION}"),
                        "官方网站 · GitHub 仓库",
                        OFFICIAL_WEBSITE,
                        "访问官方网站",
                    ] {
                        assert!(
                            rendered_text.contains(&expected),
                            "missing about text: {expected}"
                        );
                    }
                    assert!(card_rect.is_finite());
                    assert!(card_rect.left() >= 0.0 && card_rect.right() <= width + 1.0);
                    assert!(card_rect.contains_rect(button_rect));
                    assert!(
                        output.platform_output.commands.is_empty(),
                        "rendering the about card must not open the browser"
                    );
                }
            }
        }
    }

    #[test]
    fn about_website_button_opens_only_the_official_repository() {
        let ctx = egui::Context::default();
        apply_appearance(&ctx, &AppConfig::default());
        let _ = render_about_card(&ctx, 680.0, Vec::new());
        let (_, _, button_rect) = render_about_card(&ctx, 680.0, Vec::new());
        let position = button_rect.center();
        let (pressed, _, _) = render_about_card(
            &ctx,
            680.0,
            vec![
                egui::Event::PointerMoved(position),
                egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::default(),
                },
            ],
        );
        assert!(pressed.platform_output.commands.is_empty());
        let (released, _, _) = render_about_card(
            &ctx,
            680.0,
            vec![egui::Event::PointerButton {
                pos: position,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::default(),
            }],
        );
        assert_eq!(
            released.platform_output.commands,
            vec![egui::OutputCommand::OpenUrl(egui::OpenUrl::new_tab(
                OFFICIAL_WEBSITE
            ))]
        );
    }

    #[test]
    fn translated_image_paints_overlays_and_original_comparison_hides_them() {
        let response = model_response(serde_json::json!({"blocks": [
            {"bbox": [100, 200, 400, 300], "source_text": "Hello world", "translated_text": "Translated"}
        ]}));
        let page = parse_image_translation_response(&response, vision_page())
            .unwrap()
            .layout
            .unwrap();
        let ctx = egui::Context::default();
        let texture = ctx.load_texture(
            "vision-test",
            egui::ColorImage::from_rgba_unmultiplied([200, 100], &page.rgba),
            Default::default(),
        );
        let render = |original| {
            ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    paint_translated_capture(
                        ui,
                        &texture,
                        &page,
                        egui::vec2(200.0, 100.0),
                        original,
                    );
                });
            })
        };
        let translated = render(false);
        assert!(translated.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text == "Translated")));
        let original = render(true);
        assert!(!original
            .shapes
            .iter()
            .any(|shape| matches!(&shape.shape, egui::Shape::Text(_))));
    }

    #[test]
    fn formats_character_counts_in_wan() {
        assert_eq!(format_chars(16_207.0), "1.6 万");
        assert_eq!(format_chars(2_000_000.0), "200 万");
        assert_eq!(format_chars(1_983_793.0), "198.4 万");
        assert_eq!(format_chars(820.0), "820");
    }
}
