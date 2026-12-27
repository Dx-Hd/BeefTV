# BeefTV Rust 后端 · 1核 1G 美国 VPS 部署手册（小团队 HTTPS）

针对 **1核 1G 内存** 的美国 VPS（Ubuntu 22.04 / 24.04 或 Debian 12），直接采用 **裸机 `beeftv-server` + `systemd` + `Caddy` 自动 HTTPS + 2GB Swap**，常驻内存仅约 30～60 MB，零 Docker/Node 额外开销。

> **重要**：不要在 1核1G VPS 上直接跑 `cargo build`（容易内存溢出）。
> - **方式一（最省心，推荐）**：打开 GitHub 仓库 → **Actions** → **BeefTV Rust Linux Bundle** → 点开最新一次绿色运行记录 → 在底部 **Artifacts** 下载 `beeftv-rs-linux-amd64` 压缩包，解压得到 `beeftv-rs-linux-amd64.tar.gz` 与 `.sha256` 校验文件，再上传到 VPS。
> - **方式二（本地/WSL 手动打包）**：在 Linux/WSL 环境运行 `bash beeftv-rs/deploy/build-linux-bundle.sh` 生成 `beeftv-rs-linux-amd64.tar.gz` 后上传到 VPS。

---

## 1. 给 VPS 开启 2GB Swap 并安装运行依赖

```bash
# 创建 2GB Swap（防止并发视频处理或系统更新 OOM）
sudo fallocate -l 2G /swapfile
sudo chmod 600 /swapfile
sudo mkswap /swapfile
sudo swapon /swapfile
echo '/swapfile none swap sw 0 0' | sudo tee -a /etc/fstab

# 安装 FFmpeg、sqlite3、Caddy（自动申请与续期 SSL 证书）
sudo apt-get update
sudo apt-get install -y ffmpeg sqlite3 curl ca-certificates gnupg debian-keyring debian-archive-keyring apt-transport-https
curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/gpg.key' | sudo gpg --dearmor -o /usr/share/keyrings/caddy-stable-archive-keyring.gpg
curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/debian.deb.txt' | sudo tee /etc/apt/sources.list.d/caddy-stable.list
sudo apt-get update && sudo apt-get install -y caddy
```

---

## 2. 创建系统用户并解包部署

```bash
sudo useradd --system --home /opt/beeftv --shell /usr/sbin/nologin beeftv || true
sudo mkdir -p /opt/beeftv/data
sudo tar -xzf beeftv-rs-linux-amd64.tar.gz -C /opt/beeftv
sudo chown -R beeftv:beeftv /opt/beeftv
sudo chmod 750 /opt/beeftv/data
```

---

## 3. 配置域名、HTTPS 与 systemd 服务

1. 在你的域名 DNS 里添加一条 `A` 记录，把子域名（例如 `canvas.你的域名.com`）指向美国 VPS 公网 IP。
2. 编辑 `/etc/systemd/system/beeftv-rs.service`（从 `/opt/beeftv/deploy/beeftv-rs.service` 复制）：
   ```bash
   sudo cp /opt/beeftv/deploy/beeftv-rs.service /etc/systemd/system/beeftv-rs.service
   sudo sed -i 's|canvas.example.com|canvas.你的域名.com|g' /etc/systemd/system/beeftv-rs.service
   ```
   关键安全项已默认开启：
   - `CANVAS_REQUIRE_AUTH=true`：所有业务接口与 `/api/ai/custom` 均要求登录后访问；
   - `CANVAS_REGISTRATION_ENABLED=false`：空库只放行第 1 个账号成为最高管理员，之后自动关闭公开注册；
   - `CANVAS_ALLOW_PRIVATE_UPSTREAMS=false`：禁止通过 SSRF 探测 VPS 内网；
   - `MemoryMax=512M` 限制整个服务组，包含 FFmpeg 子进程。保留 `CANVAS_TASK_CONCURRENCY=2`，按实际账号、渠道和模型限制派发。每批选择的并发数还会限制该批次。
   - `CANVAS_MEDIA_DOWNLOAD_CONCURRENCY=2` 限制同时下载的媒体数，可设 1 至 8。`CANVAS_TRANSCODE_CONCURRENCY=1` 限制视频转码、封面、时间线和工作流本地媒体步骤共用的重处理名额，可设 1 至 4。单核机器建议保持 1。内存吃紧时先把媒体下载降到 1，再用同一批文件复测。
   - 大片交付需要临时文件和原件的可用空间。观察服务组内存、磁盘余量、任务的交付状态与队列等待时间。分片断线后按已收分片继续，已有上游回执的任务从原单取回。
