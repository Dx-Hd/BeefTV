# BeefTV / DXTV 云端部署、关闭注册入组与备份恢复手册

> 目标场景：5–10 人团队通过公网 HTTPS 访问团队入口协作完成「选分镜图 → 生成视频 → 结果回到画布 → 同事接手续做」。

---

## 1. 网络拓扑与安全边界

Linux amd64 云端构建需在 Linux 上运行。将 `BEEFTV_NODE_RUNTIME` 指向解压后的官方 Linux x64 Node 发行目录，版本与 `scripts/package-agent-host.mjs` 中的 `NODE_VERSION` 一致，再运行 `deploy/cloud/build-linux-release.sh`。部署时保留与服务端可执行文件同目录的 `agent-host/`，其中包含助手入口、依赖和专用 Node 运行时。

验收时进入团队画布打开助手，确认对话列表和历史可以读取。助手的模型下拉框使用团队文本模型目录，模型配置和文本积分定价必须包含同一个兼容文本模型。

| 组件 | 绑定地址 | 公网是否开放 | 用途与说明 |
| :--- | :--- | :--- | :--- |
| Nginx HTTPS | `0.0.0.0:80 / 443` | **是**（80 跳转 443） | 唯一公网 Web/API 入口，配置见 [`nginx-beeftv.conf`](./nginx-beeftv.conf) |
| 团队入口 | `127.0.0.1:57377` (`CANVAS_TEAM_ADDR`) | 否（仅 Nginx 反代访问） | `/team` 页面、`/api/team/*`、`/api/canvas-projects/*/events` 等 |
| 本机运维工作区 | `127.0.0.1:62395` (`CANVAS_BACKEND_ADDR`) | **严禁开放** | 本机回环运维，远程运维可通过 SSH 隧道映射 |

关键约束：
1. **生产云机默认显式禁用私网/内网模型通道**：[`beeftv.service`](./beeftv.service) 已显式设置 `CANVAS_ALLOW_PRIVATE_UPSTREAMS=false`（因后端在环境变量缺省时实际允许私网地址）。确有信任的私有网关时，请结合 `CANVAS_ALLOWED_PRIVATE_UPSTREAM_HOSTS` 按主机名单独放行，切勿无条件放开。
2. **统一可执行文件路径与 Ubuntu 24.04 Nginx 1.24 兼容**：[`build-linux-release.sh`](./build-linux-release.sh) 输出 `bin/beeftv-server`，与 [`beeftv.service`](./beeftv.service) 的 `ExecStart=/opt/beeftv/bin/beeftv-server` 解包即对齐；[`nginx-beeftv.conf`](./nginx-beeftv.conf) 使用 Ubuntu 24.04 官方 Nginx 1.24 原生支持的 `listen 443 ssl http2;` 语法（部署前必须在目标主机执行 `nginx -t` 实测校验）。
3. **账号授权**：团队入口的「系统配置」通过 `/api/system-config/*` 管理全局模型和积分定价，每次请求都会校验当前账号及分项权限。`beeftv.service` 默认启用 `CANVAS_REQUIRE_ACCOUNT_FOR_ADMIN=true`，本机运维入口上的受保护系统配置也要求相应账号权限。
4. **SSE 代理要求**：[`nginx-beeftv.conf`](./nginx-beeftv.conf) 已针对 `/api/tasks/*/text-events`、`/api/canvas-projects/*/events`、`/api/agent/runs/*/events`、`/api/ai/*`、`/api/team/assistant/(chat|turns/*/model/dispatch)` 关闭 `proxy_buffering`、`proxy_cache` 与 `gzip`，保持 `Connection ""` 和 `3600s` 超时，确保逐段流式输出及断线 `Last-Event-ID`/`after` 续读。
5. 根目录 `docker-compose*.yml` 仅限本机回环测试（已锁定 `127.0.0.1`），云端生产部署以 [`beeftv.service`](./beeftv.service) + [`nginx-beeftv.conf`](./nginx-beeftv.conf) 为准。

---

## 2. 首次空库初始化与「关闭自由注册」下的新人入组流程

`beeftv.service` 默认配置 `CANVAS_REGISTRATION_ENABLED=false`（同时兼容历史开关 `CANVAS_DISABLE_OPEN_REGISTER=true`）：

1. **受限环境建立首个最高权限账号**：
   - 在空数据目录启动服务后，先通过受限管理/内网 HTTPS 或白名单 IP 访问 `/team`，用首个账号完成一次注册（`POST /api/team/register`）。
   - 系统规则：只要当前不存在任何已启用账号，空库允许注册首个账号，并自动将其设为**最高权限账号**（`isSuperAdmin: true`）。
   - **首个账号建立完毕后**，因为 `CANVAS_REGISTRATION_ENABLED=false` 已生效，此后任何陌生访客再调用自由注册（`POST /api/team/register`）都会被拒绝并返回 HTTP `403`。
