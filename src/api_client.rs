use std::{fmt::Write as _, time::Duration};

use async_trait::async_trait;
use reqwest::{
    StatusCode, Url,
    header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue},
};
use tokio::sync::watch;

use crate::{
    context::Context,
    errors::{Result, ZenmanageError},
    flag::FlagValue,
    types::{MetadataResponse, RulesResponse},
};

const RULES_PATH: &str = "/v1/flag-json";
const CLIENT_AGENT_HEADER: &str = "X-ZEN-CLIENT-AGENT";
const ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_millis(100);
const RULES_TIMEOUT: Duration = Duration::from_secs(10);
const USAGE_TIMEOUT: Duration = Duration::from_secs(5);

/// The API calls the SDK makes. Implement it to replace the HTTP client, for
/// example in tests.
#[async_trait]
pub trait RulesApiClient: Send + Sync {
    /// Fetches the environment's flags and rules.
    async fn get_rules(&self) -> Result<RulesResponse>;

    /// Records that a flag was evaluated.
    ///
    /// `default_value`, when present, is the fallback the caller supplied for
    /// the flag. It's sent as the `X-ZEN-DEFAULT-VALUE` header so it can be
    /// shown on the flag detail page.
    async fn report_usage(
        &self,
        key: &str,
        context: Option<&Context>,
        default_value: Option<&FlagValue>,
    ) -> Result<()>;

    /// Waits until no usage report is in flight.
    async fn flush_usage(&self) {}
}

fn flag_value_to_json(value: &FlagValue) -> serde_json::Value {
    match value {
        FlagValue::Boolean(value) => serde_json::Value::Bool(*value),
        FlagValue::String(value) => serde_json::Value::String(value.clone()),
        FlagValue::Number(value) => serde_json::json!(value),
        FlagValue::Json(value) => value.clone(),
    }
}

/// Builds a header value from JSON text, writing non-ASCII characters as `\uXXXX`
/// escapes because header values must be ASCII.
fn json_header(json: &str) -> Option<HeaderValue> {
    let mut ascii = String::with_capacity(json.len());
    for ch in json.chars() {
        if (' '..='~').contains(&ch) {
            ascii.push(ch);
        } else {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                // Writing to a String can't fail.
                let _ = write!(ascii, "\\u{unit:04x}");
            }
        }
    }

    HeaderValue::from_str(&ascii).ok()
}

/// Counts a usage report as in flight until it is dropped.
struct InFlight(watch::Sender<usize>);

