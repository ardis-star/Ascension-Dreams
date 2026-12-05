use crate::db::{ChatEntry, Database, StoredCredential};
use anyhow::{anyhow, Context, Result};
use reqwest::{header::HeaderMap, Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::task;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Clone, Debug)]
pub struct Completion {
    pub content: String,
    pub provider: String,
    pub model: String,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub response_ms: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelCatalog {
    pub provider: String,
    pub base_url: String,
    pub default_model: String,
    pub selected_model: String,
    pub models: Vec<ModelOption>,
    pub live: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProviderDetection {
    pub provider: String,
    pub base_url: String,
    pub default_model: String,
}

#[derive(Clone)]
pub struct ProviderRouter {
    db: Database,
    client: Client,
}

impl ProviderRouter {
    pub fn new(db: Database) -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(90))
            .user_agent("Ascension-Dreams/0.3 native-agent")
            .build()?;
        Ok(Self { db, client })
    }

    pub async fn complete_agent(&self, agent_id: &str, messages: Vec<ChatMessage>) -> Result<Completion> {
        let db = self.db.clone();
        let agent_id = agent_id.to_owned();
        let credentials = task::spawn_blocking(move || db.credentials_for_agent(&agent_id))
            .await.context("read API credentials")??;
        if credentials.is_empty() {
            return Err(anyhow!("No enabled API key is assigned to this agent"));
        }

        let mut cooling = false;
        for credential in credentials {
            let model = if credential.model.trim().is_empty() {
                default_model(&credential.provider).to_owned()
            } else {
                credential.model.trim().to_owned()
            };
            if model.is_empty() { return Err(anyhow!("No model is configured for {}", credential.provider)); }
            let base_url = if credential.base_url.trim().is_empty() {
                crate::db::provider_base_url(&credential.provider)
            } else {
                credential.base_url.trim_end_matches('/').to_owned()
            };
            if base_url.is_empty() { return Err(anyhow!("No endpoint is configured for {}", credential.provider)); }

            let db = self.db.clone();
            let provider_for_cooldown = credential.provider.clone();
            let model_for_cooldown = model.clone();
            let cooldown = task::spawn_blocking(move || db.provider_cooldown(&provider_for_cooldown, &model_for_cooldown))
                .await.context("read provider cooldown")??;
            if cooldown > unix_now() {
                cooling = true;
                continue;
            }

            let started = Instant::now();
            let request = if credential.provider == "Anthropic" {
                self.client.post(endpoint(&base_url, "messages"))
                    .header("x-api-key", &credential.secret)
                    .header("anthropic-version", "2023-06-01")
                    .json(&anthropic_payload(&model, &messages))
            } else {
                let mut payload = json!({
                    "model": model.as_str(),
                    "messages": &messages,
                    "stream": false
                });
                if credential.provider == "OpenAI" && model.starts_with('o') {
                    payload["max_completion_tokens"] = json!(8192);
                } else {
                    payload["max_tokens"] = json!(8192);
                }
                self.client.post(endpoint(&base_url, "chat/completions"))
                    .bearer_auth(&credential.secret)
                    .json(&payload)
            };
            let response = match request.send().await {
                Ok(response) => response,
                Err(error) => {
                    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
                    self.record_failure(&credential, &model, 0, elapsed, None).await?;
                    return Err(anyhow!("Request to {} failed: {error}", credential.provider));
                }
            };
            let status = response.status();
            let headers = response.headers().clone();
            if status == StatusCode::TOO_MANY_REQUESTS {
                let elapsed = started.elapsed().as_secs_f64() * 1000.0;
                self.record_failure(&credential, &model, 429, elapsed, Some(&headers)).await?;
                let retry_after = retry_after_seconds(&headers).unwrap_or(30).clamp(5, 3600);
                let until = unix_now().saturating_add(retry_after as i64);
                let details = json!({"status":429,"retry_after_seconds":retry_after}).to_string();
                let db = self.db.clone();
                let provider = credential.provider.clone();
                let model_for_state = model.clone();
                task::spawn_blocking(move || db.record_rate_limit(&provider, &model_for_state, until, 429, &details))
                    .await.context("persist provider cooldown")??;
                cooling = true;
                continue;
            }
            if !status.is_success() {
                let elapsed = started.elapsed().as_secs_f64() * 1000.0;
                self.record_failure(&credential, &model, status.as_u16() as i64, elapsed, Some(&headers)).await?;
                return Err(anyhow!("{} returned HTTP {}", credential.provider, status.as_u16()));
            }

            let payload: Value = match response.json().await {
                Ok(payload) => payload,
                Err(error) => {
                    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
                    self.record_failure(&credential, &model, status.as_u16() as i64, elapsed, Some(&headers)).await?;
                    return Err(anyhow!("Could not decode {} response: {error}", credential.provider));
                }
            };
            let (content, input_tokens, output_tokens) = match parse_completion(&credential.provider, &payload) {
                Ok(value) => value,
                Err(error) => {
                    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
                    self.record_failure(&credential, &model, status.as_u16() as i64, elapsed, Some(&headers)).await?;
                    return Err(error);
                }
            };
            let response_ms = started.elapsed().as_secs_f64() * 1000.0;
            let details = json!({
                "status": status.as_u16(),
                "request_id": header_text(&headers, "x-request-id"),
                "key_id": credential.id
            }).to_string();
            let db = self.db.clone();
            let provider = credential.provider.clone();
            let model_for_write = model.clone();
            let requests_remaining = header_i64(&headers, &["x-ratelimit-remaining-requests", "x-ratelimit-remaining"]);
            let requests_limit = header_i64(&headers, &["x-ratelimit-limit-requests", "x-ratelimit-limit"]);
            let tokens_remaining = header_i64(&headers, &["x-ratelimit-remaining-tokens"]);
            let tokens_limit = header_i64(&headers, &["x-ratelimit-limit-tokens"]);
            task::spawn_blocking(move || db.record_provider_success(
                &provider,
                &model_for_write,
                status.as_u16() as i64,
                response_ms,
                requests_remaining,
                requests_limit,
                tokens_remaining,
                tokens_limit,
                input_tokens,
                output_tokens,
                &details,
            )).await.context("persist provider telemetry")??;
            return Ok(Completion {
                content,
                provider: credential.provider,
                model,
                input_tokens,
                output_tokens,
                response_ms,
            });
        }
        if cooling {
            Err(anyhow!("All configured provider/model routes are cooling down"))
        } else {
            Err(anyhow!("No available provider/model route for this agent"))
        }
    }

