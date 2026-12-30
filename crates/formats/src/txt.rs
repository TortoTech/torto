use std::{ops::Range, path::Path};

use sha2::{Digest, Sha256};

use encoding_rs::{BIG5, GB18030, UTF_16BE, UTF_16LE, WINDOWS_1252};
use rebook_publication::{
    Block, Book, BookSource, Inline, Metadata, PublicationError, PublicationId, PublicationUrl,
    Resource, Section, SourceAnchor, SourceRange, SpineItem, SpineItemId, TableOfContentsOrigin,
    TextBlock, TextBlockKind, TextRun, TocEntry,
};

use crate::{BookFormat, FormatError, conversion_error};

const MAX_SECTION_BYTES: usize = 96 * 1024;
const MAX_PARAGRAPH_BYTES: usize = 12 * 1024;
const MAX_HEADING_CHARS: usize = 80;
const COMMON_HAN: &str = "的一是了我不在人有他她們们這这个個上中大來来到為为子時时生地國国你說说年著着要那和得出也下後后自以會会家可而過过天去能對对多小然於于心之都好看起當当發发沒没成只如事把用第道想開开從从無无情面女但現现前所同日手行方期它頭头經经長长兒儿回分老因很給给名法間间知什兩两次其此話话常正見见明問问外書书學学章";

pub(crate) struct TxtSource {
    book: Book,
    text: String,
    sections: Vec<Chapter>,
    wrap_width: Option<usize>,
    cjk: bool,
    aozora: bool,
}

#[derive(Debug)]
struct Chapter {
    bytes: Range<usize>,
    heading: Option<Heading>,
}

#[derive(Debug, Clone, Copy)]
struct Heading {
    level: u8,
}

pub(crate) fn open(bytes: &[u8], file_name: &str) -> Result<TxtSource, FormatError> {
    let text = decode(bytes).ok_or_else(|| invalid("无法识别文本编码"))?;
    let text = if text.contains(['\r', '\u{000c}']) {
        text.replace("\r\n", "\n").replace(['\r', '\u{000c}'], "\n")
    } else {
        text
    };
    if text.trim().is_empty() {
        return Err(invalid("没有可阅读的正文"));
    }

    let language = text_language(&text);
    let cjk = matches!(language, Some("zh" | "zh-Hant" | "zh-Hans" | "ja" | "ko"));
    let wrap_width = hard_wrap_width(&text, cjk);
    let title = metadata_value(
        &text,
        &[
            "书名",
            "書名",
            "Title",
            "Título",
            "Titre",
            "Titel",
            "Название",
            "書籍名",
        ],
    )
    .unwrap_or_else(|| {
        Path::new(file_name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(file_name)
            .to_owned()
    });
    let metadata = Metadata {
        title,
        authors: metadata_value(
            &text,
            &["作者", "Author", "Autor", "Auteur", "Автор", "著者"],
        )
        .into_iter()
        .collect(),
        languages: language.into_iter().map(str::to_owned).collect(),
        ..Default::default()
    };

    let mut sections = split_sections(&text, wrap_width.is_some() && !cjk);
    let mut spine = Vec::with_capacity(sections.len());
    let mut toc: Vec<TocEntry> = Vec::new();
    for chapter in &sections {
        let id = SpineItemId::new(format!("txt-{}", chapter.bytes.start))?;
        let href = PublicationUrl::parse(&format!("Text/{}.txt", chapter.bytes.start))?;
        if chapter.heading.is_some() {
            let title = text[chapter.bytes.clone()]
                .lines()
                .next()
                .unwrap_or_default()
                .trim();
            let label = aozora_heading(title).unwrap_or(title).to_owned();
            let entry = TocEntry {
                label,
                href: Some(href.clone()),
                children: Vec::new(),
            };
            toc.push(entry);
        }
        spine.push(SpineItem {
            id,
            href,
            media_type: "text/plain".into(),
            linear: true,
            properties: Vec::new(),
        });
    }
    // A TXT heading and its navigation row refer to the same source line.
    // Assign levels in preorder, skipping the extra chunks of long chapters.
    let mut toc = rebook_publication::resolve_toc(toc);
    fn assign_levels<'a>(
        rows: &[TocEntry],
        depth: u8,
        lines: &mut impl Iterator<Item = &'a mut Heading>,
    ) {
        for row in rows {
            if let Some(line) = lines.next() {
                line.level = depth.min(6);
            }
            assign_levels(&row.children, depth + 1, lines);
        }
    }
    assign_levels(
        &toc,
        1,
        &mut sections.iter_mut().filter_map(|c| c.heading.as_mut()),
    );
    if toc.is_empty()
        && let Some(first) = spine.first()
    {
        toc.push(TocEntry {
            label: metadata.title.clone(),
            href: Some(first.href.clone()),
            children: Vec::new(),
        });
    }
    let book = Book {
        id: PublicationId::new(format!("{:x}", Sha256::digest(bytes)))?,
        metadata,
        cover: None,
        sections: spine,
        table_of_contents: toc,
    };
    Ok(TxtSource {
        book,
        aozora: language == Some("ja") && text.contains("［＃") && text.contains('《'),
        text,
        sections,
        wrap_width,
        cjk,
    })
}