impl InFlight {
    fn start(counter: &watch::Sender<usize>) -> Self {
        counter.send_modify(|count| *count += 1);
        Self(counter.clone())
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

/// HTTP API client used by the SDK.
#[derive(Clone, Debug)]
pub struct ApiClient {
    client: reqwest::Client,
    base_url: Url,
    headers: HeaderMap,
    client_agent: HeaderValue,
    enable_usage_reporting: bool,
    pending_usage: watch::Sender<usize>,
}

impl ApiClient {
    /// Creates a client that identifies itself as `client_agent/sdk_version`.
    pub fn new(
        environment_token: &str,
        api_endpoint: &str,
        enable_usage_reporting: bool,
        client_agent: &str,
        sdk_version: &str,
    ) -> Result<Self> {
        let base_url = Url::parse(api_endpoint)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .ok_or_else(|| {
                ZenmanageError::Configuration(format!("invalid API endpoint: {api_endpoint}"))
            })?;

        let mut token = HeaderValue::from_str(environment_token).map_err(|error| {
            ZenmanageError::Configuration(format!("invalid environment token header: {error}"))
        })?;
        // Keeps the token out of debug output and HTTP logs.
        token.set_sensitive(true);

        let client_agent = HeaderValue::from_str(&format!("{client_agent}/{sdk_version}"))
            .map_err(|error| {
                ZenmanageError::Configuration(format!("invalid client agent header: {error}"))
            })?;

        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert("X-ZEN-API-KEY", token);
        headers.insert(CLIENT_AGENT_HEADER, client_agent.clone());

        let client = reqwest::Client::builder()
            .build()
            .map_err(|error| ZenmanageError::Network(error.to_string()))?;

        Ok(Self {
            client,
            base_url,
            headers,
            client_agent,
            enable_usage_reporting,
            pending_usage: watch::Sender::new(0),
        })
    }

    fn url(&self, segments: &[&str]) -> Url {
        let mut url = self.base_url.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(segments);
        }
        url
    }

    /// Sends a request up to three times, waiting 100ms and then 200ms.
    /// Connection failures, timeouts and the statuses `retry_status` accepts are
    /// retried; any other response is returned as it is.
    async fn send_with_retry(
        request: reqwest::RequestBuilder,
        retry_status: fn(StatusCode) -> bool,
    ) -> Result<(StatusCode, Vec<u8>)> {
        let mut attempt = 1;

        loop {
            let outcome = match request.try_clone() {
                Some(request) => Self::send_once(request).await,
                None => {
                    return Err(ZenmanageError::Network(
                        "request can't be repeated".to_owned(),
                    ));
                }
            };

            let retryable = match &outcome {
                Ok((status, _)) => retry_status(*status),
                Err(_) => true,
            };

            if !retryable || attempt == ATTEMPTS {
                return outcome;
            }

            tokio::time::sleep(RETRY_DELAY * (1 << (attempt - 1))).await;
            attempt += 1;
        }
    }

    async fn send_once(request: reqwest::RequestBuilder) -> Result<(StatusCode, Vec<u8>)> {
        let network = |error: reqwest::Error| {
            // Only the host: whoever has the address of a rules file can read it, and an app can
            // show this message to its users.
            let host = error
                .url()
                .and_then(Url::host_str)
                .map(|host| format!(" (host: {host})"))
                .unwrap_or_default();
            ZenmanageError::Network(format!("{}{host}", error.without_url()))
        };
        let response = request.send().await.map_err(network)?;
        let status = response.status();
        let body = response.bytes().await.map_err(network)?;

        Ok((status, body.to_vec()))
    }

    /// Fetches `request` and returns the body of a successful response.
    async fn fetch(request: reqwest::RequestBuilder, what: &str) -> Result<Vec<u8>> {
        // A rate limit passes quickly, so a rules request retries it too.
        let (status, body) = Self::send_with_retry(request, |status| {
            status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS
        })
        .await
        .map_err(|error| ZenmanageError::FetchRules {
            message: format!("{what} request failed: {error}"),
            status_code: None,
        })?;

        if !status.is_success() {
            return Err(ZenmanageError::FetchRules {
                message: format!("{what} request failed with status {}", status.as_u16()),
                status_code: Some(status.as_u16()),
            });
        }

        Ok(body)
    }

    async fn get_cdn_url(&self) -> Result<String> {
        let segments: Vec<&str> = RULES_PATH.trim_start_matches('/').split('/').collect();
        let request = self
            .client
            .get(self.url(&segments))
            .headers(self.headers.clone())
            .timeout(RULES_TIMEOUT);
        let body = Self::fetch(request, "metadata").await?;

        let metadata: MetadataResponse = serde_json::from_slice(&body).map_err(|error| {
            ZenmanageError::InvalidRules(format!("invalid metadata response: {error}"))
        })?;
        if metadata.data.cdn.is_empty() || metadata.data.path.is_empty() {
            return Err(ZenmanageError::InvalidRules(
                "metadata response missing cdn or path".to_owned(),
            ));
        }

        Ok(format!(
            "{}/{}",
            metadata.data.cdn.trim_end_matches('/'),
            metadata.data.path.trim_start_matches('/')
        ))
    }

    fn should_send_context(context: &Context) -> bool {
        !context.is_anonymous()
    }
}

#[async_trait]
impl RulesApiClient for ApiClient {
    async fn get_rules(&self) -> Result<RulesResponse> {
        // The CDN request carries no API key: the path itself grants access.
        let request = self
            .client
            .get(self.get_cdn_url().await?)
            .header(ACCEPT, "application/json")
            .header(CLIENT_AGENT_HEADER, self.client_agent.clone())
            .timeout(RULES_TIMEOUT);
        let body = Self::fetch(request, "rules").await?;

        serde_json::from_slice(&body).map_err(|error| {
            ZenmanageError::InvalidRules(format!("invalid rules payload: {error}"))
        })
    }

