//! A local or cloud Ollama server: a one-sentence summary for a library entry,
//! the optional cleanup pass over a finished transcript, each asking the model
//! the call names (or the adapter's default), and the listing of installed
//! models ([`installed_models`], [`installed_models_with_auth`], `GET /api/tags`,
//! embedding models hidden).
//! A reply containing `</think>` is cut to the trimmed text after its last
//! occurrence, and an empty remainder is an error.
//! The cleanup request sends Ollama's `format` with the three-field
//! `replacements`/`learned`/`transcript` schema, and `clean` returns the
//! structured reply, so a reply that is not JSON or has no string `transcript`
//! is an error (quoting the start of the reply on unauthenticated local calls;
//! authenticated calls return safe category messages without echoing payloads).
//! Cloud cleanup ([`Ollama::cloud`], [`Ollama::cloud_with_url`]) omits
//! `keep_alive` and accepts an optional single outer ` ``` ` / ` ```json `
//! fence after `</think>` stripping.
//! Local Ollama also keeps the cleanup model loaded ([`Warmer`]):
//! `POST /api/generate` with no prompt and `keep_alive` [`KEEP_ALIVE`] loads
//! it, and `keep_alive` 0 releases it; every local chat request sends
//! [`KEEP_ALIVE`] too, so it never shortens the model's stay.

use std::fmt;
use std::time::Duration;

use scriber_core::cleanup;
use scriber_core::ports::{Cleaner, PortError, Summarizer, fail};
use serde_json::{Value, json};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::warm::Warmer;

/// The Ollama Cloud base URL.
pub const OLLAMA_CLOUD_URL: &str = "https://ollama.com";

/// The cleanup-model prefix that routes cleanup to Ollama Cloud.
pub const OLLAMA_CLOUD_PREFIX: &str = "ollama-cloud:";

/// The keep-alive every local request to Ollama sends.
pub const KEEP_ALIVE: &str = "10m";

/// How often the cleanup model's keep-alive is renewed by default.
pub const KEEP_WARM_INTERVAL: Duration = Duration::from_secs(240);

/// How long loading a model may take, from connecting to the last byte.
pub const WARM_TIMEOUT: Duration = Duration::from_secs(60);

/// The most one release request may take, from connecting to the last byte.
pub const RELEASE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a summary may take, from connecting to the last byte.
pub const SUMMARY_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a transcript's cleanup may take, from connecting to the last
/// byte.
pub const CLEANUP_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a meeting's notes may take at least: a long transcript is read
/// and answered by a local model.
pub const NOTES_TIMEOUT: Duration = Duration::from_secs(600);

/// The context window, in tokens, a meeting's notes ask Ollama for: an
/// hour's transcript (about 12,000 tokens) and its notes fit.
pub const NOTES_CONTEXT: u32 = 32_768;

/// How long listing the installed models may take, from connecting to the
/// last byte.
pub const TAGS_TIMEOUT: Duration = Duration::from_secs(5);

/// What the model is told to do with a transcript.
pub const SYSTEM_PROMPT: &str = "You write a one-sentence summary of a dictated note, at most 15 words, plain text, no quotes, no preamble.";

/// An owned bearer API key whose [`fmt::Debug`] representation is always
/// `[REDACTED]`.
struct ApiKey(String);

