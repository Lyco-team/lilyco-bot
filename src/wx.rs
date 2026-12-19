//! WeChat iLink Bot adapter (`feature = "wx"`, powered by `weixin-agent` MIT SDK).
//!
//! Bridges WeChat iLink messages into the shared [`BotDispatcher`] and keeps
//! the long-poll loop running until the process exits.

use std::sync::Arc;

use weixin_agent::{
    MessageContext, MessageHandler, Result as WxResult, WeixinClient, WeixinConfig,
};

use crate::config::WxBotConfig;
use crate::dispatcher::{BotDispatcher, IncomingMessage, OutgoingReply};

/// Handle a WeChat iLink text message via the shared [`BotDispatcher`].
pub async fn handle_weixin_text(
    dispatcher: &BotDispatcher,
    chat_id: impl Into<String>,
    user_id: impl Into<String>,
    text: impl Into<String>,
) -> OutgoingReply {
    dispatcher
        .handle(IncomingMessage {
            platform: "wechat-ilink",
            chat_id: chat_id.into(),
            user_id: user_id.into(),
            language_code: Some("zh-CN".into()),
            text: text.into(),
            attachment_path: None,
        })
        .await
}

/// Dispatcher-backed handler for the iLink long-poll monitor.
struct DispatcherHandler {
    dispatcher: Arc<BotDispatcher>,
    allowed_users: Arc<Vec<String>>,
    sync_file: String,
}

#[async_trait::async_trait]
impl MessageHandler for DispatcherHandler {
    async fn on_message(&self, ctx: &MessageContext) -> WxResult<()> {
        if !self.allowed_users.is_empty() && !self.allowed_users.contains(&ctx.from) {
            return Ok(());
        }
        let Some(text) = ctx.body.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
            return Ok(());
        };
        let reply = handle_weixin_text(&self.dispatcher, ctx.from.clone(), ctx.from.clone(), text).await;
        ctx.reply_text(&reply.text).await?;
        Ok(())
    }

    async fn on_sync_buf_updated(&self, sync_buf: &str) -> WxResult<()> {
        // Persist the cursor so a restart does not replay old messages.
        std::fs::write(&self.sync_file, sync_buf)?;
        Ok(())
    }
}

/// Run the WeChat bot until shutdown. Blocks the calling task.
pub async fn run_weixin_bot(dispatcher: BotDispatcher, cfg: WxBotConfig) -> WxResult<()> {
    let mut builder = WeixinConfig::builder().token(cfg.token.clone());
    if let Some(base) = cfg.base_url.clone() {
        builder = builder.base_url(base);
    }
    let config = builder.build()?;

    let sync_buf = std::fs::read_to_string(&cfg.sync_file)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let handler = DispatcherHandler {
        dispatcher: Arc::new(dispatcher),
        allowed_users: Arc::new(cfg.allowed_users.clone()),
        sync_file: cfg.sync_file.clone(),
    };
    let client = WeixinClient::builder(config)
        .on_message(handler)
        .build()?;
    client.start(sync_buf).await
}
