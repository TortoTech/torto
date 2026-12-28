//! KF8 has two coordinate systems. SKEL/FRAG offsets address uncompressed
//! text, while embedded images and individual text records live in the PDB.
use super::*;
use crate::epub::Storage;
use rebook_publication::{PublicationError, PublicationUrl, Resource};
use serde::{Deserialize, Serialize};
use std::{io::Read, ops::Range};

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Plan {
    header: Option<Header>,
    offsets: Vec<usize>,
    pub(crate) decoded: Vec<usize>,
    chapters: Vec<(Skeleton, Range<usize>)>,
    fragments: Vec<Fragment>,
    pub(crate) images: HashMap<String, (Range<usize>, String)>,
    paths: Vec<(ResourceKey, String)>,
}

impl Plan {
    pub(super) fn finish(
        &mut self,
        context: &Context<'_>,
        skeletons: Vec<Skeleton>,
        fragments: Vec<Fragment>,
        section_map: &[Option<usize>],
        paths: HashMap<ResourceKey, String>,
    ) {
        self.header = Some(context.header);
        self.offsets = context.pdb.offsets[context.base..].to_vec();
        self.offsets.push(context.pdb.bytes.len());
        let mut start = 0;
        for (skeleton, section) in skeletons.into_iter().zip(section_map) {
            let end = start + skeleton.fragment_count;
            if section.is_some() {
                self.chapters.push((skeleton, start..end));
            }
            start = end;
        }
        self.fragments = fragments;
        self.paths = paths.into_iter().collect();
    }

    pub(crate) fn bind(
        mut self,
        storage: Storage,
        format: BookFormat,
        count: usize,
    ) -> Option<Backend> {
        let header = self.header?;
        if count == 0
            || count != self.chapters.len()
            || self.decoded.len() != header.text_records.checked_add(1)?
            || self.offsets.len() <= self.decoded.len()
            || self.offsets.last().copied()? as u64 != storage.len()
            || self.decoded.first() != Some(&0)
            || *self.decoded.last()? > MAX_UNCOMPRESSED_TEXT
            || !self.offsets.is_sorted()
            || !self.decoded.is_sorted()
        {
            return None;
        }
        for (skeleton, range) in &self.chapters {
            let span = chapter_range(skeleton, self.fragments.get(range.clone())?).ok()?;
            if span.is_empty() || span.end > *self.decoded.last()? {
                return None;
            }
        }
        let paths = std::mem::take(&mut self.paths).into_iter().collect();
        Some(Backend {
            storage,
            plan: self,
            format,
            header,
            paths,
        })
    }
}

pub(crate) struct Backend {
    storage: Storage,
    plan: Plan,
    format: BookFormat,
    header: Header,
    paths: HashMap<ResourceKey, String>,
}

impl Backend {
    fn read(&self, span: Range<usize>) -> Result<Vec<u8>, String> {
        if span.is_empty() || span.end as u64 > self.storage.len() {
            return Err("invalid KF8 record range".into());
        }
        let mut data = vec![0; span.len()];
        self.storage.check().map_err(|e| e.to_string())?;
        self.storage
            .reader(span.start as u64)
            .read_exact(&mut data)
            .map_err(|e| e.to_string())?;
        self.storage.check().map_err(|e| e.to_string())?;
        Ok(data)
    }

    fn decompressor(&self) -> Result<Decompressor, String> {
        match self.header.compression {
            1 => Ok(Decompressor::None),
            2 => Ok(Decompressor::PalmDoc),
            17_480 => {
                let start = self.header.huff_start;
                let offsets = start
                    .checked_add(self.header.huff_count)
                    .and_then(|end| self.plan.offsets.get(start..=end))
                    .ok_or("invalid HUFF range")?;
                let data = self.read(offsets[0]..*offsets.last().ok_or("missing HUFF")?)?;
                let pdb = Pdb {
                    bytes: &data,
                    offsets: offsets[..self.header.huff_count]
                        .iter()
                        .map(|n| n - offsets[0])
                        .collect(),
                };
                Decompressor::new(&Context {
                    pdb,
                    base: 0,
                    header: Header {
                        huff_start: 0,
                        ..self.header
                    },
                })
            }
            _ => Err("unsupported KF8 compression".into()),
        }
    }

