//! A scripted HTTP server for tests. No mocking crate needed.

use std::sync::{Arc, Mutex};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

/// How the server answers one request.
#[derive(Clone, Debug)]
pub(crate) enum Reply {
    Status(u16, String),
    /// Closes the connection without answering.
    Drop,
    /// Answers 200 after a delay.
    Slow(std::time::Duration),
}

pub(crate) struct TestServer {
    pub(crate) url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl TestServer {
    /// Serves requests in order using `script`, which receives the server's own
    /// URL, the request's zero-based position and its text.
    pub(crate) async fn start(
        script: impl Fn(&str, usize, &str) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let requests = Arc::new(Mutex::new(Vec::new()));

        let log = requests.clone();
        let base = url.clone();
        let script = Arc::new(script);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let (log, base, script) = (log.clone(), base.clone(), script.clone());
                tokio::spawn(async move {
                    let Some(request) = read_request(&mut stream).await else {
                        return;
                    };
                    let position = {
                        let mut log = log.lock().unwrap();
                        log.push(request.clone());
                        log.len() - 1
                    };

                    let (status, body) = match script(&base, position, &request) {
                        Reply::Status(status, body) => (status, body),
                        Reply::Drop => return,
                        Reply::Slow(delay) => {
                            tokio::time::sleep(delay).await;
                            (200, String::new())
                        }
                    };
                    let response = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        Self { url, requests }
    }

    /// Every request received so far, headers and body as sent.
    pub(crate) fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

/// The value of `name` in a captured request.
pub(crate) fn header(request: &str, name: &str) -> Option<String> {
    request
        .split("\r\n")
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(": "))
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.to_owned())
}

async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<String> {
    let mut received = Vec::new();
    let mut buffer = [0u8; 4096];

    loop {
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        received.extend_from_slice(&buffer[..read]);

        let text = String::from_utf8_lossy(&received);
        if let Some(headers_end) = text.find("\r\n\r\n") {
            let length = header(&text, "content-length")
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            if received.len() >= headers_end + 4 + length {
                return Some(text.into_owned());
            }
        }
    }
}
