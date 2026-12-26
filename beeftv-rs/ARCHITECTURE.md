# BeefTV Rust 重构工程（现状与边界说明）

本目录是 BeefTV 的 Rust 后端重构工程（Cargo Workspace），用于在不改动原仓库 Go + React + Bun 主线的前提下逐步迁移并生产化后端能力。技术路线为 **Rust 替换 Go 后端并直接复用 React 前端产物 `../web/dist`**，面向 **1核 1G 美国 VPS + 小团队 HTTPS 访问**（裸机 `beeftv-server` + `systemd` + `Caddy`/`Nginx` + Cloudflare R2）。桌面端暂不开发 Tauri 壳。

## 1. 模块映射与当前真实状态

| 模块 | 原技术栈 | Rust 当前真实实现 | 对应 Crate / App | 状态 |
| :--- | :--- | :--- | :--- | :--- |
| 前端托管 / 回退 UI | React 19 + Vite + AntD | 优先托管 `CANVAS_WEB_DIST_DIR`（默认 `../web/dist`），缺失时回退至内置单页 HTML/Canvas2D 工作台 | `apps/beeftv-web`, `apps/beeftv-server` | 复用 React 产物 |
| HTTP / SSE / 鉴权 | Go + Gin (`backend/internal/handler`) | Axum + Tower + Tokio（全站可选强制团队会话鉴权 `CANVAS_REQUIRE_AUTH=true`、关闭公开注册 `CANVAS_REGISTRATION_ENABLED=false`、固定窗口限流、`Cookie`/`X-BeefTV-Session` 与 `/api/ai/custom` 密钥解耦、512MB 流式与 3 步分片上传、Range 206 / R2 302 跳转、`/api/ai/models`、`/api/ai/request-urls`、`/api/openapi.yaml`、`canvas.node.{create,update,delete}`） | `crates/beeftv-api`, `apps/beeftv-server` | 生产核心面已完备 |
| 团队协作与管理员开户 | Go `team` | `dxtv_*` 兼容表、PBKDF2 慢哈希、SHA-256 会话与邀请码、5 次锁定 15 分钟、最高管理员开通成员账号与生成 24h 邀请码、HTTPS `Secure` Cookie | `crates/beeftv-api` (`routes_team_collab.rs`), `crates/beeftv-db` | 小团队闭环已验证 |
| 数据库与持久化 | GORM + SQLite (v59, 108 表) | SQLx（WAL、单写连接池），已通过真实 Go `database.MigrateLocalSchema` 导出 DDL（108 表，含 `resources.e_tag` 与单数 `task_text_delta`）互通测试；**不向新库伪造 v59 迁移记录** | `crates/beeftv-db` | 真实 v59 DDL 互通已验证 |
| 加密与安全 | `localcrypto` (AES-256-GCM `enc:v1:`) | `aes-gcm` + `base64` RawStd + Unix `0o600` / Windows DACL 密钥权限保护 + PBKDF2 密码哈希 | `crates/beeftv-core` | 已加固 |
| 协议插件与云签名 | Go `protocol` + 69 插件 | 纯 Rust `beeftv.plugin/v2` 引擎（42 算子、`bearer`/`header`/`query`/`jwt-hs256`(Base64URL)/`anthropic`/`google-api-key`/`aws-sigv4`/`tc3`/`volcengine-v4`、`variables`、`validations`、`multipart/form-data`、`binaryPayload`）+ `rquickjs` 沙箱；**全部 69 个真实插件回归通过** | `crates/beeftv-providers` | 69 插件与云签名已实现 |
| 外部对象存储（R2） | Go `referencestorage` | 原生 S3 SigV4（零 AWS SDK）、AES-256-GCM 加密 `reference-storage.json`、上传与生成交付自动落 R2 并清理本地副本、私有桶 3600s 预签名 `302` 跳转、引用校验后同步远端删除、连通性探针自检 | `crates/beeftv-media` (`r2.rs`), `crates/beeftv-api` (`routes_r2_storage.rs`), `crates/beeftv-tasks` | 已实现并经 mock S3 验证 |
| 任务与结果交付 | Go `task/taskdelivery/taskbinding` | Tokio Worker 池 + `tokio::select!` 即时取消 + 远程媒体安全落盘/R2 卸载 + `task_text_delta` 持久回放 + `TaskOutcome` 投影 | `crates/beeftv-tasks` | 已加固 |
| AI 助手与工具编排 | Bun + pi SDK (`agent-host/`) | 原生 Rust Durable 多轮工具编排（最多 6 步、`get_canvas_summary`/`list_*`/`get_task_status`/`list_skills`/`get_skill_instruction` 自动执行，`propose_*` 写操作强制进人工审批提案支持 `add_node`/`update_node`/`delete_node`/`create_task`、会话技能钉选注入 `/api/assistant/sessions/{id}/skills`） | `crates/beeftv-agent`, `crates/beeftv-ops` | 工具编排与技能上下文已验证 |
| 1核1G VPS 部署套件 | Go cloud templates | `deploy/beeftv-rs.service`（`MemoryMax=512M`、`CANVAS_OFFICIAL_PLUGIN_DIR`）、`deploy/Caddyfile`、`deploy/nginx-beeftv-rs.conf`、`deploy/build-linux-bundle.sh`、`deploy/VPS_1C1G_GUIDE.md` | `deploy/` | 已就绪 |
| 外部客户端 | Go MCP 与客户端授权 | 基于 stdio 的 JSON-RPC、远程工作区授权、按权限发现操作和业务接口、本地只读模式 | `crates/beeftv-mcp`、`crates/beeftv-api/src/routes_operations` | 手动配置 |
| 桌面宿主与发版 | Wails、`update-release` | 回环端口 CLI 原型、SHA-256 发布清单 CLI | `apps/beeftv-desktop`、`apps/update-release` | 按需保留 |

