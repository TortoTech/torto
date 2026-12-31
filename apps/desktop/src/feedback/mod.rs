#[cfg(any(target_os = "linux", test))]
mod linux_os;
mod model;
pub(crate) mod screenshots;
#[cfg(test)]
mod tests;
mod transport;

use crate::ui::ActionTipExt as _;
use crate::async_task::{TaskResult, TaskSlot};
use crate::platform::UserEvent;
use crate::preferences::AppLanguage;
use crate::ui::{Icon, dialog_action_button, dialog_submit_button, icon_button, palette};
pub(crate) use model::{
    Book, FocusLocation, Location, OpenContext, Reader, SectionPayload, Translation, book_document, clipped,
};
use model::{Draft, Kind, character_count, valid_description};
#[cfg(test)] use model::Payload;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use transport::{Failure, Outcome};

#[derive(Clone)]
enum Work {
    Prepare(OpenContext, bool),
    Send(Draft),
}
pub(crate) enum Output {
    Ready(Draft, bool),
    Sent(Draft, Outcome),
}
pub(crate) type Message = TaskResult<Output>;

#[derive(Default)]
enum Status {
    #[default]
    Editing,
    Preparing,
    Sending,
    Pending,
    Failed(Failure),
    Submitted(transport::Issue),
}

#[derive(Default)]
pub(crate) struct FeedbackFeature {
    visible: bool,
    visibility: f32,
    presented: bool,
    loaded: bool,
    locked: bool,
    focus_input: bool,
    draft: Option<Draft>,
    editor: Option<(Kind, String, Vec<model::Screenshot>, Option<rebook_app_core::feedback::ebook::Ebook>)>,
    available_section_archive: Option<model::SectionArchive>,
    include_section_archive: bool,
    seed: Option<OpenContext>,
    status: Status,
    retry_at: Option<Instant>,
    task: TaskSlot<Work>,
    image_task: TaskSlot<screenshots::Source>,
    thumbnails: Vec<egui::TextureHandle>,
    prepared_images: Vec<egui::ColorImage>,
    image_error: Option<String>,
    validation_requested: bool,
    ime_active: bool,
    pending_paste: Vec<egui::Event>,
    pasted_image: Option<bool>,
    opening_size: Option<egui::Vec2>,
    layout_ready: bool,
    preview_task: TaskSlot<model::Screenshot>,
    preview_pixels: Option<egui::ColorImage>,
    preview: Option<crate::ui::image_preview::ImagePreview>,
}

impl FeedbackFeature {
    pub(crate) fn is_open(&self) -> bool {
        self.visible || self.visibility > f32::EPSILON
    }

    pub(crate) fn open(&mut self, seed: OpenContext) {
        self.clear_preview();
        self.visible = true;
        self.presented = false;
        self.opening_size = None;
        self.layout_ready = false;
        if self.task.is_pending()
            || self.locked && self.draft.is_some() && !matches!(self.status, Status::Submitted(_))
        {
            return;
        }
        if matches!(self.status, Status::Submitted(_)) {
            self.editor = None;
            self.draft = None;
        } else if let Some(draft) = self.draft.take() {
            self.editor = Some((
                draft.payload.kind,
                draft.payload.description,
                draft.payload.screenshots,
                draft.payload.ebook,
            ));
        }
        self.image_task.cancel();
        self.thumbnails.clear();
        self.prepared_images.clear();
        self.image_error = None;
        self.validation_requested = false;
        self.ime_active = false;
        self.pending_paste.clear();
        self.pasted_image = None;
        self.locked = false;
        self.retry_at = None;
        self.status = Status::Preparing;
        self.available_section_archive = None;
        self.include_section_archive = seed.section_payload.is_some();
        self.seed = Some(seed.clone());
        self.task.begin(Work::Prepare(seed, !self.loaded));
    }

