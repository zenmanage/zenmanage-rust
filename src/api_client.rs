use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue};

use crate::{
    context::Context,
    errors::{Result, ZenmanageError},
    flag::FlagValue,
    types::{MetadataResponse, RulesResponse},
};

const RULES_PATH: &str = "/v1/flag-json";
const MAX_RETRIES: usize = 3;
const RETRY_DELAY_MS: u64 = 100;

#[async_trait]
pub trait RulesApiClient: Send + Sync {
    async fn get_rules(&self) -> Result<RulesResponse>;
    /// `default_value`, when present, is the fallback value the caller used
    /// because the flag couldn't be resolved from rules. It's sent as the
    /// `X-ZEN-DEFAULT-VALUE` header so it can be persisted and shown on the flag
    /// detail page.
    async fn report_usage(
        &self,
        key: &str,
        context: Option<&Context>,
        default_value: Option<&FlagValue>,
    ) -> Result<()>;
}

fn flag_value_to_json(value: &FlagValue) -> serde_json::Value {
    match value {
        FlagValue::Boolean(value) => serde_json::Value::Bool(*value),
        FlagValue::String(value) => serde_json::Value::String(value.clone()),
        FlagValue::Number(value) => serde_json::json!(value),
        FlagValue::Json(value) => value.clone(),
    }
}

/// HTTP API client used by the SDK.
#[derive(Clone, Debug)]
pub struct ApiClient {
    client: reqwest::Client,
    base_url: String,
    headers: HeaderMap,
    enable_usage_reporting: bool,
}

impl ApiClient {
    pub fn new(
        environment_token: &str,
        api_endpoint: &str,
        enable_usage_reporting: bool,
        client_agent: &str,
        sdk_version: &str,
    ) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            "X-ZEN-API-KEY",
            HeaderValue::from_str(environment_token).map_err(|error| {
                ZenmanageError::Configuration(format!("invalid environment token header: {error}"))
            })?,
        );
        headers.insert(
            "X-ZEN-CLIENT-AGENT",
            HeaderValue::from_str(&format!("{client_agent}/{sdk_version}")).map_err(|error| {
                ZenmanageError::Configuration(format!("invalid client agent header: {error}"))
            })?,
        );

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;

        Ok(Self {
            client,
            base_url: api_endpoint.trim_end_matches('/').to_owned(),
            headers,
            enable_usage_reporting,
        })
    }

    async fn get_cdn_url(&self) -> Result<String> {
        let metadata_url = format!("{}{}", self.base_url, RULES_PATH);
        let response = self
            .client
            .get(&metadata_url)
            .headers(self.headers.clone())
            .send()
            .await?;

        if !response.status().is_success() {
            return Err(ZenmanageError::FetchRules {
                message: format!(
                    "metadata request failed with status {}",
                    response.status().as_u16()
                ),
                status_code: Some(response.status().as_u16()),
            });
        }

        let metadata = response.json::<MetadataResponse>().await?;
        if metadata.data.cdn.is_empty() || metadata.data.path.is_empty() {
            return Err(ZenmanageError::InvalidRules(
                "metadata response missing cdn or path".to_owned(),
            ));
        }

        Ok(format!("{}{}", metadata.data.cdn, metadata.data.path))
    }

    fn should_send_context(context: &Context) -> bool {
        !context.is_anonymous()
    }
}

#[async_trait]
impl RulesApiClient for ApiClient {
    async fn get_rules(&self) -> Result<RulesResponse> {
        let mut last_error: Option<ZenmanageError> = None;

        for attempt in 0..MAX_RETRIES {
            if attempt > 0 {
                let delay = RETRY_DELAY_MS * (1 << (attempt - 1));
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }

            match self.get_cdn_url().await {
                Ok(cdn_url) => {
                    let response = self
                        .client
                        .get(cdn_url)
                        .header(ACCEPT, "application/json")
                        .send()
                        .await?;

                    if !response.status().is_success() {
                        last_error = Some(ZenmanageError::FetchRules {
                            message: format!(
                                "cdn request failed with status {}",
                                response.status().as_u16()
                            ),
                            status_code: Some(response.status().as_u16()),
                        });
                        continue;
                    }

                    let payload = response.json::<RulesResponse>().await?;
                    return Ok(payload);
                }
                Err(error) => {
                    last_error = Some(error);
                }
            }
        }

        Err(last_error.unwrap_or_else(|| ZenmanageError::FetchRules {
            message: "failed to fetch rules after retries".to_owned(),
            status_code: None,
        }))
    }

