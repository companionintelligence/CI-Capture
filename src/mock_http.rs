//! Scripted Portal / Companion Memory stand-ins for the sign-in tests: a tiny
//! HTTP server that records every request, a JWT maker, and a fake browser.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use base64::Engine;
use reqwest::Url;

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    /// Path and query.
    pub path: String,
    headers: Vec<(String, String)>,
    pub body: String,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub struct Server {
    /// `http://127.0.0.1:<port>`.
    pub origin: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl Server {
    /// Answer each request with `(status, JSON body)` from `handler`, which
    /// also gets this server's origin.
    pub fn start(
        handler: impl Fn(&str, &Request) -> (u16, String) + Send + Sync + 'static,
    ) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let origin = format!("http://{}", listener.local_addr().expect("mock address"));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handler = Arc::new(handler);
        let (seen, base) = (requests.clone(), origin.clone());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (seen, base, handler) = (seen.clone(), base.clone(), handler.clone());
                thread::spawn(move || serve(stream, &base, &seen, handler.as_ref()));
            }
        });
        Server { origin, requests }
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().expect("mock log").clone()
    }
}

fn serve(
    stream: TcpStream,
    origin: &str,
    seen: &Mutex<Vec<Request>>,
    handler: &(dyn Fn(&str, &Request) -> (u16, String) + Send + Sync),
) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    let length = headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let request = Request {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    seen.lock().expect("mock log").push(request.clone());
    let (status, body) = handler(origin, &request);
    let response = format!(
        "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = reader.get_mut().write_all(response.as_bytes());
}

/// An unsigned JWT with these claims.
pub fn jwt(claims: serde_json::Value) -> String {
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&claims).expect("claims"));
    format!("eyJhbGciOiJFZERTQSJ9.{payload}.sig")
}

/// An unsigned JWT whose header names `alg`.
pub fn jwt_with_alg(alg: &str, claims: serde_json::Value) -> String {
    let encode = |value: serde_json::Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&value).expect("jwt part"))
    };
    let header = encode(serde_json::json!({ "alg": alg }));
    format!("{header}.{}.sig", encode(claims))
}

/// The OIDC discovery document of a Portal at `origin`, whose issuer is
/// `<origin>/api/auth`.
pub fn discovery_document(origin: &str) -> String {
    serde_json::json!({
        "authorization_endpoint": format!("{origin}/api/auth/oauth2/authorize"),
        "token_endpoint": format!("{origin}/api/auth/oauth2/token"),
        "jwks_uri": format!("{origin}/api/auth/jwks"),
    })
    .to_string()
}

/// Stands in for the system browser: sends the authorization code straight back
/// to the loopback listener named in the authorize URL.
pub fn fake_browser(authorize_url: &str) {
    let url = Url::parse(authorize_url).expect("authorize url");
    let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    let redirect = Url::parse(&query["redirect_uri"]).expect("redirect uri");
    let state = query["state"].clone();
    thread::spawn(move || {
        let address = format!(
            "{}:{}",
            redirect.host_str().expect("redirect host"),
            redirect.port().expect("redirect port")
        );
        let mut stream = TcpStream::connect(address).expect("loopback callback");
        // One write: the listener reads the request in one go, as it does a
        // browser's.
        let request = format!(
            "GET {}?code=the-code&state={state} HTTP/1.1\r\nHost: localhost\r\n\r\n",
            redirect.path()
        );
        stream
            .write_all(request.as_bytes())
            .expect("callback request");
        let mut response = Vec::new();
        let _ = stream.read_to_end(&mut response);
    });
}