fn invalid(message: &str) -> FormatError {
    conversion_error(BookFormat::Txt, message)
}

pub(crate) fn decode(bytes: &[u8]) -> Option<String> {
    if bytes.starts_with(b"\xff\xfe\0\0") || bytes.starts_with(b"\0\0\xfe\xff") {
        let little_endian = bytes[0] == 0xff;
        let mut text = String::new();
        for unit in bytes.get(4..)?.as_chunks::<4>().0 {
            let value = if little_endian {
                u32::from_le_bytes(*unit)
            } else {
                u32::from_be_bytes(*unit)
            };
            text.push(char::from_u32(value)?);
        }
        return ((bytes.len() - 4).is_multiple_of(4) && looks_like_text(&text)).then_some(text);
    }
    if let Some((encoding, skip)) = encoding_rs::Encoding::for_bom(bytes) {
        let text = encoding.decode_without_bom_handling_and_without_replacement(&bytes[skip..])?;
        return looks_like_text(&text).then(|| text.into_owned());
    }
    if let Ok(text) = std::str::from_utf8(bytes)
        && looks_like_text(text)
    {
        return Some(text.to_owned());
    }

    // Like huoban, compare the plausible decoded text rather than taking the
    // first legacy decoder that accepts the bytes. Big5 and GB18030 overlap.
    // Two-byte controls/newlines also reveal UTF-16 with a missing BOM.
    let sample = &bytes[..bytes.len().min(32 * 1024)];
    let mut candidates = vec![GB18030, BIG5, WINDOWS_1252];
    if !sample.contains(&0) {
        use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
        use encoding_rs::{EUC_JP, SHIFT_JIS, WINDOWS_1251};
        let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
        detector.feed(sample, sample.len() == bytes.len());
        let guessed = detector.guess(None, Utf8Detection::Deny);
        if [SHIFT_JIS, EUC_JP, WINDOWS_1251].contains(&guessed) {
            if let Some(decoded) =
                guessed.decode_without_bom_handling_and_without_replacement(bytes)
            {
                let mut script = decoded.chars().take(8192).filter(|c| match guessed.name() {
                    "windows-1251" => matches!(c, '\u{0400}'..='\u{052f}'),
                    _ => matches!(c, '\u{3041}'..='\u{30ff}'),
                });
                if script.nth(2).is_some() && looks_like_text(&decoded) {
                    return Some(decoded.into_owned());
                }
            }
        }
    }
    if sample.contains(&0) {
        candidates = vec![UTF_16LE, UTF_16BE];
    }
    let mut best = None;
    for encoding in candidates {
        let (text, malformed) = encoding.decode_without_bom_handling(sample);
        if !looks_like_text(&text) {
            continue;
        }
        let score = encoding_score(&text) - if malformed { 20 } else { 0 };
        let Some((_, best_score)) = best else {
            best = Some((encoding, score));
            continue;
        };
        if score > best_score {
            best = Some((encoding, score));
        }
    }
    let text = best?
        .0
        .decode_without_bom_handling_and_without_replacement(bytes)?;
    looks_like_text(&text).then(|| text.into_owned())
}

