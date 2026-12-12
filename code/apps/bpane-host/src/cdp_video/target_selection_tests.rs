//! Which target the video hint follows. A private fake DevTools endpoint
//! stands in for Chromium: no browser, profile, GPU or real page.

use super::*;
use std::collections::HashMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

#[derive(Clone, Copy)]
struct FakePage {
    id: &'static str,
    visible: bool,
    focused: bool,
    video: bool,
}

type Probes = Arc<Mutex<HashMap<&'static str, u32>>>;

/// Lists `pages` in this order, the first as the active tab, and answers
/// every probe of a page with its fixed state. Returns the port and how many
/// probes each page answered.
async fn devtools(pages: Vec<FakePage>) -> (u16, Probes) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let probes: Probes = Arc::default();
    let counted = probes.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(serve(socket, port, pages.clone(), counted.clone()));
        }
    });
    (port, probes)
}

async fn serve(mut socket: TcpStream, port: u16, pages: Vec<FakePage>, probes: Probes) {
    // Read only the request line's start; the WebSocket handshake reads the rest.
    let mut start = [0u8; 16];
    let mut seen = 0;
    while seen < start.len() {
        seen = socket.peek(&mut start).await.unwrap();
        if seen == 0 {
            return;
        }
        tokio::task::yield_now().await;
    }
    if start.starts_with(b"GET /json/list") {
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            assert!(request.len() < 8192, "oversized private HTTP request");
            request.push(socket.read_u8().await.unwrap());
        }
        let list: Vec<Value> = pages
            .iter()
            .map(|page| {
                json!({
                    "type": "page",
                    "title": page.id,
                    "url": format!("http://127.0.0.1:{port}/{}", page.id),
                    "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/page/{}", page.id),
                })
            })
            .collect();
        let body = Value::from(list).to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        return;
    }
    let mut path = String::new();
    let callback = |request: &Request, response: Response| {
        path = request.uri().path().to_string();
        Ok(response)
    };
    let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(socket, callback).await else {
        return;
    };
    let page = *pages
        .iter()
        .find(|page| path == format!("/devtools/page/{}", page.id))
        .expect("a listed page");
    while let Some(Ok(message)) = ws.next().await {
        let Ok(text) = message.to_text() else {
            continue;
        };
        let Ok(command) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        let result = if command["method"] == "Runtime.evaluate" {
            *probes.lock().unwrap().entry(page.id).or_default() += 1;
            let region = page
                .video
                .then(|| json!({"x": 80, "y": 200, "w": 960, "h": 540}));
            json!({"result": {"value": {
                "visible": page.visible,
                "focused": page.focused,
                "regionKind": "video",
                "region": region,
            }}})
        } else {
            json!({})
        };
        let reply = json!({"id": command["id"], "result": result}).to_string();
        if ws.send(Message::Text(reply.into())).await.is_err() {
            return;
        }
    }
}

fn page(id: &'static str, visible: bool, focused: bool, video: bool) -> FakePage {
    FakePage {
        id,
        visible,
        focused,
        video,
    }
}

/// The target a scan selects, its hint, how many targets it probed and how
/// many probes each page answered.
async fn scan(pages: Vec<FakePage>) -> (String, PageHintState, u32, HashMap<&'static str, u32>) {
    let (port, probes) = devtools(pages).await;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let mut request_id = 1;
    let mut probed = 0;
    let (url, _stream, hint) = tokio::time::timeout(
        Duration::from_secs(5),
        connect_visible_target_stream(&http, port, None, "probe", &mut request_id, &mut probed),
    )
    .await
    .unwrap()
    .expect("a visible target");
    let answered = probes.lock().unwrap().clone();
    (url, hint, probed, answered)
}

#[tokio::test]
async fn the_active_tab_is_followed_while_background_tabs_report_focus() {
    // The engine's focus emulation makes every background tab report focus;
    // the tab in the window lost it, as when another DevTools client that had
    // enabled the emulation detached.
    let (url, hint, probed, answered) = scan(vec![
        page("active", true, false, true),
        page("background-1", true, true, false),
        page("background-2", true, true, false),
    ])
    .await;
    assert!(url.ends_with("/devtools/page/active"), "{url}");
    assert!(!hint.focus_ambiguous && !hint.focused);
    assert_eq!(hint.video_region.map(|region| region.w), Some(960));
    assert_eq!(probed, 1);
    assert_eq!(answered.get("background-1"), None);
    assert_eq!(answered.get("background-2"), None);
}

#[tokio::test]
async fn a_visible_active_tab_needs_no_other_probe() {
    let (url, hint, probed, answered) = scan(vec![
        page("active", true, true, true),
        page("background", true, true, false),
    ])
    .await;
    assert!(url.ends_with("/devtools/page/active"), "{url}");
    assert!(!hint.focus_ambiguous && hint.focused);
    assert_eq!(probed, 1);
    assert_eq!(answered.get("background"), None);
}

#[tokio::test]
async fn a_hidden_active_tab_still_falls_back_to_a_visible_one() {
    let (url, hint, probed, answered) = scan(vec![
        page("active", false, false, false),
        page("other", true, true, true),
    ])
    .await;
    assert!(url.ends_with("/devtools/page/other"), "{url}");
    assert!(hint.visible && hint.focused);
    assert_eq!(probed, 2);
    assert_eq!(answered.get("active"), Some(&1));
}

#[test]
fn only_a_target_other_than_the_active_tab_is_rescanned_for_focus() {
    let unfocused = PageHintState {
        visible: true,
        ..PageHintState::default()
    };
    let focused = PageHintState {
        focused: true,
        ..unfocused
    };
    assert!(!focus_rescan_needed(&unfocused, true));
    assert!(focus_rescan_needed(&unfocused, false));
    assert!(!focus_rescan_needed(&focused, false));
}