    pub(crate) fn complete(&mut self, message: Message) {
        if self.task.complete(message.id).is_none() {
            return;
        }
        match message.result {
            Ok(Output::Ready(mut draft, restored)) => {
                self.opening_size = None;
                self.available_section_archive = draft.payload.section_archive.clone();
                if restored {
                    self.include_section_archive = self.available_section_archive.is_some();
                } else {
                    if let Some((kind, description, screenshots, ebook)) = self.editor.take()
                        && (draft.payload.description.is_empty() || !description.trim().is_empty()
                            || !screenshots.is_empty() || ebook.is_some())
                    {
                        draft.payload.kind = kind;
                        draft.payload.description = description;
                        draft.payload.screenshots = screenshots;
                        draft.payload.ebook = ebook;
                    }
                    draft.payload.section_archive =
                        if draft.payload.kind == Kind::Bug && self.include_section_archive {
                            self.available_section_archive.clone()
                        } else {
                            None
                        };
                }
                if !draft.payload.screenshots.is_empty() {
                    self.image_task.begin(screenshots::Source::Restore(
                        draft.payload.screenshots.clone(),
                    ));
                }
                self.loaded = true;
                self.locked = restored;
                self.status = if restored {
                    Status::Pending
                } else {
                    Status::Editing
                };
                self.retry_at = remaining_retry(&draft).map(|d| Instant::now() + d);
                self.draft = Some(draft);
                self.focus_input = !restored;
            }
            Ok(Output::Sent(draft, result)) => {
                if matches!(&result, Outcome::Submitted(_)) {
                    self.opening_size = None;
                    self.layout_ready = false;
                }
                self.retry_at = remaining_retry(&draft).map(|d| Instant::now() + d);
                self.status = match result {
                    Outcome::Submitted(issue) => Status::Submitted(issue),
                    Outcome::Pending(_) => Status::Pending,
                    Outcome::Failed(failure, _) => {
                        if failure == Failure::Invalid {
                            self.locked = false;
                            self.focus_input = true;
                        }
                        Status::Failed(failure)
                    }
                };
                self.draft = Some(draft);
            }
            Err(error) => {
                self.status = Status::Failed(if error == "configuration" {
                    Failure::Configuration
                } else {
                    Failure::Storage
                })
            }
        }
    }

    fn send(&mut self) {
        if self.task.is_pending()
            || self.image_task.is_pending()
            || self.retry_at.is_some_and(|at| at > Instant::now())
        {
            return;
        }
        let Some(draft) = &mut self.draft else {
            return;
        };
        if !valid_description(&draft.payload.description) {
            self.validation_requested = true;
            return;
        }
        if !self.locked {
            draft.payload.request_id = uuid::Uuid::new_v4().to_string();
            draft.payload.description = draft.payload.description.trim().to_owned();
        }
        self.locked = true;
        self.status = Status::Sending;
        self.task.begin(Work::Send(draft.clone()));
    }

    pub(crate) fn spawn_pending_tasks(
        &mut self,
        runtime: &tokio::runtime::Runtime,
        proxy: &crate::platform::WindowProxy,
    ) {
        if let Some(request) = self.preview_task.take_pending() {
            let proxy = proxy.clone();
            self.preview_task.attach_worker(runtime.spawn(async move {
                let result = screenshots::preview(request.payload).await;
                let _ = proxy.send_event(UserEvent::FeedbackPreview(TaskResult { id: request.id, result }));
            }));
        }
        if let Some(request) = self.image_task.take_pending() {
            let proxy = proxy.clone();
            self.image_task.attach_worker(runtime.spawn(async move {
                let result = screenshots::prepare(request.payload).await;
                let _ = proxy.send_event(UserEvent::FeedbackImages(TaskResult {
                    id: request.id,
                    result,
                }));
            }));
        }
        let Some(request) = self.task.take_pending() else {
            return;
        };
        let proxy = proxy.clone();
        self.task.attach_worker(runtime.spawn(async move {
            let result = execute(request.payload).await;
            let _ = proxy.send_event(UserEvent::Feedback(TaskResult {
                id: request.id,
                result,
            }));
        }));
    }

    pub(crate) fn accepts_images(&self) -> bool {
        self.visible && !self.preview_active() && !self.locked && self.draft.is_some() && !self.image_task.is_pending()
    }

    fn preview_active(&self) -> bool {
        self.preview.is_some() || self.preview_pixels.is_some() || self.preview_task.is_pending()
    }

    fn clear_preview(&mut self) {
        self.preview_task.cancel();
        self.preview_pixels = None;
        self.preview = None;
    }

    fn open_preview(&mut self, index: usize) {
        let Some(image) = self.draft.as_ref().and_then(|draft| draft.payload.screenshots.get(index)).cloned() else { return };
        self.clear_preview();
        self.image_error = None;
        self.preview_task.begin(image);
    }

