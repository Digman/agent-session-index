//! 升级：查询 GitHub 上的最新 Release，下载 zip、校验 SHA-256、解压后原子替换程序。
//! 只在用户执行 `upgrade` 时联网；联网、校验、解压都用 macOS 自带命令(`curl`、`shasum`、`ditto`)。

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::{i18n::tr, t};

/// GitHub 上最新 Release 的接口地址(公开接口，不需要登录)。
pub const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/Jason213/agent-session-index/releases/latest";

/// 最新 Release 中本程序需要的信息。
#[derive(Debug, PartialEq, Eq)]
pub struct Release {
    /// 版本号，不带开头的 `v`。
    pub version: String,
    /// zip 下载地址。
    pub url: String,
    /// zip 的 SHA-256(小写十六进制)。
    pub sha256: String,
    /// 发布页地址。
    pub page: String,
}

/// 解析 Release 接口的 JSON：取版本号、名为 `agent-session-index-<版本>-macos.zip` 的附件及其 `digest`。
pub fn parse_release(json: &str) -> Result<Release> {
    let v: Value = serde_json::from_str(json).context(tr("无法解析版本信息", "Failed to parse the release information"))?;
    let version = v["tag_name"].as_str().unwrap_or_default().trim_start_matches('v').to_string();
    let name = format!("agent-session-index-{version}-macos.zip");
    let asset = v["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"] == name.as_str()))
        .ok_or_else(|| anyhow!(t!("最新版本 {} 没有安装包 {}", "Release {} has no package {}", version, name)))?;
    let sha256 = asset["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .ok_or_else(|| anyhow!(tr("安装包缺少校验值", "The package has no checksum")))?
        .to_lowercase();
    Ok(Release {
        version,
        url: asset["browser_download_url"].as_str().unwrap_or_default().to_string(),
        sha256,
        page: v["html_url"].as_str().unwrap_or_default().to_string(),
    })
}

/// 按 `主.次.修订` 数字比较，`candidate` 比 `current` 新时为 true。
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let parts = |s: &str| s.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    parts(candidate) > parts(current)
}

/// 升级结果。
#[derive(Debug)]
pub enum UpgradeOutcome {
    UpToDate { version: String },
    Upgraded { from: String, to: String, page: String },
}

