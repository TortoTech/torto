//! Infer only from labels in reading order. A flat row is not evidence of rank.
use crate::TocEntry;
use regex::Regex;
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Marker {
    Boundary,
    Part,
    Chapter(Option<u32>),
    Section,
    Number(u32),
    Path(Vec<u32>),
    Unknown,
}

fn number(s: &str) -> Option<u32> {
    if let Ok(value) = s.parse() {
        return Some(value);
    }
    if let Some(i) = [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven",
        "twelve",
    ]
    .iter()
    .position(|v| *v == s)
    {
        return Some(i as u32 + 1);
    }
    if s.bytes().all(|c| b"ivxlcdm".contains(&c)) {
        let mut total = 0u32;
        let mut last = 0;
        for c in s.bytes().rev() {
            let value = match c {
                b'i' => 1,
                b'v' => 5,
                b'x' => 10,
                b'l' => 50,
                b'c' => 100,
                b'd' => 500,
                _ => 1000,
            };
            if value < last {
                total = total.checked_sub(value)?;
            } else {
                total += value;
            }
            last = value;
        }
        return Some(total);
    }
    let mut sum = 0u32;
    let mut digit = 0u32;
    for c in s.chars() {
        let unit = match c {
            '十' => 10,
            '百' => 100,
            '千' => 1000,
            _ => {
                let n = "零一二三四五六七八九".chars().position(|v| v == c)?;
                digit = digit.checked_mul(10)?.checked_add(n as u32)?;
                continue;
            }
        };
        sum = sum.checked_add(digit.max(1).checked_mul(unit)?)?;
        digit = 0;
    }
    sum.checked_add(digit)
}

/// Prefixes are deliberately narrow. A word such as "partie" or "Teil" alone
/// is not evidence that a paragraph is a heading.
fn division_pattern() -> &'static Regex {
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        let unit = r"(?:parte|partie|libro|livro|livre|tomo|tome|teil|band|buch|том|часть|cap[ií]tulo|chapitre|kapitel|глава|secci[oó]n|se(?:c?ç|cc)[aã]o|section|abschnitt|раздел)";
        let ordinal = r"(?:[0-9]{1,6}(?:[.ºª]|er|e|ème)?|[ivxlcdm]{1,9}(?:er|ère|e)?|primer[oa]?|primeir[oa]|premi(?:er|ère)|segund[oa]|deuxième|second[e]?|tercer[oa]?|terceir[oa]|troisième|quatrième|cinquième|sixième|septième|huitième|neuvième|dixième|(?:erst|zweit|dritt|viert|fünft|sechst|siebt|acht|neunt|zehnt|elft|zwölft)(?:es|er|e)|(?:перв|втор|трет|четв[её]рт|пят|шест|седьм|восьм|девят|десят)(?:ая|ья|ый|ий|ой))";
        Regex::new(&format!(
            r"(?i)^(?:({unit})\s+({ordinal})|({ordinal})\s+({unit}))(?:$|[\s.:—–-])"
        ))
        .unwrap()
    });
    &PREFIX
}

pub(crate) fn division(text: &str) -> Option<(u8, &str, &str)> {
    let captures = division_pattern().captures(text)?;
    let unit = captures.get(1).or_else(|| captures.get(4))?.as_str();
    let num = captures.get(2).or_else(|| captures.get(3))?.as_str();
    let rank = match unit.to_lowercase().as_str() {
        "capitulo" | "capítulo" | "chapitre" | "kapitel" | "глава" => 2,
        "seccion" | "sección" | "secção" | "seção" | "seccao" | "secçao" | "section"
        | "abschnitt" | "раздел" => 3,
        _ => 1,
    };
    Some((rank, num, &text[captures.get(0)?.end()..]))
}