    async fn report_usage(
        &self,
        key: &str,
        context: Option<&Context>,
        default_value: Option<&FlagValue>,
    ) -> Result<()> {
        if !self.enable_usage_reporting {
            return Ok(());
        }

        let mut headers = self.headers.clone();

        if let Some(context) = context
            && Self::should_send_context(context)
        {
            let encoded = serde_json::to_string(context)?;
            headers.insert(
                "X-ZEN-CONTEXT",
                HeaderValue::from_str(&encoded).map_err(|error| {
                    ZenmanageError::Configuration(format!("invalid context header: {error}"))
                })?,
            );
        }

        if let Some(default_value) = default_value {
            let mut payload = serde_json::Map::new();
            payload.insert(key.to_owned(), flag_value_to_json(default_value));
            // Skip the header on encoding failure rather than dropping the whole report.
            if let Ok(encoded) = serde_json::to_string(&payload)
                && let Ok(header_value) = HeaderValue::from_str(&encoded)
            {
                headers.insert("X-ZEN-DEFAULT-VALUE", header_value);
            }
        }

        let url = format!("{}/v1/flags/{}/usage", self.base_url, key);

        // Fire-and-forget semantics in a detached task so usage failures never break evaluation.
        let client = self.client.clone();
        tokio::spawn(async move {
            let _ = client.post(url).headers(headers).send().await;
        });

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
        time::Duration,
    };

    use crate::context::Attribute;

    use super::*;

    #[test]
    fn context_header_is_omitted_for_anonymous_context() {
        assert!(!ApiClient::should_send_context(&Context::default()));
    }

    #[test]
    fn context_header_is_sent_for_identifying_context() {
        let context = Context::single("user", "user-1", Some("User"))
            .add_attribute(Attribute::new("country", vec!["US"]));
        assert!(ApiClient::should_send_context(&context));
    }

    #[test]
    fn flag_value_to_json_converts_boolean() {
        assert_eq!(
            flag_value_to_json(&FlagValue::Boolean(true)),
            serde_json::json!(true)
        );
    }

    #[test]
    fn flag_value_to_json_converts_string() {
        assert_eq!(
            flag_value_to_json(&FlagValue::String("control".to_owned())),
            serde_json::json!("control")
        );
    }

    #[test]
    fn flag_value_to_json_converts_number() {
        assert_eq!(
            flag_value_to_json(&FlagValue::Number(42.0)),
            serde_json::json!(42.0)
        );
    }

    #[test]
    fn flag_value_to_json_converts_json_object() {
        let payload = serde_json::json!({"limit": 5, "enabled": true});
        assert_eq!(
            flag_value_to_json(&FlagValue::Json(payload.clone())),
            payload
        );
    }

    #[test]
    fn flag_value_to_json_converts_json_array() {
        let payload = serde_json::json!([1, 2, 3]);
        assert_eq!(
            flag_value_to_json(&FlagValue::Json(payload.clone())),
            payload
        );
    }

