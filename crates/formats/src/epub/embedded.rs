//! Bounded book-local cache of compressed images. A cached section can outlive
//! this map, so the locator includes the document needed to reconstruct it.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

const PREFIX: &str = ".torto/inline/";
const MIB: usize = 1024 * 1024;
const BUDGET: usize = 32 * MIB;
#[derive(Debug, Default)]
pub(super) struct Images {
    bytes: usize,
    files: HashMap<String, Arc<[u8]>>,
    insertion: std::collections::VecDeque<String>,
}
impl Images {
    fn put(&mut self, id: &str, data: Vec<u8>) {
        if self.files.contains_key(id) {
            return;
        }
        while self.bytes + data.len() > BUDGET || self.files.len() >= 8192 {
            let Some(old) = self.insertion.pop_front() else {
                break;
            };
            if let Some(bytes) = self.files.remove(&old) {
                self.bytes -= bytes.len();
            }
        }
        self.bytes += data.len();
        self.files.insert(id.to_owned(), data.into());
        self.insertion.push_back(id.to_owned());
    }
}
impl EpubPublication {
    pub(super) fn image_resolver(&self, index: usize) -> rebook_html::EmbeddedResolver {
        let images = self.embedded.clone();
        let remaining = AtomicUsize::new(32 * MIB);
        Arc::new(move |url| {
            if url.len() > 12 * MIB {
                return None;
            }
            remaining
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                    n.checked_sub(url.len())
                })
                .ok()?;
            let data = data_url::DataUrl::process(url).ok()?;
            let mime = data.mime_type();
            if mime.type_ != "image" {
                return None;
            }
            let format = match mime.subtype.as_str() {
                "png" => image::ImageFormat::Png,
                "jpeg" => image::ImageFormat::Jpeg,
                "webp" => image::ImageFormat::WebP,
                "gif" => image::ImageFormat::Gif,
                _ => return None,
            };
            let mut bytes = Vec::new();
            data.decode(|part| {
                if bytes.len() + part.len() > 8 * MIB {
                    return Err(());
                }
                bytes.extend_from_slice(part);
                Ok(())
            })
            .ok()?;
            if image::guess_format(&bytes).ok()? != format {
                return None;
            }
            let [w, h] = crate::html_context::image_dimensions(&bytes)?;
            if w == 0 || h == 0 || w.max(h) > 32768 || w.checked_mul(h)? > 8_000_000 {
                return None;
            }
            let digest = blake3::hash(&bytes).to_hex();
            let id = format!("{digest}.{}", mime.subtype);
            images.lock().ok()?.put(&id, bytes);
            PublicationUrl::parse(&format!("{PREFIX}{index}/{id}")).ok()
        })
    }

    pub(super) fn embedded_resource(&self, href: &PublicationUrl) -> Option<Resource> {
        let (index, id) = href.path().strip_prefix(PREFIX)?.split_once('/')?;
        let (hash, ext) = id.split_once('.')?;
        if hash.len() != 64
            || !hash.bytes().all(|c| c.is_ascii_hexdigit())
            || !matches!(ext, "png" | "jpeg" | "gif" | "webp")
        {
            return None;
        }
        let lookup = || self.embedded.lock().ok()?.files.get(id).cloned();
        let bytes = if let Some(found) = lookup() {
            found
        } else {
            // Never hold the cache lock across a parser call.
            let i = index.parse::<usize>().ok()?;
            self.parse_section(i).ok()?;
            lookup()?
        };
        Some(Resource {
            href: href.clone(),
            media_type: format!("image/{ext}"),
            bytes,
        })
    }
}