pub fn heading_boundary(text: &str) -> bool {
    // Boundary labels are short standalone strings. Avoid normalizing prose.
    text.len() <= 36
        && matches!(
            crate::fold_for_match(text).as_str(),
            "prólogo"
                | "prólogo del autor"
                | "prefacio"
                | "epílogo"
                | "introducción"
                | "apéndice"
                | "índice"
                | "prefácio"
                | "introdução"
                | "apêndice"
                | "agradecimentos"
                | "préface"
                | "prologue"
                | "épilogue"
                | "annexe"
                | "sommaire"
                | "table des matières"
                | "avant-propos"
                | "vorwort"
                | "nachwort"
                | "inhaltsverzeichnis"
                | "einleitung"
                | "anhang"
                | "danksagung"
                | "предисловие"
                | "предисловіе"
                | "пролог"
                | "эпилог"
                | "заключение"
                | "содержание"
                | "приложение"
                | "目次"
                | "あとがき"
                | "まえがき"
                | "はじめに"
                | "おわりに"
                | "序章"
                | "目錄"
                | "謝辭"
                | "參考文獻"
                | "附錄"
                | "註釋"
                | "序言"
                | "後記"
        )
}

fn marker(label: &str) -> Marker {
    static CN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^第\s*([0-9零一二三四五六七八九十百千万萬壹贰貳叁參肆伍陆陸柒捌玖拾佰仟]{1,10})\s*(部分|[卷巻部篇集章节節回幕话話册冊])").unwrap()
    });
    static EN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(part|book|chapter|section)\s+([0-9]{1,6}|[ivxlcdm]{1,10}|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve)(?:$|[\s.:—–-])").unwrap()
    });
    static NUM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([0-9]{1,6}(?:\.[0-9]{1,6}){0,7})(?:$|[.:、)]?(?:\s|[\p{Han}])|[.:、)]$)")
            .unwrap()
    });
    static BOUNDARY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:封面|版权信息|版权声明|目录|序言|序|前言|译者序|引言|引子|楔子|后记|後記|尾声|尾聲|终章|終章|结论|結論|结语|結語|附录|附錄|致谢|致謝|参考资料|参考文献|索引|注释|cover|copyright|contents|foreword|preface|introduction|prologue|epilogue|afterword|conclusion|appendix|acknowledg[e]?ments|resources|references|bibliography|notes?|index|interlude|dedication|glossary|photo insert|discover more|about the author)(?:$|[\s:：—])").unwrap()
    });
    let s: String = label
        .trim()
        .chars()
        .take(120)
        .map(|c| match c {
            '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
            '．' => '.',
            '〇' | '○' => '零',
            '两' | '兩' => '二',
            _ => c.to_ascii_lowercase(),
        })
        .collect();
    if let Some(m) = CN.captures(&s) {
        return match &m[2] {
            "巻" | "卷" | "部" | "部分" | "篇" | "集" | "册" | "冊" => Marker::Part,
            "节" | "節" => Marker::Section,
            _ => Marker::Chapter(number(&m[1])),
        };
    }
    if let Some(first) = s.split_whitespace().next()
        && first.contains(['½', '¼', '¾'])
        && crate::heading_ordinal_key(first).is_some()
    {
        return Marker::Chapter(None);
    }
    if let Some(m) = EN.captures(&s) {
        return match &m[1] {
            "chapter" => Marker::Chapter(number(&m[2])),
            "section" => Marker::Section,
            _ => Marker::Part,
        };
    }
    let localized = crate::fold_for_match(&s);
    if matches!(
        localized.as_str(),
        "上巻" | "中巻" | "下巻" | "上冊" | "中冊" | "下冊"
    ) {
        return Marker::Part;
    }
    if let Some((rank, n, _)) = division(&localized) {
        return match rank {
            1 => Marker::Part,
            2 => Marker::Chapter(number(n.trim_end_matches('.'))),
            _ => Marker::Section,
        };
    }
    if BOUNDARY.is_match(&s) || heading_boundary(&localized) {
        return Marker::Boundary;
    }
    if let Some(m) = NUM.captures(&s) {
        let path: Vec<u32> = m[1].split('.').filter_map(|v| v.parse().ok()).collect();
        if let [n] = path.as_slice() {
            return Marker::Number(*n);
        }
        return Marker::Path(path);
    }
    Marker::Unknown
}

