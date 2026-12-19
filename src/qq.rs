//! QQ / OneBot v11 adapter (`feature = "qq"`, powered by `onebot_v11`).
//!
//! Implements the reverse-WebSocket side of OneBot v11: the NapCat / LLOneBot
//! implementation connects to us, we consume message events through the shared
//! [`BotDispatcher`] and send replies back over the same socket.
//!
//! The event → [`IncomingMessage`] mapping ([`map_event`]) and reply routing
//! ([`reply_payload`]) are pure functions so they can be unit-tested without a
//! live QQ connection.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use onebot_v11::api::payload::{ApiPayload, SendMsg};
use onebot_v11::connect::ws_reverse::{ReverseWsConfig, ReverseWsConnect};
use onebot_v11::event::message::Message;
use onebot_v11::message::segment::MessageSegment;
use onebot_v11::Event;

use crate::config::QqBotConfig;
use crate::dispatcher::{BotDispatcher, IncomingMessage, OutgoingReply};

/// Sliding-window limiter for outgoing messages.
///
/// QQ risk-control flags accounts that burst messages, so sends are capped to
/// `limit` per `window`. `try_acquire` returns how long to wait before the next
/// send is allowed (`None` when a slot is free right now).
#[derive(Debug, Clone)]
pub struct RateLimiter {
    limit: usize,
    window: Duration,
    sent: Arc<Mutex<VecDeque<Instant>>>,
}

impl RateLimiter {
    pub fn new(limit: u32, window: Duration) -> Self {
        Self {
            limit: limit as usize,
            window,
            sent: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// Reserve a slot if one is free, otherwise return the wait needed.
    pub fn try_acquire(&self) -> Option<Duration> {
        let now = Instant::now();
        let mut sent = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        while sent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= self.window)
        {
            sent.pop_front();
        }
        if sent.len() < self.limit {
            sent.push_back(now);
            None
        } else {
            let oldest = *sent.front().expect("non-empty when at limit");
            Some(self.window.saturating_sub(now.duration_since(oldest)))
        }
    }
}

/// Where a reply must be sent back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyTarget {
    Group(i64),
    Private(i64),
}

/// Convert one OneBot message event into a [`IncomingMessage`] plus its reply target.
///
/// `self_id` is the bot's own QQ number and is used to strip `@bot` mentions.
/// Returns `None` for non-message events.
pub fn map_event(ev: &Event, self_id: i64, default_locale: &str) -> Option<(IncomingMessage, ReplyTarget)> {
    let Event::Message(msg) = ev else {
        return None;
    };
    let (segments, user_id, target) = match msg {
        Message::GroupMessage(g) => (
            &g.message,
            g.user_id,
            ReplyTarget::Group(g.group_id),
        ),
        Message::PrivateMessage(p) => (&p.message, p.user_id, ReplyTarget::Private(p.user_id)),
    };
    let text = segments_to_text(segments, self_id);
    // Media can't be read as text: fetch the first image/record to a local file
    // so the handler can open it (image reading, transcription, …).
    let attachment_path = fetch_first_media(segments);
    Some((
        IncomingMessage {
            platform: "qq-onebot11",
            chat_id: match target {
                ReplyTarget::Group(id) | ReplyTarget::Private(id) => id.to_string(),
            },
            user_id: user_id.to_string(),
            language_code: Some(default_locale.to_string()),
            text,
            attachment_path,
        },
        target,
    ))
}

/// Download the first image or record segment into the temp dir. Returns the
/// local path on success; failures are logged and treated as no attachment.
fn fetch_first_media(segments: &[MessageSegment]) -> Option<String> {
    let (url, fallback_ext) = segments.iter().find_map(|seg| match seg {
        MessageSegment::Image { data } => data.url.as_deref().map(|u| (u, "png")),
        MessageSegment::Record { data } => data.url.as_deref().map(|u| (u, "silk")),
        _ => None,
    })?;
    // NapCat URLs carry no meaningful suffix, so sniff the real format from
    // the URL path, falling back to the segment kind.
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = match path.rsplit('.').next() {
        Some(e)
            if matches!(
                e.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "silk" | "amr" | "wav" | "mp3" | "ogg"
            ) =>
        {
            e.to_ascii_lowercase()
        }
        _ => fallback_ext.to_string(),
    };
    let path = std::env::temp_dir().join(format!(
        "qq-media-{}-{}.{ext}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or_default()
    ));
    let status = std::process::Command::new("curl")
        .args(["-sSL", "--max-time", "30", "-o"])
        .arg(&path)
        .arg(url)
        .status();
    match status {
        Ok(s) if s.success() => Some(path.display().to_string()),
        other => {
            tracing::warn!("failed to download QQ media {url}: {other:?}");
            None
        }
    }
}

