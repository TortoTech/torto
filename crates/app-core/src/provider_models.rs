use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

fn provider_models_cache_path(root: &Path) -> PathBuf {
    root.join("provider-models-cache.json")
}

pub fn load_provider_models_cache(root: &Path) -> HashMap<String, Vec<String>> {
    std::fs::read(provider_models_cache_path(root))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save_provider_models_cache(
    root: &Path,
    provider_id: &str,
    models: &[String],
) -> std::io::Result<()> {
    let mut cache = load_provider_models_cache(root);
    cache.insert(provider_id.to_owned(), models.to_vec());
    crate::persistence::write_json_atomic(&provider_models_cache_path(root), &cache)
}

#[derive(Clone)]
pub struct ProviderModelsRequest {
    pub provider_id: String,
    pub kind: crate::plugins::AiProviderKind,
    pub base_url: String,
    pub api_key: String,
}

#[derive(Deserialize)]
struct ModelsResponse {
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
}

pub fn validate_provider_url(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url.trim()).map_err(|_| "服务地址格式无效".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err("请输入有效的 HTTP 或 HTTPS 服务地址".into());
    }
    Ok(())
}

fn sensitive_key(key: &str) -> Result<reqwest::header::HeaderValue, String> {
    let mut value = reqwest::header::HeaderValue::from_str(key.trim())
        .map_err(|_| "API 密钥格式无效".to_owned())?;
    value.set_sensitive(true);
    Ok(value)
}

pub async fn fetch_provider_models(request: &ProviderModelsRequest) -> Result<Vec<String>, String> {
    use crate::plugins::AiProviderKind as P;
    validate_provider_url(&request.base_url)?;
    let base = request.base_url.trim().trim_end_matches('/');
    let url = match request.kind {
        P::Anthropic => format!("{}/v1/models", base.trim_end_matches("/v1")),
        P::Gemini => format!("{}/v1beta/models", base.trim_end_matches("/v1beta")),
        P::Ollama => format!("{}/api/tags", base.trim_end_matches("/api")),
        _ => models_url(base)?,
    };
    let client = crate::http::model_client_builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|error| format!("创建模型请求失败：{error}"))?;
    let mut models = Vec::new();
    let mut cursor = None;
    let mut seen_cursors = std::collections::HashSet::new();
    for _ in 0..32 {
        let mut builder = client.get(&url);
        match request.kind {
            P::Anthropic => {
                builder = builder
                    .header("x-api-key", sensitive_key(&request.api_key)?)
                    .header("anthropic-version", "2023-06-01");
                if let Some(cursor) = &cursor {
                    builder = builder.query(&[("after_id", cursor)]);
                }
            }
            P::Gemini => {
                builder = builder.header("x-goog-api-key", sensitive_key(&request.api_key)?);
                if let Some(cursor) = &cursor {
                    builder = builder.query(&[("pageToken", cursor)]);
                }
            }
            _ => {
                if !request.api_key.trim().is_empty() {
                    builder = builder.bearer_auth(request.api_key.trim());
                }
            }
        }
        let mut response = builder
            .send()
            .await
            .map_err(|e| format!("获取模型失败：{e}；也可以手动填写模型 ID"))?;
        let status = response.status();
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("读取模型响应失败：{e}"))?
        {
            if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
                return Err("模型列表超过 4 MiB；请手动填写模型 ID".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let body = String::from_utf8(bytes).map_err(|e| format!("模型响应不是 UTF-8：{e}"))?;
        if !status.is_success() {
            return Err(format!(
                "获取模型失败：HTTP {status} · {}；可手动填写模型 ID",
                clipped_error_detail(&body)
            ));
        }
        let payload: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| format!("模型列表无效：{e}"))?;
        models.extend(parse_provider_models(request.kind, &payload)?);
        if models.len() > 4096 {
            return Err("模型数量超过 4096；请手动填写模型 ID".into());
        }
        cursor = match request.kind {
            P::Anthropic if payload["has_more"] == true => {
                payload["last_id"].as_str().map(str::to_owned)
            }
            P::Gemini => payload["nextPageToken"].as_str().map(str::to_owned),
            _ => None,
        };
        if cursor
            .as_ref()
            .is_none_or(|c| c.is_empty() || !seen_cursors.insert(c.clone()))
        {
            break;
        }
    }
    models.sort_by_key(|m| m.to_lowercase());
    models.dedup();
    Ok(models)
}

fn parse_provider_models(
    kind: crate::plugins::AiProviderKind,
    payload: &serde_json::Value,
) -> Result<Vec<String>, String> {
    use crate::plugins::AiProviderKind as P;
    match kind {
        P::Gemini | P::Ollama => {
            let entries = payload["models"].as_array().ok_or("模型列表缺少 models")?;
            Ok(entries
                .iter()
                .filter(|m| {
                    kind != P::Gemini
                        || m["supportedGenerationMethods"]
                            .as_array()
                            .is_none_or(|methods| methods.iter().any(|v| v == "generateContent"))
                })
                .filter_map(|m| m["name"].as_str())
                .map(|name| name.strip_prefix("models/").unwrap_or(name).to_owned())
                .collect())
        }
        _ => parse_models_response(&payload.to_string()),
    }
}
fn clipped_error_detail(detail: &str) -> String {
    const MAX_CHARS: usize = 240;
    if detail.chars().count() <= MAX_CHARS {
        return detail.to_owned();
    }
    let end = detail
        .char_indices()
        .nth(MAX_CHARS)
        .map_or(detail.len(), |(index, _)| index);
    format!("{}…", &detail[..end])
}

