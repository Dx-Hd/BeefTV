//! 桌面端更新发版清单工具：1:1 替代原 Go `backend/cmd/update-release`。
//!
//! 支持：
//! - `generate`: 扫描安装包文件，计算内容校验指纹并输出标准 `latest.json` 更新清单
//! - `verify`: 校验本地安装包与 `latest.json` 清单中的摘要及字节长度是否一致

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(name = "update-release", about = "BeefTV desktop release manifest tool")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// 生成桌面更新清单 JSON
    Generate {
        #[arg(long)]
        version: String,
        #[arg(long, default_value = "windows-x86_64")]
        platform: String,
        #[arg(long)]
        artifact: PathBuf,
        #[arg(long)]
        download_url: String,
        #[arg(long, default_value = "")]
        notes: String,
        #[arg(long)]
        output: PathBuf,
    },
    /// 校验更新清单与安装包一致性
    Verify {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long, default_value = "windows-x86_64")]
        platform: String,
        #[arg(long)]
        artifact: PathBuf,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseManifest {
    pub version: String,
    pub notes: String,
    pub platforms: BTreeMap<String, PlatformArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlatformArtifact {
    pub url: String,
    pub size: u64,
    pub checksum: String,
}

use sha2::{Digest, Sha256};

pub fn compute_checksum(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("sha256:{}", hex::encode(hasher.finalize()))
}

pub fn build_manifest(
    version: String,
    platform: String,
    bytes: &[u8],
    download_url: String,
    notes: String,
) -> ReleaseManifest {
    let mut platforms = BTreeMap::new();
    platforms.insert(
        platform,
        PlatformArtifact {
            url: download_url,
            size: bytes.len() as u64,
            checksum: compute_checksum(bytes),
        },
    );
    ReleaseManifest {
        version,
        notes,
        platforms,
    }
}

pub fn verify_artifact(manifest: &ReleaseManifest, platform: &str, bytes: &[u8]) -> Result<()> {
    let entry = manifest
        .platforms
        .get(platform)
        .with_context(|| format!("清单中缺少平台条目: {platform}"))?;
    if entry.size != bytes.len() as u64 {
        bail!("安装包字节长度不匹配: 期望 {}，实际 {}", entry.size, bytes.len());
    }
    let actual = compute_checksum(bytes);
    if entry.checksum != actual {
        bail!("安装包校验和不匹配: 期望 {}，实际 {}", entry.checksum, actual);
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Generate {
            version,
            platform,
            artifact,
            download_url,
            notes,
            output,
        } => {
            let bytes = fs::read(&artifact)
                .with_context(|| format!("无法读取安装包: {}", artifact.display()))?;
            let manifest = build_manifest(version, platform, &bytes, download_url, notes);
            let json = serde_json::to_string_pretty(&manifest)?;
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            fs::write(&output, json)?;
            println!("release manifest written to {}", output.display());
        }
        Commands::Verify {
            manifest,
            platform,
            artifact,
        } => {
            let raw = fs::read_to_string(&manifest)?;
            let parsed: ReleaseManifest = serde_json::from_str(&raw)?;
            let bytes = fs::read(&artifact)?;
            verify_artifact(&parsed, &platform, &bytes)?;
            println!("verified {} ({}) successfully", parsed.version, platform);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_and_verifies_release_manifest() {
        let payload = b"beeftv-desktop-installer-binary";
        let manifest = build_manifest(
            "0.2.0".into(),
            "windows-x86_64".into(),
            payload,
            "https://releases.example.invalid/beeftv-0.2.0.msi".into(),
            "Rust 全栈发布".into(),
        );
        assert!(verify_artifact(&manifest, "windows-x86_64", payload).is_ok());
        assert!(verify_artifact(&manifest, "windows-x86_64", b"tampered").is_err());
    }
}
