//! The door the terminal knocks on: the rules go in, the state comes out, and nothing else is
//! answered.
//!
//! A hand-written HTTP/1.1 server over a plain [`std::net::TcpListener`], because the watcher has to
//! stay one small binary on a rented box: no async runtime, no web framework, no dependency tree to
//! keep patched. The terminal is the only client that writes and a health check the only other one,
//! so one thread per connection and `Connection: close` cost nothing and keep the parser honest.
//!
//! Everything is answered, nothing panics: a malformed request is a `400`, a wrong token a `401`, an
//! unknown path a `404`, and a request too large to be a rule is a `413`.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::store::Store;
use crate::types::Rule;

/// A request line longer than this is not a request but a mistake, or a probe.
const LIMIT_LINE: usize = 4 * 1024;
/// A rule is a few hundred bytes; a body this large is not one, and reading it would only hold
/// memory a small box does not have to spare.
const LIMIT_BODY: usize = 64 * 1024;
/// Headers that never end are not a request either.
const LIMIT_HEAD: usize = 16 * 1024;
/// A client that has not said anything in this long is gone, and the connection is closed.
const TIMEOUT: Duration = Duration::from_secs(2);
/// How often the loop looks at `stop` while no client arrives.
const IDLE: Duration = Duration::from_millis(20);

/// Serves the terminal: the rules go in, the state comes out, and nothing else is answered.
/// Blocks until `stop` is raised; the caller owns the listener so a bind error is its problem.
pub fn serve(
    listener: TcpListener,
    store: Arc<Mutex<Store>>,
    token: String,
    stop: Arc<AtomicBool>,
) -> std::io::Result<()> {
    // The listener cannot simply block in `accept`: `stop` has to be noticed while no client is
    // arriving, and that is the only way a waiter can shut the server down.
    listener.set_nonblocking(true)?;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        match listener.accept() {
            Ok((stream, _peer)) => {
                let store = Arc::clone(&store);
                let token = token.clone();
                std::thread::spawn(move || {
                    if let Err(problem) = handle(stream, &store, &token) {
                        // A broken connection is one client's problem; the server stays up, but the
                        // log says what happened so a silent watcher is never a mystery.
                        eprintln!("svechka-watcher: a request failed: {problem}");
                    }
                });
            }
            Err(problem)
                if matches!(
                    problem.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                std::thread::sleep(IDLE);
            }
            // A connection that died between the kernel's notice and our accept is not a reason to
            // stop watching trades; the next client is served as usual.
            Err(problem) if problem.kind() == ErrorKind::ConnectionAborted => {}
            Err(problem) => return Err(problem),
        }
    }
}

/// Answers one connection and closes it. Deliberately the whole server in one function body so a test
/// can drive it without a thread or a socket of its own.
fn handle(mut stream: TcpStream, store: &Arc<Mutex<Store>>, token: &str) -> std::io::Result<()> {
    // The listener is non-blocking and some platforms hand that down to the accepted socket, where a
    // read timeout would return `WouldBlock` at once instead of waiting.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    match read_request(&mut stream) {
        Incoming::Request(request) => {
            let (status, body) = route(&request, store, token);
            answer(&mut stream, status, &body)
        }
        Incoming::Refused(status, why) => answer(&mut stream, status, &failure(why)),
        // The client said nothing, or left in the middle: there is nobody to answer.
        Incoming::Silent => Ok(()),
    }
}

/// A request reduced to what the routes need: no version, no keep-alive bookkeeping, no body for the
/// routes that have none.
struct Request {
    method: String,
    path: String,
    /// The whole `Authorization` header, if the client sent one.
    authorization: Option<String>,
    body: Vec<u8>,
}