3. 启动服务：
   ```bash
   sudo systemctl daemon-reload
   sudo systemctl enable --now beeftv-rs
   sudo systemctl status beeftv-rs
   ```
4. 配置 Caddy 自动 HTTPS（`beeftv-server` 已原生处理 `/team` 登录入口与前端 SPA 深链鉴权跳转，无需在 Caddy 写额外路径改写）：
   ```bash
   sudo cp /opt/beeftv/deploy/Caddyfile /etc/caddy/Caddyfile
   sudo sed -i 's|canvas.example.com|canvas.你的域名.com|g' /etc/caddy/Caddyfile
   sudo caddy validate --config /etc/caddy/Caddyfile
   sudo systemctl reload caddy
   ```
   - **`:443` 端口共存可选方案（`:8443` HTTPS）**：若宿主机 `:443` 已被其他服务占用，可取消 `/etc/caddy/Caddyfile` 顶部的全局配置注释（`http_port 80`、`https_port 8443`、`auto_https disable_redirects`）及站点内的 `tls { issuer acme { disable_tlsalpn_challenge } }`，将站点地址改为 `canvas.example.com:8443`（无独立域名时也可用 `<IP-dashed>.sslip.io:8443`），并同步将 `beeftv-rs.service` 中的 `CANVAS_CORS_ORIGINS` 设为 `https://canvas.example.com:8443`（或 `https://<IP-dashed>.sslip.io:8443`）。
   - 如果 VPS 上已有 Nginx，也可改用 `/opt/beeftv/deploy/nginx-beeftv-rs.conf`。
5. 防火墙只放行 `22`（SSH）、`80`、`443`（若采用 `:8443` 共存方案则放行 `8443`），**严禁对公网开放 `8080`**。

---

## 4. 首次初始化（`/team` 首管理员注册）、小团队入组与 Cloudflare R2 配置

1. 浏览器打开 `https://canvas.example.com`（或 `https://<IP-dashed>.sslip.io:8443`）：未登录访问 `/` 或 `/projects` 等任意前端深链时，`beeftv-server` 会自动 `303 See Other` 跳转到 `/team` 团队认证页。在 `/team` 页面注册**第 1 个账号**（调用 `POST /api/team/register`，自动成为最高管理员 `isSuperAdmin: true` 并签发登录会话）。
2. 首管理员创建完成后，公开注册立即自动锁定：此后任何未授权访客调用 `POST /api/team/register` 均直接返回 `403 Forbidden`。
3. 最高管理员开通小团队账号并邀请入组：
   - 调用 `POST /api/team/account/system-permissions/users`（或管理后台「开通成员账号」）创建成员账号与初始密码（≥8 位）；
   - 创建团队后调用 `POST /api/team/teams/{id}/invites` 生成 24 小时一次性邀请码；
   - 成员用账号密码登录后输入邀请码加入团队。
4. **按需配置 Cloudflare R2 参考素材副本**
   - 在 Cloudflare 控制台创建一个 R2 Bucket 与 API Token（对象读写权限）。
   - 在系统设置「参考素材对象存储」中填入：
     - Endpoint：`https://<ACCOUNT_ID>.r2.cloudflarestorage.com`
     - Bucket：你的桶名
     - Region：`auto`
     - Access Key ID / Secret Access Key
     - Public Base URL（可选：绑定了自定义公开域名就填上；留空则自动用私有桶 3600 秒预签名链接）
   - 启用并保存配置后测试连接。仅需要外链的生成协议会使用 `beeftv/references/` 下的副本。普通上传、导入、转码和生成结果保留在工作区的本地数据盘，请给媒体和备份留足空间。
   - 同一工作区内，系统按存储配置、归属和内容摘要复用参考副本。每次使用时重新生成读取链接。已验证的对象最多复用 30 秒后重新核验，模型报告引用读取失败时会提前失效。直接在桶中删除对象可能使这段时间内的一次访问失败，先核对原生成回执再处理。
   - 副本可能被多个镜头引用。需要回收空间时，只对 `beeftv/references/` 设置桶端生命周期，保留期覆盖最长任务排队、取图和链接有效期。不要把同一清理策略套到原件前缀。
   - 旧版远端原件需要原端点、存储桶和授权。配置不匹配时停止读取和删除，不将原对象改指向新桶。更换设置前先备份旧桶，并确认能按原对象路径恢复。