    pub(crate) fn complete_preview(&mut self, message: screenshots::PreviewMessage) {
        if self.preview_task.complete(message.id).is_none() || !self.visible { return; }
        match message.result {
            Ok(image) => self.preview_pixels = Some(image),
            Err(error) => self.image_error = Some(error),
        }
    }

    /// Read the clipboard on the event-loop thread; the worker only encodes.
    ///
    /// egui-winit reads the same clipboard for the paste event on this thread,
    /// and two threads reading the Windows clipboard at once corrupt its heap.
    pub(crate) fn paste_images(&mut self) {
        if self.accepts_images() {
            self.image_error = None;
            self.pasted_image = None;
            self.begin_paste_images(crate::platform::feedback_content());
        }
    }

    fn begin_paste_images(&mut self, content: crate::platform::ClipboardContent) {
        if matches!(content, crate::platform::ClipboardContent::None) {
            return;
        }
        self.image_task.begin(screenshots::Source::Clipboard(content));
    }

    pub(crate) fn complete_images(&mut self, message: screenshots::Message) {
        let Some(source) = self.image_task.complete(message.id) else {
            return;
        };
        let restoring = matches!(source, screenshots::Source::Restore(_));
        if matches!(source, screenshots::Source::Clipboard(_)) {
            // The same clipboard can expose both image pixels and a filename/URL.
            // Delay egui's text paste until the worker decides which representation wins.
            self.pasted_image = Some(message.result.as_ref().map_or(true, |result| !result.images.is_empty()));
        }
        match message.result {
            Ok(screenshots::Attachments { images, ebook }) => {
                let Some(draft) = &mut self.draft else { return };
                if !restoring
                    && (self.locked
                        || draft.payload.screenshots.len() + images.len() > screenshots::MAX_IMAGES)
                {
                    self.image_error = Some("limit".into());
                    return;
                }
                if let Some(book) = ebook {
                    if draft.payload.ebook.is_some() {
                        self.image_error = Some("ebook_limit".into());
                        return;
                    }
                    draft.payload.ebook = Some(book);
                }
                for image in images {
                    if !restoring {
                        draft.payload.screenshots.push(image.screenshot);
                    }
                    self.prepared_images.push(image.thumbnail);
                }
                self.image_error = None;
                self.focus_input = !self.locked;
            }
            Err(error) => self.image_error = Some(error),
        }
    }