    pub async fn test_agent(&self, agent_id: &str) -> Result<Completion> {
        self.complete_agent(agent_id, vec![
            ChatMessage { role: "system".to_owned(), content: "Reply with a brief connection confirmation. Do not include secrets.".to_owned() },
            ChatMessage { role: "user".to_owned(), content: "Connection test".to_owned() },
        ]).await
    }

    async fn record_failure(&self, credential: &StoredCredential, model: &str, status: i64, response_ms: f64, headers: Option<&HeaderMap>) -> Result<()> {
        let details = json!({
            "status": status,
            "request_id": headers.and_then(|map| header_text(map, "x-request-id")),
            "key_id": credential.id
        }).to_string();
        let db = self.db.clone();
        let provider = credential.provider.clone();
        let model = model.to_owned();
        task::spawn_blocking(move || db.record_provider_failure(&provider, &model, status, response_ms, &details))
            .await.context("persist provider failure telemetry")??;
        Ok(())
    }
}

pub fn detect_provider(api_key: &str) -> Option<ProviderDetection> {
    let key = api_key.trim();
    let provider = if key.starts_with("gsk_") {
        "Groq"
    } else if key.starts_with("AIza") {
        "Gemini"
    } else if key.starts_with("sk-ant-") {
        "Anthropic"
    } else if key.starts_with("sk-or-") {
        "OpenRouter"
    } else if key.starts_with("csk-") {
        "Cerebras"
    } else if key.starts_with("sk-") {
        "OpenAI"
    } else {
        return None;
    };
    Some(ProviderDetection {
        provider: provider.to_owned(),
        base_url: crate::db::provider_base_url(provider),
        default_model: default_model(provider).to_owned(),
    })
}

pub fn supported_providers() -> &'static [&'static str] {
    &["Groq", "Gemini", "Anthropic", "OpenRouter", "Cerebras", "OpenAI", "DeepSeek"]
}

pub fn default_model(provider: &str) -> &'static str {
    match provider {
        "Groq" => "llama-3.1-8b-instant",
        "Gemini" => "gemini-2.5-flash",
        "Anthropic" => "claude-sonnet-4-20250514",
        "OpenAI" => "gpt-4o-mini",
        "DeepSeek" => "deepseek-chat",
        "Cerebras" => "llama-3.3-70b",
        "OpenRouter" => "openrouter/auto",
        _ => "",
    }
}

pub fn fallback_models(provider: &str) -> Vec<ModelOption> {
    let models: &[&str] = match provider {
        "Groq" => &["llama-3.1-8b-instant", "meta-llama/llama-4-scout-17b-16e-instruct", "qwen/qwen3-32b", "openai/gpt-oss-120b"],
        "Gemini" => &["gemini-2.5-flash", "gemini-2.5-pro"],
        "Anthropic" => &["claude-sonnet-4-20250514"],
        "OpenAI" => &["gpt-4o-mini", "gpt-4o", "o4-mini"],
        "DeepSeek" => &["deepseek-chat", "deepseek-reasoner"],
        "Cerebras" => &["llama-3.3-70b", "qwen-3-32b"],
        "OpenRouter" => &["openrouter/auto"],
        _ => &[],
    };
    models.iter().map(|id| ModelOption { id: (*id).to_owned(), name: (*id).to_owned() }).collect()
}