---

## 5. 每日定时加密备份（必须保护 `.settings-key`）

```bash
# 一次性生成备份加密口令（切勿和备份包放在同一个公开桶）
sudo openssl rand -base64 32 | sudo tee /root/.beeftv-backup.pass > /dev/null
sudo chmod 600 /root/.beeftv-backup.pass

# 加入 crontab 每天凌晨 3 点备份（复用仓库 backup-sqlite.sh）
# 0 3 * * * CANVAS_BACKEND_DATA_DIR=/opt/beeftv/data CANVAS_BACKUP_DIR=/opt/beeftv/backups CANVAS_BACKUP_PASSPHRASE_FILE=/root/.beeftv-backup.pass /opt/beeftv/deploy/backup-sqlite.sh
```
请定期把 `/opt/beeftv/backups/*.enc` 同步到异地存储，并离线保管 `/root/.beeftv-backup.pass`（丢失 `.settings-key` 将无法解密渠道与 R2 密钥）。

旧版上传到 S3 的原件需单独归档。将标准备份恢复到独立的受信目录后，可用 `beeftv-server --data-dir <恢复目录> --archive-legacy-s3 <新目录>` 逐工作区只读导出。该命令不启动服务，只按原端点和桶读取有完整登记的对象，并校验长度和 SHA-256。没有这类对象时返回数量零。主库与各个人库分开执行，输出放在源目录外。命令成功后在每个新目录执行 `sha256sum -c SHA256SUMS`。按资源 ID 将归档文件与同批数据库记录对应，恢复远端对象时使用数据库中的原始对象键。将校验过的目录加密后与对应备份一同保管，核实加密包后清除临时明文。配置不符、文件缺失或校验失败时，不能把部分输出当作完整备份。

备份脚本将主工作区和个人工作区的 `plugin-packages/`、`plugins/` 和 `skill-packages/` 一并保存。`manifest.json` 的 `pluginsIncluded` 表示包含插件运行目录。备份遇到插件目录链接或特殊文件时会停止。恢复脚本只对主库和各个人工作区的主库执行 SQLite 完整性检查。恢复前先校验归档并准备空目录。

```bash
CANVAS_BACKUP_PASSPHRASE_FILE=/root/.beeftv-backup.pass \
  bash deploy/restore-backup.sh "$ARCHIVE" "$EMPTY_RECOVERY_DIR"
```

恢复后从新目录校验原包、运行目录、网页模块和技能文件。旧备份若缺少运行目录，只有保留可核验原包时才能重建。原包缺失、摘要不符或旧脚本需要重新授权时，应由管理员核对来源后处理。启动恢复副本前要使新目录属于服务账号，并隔离旧服务与上游网络。

## 6. 从旧版 Go 工作区迁入

GitHub Actions 的 Linux 发布包附带 `tools/beeftv-schema-migrate`。它只用于离线副本，不参与日常启动，Rust 原生库无需运行此工具。要在编译机自行构建，可在 `backend/` 执行 `CGO_ENABLED=1 go build -mod=readonly -trimpath -o beeftv-schema-migrate ./cmd/beeftv-schema-migrate`，手工打包时把 `BEEFTV_MIGRATION_TOOL` 设为对应 Linux 可执行文件的绝对路径。编译 Rust 时保留仓库中的 `backend/internal/skills/seed/skills.json`。

1. 停止旧服务及写入程序，备份原程序和完整数据目录。保留 `.settings-key`、配置、个人工作区、资源、技能归档、插件原包和运行目录及助手会话旁文件。另行保存对象存储中的实际内容。确认能够解密、恢复后，在新目录准备保留相对路径和权限的工作副本。
2. 为每个工作区从一致的备份生成关闭状态的 SQLite 单文件。若仍有 `-wal`、`-shm` 或 `-journal`，先从包含它们的完整副本用 SQLite 备份命令生成新单文件，保留原日志。输出使用一个不存在的文件，目标目录须支持同卷硬链接。
3. 以下示例假定 `cold/open_ai_canvas.db` 是已核对的冷备单库，`trial` 是准备好的工作目录，里面尚无同名数据库。