    pub(crate) fn overlay(&mut self, ctx: &egui::Context, language: AppLanguage) {
        // Match the settings dialog's motion, starting only once the form has
        // its final dimensions. A compact success state is not a new opening.
        self.presented |= self.visible && self.layout_ready;
        let visibility = ctx.animate_bool_with_time(
            egui::Id::unique("feedback-overlay-motion"),
            self.visible && self.presented,
            0.18,
        );
        let was_presented = self.visibility > f32::EPSILON;
        self.visibility = visibility;
        if !self.visible && visibility <= f32::EPSILON {
            // The parent was still input-blocked earlier in this frame. Draw it
            // once more after releasing the modal, then return to settled idle.
            if was_presented { ctx.request_repaint(); }
            return;
        }
        if let Some(image) = self.preview_pixels.take() {
            self.preview = Some(crate::ui::image_preview::ImagePreview::new(ctx, image, "feedback-screenshot-preview"));
            ctx.memory_mut(|memory| {
                if let Some(id) = memory.focused() { memory.surrender_focus(id); }
            });
        }
        // The preview owns input until its fade ends, including the frame that releases it.
        let preview_active = self.preview_active();
        if let Some(preview) = &mut self.preview {
            preview.keyboard(ctx);
            if preview.show(ctx) {
                self.preview = None;
                self.focus_input = !self.locked;
                ctx.request_repaint();
            }
        } else if preview_active && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.clear_preview();
            self.focus_input = !self.locked;
            ctx.request_repaint();
        }
        let mut send = false;
        let mut close = false;
        let mut prepare = false;
        if matches!(self.image_task.active(), Some(screenshots::Source::Clipboard(_))) || self.pasted_image.is_some() {
            ctx.input_mut(|input| {
                input.events.retain(|event| {
                    if matches!(event, egui::Event::Paste(_)) {
                        self.pending_paste.push(event.clone());
                        false
                    } else { true }
                });
                if let Some(image) = self.pasted_image.take() {
                    if image { self.pending_paste.clear(); }
                    else { input.events.append(&mut self.pending_paste); }
                }
            });
        }
        let native_composing = egui::native_text_input::blocks_submit(ctx);
        let enter = ctx.input_mut(|input| submit_key(&mut input.events, &mut self.ime_active)) && !native_composing && !preview_active && self.visible;
        for image in self.prepared_images.drain(..) {
            self.thumbnails.push(ctx.load_texture(
                format!("feedback-image-{}", uuid::Uuid::new_v4()),
                image,
                egui::TextureOptions::LINEAR,
            ));
        }
        let preparing = matches!(self.status, Status::Preparing)
            || matches!(self.image_task.active(), Some(screenshots::Source::Restore(_)));
        let measuring = !self.layout_ready;
        let mut preview_index = None;
        let screen = crate::ui::overlay_rect(ctx);
        let modal_id = egui::Id::unique("feedback-modal");
        let modal_area = crate::ui::modal_area(ctx, modal_id).anchor(
            egui::Align2::CENTER_CENTER,
            screen.center() - ctx.content_rect().center() + egui::vec2(0.0, (1.0 - visibility) * 12.0),
        );
        let response = crate::ui::modal(ctx, modal_id, 0.46 * visibility)
            .area(modal_area)
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                if preview_active || !self.visible {
                    ui.disable();
                    // Freeze closing content without an extra disabled-widget fade.
                    if !self.visible { ui.set_opacity(1.0); }
                }
                // Keep the backdrop active, but do not paint a partial form or reuse
                // the previous dialog's dimensions while this opening is measured.
                if measuring || visibility <= f32::EPSILON { ui.set_invisible(); }
                egui::Frame::new().fill(palette().surface).stroke(egui::Stroke::new(1.0, palette().border))
                    .corner_radius(12).inner_margin(egui::Margin::symmetric(22, 18)).show(ui, |ui| {
                ui.set_width(520.0_f32.min((crate::ui::overlay_rect(ctx).width() - 48.0).max(240.0)));
                ui.horizontal(|ui| {
                    ui.heading(language.text("反馈问题", "Report an issue"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close |= icon_button(ui, Icon::X).action_tip(language.text("关闭", "Close")).clicked();
                    });
                });
                ui.add_space(12.0);
                let submitted = matches!(self.status, Status::Submitted(_));
                if let Some(draft) = &mut self.draft {
                    if let Status::Submitted(issue) = &self.status {
                        ui.label(language.text("反馈已提交，感谢你的帮助。", "Feedback submitted. Thank you."));
                        ui.hyperlink_to(format!("{} #{}", language.text("查看反馈", "View issue"), issue.number), &issue.url);
                    } else {
                        egui::ScrollArea::vertical().id_salt("feedback-body").auto_shrink([false, true]).max_height((crate::ui::overlay_rect(ctx).height() - 220.0).max(120.0)).show(ui, |ui| {
                            let scroll = &ui.spacing().scroll;
                            let gutter = if scroll.floating {
                                (scroll.bar_width + scroll.bar_inner_margin + scroll.bar_outer_margin + 4.0).max(14.0)
                            } else { 6.0 };
                            ui.set_width((ui.available_width() - gutter).max(1.0));
                            ui.add_enabled_ui(!self.locked, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = crate::ui::CHOICE_GAP;
                                    for (kind, label) in [(Kind::Bug, language.text("缺陷", "Bug")), (Kind::Feature, language.text("功能", "Feature"))] {
                                        if crate::ui::choice_button(ui, label, draft.payload.kind == kind).clicked() {
                                            draft.payload.kind = kind;
                                            draft.payload.section_archive = if kind == Kind::Bug && self.include_section_archive {
                                                self.available_section_archive.clone()
                                            } else {
                                                None
                                            };
                                        }
                                    }
                                });
                                ui.add_space(10.0);
                                let hint = if draft.payload.kind == Kind::Bug {
                                    language.text("发生了什么？如何重现？你期望出现什么结果？\n若涉及电子书打开问题、加载问题，请在附件添加电子书，这样问题会被更快解决。", "What happened? How can we reproduce it? What did you expect?\nIf a book won’t open or load, attach it to help us resolve the issue faster.")
                                } else { language.text("希望增加什么功能？它能解决什么问题？", "What feature would help, and what problem would it solve?") };
                                let hint = format!("{hint}\n{}", language.text("至少 10 个非空白字符", "At least 10 non-whitespace characters"));
                                let editor = description_editor(ui, &mut draft.payload.description, &hint);
                                if self.focus_input && !measuring && !preview_active && self.visible && visibility > f32::EPSILON { editor.request_focus(); self.focus_input = false; }
                            });
                            if self.validation_requested && !valid_description(&draft.payload.description) {
                                ui.colored_label(palette().error, language.text("请输入 10–5000 个非空白字符。", "Enter 10–5000 non-whitespace characters."));
                            }
                            ui.add_space(8.0);
                            let mut remove = None;
                            ui.horizontal_wrapped(|ui| {
                                for (index, texture) in self.thumbnails.iter().enumerate() {
                                    let (view, delete) = ui.push_id(index, |ui| {
                                        screenshot_thumbnail(ui, texture, !self.locked, language)
                                    }).inner;
                                    if view.clicked() && !delete.clicked() { preview_index = Some(index); }
                                    if delete.clicked() { remove = Some(index); }
                                }
                                if draft.payload.screenshots.len() < screenshots::MAX_IMAGES || draft.payload.ebook.is_none() {
                                    let pending = self.image_task.is_pending();
                                    if ui.add_enabled_ui(!self.locked && !pending, |ui| screenshot_add_button(ui, pending, language.text("添加附件（图片或电子书）", "Add attachments (images or ebooks)"))).inner.clicked() {
                                        self.image_error = None;
                                        self.image_task.begin(screenshots::Source::Pick);
                                    }
                                }
                            });
                            if let Some(index) = remove {
                                let _ = self.thumbnails.remove(index);
                                draft.payload.screenshots.remove(index);
                            }
                            if let Some(book) = &draft.payload.ebook {
                                let label = book.label();
                                ui.add_space(8.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(label);
                                    if ui.add_enabled_ui(!self.locked && !self.image_task.is_pending(), |ui|
                                        dialog_action_button(ui, language.text("移除电子书", "Remove ebook"), false)
                                    ).inner.clicked() {
                                        draft.payload.ebook = None;
                                        self.image_error = None;
                                    }
                                });
                            }
                            if let Some(error) = &self.image_error {
                                ui.colored_label(palette().error, if error == "limit" {
                                    language.text("最多添加三张截图，请先移除已有截图。", "Attach up to three screenshots. Remove an image first.")
                                } else if error == "ebook_limit" {
                                    language.text("最多添加一本电子书。", "Attach at most one ebook.")
                                } else if error == "ebook" {
                                    language.text("请选择支持的电子书文件，大小不超过 32 MiB。", "Choose a supported ebook up to 32 MiB.")
                                } else { language.text("无法读取截图，请选择有效的图片文件。", "Could not read this screenshot. Choose a valid image file.") });
                            }
                            if draft.payload.kind == Kind::Bug && self.available_section_archive.is_some() {
                                ui.add_space(8.0);
                                ui.add_enabled_ui(!self.locked, |ui| {
                                    if ui.checkbox(
                                        &mut self.include_section_archive,
                                        if self.available_section_archive.as_ref().is_some_and(model::SectionArchive::includes_pdf_page) {
                                            language.text("公开附上当前 PDF 页（含批注外观）", "Share this PDF page publicly, including visible annotations")
                                        } else {
                                            language.text("上传当前小节内容辅助排查", "Upload current section content to help diagnose")
                                        },
                                    ).changed() {
                                        draft.payload.section_archive = if self.include_section_archive {
                                            self.available_section_archive.clone()
                                        } else {
                                            None
                                        };
                                    }
                                });
                            }
                        });
                    }
                }
                ui.add_space(12.0);
                match &self.status {
                    Status::Pending => { ui.colored_label(palette().error, language.text("暂时无法确认提交结果，内容已保留，请稍后再次提交。", "The result is not yet confirmed. Your report is preserved; submit again later.")); }
                    Status::Failed(failure) => { ui.colored_label(palette().error, failure_text(*failure, language)); }
                    _ => {}
                }
                let wait = self.retry_at.and_then(|at| at.checked_duration_since(Instant::now()));
                if let Some(wait) = wait {
                    ui.label(format!("{} {} {}", language.text("请等待", "Retry in"), wait.as_secs() + 1, language.text("秒后重试", "seconds")));
                    crate::ui::request_repaint_in(ctx, Duration::from_secs(1).min(wait));
                }
                ui.add_space(12.0);
                crate::ui::dialog_actions(ui, |ui| {
                    if !submitted {
                        let busy = self.task.is_pending();
                        if let Some(draft) = &self.draft {
                            let valid = valid_description(&draft.payload.description);
                            let enabled = valid && !self.image_task.is_pending() && wait.is_none();
                            send = dialog_submit_button(ui, language.text("提交", "Submit"), enabled, busy).clicked();
                        } else if !busy {
                            prepare = dialog_action_button(ui, language.text("重试", "Retry"), true).clicked();
                        }
                    }
                    close |= dialog_action_button(ui, if submitted { language.text("完成", "Done") } else { language.text("关闭", "Close") }, submitted).clicked();
                });
                });
            });
        if measuring && !preparing {
            let size = response.response.rect.size();
            self.layout_ready = self.opening_size.is_some_and(|previous| {
                (previous - size).abs().max_elem() < 0.5
            });
            self.opening_size = Some(size);
            // Only layout convergence requests another frame. Waiting for context
            // or restored thumbnails is woken by the worker completion event.
            ctx.request_repaint();
        }
        if self.visible && !preview_active && (close || response.should_close()
            || !measuring && enter && matches!(self.status, Status::Submitted(_))
        ) {
            self.visible = false;
            self.clear_preview();
            ctx.request_repaint();
        }
        if self.visible && !measuring && (send || enter && !matches!(self.status, Status::Submitted(_))) {
            self.send();
            ctx.request_repaint();
        }
        if prepare && let Some(seed) = self.seed.clone() {
            self.open(seed);
        }
        if let Some(index) = preview_index {
            self.open_preview(index);
            ctx.request_repaint();
        }
    }
}