pub async fn fetch_models(api_key: &str, provider: &str) -> ModelCatalog {
    let provider = if supported_providers().iter().any(|candidate| *candidate == provider) {
        provider.to_owned()
    } else {
        detect_provider(api_key).map(|value| value.provider).unwrap_or_default()
    };
    let base_url = crate::db::provider_base_url(&provider);
    let default = default_model(&provider).to_owned();
    let fallback = fallback_models(&provider);
    if api_key.trim().len() < 8 || provider.is_empty() {
        return ModelCatalog {
            provider,
            base_url,
            default_model: default.clone(),
            selected_model: default,
            models: fallback,
            live: false,
        };
    }

    let Ok(client) = Client::builder().connect_timeout(Duration::from_secs(5)).timeout(Duration::from_secs(10)).build() else {
        return fallback_catalog(provider, base_url, default, fallback);
    };
    let url = if provider == "Anthropic" {
        format!("{}/models?limit=100", base_url.trim_end_matches('/'))
    } else {
        endpoint(&base_url, "models")
    };
    let mut request = client.get(url);
    if provider == "Anthropic" {
        request = request.header("x-api-key", api_key.trim()).header("anthropic-version", "2023-06-01");
    } else {
        request = request.bearer_auth(api_key.trim());
    }
    let result = async {
        let response = request.send().await.ok()?;
        if !response.status().is_success() { return None; }
        let payload: Value = response.json().await.ok()?;
        let values = payload.get("data").or_else(|| payload.get("models"))?.as_array()?;
        let mut models: Vec<ModelOption> = values.iter().filter_map(|value| {
            let raw = value.get("id").or_else(|| value.get("name"))?.as_str()?;
            let id = if provider == "Gemini" { raw.strip_prefix("models/").unwrap_or(raw) } else { raw };
            if id.trim().is_empty() { return None; }
            let name = value.get("display_name").and_then(Value::as_str).unwrap_or(id);
            Some(ModelOption { id: id.to_owned(), name: name.to_owned() })
        }).collect();
        models.sort_by(|a, b| a.id.cmp(&b.id));
        models.dedup_by(|a, b| a.id == b.id);
        if models.is_empty() { None } else { Some(models) }
    }.await;

    if let Some(models) = result {
        let selected_model = if models.iter().any(|model| model.id == default) {
            default.clone()
        } else {
            models[0].id.clone()
        };
        ModelCatalog { provider, base_url, default_model: default, selected_model, models, live: true }
    } else {
        fallback_catalog(provider, base_url, default, fallback)
    }
}

fn fallback_catalog(provider: String, base_url: String, default: String, models: Vec<ModelOption>) -> ModelCatalog {
    let selected_model = if models.iter().any(|model| model.id == default) {
        default.clone()
    } else {
        models.first().map(|model| model.id.clone()).unwrap_or_else(|| default.clone())
    };
    ModelCatalog { provider, base_url, default_model: default, selected_model, models, live: false }
}

fn anthropic_payload(model: &str, messages: &[ChatMessage]) -> Value {
    let system = messages.iter().filter(|message| message.role == "system").map(|message| message.content.as_str()).collect::<Vec<_>>().join("\n\n");
    let converted: Vec<Value> = messages.iter().filter(|message| message.role != "system").map(|message| {
        let role = if message.role == "assistant" { "assistant" } else { "user" };
        json!({"role": role, "content": message.content})
    }).collect();
    let mut payload = json!({ "model": model, "max_tokens": 8192, "messages": converted });
    if !system.is_empty() { payload["system"] = Value::String(system); }
    payload
}

fn parse_completion(provider: &str, payload: &Value) -> Result<(String, Option<i64>, Option<i64>)> {
    if provider == "Anthropic" {
        let content = payload.pointer("/content/0/text").and_then(Value::as_str)
            .ok_or_else(|| anyhow!("Anthropic response did not contain text content"))?.to_owned();
        let input = payload.pointer("/usage/input_tokens").and_then(Value::as_i64);
        let output = payload.pointer("/usage/output_tokens").and_then(Value::as_i64);
        Ok((content, input, output))
    } else {
        let content = payload.pointer("/choices/0/message/content").and_then(Value::as_str)
            .ok_or_else(|| anyhow!("{} response did not contain a completion", provider))?.to_owned();
        let input = payload.pointer("/usage/prompt_tokens").and_then(Value::as_i64);
        let output = payload.pointer("/usage/completion_tokens").and_then(Value::as_i64);
        Ok((content, input, output))
    }
}

fn endpoint(base_url: &str, suffix: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with(suffix) { trimmed.to_owned() } else { format!("{trimmed}/{suffix}") }
}

fn retry_after_seconds(headers: &HeaderMap) -> Option<u64> {
    headers.get("retry-after")?.to_str().ok()?.parse().ok()
}

fn header_i64(headers: &HeaderMap, names: &[&str]) -> Option<i64> {
    names.iter().find_map(|name| headers.get(*name)?.to_str().ok()?.parse().ok())
}

fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).and_then(|value| value.to_str().ok()).map(str::to_owned)
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64
}

pub fn chat_context(entries: &[ChatEntry]) -> Vec<ChatMessage> {
    entries.iter()
        .filter(|entry| entry.role == "ceo" || entry.role == "ops")
        .rev()
        .take(12)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|entry| ChatMessage {
            role: if entry.role == "ceo" { "user".to_owned() } else { "assistant".to_owned() },
            content: entry.message.clone(),
        })
        .collect()
}