/// Flatten OneBot message segments into plain text (`@bot` mention removed).
pub fn segments_to_text(segments: &[MessageSegment], self_id: i64) -> String {
    let mut out = String::new();
    for seg in segments {
        match seg {
            MessageSegment::Text { data } => out.push_str(&data.text),
            MessageSegment::At { data } if data.qq == self_id.to_string() => {}
            MessageSegment::At { data } => {
                if !out.is_empty() && !out.ends_with(char::is_whitespace) {
                    out.push(' ');
                }
                out.push('@');
                out.push_str(&data.qq);
                out.push(' ');
            }
            // Media arrives as placeholders so the handler knows what was sent;
            // the file itself is reachable through the segment's `file` field.
            MessageSegment::Image { data } => {
                out.push_str(&format!("[图片 {}]", data.file));
            }
            MessageSegment::Record { data } => {
                out.push_str(&format!("[语音 {}]", data.file));
            }
            MessageSegment::Face { data } => {
                out.push_str(&format!("[表情 {}]", data.id));
            }
            MessageSegment::MFace { data } => {
                out.push_str(&format!("[表情 {}]", data.summary));
            }
            MessageSegment::Video { data } => {
                out.push_str(&format!("[视频 {}]", data.file));
            }
            MessageSegment::File { data } => {
                out.push_str(&format!("[文件 {}]", data.file));
            }
            _ => {}
        }
    }
    out.trim().to_string()
}

/// Whether a message event mentions the bot (by `@` segment or `[CQ:at,qq=…]`).
pub fn was_mentioned(ev: &Event, self_id: i64) -> bool {
    let Event::Message(msg) = ev else {
        return false;
    };
    let segments = match msg {
        Message::GroupMessage(g) => &g.message,
        Message::PrivateMessage(p) => &p.message,
    };
    segments.iter().any(|seg| match seg {
        MessageSegment::At { data } => data.qq == self_id.to_string(),
        _ => false,
    })
}

/// Synthesize a voice clip for `text` through the desk-server TTS endpoint.
///
/// Only runs when `QQ_VOICE_REPLY` is set (truthy); returns the audio file path.
async fn synthesize_voice(text: &str) -> Option<String> {
    if !std::env::var("QQ_VOICE_REPLY").is_ok_and(|v| !v.is_empty() && v != "0" && v != "false") {
        return None;
    }
    let base = std::env::var("DESK_SERVER_URL").unwrap_or_else(|_| "http://127.0.0.1:4895".into());
    let body = serde_json::json!({ "text": text, "backend": "auto" }).to_string();
    // NapCat resolves `file` as a URL or a path inside its container, so write
    // the clip under QQ_MEDIA_DIR (a host dir mounted into the container).
    let dir = std::env::var("QQ_MEDIA_DIR").unwrap_or_else(|_| std::env::temp_dir().display().to_string());
    let path = std::path::Path::new(&dir).join(format!(
        "qq-voice-{}-{}.wav",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or_default()
    ));
    let out = std::process::Command::new("curl")
        .args(["-sS", "--max-time", "60", "-X", "POST"])
        .arg(format!("{base}/api/tts/speak"))
        .args(["-H", "Content-Type: application/json", "-d", &body, "-o"])
        .arg(&path)
        .output()
        .ok()?;
    if !out.status.success() || !path.is_file() {
        tracing::warn!("TTS request failed");
        return None;
    }
    Some(path.display().to_string())
}

/// Build the OneBot API payload for an [`OutgoingReply`] addressed to `target`.
///
/// QQ has no editable progress message, so long replies are sent as-is and the
/// OneBot implementation handles chunking.
pub fn reply_payload(target: &ReplyTarget, reply: &OutgoingReply) -> ApiPayload {
    let (group_id, user_id) = match *target {
        ReplyTarget::Group(id) => (Some(id), None),
        ReplyTarget::Private(id) => (None, Some(id)),
    };
    ApiPayload::SendMsg(SendMsg {
        message_type: if group_id.is_some() {
            onebot_v11::api::payload::MessageType::Group
        } else {
            onebot_v11::api::payload::MessageType::Private
        },
        user_id,
        group_id,
        message: reply_message(&reply.text, reply.output_file.as_deref()),
        auto_escape: true,
    })
}

