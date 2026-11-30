//! 后台服务：把本程序装成当前用户的 launchd 服务(LaunchAgent)，登录后自动运行，不需要终端窗口。
//! 设计见 `docs/superpowers/specs/2026-11-30-service-upgrade-design.md`(本地文件)。

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, anyhow, bail};

use crate::config::{Paths, home_dir};
use crate::{t, i18n::tr};

/// launchd 服务标签，也是启动配置的文件名。
pub const SERVICE_LABEL: &str = "io.github.jason213.agent-session-index";

/// 后台服务用到的三个位置。
#[derive(Debug, Clone)]
pub struct ServicePaths {
    /// 启动配置：`<LaunchAgents>/<标签>.plist`。
    pub plist: PathBuf,
    /// 服务运行的程序副本：`<数据目录>/bin/agent-session-index`，升级时替换它。
    pub binary: PathBuf,
    /// 服务的标准输出与错误：`<数据目录>/service.log`。
    pub log: PathBuf,
}

impl ServicePaths {
    pub fn new(launch_agents: &Path, data_dir: &Path) -> Self {
        ServicePaths {
            plist: launch_agents.join(format!("{SERVICE_LABEL}.plist")),
            binary: data_dir.join("bin/agent-session-index"),
            log: data_dir.join("service.log"),
        }
    }

    /// 当前用户的真实位置：`~/Library/LaunchAgents` 与数据目录(随 `AGENT_SESSION_INDEX_HOME` 变化)。
    pub fn current() -> Self {
        Self::new(&home_dir().join("Library/LaunchAgents"), &Paths::resolve().data_dir)
    }
}

/// XML 文本转义。
fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// 生成启动配置：登录时运行 `<程序副本> serve --no-open`，退出后自动重启，PATH 用安装时终端的 PATH，
/// 后台服务才能找到各 agent 的命令；安装时设置了 `AGENT_SESSION_INDEX_HOME`(`index_home`)就一并传给服务，
/// 服务才会读同一份配置和索引。端口被前台运行的本服务占用时，后台实例会退出，launchd 稍后重试。
pub fn render_plist(paths: &ServicePaths, path_env: &str, index_home: Option<&str>) -> String {
    let (label, binary, log, path) =
        (xml(SERVICE_LABEL), xml(&paths.binary.to_string_lossy()), xml(&paths.log.to_string_lossy()), xml(path_env));
    let home = index_home
        .map(|h| format!("\n\t\t<key>AGENT_SESSION_INDEX_HOME</key>\n\t\t<string>{}</string>", xml(h)))
        .unwrap_or_default();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
\t<key>Label</key>
\t<string>{label}</string>
\t<key>ProgramArguments</key>
\t<array>
\t\t<string>{binary}</string>
\t\t<string>serve</string>
\t\t<string>--no-open</string>
\t</array>
\t<key>RunAtLoad</key>
\t<true/>
\t<key>KeepAlive</key>
\t<true/>
\t<key>EnvironmentVariables</key>
\t<dict>
\t\t<key>PATH</key>
\t\t<string>{path}</string>{home}
\t</dict>
\t<key>StandardOutPath</key>
\t<string>{log}</string>
\t<key>StandardErrorPath</key>
\t<string>{log}</string>
</dict>
</plist>
"
    )
}

/// 调用 `launchctl` 管理当前用户(gui/<uid>)域中的本服务；`program` 在测试中换成替身。
pub struct Launchctl {
    pub program: PathBuf,
    pub uid: u32,
}

impl Launchctl {
    /// 真实的 `/bin/launchctl` 与当前用户的 uid(取自 `/usr/bin/id -u`)。
    pub fn system() -> Result<Self> {
        let out = Command::new("/usr/bin/id").arg("-u").output().context(tr("读取用户 ID 失败", "Failed to read the user ID"))?;
        let uid = String::from_utf8_lossy(&out.stdout).trim().parse().map_err(|_| anyhow!(tr("读取用户 ID 失败", "Failed to read the user ID")))?;
        Ok(Launchctl { program: PathBuf::from("/bin/launchctl"), uid })
    }

    fn run(&self, args: &[&str]) -> Result<Output> {
        Command::new(&self.program)
            .args(args)
            .output()
            .with_context(|| t!("运行 {} 失败", "Failed to run {}", self.program.display()))
    }