2. **登录账号管理团队与系统配置**：
   - 在 `/team` 登录后，最高权限账号可从团队首页的「系统配置」、个人工作台侧栏或画布左上角菜单进入「模型配置」和「积分定价」。画布里的全站配置会在新标签页打开，保留当前创作。换电脑后在同一站点登录即可恢复该账号的权限。
   - 在个人工作台或画布选择「团队管理」可找到自己管理的团队。团队管理员在本团队画布内选择此项会返回当前团队管理面板。
   - 团队管理员管理本团队的成员，编辑成员可以创作和生成，查看成员只读。最高权限账号可在「账号权限」中分别委派模型配置和积分定价。
   - 「进入个人工作台」中的模型服务保存到当前账号的工作区。团队共享渠道和积分定价保存在服务器主工作区。
   - 最高权限账号从网站「团队积分」选择目标团队，可发放积分，也可展开指定成员并设置或取消累计使用上限。发放结果待确认时使用「核对并重试」。团队管理员和普通队员仍按原团队角色查看余额与用量。
3. **为从未有过账号的新同事开通账号并入组（实测可用步骤）**：
   1. 最高权限账号在公网 `/team` 登录后点击「**开通成员账号**」（或在本机管理端 `/settings` 的团队管理点击「开通成员账号」），输入新同事的登录账号、显示名称与初始密码（至少 12 个字节），提交 `POST /api/team/account/system-permissions/users`。
   2. 最高权限账号（或团队管理员）在团队管理面板生成一次性**团队邀请码**（默认有效期 24 小时）。
   3. 新同事在公网 `https://<你的域名>/team` 使用管理员发放的**登录账号 + 初始密码**登录。
   4. 登录成功后，新同事在「加入团队」表单填入**团队邀请码**并提交（建议随后点击修改密码为个人密码）。
   5. 点击「进入团队」→ 打开已授权的团队画布，即可正常上传素材、发起生成与接手续做（普通成员请求系统配置或管理员权限接口仍返回 `403`）。

---

## 3. 全量备份内容与密钥安全保护

执行 [`backup-sqlite.sh`](./backup-sqlite.sh) 可在线热备份运行中的数据目录，单份备份包包含：
1. **主数据库**：`${DATA_DIR}/open_ai_canvas.db`（使用 SQLite 在线备份 API，不直接裸拷热写文件）。
2. **全部个人工作区**：`${DATA_DIR}/personal-workspaces/<账号ID>/open_ai_canvas.db`、各自的 `.settings-key`、加密配置与工作区资源。
3. **密钥与加密配置**：
   - 主目录与各个人工作区的 `.settings-key`（AES-256-GCM 主密钥，丢失将导致加密保存的渠道密钥、对象存储密钥和 BeefTV 授权凭据全部无法解密）。
   - `local-model-config.json` / `.bak`、`.settings`、`reference-storage.json`、`beeftv-connection.json`、`agent_config.json`、`agent-clients/`、`skill-market/`。
4. **已安装技能、脚本作品输出与扩展**：
   - `skill-packages/`（已安装技能 ZIP 归档，对应主库/工作区技能登记表）；
   - `workspace-outputs/`（脚本/技能运行产出的作品与中间成果）；
   - `plugin-packages/`、`assistant-turns/`（含主目录与全部 `personal-workspaces/`）。
5. **本地媒体素材**：`resources/` 目录下的图片、音频、视频文件（可通过 `CANVAS_BACKUP_INCLUDE_RESOURCES=false` 切换为仅数据库/配置/技能/作品输出模式以配合外部对象存储）。
6. **完整性清单**：包内生成 `manifest.json` 与 `SHA256SUMS`。

### 密钥安全操作要求
- **必须开启加密归档**：设置高强度口令文件（权限 `600`），通过 `CANVAS_BACKUP_PASSPHRASE_FILE=/root/.beeftv-backup.pass` 运行 [`backup-sqlite.sh`](./backup-sqlite.sh)，输出加密包 `beeftv-backup-<STAMP>.tar.gz.enc` 及 `.sha256`。
- **禁止把 `.settings-key` 明文与加密备份放在同一公开位置**：请把 `beeftv-backup-*.tar.gz.enc` 异地同步到独立存储/对象存储私有桶，而把解密口令（及单独纸质/密码管理器应急副本）离线保管，与备份包分离开。
- 宿主机上 `.settings-key` 必须保持 `chmod 600`、`chown ubuntu:ubuntu`。