// Consume plain Enter before TextEdit sees it; Shift+Enter stays a newline.
// IME candidate confirmation, commit frames and held keys must never submit.
fn submit_key(events: &mut Vec<egui::Event>, composing: &mut bool) -> bool {
    let mut blocked = *composing;
    for event in events.iter() {
        match event {
            egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                blocked = true;
                *composing = !text.is_empty();
            }
            egui::Event::Ime(egui::ImeEvent::Commit(_)) => {
                blocked = true;
                *composing = false;
            }
            _ => {}
        }
    }
    let mut submit = false;
    events.retain(|event| {
        if let egui::Event::Key {
            key: egui::Key::Enter,
            pressed: true,
            repeat,
            modifiers,
            ..
        } = event
            && modifiers.is_none()
            && !blocked
        {
            submit |= !repeat;
            return false;
        }
        true
    });
    submit
}

const SCREENSHOT_TILE_SIZE: f32 = 78.0;

fn screenshot_tile_color(ui: &egui::Ui, hovered: bool) -> egui::Color32 {
    egui::Color32::from_gray(match (ui.visuals().dark_mode, hovered && ui.is_enabled()) {
        (true, true) => 100,
        (true, false) => 82,
        (false, true) => 192,
        (false, false) => 208,
    })
}

fn screenshot_thumbnail(ui: &mut egui::Ui, texture: &egui::TextureHandle, removable: bool, language: AppLanguage) -> (egui::Response, egui::Response) {
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(SCREENSHOT_TILE_SIZE), egui::Sense::hover());
    let preview = ui.interact(rect, ui.make_persistent_id("preview-screenshot"), egui::Sense::click());
    let close_rect = egui::Rect::from_min_size(rect.right_top() + egui::vec2(-24.0, 2.0), egui::Vec2::splat(22.0));
    let response = ui.add_enabled_ui(removable, |ui| ui.interact(close_rect, ui.make_persistent_id("remove-screenshot"), egui::Sense::click())).inner;
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, 6.0, screenshot_tile_color(ui, false));
        let available = rect.shrink(4.0);
        let image_size = texture.size_vec2();
        let scale = (available.width() / image_size.x).min(available.height() / image_size.y);
        egui::Image::from_texture(texture).paint_at(ui, egui::Rect::from_center_size(rect.center(), image_size * scale));
        ui.painter().circle_filled(close_rect.center(), 10.0, egui::Color32::from_gray(if response.hovered() && ui.is_enabled() { 70 } else { 100 }));
        crate::ui::paint_icon(ui, egui::Rect::from_center_size(close_rect.center(), egui::Vec2::splat(14.0)), Icon::X, egui::Color32::WHITE);
    }
    let label = language.text("移除截图", "Remove screenshot");
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled() && removable, label));
    (preview.action_tip(language.text("预览截图", "Preview screenshot")).on_hover_cursor(egui::CursorIcon::PointingHand),
     response.action_tip(label).on_hover_cursor(egui::CursorIcon::PointingHand))
}

