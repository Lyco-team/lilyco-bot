//! End-to-end test of the QQ reverse-WS path with a fake OneBot v11 client.
//!
//! Runs the real `run_qq_bot` listener, connects as NapCat would, sends a group
//! message and asserts the bot replies with `send_msg` back to the same group.

#![cfg(feature = "qq")]

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use lilyco_bot::qq::run_qq_bot;
use lilyco_bot::{BotDispatcher, QqBotConfig};
use lilyco_core::registry::{RegisteredCommand, Registry};
use lilyco_core::safety::SafetyTier;
use lilyco_core::schema::{ArgKind, ArgSchema, CommandSchema};
use tokio_tungstenite::tungstenite::Message as WsMessage;

fn echo_registry() -> Registry {
    let mut reg = Registry::new();
    let schema = CommandSchema {
        name: "echo".into(),
        about: "Echo back a message".into(),
        args: vec![ArgSchema {
            name: "text".into(),
            kind: ArgKind::Text,
            required: true,
            about: "Message text".into(),
            default: None,
        }],
        subcommands: vec![],
        safety: SafetyTier::default(),
    };
    let cmd = RegisteredCommand::new("echo", schema).with_handler(Arc::new(|_ctx, args| {
        let text = args.get("text").and_then(|v| v.as_str()).unwrap_or_default();
        Ok(serde_json::json!({ "output": text }))
    }));
    reg.register(cmd).expect("register echo");
    reg
}

async fn free_port() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn fake_onebot_client_gets_group_reply() {
    let port = free_port().await;
    let cfg = QqBotConfig {
        listen_addr: format!("127.0.0.1:{port}"),
        access_token: None,
        allowed_users: vec![],
        rate_limit: 6,
        rate_window_secs: 600,
    };
    let dispatcher = BotDispatcher::new("TestBot", echo_registry());
    let server = tokio::spawn(run_qq_bot(dispatcher, cfg));

    let url = format!("ws://127.0.0.1:{port}/onebot/v11");
    let (mut ws, _) = loop {
        match tokio_tungstenite::connect_async(&url).await {
            Ok(conn) => break conn,
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    };

    let event = serde_json::json!({
        "time": 1_700_000_000,
        "self_id": 10001,
        "post_type": "message",
        "message_type": "group",
        "sub_type": "normal",
        "message_id": 42,
        "group_id": 987654,
        "user_id": 10002,
        "anonymous": null,
        "message": [{ "type": "at", "data": { "qq": "10001" } }, { "type": "text", "data": { "text": " /echo text=hello" } }],
        "raw_message": "[CQ:at,qq=10001] /echo text=hello",
        "font": 0,
        "sender": { "user_id": 10002, "nickname": "tester", "sex": "unknown", "age": 0 }
    });
    ws.send(WsMessage::Text(event.to_string())).await.unwrap();

    let frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("reply within 5s")
        .expect("frame")
        .expect("ok frame");
    let text = frame.into_text().unwrap();
    let sent: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(sent["action"], "send_msg");
    assert_eq!(sent["params"]["group_id"], 987654);
    assert!(sent["params"]["message"][0]["data"]["text"]
        .as_str()
        .unwrap()
        .contains("hello"));

    server.abort();
}

#[tokio::test]
async fn group_message_without_mention_is_ignored() {
    let port = free_port().await;
    let cfg = QqBotConfig {
        listen_addr: format!("127.0.0.1:{port}"),
        access_token: None,
        allowed_users: vec![],
        rate_limit: 6,
        rate_window_secs: 600,
    };
    let dispatcher = BotDispatcher::new("TestBot", echo_registry());
    let server = tokio::spawn(run_qq_bot(dispatcher, cfg));

    let url = format!("ws://127.0.0.1:{port}/onebot/v11");
    let (mut ws, _) = loop {
        match tokio_tungstenite::connect_async(&url).await {
            Ok(conn) => break conn,
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    };

    let event = serde_json::json!({
        "time": 1_700_000_000,
        "self_id": 10001,
        "post_type": "message",
        "message_type": "group",
        "sub_type": "normal",
        "message_id": 43,
        "group_id": 987654,
        "user_id": 10002,
        "anonymous": null,
        "message": [{ "type": "text", "data": { "text": "随便聊天 /echo text=hello" } }],
        "raw_message": "随便聊天 /echo text=hello",
        "font": 0,
        "sender": { "user_id": 10002, "nickname": "tester", "sex": "unknown", "age": 0 }
    });
    ws.send(WsMessage::Text(event.to_string())).await.unwrap();

    let frame = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
    assert!(frame.is_err(), "bot must stay silent without an @mention");

    server.abort();
}
