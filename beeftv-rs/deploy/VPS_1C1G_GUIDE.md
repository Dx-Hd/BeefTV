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
   - `CANVAS_TASK_CONCURRENCY=2` 与 `MemoryMax=512M`：专为 1核1G 调优。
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
4. **配置 Cloudflare R2（强烈推荐用于 1核1G 小硬盘）**：
   - 在 Cloudflare 控制台创建一个 R2 Bucket 与 API Token（对象读写权限）。
   - 在系统设置「参考素材对象存储」中填入：
     - Endpoint：`https://<ACCOUNT_ID>.r2.cloudflarestorage.com`
     - Bucket：你的桶名
     - Region：`auto`
     - Access Key ID / Secret Access Key
     - Public Base URL（可选：绑定了自定义公开域名就填上；留空则自动用私有桶 3600 秒预签名链接）
   - 点击「测试连接」通过后启用。此后新上传与生成交付的媒体自动存进 R2 并删除本地副本，读取走 `302` 直链由 R2 承载带宽与 Range 播放。

---

## 5. 每日定时加密备份（必须保护 `.settings-key`）

```bash
# 一次性生成备份加密口令（切勿和备份包放在同一个公开桶）
sudo openssl rand -base64 32 | sudo tee /root/.beeftv-backup.pass > /dev/null
sudo chmod 600 /root/.beeftv-backup.pass

# 加入 crontab 每天凌晨 3 点备份（复用仓库 backup-sqlite.sh）
# 0 3 * * * CANVAS_BACKUP_PASSPHRASE_FILE=/root/.beeftv-backup.pass /opt/beeftv/deploy/backup-sqlite.sh /opt/beeftv/data /opt/beeftv/backups
```
请定期把 `/opt/beeftv/backups/*.enc` 同步到异地存储，并离线保管 `/root/.beeftv-backup.pass`（丢失 `.settings-key` 将无法解密渠道与 R2 密钥）。