fn screenshot_add_button(ui: &mut egui::Ui, busy: bool, label: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(SCREENSHOT_TILE_SIZE), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, 6.0, screenshot_tile_color(ui, response.hovered()));
        if busy {
            crate::ui::LoadingSpinner::new().color(egui::Color32::WHITE)
                .paint_at(ui, egui::Rect::from_center_size(rect.center(), egui::vec2(24.0, 24.0)));
        } else {
            let center = rect.center();
            let stroke = egui::Stroke::new(3.0, egui::Color32::WHITE);
            ui.painter().line_segment([center - egui::vec2(12.0, 0.0), center + egui::vec2(12.0, 0.0)], stroke);
            ui.painter().line_segment([center - egui::vec2(0.0, 12.0), center + egui::vec2(0.0, 12.0)], stroke);
        }
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    response.action_tip(label).on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn failure_text(failure: Failure, l: AppLanguage) -> &'static str {
    match failure {
        Failure::Network => l.text("无法连接反馈服务，内容已保留，请检查网络后重试。", "Cannot reach the feedback service. Your report is preserved; check your connection and retry."),
        Failure::RateLimited => l.text("提交过于频繁，请稍后重试。", "Too many submissions. Please retry later."),
        Failure::Invalid => l.text("反馈内容不符合要求，请调整后重新提交。", "Please correct your report before submitting again."),
        Failure::Conflict => l.text("提交编号与已保存的反馈不一致，请保留当前内容并联系维护者。", "This submission ID conflicts with an existing report. Keep this draft and contact the maintainer."),
        Failure::Protocol => l.text("暂时无法确认提交结果，内容已保留，请稍后核对。", "The result could not be verified. Your report is preserved; check again later."),
        Failure::Storage => l.text("无法保存反馈草稿，请检查本地存储后重试。", "Could not save or restore the draft. Check local storage and retry."),
        Failure::Configuration => l.text("反馈服务地址配置无效。", "The feedback service address is invalid."),
        Failure::Service => l.text("反馈服务暂时不可用，内容已保留，请稍后重试。", "The feedback service is unavailable. Your report is preserved; retry later."),
    }
}