/// Extract TXT candidates with the same vocabulary as directory resolution.
pub fn numbered_heading_rank(label: &str) -> Option<u8> {
    let label = label.trim();
    // TXT scanning tests every short line. Reject ordinary paragraphs before
    // case folding and ordinal analysis. Check the same multilingual pattern
    // used by the full classifier and keep decomposed accents eligible.
    if label.len() > 12
        && !label.starts_with(|c: char| matches!(c,'第'|'０'..='９'|'0'..='9'))
        && !["chapter", "section", "part", "book"].iter().any(|p| {
            label
                .get(..p.len())
                .is_some_and(|v| v.eq_ignore_ascii_case(p))
        })
        && !division_pattern().is_match(label)
        && !label
            .chars()
            .take(24)
            .any(|c| matches!(c, '\u{0300}'..='\u{036f}' | '½' | '¼' | '¾'))
    {
        return None;
    }
    match marker(label) {
        Marker::Part => Some(1),
        Marker::Chapter(_) => Some(2),
        Marker::Section => Some(3),
        Marker::Path(p) => Some(p.len() as u8 + 1),
        _ => None,
    }
}

fn markers(entries: &[TocEntry]) -> Vec<Marker> {
    let mut marks: Vec<_> = entries.iter().map(|e| marker(&e.label)).collect();
    // A bare number only becomes a chapter when corroborated by the next
    // number or its own dotted descendants. Don't treat a year as a parent.
    let mut previous = None;
    for i in 0..marks.len() {
        match marks[i] {
            Marker::Number(n) if n < 1000 => {
                if let Some((j, last)) = previous
                    && last + 1 == n
                {
                    marks[j] = Marker::Chapter(Some(last));
                    marks[i] = Marker::Chapter(Some(n));
                }
                previous = Some((i, n));
            }
            Marker::Path(ref path) => {
                if let Some((j, n)) = previous
                    && path.first() == Some(&n)
                {
                    marks[j] = Marker::Chapter(Some(n));
                }
            }
            Marker::Unknown => {}
            _ => previous = None,
        }
    }
    marks
}

fn parents(marks: &[Marker]) -> Vec<Option<usize>> {
    let mut result = vec![None; marks.len()];
    let mut part = None;
    let mut chapter = None;
    let mut paths: Vec<usize> = Vec::new();
    let mut left = None;
    for (i, mark) in marks.iter().enumerate() {
        let mut accepts_children = true;
        match mark {
            Marker::Unknown => continue,
            Marker::Number(_) => {
                // An isolated digit/year cannot close a gap or start one.
                left = None;
                chapter = None;
                part = None;
                paths.clear();
                continue;
            }
            Marker::Boundary => {
                part = None;
                chapter = None;
                paths.clear();
                accepts_children = false;
            }
            Marker::Part => {
                part = Some(i);
                chapter = None;
                paths.clear();
            }
            Marker::Chapter(_) => {
                result[i] = part;
                chapter = Some(i);
                paths.clear();
            }
            Marker::Section => {
                result[i] = chapter.or(part);
                paths.clear();
            }
            Marker::Path(path) => {
                while let Some(&j) = paths.last() {
                    if let Marker::Path(parent) = &marks[j]
                        && parent.len() < path.len()
                        && path.starts_with(parent)
                    {
                        break;
                    }
                    paths.pop();
                }
                let root = chapter.filter(
                    |&j| matches!(marks[j],Marker::Chapter(Some(n)) if Some(&n) == path.first()),
                );
                result[i] = paths.last().copied().or(root);
                if root.is_none() {
                    chapter = None;
                    part = None;
                }
                paths.push(i);
            }
        }
        // Both ends must be explicit. Inferred children never extend the
        // interval. In particular there is no implicit end-of-book sentinel.
        if let Some(j) = left {
            result[j + 1..i].fill(Some(j));
        }
        left = accepts_children.then_some(i);
    }
    result
}

