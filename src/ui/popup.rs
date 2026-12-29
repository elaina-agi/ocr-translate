//! Floating result popups: placement, overlap avoidance, drag/resize, texture management, and drawing.

use std::{
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

use eframe::egui::{self, Color32, RichText, Stroke};

use crate::{
    layout, screen_clip,
    translate::TranslationResult,
    tts,
    ui::theme::{draw_dictionary, paint_translated_capture, segmented, Palette},
};

pub const POPUP_WIDTH: f32 = 380.0;
pub const POPUP_MAX_HEIGHT: f32 = 420.0;
pub const POPUP_MARGIN: i8 = 14;

/// A floating result window shown next to a hotkey screen capture. Several can be on
/// screen at once: pinned popups survive the next capture, each holding its own result.
pub struct ResultPopup {
    /// Unique across the session; gives the viewport its identity.
    pub id: u64,
    pub task_id: Option<u64>,
    /// Where the selection ended and the work area of that monitor, in physical pixels.
    pub anchor: [i32; 2],
    pub work_area: [i32; 4],
    pub opened_at: Instant,
    pub pinned: bool,
    pub show_source: bool,
    pub copied: bool,
    /// Physical rectangle last requested for the window, to tell clicks inside from outside.
    pub placed: Option<egui::Rect>,
    /// The window starts hidden and appears once it has the geometry it was drawn for.
    pub shown: bool,
    pub width: f32,
    pub height: f32,
    /// Physical cursor and window geometry captured at the start of a drag.
    drag_origin: Option<([i32; 2], egui::Rect)>,
    /// Physical cursor and window geometry captured at the start of a resize.
    resize_origin: Option<([i32; 2], egui::Rect)>,
    /// The user dragged or resized this window, so stop placing it at the anchor.
    pub moved: bool,
    /// The user resized the window away from the content-fitted size.
    pub user_sized: bool,
    /// Image view (translation painted over the capture) or text view; decided per result.
    pub image_view: Option<bool>,
    /// The capture uploaded for the image view, keyed by the layout it came from.
    texture: Option<(Weak<layout::ImageLayout>, egui::TextureHandle)>,
    /// The result snapshot this popup displays; the main window keeps its own latest copy.
    pub result: TranslationResult,
    /// Waiting for a translation to fill `result`; drives the popup's spinner.
    pub pending: bool,
    /// Spawned before its outcome event arrived; adopted instead of doubled by that event.
    pub provisional: bool,
    /// Status line for this popup's own progress or error, independent of other popups.
    pub status: String,
    escape_was_down: bool,
    click_was_down: bool,
    /// Set during drawing when the popup should be gone after this frame.
    pub close_requested: bool,
}

/// What the user asked of a popup while it was drawn this frame.
#[derive(Default)]
pub struct PopupActions {
    pub close: bool,
    pub open_main_window: bool,
    pub toggle_speech: Option<tts::Part>,
}

/// Read-aloud state of a popup's two texts.
pub struct PopupSpeech {
    pub translation: tts::Status,
    pub source: tts::Status,
}

impl PopupSpeech {
    pub fn error(&self) -> Option<&str> {
        [&self.translation, &self.source]
            .into_iter()
            .find_map(|status| match status {
                tts::Status::Failed(error) => Some(error.as_str()),
                _ => None,
            })
    }
}

#[cfg(test)]
fn retain_pinned_popups(popups: &mut Vec<ResultPopup>) {
    popups.retain(|popup| popup.pinned);
}

pub fn retain_pinned_and_provisional_popups(popups: &mut Vec<ResultPopup>) {
    popups.retain(|popup| popup.pinned || popup.provisional);
}

pub fn discard_provisional_popups(popups: &mut Vec<ResultPopup>) {
    popups.retain(|popup| !popup.provisional);
}

pub fn restore_popup_result(popup: &mut ResultPopup, result: TranslationResult, status: &str) {
    popup.provisional = false;
    popup.pending = false;
    popup.result = result;
    popup.status = status.into();
}

impl ResultPopup {
    /// Computes the logical image display size, popup width, and monitor work-area height for `scale`.
    /// Updates `self.width` automatically when the user has not manually resized the popup.
    pub fn layout_for_scale(
        &mut self,
        page: Option<&Arc<layout::ImageLayout>>,
        image_view: bool,
        scale: f32,
    ) -> (Option<egui::Vec2>, f32, f32) {
        let [left, top, right, bottom] = self.work_area.map(|value| value as f32 / scale);
        let window_points = self.placed.map(|rect| rect.size() / scale);
        let image_size = page.map(|page| {
            let natural = egui::vec2(page.width as f32, page.height as f32) / scale;
            if self.user_sized {
                let avail = egui::vec2(
                    (self.width - 2.0 * f32::from(POPUP_MARGIN)).max(60.0),
                    (window_points.map_or(240.0, |size| size.y)
                        - 2.0 * f32::from(POPUP_MARGIN)
                        - 70.0)
                        .max(60.0),
                );
                natural * (avail.x / natural.x).min(avail.y / natural.y)
            } else {
                let limit = egui::vec2((right - left) * 0.66, (bottom - top) * 0.75 - 80.0);
                natural * (limit.x / natural.x).min(limit.y / natural.y).min(1.0)
            }
        });
        if !self.user_sized {
            self.width = match image_size {
                Some(size) if image_view => {
                    (size.x + 2.0 * f32::from(POPUP_MARGIN)).max(POPUP_WIDTH)
                }
                _ => POPUP_WIDTH,
            };
        }
        (image_size, self.width, bottom - top)
    }

    /// Keep a texture only while it is actually displayed, at the physical display size.
    pub fn prepare_texture(
        &mut self,
        ctx: &egui::Context,
        page: Option<&Arc<layout::ImageLayout>>,
        size: Option<egui::Vec2>,
    ) {
        let Some((page, size)) = page.zip(size).filter(|_| self.image_view == Some(true)) else {
            self.texture = None;
            return;
        };
        // A weak reference prevents a reused allocation address from matching an older image.
        let key = Arc::downgrade(page);
        let pixels = size * ctx.pixels_per_point();
        let limit = ctx.input(|input| input.max_texture_side).max(1);
        let scale = (limit as f32 / pixels.x.max(pixels.y)).min(1.0);
        let dimensions = [
            (pixels.x * scale).ceil().max(1.0) as usize,
            (pixels.y * scale).ceil().max(1.0) as usize,
        ];
        let dimensions = [
            dimensions[0].min(page.width as usize),
            dimensions[1].min(page.height as usize),
        ];
        if self
            .texture
            .as_ref()
            .is_some_and(|(loaded, texture)| loaded.ptr_eq(&key) && texture.size() == dimensions)
        {
            return;
        }
        // Drop the previous handle before allocating the replacement.
        self.texture = None;
        let image = if dimensions == [page.width as usize, page.height as usize] {
            egui::ColorImage::from_rgba_unmultiplied(dimensions, &page.rgba)
        } else {
            let original = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(
                page.width,
                page.height,
                page.rgba.as_slice(),
            )
            .expect("layout contains a complete RGBA image");
            let resized = image::imageops::resize(
                &original,
                dimensions[0] as u32,
                dimensions[1] as u32,
                image::imageops::FilterType::Triangle,
            );
            egui::ColorImage::from_rgba_unmultiplied(dimensions, resized.as_raw())
        };
        self.texture = Some((
            key,
            ctx.load_texture("capture", image, egui::TextureOptions::LINEAR),
        ));
    }

    pub fn at_cursor(id: u64) -> Self {
        let anchor = screen_clip::cursor_position();
        Self {
            id,
            task_id: None,
            anchor,
            work_area: screen_clip::work_area_at(anchor),
            opened_at: Instant::now(),
            pinned: false,
            show_source: false,
            copied: false,
            placed: None,
            shown: false,
            width: POPUP_WIDTH,
            height: 120.0,
            drag_origin: None,
            resize_origin: None,
            moved: false,
            user_sized: false,
            image_view: None,
            texture: None,
            result: TranslationResult::default(),
            pending: false,
            provisional: false,
            status: String::new(),
            escape_was_down: screen_clip::escape_down(),
            click_was_down: screen_clip::mouse_button_down(),
            close_requested: false,
        }
    }

    /// Top-left corner for a window of `size` physical pixels: below and right of the anchor,
    /// flipped to the other side when it would leave the monitor's work area.
    pub fn place(&self, size: egui::Vec2) -> egui::Pos2 {
        const GAP: f32 = 16.0;
        let [left, top, right, bottom] = self.work_area.map(|value| value as f32);
        let [x, y] = self.anchor.map(|value| value as f32);
        let mut corner = egui::pos2(x + GAP, y + GAP);
        if corner.x + size.x > right {
            corner.x = x - GAP - size.x;
        }
        if corner.y + size.y > bottom {
            corner.y = y - GAP - size.y;
        }
        egui::pos2(
            corner.x.clamp(left, (right - size.x).max(left)),
            corner.y.clamp(top, (bottom - size.y).max(top)),
        )
    }

    /// Where a window already on screen goes when its size changes: it keeps its corner,
    /// moved only as far as the work area requires, rather than jumping to the other side
    /// of the selection as a fresh placement might.
    pub fn settle(&self, corner: egui::Pos2, size: egui::Vec2) -> egui::Pos2 {
        let [left, top, right, bottom] = self.work_area.map(|value| value as f32);
        egui::pos2(
            corner.x.clamp(left, (right - size.x).max(left)),
            corner.y.clamp(top, (bottom - size.y).max(top)),
        )
    }

    pub fn place_avoiding(&self, size: egui::Vec2, occupied: &[egui::Rect]) -> egui::Pos2 {
        const GAP: f32 = 12.0;
        let base = self.place(size);
        if occupied.is_empty() {
            return base;
        }
        let [left, top, right, bottom] = self.work_area.map(|value| value as f32);
        let step_x = size.x + GAP;
        let step_y = size.y + GAP;
        let rings = (((right - left) / step_x)
            .max((bottom - top) / step_y)
            .ceil() as i32)
            .clamp(1, 64);
        for ring in 0..=rings {
            let r = ring as f32;
            let offsets = [
                egui::vec2(0.0, r * step_y),
                egui::vec2(0.0, -r * step_y),
                egui::vec2(r * step_x, 0.0),
                egui::vec2(-r * step_x, 0.0),
                egui::vec2(r * step_x, r * step_y),
                egui::vec2(-r * step_x, r * step_y),
                egui::vec2(r * step_x, -r * step_y),
                egui::vec2(-r * step_x, -r * step_y),
            ];
            for offset in offsets {
                let candidate = base + offset;
                let corner = egui::pos2(
                    candidate.x.clamp(left, (right - size.x).max(left)),
                    candidate.y.clamp(top, (bottom - size.y).max(top)),
                );
                let rect = egui::Rect::from_min_size(corner, size);
                if occupied
                    .iter()
                    .all(|other| !rect.intersects(other.expand(GAP / 2.0)))
                {
                    return corner;
                }
            }
        }
        base
    }

    /// Esc, or a click outside every popup once the snip's own mouse release has passed,
    /// closes an unpinned popup. Polled globally because the popup does not take keyboard focus.
    pub fn dismissed(&mut self, click_inside_any_popup: bool) -> bool {
        let escape = screen_clip::escape_down();
        let click = screen_clip::mouse_button_down();
        let escape_pressed = escape && !self.escape_was_down;
        let click_pressed = click && !self.click_was_down;
        self.escape_was_down = escape;
        self.click_was_down = click;
        if self.pinned {
            return false;
        }
        if escape_pressed {
            return true;
        }
        // A click that landed in any popup window counts as inside, so interacting with
        // one popup never dismisses its neighbours.
        click_pressed
            && self.opened_at.elapsed() > Duration::from_millis(400)
            && !click_inside_any_popup
    }

    /// Anchor a move to screen coordinates so moving the window cannot feed back into pointer delta.
    pub fn begin_drag(&mut self, cursor: [i32; 2]) {
        self.drag_origin = self.placed.map(|rect| (cursor, rect));
        self.moved |= self.drag_origin.is_some();
    }

    pub fn apply_drag(&mut self, ctx: &egui::Context, cursor: [i32; 2]) {
        let Some((origin, start_rect)) = self.drag_origin else {
            return;
        };
        let scale = ctx.pixels_per_point();
        let [left, top, right, bottom] = self.work_area.map(|value| value as f32);
        let delta = egui::vec2(
            (cursor[0] - origin[0]) as f32,
            (cursor[1] - origin[1]) as f32,
        );
        let mut corner = start_rect.min + delta;
        corner.x = corner.x.clamp(left, (right - start_rect.width()).max(left));
        corner.y = corner.y.clamp(top, (bottom - start_rect.height()).max(top));
        if self.placed.is_some_and(|rect| rect.min == corner) {
            return;
        }
        self.placed = Some(egui::Rect::from_min_size(corner, start_rect.size()));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
            corner.x / scale,
            corner.y / scale,
        )));
    }

    /// Resize from the physical cursor origin, keeping the top-left corner fixed.
    pub fn begin_resize(&mut self, cursor: [i32; 2]) {
        self.resize_origin = self.placed.map(|rect| (cursor, rect));
        self.user_sized |= self.resize_origin.is_some();
        self.moved |= self.resize_origin.is_some();
    }

    pub fn apply_resize(&mut self, ctx: &egui::Context, cursor: [i32; 2]) {
        let Some((origin, start_rect)) = self.resize_origin else {
            return;
        };
        let scale = ctx.pixels_per_point();
        let [_, _, right, bottom] = self.work_area.map(|value| value as f32);
        let min = egui::vec2(240.0, 140.0) * scale;
        let max = egui::vec2(
            (right - start_rect.left()).max(min.x),
            (bottom - start_rect.top()).max(min.y),
        );
        let delta = egui::vec2(
            (cursor[0] - origin[0]) as f32,
            (cursor[1] - origin[1]) as f32,
        );
        let size = (start_rect.size() + delta).clamp(min, max);
        if self.placed.is_some_and(|rect| rect.size() == size) {
            return;
        }
        self.placed = Some(egui::Rect::from_min_size(start_rect.min, size));
        self.width = size.x / scale;
        self.height = size.y / scale;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size / scale));
    }

    /// Draw one popup's content: header controls, translation, and the resize grip.
    /// `target` names the language the translation went into, when that can vary.
    pub fn draw(
        &mut self,
        ui: &mut egui::Ui,
        palette: &Palette,
        image_size: Option<egui::Vec2>,
        target: Option<&str>,
        speech: &PopupSpeech,
        actions: &mut PopupActions,
    ) {
        let translated = self.result.translated_text.trim().to_owned();
        let source = self.result.source_text.trim().to_owned();
        let layout = self.result.layout.clone();
        let pending = self.pending;
        let action = |ui: &mut egui::Ui, text: &str, color: Color32| {
            ui.add(egui::Button::new(RichText::new(text).small().color(color)).frame(false))
                .clicked()
        };
        let speak_source = |ui: &mut egui::Ui, actions: &mut PopupActions| {
            let (label, color) = match speech.source {
                tts::Status::Active => ("停止朗读", palette.accent),
                tts::Status::Failed(_) => ("朗读原文", palette.danger),
                tts::Status::Idle => ("朗读原文", palette.accent),
            };
            if action(ui, label, color) {
                actions.toggle_speech = Some(tts::Part::Source);
            }
        };
        // An invisible drag strip under the header row: registered first so the row's
        // controls stay clickable while the empty space moves the window. It reaches a
        // little past the row; widgets drawn on top keep their own interactions.
        let strip =
            egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 28.0));
        let drag = ui.interact(strip, ui.id().with("title_drag"), egui::Sense::drag());
        if drag.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        if drag.drag_started_by(egui::PointerButton::Primary) {
            self.begin_drag(screen_clip::cursor_position());
        }
        if drag.dragged() {
            self.apply_drag(ui.ctx(), screen_clip::cursor_position());
        }
        if drag.drag_stopped_by(egui::PointerButton::Primary) {
            self.drag_origin = None;
        }
        ui.horizontal(|ui| {
            if pending {
                ui.add(egui::Spinner::new().size(12.0).color(palette.accent));
                ui.label(RichText::new(&self.status).small().color(palette.muted));
            } else if layout.is_some() {
                let mut image_view = self.image_view == Some(true);
                if segmented(
                    ui,
                    palette,
                    &mut image_view,
                    &[(true, "图片"), (false, "文字")],
                ) {
                    self.image_view = Some(image_view);
                }
            } else {
                ui.label(RichText::new("译文").small().strong().color(palette.muted));
            }
            if let Some(target) = target.filter(|_| !pending && !translated.is_empty()) {
                ui.label(
                    RichText::new(format!("译成{target}"))
                        .small()
                        .color(palette.muted),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if action(ui, "关闭", palette.muted) {
                    actions.close = true;
                }
                if !translated.is_empty() {
                    let label = if self.copied { "已复制" } else { "复制" };
                    if action(ui, label, palette.accent) {
                        ui.ctx().copy_text(translated.clone());
                        self.copied = true;
                    }
                    let (label, color) = match speech.translation {
                        tts::Status::Active => ("停止", palette.accent),
                        tts::Status::Failed(_) => ("朗读", palette.danger),
                        tts::Status::Idle => ("朗读", palette.muted),
                    };
                    if action(ui, label, color) {
                        actions.toggle_speech = Some(tts::Part::Translation);
                    }
                }
                let (label, color) = if self.pinned {
                    ("已固定", palette.accent)
                } else {
                    ("固定", palette.muted)
                };
                if action(ui, label, color) {
                    self.pinned = !self.pinned;
                }
                if action(ui, "主窗口", palette.muted) {
                    actions.open_main_window = true;
                }
            });
        });
        if let Some(error) = speech.error() {
            ui.add(egui::Label::new(RichText::new(error).small().color(palette.danger)).wrap());
        }
        ui.add_space(4.0);

        self.prepare_texture(ui.ctx(), layout.as_ref().filter(|_| !pending), image_size);
        if let (Some(size), Some(page), Some((_, texture))) = (image_size, &layout, &self.texture) {
            paint_translated_capture(ui, texture, page, size, self.show_source);
            if !self.show_source
                && !translated.is_empty()
                && !page.blocks.iter().any(|block| block.translated.is_some())
            {
                ui.add_space(6.0);
                ui.label(RichText::new("译文").small().color(palette.muted));
                egui::ScrollArea::vertical()
                    .max_height(120.0)
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(translated.as_str())
                                .wrap()
                                .selectable(true),
                        );
                    });
            }
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                let label = if self.show_source {
                    "显示译文"
                } else {
                    "对比原图"
                };
                if action(ui, label, palette.accent) {
                    self.show_source = !self.show_source;
                }
                if !source.is_empty() {
                    speak_source(ui, actions);
                }
            });
            return;
        }

        // A user-sized window lets the text use the space it gained; the auto-fitted
        // window keeps its compact default.
        let max_text_height = if self.user_sized {
            (ui.available_height() - 64.0).max(60.0)
        } else {
            POPUP_MAX_HEIGHT - 110.0
        };
        egui::ScrollArea::vertical()
            .max_height(max_text_height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                if !translated.is_empty() {
                    ui.add(
                        egui::Label::new(RichText::new(translated.as_str()).color(palette.text))
                            .wrap()
                            .selectable(true),
                    );
                    if let Some(entry) = &self.result.dictionary {
                        ui.add_space(6.0);
                        ui.separator();
                        draw_dictionary(ui, palette, entry);
                    }
                } else if pending {
                    if source.is_empty() {
                        ui.label(RichText::new(&self.status).color(palette.muted));
                    } else {
                        ui.label(RichText::new("识别原文").small().color(palette.muted));
                        ui.add(
                            egui::Label::new(RichText::new(source.as_str()).color(palette.text))
                                .wrap()
                                .selectable(true),
                        );
                    }
                } else {
                    ui.add(
                        egui::Label::new(RichText::new(&self.status).color(palette.danger)).wrap(),
                    );
                }
                if !pending && self.show_source && !source.is_empty() {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add(
                        egui::Label::new(RichText::new(source.as_str()).color(palette.muted))
                            .wrap()
                            .selectable(true),
                    );
                }
            });

        if !source.is_empty() {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                let label = if self.show_source {
                    "收起原文"
                } else {
                    "查看原文"
                };
                if action(ui, label, palette.accent) {
                    self.show_source = !self.show_source;
                }
                speak_source(ui, actions);
            });
        }

        // The bottom-right grip resizes the window; auto-fitted windows grow with
        // their content instead, so the grip only matters after (or for) enlarging.
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (rect, grip) =
                    ui.allocate_exact_size(egui::vec2(18.0, 10.0), egui::Sense::drag());
                if grip.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
                }
                let corner = rect.right_bottom();
                for step in 0..3u8 {
                    let offset = 3.0 + f32::from(step) * 3.0;
                    ui.painter().line_segment(
                        [
                            corner - egui::vec2(offset, 0.0),
                            corner - egui::vec2(0.0, offset),
                        ],
                        Stroke::new(1.0_f32, palette.border),
                    );
                }
                if grip.drag_started_by(egui::PointerButton::Primary) {
                    self.begin_resize(screen_clip::cursor_position());
                }
                if grip.dragged() {
                    self.apply_resize(ui.ctx(), screen_clip::cursor_position());
                }
                if grip.drag_stopped_by(egui::PointerButton::Primary) {
                    self.resize_origin = None;
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translate::test_helpers::vision_page;

    fn popup_at(anchor: [i32; 2]) -> ResultPopup {
        ResultPopup {
            id: 1,
            task_id: None,
            anchor,
            work_area: [0, 0, 1920, 1040],
            opened_at: Instant::now(),
            pinned: false,
            show_source: false,
            copied: false,
            placed: None,
            shown: false,
            width: POPUP_WIDTH,
            height: 120.0,
            drag_origin: None,
            resize_origin: None,
            moved: false,
            user_sized: false,
            image_view: None,
            texture: None,
            result: TranslationResult::default(),
            pending: false,
            provisional: false,
            status: String::new(),
            escape_was_down: false,
            click_was_down: false,
            close_requested: false,
        }
    }

    fn placed_popup(anchor: [i32; 2]) -> ResultPopup {
        let mut popup = popup_at(anchor);
        popup.placed = Some(egui::Rect::from_min_size(
            egui::pos2(500.0, 300.0),
            egui::vec2(380.0, 120.0),
        ));
        popup
    }

    #[test]
    fn text_view_never_allocates_a_texture_and_image_view_reuses_then_frees_it() {
        let ctx = egui::Context::default();
        let page = Arc::new(vision_page());
        let mut popup = popup_at([500, 300]);
        let size = Some(egui::vec2(100.0, 50.0));
        let baseline = ctx.tex_manager().read().num_allocated();
        for _ in 0..20 {
            popup.image_view = Some(false);
            popup.prepare_texture(&ctx, Some(&page), size);
            assert_eq!(ctx.tex_manager().read().num_allocated(), baseline);
            popup.image_view = Some(true);
            popup.prepare_texture(&ctx, Some(&page), size);
            let texture = &popup.texture.as_ref().unwrap().1;
            assert_eq!(texture.size(), [100, 50]);
            let id = texture.id();
            let bytes = ctx.tex_manager().read().meta(id).unwrap().bytes_used();
            assert_eq!(bytes, 100 * 50 * 4);
            popup.prepare_texture(&ctx, Some(&page), size);
            assert_eq!(popup.texture.as_ref().unwrap().1.id(), id);
            assert_eq!(ctx.tex_manager().read().num_allocated(), baseline + 1);
            popup.image_view = Some(false);
            popup.prepare_texture(&ctx, Some(&page), size);
            assert!(ctx.tex_manager().read().meta(id).is_none());
        }
        popup.image_view = Some(true);
        popup.prepare_texture(&ctx, Some(&page), size);
        drop(popup);
        assert_eq!(ctx.tex_manager().read().num_allocated(), baseline);
    }

    #[test]
    fn replacing_capture_or_display_size_does_not_accumulate_textures() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(2.0);
        // Apply the requested DPI before preparing textures.
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let baseline = ctx.tex_manager().read().num_allocated();
        let mut popup = popup_at([500, 300]);
        popup.image_view = Some(true);
        for _ in 0..30 {
            let page = Arc::new(vision_page());
            let previous_id = popup.texture.as_ref().map(|(_, texture)| texture.id());
            popup.prepare_texture(&ctx, Some(&page), Some(egui::vec2(50.0, 25.0)));
            let old_id = popup.texture.as_ref().unwrap().1.id();
            assert_ne!(previous_id, Some(old_id));
            assert_eq!(popup.texture.as_ref().unwrap().1.size(), [100, 50]);
            popup.prepare_texture(&ctx, Some(&page), Some(egui::vec2(100.0, 50.0)));
            assert_eq!(popup.texture.as_ref().unwrap().1.size(), [200, 100]);
            assert!(ctx.tex_manager().read().meta(old_id).is_none());
            assert_eq!(ctx.tex_manager().read().num_allocated(), baseline + 1);
        }
        popup.prepare_texture(&ctx, None, None);
        assert_eq!(ctx.tex_manager().read().num_allocated(), baseline);
    }

    #[test]
    fn popup_opens_below_right_of_the_selection_end() {
        let corner = popup_at([500, 300]).place(egui::vec2(400.0, 200.0));
        assert_eq!(corner, egui::pos2(516.0, 316.0));
    }

    #[test]
    fn a_shown_popup_keeps_its_corner_and_only_moves_to_stay_on_screen() {
        let popup = popup_at([500, 900]);
        let corner = egui::pos2(516.0, 700.0);
        assert_eq!(popup.settle(corner, egui::vec2(400.0, 200.0)), corner);
        // Growing past the bottom moves it up by the overflow, not above the anchor.
        assert_eq!(
            popup.settle(corner, egui::vec2(400.0, 500.0)),
            egui::pos2(516.0, 540.0)
        );
        assert_eq!(
            popup.settle(egui::pos2(1700.0, 100.0), egui::vec2(400.0, 200.0)),
            egui::pos2(1520.0, 100.0)
        );
    }

    #[test]
    fn popup_flips_to_stay_inside_the_work_area() {
        let corner = popup_at([1900, 1000]).place(egui::vec2(400.0, 200.0));
        assert_eq!(corner, egui::pos2(1484.0, 784.0));
    }

    #[test]
    fn new_result_popup_avoids_a_pinned_popup_at_the_same_capture_anchor() {
        let mut pinned = placed_popup([500, 300]);
        pinned.pinned = true;
        pinned.placed = Some(egui::Rect::from_min_size(
            egui::pos2(516.0, 316.0),
            egui::vec2(400.0, 200.0),
        ));
        let existing = pinned.placed.unwrap();
        let next = popup_at([500, 300]);
        let corner = next.place_avoiding(egui::vec2(400.0, 200.0), &[existing]);
        let result = egui::Rect::from_min_size(corner, egui::vec2(400.0, 200.0));
        assert!(!result.intersects(existing.expand(6.0)));
        assert!(corner.x >= 0.0 && corner.y >= 0.0);
        assert!(result.right() <= 1920.0 && result.bottom() <= 1040.0);
    }

    #[test]
    fn capture_start_keeps_pinned_popups_and_cancel_removes_only_provisionals() {
        let mut pinned = placed_popup([500, 300]);
        pinned.id = 1;
        pinned.pinned = true;
        let mut provisional = placed_popup([500, 300]);
        provisional.id = 2;
        provisional.provisional = true;
        let mut popups = vec![pinned, provisional];

        retain_pinned_popups(&mut popups);
        assert_eq!(popups.len(), 1);
        assert_eq!(popups[0].id, 1);
        assert!(popups[0].pinned);

        let mut pending = placed_popup([500, 300]);
        pending.id = 3;
        pending.provisional = true;
        popups.push(pending);
        discard_provisional_popups(&mut popups);
        assert_eq!(popups.len(), 1);
        assert_eq!(popups[0].id, 1);
    }

    #[test]
    fn restored_popup_adopts_the_completed_session_result() {
        let mut popup = popup_at([500, 300]);
        popup.pending = true;
        popup.provisional = true;
        restore_popup_result(
            &mut popup,
            TranslationResult {
                source_text: "source".into(),
                translated_text: "translation".into(),
                ..Default::default()
            },
            "翻译完成。",
        );
        assert!(!popup.pending && !popup.provisional);
        assert_eq!(popup.result.source_text, "source");
        assert_eq!(popup.result.translated_text, "translation");
    }

    #[test]
    fn dragging_uses_absolute_screen_cursor_and_keeps_its_monitor_bounds() {
        let ctx = egui::Context::default();
        let mut popup = placed_popup([500, 300]);
        popup.begin_drag([100, 100]);
        popup.apply_drag(&ctx, [140, 120]);
        assert_eq!(popup.placed.unwrap().min, egui::pos2(540.0, 320.0));

        // Repeated coordinates after a window move cannot accumulate or bounce it back.
        popup.apply_drag(&ctx, [140, 120]);
        assert_eq!(popup.placed.unwrap().min, egui::pos2(540.0, 320.0));
        popup.apply_drag(&ctx, [150, 125]);
        assert_eq!(popup.placed.unwrap().min, egui::pos2(550.0, 325.0));
        assert!(popup.moved);

        popup.apply_drag(&ctx, [10000, -10000]);
        assert_eq!(popup.placed.unwrap().min, egui::pos2(1540.0, 0.0));
    }

    #[test]
    fn resizing_uses_absolute_cursor_and_updates_both_builder_dimensions() {
        let ctx = egui::Context::default();
        let mut popup = placed_popup([500, 300]);
        popup.begin_resize([100, 100]);
        popup.apply_resize(&ctx, [-5000, -5000]);
        assert_eq!(popup.placed.unwrap().size(), egui::vec2(240.0, 140.0));
        assert_eq!((popup.width, popup.height), (240.0, 140.0));

        popup.apply_resize(&ctx, [5100, 5100]);
        assert_eq!(popup.placed.unwrap().size(), egui::vec2(1420.0, 740.0));
        assert_eq!((popup.width, popup.height), (1420.0, 740.0));
    }
}
