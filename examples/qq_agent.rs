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

fn is_image(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn is_audio(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".silk", ".amr", ".wav", ".mp3", ".ogg", ".flac"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// Extract text from an image with tesseract (eng+chi_sim when installed).
/// Returns `None` when tesseract is missing or recognizes nothing.
fn ocr_image(path: &str) -> Option<String> {
    let langs = std::env::var("OCR_LANGS").unwrap_or_else(|_| "eng+chi_sim".into());
    let out = std::process::Command::new("tesseract")
        .args([path, "stdout", "-l", &langs])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Transcribe an audio file through the desk-server ASR endpoint by sending
/// the file as base64 WAV (`/api/asr/transcribe`).
fn transcribe_audio(path: &str) -> Option<String> {
    let base = std::env::var("DESK_SERVER_URL").unwrap_or_else(|_| "http://127.0.0.1:4895".into());
    let wav = to_wav(path)?;
    let b64 = std::process::Command::new("base64")
        .args(["-w", "0", &wav])
        .output()
        .ok()?;
    let b64 = String::from_utf8_lossy(&b64.stdout).to_string();
    let body = serde_json::json!({ "wav_base64": b64, "language": "auto" }).to_string();
    let out = std::process::Command::new("curl")
        .args(["-sS", "--max-time", "60", "-X", "POST"])
        .arg(format!("{base}/api/asr/transcribe"))
        .args(["-H", "Content-Type: application/json", "-d", &body])
        .output()
        .ok()?;
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    json.get("text")?.as_str().map(str::to_string)
}

/// QQ voice is SILK/AMR; the ASR endpoint wants 16-bit PCM WAV.
fn to_wav(path: &str) -> Option<String> {
    if path.to_ascii_lowercase().ends_with(".wav") {
        return Some(path.to_string());
    }
    let dest = format!("{path}.wav");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-i", path, "-ar", "16000", "-ac", "1", "-c:a", "pcm_s16le"])
        .arg(&dest)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        return Some(dest);
    }
    tracing::warn!("ffmpeg failed to convert {path}");
    None
}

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
        Ok(upload_to_kuake(&stdout).unwrap_or(stdout))
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail: String = stderr.lines().rev().take(3).collect::<Vec<_>>().join(" | ");
        Err(AppError::Runtime(format!("zerostack failed: {tail}")))
    }
}

/// When the answer is long, put it in a file and upload it to Quark Drive via
/// the `kuake` CLI, returning a share link the user can open themselves.
/// Short answers are returned unchanged.
fn upload_to_kuake(answer: &str) -> Option<String> {
    const LONG: usize = 1500;
    if answer.chars().count() < LONG {
        return None;
    }
    // kuake-studio's CLI: `upload --file <abs> --dest <full remote path>`.
    let bin = std::env::var("KUAKE_BIN").unwrap_or_else(|_| "kuake-studio".into());
    let remote_dir = std::env::var("KUAKE_DIR").unwrap_or_else(|_| "/qq".into());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let path = std::env::temp_dir().join(format!("qq-answer-{stamp}.md"));
    std::fs::write(&path, answer).ok()?;
    let local = path.display().to_string();
    let remote = format!("{remote_dir}/{}", path.file_name()?.to_string_lossy());
    let upload = std::process::Command::new(&bin)
        .args(["upload", "--file", &local, "--dest", &remote])
        .output()
        .ok()?;
    let _ = std::fs::remove_file(&path);
    if !upload.status.success() {
        return None;
    }
    let share = std::process::Command::new(&bin)
        .args(["share", "--path", &remote, "--days", "7", "--json"])
        .output()
        .ok()?;
    if !share.status.success() {
        return None;
    }
    let json: serde_json::Value = serde_json::from_slice(&share.stdout).ok()?;
    let url = json
        .get("data")
        .and_then(|d| d.get("share_url"))
        .or_else(|| json.get("share_url"))
        .and_then(|v| v.as_str())?;
    Some(format!("{url}\n\n（完整回答已上传夸克网盘，7 天有效）"))
}

