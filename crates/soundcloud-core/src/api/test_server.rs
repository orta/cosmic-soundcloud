// SPDX-License-Identifier: MPL-2.0

//! A stand-in for the API servers in tests.

use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type Received = Arc<Mutex<Vec<String>>>;

/// Answers one request per response (status and JSON body), in order, then stops
/// listening. Returns its base URL and the body of each request it received.
pub(crate) async fn serve(responses: Vec<(u16, String)>) -> (String, Received) {
    let (base_url, _, bodies) = listen(responses).await;
    (base_url, bodies)
}

/// Like `serve`, but returns the first line of each request, such as `PUT /path?query HTTP/1.1`
pub(crate) async fn serve_requests(responses: Vec<(u16, String)>) -> (String, Received) {
    let (base_url, lines, _) = listen(responses).await;
    (base_url, lines)
}

async fn listen(responses: Vec<(u16, String)>) -> (String, Received, Received) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let (lines, bodies) = (Received::default(), Received::default());
    let (first_lines, received) = (lines.clone(), bodies.clone());
    tokio::spawn(async move {
        for (status, body) in responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            let request_body = loop {
                let read = socket.read(&mut buffer).await.unwrap();
                request.extend_from_slice(&buffer[..read]);
                if let Some(body) = complete_body(&request) {
                    break body;
                }
            };
            let text = String::from_utf8_lossy(&request);
            first_lines.lock().unwrap().push(text.lines().next().unwrap_or_default().to_string());
            received.lock().unwrap().push(request_body);
            let response = format!(
                "HTTP/1.1 {status} Status\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    (base_url, lines, bodies)
}

/// The body, once the headers and as much body as they announce have arrived
fn complete_body(request: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(request);
    let (headers, body) = text.split_once("\r\n\r\n")?;
    let length = headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().ok())?
    });
    (body.len() >= length.unwrap_or(0)).then(|| body.to_string())
}
