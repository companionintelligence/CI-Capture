//! Where every HTTP client in this crate comes from.
//!
//! Captures, sign-in tokens and API keys leave the machine through these clients, so the rules they
//! share live here and not at each call:
//!
//! - No proxy. An inherited `HTTPS_PROXY` must not see any of it.
//! - Quantum-safe key exchange. The first key a connection offers is X25519MLKEM768, which stays
//!   secret even if someone records the traffic now and has a quantum computer later. A server
//!   without it gets plain X25519, so older servers still work.
//!
//! The second needs rustls's aws-lc-rs provider; the ring one can't do it. reqwest is built with no
//! provider of its own, so a client built anywhere else panics instead of quietly using the weaker
//! exchange. `every_client_comes_from_here` below catches one before that.

use std::sync::Once;

/// Make aws-lc-rs the provider for every rustls connection reqwest opens.
fn install_provider() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        // Fails only when a provider is already installed, and nothing else in this process does.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

/// A client to finish with the caller's own timeout and redirect rules.
pub fn client() -> reqwest::ClientBuilder {
    install_provider();
    reqwest::Client::builder().no_proxy().use_rustls_tls()
}

/// [`client`] for the crash reporter, which sends from a thread with no async runtime.
pub fn blocking_client() -> reqwest::blocking::ClientBuilder {
    install_provider();
    reqwest::blocking::Client::builder()
        .no_proxy()
        .use_rustls_tls()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::time::Duration;

    const X25519: u16 = 0x001d;
    const X25519MLKEM768: u16 = 0x11ec;
    const SUPPORTED_GROUPS: u16 = 10;
    const KEY_SHARE: u16 = 51;

    /// The first message of a TLS connection, without its record header.
    fn client_hello(mut stream: TcpStream) -> Vec<u8> {
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut hello = Vec::new();
        loop {
            let mut header = [0u8; 5];
            stream.read_exact(&mut header).unwrap();
            assert_eq!(header[0], 22, "not a TLS handshake");
            let mut body = vec![0u8; u16::from_be_bytes([header[3], header[4]]) as usize];
            stream.read_exact(&mut body).unwrap();
            hello.extend(body);
            let length = u32::from_be_bytes([0, hello[1], hello[2], hello[3]]) as usize;
            if hello.len() >= 4 + length {
                return hello;
            }
        }
    }

    fn u16_at(bytes: &[u8], at: usize) -> usize {
        u16::from_be_bytes([bytes[at], bytes[at + 1]]) as usize
    }

    /// One extension's contents (RFC 8446, section 4.1.2).
    fn extension(hello: &[u8], wanted: u16) -> &[u8] {
        let mut at = 4 + 2 + 32;
        at += 1 + hello[at] as usize;
        at += 2 + u16_at(hello, at);
        at += 1 + hello[at] as usize;
        let end = at + 2 + u16_at(hello, at);
        at += 2;
        while at < end {
            let length = u16_at(hello, at + 2);
            if u16_at(hello, at) == wanted as usize {
                return &hello[at + 4..at + 4 + length];
            }
            at += 4 + length;
        }
        panic!("the client sent no extension {wanted}");
    }

    /// (key exchanges accepted, in order; key exchanges a key was sent for)
    fn offered(hello: &[u8]) -> (Vec<u16>, Vec<u16>) {
        let accepted = extension(hello, SUPPORTED_GROUPS)[2..]
            .chunks(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect();
        let shares = extension(hello, KEY_SHARE);
        let mut sent = Vec::new();
        let mut at = 2;
        while at < shares.len() {
            sent.push(u16_at(shares, at) as u16);
            at += 4 + u16_at(shares, at + 2);
        }
        (accepted, sent)
    }

    fn assert_quantum_safe(hello: &[u8]) {
        let (accepted, sent) = offered(hello);
        assert_eq!(accepted[0], X25519MLKEM768, "accepted: {accepted:x?}");
        assert!(accepted.contains(&X25519), "accepted: {accepted:x?}");
        assert_eq!(sent[0], X25519MLKEM768, "sent: {sent:x?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_async_client_offers_the_quantum_safe_exchange_first() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}/", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || client_hello(listener.accept().unwrap().0));

        let sent = client().build().unwrap().get(url).send().await;

        assert!(sent.is_err(), "the test server never answers");
        assert_quantum_safe(&server.join().unwrap());
    }

    #[test]
    fn the_blocking_client_offers_the_quantum_safe_exchange_first() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}/", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || client_hello(listener.accept().unwrap().0));

        let sent = blocking_client().build().unwrap().get(url).send();

        assert!(sent.is_err(), "the test server never answers");
        assert_quantum_safe(&server.join().unwrap());
    }

    /// A client built elsewhere would miss the rules at the top of this file.
    #[test]
    fn every_client_comes_from_here() {
        fn search(dir: &Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    search(&path, found);
                } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("http.rs")
                {
                    let text = std::fs::read_to_string(&path).unwrap();
                    for (index, line) in text.lines().enumerate() {
                        // Not `BlueBubblesClient::new`, which takes its client from here.
                        let direct = ["Client::new(", "Client::builder(", "ClientBuilder::new("]
                            .iter()
                            .flat_map(|call| line.match_indices(call))
                            .any(|(at, _)| {
                                !line[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_')
                            });
                        if direct || line.contains("reqwest::get(") {
                            found.push(format!("{}:{}", path.display(), index + 1));
                        }
                    }
                }
            }
        }

        let mut found = Vec::new();
        search(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut found,
        );
        assert!(found.is_empty(), "use crate::http instead: {found:#?}");
    }
}
