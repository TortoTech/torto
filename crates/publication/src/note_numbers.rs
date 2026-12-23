//! Numeric note labels shared by the HTML reader and the note popup.

/// Return the label and the remaining text. Never split a decimal or a section number.
pub fn split_note_number(text: &str) -> Option<(u16, &str)> {
    let text = text.trim_start();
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
    let rest = digits.trim_start_matches(|c: char| c.is_ascii_digit());
    let label = &digits[..digits.len() - rest.len()];
    if label.len() > 4 || label.starts_with('0') {
        return None;
    }
    let number = label.parse().ok()?;
    let tail = if let Some(close) = closing {
        rest.trim_start().strip_prefix(close)?
    } else if let Some(tail) = rest.strip_prefix(['.', '．', '、', ':', '：', ')', '）']) {
        if tail.starts_with(|c: char| c.is_ascii_digit()) {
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
