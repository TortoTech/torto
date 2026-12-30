//! Numeric note labels shared by the HTML reader and the note popup.

/// Return the label and the remaining text. Never split a decimal or a section number.
pub fn split_note_number(text: &str) -> Option<(u16, &str)> {
    let text = text.trim_start();
    let text = [
        "Nota ",
        "Note ",
        "Anmerkung ",
        "Примечание ",
        "Прим. ",
        "註",
        "注",
        "注釈",
    ]
    .iter()
    .find_map(|prefix| text.strip_prefix(prefix))
    .unwrap_or(text)
    .trim_start();
    let first = text.chars().next()?;
    if ('①'..='⑳').contains(&first) {
        return Some((
            (first as u16) - ('①' as u16) + 1,
            text[first.len_utf8()..].trim_start(),
        ));
    }
    let closing = match first {
        '[' => Some(']'),
        '【' => Some('】'),
        '(' => Some(')'),
        '（' => Some('）'),
        _ => None,
    };
    let digits = if closing.is_some() {
        text[first.len_utf8()..].trim_start()
    } else {
        text
    };
    let rest = digits.trim_start_matches(note_digit);
    let label = &digits[..digits.len() - rest.len()];
    if label.chars().count() > 4 || label.starts_with(['0', '０']) {
        return None;
    }
    let number = label
        .chars()
        .map(|c| match c {
            '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
            _ => c,
        })
        .collect::<String>()
        .parse()
        .ok()?;
    let tail = if let Some(close) = closing {
        rest.trim_start().strip_prefix(close)?
    } else if let Some(tail) = rest.strip_prefix(['.', '．', '、', ':', '：', ')', '）']) {
        if tail.starts_with(note_digit) {
            return None;
        }
        tail
    } else if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        rest
    } else {
        return None;
    };
    Some((number, tail.trim_start()))
}

/// Repeated typographic markers carry meaning in table cells, e.g. * vs **.
pub fn is_note_symbol(text: &str) -> bool {
    let mut chars = text.trim().chars();
    let Some(first @ ('*' | '†' | '‡' | '§' | '¶' | '＊' | '※')) = chars.next() else {
        return false;
    };
    chars.clone().count() < 4 && chars.all(|c| c == first)
}

fn note_digit(c: char) -> bool {
    c.is_ascii_digit() || ('０'..='９').contains(&c)
}