    fn chapter(&self, index: usize) -> Result<String, String> {
        let (skeleton, range) = self.plan.chapters.get(index).ok_or("missing KF8 chapter")?;
        let fragments = &self.plan.fragments[range.clone()];
        let span = chapter_range(skeleton, fragments)?;
        let decoded = &self.plan.decoded;
        // A chapter may start or end in the middle of a variable-size record.
        let first = decoded.partition_point(|&start| start <= span.start) - 1;
        let end = decoded.partition_point(|&start| start < span.end);
        let offsets = &self.plan.offsets[first + 1..=end + 1];
        let compressed = self.read(offsets[0]..offsets[end - first])?;
        let mut decoder = self.decompressor()?;
        let mut raw = Vec::with_capacity(span.len());
        for (i, pair) in offsets.windows(2).enumerate() {
            let record = &compressed[pair[0] - offsets[0]..pair[1] - offsets[0]];
            let data =
                decoder.decompress(remove_trailing_entries(record, self.header.trailing_flags)?)?;
            let start = decoded[first + i];
            if data.len() != decoded[first + i + 1] - start {
                return Err("KF8 text record length changed".into());
            }
            raw.extend_from_slice(
                &data[span.start.saturating_sub(start)..data.len().min(span.end - start)],
            );
        }
        let document = assemble(&raw, skeleton, fragments, |_, _| {})?;
        let html = decode_text(&document, self.header.encoding).replace('\0', "");
        crate::mobi::normalize_chapter(
            &replace_resource_uris(&html, &self.paths),
            &HashMap::new(),
            self.format,
        )
        .map_err(|e| e.to_string())
    }

    pub(crate) fn section(&self, index: usize) -> Result<String, PublicationError> {
        self.chapter(index)
            .map_err(PublicationError::InvalidPublication)
    }

    pub(crate) fn image(
        &self,
        href: &PublicationUrl,
    ) -> Option<Result<Resource, PublicationError>> {
        let (span, media_type) = self.plan.images.get(href.path())?;
        Some(
            self.read(span.clone())
                .map(|data| Resource {
                    href: href.resource_url(),
                    media_type: media_type.clone(),
                    bytes: data.into(),
                })
                .map_err(PublicationError::InvalidPublication),
        )
    }

    pub(crate) fn dimensions(&self, href: &PublicationUrl) -> Option<[u32; 2]> {
        let (span, _) = self.plan.images.get(href.path())?;
        for size in crate::html_context::HEADER_STEPS
            .into_iter()
            .chain([span.len()])
        {
            let data = self
                .read(span.start..span.end.min(span.start.saturating_add(size)))
                .ok()?;
            let dimensions = crate::html_context::decode_dimensions(&data);
            if dimensions.is_some() || size >= span.len() {
                return dimensions;
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Plan, Storage) {
        let mut header = vec![0; 256];
        header[16..20].copy_from_slice(b"MOBI");
        header[0..2].copy_from_slice(&2u16.to_be_bytes());
        header[8..10].copy_from_slice(&3u16.to_be_bytes());
        header[36..40].copy_from_slice(&8u32.to_be_bytes());
        let mut data = header.clone();
        // Skip two leading bytes and one trailing byte. The skeleton spans
        // records, with its fragment stored after the closing tag. A corrupt
        // third PalmDOC record must not be decoded to read this chapter.
        let mut offsets = vec![0];
        for record in [b"xx<p></".as_slice(), b"p>Hello!", b"\x80"] {
            offsets.push(data.len());
            data.extend_from_slice(record);
        }
        let start = data.len();
        data.extend(crate::reflow_format_tests::png(41, 27));
        offsets.push(start);
        offsets.push(data.len());
        let plan = Plan {
            header: Some(Header::parse(&header).unwrap()),
            offsets,
            decoded: vec![0, 7, 15, 16],
            chapters: vec![(
                Skeleton {
                    offset: 2,
                    length: 7,
                    fragment_count: 1,
                },
                0..1,
            )],
            fragments: vec![Fragment {
                insert_offset: 5,
                index: 0,
                offset: 0,
                length: 5,
            }],
            images: HashMap::from([(
                "Images/kindle-1.png".to_string(),
                (start..data.len(), "image/png".to_string()),
            )]),
            paths: vec![],
        };
        (plan, Storage::from(data))
    }

    #[test]
    fn restored_chapter_reads_only_intersecting_records_and_images_by_offset() {
        let (plan, storage) = fixture();
        let saved = serde_json::to_vec(&plan).unwrap();
        let plan: Plan = serde_json::from_slice(&saved).unwrap();
        let book = plan.bind(storage, BookFormat::Azw3, 1).unwrap();
        assert!(book.section(0).unwrap().contains("<p>Hello</p>"));
        assert!(book.section(1).is_err());
        let href = PublicationUrl::parse("Images/kindle-1.png").unwrap();
        assert_eq!(book.dimensions(&href), Some([41, 27]));
        let image = book.image(&href).unwrap().unwrap();
        assert_eq!(image.media_type, "image/png");
        assert_eq!(
            image.bytes.as_ref(),
            crate::reflow_format_tests::png(41, 27)
        );
    }

    #[test]
    fn rejects_inconsistent_index_and_record_lengths() {
        let (mut plan, storage) = fixture();
        plan.decoded[1] = 99;
        assert!(plan.bind(storage, BookFormat::Mobi, 1).is_none());
        let (mut plan, storage) = fixture();
        plan.decoded[1] = 6;
        assert!(
            plan.bind(storage, BookFormat::Azw, 1)
                .unwrap()
                .section(0)
                .is_err()
        );
        let (mut plan, storage) = fixture();
        plan.fragments[0].length = usize::MAX;
        assert!(plan.bind(storage, BookFormat::Azw3, 1).is_none());
    }
}