    async fn report_usage(
        &self,
        key: &str,
        context: Option<&Context>,
        default_value: Option<&FlagValue>,
    ) -> Result<()> {
        if !self.enable_usage_reporting || key.is_empty() {
            return Ok(());
        }

        let mut headers = self.headers.clone();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        // A header that can't be built is left off rather than losing the report.
        if let Some(context) = context
            && Self::should_send_context(context)
            && let Some(value) = json_header(&serde_json::to_string(context)?)
        {
            headers.insert("X-ZEN-CONTEXT", value);
        }

        if let Some(default_value) = default_value {
            let mut payload = serde_json::Map::new();
            payload.insert(key.to_owned(), flag_value_to_json(default_value));
            if let Some(value) = json_header(&serde_json::to_string(&payload)?) {
                headers.insert("X-ZEN-DEFAULT-VALUE", value);
            }
        }

        let request = self
            .client
            .post(self.url(&["v1", "flags", key, "usage"]))
            .headers(headers)
            .body("{}")
            .timeout(USAGE_TIMEOUT);

        // Runs in its own task so reporting never delays or breaks evaluation.
        let in_flight = InFlight::start(&self.pending_usage);
        let key = key.to_owned();
        tokio::spawn(async move {
            let _in_flight = in_flight;
            // A rate-limited report isn't retried: that would add to the load.
            match Self::send_with_retry(request, |status| status.is_server_error()).await {
                Ok((status, _)) if status.is_success() => {}
                Ok((status, _)) => log::debug!(
                    "zenmanage: usage report for \"{key}\" failed with status {}",
                    status.as_u16()
                ),
                Err(error) => {
                    log::debug!("zenmanage: usage report for \"{key}\" failed: {error}")
                }
            }
        });

        Ok(())
    }

    async fn flush_usage(&self) {
        // The sender lives in `self`, so waiting can't fail.
        let _ = self
            .pending_usage
            .subscribe()
            .wait_for(|count| *count == 0)
            .await;
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        context::Attribute,
        test_server::{Reply, TestServer, header},
    };

    use super::*;

    const RULES: &str = r#"{"version":"2026-02-24","flags":[]}"#;

    fn client(endpoint: &str) -> ApiClient {
        ApiClient::new("srv_test", endpoint, true, "zenmanage-rust", "1.2.3").expect("build client")
    }

    fn ok(body: impl Into<String>) -> Reply {
        Reply::Status(200, body.into())
    }

    /// Answers the metadata request, then the CDN request.
    fn serve_rules(base: &str, request: &str) -> Reply {
        if request.starts_with("GET /v1/flag-json ") {
            ok(format!(
                r#"{{"data":{{"cdn":"{base}/","path":"/rules.json"}}}}"#
            ))
        } else {
            ok(RULES)
        }
    }

    async fn report(
        client: &ApiClient,
        key: &str,
        context: Option<&Context>,
        default_value: Option<FlagValue>,
    ) {
        client
            .report_usage(key, context, default_value.as_ref())
            .await
            .expect("report usage");
        client.flush_usage().await;
    }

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
    fn flag_values_become_json() {
        for (value, expected) in [
            (FlagValue::Boolean(true), serde_json::json!(true)),
            (FlagValue::from("control"), serde_json::json!("control")),
            (FlagValue::Number(42.0), serde_json::json!(42.0)),
            (
                FlagValue::Json(serde_json::json!([1, 2])),
                serde_json::json!([1, 2]),
            ),
        ] {
            assert_eq!(flag_value_to_json(&value), expected);
        }
    }

    #[test]
    fn json_headers_stay_ascii_and_keep_their_meaning() {
        let original = serde_json::json!({"name": "José 😀\u{7f}"});

        let value = json_header(&original.to_string()).expect("header");
        let text = value.to_str().expect("ascii");

        assert_eq!(
            serde_json::from_str::<serde_json::Value>(text).unwrap(),
            original
        );
        assert!(text.contains("Jos\\u00e9"));
    }