/// What reading a client's words came to.
enum Incoming {
    Request(Request),
    /// A mistake with a status of its own, to be answered before anything else is considered.
    Refused(u16, &'static str),
    /// Nothing to answer: the client hung up, timed out or never began.
    Silent,
}

/// Parses just enough HTTP/1.1: the request line, the headers up to the empty line, then
/// `Content-Length` bytes. Anything else in the request is ignored rather than rejected, because the
/// only clients are our own terminal and a health check.
fn read_request(stream: &mut TcpStream) -> Incoming {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    let end_of_head = loop {
        match stream.read(&mut chunk) {
            Ok(0) => return Incoming::Silent,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            Err(problem)
                if matches!(
                    problem.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                return Incoming::Silent;
            }
            Err(_) => return Incoming::Silent,
        }
        if let Some(end) = headers_end(&buffer) {
            break end;
        }
        // Until the first line ends, a long buffer can only be a long request line.
        if buffer.len() > LIMIT_LINE && !buffer.contains(&b'\n') {
            return Incoming::Refused(413, "the request line is too long");
        }
        if buffer.len() > LIMIT_HEAD {
            return Incoming::Refused(400, "the headers are too long");
        }
    };

    let head = match std::str::from_utf8(&buffer[..end_of_head]) {
        Ok(head) => head,
        Err(_) => return Incoming::Refused(400, "the request is not text"),
    };
    let mut lines = head
        .split('\n')
        .map(str::trim_end)
        .filter(|line| !line.is_empty());
    let Some(request_line) = lines.next() else {
        return Incoming::Refused(400, "the request line is missing");
    };
    if request_line.len() > LIMIT_LINE {
        return Incoming::Refused(413, "the request line is too long");
    }
    let mut words = request_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (words.next(), words.next(), words.next())
    else {
        return Incoming::Refused(400, "the request line is malformed");
    };
    if words.next().is_some() || !version.starts_with("HTTP/") {
        return Incoming::Refused(400, "the request line is malformed");
    }
    let path = match target.find('?') {
        Some(question) => &target[..question],
        None => target,
    };

    let mut authorization = None;
    let mut content_length = 0;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return Incoming::Refused(400, "a header is malformed");
        };
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            let Ok(length) = value.parse::<usize>() else {
                return Incoming::Refused(400, "the body length is not a number");
            };
            content_length = length;
        } else if name.eq_ignore_ascii_case("authorization") {
            authorization = Some(value.to_owned());
        }
    }
    if content_length > LIMIT_BODY {
        return Incoming::Refused(413, "the body is too large");
    }

    // The body may have arrived with the headers; only what is still missing is read.
    let mut body = buffer[end_of_head..].to_vec();
    while body.len() < content_length {
        let missing = content_length - body.len();
        let wanted = missing.min(chunk.len());
        match stream.read(&mut chunk[..wanted]) {
            Ok(0) => return Incoming::Silent,
            Ok(read) => body.extend_from_slice(&chunk[..read]),
            Err(problem)
                if matches!(
                    problem.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                return Incoming::Silent;
            }
            Err(_) => return Incoming::Silent,
        }
    }
    body.truncate(content_length);
    Incoming::Request(Request {
        method: method.to_owned(),
        path: path.to_owned(),
        authorization,
        body,
    })
}

/// Where the headers end: just past the empty line that closes them, counting a bare `\n` as well as
/// `\r\n` because a hand-typed request should not need the carriage return to be answered.
fn headers_end(buffer: &[u8]) -> Option<usize> {
    let mut at = 0;
    while at + 1 < buffer.len() {
        if buffer[at] == b'\n' {
            if buffer[at + 1] == b'\n' {
                return Some(at + 2);
            }
            if buffer[at + 1] == b'\r' && buffer.get(at + 2) == Some(&b'\n') {
                return Some(at + 3);
            }
        }
        at += 1;
    }
    None
}