impl ApiKey {
    /// Returns `Some` for a non-blank key (preserving its exact bytes), or
    /// `None` when empty or whitespace-only.
    fn new(key: &str) -> Option<Self> {
        (!key.trim().is_empty()).then(|| Self(key.to_string()))
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Ollama's chat API at `url`, asking `model` unless a call names another.
pub struct Ollama {
    url: String,
    model: String,
    timeout: Duration,
    api_key: Option<ApiKey>,
    send_keep_alive: bool,
}

impl Ollama {
    /// The server at `url` (`http://127.0.0.1:11434`), asking `model`, with
    /// [`SUMMARY_TIMEOUT`].
    #[must_use]
    pub fn new(url: &str, model: &str) -> Self {
        Self::with_timeout(url, model, SUMMARY_TIMEOUT)
    }

    /// [`Self::new`] with another timeout.
    #[must_use]
    pub fn with_timeout(url: &str, model: &str, timeout: Duration) -> Self {
        Self {
            url: url.to_string(),
            model: model.to_string(),
            timeout,
            api_key: None,
            send_keep_alive: true,
        }
    }

    /// [`Self::with_timeout`] with an optional bearer API key (empty or
    /// whitespace-only means absent), preserving local `keep_alive` and
    /// bare-JSON cleanup behavior.
    #[must_use]
    pub fn with_api_key(url: &str, model: &str, timeout: Duration, api_key: &str) -> Self {
        Self {
            url: url.to_string(),
            model: model.to_string(),
            timeout,
            api_key: ApiKey::new(api_key),
            send_keep_alive: true,
        }
    }

    /// Ollama Cloud at [`OLLAMA_CLOUD_URL`] asking `model` with
    /// [`CLEANUP_TIMEOUT`], omitting `keep_alive` and sending `api_key` when
    /// non-blank.
    #[must_use]
    pub fn cloud(model: &str, api_key: &str) -> Self {
        Self::cloud_with_url(OLLAMA_CLOUD_URL, model, CLEANUP_TIMEOUT, api_key)
    }

    /// Ollama Cloud at `url` asking `model` within `timeout`, omitting
    /// `keep_alive` and sending `api_key` when non-blank.
    #[must_use]
    pub fn cloud_with_url(url: &str, model: &str, timeout: Duration, api_key: &str) -> Self {
        Self {
            url: url.to_string(),
            model: model.to_string(),
            timeout,
            api_key: ApiKey::new(api_key),
            send_keep_alive: false,
        }
    }
}

/// Builds an HTTP(S) agent configured with native TLS (platform roots) and
/// `timeout` as its global timeout.
fn agent(timeout: Duration) -> ureq::Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(timeout))
        .build()
        .new_agent()
}

/// Maps a transport or HTTP status error, using a safe category without raw
/// transport text or response payloads when `authenticated` is true.
fn map_http<T>(authenticated: bool, result: Result<T, ureq::Error>) -> Result<T, PortError> {
    match result {
        Ok(value) => Ok(value),
        Err(err) if authenticated => {
            if let ureq::Error::StatusCode(code) = err {
                Err(PortError(format!("the server answered with HTTP {code}")))
            } else {
                Err(PortError("the request failed".to_string()))
            }
        }
        Err(err) => Err(fail(err)),
    }
}

/// Parses a JSON response body, returning a safe category without echoing
/// response text when `authenticated` is true.
fn parse_json(authenticated: bool, text: &str) -> Result<Value, PortError> {
    match serde_json::from_str(text) {
        Ok(value) => Ok(value),
        Err(_) if authenticated => {
            Err(PortError("the server reply was not valid JSON".to_string()))
        }
        Err(err) => Err(fail(err)),
    }
}

impl Ollama {
    /// `chosen`, or the default model when it is empty.
    fn model_for<'a>(&'a self, chosen: &'a str) -> &'a str {
        if chosen.is_empty() {
            &self.model
        } else {
            chosen
        }
    }

