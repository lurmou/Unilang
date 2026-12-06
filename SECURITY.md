# Security Policy / 安全政策

## Supported Versions / 支持的版本

目前维护并接收安全修复的版本：

| Version | Supported |
| --- | --- |
| `main` / `0.1.x` | Yes |

## Reporting a Vulnerability / 漏洞报告

**请勿在公开 Issue 中直接披露安全漏洞、未修复的权限绕过或任何敏感凭据。**

请通过 GitHub **Private Vulnerability Reporting**（私有漏洞报告）提交：

- <https://github.com/lurmou/Unilang/security/advisories/new>

报告时请尽可能包含：
- 受影响的版本号或 Commit SHA
- 复现步骤或最小 PoC
- 潜在影响范围（本地提权、越权读写、认证绕过等）

## Security Design Notes / 本地安全边界

- **本地绑定与令牌鉴权**：桌面端与默认后台服务仅绑定 `127.0.0.1`，除 `/api/health` 外均需携带运行时随机令牌或同源会话凭证；如在 Docker / 局域网暴露，请务必配置 `UNILANG_PASSWORD` 或前置反代鉴权。
- **凭据存储**：翻译引擎 API Key 应保存在系统钥匙串（`unilang engine set-key`）或环境变量中，严禁将包含明文密钥的 `engines.toml`、`server.json` 或 `*.db` 文件提交到仓库。
- **原文件保护**：个人汉化包模式与增量导出均不修改原 Mod 文件，加载列表修改前会自动备份。