fn looks_like_text(text: &str) -> bool {
    let mut count = 0;
    let mut unusual = 0;
    for ch in text.chars().take(32 * 1024) {
        count += 1;
        if ch == '\0' {
            return false;
        }
        unusual += usize::from(ch.is_control() && !matches!(ch, '\r' | '\n' | '\t' | '\u{000c}'));
    }
    unusual * 100 <= count
}

fn encoding_score(text: &str) -> i64 {
    let mut total = 0;
    let mut score = 0;
    for ch in text.chars().take(8192) {
        total += 1;
        score += match ch {
            '\u{fffd}' => -30,
            '\u{e000}'..='\u{f8ff}' => -8,
            '\u{4e00}'..='\u{9fff}' if COMMON_HAN.contains(ch) => 8,
            '。' | '，' | '、' | '「' | '」' => 4,
            'Ã' | 'Â' | 'Ð' | '¤' => -4,
            _ if ch.is_control() && !ch.is_whitespace() => -20,
            _ => 0,
        };
    }
    score * 100 / total.max(1)
}

pub(crate) fn text_language(text: &str) -> Option<&'static str> {
    let body = publication_body(text);
    let mut sample = String::new();
    for offset in [0, body.len() / 3, body.len() * 2 / 3] {
        sample.extend(body[body.ceil_char_boundary(offset)..].chars().take(4000));
        sample.push(' ');
        if body.len() < 12000 {
            break;
        }
    }
    let (mut han, mut kana, mut hangul, mut latin, mut cyrillic, mut traditional, mut simplified) =
        (0, 0, 0, 0, 0, 0, 0);
    for ch in sample.chars() {
        match ch {
            '\u{3400}'..='\u{9fff}' => {
                han += 1;
                if "這個為來書學國體語發會時無與們後還長見裡說頭門開東風雲軍將讀過點萬數麼實經"
                    .contains(ch)
                {
                    traditional += 1;
                }
                if "这个为来书学国体语发会时无与们后还长见里说头门开东风云军将读过点万数么实经"
                    .contains(ch)
                {
                    simplified += 1;
                }
            }
            '\u{3040}'..='\u{30ff}' => kana += 1,
            '\u{ac00}'..='\u{d7af}' => hangul += 1,
            '\u{0400}'..='\u{052f}' => cyrillic += 1,
            'a'..='z' | 'A'..='Z' | 'À'..='ɏ' => latin += 1,
            _ => (),
        }
    }
    if kana * 4 > han + latin && kana > 0 {
        return Some("ja");
    }
    if hangul > han + latin {
        return Some("ko");
    }
    if han > latin && han > 0 {
        return Some(if traditional >= 6 && traditional > simplified * 3 {
            "zh-Hant"
        } else if simplified >= 6 && simplified > traditional * 3 {
            "zh-Hans"
        } else {
            "zh"
        });
    }
    if cyrillic > latin && cyrillic >= 8 && !sample.contains(['ї', 'є', 'ґ', 'ў']) {
        return Some("ru");
    }
    // Require evidence from several common words. A shared chapter name is insufficient.
    let mut scores = [0u32; 5];
    for w in sample.to_lowercase().split(|c: char| !c.is_alphabetic()) {
        let index = match w {
            "la" | "el" | "los" | "las" | "del" | "una" | "pero" | "como" | "para" | "muy"
            | "está" | "había" | "también" | "después" | "más" | "con" => 0,
            "da" | "do" | "dos" | "uma" | "um" | "na" | "não" | "com" | "mais" | "você"
            | "tambem" | "também" | "foi" | "ao" | "sua" | "cidade" => 1,
            "le" | "les" | "des" | "une" | "du" | "pour" | "dans" | "un" | "et" | "avec"
            | "qui" | "sur" | "est" | "il" | "était" | "je" | "où" | "pleuvait" | "chapitre" => 2,
            "der" | "das" | "den" | "die" | "und" | "in" | "auf" | "ein" | "eine" | "im"
            | "dem" | "ist" | "zu" | "nicht" | "mit" | "ich" | "von" => 3,
            "the" | "and" | "of" | "to" | "was" | "with" | "it" | "had" | "this" | "there"
            | "that" | "from" | "for" | "on" | "is" => 4,
            _ => continue,
        };
        scores[index] += 1;
    }
    let i = (0..scores.len()).max_by_key(|i| scores[*i])?;
    let score = scores[i];
    scores[i] = 0;
    (score >= 3 && score * 2 > scores.into_iter().max()? * 3)
        .then_some(["es", "pt", "fr", "de", "en"][i])
}

