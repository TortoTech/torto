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

/// Packages section source bytes into a deflated ZIP archive (up to 2 MiB) for bug feedback.
pub fn pack_section_archive(entry_name: &str, content: &[u8]) -> Option<SectionArchive> {
    use base64::Engine as _;
    use std::io::Write as _;
    if content.is_empty() {
        return None;
    }
    let clean_name = entry_name
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("section.xhtml");
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file(clean_name, options).ok()?;
        writer.write_all(content).ok()?;
        writer.finish().ok()?;
    }
    let zip_bytes = cursor.into_inner();
    if zip_bytes.len() > 2 * 1024 * 1024 {
        return None;
    }
    let filename = format!("{clean_name}.zip");
    Some(SectionArchive {
        filename,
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