fn models_url(base_url: &str) -> Result<String, String> {
    let mut base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("API 地址不能为空".into());
    }
    if !base.starts_with("https://") && !base.starts_with("http://") {
        return Err("API 地址必须使用 http:// 或 https://".into());
    }
    if let Some(prefix) = base.strip_suffix("/chat/completions") {
        base = prefix.trim_end_matches('/');
    }
    if base.ends_with("/models") {
        Ok(base.to_owned())
    } else {
        Ok(format!("{base}/models"))
    }
}

fn parse_models_response(body: &str) -> Result<Vec<String>, String> {
    let response: ModelsResponse =
        serde_json::from_str(body).map_err(|error| format!("模型接口响应格式无效：{error}"))?;
    let mut models = response
        .data
        .into_iter()
        .map(|model| model.id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .collect::<Vec<_>>();
    models.sort_by(|left, right| {
        left.to_lowercase()
            .cmp(&right.to_lowercase())
            .then_with(|| left.cmp(right))
    });
    models.dedup();
    Ok(models)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    #[test]
    fn model_list_credentials_are_sensitive_and_stay_on_the_provider_origin() {
        assert!(sensitive_key("fixture-key").unwrap().is_sensitive());
        let origin = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", origin.local_addr().unwrap());
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        other.set_nonblocking(true).unwrap();
        let target = other.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            use std::io::{BufRead, BufReader};
            let headers = BufReader::new(&socket)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>();
            assert!(headers[0].starts_with("GET /v1beta/models HTTP/"));
            assert!(
                headers
                    .iter()
                    .any(|line| line.eq_ignore_ascii_case("x-goog-api-key: fixture-key"))
            );
            write!(socket, "HTTP/1.1 302 Found\r\nLocation: http://{target}/models\r\nContent-Length: 0\r\n\r\n").unwrap();
        });
        let request = ProviderModelsRequest {
            provider_id: "test".into(),
            kind: crate::plugins::AiProviderKind::Gemini,
            base_url,
            api_key: "fixture-key".into(),
        };
        let error = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(fetch_provider_models(&request))
            .unwrap_err();
        server.join().unwrap();
        assert!(error.contains("302"));
        assert!(!error.contains("fixture-key"));
        assert_eq!(
            other.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn native_model_lists_keep_chat_models_and_local_names() {
        use crate::plugins::AiProviderKind as P;
        use serde_json::json;
        assert_eq!(
            parse_provider_models(
                P::Gemini,
                &json!({"models":[
                    {"name":"models/gemini-chat","supportedGenerationMethods":["generateContent"]},
                    {"name":"models/embedding","supportedGenerationMethods":["embedContent"]}
                ]})
            )
            .unwrap(),
            vec!["gemini-chat"]
        );
        assert_eq!(
            parse_provider_models(P::Ollama, &json!({"models":[{"name":"qwen3:8b"}]})).unwrap(),
            vec!["qwen3:8b"]
        );
        assert_eq!(
            parse_provider_models(
                P::Anthropic,
                &json!({"data":[{"id":"claude-test"}],"has_more":false})
            )
            .unwrap(),
            vec!["claude-test"]
        );
    }

    #[test]
    fn models_endpoint_is_normalized_from_common_base_urls() {
        assert_eq!(
            models_url("https://example.com/v1").unwrap(),
            "https://example.com/v1/models"
        );
        assert_eq!(
            models_url("https://example.com/v1/chat/completions/").unwrap(),
            "https://example.com/v1/models"
        );
        assert_eq!(
            models_url("https://example.com/v1/models/").unwrap(),
            "https://example.com/v1/models"
        );
    }

    #[test]
    fn model_ids_are_trimmed_deduplicated_and_sorted() {
        let models = parse_models_response(
            r#"{"data":[{"id":" zeta "},{"id":"Alpha"},{"id":""},{"id":"Alpha"}]}"#,
        )
        .unwrap();
        assert_eq!(models, ["Alpha", "zeta"]);
    }

    #[test]
    fn fetch_uses_models_path_and_bearer_authentication() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("GET /v1/models HTTP/1.1"));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("authorization: bearer secret")
            );
            let body = r#"{"data":[{"id":"model-b"},{"id":"model-a"}]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let request = ProviderModelsRequest {
            kind: crate::plugins::AiProviderKind::Custom,
            provider_id: "provider".into(),
            base_url: format!("http://{address}/v1/chat/completions"),
            api_key: "secret".into(),
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let models = runtime.block_on(fetch_provider_models(&request)).unwrap();
        server.join().unwrap();
        assert_eq!(models, ["model-a", "model-b"]);
    }
}
