//! Discord adapter (`feature = "discord"`, powered by `serenity`).
//!
//! Bridges Discord gateway messages into the shared [`BotDispatcher`]. The
//! event → [`IncomingMessage`] mapping ([`map_message`]) is a pure function so it
//! can be unit-tested without a live gateway connection.

use serenity::all::{ChannelId, Context, EventHandler, Message, Ready};
use serenity::async_trait;

use crate::config::DiscordBotConfig;
use crate::dispatcher::{BotDispatcher, IncomingMessage, OutgoingReply};

/// Discord rejects messages longer than this many characters.
pub const MAX_MESSAGE_LEN: usize = 2000;

/// Split `text` into chunks that Discord will accept, preferring newline boundaries.
pub fn split_message(text: &str, max: usize) -> Vec<String> {
    if text.len() <= max {
        return vec![text.to_string()];
    }
    let mut chunks = Vec::new();
    let mut rest = text;
    while rest.len() > max {
        let mut cut = max;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let cut = rest[..cut].rfind('\n').unwrap_or(cut);
        chunks.push(rest[..cut].to_string());
        rest = rest[cut..].trim_start_matches('\n');
    }
    if !rest.is_empty() {
        chunks.push(rest.to_string());
    }
    chunks
}

/// Convert a Discord [`Message`] into an [`IncomingMessage`], ignoring bots and empty text.
pub fn map_message(msg: &Message) -> Option<IncomingMessage> {
    if msg.author.bot {
        return None;
    }
    let text = msg.content.trim();
    if text.is_empty() {
        return None;
    }
    Some(IncomingMessage {
        platform: "discord",
        chat_id: msg.channel_id.get().to_string(),
        user_id: msg.author.id.get().to_string(),
        language_code: None,
        text: msg.content.clone(),
        attachment_path: msg
            .attachments
            .first()
            .map(|a| a.url.clone()),
    })
}

struct Handler {
    dispatcher: BotDispatcher,
    allowed_users: Vec<u64>,
    allowed_guilds: Vec<u64>,
}

#[async_trait]
impl EventHandler for Handler {
    async fn ready(&self, _ctx: Context, ready: Ready) {
        tracing::info!("Discord bot connected as {}", ready.user.name);
    }

    async fn message(&self, ctx: Context, msg: Message) {
        if !self.allowed_guilds.is_empty() {
            match msg.guild_id {
                Some(g) if self.allowed_guilds.contains(&g.get()) => {}
                _ => return,
            }
        }
        if !self.allowed_users.is_empty() && !self.allowed_users.contains(&msg.author.id.get()) {
            return;
        }
        let Some(incoming) = map_message(&msg) else {
            return;
        };
        let reply: OutgoingReply = self.dispatcher.handle(incoming).await;
        for chunk in split_message(&reply.text, MAX_MESSAGE_LEN) {
            if let Err(e) = ChannelId::new(msg.channel_id.get()).say(&ctx.http, &chunk).await {
                tracing::warn!("failed to send Discord reply: {e}");
                break;
            }
        }
        if let Some(out_file) = reply.output_file {
            let channel = ChannelId::new(msg.channel_id.get());
            match serenity::all::CreateAttachment::path(&out_file).await {
                Ok(attachment) => {
                    let builder = serenity::all::CreateMessage::new().add_file(attachment);
                    if let Err(e) = channel.send_message(&ctx.http, builder).await {
                        tracing::warn!("failed to upload Discord output file: {e}");
                    }
                }
                Err(e) => tracing::warn!("failed to open output file '{out_file}': {e}"),
            }
        }
    }
}

/// Connect to Discord and serve messages until the process exits.
pub async fn run_discord_bot(dispatcher: BotDispatcher, cfg: DiscordBotConfig) -> Result<(), String> {
    use serenity::prelude::*;

    let intents = GatewayIntents::GUILD_MESSAGES
        | GatewayIntents::DIRECT_MESSAGES
        | GatewayIntents::MESSAGE_CONTENT;
    let handler = Handler {
        dispatcher,
        allowed_users: cfg.allowed_users.clone(),
        allowed_guilds: cfg.allowed_guilds.clone(),
    };
    let mut client = Client::builder(&cfg.token, intents)
        .event_handler(handler)
        .await
        .map_err(|e| format!("Discord client init failed: {e}"))?;
    client
        .start()
        .await
        .map_err(|e| format!("Discord client exited with error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_one_chunk() {
        assert_eq!(split_message("hi", 2000), vec!["hi".to_string()]);
    }

    #[test]
    fn long_text_is_split_preferring_newlines() {
        let text = format!("{}\n{}", "a".repeat(10), "b".repeat(10));
        let chunks = split_message(&text, 12);
        assert_eq!(chunks, vec!["aaaaaaaaaa".to_string(), "bbbbbbbbbb".to_string()]);
    }

    #[test]
    fn split_respects_utf8_boundaries() {
        let text = "你好世界你好世界";
        let chunks = split_message(text, 7);
        assert!(chunks.iter().all(|c| c.len() <= 7));
        assert_eq!(chunks.concat(), text);
    }
}
