//! `Input.insertText` against a private scripted CDP peer; no Chromium.
//! The caller types the text through XTEST whenever it is told the CDP path
//! did not inject it, so a wrong `false` here is a doubled character.

use super::*;
use tokio::net::TcpListener;

enum PeerReply {
    Result,
    Error,
    /// The command arrives, the reply never does.
    Silent,
}

/// Returns (reported as injected, connection kept, request the peer saw).
async fn insert_text(reply: PeerReply) -> (bool, bool, Value) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let peer = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
        let request: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        let answer = match reply {
            PeerReply::Result => Some(json!({"id": request["id"], "result": {}})),
            PeerReply::Error => Some(json!({"id": request["id"], "error": {
                "code": -32000, "message": "scripted insertText rejection"
            }})),
            PeerReply::Silent => None,
        };
        if let Some(answer) = answer {
            ws.send(Message::Text(answer.to_string().into()))
                .await
                .unwrap();
        }
        // A slow peer is still connected. A second command would be a retry
        // of text that may already have been inserted.
        while let Some(message) = ws.next().await {
            if message.unwrap().is_close() {
                break;
            }
            panic!("unexpected extra command");
        }
        request
    });
    let (mut ws, _) = connect_async(format!("ws://{address}")).await.unwrap();
    let shared = Arc::new(Mutex::new(PageHintState {
        visible: true,
        focused: true,
        ..Default::default()
    }));
    let (response, response_rx) = oneshot::channel();
    let mut id = 1;
    let kept = handle_text_command(
        &mut ws,
        &shared,
        TextCommand {
            text: "\u{e9}".to_owned(),
            deadline: tokio::time::Instant::now() + Duration::from_secs(5),
            response,
        },
        &mut id,
    )
    .await;
    let injected = response_rx.await.unwrap();
    ws.close(None).await.unwrap();
    let request = peer.await.unwrap();
    (injected, kept, request)
}

#[tokio::test]
async fn written_but_unacknowledged_text_is_not_handed_to_the_xtest_fallback() {
    // The client's own reply deadline drives this exchange; no test sleep.
    let (injected, kept, request) =
        tokio::time::timeout(Duration::from_secs(3), insert_text(PeerReply::Silent))
            .await
            .unwrap();
    assert_eq!(request["method"], "Input.insertText");
    assert_eq!(request["params"]["text"], "\u{e9}");
    assert!(injected, "Chromium may still insert the text it was sent");
    assert!(
        !kept,
        "a connection that stopped answering is still replaced"
    );
}

#[tokio::test]
async fn rejected_text_still_falls_back_and_acknowledged_text_does_not() {
    let (injected, kept, _) =
        tokio::time::timeout(Duration::from_secs(3), insert_text(PeerReply::Error))
            .await
            .unwrap();
    assert!(!injected, "an explicit error proves nothing was inserted");
    assert!(!kept);

    let (injected, kept, _) =
        tokio::time::timeout(Duration::from_secs(3), insert_text(PeerReply::Result))
            .await
            .unwrap();
    assert!(injected);
    assert!(kept);
}

#[tokio::test]
async fn text_that_was_never_written_falls_back() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let peer = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(message) = ws.next().await {
            match message {
                Ok(message) if message.is_close() => break,
                Ok(_) => panic!("no command may reach the peer"),
                Err(_) => break,
            }
        }
    });
    let (mut ws, _) = connect_async(format!("ws://{address}")).await.unwrap();
    ws.close(None).await.unwrap();
    let shared = Arc::new(Mutex::new(PageHintState {
        visible: true,
        focused: true,
        ..Default::default()
    }));
    let (response, response_rx) = oneshot::channel();
    let mut id = 1;
    let kept = handle_text_command(
        &mut ws,
        &shared,
        TextCommand {
            text: "\u{e9}".to_owned(),
            deadline: tokio::time::Instant::now() + Duration::from_secs(5),
            response,
        },
        &mut id,
    )
    .await;
    assert!(!response_rx.await.unwrap());
    assert!(!kept);
    peer.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn dispatcher_outwaits_a_text_command_that_is_still_in_flight() {
    let text_timeout = Duration::from_millis(DEFAULT_TEXT_CMD_TIMEOUT_MS);
    let (wheel_tx, _wheel_rx) = mpsc::channel::<WheelCommand>(1);
    let (text_tx, mut text_rx) = mpsc::channel::<TextCommand>(1);
    // Stand-in for the hint task: busy with its probe until just before the
    // command expires, then the written command goes unanswered for the full
    // reply timeout and is reported as injected.
    let task = tokio::spawn(async move {
        let cmd = text_rx.recv().await.unwrap();
        tokio::time::sleep_until(cmd.deadline - Duration::from_millis(1)).await;
        tokio::time::sleep(Duration::from_millis(EVAL_TIMEOUT_MS)).await;
        let _ = cmd.response.send(true);
    });
    let handle = BrowserCdpHandle {
        task,
        wheel_tx,
        text_tx,
        wheel_timeout: Duration::from_millis(DEFAULT_WHEEL_CMD_TIMEOUT_MS),
        wheel_step_interval: Duration::from_millis(DEFAULT_WHEEL_STEP_INTERVAL_MS),
        text_timeout,
    };
    assert!(
        handle.dispatch_text("\u{e9}".to_owned()).await,
        "giving up while the command is in flight lets XTEST type it again"
    );
}