/// The token check comes before the route on purpose: a wrong token must learn nothing about which
/// paths exist, and an unauthenticated body must not be parsed at all.
fn route(request: &Request, store: &Arc<Mutex<Store>>, token: &str) -> (u16, String) {
    let presented = request.authorization.as_deref().and_then(bearer);
    let allowed = match presented {
        Some(credential) => same_secret(credential, token),
        None => false,
    };
    if !allowed {
        return (401, failure("unauthorized"));
    }

    if request.method == "POST" && request.path == "/rules" {
        let rule = match strict_rule(&request.body) {
            Ok(rule) => rule,
            Err(problem) => return (400, failure(&problem)),
        };
        if let Err(problem) = rule.checked() {
            return (400, failure(&problem));
        }
        let mut held = lock(store);
        return match held.put_rule(rule.clone()) {
            Ok(()) => (
                200,
                serde_json::json!({ "ok": true, "symbol": rule.symbol }).to_string(),
            ),
            // The rule is not kept: the terminal is told, so it does not believe the trade is
            // protected when the disk refused it.
            Err(problem) => (500, failure(&problem)),
        };
    }

    if request.method == "GET" && request.path == "/rules" {
        let held = lock(store);
        let rules = &held.data().rules;
        return (
            200,
            serde_json::json!({ "ok": true, "rules": rules }).to_string(),
        );
    }

    // The health check counts and dates, nothing more: it is meant to be reachable by whatever
    // watches the watcher, and a rule is a trading plan that does not belong there.
    if request.method == "GET" && request.path == "/health" {
        let held = lock(store);
        let data = held.data();
        return (
            200,
            serde_json::json!({
                "ok": true,
                "rules": data.rules.len(),
                "lastPoll": data.last_poll,
            })
            .to_string(),
        );
    }

    if request.method == "DELETE"
        && let Some(symbol) = request.path.strip_prefix("/rules/")
        && !symbol.is_empty()
    {
        let mut held = lock(store);
        if !held.data().rules.iter().any(|rule| rule.symbol == symbol) {
            return (404, failure("not found"));
        }
        return match held.remove_rule(symbol) {
            Ok(()) => (200, serde_json::json!({ "ok": true }).to_string()),
            Err(problem) => (500, failure(&problem)),
        };
    }

    (404, failure("not found"))
}

/// The credential of a bearer `Authorization` header, if that is what it is.
fn bearer(header: &str) -> Option<&str> {
    let (scheme, credential) = header.trim().split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        Some(credential.trim())
    } else {
        None
    }
}

/// Compares the token through its SHA-256 rather than with `==`: a plain comparison of strings walks
/// until the first byte that differs, so how long a wrong token takes to be refused says how much of
/// it was right, and a token can be guessed one byte at a time from that signal. The hash destroys
/// the position information — every guess differs from the token in the same way, a whole digest —
/// and folding over all 32 bytes with no early exit keeps the work the same whatever the guess was.
/// This is not a cryptographic constant-time guarantee, which is why it says "ish": it removes the
/// obvious oracle without pretending to defend against a host that shares its caches.
fn same_secret(presented: &str, token: &str) -> bool {
    let presented = Sha256::digest(presented.as_bytes());
    let token = Sha256::digest(token.as_bytes());
    let mut difference = 0u8;
    for (left, right) in presented.iter().zip(token.iter()) {
        difference |= left ^ right;
    }
    difference == 0
}

/// A body that is one `Rule`, and only a rule: a terminal that pushed a field this server cannot
/// honour must be told, not quietly trimmed, because the field may be the one that mattered.
fn strict_rule(body: &[u8]) -> Result<Rule, String> {
    let value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|problem| format!("the rule is not JSON: {problem}"))?;
    let names: Vec<String> = match &value {
        serde_json::Value::Object(object) => object.keys().cloned().collect(),
        _ => return Err("the body is not one rule".to_owned()),
    };
    let rule: Rule = serde_json::from_value(value)
        .map_err(|problem| format!("the rule makes no sense: {problem}"))?;
    // The fields a rule has are taken from the rule itself rather than a second list here, so the
    // two can never drift apart: whatever types::Rule serializes is exactly what is accepted.
    let known = serde_json::to_value(&rule)
        .map_err(|problem| format!("the rule does not serialize: {problem}"))?;
    for name in &names {
        if known.get(name).is_none() {
            return Err(format!(
                "the rule has a field this watcher does not know: {name}"
            ));
        }
    }
    Ok(rule)
}