/// 用 curl 下载；`output` 为空时返回响应正文。网络错误、HTTP 错误都报错。
fn curl(url: &str, output: Option<&Path>) -> Result<String> {
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.args(["-fsSL", "--max-time", "300", "-H", "Accept: application/vnd.github+json", url]);
    if let Some(out) = output {
        cmd.arg("-o").arg(out);
    }
    let out = cmd.output().context(tr("运行 curl 失败", "Failed to run curl"))?;
    if !out.status.success() {
        bail!(t!("下载失败：{}：{}", "Download failed: {}: {}", url, String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 查询 `api_url` 给出的最新版本；比 `current` 新(或 `force`)时下载、校验、解压，再原子替换 `target`。
/// 任何一步失败都不改动 `target`。
pub fn upgrade(api_url: &str, current: &str, target: &Path, force: bool) -> Result<UpgradeOutcome> {
    let release = parse_release(&curl(api_url, None)?)?;
    if !force && !is_newer(&release.version, current) {
        return Ok(UpgradeOutcome::UpToDate { version: current.to_string() });
    }
    let work = tempfile_dir()?;
    let result = install_release(&release, &work, target);
    let _ = std::fs::remove_dir_all(&work);
    result?;
    Ok(UpgradeOutcome::Upgraded { from: current.to_string(), to: release.version, page: release.page })
}

/// 本次升级专用的临时目录：进程号加进程内序号，同一进程里同时升级(测试并行)也不会共用目录。
fn tempfile_dir() -> Result<PathBuf> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("agent-session-index-upgrade-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).with_context(|| t!("创建目录失败：{}", "Failed to create directory: {}", dir.display()))?;
    Ok(dir)
}

fn install_release(release: &Release, work: &Path, target: &Path) -> Result<()> {
    let zip = work.join("package.zip");
    curl(&release.url, Some(&zip))?;
    let out = Command::new("/usr/bin/shasum").args(["-a", "256"]).arg(&zip).output().context(tr("运行 shasum 失败", "Failed to run shasum"))?;
    let actual = String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap_or_default().to_lowercase();
    if actual != release.sha256 {
        bail!(tr("安装包校验不一致，已放弃升级", "The package checksum does not match; upgrade cancelled"));
    }
    let unpacked = work.join("unpacked");
    let ok = Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(&zip).arg(&unpacked).status().context(tr("运行 ditto 失败", "Failed to run ditto"))?;
    if !ok.success() {
        bail!(tr("解压安装包失败", "Failed to unpack the package"));
    }
    let new_binary = unpacked.join(format!("agent-session-index-{}-macos/agent-session-index", release.version));
    if !new_binary.is_file() {
        bail!(tr("安装包中没有找到程序", "The program was not found in the package"));
    }
    let dir = target.parent().ok_or_else(|| anyhow!(tr("程序路径无效", "Invalid program path")))?;
    // 先放到目标同目录再改名覆盖：同一文件系统内改名是原子的，正在运行的旧程序不受影响。
    let tmp = dir.join(".agent-session-index.upgrade");
    std::fs::copy(&new_binary, &tmp).with_context(|| t!("写入程序失败：{}", "Failed to write the program: {}", tmp.display()))?;
    std::fs::set_permissions(&tmp, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    std::fs::rename(&tmp, target).with_context(|| t!("替换程序失败：{}", "Failed to replace the program: {}", target.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn parse_release_reads_version_asset_and_digest() {
        let json = r#"{"tag_name":"v1.2.0","html_url":"https://example.test/r/v1.2.0","assets":[
            {"name":"other.txt","browser_download_url":"https://example.test/o","digest":"sha256:00"},
            {"name":"agent-session-index-1.2.0-macos.zip","browser_download_url":"https://example.test/z","digest":"sha256:ABC"}]}"#;
        let r = parse_release(json).unwrap();
        assert_eq!(r, Release { version: "1.2.0".into(), url: "https://example.test/z".into(), sha256: "abc".into(), page: "https://example.test/r/v1.2.0".into() });
        assert!(parse_release(r#"{"tag_name":"v1.2.0","html_url":"x","assets":[]}"#).is_err());
    }

    #[test]
    fn is_newer_compares_numerically() {
        assert!(is_newer("1.10.0", "1.9.9"));
        assert!(is_newer("2.0.0", "1.99.99"));
        assert!(!is_newer("1.1.0", "1.1.0"));
        assert!(!is_newer("1.0.9", "1.1.0"));
    }

    /// 本机假服务：`/latest` 返回 Release 信息，`/zip` 返回 zip；`digest` 为写进 Release 信息的校验值。
    struct FakeRelease {
        api: String,
        _dir: tempfile::TempDir,
    }

    fn fake_release(version: &str, digest_override: Option<&str>) -> FakeRelease {
        let dir = tempfile::tempdir().unwrap();
        let name = format!("agent-session-index-{version}-macos");
        let stage = dir.path().join(&name);
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(stage.join("agent-session-index"), format!("#!/bin/sh\necho {version}\n")).unwrap();
        let zip = dir.path().join(format!("{name}.zip"));
        let ok = std::process::Command::new("/usr/bin/ditto").args(["-c", "-k", "--keepParent"]).arg(&stage).arg(&zip).status().unwrap();
        assert!(ok.success());
        let out = std::process::Command::new("/usr/bin/shasum").args(["-a", "256"]).arg(&zip).output().unwrap();
        let sha = String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap().to_string();
        let zip_bytes = std::fs::read(&zip).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let digest = digest_override.map(str::to_string).unwrap_or(sha);
        let latest = format!(
            r#"{{"tag_name":"v{version}","html_url":"http://127.0.0.1:{port}/page","assets":[{{"name":"{name}.zip","browser_download_url":"http://127.0.0.1:{port}/zip","digest":"sha256:{digest}"}}]}}"#
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                // 读到请求头结束为止，避免一次 read 只拿到半行请求。
                let mut raw = Vec::new();
                let mut buf = [0u8; 1024];
                while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&buf[..n]),
                    }
                }
                let req = String::from_utf8_lossy(&raw);
                let body: Vec<u8> = if req.starts_with("GET /zip") { zip_bytes.clone() } else { latest.clone().into_bytes() };
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(&body));
            }
        });
        FakeRelease { api: format!("http://127.0.0.1:{port}/latest"), _dir: dir }
    }

    fn target_with(content: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("agent-session-index");
        std::fs::write(&target, content).unwrap();
        (dir, target)
    }

    #[test]
    fn upgrade_replaces_target_from_fake_release() {
        let rel = fake_release("9.9.9", None);
        let (_d, target) = target_with("old");
        let out = upgrade(&rel.api, "1.1.0", &target, false).unwrap();
        assert!(matches!(out, UpgradeOutcome::Upgraded { ref from, ref to, .. } if from == "1.1.0" && to == "9.9.9"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "#!/bin/sh\necho 9.9.9\n");
        let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&target).unwrap().permissions());
        assert_eq!(mode & 0o111, 0o111);
    }

    #[test]
    fn upgrade_up_to_date_unless_forced() {
        let rel = fake_release("1.1.0", None);
        let (_d, target) = target_with("old");
        assert!(matches!(upgrade(&rel.api, "1.1.0", &target, false).unwrap(), UpgradeOutcome::UpToDate { .. }));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert!(matches!(upgrade(&rel.api, "1.1.0", &target, true).unwrap(), UpgradeOutcome::Upgraded { .. }));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "#!/bin/sh\necho 1.1.0\n");
    }

    #[test]
    fn upgrade_rejects_bad_digest_and_keeps_binary() {
        let rel = fake_release("9.9.9", Some("0000"));
        let (_d, target) = target_with("old");
        let err = upgrade(&rel.api, "1.1.0", &target, false).unwrap_err().to_string();
        assert!(err.contains("校验"), "{err}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
    }

    #[test]
    fn upgrade_reports_unreachable_server() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (_d, target) = target_with("old");
        assert!(upgrade(&format!("http://127.0.0.1:{port}/latest"), "1.1.0", &target, false).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
    }
}