fn publication_body(text: &str) -> &str {
    let Some(start) = text.find("*** START OF THE PROJECT GUTENBERG EBOOK") else {
        return text;
    };
    let body = text[start..].split_once('\n').map_or(text, |(_, b)| b);
    body.split_once("*** END OF THE PROJECT GUTENBERG EBOOK")
        .map_or(body, |(b, _)| b)
}

fn aozora_heading(line: &str) -> Option<&str> {
    let (label, marker) = line.rsplit_once("［＃「")?;
    let (title, kind) = marker.split_once("」は")?;
    if !matches!(kind, "大見出し］" | "中見出し］" | "小見出し］") || title.is_empty()
    {
        return None;
    }
    (label.rsplit('］').next()?.trim() == title).then_some(title)
}

fn metadata_value(text: &str, labels: &[&str]) -> Option<String> {
    text.lines().take(30).find_map(|line| {
        let (name, value) = line.trim().split_once([':', '：', '】'])?;
        let value = value.trim_matches(|ch: char| ch.is_whitespace() || matches!(ch, ':' | '：'));
        (labels.iter().any(|label| {
            name.trim_start_matches('【')
                .trim()
                .eq_ignore_ascii_case(label)
        }) && !value.is_empty()
            && value.chars().count() <= MAX_HEADING_CHARS)
            .then(|| value.trim_matches(['《', '》']).to_owned())
    })
}

fn hard_wrap_width(text: &str, cjk: bool) -> Option<usize> {
    let mut lengths = [0usize; 100];
    let mut blanks = 0;
    let mut lines = 0;
    for line in text.lines().take(450) {
        let trimmed = line.trim_end();
        if trimmed.trim().is_empty() {
            blanks += 1;
        } else {
            lines += 1;
            let width = trimmed.chars().take(lengths.len()).count();
            if let Some(count) = lengths.get_mut(width) {
                *count += 1;
            }
        }
    }
    if lines < 20 || blanks == 0 {
        return None;
    }
    if cjk {
        // Chinese legacy editions usually wrap to the same character column.
        (24..=65)
            .max_by_key(|&width| lengths[width])
            .filter(|&width| lengths[width] * 3 >= lines)
            .map(|width| width - 2)
    } else {
        // Latin text wraps to a word boundary, so line lengths form a band.
        (lengths[55..=85].iter().sum::<usize>() * 2 > lines).then_some(48)
    }
}

fn chinese_number(ch: char) -> bool {
    ch.is_ascii_digit()
        || matches!(ch, '０'..='９')
        || "○〇零一二三四五六七八九十百千万萬两兩壹贰貳叁參肆伍陆陸柒捌玖拾佰仟".contains(ch)
}

pub(crate) fn numbered_title(line: &str) -> Option<u8> {
    heading(line)?;
    rebook_publication::numbered_heading_rank(line)
}