/// Turn a reply into OneBot segments: text first, then attached media.
///
/// `output_file` is classified by extension: images are sent as `image`,
/// audio as `record`, and anything else is sent as a QQ `file`.
fn reply_message(text: &str, output_file: Option<&str>) -> Vec<MessageSegment> {
    const IMAGES: [&str; 6] = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp"];
    const AUDIO: [&str; 6] = [".mp3", ".wav", ".silk", ".amr", ".ogg", ".flac"];
    let mut segments = vec![MessageSegment::text(text)];
    if let Some(file) = output_file {
        let lower = file.to_ascii_lowercase();
        if IMAGES.iter().any(|ext| lower.ends_with(ext)) {
            segments.push(MessageSegment::image(
                file,
                None::<String>,
                None::<String>,
                None,
                None,
                None,
            ));
        } else if AUDIO.iter().any(|ext| lower.ends_with(ext)) {
            segments.push(MessageSegment::record(
                file,
                None,
                None::<String>,
                None,
                None,
                None,
            ));
        } else {
            segments.push(MessageSegment::file(file, None::<String>));
        }
    }
    segments
}

/// Handle a raw OneBot v11 text message via the shared [`BotDispatcher`] (no live connection).
pub async fn handle_onebot_text(
    dispatcher: &BotDispatcher,
    chat_id: impl Into<String>,
    user_id: impl Into<String>,
    text: impl Into<String>,
) -> OutgoingReply {
    dispatcher
        .handle(IncomingMessage {
            platform: "qq-onebot11",
            chat_id: chat_id.into(),
            user_id: user_id.into(),
            language_code: Some("zh-CN".into()),
            text: text.into(),
            attachment_path: None,
        })
        .await
}

