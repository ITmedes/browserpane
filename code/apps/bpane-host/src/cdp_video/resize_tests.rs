//! Real CDP WebSocket exchange against a private scripted peer; no Chromium.

use super::*;
use std::collections::VecDeque;
use tokio::net::TcpListener;

struct ResizeTrace {
    state: String,
    bounds_requests: Vec<Value>,
}

async fn scripted_resize(
    initial_state: &str,
    outcomes: &[bool],
    resize_count: usize,
) -> (Vec<bool>, ResizeTrace) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut trace = ResizeTrace {
        state: initial_state.to_owned(),
        bounds_requests: Vec::new(),
    };
    let mut outcomes: VecDeque<bool> = outcomes.iter().copied().collect();
    let peer = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(message) = stream.next().await {
            let message = message.unwrap();
            if message.is_close() {
                break;
            }
            let request: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
            let result = match request["method"].as_str().unwrap() {
                "Browser.getWindowForTarget" => Some(json!({
                    "windowId": 42,
                    "bounds": { "windowState": trace.state }
                })),
                "Browser.setWindowBounds" => {
                    assert_eq!(request["params"]["windowId"], 42);
                    let bounds = request["params"]["bounds"].clone();
                    trace.bounds_requests.push(bounds.clone());
                    let success = outcomes.pop_front().unwrap_or(true);
                    if success {
                        if let Some(state) = bounds["windowState"].as_str() {
                            trace.state = state.to_owned();
                        }
                    }
                    success.then(|| json!({}))
                }
                method => panic!("unexpected CDP command: {method}"),
            };
            let reply = match result {
                Some(result) => json!({ "id": request["id"], "result": result }),
                None => json!({ "id": request["id"], "error": {
                    "code": -32000, "message": "scripted bounds rejection"
                }}),
            };
            stream
                .send(Message::Text(reply.to_string().into()))
                .await
                .unwrap();
        }
        trace
    });
    let (mut stream, _) = connect_async(format!("ws://{address}")).await.unwrap();
    let mut results = Vec::new();
    let mut request_id = 1;
    for _ in 0..resize_count {
        let window = cdp_window_info(&mut stream, &mut request_id).await.unwrap();
        results.push(
            resize_window_via_stream(&mut stream, window, 1200, 766, 1000, &mut request_id).await,
        );
    }
    stream.close(None).await.unwrap();
    (results, peer.await.unwrap())
}

async fn resize_case(
    initial_state: &str,
    outcomes: &[bool],
    resize_count: usize,
) -> (Vec<bool>, ResizeTrace) {
    tokio::time::timeout(
        Duration::from_secs(5),
        scripted_resize(initial_state, outcomes, resize_count),
    )
    .await
    .expect("private CDP resize exchange timed out")
}

fn numeric_bounds() -> Value {
    json!({ "left": 0, "top": 0, "width": 1200, "height": 766 })
}

#[tokio::test]
async fn successful_resize_restores_prior_window_state() {
    for state in ["maximized", "fullscreen"] {
        let (results, trace) = resize_case(state, &[true, true, true], 1).await;
        assert_eq!(results, [true]);
        assert_eq!(trace.state, state);
        assert_eq!(
            trace.bounds_requests,
            [
                json!({ "windowState": "normal" }),
                numeric_bounds(),
                json!({ "windowState": state }),
            ]
        );
    }
}

#[tokio::test]
async fn failed_bounds_still_restores_prior_window_state() {
    for state in ["maximized", "fullscreen"] {
        let (results, trace) = resize_case(state, &[true, false, true], 1).await;
        assert_eq!(results, [false]);
        assert_eq!(trace.state, state);
        assert_eq!(
            trace.bounds_requests.last(),
            Some(&json!({ "windowState": state }))
        );
    }
}

#[tokio::test]
async fn failed_bounds_does_not_make_next_resize_permanently_normal() {
    let (results, trace) = resize_case("maximized", &[true, false, true], 2).await;
    assert_eq!(results, [false, true]);
    assert_eq!(trace.state, "maximized");
    assert_eq!(trace.bounds_requests.len(), 6);
}

#[tokio::test]
async fn normal_and_minimized_windows_are_not_forced_maximized() {
    for state in ["normal", "minimized"] {
        for success in [false, true] {
            let (results, trace) = resize_case(state, &[success], 1).await;
            assert_eq!(results, [success]);
            assert_eq!(trace.state, state);
            assert_eq!(trace.bounds_requests, [numeric_bounds()]);
        }
    }
}

#[tokio::test]
async fn failed_restore_is_not_reported_as_success() {
    let (results, trace) = resize_case("maximized", &[true, true, false], 1).await;
    assert_eq!(results, [false]);
    assert_eq!(
        trace.bounds_requests.last(),
        Some(&json!({ "windowState": "maximized" }))
    );
}

#[tokio::test]
async fn failed_normalization_and_bounds_still_attempt_restore() {
    let (results, trace) = resize_case("fullscreen", &[false, false, true], 1).await;
    assert_eq!(results, [false]);
    assert_eq!(
        trace.bounds_requests.last(),
        Some(&json!({ "windowState": "fullscreen" }))
    );
}