## 2. 兼容红线与安全约束

1. **数据库零伪造**：新库如实汇报 `current: 0 / expected: 59 / ready: false`，老库保留真实 `local_schema_migrations`。
2. **公网生产安全**：VPS 强制 `CANVAS_REQUIRE_AUTH=true`、`CANVAS_REGISTRATION_ENABLED=false`、`CANVAS_ALLOW_PRIVATE_UPSTREAMS=false`、`CANVAS_CORS_ORIGINS=https://<你的域名>`，严禁开放 `8080` 到公网。
3. **密文与备份安全**：每个工作区的 `.settings-key` 保护渠道凭据、`model-config.json`、`reference-storage.json` 和待补交的同步媒体。升级前用 `deploy/cloud/backup-sqlite.sh` 制作加密备份。旧程序无法直接读取新格式的模型配置，回退时需要一并恢复原配置。
4. **出站安全与中转脱敏**：所有出站请求与重定向做 DNS 解析校验并固定 `resolve_to_addrs`，SSE 滑动窗口脱敏 `apiKey` -> `[REDACTED]` 并按原始字节切行防多字节 UTF-8 截断乱码。

## 3. 仍保留的边界

- 管理员身份可以转移，原库仍由原账号使用。个人渠道不会自动发布到团队。团队模型由系统设置中的渠道、协议和积分费率共同决定。超分定价选项由 Go 和 Rust 共用 `backend/internal/topaz/modes.json`。团队生成、超分和美术评审均以服务端报价和计费回执为准，重复请求复用原单。
- 官方连接使用固定来源的设备授权，任务执行和原单核对都校验受理时的连接。文本协议包括 Chat Completions、Responses、Claude 和 Gemini。上游取消由协议插件声明，未取得明确结果时保留未确认状态。

- 启用账号认证时，首位管理员沿用原工作区，其他账号从独立个人工作区开始。升级前共享库中没有可靠归属的旧记录只在原工作区保留。全局渠道、对象存储、助手设置和积分分别授权。账号会话与团队成员会话分别签发，团队项目、素材、画布和工作流模板仍按所选团队隔离，查看者只读。
- 任务入队和目标绑定共用事务。异步请求已经受理时，服务重启后只按上游回执查询。无法确认提交结果时等待人工核对。媒体保存和画布写回分别记录进度，只有交付完整才报告成功。同步产物待补交时加密暂存，完成、取消或超过七天后清理。各账号共用生成并发上限。
- 普通工作区支持 FFmpeg 视频裁剪和拼接。小内存主机同时只处理一个本地视频步骤，视频按顺序编码，拼接时统一编码音轨。R2 上传使用已落盘文件的摘要和文件流。团队模板只提供编辑与校验，不借用普通工作区的直接执行接口。
- 深度动作捕捉需要专用运行时，当前云端操作目录不提供此选项。Linux 构建在打包前执行含音轨、无声片段混合的视频剪辑与合并测试。

- AI 助手目前通过 OpenAI 兼容 `/chat/completions` `tools` 协议完成多轮工具编排（若需原生 Anthropic/Gemini 工具格式或外部 `agent-host/` pi SDK 沙箱脚本执行，可按需继续扩展）。
- 原生 Tauri v2 桌面壳按计划暂不实施（小团队通过浏览器访问 HTTPS VPS 站点）。
- 尚未在真实公网 VPS 与真实 R2/云厂商账号上执行端到端付费验收。