/// Start listening for a OneBot implementation connecting over reverse WebSocket.
pub async fn run_qq_bot(dispatcher: BotDispatcher, cfg: QqBotConfig) -> Result<(), String> {
    let (host, port) = cfg
        .listen_addr
        .rsplit_once(':')
        .ok_or_else(|| format!("invalid [qq].listen_addr '{}' (expected host:port)", cfg.listen_addr))?;
    let port: u16 = port
        .parse()
        .map_err(|e| format!("invalid port in [qq].listen_addr '{}': {e}", cfg.listen_addr))?;

    // `onebot_v11` rejects every connection when `access_token` is `None`
    // (it compares the incoming `Authorization` header against `None`), so an
    // empty token is passed as an empty string, which it accepts.
    let access_token = Some(cfg.access_token.clone().unwrap_or_default());
    let conn = ReverseWsConnect::new(ReverseWsConfig {
        host: host.to_string(),
        port,
        suffix: "/onebot/v11".to_string(),
        access_token,
    })
    .await
    .map_err(|e| format!("QQ reverse WS connect failed: {e}"))?;

    let self_id: i64 = conn
        .r#bot_id
        .read()
        .await
        .as_deref()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    tracing::info!("OneBot client connected (self_id={self_id}), listening on {}", cfg.listen_addr);

    let allowed = Arc::new(cfg.allowed_users.clone());
    let limiter = RateLimiter::new(cfg.rate_limit, Duration::from_secs(cfg.rate_window_secs));
    let dispatcher = Arc::new(dispatcher);
    let mut events = conn.subscribe().await;
    loop {
        let ev = match events.recv().await {
            Ok(ev) => ev,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!("dropped {n} OneBot events (slow consumer)");
                continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        };
        let Some((incoming, target)) = map_event(&ev, self_id, "zh-CN") else {
            continue;
        };
        if !allowed.is_empty() {
            match incoming.user_id.parse::<i64>() {
                Ok(uid) if allowed.contains(&uid) => {}
                _ => continue,
            }
        }
        // Group chats are only answered when the bot is mentioned, so it never
        // replies to unrelated chatter. Private messages are always handled.
        let mentioned = matches!(target, ReplyTarget::Private(_)) || was_mentioned(&ev, self_id);
        tracing::debug!("QQ event: mentioned={mentioned}, target={target:?}");
        if !mentioned {
            continue;
        }
        let dispatcher = Arc::clone(&dispatcher);
        let conn = Arc::clone(&conn);
        let limiter = limiter.clone();
        tokio::spawn(async move {
            let reply = dispatcher.handle(incoming).await;
            // Respect the outgoing rate limit before touching the QQ API.
            while let Some(wait) = limiter.try_acquire() {
                tracing::info!(
                    "QQ rate limit reached, delaying reply by {:.0}s",
                    wait.as_secs_f64()
                );
                tokio::time::sleep(wait.max(Duration::from_millis(100))).await;
            }
            let payload = reply_payload(&target, &reply);
            match conn.clone().call_api(payload).await {
                // NapCat answers `send_msg` with `data: null` when the QQ kernel
                // send times out, and `onebot_v11` then fails to parse the empty
                // response. The message may still be delivered, so this is a
                // warning, not a hard failure.
                Err(e) if e.to_string().contains("SendMsgResponse") => {
                    tracing::warn!("QQ send_msg returned no data (kernel timeout?): {e}");
                }
                Err(e) => tracing::warn!("failed to send QQ reply: {e}"),
                Ok(_) => {}
            }
            // Optional voice reply: synthesize the answer and send it as a
            // record segment. Failures stay silent (the text already went out).
            if let Some(audio) = synthesize_voice(&reply.text).await {
                let voice = OutgoingReply {
                    text: String::new(),
                    is_error: false,
                    output_file: Some(audio),
                };
                match conn.clone().call_api(reply_payload(&target, &voice)).await {
                    Err(e) => tracing::warn!("failed to send QQ voice reply: {e}"),
                    Ok(_) => {}
                }
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> MessageSegment {
        MessageSegment::text(s)
    }

    #[test]
    fn strips_self_mention_and_keeps_other_ats() {
        let segs = vec![
            MessageSegment::at("10001"),
            text(" /help"),
            MessageSegment::at("20002"),
        ];
        assert_eq!(segments_to_text(&segs, 10001), "/help @20002");
    }

    #[test]
    fn rate_limiter_allows_up_to_limit_then_waits() {
        let limiter = RateLimiter::new(2, Duration::from_secs(600));
        assert_eq!(limiter.try_acquire(), None);
        assert_eq!(limiter.try_acquire(), None);
        let wait = limiter.try_acquire().expect("third send must wait");
        assert!(wait > Duration::from_secs(590));
    }

    #[test]
    fn reply_message_appends_image_only_for_image_files() {
        let segs = reply_message("hi", Some("/tmp/shot.PNG"));
        assert_eq!(segs.len(), 2);
        assert!(matches!(segs[1], MessageSegment::Image { .. }));

        let segs = reply_message("hi", Some("/tmp/voice.ogg"));
        assert!(matches!(segs[1], MessageSegment::Record { .. }));

        let segs = reply_message("hi", Some("/tmp/report.pdf"));
        assert!(matches!(segs[1], MessageSegment::File { .. }));

        let segs = reply_message("hi", None);
        assert_eq!(segs.len(), 1);
    }

    #[test]
    fn segments_to_text_marks_media_placeholders() {
        let segs = vec![
            MessageSegment::image("a.png", None::<String>, None::<String>, None, None, None),
            MessageSegment::face("14"),
            text(" hello"),
        ];
        assert_eq!(segments_to_text(&segs, 1), "[图片 a.png][表情 14] hello");
    }

    #[test]
    fn reply_payload_routes_group_and_private() {
        let reply = OutgoingReply { text: "ok".into(), is_error: false, output_file: None };
        match reply_payload(&ReplyTarget::Group(42), &reply) {
            ApiPayload::SendMsg(m) => {
                assert_eq!(m.group_id, Some(42));
                assert_eq!(m.user_id, None);
            }
            other => panic!("unexpected payload: {other:?}"),
        }
        match reply_payload(&ReplyTarget::Private(7), &reply) {
            ApiPayload::SendMsg(m) => {
                assert_eq!(m.group_id, None);
                assert_eq!(m.user_id, Some(7));
            }
            other => panic!("unexpected payload: {other:?}"),
        }
    }
}
