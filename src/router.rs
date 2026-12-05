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
            .user_agent("Ascension-Dreams/0.2 native-agent")
            .build()?;
        Ok(Self { db, client })
    }

    /// Send a single OpenAI-compatible chat completion using only the key
    /// explicitly attached to this agent. A 429 persists a (provider, model)
    /// cooldown before the request returns.
    pub async fn complete_agent(&self, agent_id: &str, messages: Vec<ChatMessage>) -> Result<Completion> {
        let db = self.db.clone();
        let agent_id = agent_id.to_owned();
        let candidates = task::spawn_blocking(move || db.credentials_for_agent(&agent_id))
            .await.context("read API credentials")??;
        if candidates.is_empty() {
            return Err(anyhow!("No API key is assigned to this agent"));
        }
        let mut saw_cooldown = false;
        for credential in candidates {
            let model = effective_model(&credential.provider, &credential.model);
            let base_url = effective_base_url(&credential);
            if base_url.is_empty() {
                return Err(anyhow!("Configure a base URL for {} before calling it", credential.provider));
            }
            let db = self.db.clone();
            let provider = credential.provider.clone();
            let model_for_state = model.clone();
            let cooldown = task::spawn_blocking(move || db.provider_cooldown(&provider, &model_for_state))
                .await.context("read provider cooldown")??;
            if cooldown > unix_now() {
                saw_cooldown = true;
                continue;
            }

            let endpoint = format!("{}/chat/completions", base_url.trim_end_matches('/'));
            let started = Instant::now();
            let response = self.client
                .post(endpoint)
                .bearer_auth(&credential.secret)
                .json(&json!({ "model": &model, "messages": &messages, "stream": false, "max_tokens": 8192 }))
                .send()
                .await
                .with_context(|| format!("request to {} failed", credential.provider))?;
            let status = response.status();
            let headers = response.headers().clone();
            if status == StatusCode::TOO_MANY_REQUESTS {
                let retry_after = retry_after_seconds(&headers).unwrap_or(30).clamp(5, 3600);
                let until = unix_now().saturating_add(retry_after as i64);
                let detail = json!({"status":429,"retry_after_seconds":retry_after}).to_string();
                let db = self.db.clone();
                let provider_for_write = credential.provider.clone();
                let model_for_write = model.clone();
                task::spawn_blocking(move || db.record_rate_limit(&provider_for_write, &model_for_write, until, 429, &detail))
                    .await.context("persist provider cooldown")??;
                saw_cooldown = true;
                continue;
            }
            if !status.is_success() {
                let response_ms = started.elapsed().as_secs_f64() * 1000.0_f64;
                let details = json!({"status":status.as_u16(),"request_id":header_text(&headers,"x-request-id"),"key_id":credential.id}).to_string();
                let db = self.db.clone();
                let provider_for_write = credential.provider.clone();
                let model_for_write = model.clone();
                task::spawn_blocking(move || db.record_provider_failure(&provider_for_write, &model_for_write, status.as_u16() as i64, response_ms, &details))
                    .await.context("persist provider failure telemetry")??;
                return Err(anyhow!("{} returned HTTP {}", credential.provider, status.as_u16()));
            }
            let payload: Value = response.json().await.context("decode provider response")?;
            let content = payload.pointer("/choices/0/message/content")
                .and_then(Value::as_str).map(str::to_owned)
                .ok_or_else(|| anyhow!("{} response did not contain a completion", credential.provider))?;
            let input_tokens = payload.pointer("/usage/prompt_tokens").and_then(Value::as_i64);
            let output_tokens = payload.pointer("/usage/completion_tokens").and_then(Value::as_i64);
            let response_ms = started.elapsed().as_secs_f64() * 1000.0_f64;
            let requests_remaining = header_i64(&headers, &["x-ratelimit-remaining-requests", "x-ratelimit-remaining"]);
            let requests_limit = header_i64(&headers, &["x-ratelimit-limit-requests", "x-ratelimit-limit"]);
            let tokens_remaining = header_i64(&headers, &["x-ratelimit-remaining-tokens"]);
            let tokens_limit = header_i64(&headers, &["x-ratelimit-limit-tokens"]);
            let details = json!({"status":status.as_u16(),"request_id":header_text(&headers,"x-request-id"),"key_id":credential.id}).to_string();
            let db = self.db.clone();
            let provider_for_write = credential.provider.clone();
            let model_for_write = model.clone();
            task::spawn_blocking(move || db.record_provider_success(
                &provider_for_write, &model_for_write, status.as_u16() as i64, response_ms,
                requests_remaining, requests_limit, tokens_remaining, tokens_limit,
                input_tokens, output_tokens, &details,
            )).await.context("persist provider telemetry")??;
            return Ok(Completion {
                content, provider: credential.provider, model,
                input_tokens, output_tokens, response_ms,
            });
        }
        if saw_cooldown {
            Err(anyhow!("All configured provider/model routes are cooling down"))
        } else {
            Err(anyhow!("No available provider/model route for this agent"))
        }
    }

    pub async fn test_agent(&self, agent_id: &str) -> Result<Completion> {
        self.complete_agent(agent_id, vec![
            ChatMessage { role: "system".into(), content: "Reply with a brief connection confirmation. Do not include secrets.".into() },
            ChatMessage { role: "user".into(), content: "Connection test".into() },
        ]).await
    }

}

fn effective_model(provider: &str, configured: &str) -> String {
    if !configured.trim().is_empty() { return configured.trim().to_owned(); }
    match provider {
        "Gemini" => "gemini-2.0-flash",
        "Groq" => "llama-3.3-70b-versatile",
        "Cloudflare" => "@cf/meta/llama-3.1-8b-instruct",
        "Z.ai" => "glm-4.5-flash",
        "OpenRouter" => "openai/gpt-4o-mini",
        "NVIDIA NIM" => "meta/llama-3.1-8b-instruct",
        "SambaNova" => "Meta-Llama-3.3-70B-Instruct",
        "Freebuff CLI" => "local-model",
        _ => "",
    }.to_owned()
}

fn effective_base_url(credential: &StoredCredential) -> String {
    if !credential.base_url.trim().is_empty() { return credential.base_url.trim_end_matches('/').to_owned(); }
    match credential.provider.as_str() {
        "Gemini" => "https://generativelanguage.googleapis.com/v1beta/openai".to_owned(),
        "Groq" => "https://api.groq.com/openai/v1".to_owned(),
        "Z.ai" => "https://api.z.ai/api/paas/v4".to_owned(),
        "OpenRouter" => "https://openrouter.ai/api/v1".to_owned(),
        "NVIDIA NIM" => "https://integrate.api.nvidia.com/v1".to_owned(),
        "SambaNova" => "https://api.sambanova.ai/v1".to_owned(),
        "Cloudflare" => std::env::var("ASCENSION_CLOUDFLARE_BASE_URL").unwrap_or_default(),
        "Freebuff CLI" => std::env::var("ASCENSION_FREEBUFF_BASE_URL").unwrap_or_default(),
        _ => String::new(),
    }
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

/// Recent Ops messages are context for the next response, not synthetic data.
pub fn chat_context(entries: &[ChatEntry]) -> Vec<ChatMessage> {
    entries.iter().filter(|entry| entry.role == "ceo" || entry.role == "ops").rev().take(12).collect::<Vec<_>>().into_iter().rev().map(|entry| ChatMessage {
        role: if entry.role == "ceo" { "user".to_owned() } else { "assistant".to_owned() },
        content: entry.message.clone(),
    }).collect()
}
