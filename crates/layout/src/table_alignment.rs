//! Infer defaults from body columns after wrapping at the final widths.
use super::{
    Alignment, AlignmentOptions, Arc, PreparedTableCell, PreparedText, TableCell, TextBlockKind,
    edge_content_lines,
};
use rebook_publication::{Inline, InlineRole};

fn structural_cell(cell: &TableCell) -> bool {
    header(cell)
        || cell.column_span > 1
        || cell.row_span > 1
        || cell.text.kind == TextBlockKind::Caption
}

fn header(cell: &TableCell) -> bool {
    cell.header || cell.text.style.keep_table_alignment
}

fn header_label(cell: &TableCell) -> String {
    let value: String = cell
        .text
        .content
        .iter()
        .flat_map(Inline::text_runs)
        .flat_map(|run| run.text.chars())
        .take(65)
        .collect();
    value
        .trim()
        .trim_end_matches(['.', ':', '：'])
        .to_lowercase()
}

fn identifier_header(label: &str) -> bool {
    matches!(
        label,
        "#" | "id"
            | "no"
            | "number"
            | "index"
            | "code"
            | "item no"
            | "item number"
            | "model"
            | "model no"
            | "model number"
            | "serial no"
            | "serial number"
            | "part number"
            | "sku"
            | "isbn"
            | "issn"
            | "year"
            | "zip code"
            | "编号"
            | "編號"
            | "序号"
            | "序號"
            | "型号"
            | "型號"
            | "代码"
            | "代碼"
            | "年份"
            | "年度"
            | "邮编"
            | "郵編"
    )
}

pub(super) fn allows_default(cell: &TableCell, unified: bool) -> bool {
    let alignment_allows = |alignment: Option<rebook_publication::TextAlignment>| match alignment {
        None => true,
        Some(rebook_publication::TextAlignment::Start) if unified => true,
        _ => false,
    };
    !structural_cell(cell)
        && alignment_allows(cell.authored_alignment)
        && alignment_allows(cell.text.style.authored_alignment)
}

#[derive(Clone, Copy)]
enum Value {
    Empty,
    Missing,
    Number,
    Bits { width: u8, leading_zero: bool },
    Text { short: bool },
    Other,
}

fn value(cell: &TableCell) -> Value {
    let mut sample = String::new();
    let mut long = false;
    let mut letter = false;
    for inline in &cell.text.content {
        match inline {
            Inline::Text(run) if run.style.inline_role == InlineRole::PageMarker => {}
            Inline::Text(run) if run.style.inline_role == InlineRole::Normal => {
                letter |= run.text.chars().any(char::is_alphabetic);
                if !long {
                    for ch in run.text.chars().filter(|&ch| ch != '\u{2060}') {
                        if sample.len() >= 96 {
                            long = true;
                            break;
                        }
                        sample.push(ch);
                    }
                }
            }
            Inline::Break => sample.push('\n'),
            // Image and formula columns are not prose or comparable scalars.
            _ => return Value::Other,
        }
    }
    let s = sample.trim();
    if s.is_empty() && !long {
        return Value::Empty;
    }
    if !long && matches!(s, "-" | "−" | "–" | "—" | "…" | "N/A" | "n/a") {
        return Value::Missing;
    }
    // A bilingual cell can carry the same scalar on two independent lines,
    // or a numeric original line followed by a translated line.
    if !long {
        let mut lines = s.lines().map(str::trim).filter(|line| !line.is_empty());
        if let Some(first) = lines.next()
            && numeric(first)
            && lines.all(|line| numeric(line) || line.chars().count() <= 16)
        {
            if s.bytes().all(|b| matches!(b, b'0' | b'1')) {
                // Samples reaching this branch are bounded to 96 bytes.
                return Value::Bits {
                    width: s.len() as u8,
                    leading_zero: s.starts_with('0') && s.len() > 1,
                };
            }
            return Value::Number;
        }
    }
    if letter {
        Value::Text {
            short: !long && s.chars().count() <= 18,
        }
    } else {
        Value::Other
    }
}

fn trim_sign(s: &str) -> &str {
    s.strip_prefix(['+', '-', '−', '＋', '－'])
        .map_or(s, str::trim_start)
}