```bash
./tools/beeftv-schema-migrate --version
./tools/beeftv-schema-migrate --inspect --source cold/open_ai_canvas.db
./tools/beeftv-schema-migrate --source cold/open_ai_canvas.db --output trial/open_ai_canvas.db
./tools/beeftv-schema-migrate --inspect --source trial/open_ai_canvas.db
```

只有识别为 Go 历史库或当前 Go 库的文件才可转换。工具以 Go 原生迁移流程生成副本，核对关键业务数据、引用、结构、台账与源文件摘要后发布新文件。检查输出中 `after.ready` 和 `after.current`，可在编译机从仓库根执行 `python3 beeftv-rs/crates/beeftv-db/tests/run_go_migration.py` 单独复核合成历史样本。

从隔离的工作副本启动两次，核对管理员接口 `/api/system/status`、团队权限、项目、分镜、画布、资源及账务。核实 `schema.holds` 中的历史未完成项和原上游回执，避免重复生成或重复扣费。启用新服务前保留旧目录及启动配置。需要退回时先停止新服务，单独备份切换后的新增写入，再用旧版本与其配套的完整备份恢复。

### 托管服务验收与可选渠道

先用 `/api/health/live`、`/api/health/startup` 和 `/api/health/ready` 分别核对进程、启动和就绪。比对 `/api/system/version` 的 `build.commit` 和构建提交。登录、素材、任务与授权仍应在独立工作区验收，避免向正式库写入测试任务。站点的 Rust 接口说明由 `/api/openapi.yaml` 提供。

方舟私有素材同步默认关闭。在托管站点启用前，配置 `CANVAS_PUBLIC_BASE_URL` 为方舟可访问的本站 HTTPS 根地址，包含实际对外端口，不附带 `/api`。最高管理员再通过 `/api/settings/ark-private-assets` 配置渠道。素材取件票据限定对象和有效期，不应把请求查询串记入代理访问日志。已绑定的私桶对象可使用临时签名地址。

技能市场可通过 `BEEFTV_SKILLHUB_URL` 设置受信任的 HTTPS 服务。包内容和文件摘要在安装时检查。如需强制验签，配置 `BEEFTV_SKILLHUB_TRUSTED_KEYS` 的密钥 ID 到公钥的 JSON 映射并设置 `BEEFTV_SKILLHUB_REQUIRE_SIGNATURE=true`。签名或密钥无效时拒绝安装。

### 外部 MCP 手动接入

将发行包内的 `tools/beeftv-mcp` 放在运行外部工具的 Linux x86_64 电脑上，Windows 使用对应的 `beeftv-mcp.exe`。让工具能从 PATH 找到程序。网站的 MCP 页面需具备相应权限，先选择只读，生成后将一次性配置合并到客户端的私有设置。令牌使用 `BEEFTV_CLIENT_TOKEN` 环境变量传递，避免放入命令行、仓库或日志。重新启动外部工具并检查最近访问时间。读写权限允许调用生成工具，可能产生渠道费用。断开连接后同时删除该工具保存的旧配置。

程序用 `--api-base` 和 `--client-id` 指定托管服务和登记标识。默认通过 `business.list` 和 `business.call` 按需发现和使用业务接口。`--read-only` 可进一步收紧权限。`--data-dir` 是独立的本地只读模式，不与远程参数混用。外部工具不需要访问 VPS 工作区文件或服务器登录凭据。

### 插件与技能联网

技能的 GitHub 安装使用 `api.github.com` 和 `codeload.github.com`。只对勾选了自动更新的技能每 6 小时尝试一次同步。插件更新由管理员确认。可在服务端通过 `CANVAS_PLUGIN_NPM_REGISTRY`、`CANVAS_PLUGIN_CURATED_URL` 指定可信 HTTPS 插件源和精选目录。隔离验收使用的 `CANVAS_GITHUB_SKILL_TEST_SERVER` 仅允许 HTTP 回环地址，正常部署留空。托管服务不接受本机目录安装，不运行 npm 生命周期脚本或第三方 Node 供应商模块。