fn description_editor(ui: &mut egui::Ui, description: &mut String, hint: &str) -> egui::Response {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let counter_font = egui::TextStyle::Small.resolve(ui.style());
    // Reserve a separate footer inside the field, including when its text grows.
    let footer = ui.fonts_mut(|fonts| fonts.row_height(&counter_font)) + 12.0;
    let mut layouter = |ui: &egui::Ui, text: &dyn egui::TextBuffer, width: f32| {
        let line_spacing = ui.spacing().extra_text_line_spacing;
        ui.fonts_mut(|fonts| {
            let mut job = egui::text::LayoutJob::simple(
                text.as_str().to_owned(),
                font.clone(),
                palette().text,
                width,
            );
            for section in &mut job.sections {
                section.format.line_height = Some(fonts.row_height(&font) + line_spacing);
            }
            fonts.layout_job(job)
        })
    };
    let response = ui.add(
        egui::TextEdit::multiline(description)
            .return_key(egui::KeyboardShortcut::new(
                egui::Modifiers::SHIFT,
                egui::Key::Enter,
            ))
            .font(egui::TextStyle::Body)
            .desired_rows(6)
            .desired_width(f32::INFINITY)
            .margin(egui::Margin { left: 10, right: 10, top: 8, bottom: footer.ceil().clamp(24.0, 127.0) as i8 })
            .layouter(&mut layouter)
            .char_limit(10_000)
            .hint_text(hint),
    );
    if ui.is_rect_visible(response.rect) {
        let count = character_count(description);
        ui.painter().text(
            response.rect.right_bottom() - egui::vec2(10.0, 7.0),
            egui::Align2::RIGHT_BOTTOM,
            format!("{count}/5000"),
            counter_font,
            if count > 5000 { palette().error } else { palette().muted },
        );
    }
    response
}

