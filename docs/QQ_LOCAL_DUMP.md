# 本机 QQ 数据与密钥的获取方法（Linux，2026-12-18 实测）

> 仅用于**本机、本人**登录的 QQ。密钥和聊天记录等同于密码，不要提交、外传或写进日志。

## 结论

| 目标 | 结果 |
| :--- | :--- |
| 运行中的 QQ 进程 | `/proc/<pid>/maps` 加载 `~/.config/QQ/versions/<ver>/wrapper.node` |
| 关键函数 `nt_sqlite3_key_v2` | 3.2.36-55723 中位于 `wrapper.node+0x8d5fbb0`（`rdx`=key，`ecx`=len） |
| 数据库 | `~/.config/QQ/nt_qq_<hash>/nt_db/nt_msg.db`，前 1024 字节是 `QQ_NT DB` 头，其后是 SQLCipher v3 |
| 解密参数 | AES-256-CBC，page 4096，reserve 48，KDF PBKDF2-HMAC-SHA512 ×4000，HMAC-SHA1 ×2 |
| 取密钥 | 对进程 `gcore` 后，在 core 里扫描 16 字符 ASCII 候选并做 HMAC 校验 |

## 步骤

```bash
# 1. 进程已在登录状态下运行
PID=$(pgrep -f '<QQ 安装目录>/qq --no-sandbox' | head -1)

# 2. 转储内存（约 1.9 GB）
sudo gcore -o ~/.buildtmp/qqapp/memdump/qq "$PID"

# 3. 扫描候选口令并 HMAC 校验（lilyco-bot 的脚本 / murmur 的 qq_decrypt.py）
python3 scan_key_mp.py

# 4. 解密
python3 -c "from qq_decrypt import decrypt_db; decrypt_db(src, dst, key)"
```

## 为什么不能直接 hook

本机 `ptrace_scope=1`，且 QQ 进程的 `dumpable` 为 0，普通 gdb 附加会被拒绝；root 可以 attach，
但数据库只在登录早期打开一次，断点需在启动前设置。`gcore` + 内存扫描不依赖断点时机，更稳。

## NapCat 路线（另一条路）

- Docker 镜像 `lmq8267/napcat`（官方 `mlikiowa/napcat-docker` 拉不到）。
- 容器入口的 QQ 进程会挂住；在容器内用独立 `Xvfb` + `nohup` 启动 `/opt/QQ/qq --no-sandbox` 可正常运行。
- WebUI：`http://127.0.0.1:6099`，登录 `POST /api/auth/login {"hash": SHA256(token + ".napcat")}`，
  之后带 `Authorization: Bearer <Credential>`。
- 快速登录 `-q <QQ号>` 需要容器内存在该账号的历史登录记录；否则只能扫码。
