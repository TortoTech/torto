pub(crate) use rebook_app_core::feedback::model::*;

#[derive(Clone)]
pub(crate) enum SectionPayload {
    Json(String, Vec<u8>),
    // The retry seed may outlive the reader. Do not pin an entire PDF.
    Pdf(std::sync::Weak<dyn rebook_publication::BookSource>, usize),
}

impl SectionPayload {
    pub fn pack(self) -> Option<SectionArchive> {
        match self {
            Self::Json(name, bytes) => pack_section_archive(&name, &bytes),
            Self::Pdf(source, index) => pack_pdf_page(source.upgrade()?.as_ref(), index),
        }
    }
}

#[derive(Clone)]
pub(crate) struct OpenContext {
    pub context: Context,
    pub initial_description: String,
    // Used only by the preparation worker to determine PDF text source. Never uploaded.
    pub pdf_id: Option<String>,
    pub section_payload: Option<SectionPayload>,
}

impl OpenContext {
    pub fn shelf(ctx: &egui::Context) -> Self {
        let rect = ctx.content_rect();
        let scale = ctx.pixels_per_point();
        Self {
            context: Context {
                source: "shelf".into(),
                app: App {
                    version: env!("CARGO_PKG_VERSION").into(),
                },
                os: Os {
                    name: std::env::consts::OS.into(),
                    version: "unknown".into(),
                    arch: std::env::consts::ARCH.into(),
                },
                display: Display {
                    width: (rect.width() * scale).clamp(1.0, 100_000.0) as u32,
                    height: (rect.height() * scale).clamp(1.0, 100_000.0) as u32,
                    scale: scale.clamp(0.1, 20.0),
                },
                book: None,
                location: None,
                reader: None,
            },
            initial_description: String::new(),
            pdf_id: None,
            section_payload: None,
        }
    }
}