fn now_seconds()->u64 {rebook_app_core::feedback::store::now_seconds()}
fn remaining_retry(draft:&Draft)->Option<Duration> {rebook_app_core::feedback::store::remaining_retry(draft)}

fn draft_path() -> Result<PathBuf, String> {
    crate::smoke::project_dirs()
        .map(|p| p.data_local_dir().join("feedback/draft.json"))
        .ok_or_else(|| "storage".into())
}

fn prepare(mut seed: OpenContext, restore: bool) -> Result<Output, String> {
    if restore {
        if let Some(draft)=rebook_app_core::feedback::store::load(&draft_path()?,true)? {
            return Ok(Output::Ready(draft,true));
        }
    }
    let section_archive = seed
        .section_payload
        .take()
        .and_then(SectionPayload::pack);
    seed.context.os = collect_os();
    if let Some(id) = seed.pdf_id
        && let Some(reader) = &mut seed.context.reader
    {
        reader.pdf_reflow = Some(
            match crate::plugins::pdf_native::selected(&id) {
                crate::plugins::pdf_native::TextSource::Native => "local",
                crate::plugins::pdf_native::TextSource::Ocr => "ai",
            }
            .into(),
        );
    }
    let mut draft = rebook_app_core::feedback::store::new_draft(seed.context)?;
    draft.payload.description = seed.initial_description;
    draft.payload.section_archive = section_archive;
    Ok(Output::Ready(draft, false))
}

fn collect_os() -> model::Os {
    #[cfg(target_os = "windows")]
    let version = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("cmd.exe")
            .args(["/c", "ver"])
            .creation_flags(0x0800_0000)
            .output()
            .ok()
            .and_then(|o| {
                regex::Regex::new(r"\d+\.\d+\.\d+(?:\.\d+)?")
                    .ok()?
                    .find(&String::from_utf8_lossy(&o.stdout))
                    .map(|m| m.as_str().to_owned())
            })
    };
    #[cfg(target_os = "macos")]
    let version = std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    #[cfg(target_os = "linux")]
    let version = Some(linux_os::collect_version());
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    let version: Option<String> = None;
    model::Os {
        name: match std::env::consts::OS {
            "windows" => "Windows",
            "macos" => "macOS",
            "linux" => "Linux",
            other => other,
        }
        .into(),
        version: clipped(&version.unwrap_or_else(|| "unknown".into()), 100),
        arch: std::env::consts::ARCH.into(),
    }
}

async fn execute(work: Work) -> Result<Output, String> {
    match work {
        Work::Prepare(seed, restore) => tokio::task::spawn_blocking(move || prepare(seed, restore))
            .await
            .map_err(|_| "storage")?,
        Work::Send(draft) => {
            let path=tokio::task::spawn_blocking(draft_path).await.map_err(|_|"storage")??;
            let (draft,outcome)=rebook_app_core::feedback::store::send_saved(path,draft).await?;
            Ok(Output::Sent(draft,outcome))
        }
    }
}

fn save_draft(path:&std::path::Path,draft:&Draft)->std::io::Result<()> {
    rebook_app_core::feedback::store::save(path,draft)
}

fn startup_draft(report: &crate::diagnostics::StartupReport) -> Result<Draft, String> {
    #[cfg(windows)]
    let (width, height, scale) = rebook_windows_window_background::graphics::display();
    #[cfg(not(windows))]
    let (width, height, scale) = (1, 1, 1.0);
    let context = model::Context {
        source: "shelf".into(),
        app: model::App {
            version: env!("CARGO_PKG_VERSION").into(),
        },
        os: collect_os(),
        display: model::Display { width, height, scale },
        book: None,
        location: None,
        reader: None,
    };
    let mut draft = rebook_app_core::feedback::store::new_draft(context)?;
    draft.payload.kind = model::Kind::Bug;
    draft.payload.description = clipped(report.description(), 5000);
    Ok(draft)
}

pub(crate) fn submit_startup_error(report: &crate::diagnostics::StartupReport) -> Result<String, String> {
    let draft = startup_draft(report)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| err.to_string())?;
    match runtime.block_on(transport::submit(&draft)) {
        transport::Outcome::Submitted(issue) => Ok(issue.url),
        transport::Outcome::Pending(_) => {
            Err("Submission pending; please check network and try again.".into())
        }
        transport::Outcome::Failed(failure, _) => Err(format!("{failure:?}")),
    }
}