fn heading(line: &str) -> Option<Heading> {
    let line = line.trim();
    if line.is_empty() || line.chars().take(MAX_HEADING_CHARS + 1).count() > MAX_HEADING_CHARS {
        return None;
    }
    if rebook_publication::heading_boundary(line) || aozora_heading(line).is_some() {
        return Some(Heading { level: 1 });
    }
    if matches!(line, "上巻" | "中巻" | "下巻" | "上冊" | "中冊" | "下冊") {
        return Some(Heading { level: 1 });
    }
    if matches!(
        line,
        "序" | "序言"
            | "前言"
            | "楔子"
            | "引子"
            | "引言"
            | "后记"
            | "後記"
            | "尾声"
            | "尾聲"
            | "终章"
            | "終章"
    ) || ["prologue", "epilogue", "preface", "afterword"]
        .iter()
        .any(|label| line.eq_ignore_ascii_case(label))
    {
        return Some(Heading { level: 1 });
    }
    if let Some(rest) = line.strip_prefix('第') {
        let mut rest = rest.trim_start();
        let ordinal_end = rest
            .find(|ch: char| !chinese_number(ch))
            .unwrap_or(rest.len());
        if ordinal_end == 0 || rest[..ordinal_end].chars().count() > 8 {
            return None;
        }
        rest = rest[ordinal_end..].trim_start();
        let unit = rest.chars().next()?;
        let level = rebook_publication::numbered_heading_rank(line)?;
        if rebook_publication::heading_ordinal_key(line).is_some() {
            return Some(Heading { level });
        }
        let tail = &rest[unit.len_utf8()..];
        let separated = tail.starts_with(|ch: char| ch.is_whitespace() || "：:·—".contains(ch));
        if !separated
            && (tail.chars().count() > 28
                || tail.contains(['。', '，', '；', '！', '？', '“', '”']))
        {
            return None;
        }
        if tail
            .trim_end_matches(['。', '！', '？', '!', '?'])
            .contains('。')
        {
            return None;
        }
        return Some(Heading { level });
    }
    let level = rebook_publication::numbered_heading_rank(line)?;
    if rebook_publication::heading_ordinal_key(line).is_some() {
        return Some(Heading { level });
    }
    if line.starts_with(|c: char| c.is_ascii_digit() || ('０'..='９').contains(&c)) {
        return (!line.ends_with(['。', '.', '!', '！'])).then_some(Heading { level });
    }
    let (_, tail) = line.split_once(char::is_whitespace)?;
    let tail = tail.trim_start();
    let ordinal = tail
        .split(|ch: char| ch.is_whitespace() || ".:—-".contains(ch))
        .next()?;
    let rest = &tail[ordinal.len()..];
    let trailing = rest.trim_start_matches(|ch: char| ch.is_whitespace() || ".:—-".contains(ch));
    if rest.starts_with(char::is_whitespace) && trailing.starts_with(|ch: char| ch.is_lowercase()) {
        return None;
    }
    Some(Heading { level })
}

fn standalone_roman(text: &str) -> Option<usize> {
    let text = text.trim_end_matches('.');
    if text.is_empty() || text.len() > 10 || !text.bytes().all(|c| b"IVXLC".contains(&c)) {
        return None;
    }
    let mut rest = text;
    let mut n = 0;
    for (digit, value) in [
        ("C", 100),
        ("XC", 90),
        ("L", 50),
        ("XL", 40),
        ("X", 10),
        ("IX", 9),
        ("V", 5),
        ("IV", 4),
        ("I", 1),
    ] {
        while let Some(r) = rest.strip_prefix(digit) {
            rest = r;
            n += value;
        }
    }
    rest.is_empty().then_some(n)
}

fn split_sections(text: &str, hard_wrapped: bool) -> Vec<Chapter> {
    let mut position = 0;
    let mut start = 0;
    let mut current_heading = None;
    let mut sections = Vec::new();
    let mut previous_blank = true;
    let body = publication_body(text);
    let begin = body.as_ptr() as usize - text.as_ptr() as usize;
    let mut roman_headings = std::collections::HashSet::new();
    let mut roman = 0;
    let mut first = 0;
    let mut at = begin;
    let mut contents = false;
    let mut first_title = None;
    let mut contents_end = 0;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some(n) = standalone_roman(trimmed) {
            if n == 1 {
                first = at;
                roman = 1;
            } else if roman > 0 && n == roman + 1 && at - first > 128 {
                roman = n;
                roman_headings.insert(first);
                roman_headings.insert(at);
            }
        }
        // A printed index can precede the actual text. Only skip it when its
        // opening title occurs again verbatim, close to the front of the book.
        if at - begin < 32 * 1024 && contents_end == 0 {
            if matches!(
                trimmed.to_lowercase().as_str(),
                "table des matières"
                    | "contents"
                    | "índice"
                    | "inhaltsverzeichnis"
                    | "目錄"
                    | "目次"
                    | "содержание"
            ) {
                contents = true;
            } else if contents && !trimmed.is_empty() {
                if first_title.is_none() {
                    first_title = Some(trimmed);
                } else if Some(trimmed) == first_title {
                    contents_end = at;
                }
            }
        }
        at += line.len();
    }
    for line in text.split_inclusive('\n') {
        let inferred = if position < begin.max(contents_end) || position >= begin + body.len() {
            None
        } else if roman_headings.contains(&position) {
            Some(Heading { level: 2 })
        } else if !hard_wrapped || previous_blank {
            heading(line)
        } else {
            None
        };
        if inferred.is_some() || position - start >= MAX_SECTION_BYTES {
            add_chapter(&mut sections, text, start..position, current_heading);
            start = position;
            current_heading = inferred;
        }
        position += line.len();
        previous_blank = line.trim().is_empty();
    }
    add_chapter(&mut sections, text, start..text.len(), current_heading);
    sections
}

