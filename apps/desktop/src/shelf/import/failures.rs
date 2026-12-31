//! Keep local paths and raw parser errors out of the public feedback draft.
use super::*;
use crate::diagnostics::{Field, log};
use std::error::Error;

pub(super) struct Failure {
    path: PathBuf,
    reason: String,
    index: usize,
    format: &'static str,
    code: String,
}

impl Failure {
    pub(super) fn book(path: &Path, index: usize, error: &(dyn Error + 'static)) -> Self {
        use rebook_formats::FormatError;
        let format = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(BookFormat::from_file_name)
            .map_or("unknown", BookFormat::label);
        let code = if error.is::<crate::library::ImportPanic>() {
            "parser_panic".into()
        } else if let Some(e) = error.downcast_ref::<std::io::Error>() {
            format!("io/{:?}", e.kind())
        } else {
            match error.downcast_ref::<FormatError>() {
                Some(FormatError::Io(e)) => format!("io/{:?}", e.kind()),
                Some(FormatError::Epub(e)) if e.starts_with("invalid EPUB archive") => {
                    "invalid_epub".into()
                }
                Some(FormatError::Zip(_)) => "archive".into(),
                Some(FormatError::UnsupportedFormat(_)) => "unsupported".into(),
                Some(_) => "parse".into(),
                None => "import".into(),
            }
        };
        Self {
            path: path.to_owned(),
            reason: crate::feedback::clipped(&error.to_string(), 512),
            index,
            format,
            code,
        }
    }
}

impl Report {
    pub(super) fn inaccessible(&mut self, path: &Path, error: &std::io::Error) {
        self.unreadable += 1;
        self.failures.push(Failure {
            path: path.to_owned(),
            reason: error.to_string(),
            index: 0,
            format: "scan",
            code: format!("io/{:?}", error.kind()),
        });
    }

    pub(super) fn log_failures(&self) {
        for item in self.failures.iter().take(8) {
            log(
                "import.failure",
                &[
                    Field::Usize("total_failed", self.failures.len()),
                    Field::Usize("item", item.index),
                    Field::Text("format", item.format),
                    Field::Detail("reason", &item.code),
                ],
            );
        }
    }
}

pub(super) struct FailureDialog {
    summary: String,
    failures: Vec<Failure>,
    draft: String,
    root: Option<PathBuf>,
}

impl FailureDialog {
    pub(super) fn new(
        lang: AppLanguage,
        request: &Request,
        summary: String,
        failures: Vec<Failure>,
    ) -> Self {
        let root = match request {
            Request::Import(Source::Folder(root, ..), _) => Some(root.clone()),
            _ => None,
        };
        let source = if root.is_some() {
            lang.text(
                "从文件夹导入书籍时出错。",
                "Error importing books from a folder.",
            )
        } else {
            lang.text("导入本地书籍时出错。", "Error importing local books.")
        };
        let mut draft = format!("{source}\n{summary}");
        for failure in failures.iter().take(8) {
            draft.push('\n');
            if failure.index != 0 {
                draft.push_str(&format!("#{} ", failure.index));
            }
            draft.push_str(failure.format);
            draft.push_str(" · ");
            draft.push_str(&failure.code);
        }
        Self {
            summary,
            failures,
            draft,
            root,
        }
    }

    pub(super) fn batch(lang: AppLanguage, request: &Request, reason: String) -> Self {
        let row = Failure {
            path: PathBuf::new(),
            reason: crate::feedback::clipped(&reason, 512),
            format: "batch",
            code: "task_failed".into(),
            index: 0,
        };
        Self::new(
            lang,
            request,
            lang.text("导入失败", "Import failed").into(),
            vec![row],
        )
    }

    fn rows(&self, ui: &mut egui::Ui, lang: AppLanguage, height: f32) {
        let line_height = ui.text_style_height(&egui::TextStyle::Body).ceil() + 4.;
        let p = palette();
        egui::ScrollArea::vertical()
            .auto_shrink([false, true])
            .max_height(height)
            .show_rows(ui, line_height * 2., self.failures.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.;
                for index in range {
                    let item = &self.failures[index];
                    let path = self
                        .root
                        .as_ref()
                        .and_then(|root| item.path.strip_prefix(root).ok())
                        .filter(|path| !path.as_os_str().is_empty())
                        .or_else(|| item.path.file_name().map(Path::new))
                        .unwrap_or(&item.path);
                    let name = if path.as_os_str().is_empty() {
                        lang.text("导入任务", "Import task").to_owned()
                    } else {
                        path.to_string_lossy().replace(['\r', '\n'], " ")
                    };
                    let reason = if item.code == "parser_panic" {
                        lang.text(
                            "解析书籍时发生异常，已跳过这本书。",
                            "Unexpected parser error. This book was skipped.",
                        )
                    } else if item.code == "invalid_epub" {
                        lang.text(
                            "无法解压 EPUB 文件，请检查文件是否完整。",
                            "Could not unpack the EPUB. Check that the file is complete.",
                        )
                    } else {
                        &item.reason
                    };
                    let font = egui::TextStyle::Body.resolve(ui.style());
                    let size = Vec2::new(ui.available_width(), line_height);
                    let (row, response) = ui.allocate_exact_size(size, egui::Sense::hover());
                    crate::shelf::chrome::label(ui, row, &name, font.clone(), p.text);
                    response.on_hover_text(item.path.display().to_string());
                    let (row, response) = ui.allocate_exact_size(size, egui::Sense::hover());
                    crate::shelf::chrome::label(
                        ui,
                        row,
                        &reason.replace(['\n', '\r'], " "),
                        font,
                        p.muted,
                    );
                    response.on_hover_text(&item.reason);
                    ui.add_space(8.);
                }
            });
    }
}

impl ImportState {
    pub(in crate::shelf) fn open_failed(
        &mut self,
        lang: AppLanguage,
        path: &Path,
        error: &(dyn Error + 'static),
    ) {
        self.problem = Some(FailureDialog::new(
            lang,
            &Request::PickFiles,
            lang.text("无法打开书籍", "Unable to open book").into(),
            vec![Failure::book(path, 1, error)],
        ));
    }

    pub(in crate::shelf) fn show_problem(
        &mut self,
        ctx: &egui::Context,
        lang: AppLanguage,
        feedback: &mut Option<String>,
    ) -> bool {
        let Some(problem) = self.problem.as_ref() else {
            return false;
        };
        let area = crate::ui::overlay_rect(ctx);
        let width = (area.width() - 68.).clamp(180., 490.);
        let p = palette();
        let mut report = false;
        let mut close = false;
        let modal = crate::ui::modal(ctx, egui::Id::unique("import-failures"), 0.42)
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(egui::Stroke::new(1., p.border))
                    .corner_radius(12)
                    .inner_margin(egui::Margin::symmetric(22, 18)),
            )
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = Vec2::splat(8.);
                ui.label(
                    RichText::new(lang.text("导入结果", "Import results"))
                        .strong()
                        .size(crate::ui::scaled_font_size(17.)),
                );
                ui.label(&problem.summary);
                ui.add_space(4.);
                problem.rows(ui, lang, (area.height() - 220.).clamp(60., 320.));
                dialog_actions(ui, |ui| {
                    report = dialog_action_button(ui, lang.text("上报错误日志", "Report error log"), true)
                        .clicked();
                    close = dialog_action_button(ui, lang.text("关闭", "Close"), false).clicked();
                });
            });
        if report {
            *feedback = Some(problem.draft.clone());
        }
        if report || close || modal.should_close() {
            self.problem = None;
            ctx.request_repaint();
        }
        true
    }
}