    #[test]
    fn rejects_an_unusable_endpoint_agent_or_token() {
        for (token, endpoint, agent) in [
            ("srv_test", "api.zenmanage.com", "zenmanage-rust"),
            ("srv_test", "ftp://example.test", "zenmanage-rust"),
            ("srv_\n", "https://example.test", "zenmanage-rust"),
            ("srv_test", "https://example.test", "bad\nagent"),
        ] {
            assert!(ApiClient::new(token, endpoint, true, agent, "1.0.0").is_err());
        }
    }

    #[test]
    fn debug_output_hides_the_token() {
        let client = client("https://example.test");

        assert!(!format!("{client:?}").contains("srv_test"));
    }

    #[test]
    fn keeps_an_endpoint_path_prefix_and_encodes_the_flag_key() {
        let client = client("https://example.test/proxy/");

        assert_eq!(
            client.url(&["v1", "flags", "a/b ?", "usage"]).as_str(),
            "https://example.test/proxy/v1/flags/a%2Fb%20%3F/usage"
        );
    }

    #[tokio::test]
    async fn a_network_error_names_the_host_but_not_the_rules_file() {
        // Nothing listens on port 1.
        let server = TestServer::start(|_, _, _| {
            ok(r#"{"data":{"cdn":"http://127.0.0.1:1/","path":"/private-part/rules.json"}}"#)
        })
        .await;

        let error = client(&server.url).get_rules().await.unwrap_err();

        for text in [error.to_string(), format!("{error:?}")] {
            assert!(text.contains("(host: 127.0.0.1)"), "{text}");
            assert!(!text.contains("private-part"), "{text}");
        }
    }

    #[tokio::test]
    async fn fetches_rules_through_the_cdn_with_the_client_agent() {
        let server = TestServer::start(|base, _, request| serve_rules(base, request)).await;

        let rules = client(&server.url).get_rules().await.expect("rules");

        assert_eq!(rules.version, "2026-02-24");
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            header(&requests[0], "x-zen-api-key").as_deref(),
            Some("srv_test")
        );
        for request in &requests {
            assert_eq!(
                header(request, "x-zen-client-agent").as_deref(),
                Some("zenmanage-rust/1.2.3")
            );
        }
        assert!(requests[1].starts_with("GET /rules.json "));
        assert_eq!(header(&requests[1], "x-zen-api-key"), None);
    }

    #[tokio::test]
    async fn retries_server_errors_and_dropped_connections() {
        let server = TestServer::start(|base, position, request| match position {
            0 => Reply::Status(503, String::new()),
            1 => Reply::Drop,
            3 => Reply::Status(500, String::new()),
            _ => serve_rules(base, request),
        })
        .await;

        client(&server.url).get_rules().await.expect("rules");

        assert_eq!(server.requests().len(), 5);
    }

    #[tokio::test]
    async fn gives_up_after_three_attempts() {
        let server = TestServer::start(|_, _, _| Reply::Status(500, String::new())).await;

        let error = client(&server.url).get_rules().await.unwrap_err();

        assert!(matches!(
            error,
            ZenmanageError::FetchRules {
                status_code: Some(500),
                ..
            }
        ));
        assert_eq!(server.requests().len(), 3);
    }

    #[tokio::test]
    async fn retries_a_rate_limit_on_both_rules_requests() {
        let server = TestServer::start(|base, position, request| match position {
            0 | 2 => Reply::Status(429, String::new()),
            _ => serve_rules(base, request),
        })
        .await;

        client(&server.url).get_rules().await.expect("rules");

        assert_eq!(server.requests().len(), 4);
    }

    #[tokio::test]
    async fn gives_up_on_a_rate_limit_after_three_attempts() {
        let server = TestServer::start(|_, _, _| Reply::Status(429, String::new())).await;

        let error = client(&server.url).get_rules().await.unwrap_err();

        assert!(matches!(
            error,
            ZenmanageError::FetchRules {
                status_code: Some(429),
                ..
            }
        ));
        assert_eq!(server.requests().len(), 3);
    }