fn add_chapter(
    chapters: &mut Vec<Chapter>,
    text: &str,
    mut bytes: Range<usize>,
    mut heading: Option<Heading>,
) {
    while bytes.len() > MAX_SECTION_BYTES {
        let end = text.floor_char_boundary(bytes.start + MAX_SECTION_BYTES);
        let middle = text.ceil_char_boundary(bytes.start + MAX_SECTION_BYTES / 2);
        let preferred = text[middle..end]
            .rfind('\n')
            .map(|newline| middle + newline + 1);
        let end = preferred.unwrap_or(end);
        if !text[bytes.start..end].trim().is_empty() {
            chapters.push(Chapter {
                bytes: bytes.start..end,
                heading,
            });
        }
        bytes.start = end;
        heading = None;
    }
    if !text[bytes.clone()].trim().is_empty() {
        chapters.push(Chapter { bytes, heading });
    }
}

impl BookSource for TxtSource {
    fn book(&self) -> &Book {
        &self.book
    }

    fn table_of_contents_origin(&self) -> TableOfContentsOrigin {
        TableOfContentsOrigin::Fallback
    }

    fn body_bold_profile(&self) -> Option<bool> {
        Some(false)
    }

    fn parse_section(&self, index: usize) -> Result<Section, PublicationError> {
        let descriptor = self.book.sections.get(index).ok_or_else(|| {
            PublicationError::InvalidPublication(format!("TXT section index {index}"))
        })?;
        let chapter = &self.sections[index];
        let mut position = chapter.bytes.start;
        let mut start = position;
        let mut paragraph = String::new();
        let mut previous_width = 0;
        let mut blocks = Vec::new();
        for line in self.text[chapter.bytes.clone()].split_inclusive('\n') {
            let trimmed = line.trim();
            if position == chapter.bytes.start
                && let Some(heading) = chapter.heading
            {
                push_block(
                    &mut blocks,
                    descriptor,
                    position,
                    aozora_heading(trimmed).unwrap_or(trimmed),
                    TextBlockKind::Heading(heading.level),
                );
            } else {
                let continuation = !trimmed.is_empty()
                    && !line.starts_with(char::is_whitespace)
                    && self.wrap_width.is_some_and(|width| previous_width >= width)
                    && !paragraph.is_empty();
                if !continuation {
                    push_paragraph(&mut blocks, descriptor, start, &paragraph);
                    paragraph.clear();
                    start = position;
                } else if !self.cjk {
                    paragraph.push(' ');
                }
                paragraph.push_str(trimmed);
            }
            previous_width = line.trim_end().chars().count();
            position += line.len();
        }
        push_paragraph(&mut blocks, descriptor, start, &paragraph);
        if self.aozora {
            for block in &mut blocks {
                if let Block::Text(text) = block {
                    aozora_ruby(text);
                }
            }
        }
        Ok(Section {
            id: descriptor.id.clone(),
            href: descriptor.href.clone(),
            blocks,
            anchors: Vec::new(),
        })
    }

    fn resource(&self, href: &PublicationUrl) -> Result<Resource, PublicationError> {
        Err(PublicationError::ResourceNotFound(href.to_string()))
    }
}

