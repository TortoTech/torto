//! One closed choice per candidate, independent of its code verdict.
use super::*;

const LANGUAGES: &[(&str, &str)] = &[
    ("java", "Java"),
    ("cs", "C#"),
    ("cpp", "C++"),
    ("c", "C"),
    ("py", "Python"),
    ("js", "JavaScript"),
    ("rs", "Rust"),
    ("go", "Go"),
    ("rb", "Ruby"),
    ("php", "PHP"),
    ("sh", "Shell"),
    ("sql", "SQL"),
    ("html", "HTML"),
    ("xml", "XML"),
    ("css", "CSS"),
    ("json", "JSON"),
];

pub(super) fn question(target: &str) -> Value {
    let mut criteria = serde_json::Map::new();
    for &(token, name) in LANGUAGES {
        criteria.insert(token.into(), json!(name));
    }
    criteria.insert("other".into(), json!("非代码、其他语言或无法确定"));
    json!({
        "type": "choice",
        "instructions": format!("只根据 {target} 的 target 选择其编程语言。非代码、不支持或语法不足以确定选 other。"),
        "criteria": criteria
    })
}

/// A valid abstention can be cached. Missing or malformed choices must not
/// invalidate a positive code verdict, or be stored as a permanent abstention.
pub(super) fn selected(answer: &Value) -> Result<Option<String>, ()> {
    if answer["type"] != "choice" {
        return Err(());
    }
    let token = answer["choice"].as_str().ok_or(())?;
    let confidence = answer["confidence"]
        .as_f64()
        .filter(|c| (0.0..=1.0).contains(c))
        .ok_or(())?;
    if token == "other" {
        return Ok(None);
    }
    if !LANGUAGES.iter().any(|&(key, _)| key == token) {
        return Err(());
    }
    Ok((confidence >= YES).then(|| token.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_menu_matches_available_grammars() {
        let syntax = syntect::parsing::SyntaxSet::load_defaults_newlines();
        let q = question("code_0");
        let options = q["criteria"].as_object().unwrap();
        assert_eq!(options.len(), 17);
        assert!(options.contains_key("other"));
        for &(token, name) in LANGUAGES {
            assert_eq!(options[token], name);
            assert!(syntax.find_syntax_by_token(token).is_some(), "{token}");
        }
    }

    #[test]
    fn confidence_alone_controls_highlighting_for_known_languages() {
        let choice =
            |token, confidence| json!({"type":"choice","choice":token,"confidence":confidence});
        assert_eq!(selected(&choice("java", 0.8)), Ok(Some("java".into())));
        assert_eq!(selected(&choice("js", 0.79)), Ok(None));
        assert_eq!(selected(&choice("other", 1.0)), Ok(None));
        assert!(selected(&choice("unlisted", 0.99)).is_err());
        assert!(selected(&choice("java", 1.01)).is_err());
        assert!(selected(&json!({"type":"choice","choice":"java"})).is_err());
        assert!(selected(&Value::Null).is_err());
    }
}
