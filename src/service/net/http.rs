//! Shared transport for idempotent market-data GETs. Provider parsing and rate limits
//! remain at their call sites; this only bounds network work and classifies failures.

use super::agent::FollowingAgent;
use crate::i18n::tr;
use std::sync::LazyLock;
use std::time::Duration;
use ureq::http::Response;

const TIMEOUT: Duration = Duration::from_secs(12);
const MAX_BODY_BYTES: u64 = 8 * 1024 * 1024;
/// A refusal's body is a sentence or a small JSON, not a page.
const REFUSAL_BYTES: u64 = 4 * 1024;

static AGENT: LazyLock<FollowingAgent> = LazyLock::new(|| {
    FollowingAgent::new(|config| {
        config
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
    })
});

/// Something that sends a GET: the shared agent, which follows redirects hop by hop under the
/// proxy setting (`FollowingAgent::get_following`), or a plain agent.
trait Get {
    fn get_url(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<Response<ureq::Body>, ureq::Error>;
}

impl Get for FollowingAgent {
    fn get_url(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<Response<ureq::Body>, ureq::Error> {
        self.get_following(url, headers)
    }
}

impl Get for ureq::Agent {
    fn get_url(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<Response<ureq::Body>, ureq::Error> {
        let mut request = self.get(url);
        for &(name, value) in headers {
            request = request.header(name, value);
        }
        request.call()
    }
}

/// Something that sends a POST with a body. A signed write goes to the host it is addressed to and
/// follows no redirect: a key signed for one service must not be handed to wherever it points.
trait Post {
    fn post_url(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<Response<ureq::Body>, ureq::Error>;
}

impl Post for FollowingAgent {
    fn post_url(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<Response<ureq::Body>, ureq::Error> {
        let agent = self.get_for(url);
        let mut request = agent.post(url);
        for &(name, value) in headers {
            request = request.header(name, value);
        }
        request.send(body)
    }
}

impl Post for ureq::Agent {
    fn post_url(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<Response<ureq::Body>, ureq::Error> {
        let mut request = self.post(url);
        for &(name, value) in headers {
            request = request.header(name, value);
        }
        request.send(body)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Retry {
    /// The caller owns backoff, or another request would exceed a provider's limit.
    Never,
    /// One extra attempt for transport failures and 408/425/429/5xx responses.
    Transient,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("HTTP {0}")]
    Status(u16),
    /// A refusal whose body was kept: an exchange explains itself there, and a person reading
    /// "HTTP 401" alone cannot tell a wrong key from a wrong signature.
    #[error("HTTP {code}: {body}")]
    Refused { code: u16, body: String },
    #[error("{}", body_too_large(.0))]
    BodyTooLarge(u64),
    #[error("{0}")]
    Network(String),
}

fn body_too_large(limit: &u64) -> String {
    tr!("response exceeds {limit} bytes", limit = limit)
}

impl Error {
    /// A failure that asking again may not repeat: the transport failed, or the server said it
    /// was busy or broken (408, 425, 429, 5xx). A refusal of this request (4xx) or a body too big
    /// is not.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Status(408 | 425 | 429 | 500..=599)
                | Self::Network(_)
                | Self::Refused {
                    code: 408 | 425 | 429 | 500..=599,
                    ..
                }
        )
    }
}

pub fn get_text(url: &str, headers: &[(&str, &str)], retry: Retry) -> Result<String, Error> {
    get_text_with_limit(url, headers, retry, MAX_BODY_BYTES)
}

/// [`get_text`] for a signed request: a 4xx keeps its body, because an exchange explains a refusal
/// there ("invalid API key", "error sign") and the status alone does not.
pub fn get_text_keeping_refusal(
    url: &str,
    headers: &[(&str, &str)],
    retry: Retry,
) -> Result<String, Error> {
    fetch(
        &*AGENT,
        url,
        headers,
        retry,
        true,
        std::thread::sleep,
        |body| body.with_config().limit(MAX_BODY_BYTES).read_to_string(),
    )
}

pub fn head_status(url: &str) -> Result<u16, Error> {
    AGENT
        .head_following(url)
        .map(|response| response.status().as_u16())
        .map_err(|error| Error::Network(error.to_string()))
}

/// For known large endpoints, such as Kalshi's unpaginated series catalog.
pub fn get_text_with_limit(
    url: &str,
    headers: &[(&str, &str)],
    retry: Retry,
    max_body_bytes: u64,
) -> Result<String, Error> {
    get_with(
        &*AGENT,
        url,
        headers,
        retry,
        max_body_bytes,
        std::thread::sleep,
    )
}

fn retry_delay(retry_after: Option<&str>, attempt: usize, random: u32) -> Duration {
    if let Some(seconds) = retry_after.and_then(|value| value.trim().parse::<u64>().ok()) {
        return Duration::from_secs(seconds.min(5));
    }
    let base_ms = 250_u64.saturating_mul(1_u64 << attempt.min(4));
    let jitter = 75 + u64::from(random % 51); // 75–125% of the base delay.
    Duration::from_millis(base_ms * jitter / 100)
}

fn jitter_seed() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos())
}

fn get_with(
    agent: &impl Get,
    url: &str,
    headers: &[(&str, &str)],
    retry: Retry,
    max_body_bytes: u64,
    sleep: impl Fn(Duration),
) -> Result<String, Error> {
    fetch(agent, url, headers, retry, false, sleep, |body| {
        body.with_config().limit(max_body_bytes).read_to_string()
    })
}

/// A GET that returns the body as bytes, for images. `max_body_bytes` bounds what is read.
pub fn get_bytes(url: &str, max_body_bytes: u64) -> Result<Vec<u8>, Error> {
    fetch(
        &*AGENT,
        url,
        &[],
        Retry::Transient,
        false,
        std::thread::sleep,
        |body| body.with_config().limit(max_body_bytes).read_to_vec(),
    )
}

/// The request loop shared by every request: retry classification and `Retry-After` live here, the
/// caller only says how to send once and how to read a successful body.
fn fetch<T>(
    agent: &impl Get,
    url: &str,
    headers: &[(&str, &str)],
    retry: Retry,
    keep_refusal: bool,
    sleep: impl Fn(Duration),
    read: impl Fn(&mut ureq::Body) -> Result<T, ureq::Error>,
) -> Result<T, Error> {
    attempt(
        retry,
        keep_refusal,
        sleep,
        || agent.get_url(url, headers),
        read,
    )
}

/// [`fetch`] for a POST with a JSON body: the same attempts, the same retry classification.
fn fetch_post<T>(
    agent: &impl Post,
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
    retry: Retry,
    sleep: impl Fn(Duration),
    read: impl Fn(&mut ureq::Body) -> Result<T, ureq::Error>,
) -> Result<T, Error> {
    attempt(
        retry,
        false,
        sleep,
        || agent.post_url(url, headers, body),
        read,
    )
}

fn attempt<T>(
    retry: Retry,
    keep_refusal: bool,
    sleep: impl Fn(Duration),
    mut send: impl FnMut() -> Result<Response<ureq::Body>, ureq::Error>,
    read: impl Fn(&mut ureq::Body) -> Result<T, ureq::Error>,
) -> Result<T, Error> {
    let attempts = if retry == Retry::Transient { 2 } else { 1 };
    for attempt_index in 0..attempts {
        let (result, retry_after) = match send() {
            Ok(mut response) => {
                let status = response.status().as_u16();
                if status >= 400 {
                    let retry_after = response
                        .headers()
                        .get("retry-after")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    // A refusal worth reading: bounded, one line, the exchange's own words.
                    let refusal = keep_refusal.then(|| {
                        response
                            .body_mut()
                            .with_config()
                            .limit(REFUSAL_BYTES)
                            .read_to_string()
                            .map(|body| {
                                body.split_whitespace()
                                    .collect::<Vec<_>>()
                                    .join(" ")
                                    .chars()
                                    .take(300)
                                    .collect::<String>()
                            })
                            .ok()
                            .filter(|body| !body.is_empty())
                    });
                    let failure = match refusal {
                        Some(Some(body)) => Error::Refused { code: status, body },
                        _ => Error::Status(status),
                    };
                    (Err(failure), retry_after)
                } else {
                    let body = read(response.body_mut()).map_err(|error| match error {
                        ureq::Error::BodyExceedsLimit(limit) => Error::BodyTooLarge(limit),
                        other => Error::Network(other.to_string()),
                    });
                    (body, None)
                }
            }
            Err(ureq::Error::StatusCode(code)) => (Err(Error::Status(code)), None),
            Err(error) => (Err(Error::Network(error.to_string())), None),
        };
        let should_retry = result.as_ref().err().is_some_and(Error::is_transient);
        if attempt_index + 1 == attempts || !should_retry {
            return result;
        }
        sleep(retry_delay(
            retry_after.as_deref(),
            attempt_index,
            jitter_seed(),
        ));
    }
    unreachable!("at least one attempt")
}

/// A POST of a JSON body, for a signed write (an order, its cancellation). The caller owns the
/// headers, the signature among them; `body` is sent exactly as given, because that is what the
/// signature covers. The answer comes back as text whatever its `retCode` says: the exchange
/// reports a refusal with HTTP 200, and the caller reads its own code.
pub fn post_json(
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
    retry: Retry,
) -> Result<String, Error> {
    post_json_with(url, headers, body, retry, std::thread::sleep)
}

/// [`post_json`] for a service that explains itself with a status and a body — a watcher saying why
/// it would not take a rule — rather than with a code inside a 200 answer.
pub fn post_json_keeping_refusal(
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
    retry: Retry,
) -> Result<String, Error> {
    let headers = with_json_content_type(headers);
    fetch_post_keeping_refusal(
        &*AGENT,
        url,
        &headers,
        body,
        retry,
        std::thread::sleep,
        |body| body.with_config().limit(MAX_BODY_BYTES).read_to_string(),
    )
}

fn fetch_post_keeping_refusal<T>(
    agent: &impl Post,
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
    retry: Retry,
    sleep: impl Fn(Duration),
    read: impl Fn(&mut ureq::Body) -> Result<T, ureq::Error>,
) -> Result<T, Error> {
    attempt(
        retry,
        true,
        sleep,
        || agent.post_url(url, headers, body),
        read,
    )
}

fn post_json_with(
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
    retry: Retry,
    sleep: impl Fn(Duration),
) -> Result<String, Error> {
    let headers = with_json_content_type(headers);
    fetch_post(&*AGENT, url, &headers, body, retry, sleep, |body| {
        body.with_config().limit(MAX_BODY_BYTES).read_to_string()
    })
}

/// The headers of a JSON POST with exactly one `Content-Type`: a caller that already named one
/// (Bitunix passes its signed headers) keeps it, and only a caller without one gets the default.
fn with_json_content_type<'a>(headers: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut headers = headers.to_vec();
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        headers.push(("content-type", "application/json"));
    }
    headers
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    fn serve(
        replies: &'static [(u16, &'static str)],
    ) -> (String, Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        let thread = std::thread::spawn(move || {
            for &(status, headers) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0_u8; 1024];
                let _ = stream.read(&mut request);
                seen.fetch_add(1, Ordering::SeqCst);
                let body = if status == 200 { "ok" } else { "error" };
                write!(stream, "HTTP/1.1 {status} test\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}", body.len()).unwrap();
            }
        });
        (url, count, thread)
    }

    #[test]
    fn transient_server_error_gets_one_more_attempt() {
        let (url, count, thread) = serve(&[(503, ""), (200, "")]);
        let agent =
            ureq::Agent::new_with_config(ureq::Agent::config_builder().max_redirects(0).build());
        assert_eq!(
            get_with(&agent, &url, &[], Retry::Transient, MAX_BODY_BYTES, |_| {}).unwrap(),
            "ok"
        );
        thread.join().unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_json_post_carries_exactly_one_content_type() {
        let named = with_json_content_type(&[("Content-Type", "application/json")]);
        assert_eq!(
            named
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .count(),
            1
        );
        let defaulted = with_json_content_type(&[("Accept", "*/*")]);
        assert!(defaulted.contains(&("content-type", "application/json")));
        assert_eq!(
            defaulted
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .count(),
            1
        );
    }

    #[test]
    fn rate_limit_is_left_to_caller_with_no_retry() {
        let (url, count, thread) = serve(&[(429, "")]);
        let agent = ureq::Agent::new_with_defaults();
        assert!(matches!(
            get_with(&agent, &url, &[], Retry::Never, MAX_BODY_BYTES, |_| {}),
            Err(Error::Status(429))
        ));
        thread.join().unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn transient_rate_limit_uses_retry_after() {
        let (url, count, thread) = serve(&[(429, "Retry-After: 2\r\n"), (200, "")]);
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .build(),
        );
        let delays = Mutex::new(Vec::new());
        assert_eq!(
            get_with(
                &agent,
                &url,
                &[],
                Retry::Transient,
                MAX_BODY_BYTES,
                |delay| { delays.lock().unwrap().push(delay) }
            )
            .unwrap(),
            "ok"
        );
        thread.join().unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2);
        assert_eq!(*delays.lock().unwrap(), [Duration::from_secs(2)]);
    }

    #[test]
    fn response_body_limit_is_enforced() {
        let (url, _, thread) = serve(&[(200, "")]);
        let agent = ureq::Agent::new_with_defaults();
        assert!(matches!(
            get_with(&agent, &url, &[], Retry::Never, 1, |_| {}),
            Err(Error::BodyTooLarge(1))
        ));
        thread.join().unwrap();
    }

    #[test]
    fn bytes_are_read_whole_and_bounded() {
        let read =
            |limit: u64| move |body: &mut ureq::Body| body.with_config().limit(limit).read_to_vec();
        let agent = ureq::Agent::new_with_defaults();
        let (url, _, thread) = serve(&[(200, "")]);
        assert_eq!(
            fetch(
                &agent,
                &url,
                &[],
                Retry::Never,
                false,
                |_| {},
                read(MAX_BODY_BYTES)
            )
            .unwrap(),
            b"ok"
        );
        thread.join().unwrap();
        let (url, _, thread) = serve(&[(200, "")]);
        assert!(matches!(
            fetch(&agent, &url, &[], Retry::Never, false, |_| {}, read(1)),
            Err(Error::BodyTooLarge(1))
        ));
        thread.join().unwrap();
    }

    #[test]
    fn stalled_response_obeys_request_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request);
            std::thread::sleep(Duration::from_millis(100));
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        });
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_millis(30)))
                .build(),
        );
        assert!(matches!(
            get_with(&agent, &url, &[], Retry::Never, MAX_BODY_BYTES, |_| {}),
            Err(Error::Network(_))
        ));
        server.join().unwrap();
    }

    #[test]
    fn jitter_and_retry_after_are_bounded() {
        assert_eq!(retry_delay(Some("999"), 0, 0), Duration::from_secs(5));
        assert_eq!(retry_delay(None, 0, 0), Duration::from_millis(187));
        assert_eq!(retry_delay(None, 0, 50), Duration::from_millis(312));
    }

    /// A server that keeps every request's head and body, so a POST can be read back exactly.
    fn serve_posts(
        replies: &'static [(u16, &'static str)],
    ) -> (String, Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let thread = std::thread::spawn(move || {
            for &(status, _) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buffer = [0_u8; 1024];
                // Read until the body's own length has arrived, then answer.
                loop {
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length: usize = head
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("content-length: ")
                                    .or_else(|| line.strip_prefix("Content-Length: "))
                            })
                            .and_then(|value| value.trim().parse().ok())
                            .unwrap_or(0);
                        if body.len() >= length {
                            break;
                        }
                    }
                }
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&request).to_string());
                write!(
                    stream,
                    "HTTP/1.1 {status} test\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                )
                .unwrap();
            }
        });
        (url, seen, thread)
    }

    #[test]
    fn a_post_sends_the_body_it_is_given_and_the_json_type() {
        let (url, seen, thread) = serve_posts(&[(200, "")]);
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .build(),
        );
        let body = r#"{"category":"linear","symbol":"BTCUSDT"}"#;
        let mut headers = vec![("X-BAPI-API-KEY", "KEY")];
        headers.push(("content-type", "application/json"));
        let answer = fetch_post(
            &agent,
            &format!("{url}/v5/order/create"),
            &headers,
            body,
            Retry::Never,
            |_| {},
            |body| body.with_config().limit(MAX_BODY_BYTES).read_to_string(),
        )
        .unwrap();
        assert_eq!(answer, "ok");
        thread.join().unwrap();
        let requests = seen.lock().unwrap();
        let request = requests.first().expect("one request");
        assert!(
            request.starts_with("POST /v5/order/create HTTP/1.1"),
            "{request}"
        );
        // HTTP header names are not case sensitive, and the transport writes them in lower case.
        let lower = request.to_ascii_lowercase();
        assert!(lower.contains("x-bapi-api-key: key"), "{request}");
        assert!(
            lower.contains("content-type: application/json"),
            "{request}"
        );
        assert!(
            request.ends_with(body),
            "the body is sent exactly: {request}"
        );
    }

    #[test]
    fn a_busy_server_gets_one_more_post() {
        let (url, seen, thread) = serve_posts(&[(503, ""), (200, "")]);
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .build(),
        );
        let answer = fetch_post(
            &agent,
            &url,
            &[("content-type", "application/json")],
            "{}",
            Retry::Transient,
            |_| {},
            |body| body.with_config().limit(MAX_BODY_BYTES).read_to_string(),
        );
        assert_eq!(answer.unwrap(), "ok");
        thread.join().unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);
    }
}