---

## 4. 备份恢复到空目录步骤

验证备份可读性与灾难重建时，**始终先恢复到全新空目录**：

```bash
export CANVAS_BACKUP_PASSPHRASE_FILE=/path/to/backup.pass
./deploy/cloud/restore-backup.sh /path/to/beeftv-backup-YYYYMMDD-HHMMSSZ.tar.gz.enc /opt/beeftv/data-restored
```

脚本会自动完成：
1. 拒绝覆盖非空目录（除非显式传入 `--force`）；
2. 校验外部 `.sha256`；
3. 解密 `.tar.gz.enc` 并校验包内 `SHA256SUMS`；
4. 还原所有主库、个人工作区、`.settings-key`（强制 `chmod 600`）、加密 JSON 配置、`skill-packages/`、`workspace-outputs/`、`plugin-packages/`、`assistant-turns/`、`skill-market/` 及 `resources/`；
5. 对恢复出的每一个 `open_ai_canvas.db` 执行 `PRAGMA integrity_check;` 断言 `ok`。

将服务配置中的 `CANVAS_BACKEND_DATA_DIR` 指向恢复后的目录（或停服切换目录权限归属为 `ubuntu:ubuntu` 后重启 `systemctl restart beeftv`），随后验证：
- 原账号可在 `/team` 正常登录；
- `/api/workspace/model-config` / 团队模型目录 `/api/team/models` 可正常解密读取；
- 旧画布可打开，历史生成的图片/视频可正常加载与播放。

---

## 5. 接入对象存储（Cloudflare R2 / 阿里云 OSS / 腾讯云 COS）时的联合备份与恢复

当团队开启参考素材对象存储时，媒体文件存放在外部对象桶，而引用索引与授权密钥存放在本地 SQLite 与加密配置：

| 数据位置 | 包含内容 | 备份与容灾方式 |
| :--- | :--- | :--- |
| 本地 `DATA_DIR` | SQLite（`resources` / `assets` / `team_*` 表）、`reference-storage.json`、`.settings-key`、`local-model-config.json` | 通过 [`backup-sqlite.sh`](./backup-sqlite.sh) 热备（若仅用对象存储存大媒体，可按需要保留本地 `resources/` 或设为 `false`） |
| 外部对象桶 | 上传的分镜图、参考音频、生成结果 MP4 等对象实体 | 开启存储桶**多版本控制（Versioning）**与**跨区/同城冗余或定时 `rclone sync` 增量同步到备份桶** |

### 联合恢复顺序（保证库记录与对象一致）
1. **先恢复或同步对象桶实体**：确认目标恢复时刻的 bucket/prefix（以及 `resources` 表里记录的 `object_key` 路径）完整可读，且域名 / CORS / `publicBaseUrl` 与原环境一致（推荐固定自定义域名，切换桶时只改 DNS 或 `publicBaseUrl`）。
2. **确保热备时间点窗口对齐**：先执行对象桶只读快照或增量同步校验，再立即触发 `backup-sqlite.sh`，避免“数据库写入新记录但对象尚未写入，或生命周期策略误删历史对象”。（重要：开启版本控制且禁止短期自动清理仍被引用的前缀。）
3. **再恢复本地目录**：用 `restore-backup.sh` 把主库、`.settings-key` 与 `reference-storage.json` 恢复到目标空目录——因 `.settings-key` 一并恢复，系统启动后可直接解密 `reference-storage.json` 中的 `AccessKeyID` / `SecretAccessKey`，原画布上的旧素材和历史视频无需重新上传即可直接读取播放。

---

## 6. 购置目标云机后的上线核对清单

1. 用通过复核的同提交 Linux 发行包部署 `/opt/beeftv/bin/beeftv-server`、`web/`、`official-plugins/`。
2. 配置真实域名 DNS 解析至云机公网 IP，签发正式 TLS 证书并应用 [`nginx-beeftv.conf`](./nginx-beeftv.conf)。
3. 云安全组仅放行 `80/tcp`、`443/tcp`（及仅限管理员来源 IP 的 SSH `22/tcp`），确认公网扫描不可直达 `57377` 与 `62395`。
4. 在公网 HTTPS 完成一次真实渠道（已确认预算）的双账号协作：选分镜图 → 生成视频（核对外部公网素材链接可被上游读取）→ 结果回到画布 → 成员 B 打开播放并核对积分扣减与账本余额。
5. 配置 `systemd` 定时任务每日执行 `backup-sqlite.sh` 并演练云外异地恢复。
