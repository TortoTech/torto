use super::model::Screenshot;
use crate::async_task::TaskResult;

pub(super) use rebook_app_core::feedback::images::MAX_IMAGES;

#[derive(Clone)]
pub(super) enum Source {
    /// Clipboard content read on the event-loop thread.
    Clipboard(crate::platform::ClipboardContent),
    Pick,
    Restore(Vec<Screenshot>),
}

#[derive(Default)]
pub(crate) struct Attachments {
    pub(super) images: Vec<Prepared>,
    pub(super) ebook: Option<rebook_app_core::feedback::ebook::Ebook>,
}

pub(crate) type Message = TaskResult<Attachments>;
pub(crate) type PreviewMessage = TaskResult<egui::ColorImage>;
pub(crate) struct Prepared {
    pub(super) screenshot: Screenshot,
    pub(super) thumbnail: egui::ColorImage,
}

pub(super) fn prepare_files(paths: &[std::path::PathBuf]) -> Result<Attachments, String> {
    use rebook_app_core::feedback::ebook::Ebook;
    let mut result = Attachments::default();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("image")?;
        if rebook_formats::BookFormat::from_file_name(name).is_some() {
            if result.ebook.is_some() {
                return Err("ebook_limit".into());
            }
            result.ebook = Some(Ebook::read(path, name)?);
            continue;
        }
        if result.images.len() >= MAX_IMAGES {
            return Err("limit".into());
        }
        if std::fs::metadata(path).map_err(|_| "image")?.len() > 20 * 1024 * 1024 {
            return Err("image".into());
        }
        let mut reader = image::ImageReader::open(path)
            .map_err(|_| "image")?
            .with_guessed_format()
            .map_err(|_| "image")?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(64 * 1024 * 1024);
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        reader.limits(limits);
        result
            .images
            .push(encode(reader.decode().map_err(|_| "image")?)?);
    }
    Ok(result)
}

pub(super) async fn prepare(source: Source) -> Result<Attachments, String> {
    if let Source::Pick = source {
        let mut extensions = vec!["png", "jpg", "jpeg", "webp", "bmp"];
        extensions.extend_from_slice(rebook_app_core::feedback::ebook::EXTENSIONS);
        let paths = rfd::AsyncFileDialog::new()
            .add_filter("Images & ebooks", &extensions)
            .pick_files()
            .await
            .unwrap_or_default();
        let paths: Vec<_> = paths
            .into_iter()
            .map(|file| file.path().to_owned())
            .collect();
        return tokio::task::spawn_blocking(move || prepare_files(&paths))
            .await
            .map_err(|_| "image".to_owned())?;
    }
    tokio::task::spawn_blocking(move || match source {
        Source::Clipboard(crate::platform::ClipboardContent::Images(images)) => {
            encode_clipboard(images)
        }
        Source::Clipboard(crate::platform::ClipboardContent::Files(paths)) => {
            // Reading copied files does not touch the clipboard, so it can run
            // here instead of blocking the event loop.
            encode_clipboard(crate::platform::read_image_files(&paths))
        }
        Source::Clipboard(
            crate::platform::ClipboardContent::Text | crate::platform::ClipboardContent::None,
        ) => Ok(Vec::new()),
        Source::Restore(images) => {
            if images.len() > MAX_IMAGES {
                return Err("image".into());
            }
            images.into_iter().map(restore).collect()
        }
        Source::Pick => unreachable!(),
    })
    .await
    .map_err(|_| "image".to_owned())?
    .map(|images| Attachments {
        images,
        ebook: None,
    })
}

/// Encode clipboard pixels as feedback screenshots.
fn encode_clipboard(images: Vec<crate::platform::ClipboardImage>) -> Result<Vec<Prepared>, String> {
    if images.len() > MAX_IMAGES {
        return Err("limit".into());
    }
    images
        .into_iter()
        .map(|pixels| {
            if u64::from(pixels.width) * u64::from(pixels.height) > 16 * 1024 * 1024 {
                return Err("image".into());
            }
            let image = image::RgbaImage::from_raw(pixels.width, pixels.height, pixels.rgba)
                .ok_or("image")?;
            encode(image::DynamicImage::ImageRgba8(image))
        })
        .collect()
}

pub(super) fn restore(screenshot: Screenshot) -> Result<Prepared, String> {
    let image = decode(&screenshot)?;
    Ok(Prepared {
        screenshot,
        thumbnail: thumbnail(&image),
    })
}

pub(super) async fn preview(screenshot: Screenshot) -> Result<egui::ColorImage, String> {
    tokio::task::spawn_blocking(move || {
        let pixels = decode(&screenshot)?.to_rgba8();
        Ok(egui::ColorImage::from_rgba_unmultiplied(
            [pixels.width() as usize, pixels.height() as usize],
            pixels.as_raw(),
        ))
    })
    .await
    .map_err(|_| "image".to_owned())?
}

fn decode(screenshot:&Screenshot)->Result<image::DynamicImage,String> {
    rebook_app_core::feedback::images::decode(screenshot)
}
pub(super) fn encode(image:image::DynamicImage)->Result<Prepared,String> {
    let screenshot=rebook_app_core::feedback::images::encode(image)?;
    restore(screenshot)
}

fn thumbnail(image: &image::DynamicImage) -> egui::ColorImage {
    let pixels = image.thumbnail(160, 112).to_rgba8();
    egui::ColorImage::from_rgba_unmultiplied(
        [pixels.width() as usize, pixels.height() as usize],
        pixels.as_raw(),
    )
}