    /// `model`'s reply to `user` under the `system` prompt: one
    /// non-streaming chat request, thinking off, within the timeout; a reply
    /// containing `</think>` is cut to the trimmed text after its last
    /// occurrence (see `after_think`). An `extra` field goes into the request
    /// as it is: `format` for Ollama's structured output, `options` for the
    /// notes' context window. It waits up to `timeout`.
    fn chat(
        &self,
        model: &str,
        system: &str,
        user: &str,
        extra: Option<(&str, &Value)>,
        timeout: Duration,
    ) -> Result<String, PortError> {
        let url = format!("{}/api/chat", self.url.trim_end_matches('/'));
        let authenticated = self.api_key.is_some();
        let mut body = serde_json::Map::new();
        let base = json!({
            "model": model,
            "stream": false,
            "think": false,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
        });
        if let Value::Object(fields) = base {
            body.extend(fields);
        }
        if self.send_keep_alive {
            let _previous = body.insert("keep_alive".to_string(), Value::from(KEEP_ALIVE));
        }
        if let Some((key, value)) = extra {
            let _previous = body.insert(key.to_string(), value.clone());
        }
        let body = Value::Object(body);
        let agent = agent(timeout);
        let mut request = agent.post(&url).header("Content-Type", "application/json");
        if let Some(key) = &self.api_key {
            request = request.header("Authorization", &format!("Bearer {}", key.as_str()));
        }
        let mut response = map_http(authenticated, request.send(body.to_string()))?;
        let text = map_http(authenticated, response.body_mut().read_to_string())?;
        let reply = parse_json(authenticated, &text)?;
        if reply.get("done_reason").and_then(Value::as_str) == Some("length") {
            return Err(PortError("the reply was cut off".to_string()));
        }
        reply
            .pointer("/message/content")
            .and_then(Value::as_str)
            .ok_or_else(|| PortError("the reply has no message content".to_string()))
            .and_then(after_think)
    }
}

impl Ollama {
    /// One `POST /api/generate` with `body` within `timeout`: any 2xx status
    /// is success, and the reply is read and ignored.
    fn generate(&self, body: &Value, timeout: Duration) -> Result<(), PortError> {
        let url = format!("{}/api/generate", self.url.trim_end_matches('/'));
        let agent = agent(timeout);
        let mut response = agent
            .post(&url)
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .map_err(fail)?;
        let _ignored = response.body_mut().read_to_vec();
        Ok(())
    }
}

impl Warmer for Ollama {
    fn warm(&self, model: &str) -> Result<(), PortError> {
        let body = json!({"model": self.model_for(model), "keep_alive": KEEP_ALIVE});
        self.generate(&body, self.timeout)
    }

    fn release(&self, model: &str) -> Result<(), PortError> {
        let body = json!({"model": self.model_for(model), "keep_alive": 0});
        self.generate(&body, self.timeout.min(RELEASE_TIMEOUT))
    }
}

/// The reply's text after its last `</think>` (trimmed), or the reply unchanged without one.
fn after_think(content: &str) -> Result<String, PortError> {
    match content.rsplit_once("</think>") {
        None => Ok(content.to_string()),
        Some((_, rest)) => {
            let rest = rest.trim();
            if rest.is_empty() {
                Err(PortError(
                    "the reply has nothing after </think>".to_string(),
                ))
            } else {
                Ok(rest.to_string())
            }
        }
    }
}

impl Summarizer for Ollama {
    fn summarize(&self, model: &str, transcript: &str) -> Result<String, PortError> {
        self.chat(
            self.model_for(model),
            SYSTEM_PROMPT,
            transcript,
            None,
            self.timeout,
        )
    }
}

impl Cleaner for Ollama {
    fn clean(&self, model: &str, system: &str, request: &str) -> Result<cleanup::Reply, PortError> {
        let schema = json!({
            "type": "object",
            "properties": {
                "replacements": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "from": {"type": "string"},
                            "to": {"type": "string"},
                        },
                        "required": ["from", "to"],
                    },
                },
                "learned": {"type": "array", "items": {"type": "string"}},
                "transcript": {"type": "string"},
            },
            "required": ["replacements", "learned", "transcript"],
        });
        let content = self.chat(
            self.model_for(model),
            system,
            request,
            Some(("format", &schema)),
            self.timeout,
        )?;
        reply_field(&content, !self.send_keep_alive, self.api_key.is_some())
    }

    /// A meeting's notes: `transcript` as the user turn under `system`, with
    /// a context window of [`NOTES_CONTEXT`] tokens so an hour's transcript
    /// fits, waiting at least [`NOTES_TIMEOUT`].
    fn notes(&self, model: &str, system: &str, transcript: &str) -> Result<String, PortError> {
        let options = json!({"num_ctx": NOTES_CONTEXT});
        self.chat(
            self.model_for(model),
            system,
            transcript,
            Some(("options", &options)),
            self.timeout.max(NOTES_TIMEOUT),
        )
    }
}