fn numeric(s: &str) -> bool {
    fn ascii(ch: char) -> char {
        if matches!(ch, '０'..='９') {
            char::from_u32('0' as u32 + ch as u32 - '０' as u32).unwrap_or(ch)
        } else {
            match ch {
                '，' => ',',
                '．' => '.',
                '−' | '－' => '-',
                '＋' => '+',
                c => c,
            }
        }
    }
    let (s, parenthesized) = if let Some(inner) = s
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .or_else(|| s.strip_prefix('（').and_then(|s| s.strip_suffix('）')))
    {
        (inner.trim(), true)
    } else {
        (s, false)
    };
    let unsigned = trim_sign(s);
    let currency = |ch: char| matches!(ch, '$' | '¥' | '￥' | '€' | '£' | '₹' | '₩');
    let s = if let Some(rest) = unsigned.strip_prefix(currency) {
        let rest = rest.trim_start();
        if !parenthesized && unsigned == s {
            trim_sign(rest)
        } else {
            rest
        }
    } else {
        unsigned
    };
    // Count only a small closed set of units; arbitrary suffixes are often IDs.
    let s = [
        "kWh", "kHz", "MHz", "Hz", "kg", "km", "cm", "mm", "ms", "dB", "°C", "亿元", "万元",
        "美元", "元", "万", "亿", "%", "％", "‰",
    ]
    .iter()
    .find_map(|unit| s.strip_suffix(unit))
    .unwrap_or(s)
    .trim_end();
    let normalized: String = s.chars().map(ascii).collect();
    let mut parts = normalized.split(['e', 'E']);
    let Some(mantissa) = parts.next() else {
        return false;
    };
    if let Some(exponent) = parts.next()
        && (!digits(exponent.strip_prefix(['+', '-']).unwrap_or(exponent))
            || parts.next().is_some())
    {
        return false;
    }
    decimal(mantissa)
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn whole(s: &str, separator: Option<char>) -> bool {
    if s.is_empty() {
        return false;
    }
    let mut groups = s.split(|ch: char| {
        matches!(ch, ' ' | '\u{a0}' | '\u{202f}' | '\'' | '’') || separator == Some(ch)
    });
    let first = groups.next().unwrap_or_default();
    let mut grouped = false;
    for group in groups {
        grouped = true;
        if group.len() != 3 || !digits(group) {
            return false;
        }
    }
    digits(first) && (!grouped || first.len() <= 3)
}

fn decimal(s: &str) -> bool {
    let dot = s.rfind('.');
    let comma = s.rfind(',');
    match (dot, comma) {
        (Some(dot), Some(comma)) => {
            let (decimal, separator) = if dot > comma {
                (dot, ',')
            } else {
                (comma, '.')
            };
            whole(&s[..decimal], Some(separator)) && digits(&s[decimal + 1..])
        }
        (Some(at), None) | (None, Some(at)) => {
            let mark = s.as_bytes()[at] as char;
            if s[..at].contains(mark) {
                whole(s, Some(mark))
            } else {
                (at == 0 || whole(&s[..at], None)) && digits(&s[at + 1..])
            }
        }
        (None, None) => whole(s, None),
    }
}

#[derive(Default)]
struct Column {
    observed: usize,
    number: usize,
    text: usize,
    labels: usize,
    wraps: bool,
    identifier: bool,
    code_header: bool,
    coding_context: bool,
    binary_count: usize,
    first_width: u8,
    variable_width: bool,
    leading_zero: bool,
}

impl Column {
    fn data(&self) -> bool {
        !self.identifier && self.number >= 2 && self.number * 5 >= self.observed * 4
    }
    // Variable-length bit strings are compared by their right edges, while
    // fixed-width codes, IDs and mixed identifiers keep the book's alignment.
    fn bit_codes(&self) -> bool {
        self.code_header
            && self.binary_count >= 4
            && self.binary_count == self.observed
            && self.variable_width
            && self.leading_zero
    }
    fn prose(&self) -> bool {
        self.wraps && self.text > self.observed / 2
    }
    fn labels(&self) -> bool {
        self.labels >= 2 && self.labels * 5 >= self.observed * 4
    }
}

pub(super) struct Columns {
    columns: Vec<Column>,
    pending: Vec<(usize, usize, Value)>,
    unified: bool,
}

#[cfg(test)]
mod tests {
    use super::{Column, numeric};

    #[test]
    fn identifies_numeric_values_without_treating_identifiers_as_data() {
        for value in [
            "−12.5%",
            "¥ 1,000",
            "1.234,56",
            "1\u{202f}200",
            "(3.17)",
            "3.2e−8",
            "２０元",
            "0.4 kg",
        ] {
            assert!(numeric(value), "{value}");
        }
        for value in [
            "1953–1977",
            "2026-11-16",
            "Q3",
            "IPv6",
            "12/3",
            "第 2 章",
            "3e++6",
            "2.3.4",
            "42 unknown",
        ] {
            assert!(!numeric(value), "{value}");
        }
    }

    #[test]
    fn an_identifier_column_does_not_become_a_data_column() {
        let mut column = Column {
            observed: 5,
            number: 5,
            ..Default::default()
        };
        assert!(column.data());
        column.identifier = true;
        assert!(!column.data());
    }
}

impl Columns {
    pub(super) fn new(count: usize, unified: bool) -> Self {
        Self {
            columns: (0..count).map(|_| Column::default()).collect(),
            pending: Vec::new(),
            unified,
        }
    }

    pub(super) fn observe(
        &mut self,
        index: usize,
        column: usize,
        cell: &TableCell,
        text: &PreparedText,
    ) {
        if header(cell) && cell.column_span == 1 {
            let label = header_label(cell);
            let stats = &mut self.columns[column];
            stats.identifier |= identifier_header(&label);
            stats.code_header |= matches!(label.as_str(), "code" | "代码" | "代碼");
            stats.coding_context |= matches!(
                label.as_str(),
                "symbol"
                    | "count"
                    | "frequency"
                    | "符号"
                    | "符號"
                    | "次数"
                    | "次數"
                    | "频次"
                    | "頻次"
                    | "频率"
                    | "頻率"
            );
        }
        if structural_cell(cell) {
            return;
        }
        let value = value(cell);
        let stats = &mut self.columns[column];
        match value {
            Value::Empty | Value::Missing => {}
            Value::Number | Value::Bits { .. } => {
                stats.observed += 1;
                stats.number += 1;
                if let Value::Bits {
                    width,
                    leading_zero,
                } = value
                {
                    if stats.binary_count == 0 {
                        stats.first_width = width;
                    }
                    stats.binary_count += 1;
                    stats.variable_width |= width != stats.first_width;
                    stats.leading_zero |= leading_zero;
                }
            }
            Value::Text { short } => {
                stats.observed += 1;
                stats.text += 1;
                stats.labels += usize::from(short);
                stats.wraps |= !stats.wraps && edge_content_lines(text).len() > 1;
            }
            Value::Other => stats.observed += 1,
        }
        let allow = allows_default(
            cell,
            self.unified && matches!(value, Value::Number | Value::Bits { .. } | Value::Missing),
        );
        if allow && !matches!(value, Value::Empty | Value::Other) {
            self.pending.push((index, column, value));
        }
    }

    pub(super) fn apply(self, cells: &mut [PreparedTableCell]) {
        // Description tables often begin with a narrow column of row labels
        // that fit on one line even when their companion descriptions don't.
        let label_column = self.columns.first().is_some_and(Column::labels)
            && self.columns.iter().skip(1).any(Column::prose);
        let coding_table = self.unified && self.columns.iter().any(|c| c.coding_context);
        for (index, column, value) in self.pending {
            let stats = &self.columns[column];
            let alignment = if (stats.data() || coding_table && stats.bit_codes())
                && matches!(value, Value::Number | Value::Bits { .. } | Value::Missing)
            {
                Alignment::Right
            } else if stats.prose() || column == 0 && label_column {
                Alignment::Start
            } else {
                continue;
            };
            // Only recalculate line offsets, keeping the existing wraps,
            // shaping and table width solution.
            Arc::make_mut(&mut cells[index].text.layout)
                .align_table_column(alignment, AlignmentOptions::default());
        }
    }
}