// Aozora uses a vertical bar for an explicit base or the preceding
// uninterrupted run of kanji. Keep the original paragraph node and byte ID.
fn aozora_ruby(block: &mut TextBlock) {
    let [Inline::Text(run)] = block.content.as_slice() else {
        return;
    };
    if !run.text.contains('《') {
        return;
    }
    static RUBY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?:｜([^｜《》\r\n]{1,64})|([\p{Han}々ヶ]{1,64}))《([^《》\r\n]{1,64})》",
        )
        .unwrap()
    });
    let part = |s: &str| TextRun {
        text: s.into(),
        style: run.style.clone(),
        link: run.link.clone(),
    };
    let mut output = Vec::new();
    let mut start = 0;
    let mut removed = 0;
    for hit in RUBY.captures_iter(&run.text) {
        let matched = hit.get(0).unwrap();
        let base = hit.get(1).or_else(|| hit.get(2)).unwrap().as_str();
        if matched.start() > start {
            output.push(Inline::Text(part(&run.text[start..matched.start()])));
        }
        output.push(Inline::Ruby(Box::new(rebook_publication::RubyRun {
            base: vec![part(base)],
            annotation: vec![part(&hit[3])],
            below: false,
        })));
        removed += matched.as_str().chars().count() - base.chars().count();
        start = matched.end();
    }
    if start == 0 {
        return;
    }
    if start < run.text.len() {
        output.push(Inline::Text(part(&run.text[start..])));
    }
    block.content = output;
    if let Some(range) = block.source.as_mut() {
        range.end.text_offset = range.end.text_offset.saturating_sub(removed as u64);
    }
}

fn push_paragraph(blocks: &mut Vec<Block>, descriptor: &SpineItem, offset: usize, text: &str) {
    let mut start = 0;
    while start < text.len() {
        let limit = text.floor_char_boundary((start + MAX_PARAGRAPH_BYTES).min(text.len()));
        let end = if limit == text.len() {
            limit
        } else {
            let middle = text.ceil_char_boundary(start + MAX_PARAGRAPH_BYTES / 2);
            text[middle..limit]
                .rfind(char::is_whitespace)
                .map_or(limit, |boundary| middle + boundary)
        };
        push_block(
            blocks,
            descriptor,
            offset + start,
            text[start..end].trim(),
            TextBlockKind::Paragraph,
        );
        start = end;
    }
}