/// The array at `key` in `value`, empty when it is absent or not a list of
/// `T`.
fn array_field<T: serde::de::DeserializeOwned>(value: &Value, key: &str) -> Vec<T> {
    serde_json::from_value(value.get(key).cloned().unwrap_or(Value::Null)).unwrap_or_default()
}

/// The first 200 characters of `content`, with an ellipsis when truncated.
fn excerpt(content: &str) -> String {
    let start: String = content.chars().take(200).collect();
    if content.chars().count() > 200 {
        format!("{start}…")
    } else {
        start
    }
}

/// Formats a cleanup reply-parsing error: safe category only when
/// `authenticated`, or with a 200-char excerpt on unauthenticated local calls.
fn reply_error(kind: &str, content: &str, authenticated: bool) -> PortError {
    if authenticated {
        PortError(kind.to_string())
    } else {
        PortError(format!("{kind}: {}", excerpt(content)))
    }
}

/// Trims outer whitespace and, when the trimmed reply starts with ` ``` `,
/// unwraps a single outer fence whose opening line is exactly ` ``` ` or
/// ` ```json ` (ASCII case-insensitive, LF or CRLF), whose closing line is
/// ` ``` ` on its own line, and whose body contains no inner ` ``` `.
fn unwrap_cloud_fence(content: &str) -> Option<&str> {
    let trimmed = content.trim();
    let Some(after_open) = trimmed.strip_prefix("```") else {
        return Some(trimmed);
    };
    let (open_line, rest) = after_open.split_once('\n')?;
    let tag = open_line.strip_suffix('\r').unwrap_or(open_line);
    if !tag.is_empty() && !tag.eq_ignore_ascii_case("json") {
        return None;
    }
    let (inner, close_line) = rest.rsplit_once('\n')?;
    if close_line != "```" || inner.contains("```") {
        return None;
    }
    Some(inner)
}

/// The structured reply in the JSON `content`: the string `transcript` field
/// verbatim, and the two arrays (empty when absent or unusable).
pub(crate) fn reply_field(
    content: &str,
    allow_fence: bool,
    authenticated: bool,
) -> Result<cleanup::Reply, PortError> {
    let body = if allow_fence {
        unwrap_cloud_fence(content)
            .ok_or_else(|| reply_error("the reply is not JSON", content, authenticated))?
    } else {
        content
    };
    let value: Value = serde_json::from_str(body)
        .map_err(|_| reply_error("the reply is not JSON", content, authenticated))?;
    let transcript = value
        .get("transcript")
        .and_then(Value::as_str)
        .ok_or_else(|| reply_error("the reply has no transcript field", content, authenticated))?;
    Ok(cleanup::Reply {
        replacements: array_field(&value, "replacements"),
        learned: array_field(&value, "learned"),
        transcript: transcript.to_string(),
    })
}

/// Whether a `/api/tags` entry is a model that can write text.
fn is_text_model(entry: &Value) -> bool {
    let named_embed = entry
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(|n| n.to_lowercase().contains("embed"));
    let completes = entry
        .get("capabilities")
        .and_then(Value::as_array)
        .is_none_or(|c| c.iter().any(|v| v.as_str() == Some("completion")));
    !named_embed && completes
}

/// The names of the models installed on the Ollama server at `url`
/// (`GET /api/tags`, the API's `ollama list`), sorted and without
/// duplicates, within [`TAGS_TIMEOUT`]. Only models that can generate text are
/// listed: a name containing `embed` (any case) is hidden, and so is an entry
/// whose `capabilities` array lacks `"completion"`; without such an array only
/// the name decides.
///
/// # Errors
///
/// The server cannot be reached, answers with an error status, is too
/// slow, or its reply is not JSON with a `models` list.
pub fn installed_models(url: &str) -> Result<Vec<String>, PortError> {
    installed_models_with_auth(url, None)
}