    fn target(&self) -> String {
        format!("gui/{}/{SERVICE_LABEL}", self.uid)
    }

    /// 加载启动配置并启动服务。
    pub fn bootstrap(&self, plist: &Path) -> Result<()> {
        let out = self.run(&["bootstrap", &format!("gui/{}", self.uid), &plist.to_string_lossy()])?;
        if !out.status.success() {
            bail!(t!("加载后台服务失败：{}", "Failed to load the background service: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(())
    }

    /// 停止并卸载服务，等 launchd 真正卸载完(最多 5 秒)再返回：bootout 是异步的，紧接着 bootstrap
    /// 会报“Input/output error”。本来就没加载时 launchctl 会报错，忽略即可。
    pub fn bootout(&self) -> Result<()> {
        self.run(&["bootout", &self.target()])?;
        for _ in 0..50 {
            if !self.run(&["print", &self.target()]).is_ok_and(|out| out.status.success()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Ok(())
    }

    /// 重启服务。
    pub fn kickstart(&self) -> Result<()> {
        let out = self.run(&["kickstart", "-k", &self.target()])?;
        if !out.status.success() {
            bail!(t!("重启后台服务失败：{}", "Failed to restart the background service: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(())
    }

    /// 服务是否在运行(`launchctl print` 显示 `state = running`)。
    pub fn is_running(&self) -> bool {
        self.run(&["print", &self.target()])
            .is_ok_and(|out| out.status.success() && String::from_utf8_lossy(&out.stdout).contains("state = running"))
    }
}

/// 已安装程序副本的版本(运行 `<程序> --version`)；没有安装或读不到时为 None。
pub fn installed_version(binary: &Path) -> Option<String> {
    let out = Command::new(binary).arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    out.status.success().then(|| text.split_whitespace().last().map(str::to_string)).flatten()
}

/// 安装或重新安装后台服务：写启动配置，卸载旧服务后加载。已安装的程序副本比 `exe`(版本 `exe_version`)新时保留它，
/// 从旧的下载副本重新安装(例如为了更新 PATH)不会降级；版本相同或更旧时用 `exe` 覆盖。
pub fn install(
    paths: &ServicePaths,
    exe: &Path,
    exe_version: &str,
    path_env: &str,
    index_home: Option<&str>,
    lc: &Launchctl,
) -> Result<()> {
    let bin_dir = paths.binary.parent().ok_or_else(|| anyhow!(tr("程序路径无效", "Invalid program path")))?;
    std::fs::create_dir_all(bin_dir).with_context(|| t!("创建目录失败：{}", "Failed to create directory: {}", bin_dir.display()))?;
    let replace = installed_version(&paths.binary).is_none_or(|installed| !crate::upgrade::is_newer(&installed, exe_version));
    if replace && exe.canonicalize().ok() != paths.binary.canonicalize().ok() {
        // 先复制到同目录的临时文件再改名，正在运行的旧副本不受影响。
        let tmp = bin_dir.join(".agent-session-index.new");
        std::fs::copy(exe, &tmp).with_context(|| t!("复制程序失败：{}", "Failed to copy the program: {}", exe.display()))?;
        std::fs::set_permissions(&tmp, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        std::fs::rename(&tmp, &paths.binary)?;
    }
    let agents_dir = paths.plist.parent().ok_or_else(|| anyhow!(tr("启动配置路径无效", "Invalid launch agent path")))?;
    std::fs::create_dir_all(agents_dir).with_context(|| t!("创建目录失败：{}", "Failed to create directory: {}", agents_dir.display()))?;
    std::fs::write(&paths.plist, render_plist(paths, path_env, index_home))
        .with_context(|| t!("写入启动配置失败：{}", "Failed to write the launch agent: {}", paths.plist.display()))?;
    lc.bootout()?;
    lc.bootstrap(&paths.plist)
}

/// 卸载后台服务：停止服务，删除启动配置和程序副本；配置文件、索引与回收区保留。
pub fn uninstall(paths: &ServicePaths, lc: &Launchctl) -> Result<()> {
    lc.bootout()?;
    for file in [&paths.plist, &paths.binary] {
        if file.exists() {
            std::fs::remove_file(file).with_context(|| t!("删除文件失败：{}", "Failed to delete file: {}", file.display()))?;
        }
    }
    Ok(())
}

/// 后台服务的状态。
#[derive(Debug, PartialEq, Eq)]
pub struct ServiceStatus {
    pub installed: bool,
    pub running: bool,
}

pub fn status(paths: &ServicePaths, lc: &Launchctl) -> ServiceStatus {
    ServiceStatus { installed: paths.plist.exists(), running: lc.is_running() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 记录每次调用参数的 launchctl 替身：`bootstrap` 后视为已加载、`print` 输出运行中；`bootout` 后视为未加载，
    /// 并以 `bootout_exit` 退出(没加载时真实的 launchctl 会报错)。日志不记 `print`，便于断言调用顺序。
    fn stub_launchctl(dir: &Path, bootout_exit: i32) -> (Launchctl, PathBuf) {
        let log = dir.join("launchctl.log");
        let loaded = dir.join("loaded");
        let program = dir.join("launchctl");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\ncase \"$1\" in\n\
                 print) [ -f '{loaded}' ] || exit 113; echo 'state = running'; exit 0 ;;\n\
                 bootstrap) touch '{loaded}' ;;\n\
                 bootout) rm -f '{loaded}'; echo \"$@\" >> '{log}'; exit {bootout_exit} ;;\n\
                 esac\necho \"$@\" >> '{log}'\nexit 0\n",
                loaded = loaded.display(),
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        (Launchctl { program, uid: 501 }, log)
    }

    fn fixture() -> (tempfile::TempDir, ServicePaths, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let paths = ServicePaths::new(&dir.path().join("LaunchAgents"), &dir.path().join("data"));
        let exe = dir.path().join("downloaded/agent-session-index");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "#!/bin/sh\necho v1\n").unwrap();
        (dir, paths, exe)
    }

    #[test]
    fn plist_has_program_args_path_and_log() {
        let (_d, paths, _) = fixture();
        let plist = render_plist(&paths, "/usr/bin:/opt/homebrew/bin", None);
        assert!(plist.contains(&format!("<string>{SERVICE_LABEL}</string>")));
        let args = format!("<string>{}</string>\n\t\t<string>serve</string>\n\t\t<string>--no-open</string>", paths.binary.display());
        assert!(plist.contains(&args), "{plist}");
        assert!(plist.contains("<key>RunAtLoad</key>\n\t<true/>") && plist.contains("<key>KeepAlive</key>\n\t<true/>"));
        assert!(plist.contains("<key>PATH</key>\n\t\t<string>/usr/bin:/opt/homebrew/bin</string>"));
        assert!(plist.contains(&format!("<string>{}</string>", paths.log.display())));
    }

    #[test]
    fn plist_escapes_xml() {
        let (_d, paths, _) = fixture();
        assert!(render_plist(&paths, "/a&b<c>", None).contains("<string>/a&amp;b&lt;c&gt;</string>"));
    }

    #[test]
    fn install_copies_binary_and_bootstraps() {
        let (dir, paths, exe) = fixture();
        let (lc, log) = stub_launchctl(dir.path(), 3);
        install(&paths, &exe, "1.0.0", "/usr/bin", None, &lc).unwrap();
        assert_eq!(std::fs::read_to_string(&paths.binary).unwrap(), "#!/bin/sh\necho v1\n");
        let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&paths.binary).unwrap().permissions());
        assert_eq!(mode & 0o111, 0o111, "固定位置的程序要可执行");
        assert!(render_plist(&paths, "/usr/bin", None) == std::fs::read_to_string(&paths.plist).unwrap());
        let calls = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            [format!("bootout gui/501/{SERVICE_LABEL}"), format!("bootstrap gui/501 {}", paths.plist.display())]
        );
        assert_eq!(status(&paths, &lc), ServiceStatus { installed: true, running: true });
    }

    #[test]
    fn install_twice_boots_out_then_bootstraps() {
        let (dir, paths, exe) = fixture();
        let (lc, _) = stub_launchctl(dir.path(), 0);
        install(&paths, &exe, "1.0.0", "/old", None, &lc).unwrap();
        install(&paths, &exe, "1.0.0", "/new", None, &lc).unwrap();
        assert!(std::fs::read_to_string(&paths.plist).unwrap().contains("<string>/new</string>"));
        // 从已安装的固定位置再次安装时不必复制自身。
        install(&paths, &paths.binary.clone(), "1.0.0", "/new", None, &lc).unwrap();
        assert!(paths.binary.exists());
    }

    #[test]
    fn plist_passes_custom_home() {
        let (_d, paths, _) = fixture();
        let plist = render_plist(&paths, "/usr/bin", Some("/tmp/my home"));
        assert!(plist.contains("<key>AGENT_SESSION_INDEX_HOME</key>\n\t\t<string>/tmp/my home</string>"), "{plist}");
        assert!(!render_plist(&paths, "/usr/bin", None).contains("AGENT_SESSION_INDEX_HOME"));
    }

    /// 写一个 `--version` 输出指定版本的程序。
    fn versioned_program(path: &Path, version: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\necho 'agent-session-index {version}'\n")).unwrap();
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }

    #[test]
    fn installed_version_reads_version_flag() {
        let (_d, paths, _) = fixture();
        assert_eq!(installed_version(&paths.binary), None);
        versioned_program(&paths.binary, "1.2.3");
        assert_eq!(installed_version(&paths.binary).as_deref(), Some("1.2.3"));
    }

    /// 从旧的下载副本重新安装(例如为了更新 PATH)时不能把已升级的服务程序换回旧版本。
    #[test]
    fn install_keeps_newer_installed_binary() {
        let (dir, paths, exe) = fixture();
        let (lc, _) = stub_launchctl(dir.path(), 0);
        versioned_program(&paths.binary, "9.0.0");
        install(&paths, &exe, "1.1.0", "/usr/bin", None, &lc).unwrap();
        assert_eq!(installed_version(&paths.binary).as_deref(), Some("9.0.0"));
        install(&paths, &exe, "9.1.0", "/usr/bin", None, &lc).unwrap();
        assert_eq!(std::fs::read_to_string(&paths.binary).unwrap(), "#!/bin/sh\necho v1\n");
        // 版本相同时也覆盖(同一版本重装、开发中重新编译)。
        versioned_program(&paths.binary, "1.1.0");
        install(&paths, &exe, "1.1.0", "/usr/bin", None, &lc).unwrap();
        assert_eq!(std::fs::read_to_string(&paths.binary).unwrap(), "#!/bin/sh\necho v1\n");
    }

    /// launchd 的 bootout 是异步的：替身在 bootout 后的前 3 次 print 里仍显示已加载，此时 bootstrap 返回
    /// “Input/output error”。重新安装要等旧服务卸载完再加载。
    #[test]
    fn reinstall_waits_for_bootout_to_finish() {
        let (dir, paths, exe) = fixture();
        let (log, left) = (dir.path().join("launchctl.log"), dir.path().join("left"));
        let program = dir.path().join("launchctl");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{log}'\nn=$(cat '{left}' 2>/dev/null || echo 0)\n\
                 case \"$1\" in\n\
                 bootout) echo 3 > '{left}' ;;\n\
                 print) [ \"$n\" -gt 0 ] || exit 113; echo $((n - 1)) > '{left}' ;;\n\
                 bootstrap) [ \"$n\" -gt 0 ] && {{ echo 'Bootstrap failed: 5: Input/output error' >&2; exit 5; }} ;;\n\
                 esac\nexit 0\n",
                log = log.display(),
                left = left.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let lc = Launchctl { program, uid: 501 };
        install(&paths, &exe, "1.0.0", "/usr/bin", None, &lc).unwrap();
        assert!(std::fs::read_to_string(&log).unwrap().lines().last().unwrap().starts_with("bootstrap"));
    }

    #[test]
    fn uninstall_removes_plist_and_binary_keeps_data() {
        let (dir, paths, exe) = fixture();
        let (lc, log) = stub_launchctl(dir.path(), 0);
        install(&paths, &exe, "1.0.0", "/usr/bin", None, &lc).unwrap();
        let kept = dir.path().join("data/index.db");
        std::fs::write(&kept, "索引").unwrap();
        uninstall(&paths, &lc).unwrap();
        assert!(!paths.plist.exists() && !paths.binary.exists());
        assert!(kept.exists());
        assert!(std::fs::read_to_string(&log).unwrap().lines().last().unwrap().starts_with("bootout"));
        assert!(!status(&paths, &lc).installed);
    }
}
