# lilyco-bot 平台接入统一规范

> 一个平台适配器要"做完"，必须满足本文全部条目。新平台接入前先读这份，而不是照着 `tg.rs` 抄。

## 1. 标准怎么定

| 层面 | 采用的标准 | 理由 |
| :--- | :--- | :--- |
| 内部能力模型 | **Telegram Bot API** 的能力集为基准 | 开放 bot API 中功能面最全（附件进出、进度编辑、菜单、键盘、富文本），其余平台的模型都能映射为它的子集或超集 |
| 消息/命令语义 | **slash command + `key=value` 参数**（`lilyco_core::CommandSchema`） | 所有平台解析同一套，业务逻辑只写一次 |
| QQ 协议 | **OneBot v11**（NapCat / LLOneBot） | QQ 官方无开放 bot API，OneBot v11 是事实标准 |
| 微信协议 | **iLink**（`weixin-agent`） | 唯一可用的纯协议 SDK |
| 配置格式 | **TOML，`deny_unknown_fields`** | 拼错字段必须报错，而不是静默忽略 |

**实现优先级按覆盖面**：QQ → Telegram → Discord → WeChat。

## 2. 统一消息模型（`dispatcher.rs` 为唯一真相）

适配器只负责**协议 ↔ 模型**的转换，**不得**包含命令解析、帮助文本、参数校验、进度格式化等逻辑。

当前模型：

```rust
IncomingMessage { platform, chat_id, user_id, language_code, text, attachment_path }
OutgoingReply   { text, is_error, output_file }
```

- `platform`：稳定的协议标识，如 `telegram`、`qq-onebot11`、`discord`、`wechat-ilink`。
- `chat_id` / `user_id`：平台原生 ID 的字符串形式，不做归一化。
- `language_code`：平台不报告时填 `None`，由 `default_locale` 兜底，适配器不得硬编码 `"zh-CN"`。
- `attachment_path`：适配器负责下载到本地临时文件，dispatcher 只读取。
- `output_file`：dispatcher 从结果 JSON 中提取；适配器负责上传。

## 3. 每个平台适配器必须实现的能力

| 能力 | 要求 | 缺失时 |
| :--- | :--- | :--- |
| 接收文本消息 | 长轮询 / WebSocket / webhook 至少一种，可配置 | 必须 |
| 发送回复 | 文本；超过平台长度上限自动分片 | 必须 |
| 命令菜单注册 | 平台支持时，用 `dispatcher.menu_commands(zh)` 注册 | TG/Discord 必须，QQ 尽力 |
| 附件下载 | 收到文件时写入 `attachment_path` | 平台支持则必须 |
| 输出文件上传 | `output_file` 非空时上传 | 平台支持则必须 |
| 进度流 | 订阅 `handle_with_progress` 的 `progress_tx`，按节流间隔编辑消息 | 必须，节流 ≥ 250ms |
| 错误回复 | `is_error == true` 时使用平台可识别的错误样式 | 必须 |
| 白名单 | `allowed_users` 为空放行，非空拒绝他人 | 必须 |
| 连通性自检 | `--check` 校验 token / 回调地址 | 必须 |

**明确不做的事**：适配器内不写业务命令、不解析参数、不拼接帮助文本、不维护自己的进度格式。

## 4. 配置规范

每个平台一个顶层表，字段 ≤ 4（Rule of 4），全部 `deny_unknown_fields`：

| 表 | 必填 | 可选 |
| :--- | :--- | :--- |
| `[telegram]` | `token` | `proxy`、`allowed_users`、`progress_throttle_ms` |
| `[qq]` | `ws_url`（OneBot 正向 WS 或 HTTP 回调） | `access_token`、`allowed_users`、`progress_throttle_ms` |
| `[discord]` | `token` | `allowed_guilds`、`allowed_users`、`progress_throttle_ms` |
| `[wx]` | `endpoint` + 凭证 | `allowed_users`、`progress_throttle_ms` |

- 禁止用环境变量传配置（`RTK`/`lyco_dev` 规则）；`.toml` 是唯一入口。
- 占位符（含 `REPLACE_WITH`）和空字符串必须在加载时被拒绝。
- `lilyco-bot.toml` 不入库；`lilyco-bot.example.toml` 入库且必须包含全部平台表（注释掉的可选字段也列出）。

## 5. Cargo feature 规范

- 每个平台一个 feature，且是**可选依赖**（`dep:xxx`），默认只开 `tg`。
- 平台专属代码全部放在 `src/<platform>.rs` 或 `src/<platform>/` 下，用 `#[cfg(feature = "…")]` 隔离。
- 未启用该 feature 时，`cargo check --no-default-features` 必须通过。
- `cargo check --all-features` 必须通过。

## 6. 测试要求（每个平台）

1. 纯函数单元测试：入站事件 → `IncomingMessage` 的映射（含附件、无 `language_code` 的情形）。
2. dispatcher 集成测试：`/help`、未知命令、参数错误、成功执行。
3. 配置测试：合法 TOML、未知字段拒绝、占位符拒绝、节流下限。
4. 回复分片测试：超过平台长度上限的文本。
5. 真实网络测试只做 `--check`（连通性），不放进 `cargo test`。

## 7. 当前差距（截至 2026-12-18，`main` @ `75544c9`）

| 平台 | 状态 | 差距 |
| :--- | :--- | :--- |
| Telegram | ✅ 合规 | — |
| QQ | ⚠️ 未完成 | 无 `[qq]` 配置；无监听端；无回复发送；只有 `handle_onebot_text` 文本桥 |
| Discord | ⚠️ 已实现待联通 | `src/discord.rs`（gateway、2000 字符分片、白名单、文件上传），需 Bot token 与 `MESSAGE_CONTENT` intent 实测 |
| WeChat | ⚠️ 未完成 | 只有 `handle_weixin_text` 文本桥 |

## 8. 接入前需要用户提供的权限 / 凭证

| 平台 | 需要 |
| :--- | :--- |
| QQ | OneBot 实现（NapCat/LLOneBot）的 WS/HTTP 回调地址与 access token；QQ 号码登录态 |
| Discord | Bot token（Developer Portal）、`MESSAGE_CONTENT` intent、邀请链接的服务器 ID |
| Telegram | 已有 `[telegram].token` |
| WeChat | iLink endpoint 与凭证 |
