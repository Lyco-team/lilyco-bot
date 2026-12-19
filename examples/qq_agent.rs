//! QQ (OneBot v11) bot that forwards @-mentioned group messages and private
//! messages to a local `zerostack` agent and replies with its answer.
//!
//! Only users listed in `[qq] allowed_users` are served; group chats must
//! mention the bot. Replies go through the same rate limiter as `demo_qq`.
//!
//! Usage:
//!   ZEROSTACK_BIN=~/zerostack ZEROSTACK_MODEL=subq-savant-1.4-free \
//!     cargo run --features qq --example qq_agent -- --config lilyco-bot.toml

use std::process::ExitCode;
use std::sync::Arc;

use lilyco_bot::{BotConfig, BotDispatcher, DEFAULT_CONFIG_PATH};
use lilyco_core::error::AppError;
use lilyco_core::registry::{RegisteredCommand, Registry};
use lilyco_core::safety::SafetyTier;
use lilyco_core::schema::{ArgKind, ArgSchema, CommandSchema};

/// Run one prompt through the local zerostack binary and return its stdout.
fn run_zerostack(prompt: &str) -> Result<String, AppError> {
    let bin = std::env::var("ZEROSTACK_BIN").unwrap_or_else(|_| "zerostack".into());
    let out = std::process::Command::new(bin)
        .arg("--provider")
        .arg(std::env::var("ZEROSTACK_PROVIDER").unwrap_or_else(|_| "opencode-go".into()))
        .arg("--model")
        .arg(std::env::var("ZEROSTACK_MODEL").unwrap_or_else(|_| "subq-savant-1.4-free".into()))
        .arg("-p")
        .arg(prompt)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| AppError::Runtime(format!("spawn zerostack: {e}")))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() {
        Ok(stdout)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail: String = stderr.lines().rev().take(3).collect::<Vec<_>>().join(" | ");
        Err(AppError::Runtime(format!("zerostack failed: {tail}")))
    }
}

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
    let Some(qq_cfg) = cfg.qq.clone() else {
        eprintln!("Config error: missing [qq] section in {config_path}");
        return ExitCode::FAILURE;
    };

    let mut reg = Registry::new();
    let ask_schema = CommandSchema {
        name: "ask".into(),
        about: "Send a prompt to the zerostack agent".into(),
        args: vec![ArgSchema {
            name: "text".into(),
            kind: ArgKind::Text,
            required: true,
            about: "Prompt text".into(),
            default: None,
        }],
        subcommands: vec![],
        safety: SafetyTier::default(),
    };
    let mut cmd = RegisteredCommand::new("ask", ask_schema).with_handler(Arc::new(|_ctx, args| {
        let text = args.get("text").and_then(|v| v.as_str()).unwrap_or_default();
        let answer = run_zerostack(text)?;
        Ok(serde_json::json!({ "output": answer }))
    }));
    cmd.ui_messages = Some("[zh-CN]\nabout = \"交给 zerostack agent 处理\"\n");
    if let Err(err) = reg.register(cmd) {
        eprintln!("Failed to register command: {err}");
        return ExitCode::FAILURE;
    }

    let dispatcher = BotDispatcher::new(&cfg.app_name, reg).with_text_handler(Arc::new(|text| {
        run_zerostack(text).map_err(|e| e.to_string())
    }));
    if let Err(err) = lilyco_bot::qq::run_qq_bot(dispatcher, qq_cfg).await {
        eprintln!("QQ bot exited with error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