/// [`installed_models`] with an optional bearer API key (empty or
/// whitespace-only means absent). Authenticated failures report safe error
/// categories without copying raw transport errors or response bodies.
///
/// # Errors
///
/// The server cannot be reached, answers with an error status, is too
/// slow, or its reply is not JSON with a `models` list.
pub fn installed_models_with_auth(
    url: &str,
    api_key: Option<&str>,
) -> Result<Vec<String>, PortError> {
    let url = format!("{}/api/tags", url.trim_end_matches('/'));
    let key = api_key.and_then(ApiKey::new);
    let authenticated = key.is_some();
    let agent = agent(TAGS_TIMEOUT);
    let mut request = agent.get(&url);
    if let Some(key) = &key {
        request = request.header("Authorization", &format!("Bearer {}", key.as_str()));
    }
    let mut response = map_http(authenticated, request.call())?;
    let text = map_http(authenticated, response.body_mut().read_to_string())?;
    let reply = parse_json(authenticated, &text)?;
    let models = reply
        .get("models")
        .and_then(Value::as_array)
        .ok_or_else(|| PortError("the reply has no model list".to_string()))?;
    let mut names: Vec<String> = models
        .iter()
        .filter(|m| is_text_model(m))
        .filter_map(|m| m.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ureq::tls::{RootCerts, TlsProvider};

    use super::{ApiKey, CLEANUP_TIMEOUT, OLLAMA_CLOUD_PREFIX, OLLAMA_CLOUD_URL, Ollama, agent};

    #[test]
    fn agent_configures_native_tls_platform_roots_and_global_timeout() {
        let timeout = Duration::from_secs(17);
        let built = agent(timeout);
        let config = built.config();
        assert_eq!(
            config.tls_config().provider(),
            TlsProvider::NativeTls,
            "native TLS provider"
        );
        let roots = config.tls_config().root_certs();
        assert!(
            matches!(roots, RootCerts::PlatformVerifier),
            "platform root certificates"
        );
        assert_eq!(config.timeouts().global, Some(timeout), "global timeout");
    }

    #[test]
    fn api_key_redacts_in_debug_and_rejects_blank() {
        let key = ApiKey::new(" synthetic-key-123 ").expect("nonblank key");
        assert_eq!(key.as_str(), " synthetic-key-123 ", "bytes preserved");
        let debug = format!("{key:?}");
        assert_eq!(debug, "[REDACTED]", "redacted debug");
        assert!(!debug.contains("synthetic-key-123"), "secret not leaked");
        assert!(ApiKey::new("").is_none(), "empty is absent");
        assert!(ApiKey::new("   \t\r\n").is_none(), "whitespace is absent");
    }

    #[test]
    fn cloud_constructor_uses_cloud_url_timeout_and_no_keep_alive() {
        assert_eq!(OLLAMA_CLOUD_URL, "https://ollama.com", "cloud url");
        assert_eq!(OLLAMA_CLOUD_PREFIX, "ollama-cloud:", "cloud prefix");
        let client = Ollama::cloud("gemma4:31b", "synthetic-cloud-key");
        assert_eq!(client.url, OLLAMA_CLOUD_URL, "default cloud url");
        assert_eq!(client.model, "gemma4:31b", "model");
        assert_eq!(client.timeout, CLEANUP_TIMEOUT, "cleanup timeout");
        assert!(!client.send_keep_alive, "keep_alive omitted for cloud");
        assert_eq!(
            client.api_key.as_ref().map(ApiKey::as_str),
            Some("synthetic-cloud-key"),
            "api key stored"
        );
        let blank = Ollama::cloud("gemma4:31b", " \t ");
        assert!(blank.api_key.is_none(), "blank key normalized to absent");
    }
}