/// Keep existing trees intact. Reparent flat entries without regenerating
/// labels or destinations (including duplicate titles and same-page targets).
#[must_use]
pub fn resolve_toc(mut entries: Vec<TocEntry>) -> Vec<TocEntry> {
    if entries.len() < 2 || entries.iter().any(|e| !e.children.is_empty()) {
        return entries;
    }
    let parent = parents(&markers(&entries));
    let mut roots = Vec::new();
    while let Some(mut entry) = entries.pop() {
        entry.children.reverse();
        if let Some(i) = parent[entries.len()] {
            entries[i].children.push(entry);
        } else {
            roots.push(entry);
        }
    }
    roots.reverse();
    roots
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PublicationUrl;

    fn flat(labels: &[&str]) -> Vec<TocEntry> {
        labels
            .iter()
            .enumerate()
            .map(|(i, s)| TocEntry {
                label: (*s).to_owned(),
                href: Some(PublicationUrl::parse(&format!("one.xhtml#{i}")).unwrap()),
                children: Vec::new(),
            })
            .collect()
    }

    fn check(labels: &[&str], expected: &[usize]) {
        fn collect(
            rows: &[TocEntry],
            depth: usize,
            out: &mut Vec<(String, Option<PublicationUrl>, usize)>,
        ) {
            for row in rows {
                out.push((row.label.clone(), row.href.clone(), depth));
                collect(&row.children, depth + 1, out);
            }
        }
        let input = flat(labels);
        let resolved = resolve_toc(input.clone());
        let mut actual = vec![];
        collect(&resolved, 1, &mut actual);
        assert_eq!(
            actual,
            input
                .into_iter()
                .zip(expected)
                .map(|(row, d)| (row.label, row.href, *d))
                .collect::<Vec<_>>()
        );
        assert_eq!(resolve_toc(resolved.clone()), resolved);
    }

    #[test]
    fn only_explicit_bounds_can_close_a_gap() {
        check(&["第一章", "甲", "第二章", "乙"], &[1, 2, 1, 1]);
        check(
            &["甲", "第一章", "乙", "丙", "第二章", "丁", "戊"],
            &[1, 1, 2, 2, 1, 1, 1],
        );
        check(
            &[
                "Part I",
                "Chapter 1",
                "1.1",
                "X",
                "Y",
                "1.2",
                "Z",
                "Chapter 2",
                "尾",
            ],
            &[1, 2, 3, 4, 4, 3, 4, 2, 1],
        );
        check(&["第一章", "1.1", "甲", "1.2", "乙"], &[1, 2, 3, 2, 1]);
        check(
            &[
                "前言",
                "甲",
                "第一章",
                "小结",
                "第二章",
                "小结",
                "后记",
                "致谢",
            ],
            &[1, 1, 1, 2, 1, 2, 1, 1],
        );
        check(&["甲", "乙", "丙"], &[1, 1, 1]);
    }

    #[test]
    fn mixed_formats_and_skipped_levels_keep_targets() {
        check(
            &[
                "第一部分",
                "第 １ 章 开头",
                "第一节",
                "第二節",
                "第二章",
                "第二部",
                "第三章",
            ],
            &[1, 2, 3, 3, 2, 1, 2],
        );
        check(
            &[
                "PART I",
                "1 One",
                "2 Two",
                "PART II",
                "3 Three",
                "4 Four",
                "Conclusion",
            ],
            &[1, 2, 2, 1, 2, 2, 1],
        );
        check(
            &["第十章", "10.1", "10.1.1", "10.1.2", "10.2", "11.1"],
            &[1, 2, 3, 3, 2, 1],
        );
        check(&["Chapter IV", "4.1", "4.1.1.1", "4.2"], &[1, 2, 3, 2]);
        check(&["1.1", "1.2", "2.1"], &[1, 1, 1]);
        check(&["2020 年", "普通标题", "2021 年"], &[1, 1, 1]);
    }

    #[test]
    fn independent_back_matter_and_fractional_chapters_are_not_children() {
        check(
            &["5 Start", "5½ Other", "6 End", "Discover More", "Notes"],
            &[1, 1, 1, 1, 1],
        );
        check(&["第七章", "结论 理论用途", "致谢"], &[1, 1, 1]);
        check(
            &["Chapter 3", "INTERLUDE On empathy", "Chapter 4"],
            &[1, 1, 1],
        );
        check(&["Chapter One", "1.1 Beginning"], &[1, 2]);
    }

    #[test]
    fn one_authored_child_protects_the_whole_tree() {
        let mut rows = flat(&["第一章", "1.1", "第二章"]);
        rows[2].children = flat(&["2.1"]);
        assert_eq!(resolve_toc(rows.clone()), rows);
    }
}