fn push_block(
    blocks: &mut Vec<Block>,
    descriptor: &SpineItem,
    offset: usize,
    text: &str,
    kind: TextBlockKind,
) {
    if text.is_empty() {
        return;
    }
    let start = SourceAnchor {
        spine: descriptor.id.clone(),
        node: format!("p{offset}"),
        text_offset: 0,
    };
    let end = SourceAnchor {
        text_offset: text.chars().count() as u64,
        ..start.clone()
    };
    blocks.push(Block::Text(TextBlock {
        kind,
        content: vec![Inline::Text(TextRun {
            text: text.to_owned(),
            style: Default::default(),
            link: None,
        })],
        style: Default::default(),
        source: Some(SourceRange { start, end }),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_headings_and_txt_rebinding() {
        for (part, chapter) in [
            ("Parte", "Capítulo"),
            ("Partie", "Chapitre"),
            ("Teil", "Kapitel"),
            ("Часть", "Глава"),
        ] {
            let input = format!(
                "{part} I\n{chapter} I\nuno\n{chapter} II\ndos\n{part} II\n{chapter} I\ntres\n{chapter} II\ncuatro"
            );
            let book = open(input.as_bytes(), "book.txt").unwrap();
            assert_eq!(book.book.table_of_contents.len(), 2, "{part}");
            assert!(
                book.book
                    .table_of_contents
                    .iter()
                    .all(|t| t.children.len() == 2),
                "{part}"
            );
            let mut anchor = SourceAnchor {
                spine: SpineItemId::new("txt-0").unwrap(),
                node: format!("p{}", input.find("tres").unwrap()),
                text_offset: 1,
            };
            book.book.rebind_txt_anchor(&mut anchor);
            assert_eq!(anchor.spine, book.book.sections[4].id);
        }
    }

    #[test]
    fn aozora_readings_preserve_base_and_do_not_change_chinese_quotes() {
        let book = open(
            "［＃改ページ］\n吾輩《わがはい》は｜猫《ねこ》である。".as_bytes(),
            "cat.txt",
        )
        .unwrap();
        let section = book.parse_section(0).unwrap();
        let Block::Text(block) = section.blocks.last().unwrap() else {
            panic!()
        };
        assert_eq!(
            block
                .content
                .iter()
                .filter(|i| matches!(i, Inline::Ruby(_)))
                .count(),
            2
        );
        assert_eq!(block.source.as_ref().unwrap().end.text_offset, 8);
        let book = open("請看《三國演義》。".as_bytes(), "book.txt").unwrap();
        let section = book.parse_section(0).unwrap();
        let Block::Text(block) = section.blocks.first().unwrap() else {
            panic!()
        };
        assert!(matches!(block.content.as_slice(), [Inline::Text(_)]));
    }

    #[test]
    fn decodes_legacy_japanese_and_cyrillic_with_script_evidence() {
        for (text, encoding) in [
            (
                "雨が降っています。明日は晴れるでしょうか。",
                encoding_rs::SHIFT_JIS,
            ),
            (
                "雨が降っています。明日は晴れるでしょうか。",
                encoding_rs::EUC_JP,
            ),
            ("Весь день в городе шёл дождь.", encoding_rs::WINDOWS_1251),
        ] {
            let (bytes, _, malformed) = encoding.encode(text);
            assert!(!malformed);
            assert_eq!(decode(&bytes).as_deref(), Some(text));
        }
    }

    #[test]
    fn decodes_legacy_chinese_without_replacing_text() {
        for (text, expected) in [
            (
                "第一章 这是一个故事\n很久以前，有一个小孩在这里长大。".to_owned(),
                GB18030,
            ),
            (
                "第一章 這是一個故事\n很久以前，有一個小孩在這裡長大。".to_owned(),
                BIG5,
            ),
        ] {
            let (encoded, _, malformed) = expected.encode(&text);
            assert!(!malformed);
            assert_eq!(decode(&encoded), Some(text));
        }
        let utf16: Vec<_> = "第一章 正文\n我要讀書。"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(decode(&utf16).as_deref(), Some("第一章 正文\n我要讀書。"));
        assert!(decode(b"\0\0\0\0\0\0").is_none());
    }

    #[test]
    fn finds_headings_in_order_without_splitting_prose_or_losing_source_ranges() {
        let input = "書名：測試\n作者：匿名\n\n第一卷\n卷首語。\n第一章 出發\n第一章裡的人仍沒有離開。\n正文。\n第二章 你是誰？\n最後一段。";
        let source = open(input.as_bytes(), "test.txt").unwrap();
        assert_eq!(source.book().metadata.title, "測試");
        assert_eq!(source.book().metadata.authors, ["匿名"]);
        let toc = &source.book().table_of_contents;
        assert_eq!(toc.len(), 1);
        assert_eq!(toc[0].children.len(), 2);
        assert_eq!(toc[0].children[1].label, "第二章 你是誰？");
        let first = source.parse_section(2).unwrap();
        assert_eq!(first.blocks.len(), 3);
        for block in first.blocks {
            let Block::Text(text) = block else {
                panic!("expected text")
            };
            let range = text.source.unwrap();
            assert_eq!(range.start.spine, first.id);
            assert!(range.end.text_offset > 0);
        }
    }

    #[test]
    fn multilingual_txt_outline_and_block_levels_agree() {
        let input =
            "第一部分 起点\n第一章 开始\n第一节 题目\n第二章 后续\n2.1 小节\n2.1.1 细节\n后记";
        let source = open(input.as_bytes(), "book.txt").unwrap();
        let root = &source.book().table_of_contents;
        assert_eq!(root.len(), 2);
        assert_eq!(
            root[0].children[1].children[0].children[0].label,
            "2.1.1 细节"
        );
        for (i, level) in [1, 2, 3, 2, 3, 4, 1].into_iter().enumerate() {
            let section = source.parse_section(i).unwrap();
            assert!(
                matches!(&section.blocks[0], Block::Text(t) if t.kind == TextBlockKind::Heading(level))
            );
        }
        let source = open(
            b"Part I Start\nChapter One Opening\nSection 1 Topic",
            "a.txt",
        )
        .unwrap();
        assert_eq!(
            source.book().table_of_contents[0].children[0].children[0].label,
            "Section 1 Topic"
        );
    }

    #[test]
    fn limits_long_chapterless_text_at_character_boundaries() {
        let text = "字".repeat(100_000);
        let source = open(text.as_bytes(), "no-headings.txt").unwrap();
        assert_eq!(source.book().table_of_contents.len(), 1);
        assert!(source.book().sections.len() > 1);
        let output: String = (0..source.book().sections.len())
            .flat_map(|index| source.parse_section(index).unwrap().blocks)
            .flat_map(|block| match block {
                Block::Text(text) => text.content,
                _ => unreachable!(),
            })
            .map(|inline| match inline {
                Inline::Text(text) => text.text,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(output, text);
    }
}
