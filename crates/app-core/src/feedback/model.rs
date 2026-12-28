use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Payload {
    pub request_id: String,
    #[serde(rename = "type")]
    pub kind: Kind,
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screenshots: Vec<Screenshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_archive: Option<SectionArchive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ebook: Option<super::ebook::Ebook>,
    pub context: Context,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Screenshot {
    pub data: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionArchive {
    pub filename: String,
    pub data: String,
}

impl SectionArchive {
    pub fn includes_pdf_page(&self) -> bool {
        self.filename.ends_with(".pdf.zip")
    }
}

/// Called on a worker with the original (not reflowed) page index. Prefer the
/// reproducible PDF over the optional selection layer when space is tight.
pub fn pack_pdf_page(
    source: &dyn rebook_publication::BookSource,
    index: usize,
) -> Option<SectionArchive> {
    let page = index.checked_add(1)?;
    let pdf = source.pdf_feedback_page(index);
    let section = source
        .parse_section(index)
        .ok()
        .and_then(|s| serde_json::to_vec(&s.blocks).ok());
    pack_pdf_parts(page, pdf.as_deref(), section.as_deref())
}

fn pack_pdf_parts(
    page: usize,
    pdf: Option<&[u8]>,
    section: Option<&[u8]>,
) -> Option<SectionArchive> {
    let pdf_name = format!("page-{page}.pdf");
    let json_name = format!("section-{page}.xhtml.subsection.json");
    if let Some(pdf) = pdf {
        if let Some(json) = section
            && let Some(archive) = pack_entries(&[(&pdf_name, pdf), (&json_name, json)])
        {
            return Some(archive);
        }
        if let Some(archive) = pack_section_archive(&pdf_name, pdf) {
            return Some(archive);
        }
    }
    pack_section_archive(&json_name, section?)
}

pub fn pack_section_archive(entry_name: &str, content: &[u8]) -> Option<SectionArchive> {
    pack_entries(&[(entry_name, content)])
}

// The feedback API counts UTF-16 code units, including the outer .zip suffix.
const ARCHIVE_NAME_LIMIT: usize = 200;
const ZIP_SUFFIX: &str = ".zip";

fn archive_entry_name(path: &str) -> String {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("section.xhtml");
    let limit = ARCHIVE_NAME_LIMIT - ZIP_SUFFIX.len();
    if name.encode_utf16().count() <= limit {
        return name.to_owned();
    }

    // Keep the compound section suffix and the PDF marker used by includes_pdf_page.
    let suffix = [".subsection.json", ".pdf"]
        .into_iter()
        .find(|suffix| name.ends_with(suffix))
        .unwrap_or("");
    let mut remaining = limit - suffix.len();
    let mut stem = String::new();
    for cluster in name[..name.len() - suffix.len()].graphemes(true) {
        let Some(left) = remaining.checked_sub(cluster.encode_utf16().count()) else {
            break;
        };
        stem.push_str(cluster);
        remaining = left;
    }
    if stem.is_empty() {
        stem.push_str("section");
    }
    stem.push_str(suffix);
    stem
}

fn pack_entries(entries: &[(&str, &[u8])]) -> Option<SectionArchive> {
    use base64::Engine as _;
    use std::io::Write as _;
    let mut filename = None;
    let mut remaining = 10 * 1024 * 1024usize;
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for &(name, content) in entries {
            if content.is_empty() {
                return None;
            }
            remaining = remaining.checked_sub(content.len())?;
            let name = archive_entry_name(name);
            filename.get_or_insert_with(|| format!("{name}{ZIP_SUFFIX}"));
            writer.start_file(name, options).ok()?;
            writer.write_all(content).ok()?;
        }
        writer.finish().ok()?;
    }
    let zip_bytes = cursor.into_inner();
    if zip_bytes.len() > 2 * 1024 * 1024 {
        return None;
    }
    Some(SectionArchive {
        filename: filename?,
        data: base64::engine::general_purpose::STANDARD.encode(zip_bytes),
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Bug,
    Feature,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub source: String,
    pub app: App,
    pub os: Os,
    pub display: Display,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book: Option<Book>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reader: Option<Reader>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub version: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Os {
    pub name: String,
    pub version: String,
    pub arch: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Display {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Book {
    pub title: String,
    pub authors: Vec<String>,
    pub languages: Vec<String>,
    pub format: String,
    pub layout: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Location {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<FocusLocation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusLocation {
    pub range: FocusRange,
    pub ranges: Vec<FocusRange>,
    pub total_ranges: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FocusRange {
    pub start: FocusAnchor,
    pub end: FocusAnchor,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusAnchor {
    pub spine: String,
    pub node: String,
    pub text_offset: u64,
}

impl FocusRange {
    fn from_source(source: &rebook_publication::SourceRange) -> Option<Self> {
        let anchor = |value: &rebook_publication::SourceAnchor| {
            let valid_id = |id: &str| !id.trim().is_empty() && id.encode_utf16().count() <= 500;
            (valid_id(value.spine.as_str())
                && valid_id(&value.node)
                && value.text_offset <= 9_007_199_254_740_991)
                .then(|| FocusAnchor {
                    spine: value.spine.as_str().into(),
                    node: value.node.clone(),
                    text_offset: value.text_offset,
                })
        };
        if source.start.spine != source.end.spine
            || source.start.node == source.end.node
                && source.start.text_offset > source.end.text_offset
        {
            return None;
        }
        Some(Self {
            start: anchor(&source.start)?,
            end: anchor(&source.end)?,
        })
    }

    pub fn label(&self) -> String {
        format!(
            "{} / {} : {} → {} / {} : {}",
            self.start.spine,
            self.start.node,
            self.start.text_offset,
            self.end.spine,
            self.end.node,
            self.end.text_offset
        )
    }
}

impl FocusLocation {
    pub fn from_source(
        range: &rebook_publication::SourceRange,
        members: &[rebook_publication::SourceRange],
    ) -> Option<Self> {
        let mut value = Self {
            range: FocusRange::from_source(range)?,
            ranges: Vec::new(),
            total_ranges: members.len().max(1),
        };
        let fallback = [range.clone()];
        let members = if members.is_empty() {
            &fallback[..]
        } else {
            members
        };
        for member in members.iter().take(64) {
            if member.start.spine != range.start.spine {
                return None;
            }
            value.ranges.push(FocusRange::from_source(member)?);
            // Match the service's escaped JSON byte budget without shortening identifiers.
            let json = serde_json::to_string(&value)
                .ok()?
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('@', "@\u{200b}");
            if json.len() > 16_000 {
                value.ranges.pop();
                break;
            }
        }
        (!value.ranges.is_empty()).then_some(value)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Reader {
    pub mode: String,
    pub typesetting: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pdf_reflow: Option<String>,
    pub translation: Translation,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Translation {
    pub enabled: bool,
    pub target_language: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub version: u8,
    pub endpoint: String,
    pub payload: Payload,
    pub retry_until: Option<u64>,
}

pub fn character_count(value: &str) -> usize {
    static VISIBLE: OnceLock<regex::Regex> = OnceLock::new();
    let visible = VISIBLE.get_or_init(|| {
        regex::Regex::new(r"[^\s\p{Default_Ignorable_Code_Point}\p{Mark}\p{Control}]")
            .expect("feedback character regex")
    });
    value
        .graphemes(true)
        .filter(|part| visible.is_match(part))
        .count()
}

pub fn valid_description(value: &str) -> bool {
    description_validation(value).1
}

pub fn description_validation(value: &str) -> (usize, bool) {
    let count = character_count(value);
    (count, (10..=5000).contains(&count) && value.encode_utf16().count() <= 10_000)
}

pub fn clipped(value: &str, max: usize) -> String {
    let mut used = 0;
    value
        .trim()
        .chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= max
        })
        .collect()
}

pub fn book_document(path: &str) -> Option<String> {
    (!path.is_empty()
        && !path.starts_with(['/', '\\'])
        && !path.contains(':')
        && !path.split(['/', '\\']).any(|part| part == ".."))
    .then(|| clipped(path, 1000))
}

#[cfg(test)]
mod archive_tests {
    use super::*;
    use base64::Engine as _;
    use std::io::Cursor;

    fn names(archive: SectionArchive) -> Vec<String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(archive.data)
            .unwrap();
        let zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut names: Vec<_> = zip.file_names().map(|n| n.unwrap().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn section_filename_budget_includes_zip_and_preserves_the_entry_suffix() {
        for length in [179, 180, 181, 1000] {
            let path = format!(r"OPS\text/{}.subsection.json", "章".repeat(length));
            let archive = pack_section_archive(&path, b"[]").unwrap();
            let expected = format!("{}.subsection.json", "章".repeat(length.min(180)));
            assert_eq!(archive.filename, format!("{expected}.zip"));
            assert!(archive.filename.encode_utf16().count() <= 200);
            assert_eq!(names(archive), [expected]);
        }
    }

    #[test]
    fn archive_names_keep_whole_graphemes_and_pdf_detection() {
        let prefix = "📚".repeat(89);
        let name = format!("{prefix}👩‍💻.subsection.json");
        let archive = pack_section_archive(&name, b"[]").unwrap();
        assert_eq!(archive.filename, format!("{prefix}.subsection.json.zip"));
        assert_eq!(names(archive), [format!("{prefix}.subsection.json")]);

        let name = format!("{}.pdf", "📖".repeat(100));
        let archive = pack_section_archive(&name, b"%PDF-test").unwrap();
        assert!(archive.includes_pdf_page());
        assert_eq!(archive.filename.encode_utf16().count(), 200);
        assert_eq!(names(archive), [format!("{}.pdf", "📖".repeat(96))]);
    }

    #[test]
    fn pdf_archive_budget_prioritizes_the_page_and_keeps_json_as_fallback() {
        let page = b"%PDF-test";
        let json = b"[]";
        let both = pack_pdf_parts(23, Some(page), Some(json)).unwrap();
        assert_eq!(both.filename, "page-23.pdf.zip");
        assert!(both.includes_pdf_page());
        assert_eq!(
            names(both),
            ["page-23.pdf", "section-23.xhtml.subsection.json"]
        );
        let too_big = vec![0; 10 * 1024 * 1024 + 1];
        assert_eq!(
            names(pack_pdf_parts(23, Some(page), Some(&too_big)).unwrap()),
            ["page-23.pdf"]
        );
        let fallback = pack_pdf_parts(23, Some(&too_big), Some(json)).unwrap();
        assert!(!fallback.includes_pdf_page());
        assert_eq!(names(fallback), ["section-23.xhtml.subsection.json"]);
        assert!(pack_pdf_parts(23, None, None).is_none());
    }
}