/// `{"ok":false,"error":"..."}` — the shape every refusal has, so the terminal has one thing to read.
fn failure(why: &str) -> String {
    serde_json::json!({ "ok": false, "error": why }).to_string()
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        _ => "Error",
    }
}

/// Writes one answer and closes: the connection is not kept alive, so both sides always know where
/// a request ended.
fn answer(stream: &mut TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n",
        reason(status),
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

/// A panicked thread poisons the mutex; taking the data anyway is better than refusing to serve at
/// all, because the file on the disk is still the truth and every later request would otherwise fail
/// for a reason that has already passed.
fn lock(store: &Arc<Mutex<Store>>) -> MutexGuard<'_, Store> {
    match store.lock() {
        Ok(held) => held,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use std::path::PathBuf;

    const TOKEN: &str = "test-token";

    const RULE: &str = r#"{"symbol":"BTCUSDT","timeframeSecs":900,"breakeven":"firstTake","costPercent":0.13,"trailing":[{"atPercent":2.0,"distancePercent":1.0}],"cancelAddsAt":"tp1"}"#;

    /// A store on a file of its own, so two tests never share one.
    fn temp_path(name: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "svechka-watcher-http-{}-{}-{unique}.json",
            std::process::id(),
            name
        ))
    }

    /// A server on a port the kernel picks, stopped and cleaned up when the test ends: a leaked
    /// thread or file would make the next run lie about what it is testing.
    struct Server {
        addr: SocketAddr,
        stop: Arc<AtomicBool>,
        serving: Option<std::thread::JoinHandle<()>>,
        path: PathBuf,
    }

    impl Server {
        fn start(name: &str) -> Self {
            let path = temp_path(name);
            let store = Arc::new(Mutex::new(Store::open(path.clone()).expect("a store")));
            let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
            let addr = listener.local_addr().expect("the address");
            let stop = Arc::new(AtomicBool::new(false));
            let raisable = Arc::clone(&stop);
            let token = TOKEN.to_owned();
            let serving = std::thread::spawn(move || {
                serve(listener, store, token, raisable).expect("the server stops cleanly");
            });
            Self {
                addr,
                stop,
                serving: Some(serving),
                path,
            }
        }

        /// Sends raw bytes, because the point of these tests is the wire: a request is written by
        /// hand and the answer is read as text.
        fn send(&self, request: &str) -> Answer {
            let mut stream = TcpStream::connect(self.addr).expect("a connection");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("a timeout");
            stream
                .write_all(request.as_bytes())
                .expect("the request is sent");
            stream.flush().expect("the request is flushed");
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).expect("the answer");
            Answer {
                raw: String::from_utf8(raw).expect("the answer is text"),
            }
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            // The loop looks at `stop` every few milliseconds and then returns, so the join is
            // short; joining is what proves the thread really ended before the file is removed.
            if let Some(serving) = self.serving.take() {
                serving.join().expect("the server was joined");
            }
            let _ = std::fs::remove_file(&self.path);
            let mut temp = self.path.as_os_str().to_os_string();
            temp.push(".tmp");
            let _ = std::fs::remove_file(PathBuf::from(temp));
        }
    }

    struct Answer {
        raw: String,
    }

    impl Answer {
        fn status(&self) -> u16 {
            self.raw
                .split_whitespace()
                .nth(1)
                .and_then(|code| code.parse().ok())
                .expect("a status line")
        }

        fn json(&self) -> serde_json::Value {
            let (_, body) = self.raw.split_once("\r\n\r\n").expect("a body");
            serde_json::from_str(body).expect("json")
        }

        fn is_json(&self) -> bool {
            self.raw
                .to_ascii_lowercase()
                .contains("content-type: application/json")
        }
    }

    fn post(rule: &str) -> String {
        format!(
            "POST /rules HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{rule}",
            rule.len()
        )
    }

    fn get(path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n")
    }

    /// A rule pushed over HTTP is what `GET /rules` reads back: the wire shape and the store agree.
    #[test]
    fn a_rule_goes_in_and_comes_back() {
        let server = Server::start("push");
        let answer = server.send(&post(RULE));
        assert_eq!(answer.status(), 200, "{}", answer.raw);
        assert!(answer.is_json());
        assert_eq!(answer.json()["ok"], true);
        assert_eq!(answer.json()["symbol"], "BTCUSDT");

        let answer = server.send(&get("/rules"));
        assert_eq!(answer.status(), 200, "{}", answer.raw);
        let rules = &answer.json()["rules"];
        assert_eq!(rules.as_array().map(Vec::len), Some(1));
        assert_eq!(rules[0]["symbol"], "BTCUSDT");
        assert_eq!(rules[0]["costPercent"], 0.13);
        assert_eq!(rules[0]["cancelAddsAt"], "tp1");
        assert_eq!(rules[0]["trailing"][0]["atPercent"], 2.0);
    }

    /// The token is the only thing standing between the internet and a stop, so a wrong one, a
    /// missing one and a token of the wrong shape are all refused before the route is even looked at.
    #[test]
    fn a_wrong_token_is_refused() {
        let server = Server::start("token");
        let wrong = post(RULE).replace(TOKEN, "not-the-token");
        let answer = server.send(&wrong);
        assert_eq!(answer.status(), 401, "{}", answer.raw);
        assert_eq!(answer.json()["ok"], false);
        assert_eq!(answer.json()["error"], "unauthorized");

        let without = "GET /rules HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let answer = server.send(without);
        assert_eq!(answer.status(), 401, "{}", answer.raw);

        // The route is checked after the token, so an unknown path with no token is still a 401:
        // a prober learns nothing about which paths exist.
        let answer = server.send("GET /nothing HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert_eq!(answer.status(), 401, "{}", answer.raw);
    }

    /// Numbers that make no sense are refused rather than kept: the engine would send a stop to a
    /// price nobody asked for.
    #[test]
    fn a_bad_rule_is_refused() {
        let server = Server::start("bad");
        let answer = server.send(&post(r#"{"symbol":"BTCUSDT","costPercent":9.0}"#));
        assert_eq!(answer.status(), 400, "{}", answer.raw);
        assert_eq!(answer.json()["ok"], false);
        assert!(
            answer.json()["error"]
                .as_str()
                .is_some_and(|why| why.contains("costs")),
            "{}",
            answer.raw
        );

        // Not JSON at all, and not an object at all: both are the client's mistake.
        let answer = server.send(&post("not json"));
        assert_eq!(answer.status(), 400, "{}", answer.raw);
        let answer = server.send(&post("[1,2,3]"));
        assert_eq!(answer.status(), 400, "{}", answer.raw);

        // A field this watcher cannot honour is named, not ignored: it may have been the one that
        // mattered.
        let answer = server.send(&post(r#"{"symbol":"BTCUSDT","stopAtEntry":true}"#));
        assert_eq!(answer.status(), 400, "{}", answer.raw);
        assert!(
            answer.json()["error"]
                .as_str()
                .is_some_and(|why| why.contains("stopAtEntry")),
            "{}",
            answer.raw
        );

        // Nothing was kept by any of it.
        let answer = server.send(&get("/rules"));
        assert_eq!(answer.json()["rules"].as_array().map(Vec::len), Some(0));
    }

    /// The health check counts and dates, and carries no rule: it is the one answer that may be
    /// logged or forwarded anywhere.
    #[test]
    fn health_carries_the_rule_count() {
        let server = Server::start("health");
        let answer = server.send(&get("/health"));
        assert_eq!(answer.status(), 200, "{}", answer.raw);
        assert_eq!(answer.json()["rules"], 0);

        assert_eq!(server.send(&post(RULE)).status(), 200);
        let answer = server.send(&get("/health"));
        assert_eq!(answer.json()["rules"], 1);
        assert_eq!(answer.json()["lastPoll"], 0, "nothing polled yet");
        let text = answer.json().to_string();
        assert!(!text.contains("BTCUSDT"), "no rule contents: {text}");
        assert!(!text.contains(TOKEN), "no secrets: {text}");
    }

    /// Anything not named is not answered: the server is not a browsing surface.
    #[test]
    fn an_unknown_path_is_not_found() {
        let server = Server::start("nowhere");
        let answer = server.send(&get("/"));
        assert_eq!(answer.status(), 404, "{}", answer.raw);
        assert_eq!(answer.json()["error"], "not found");

        // A method nobody named on a path that exists is not a request either.
        let answer = server.send(&format!(
            "PUT /rules HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\
             Content-Length: 0\r\n\r\n"
        ));
        assert_eq!(answer.status(), 404, "{}", answer.raw);
        assert_eq!(answer.json()["ok"], false);
    }

    /// A body over the limit is refused from the header alone: the bytes are never read and never
    /// held, and the client is told rather than left waiting.
    #[test]
    fn a_body_over_the_limit_is_refused() {
        let server = Server::start("huge");
        let head = format!(
            "POST /rules HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            LIMIT_BODY + 1
        );
        let answer = server.send(&head);
        assert_eq!(answer.status(), 413, "{}", answer.raw);
        assert_eq!(answer.json()["ok"], false);
        assert_eq!(answer.json()["error"], "the body is too large");
    }

    /// A request line over the limit is refused too, so a client cannot make the server hold words
    /// it will never parse.
    #[test]
    fn a_request_line_over_the_limit_is_refused() {
        let server = Server::start("longline");
        let line = format!(
            "GET /{} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n",
            "x".repeat(LIMIT_LINE)
        );
        let answer = server.send(&line);
        assert_eq!(answer.status(), 413, "{}", answer.raw);
    }

    /// A client that connects and says nothing is closed after the timeout instead of pinning a
    /// thread forever.
    #[test]
    fn a_silent_client_is_closed() {
        let server = Server::start("silent");
        let mut stream = TcpStream::connect(server.addr).expect("a connection");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("a timeout");
        let mut answer = Vec::new();
        let read = stream.read_to_end(&mut answer).expect("the close");
        assert_eq!(read, 0, "nothing is answered, the connection just closes");
    }

    /// A forgotten market is gone from the store, and a second delete has nothing to do.
    #[test]
    fn deleting_a_market_forgets_it() {
        let server = Server::start("delete");
        assert_eq!(server.send(&post(RULE)).status(), 200);
        let answer = server.send(&format!(
            "DELETE /rules/BTCUSDT HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
        ));
        assert_eq!(answer.status(), 200, "{}", answer.raw);
        assert_eq!(answer.json()["ok"], true);
        let answer = server.send(&format!(
            "DELETE /rules/BTCUSDT HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
        ));
        assert_eq!(answer.status(), 404, "{}", answer.raw);
        let answer = server.send(&get("/rules"));
        assert_eq!(answer.json()["rules"].as_array().map(Vec::len), Some(0));
    }

    /// A request that is not HTTP at all is a `400`, and the server keeps serving.
    #[test]
    fn a_malformed_request_is_a_bad_request() {
        let server = Server::start("garbage");
        let answer = server.send("this is not a request\r\n\r\n");
        assert_eq!(answer.status(), 400, "{}", answer.raw);
        let answer = server.send(&format!(
            "GET /health HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: lots\r\n\r\n"
        ));
        assert_eq!(answer.status(), 400, "{}", answer.raw);
        // Still alive after both.
        assert_eq!(server.send(&get("/health")).status(), 200);
    }
}