/// Capture monitor `index` from the local lilyco-desk server and save it as a
/// PNG under the temp dir. Returns the file path.
fn capture_screenshot(index: u32) -> Result<String, AppError> {
    let base = std::env::var("DESK_SERVER_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:4895".into());
    let body = serde_json::json!({ "monitor_index": index }).to_string();
    let resp = std::process::Command::new("curl")
        .args(["-sS", "--max-time", "30", "-X", "POST"])
        .arg(format!("{base}/api/tools/screenshot/capture"))
        .args(["-H", "Content-Type: application/json", "-d", &body])
        .output()
        .map_err(|e| AppError::Runtime(format!("spawn curl: {e}")))?;
    let text = String::from_utf8_lossy(&resp.stdout);
    let json: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Runtime(format!("desk-server response: {e}: {text:.200}")))?;
    let data_url = json
        .get("data_url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::Runtime(format!("desk-server error: {json}")))?;
    let b64 = data_url
        .split_once("base64,")
        .map(|(_, b)| b)
        .ok_or_else(|| AppError::Runtime("unsupported data_url format".into()))?;
    let path = std::env::temp_dir().join(format!("qq-shot-{}.png", std::process::id()));
    let decoded = std::process::Command::new("base64")
        .arg("-d")
        .stdin(std::process::Stdio::piped())
        .stdout(std::fs::File::create(&path).map_err(|e| AppError::Runtime(e.to_string()))?)
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(b64.as_bytes())?;
            child.wait()
        })
        .map_err(|e| AppError::Runtime(format!("decode screenshot: {e}")))?;
    if !decoded.success() {
        return Err(AppError::Runtime("base64 decode failed".into()));
    }
    Ok(path.display().to_string())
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
    let Some(qq_cfg) = cfg.platforms.qq.clone() else {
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

    let shot_schema = CommandSchema {
        name: "shot".into(),
        about: "Capture a screen from lilyco-desk".into(),
        args: vec![ArgSchema {
            name: "monitor".into(),
            kind: ArgKind::Text,
            required: false,
            about: "Monitor index (default 0)".into(),
            default: None,
        }],
        subcommands: vec![],
        safety: SafetyTier::default(),
    };
    let shot = RegisteredCommand::new("shot", shot_schema).with_handler(Arc::new(|_ctx, args| {
        let index = args
            .get("monitor")
            .and_then(|v| v.as_str())
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        let path = capture_screenshot(index)?;
        Ok(serde_json::json!({ "output": "截图已生成", "output_file": path }))
    }));
    if let Err(err) = reg.register(shot) {
        eprintln!("Failed to register command: {err}");
        return ExitCode::FAILURE;
    }

    let dispatcher =
        BotDispatcher::new(&cfg.app_name, reg).with_text_handler(Arc::new(|text, attachment| {
            // Media is handled locally on the board: images go through OCR,
            // voice through the desk-server ASR bridge.
            let mut prompt = text.to_string();
            if let Some(path) = attachment {
                if is_image(path) {
                    match ocr_image(path) {
                        Some(ocr) => prompt.push_str(&format!("\n\n[图片 OCR 结果]\n{ocr}")),
                        None => prompt.push_str(&format!("\n\n[附件已保存到 {path}]")),
                    }
                } else if is_audio(path) {
                    match transcribe_audio(path) {
                        Some(asr) => prompt.push_str(&format!("\n\n[语音转写]\n{asr}")),
                        None => prompt.push_str(&format!("\n\n[附件已保存到 {path}]")),
                    }
                } else {
                    prompt.push_str(&format!("\n\n[附件已保存到 {path}]"));
                }
            }
            run_zerostack(prompt.trim()).map_err(|e| e.to_string())
        }));
    if let Err(err) = lilyco_bot::qq::run_qq_bot(dispatcher, qq_cfg).await {
        eprintln!("QQ bot exited with error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