    /// Starts a minimal raw TCP server that captures the first request it
    /// receives and returns it over a channel. No mocking crate needed.
    fn capture_one_request() -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test listener");
        let addr = listener.local_addr().expect("listener address");
        let (tx, rx) = mpsc::channel();

        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                if let Ok(n) = stream.read(&mut buf) {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                    let _ = tx.send(String::from_utf8_lossy(&buf[..n]).to_lowercase());
                }
            }
        });

        (format!("http://{addr}"), rx)
    }

    /// Awaits the captured request off the async executor thread, since the
    /// channel recv is a blocking std call and `report_usage`'s send happens
    /// in a `tokio::spawn`ed task that needs the executor thread free to run.
    async fn recv_request(rx: mpsc::Receiver<String>, timeout: Duration) -> Option<String> {
        tokio::task::spawn_blocking(move || rx.recv_timeout(timeout).ok())
            .await
            .expect("blocking recv task panicked")
    }

    #[tokio::test]
    async fn report_usage_sends_default_value_header() {
        let (endpoint, rx) = capture_one_request();
        let client = ApiClient::new("srv_test", &endpoint, true, "zenmanage-rust", "0.1.0")
            .expect("build client");

        client
            .report_usage("new-ui", None, Some(&FlagValue::Boolean(true)))
            .await
            .expect("report usage");

        let request = recv_request(rx, Duration::from_secs(2))
            .await
            .expect("timed out waiting for usage request");
        assert!(request.contains("x-zen-default-value: {\"new-ui\":true}"));
    }

    #[tokio::test]
    async fn report_usage_sends_non_boolean_default_value_header() {
        let (endpoint, rx) = capture_one_request();
        let client = ApiClient::new("srv_test", &endpoint, true, "zenmanage-rust", "0.1.0")
            .expect("build client");

        client
            .report_usage("num-flag", None, Some(&FlagValue::Number(42.0)))
            .await
            .expect("report usage");

        let request = recv_request(rx, Duration::from_secs(2))
            .await
            .expect("timed out waiting for usage request");
        assert!(request.contains("x-zen-default-value: {\"num-flag\":42.0}"));
    }

    #[tokio::test]
    async fn report_usage_sends_json_default_value_header() {
        let (endpoint, rx) = capture_one_request();
        let client = ApiClient::new("srv_test", &endpoint, true, "zenmanage-rust", "0.1.0")
            .expect("build client");

        client
            .report_usage(
                "config-flag",
                None,
                Some(&FlagValue::Json(serde_json::json!({"limit": 5}))),
            )
            .await
            .expect("report usage");

        let request = recv_request(rx, Duration::from_secs(2))
            .await
            .expect("timed out waiting for usage request");
        assert!(request.contains("x-zen-default-value: {\"config-flag\":{\"limit\":5}}"));
    }

    #[tokio::test]
    async fn report_usage_omits_default_value_header_when_not_provided() {
        let (endpoint, rx) = capture_one_request();
        let client = ApiClient::new("srv_test", &endpoint, true, "zenmanage-rust", "0.1.0")
            .expect("build client");

        client
            .report_usage("new-ui", None, None)
            .await
            .expect("report usage");

        let request = recv_request(rx, Duration::from_secs(2))
            .await
            .expect("timed out waiting for usage request");
        assert!(!request.contains("x-zen-default-value"));
    }

    #[tokio::test]
    async fn report_usage_sends_both_context_and_default_value_headers() {
        let (endpoint, rx) = capture_one_request();
        let client = ApiClient::new("srv_test", &endpoint, true, "zenmanage-rust", "0.1.0")
            .expect("build client");
        let context = Context::single("user", "user-1", None::<String>);

        client
            .report_usage("num-flag", Some(&context), Some(&FlagValue::Number(42.0)))
            .await
            .expect("report usage");

        let request = recv_request(rx, Duration::from_secs(2))
            .await
            .expect("timed out waiting for usage request");
        assert!(request.contains("x-zen-default-value: {\"num-flag\":42.0}"));
        assert!(request.contains("x-zen-context:"));
    }

    #[tokio::test]
    async fn report_usage_disabled_sends_no_request() {
        let (endpoint, rx) = capture_one_request();
        let client = ApiClient::new("srv_test", &endpoint, false, "zenmanage-rust", "0.1.0")
            .expect("build client");

        client
            .report_usage("new-ui", None, Some(&FlagValue::Boolean(true)))
            .await
            .expect("report usage");

        assert!(recv_request(rx, Duration::from_millis(300)).await.is_none());
    }
}