    #[tokio::test]
    async fn does_not_retry_a_rejected_request() {
        for status in [401, 403, 404] {
            let server =
                TestServer::start(move |_, _, _| Reply::Status(status, String::new())).await;

            let error = client(&server.url).get_rules().await.unwrap_err();

            assert!(matches!(
                error,
                ZenmanageError::FetchRules {
                    status_code: Some(code),
                    ..
                } if code == status
            ));
            assert_eq!(server.requests().len(), 1, "status {status}");
        }
    }

    #[tokio::test]
    async fn reports_a_connection_failure_without_a_status() {
        let server = TestServer::start(|_, _, _| Reply::Drop).await;

        let error = client(&server.url).get_rules().await.unwrap_err();

        assert!(matches!(
            error,
            ZenmanageError::FetchRules {
                status_code: None,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn rejects_unreadable_metadata_and_rules() {
        for (metadata, rules) in [
            ("nonsense", RULES),
            (r#"{"data":{"cdn":"","path":""}}"#, RULES),
            ("", "nonsense"),
        ] {
            let server = TestServer::start(move |base, _, request| {
                if request.starts_with("GET /v1/flag-json ") && !metadata.is_empty() {
                    ok(metadata)
                } else if request.starts_with("GET /v1/flag-json ") {
                    serve_rules(base, request)
                } else {
                    ok(rules)
                }
            })
            .await;

            let error = client(&server.url).get_rules().await.unwrap_err();

            assert!(
                matches!(error, ZenmanageError::InvalidRules(_)),
                "{error:?}"
            );
        }
    }

    #[tokio::test]
    async fn usage_report_carries_the_agent_context_and_default() {
        let server = TestServer::start(|_, _, _| ok("")).await;
        let context = Context::single("user", "user-1", Some("Zoë"));

        report(
            &client(&server.url),
            "num-flag",
            Some(&context),
            Some(FlagValue::Number(42.0)),
        )
        .await;

        let request = &server.requests()[0];
        assert!(request.starts_with("POST /v1/flags/num-flag/usage "));
        assert_eq!(
            header(request, "x-zen-client-agent").as_deref(),
            Some("zenmanage-rust/1.2.3")
        );
        assert_eq!(
            header(request, "x-zen-default-value").as_deref(),
            Some(r#"{"num-flag":42.0}"#)
        );
        let sent: Context =
            serde_json::from_str(&header(request, "x-zen-context").expect("context")).unwrap();
        assert_eq!(sent, context);
        assert!(request.ends_with("\r\n\r\n{}"));
    }

    #[tokio::test]
    async fn usage_report_omits_headers_it_has_nothing_for() {
        let server = TestServer::start(|_, _, _| ok("")).await;

        report(
            &client(&server.url),
            "new-ui",
            Some(&Context::default()),
            None,
        )
        .await;

        let request = &server.requests()[0];
        assert_eq!(header(request, "x-zen-context"), None);
        assert_eq!(header(request, "x-zen-default-value"), None);
    }

    #[tokio::test]
    async fn usage_report_retries_server_errors_only() {
        for (status, attempts) in [(502, 3), (400, 1), (429, 1)] {
            let server =
                TestServer::start(move |_, _, _| Reply::Status(status, String::new())).await;

            report(&client(&server.url), "new-ui", None, None).await;

            assert_eq!(server.requests().len(), attempts, "status {status}");
        }
    }

    #[tokio::test]
    async fn reporting_does_not_wait_for_the_api() {
        let server = TestServer::start(|_, _, _| Reply::Slow(Duration::from_millis(500))).await;
        let client = client(&server.url);

        let started = std::time::Instant::now();
        client
            .report_usage("new-ui", None, None)
            .await
            .expect("report usage");
        assert!(started.elapsed() < Duration::from_millis(250));

        client.flush_usage().await;
        assert!(started.elapsed() >= Duration::from_millis(500));
    }

    #[tokio::test]
    async fn disabled_reporting_and_empty_keys_send_nothing() {
        let server = TestServer::start(|_, _, _| ok("")).await;
        let disabled =
            ApiClient::new("srv_test", &server.url, false, "zenmanage-rust", "1.2.3").unwrap();

        report(&disabled, "new-ui", None, None).await;
        report(&client(&server.url), "", None, None).await;

        assert!(server.requests().is_empty());
    }
}
