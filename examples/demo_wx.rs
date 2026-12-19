//! Minimal WeChat (iLink) bot example backed by `lilyco_core::Registry`.
//!
//! Usage:
//!   cargo run --features wx --example demo_wx -- --config lilyco-bot.toml

use std::process::ExitCode;
use std::sync::Arc;

use lilyco_bot::wx::run_weixin_bot;
use lilyco_bot::{BotConfig, BotDispatcher, DEFAULT_CONFIG_PATH};
use lilyco_core::registry::{RegisteredCommand, Registry};
use lilyco_core::safety::SafetyTier;
use lilyco_core::schema::{ArgKind, ArgSchema, CommandSchema};

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let config_path = args
        .iter()
        .position(|a| a == "--config")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| DEFAULT_CONFIG_PATH.to_string());

    let cfg = match BotConfig::from_file(&config_path) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("Config error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let Some(wx_cfg) = cfg.platforms.weixin.clone() else {
        eprintln!("Config error: missing [weixin] section in {config_path}");
        return ExitCode::FAILURE;
    };

    let mut reg = Registry::new();
    let echo_schema = CommandSchema {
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
    let cmd = RegisteredCommand::new("echo", echo_schema).with_handler(Arc::new(|_ctx, args| {
        let text = args.get("text").and_then(|v| v.as_str()).unwrap_or_default();
        Ok(serde_json::json!({ "output": text }))
    }));
    if let Err(err) = reg.register(cmd) {
        eprintln!("Failed to register command: {err}");
        return ExitCode::FAILURE;
    }

    let dispatcher = BotDispatcher::new(&cfg.app_name, reg);
    match run_weixin_bot(dispatcher, wx_cfg).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("WeChat bot exited with error: {err}");
            ExitCode::FAILURE
        }
    }
}
