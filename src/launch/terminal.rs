//! 四种终端启动器(方案 10.2)。启动后都要把终端切到前台。动态值只通过 `osascript` 的 argv
//! 或 `/bin/sh -c` 的位置参数传递，不拼进脚本源码。

use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};

use super::{PreparedLaunch, is_executable, resolve_bin};
use crate::config::Terminal;
use crate::i18n::tr;

const OSASCRIPT: &str = "/usr/bin/osascript";

/// cmux 命令行程序在应用包内的相对位置；Homebrew 等装到 PATH 中的 `cmux` 也是指向它的链接。
const CMUX_CLI_IN_APP: &str = "cmux.app/Contents/Resources/bin/cmux";

/// 查找终端应用的目录：`/Applications` 与 `~/Applications`。
pub fn app_dirs() -> Vec<PathBuf> {
    vec![PathBuf::from("/Applications"), crate::config::home_dir().join("Applications")]
}

/// 查找 cmux 命令行程序：先在 `path_env` 中找，再到 `app_dirs` 下的 cmux 应用包内找。
/// 后台服务的 PATH 常常不含 cmux 的命令行入口，只装了应用也要能用。
pub fn find_cmux(path_env: &OsStr, app_dirs: &[PathBuf]) -> Result<PathBuf> {
    if let Ok(found) = resolve_bin("cmux", path_env, "cmux") {
        return Ok(found);
    }
    app_dirs.iter().map(|d| d.join(CMUX_CLI_IN_APP)).find(|p| is_executable(p)).ok_or_else(|| {
        anyhow!(tr("找不到 cmux 的命令行程序，请确认已安装 cmux", "Cannot find the cmux command-line program. Make sure cmux is installed."))
    })
}

/// 终端不能用的原因，能用时为 None。终端(Terminal.app)随系统安装，始终可用；
/// iTerm2、Ghostty 看 `app_dirs` 下是否有应用，cmux 看能否找到命令行程序。
pub fn terminal_problem(terminal: Terminal, path_env: &OsStr, app_dirs: &[PathBuf]) -> Option<String> {
    let installed = |app: &str| app_dirs.iter().any(|d| d.join(app).is_dir());
    match terminal {
        Terminal::Terminal => None,
        Terminal::Iterm2 => (!installed("iTerm.app")).then(|| tr("没有找到 iTerm2，请先安装", "iTerm2 was not found. Install it first.").to_string()),
        Terminal::Ghostty => (!installed("Ghostty.app")).then(|| tr("没有找到 Ghostty，请先安装", "Ghostty was not found. Install it first.").to_string()),
        Terminal::Cmux => find_cmux(path_env, app_dirs).err().map(|e| e.to_string()),
    }
}

/// 第一次运行(还没有配置文件)时的默认终端：按 cmux、iTerm2、Ghostty 的顺序取第一个可用的，都不可用时用终端。
/// cmux 默认只允许在 cmux 里启动的程序控制它，所以 `inside_cmux`(本服务是否在 cmux 中启动)为 false 时不选 cmux。
pub fn pick_default_terminal(path_env: &OsStr, app_dirs: &[PathBuf], inside_cmux: bool) -> Terminal {
    [Terminal::Cmux, Terminal::Iterm2, Terminal::Ghostty]
        .into_iter()
        .filter(|t| inside_cmux || *t != Terminal::Cmux)
        .find(|t| terminal_problem(*t, path_env, app_dirs).is_none())
        .unwrap_or(Terminal::Terminal)
}

/// Terminal.app：新窗口执行命令。argv：命令。
const TERMINAL_SCRIPT: &str = r#"on run argv
  tell application "Terminal"
    activate
    do script (item 1 of argv)
  end tell
end run"#;

/// iTerm2：有窗口时新建标签页，否则新建窗口，再输入命令。argv：命令。
const ITERM_SCRIPT: &str = r#"on run argv
  tell application id "com.googlecode.iterm2"
    activate
    if (count of windows) = 0 then
      create window with default profile
    else
      tell current window to create tab with default profile
    end if
    tell current session of current window to write text (item 1 of argv)
  end tell
end run"#;

/// Ghostty 1.4：按工作目录与初始输入新建标签页或窗口。argv：工作目录、命令。
const GHOSTTY_SCRIPT: &str = r#"on run argv
  tell application id "com.mitchellh.ghostty"
    activate
    set cfg to new surface configuration
    set initial working directory of cfg to (item 1 of argv)
    set initial input of cfg to (item 2 of argv) & linefeed
    if (count of windows) > 0 then
      new tab in front window with configuration cfg
    else
      new window with configuration cfg
    end if
  end tell
end run"#;

/// cmux：新建并选中工作区，成功后把 cmux 切到前台，用户才能直接看到恢复的会话。
/// 命令行程序要连上正在运行的应用才能新建工作区，所以先用 `ping` 检查；连不上时在后台打开应用(打开失败立即报错)，
/// 每 0.2 秒检查一次，从打开起最多等 10 秒。仍连不上时输出说明和 cmux 自己的原话：可能是应用没起来，
/// 也可能是 cmux 只允许在它里面启动的程序控制它(默认设置)，原话按 cmux 的界面语言显示，这里不解析。
/// `--focus` 只在 cmux 内切换工作区，不会激活 App，所以最后还要 `open -b`。
/// 经 `/bin/sh -c` 执行，动态值作为位置参数传入。argv：cmux 路径、工作目录、命令、标题、open 程序、连不上时的说明。
const CMUX_SCRIPT: &str = r#"cmux="$0" open_app="$4" unreachable="$5"
if ! err=$("$cmux" ping 2>&1 >/dev/null); then
  "$open_app" -g -b com.cmuxterm.app || { printf '%s\n' "$unreachable" >&2; exit 1; }
  end=$(( $(/bin/date +%s) + 10 ))
  until err=$("$cmux" ping 2>&1 >/dev/null); do
    if [ "$(/bin/date +%s)" -ge "$end" ]; then printf '%s\n%s\n' "$unreachable" "$err" >&2; exit 1; fi
    sleep 0.2
  done
fi
"$cmux" new-workspace --cwd "$1" --command "$2" --name "$3" --focus true && exec "$open_app" -b com.cmuxterm.app"#;

/// argv：cmux、窗口、工作区、surface、恢复命令、open。先取消已有输入；开始发送后失败不再新建工作区。
const CMUX_FOCUSED_SCRIPT: &str = r#""$0" send-key --window "$1" --workspace "$2" --surface "$3" ctrl+c &&
"$0" send --window "$1" --workspace "$2" --surface "$3" "$4" &&
"$0" send-key --window "$1" --workspace "$2" --surface "$3" enter &&
exec "$5" -b com.cmuxterm.app"#;

/// 只复用当前选中且前台仅有 Shell 的终端；被占用或无法确认状态时新建工作区。
/// 固定查询到的目标 ID，恢复前用 Ctrl+C 丢弃其输入草稿；发送期间应避免同时输入。
/// 可选探测共用两秒期限，失败或状态未知时沿用新建工作区的路径。
pub(crate) fn cmux_invocation(prepared: &PreparedLaunch, cwd: &Path, title: &str, cmux_bin: &Path) -> (PathBuf, Vec<String>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let query = |args: &[&str]| {
        let mut command = Command::new(cmux_bin);
        command.args(args);
        for key in ["CMUX_WORKSPACE_ID", "CMUX_SURFACE_ID", "CMUX_TAB_ID"] {
            command.env_remove(key);
        }
        invocation_output(&mut command, deadline.saturating_duration_since(std::time::Instant::now()), true)
    };
    let target = query(&["identify", "--no-caller", "--id-format", "uuids", "--json"]).ok()
        .and_then(|output| serde_json::from_slice::<serde_json::Value>(&output).ok())
        .and_then(|context| {
            let focused = &context["focused"];
            match (focused["surface_type"].as_str(), focused["window_id"].as_str(), focused["workspace_id"].as_str(), focused["surface_id"].as_str()) {
                (Some("terminal"), Some(window), Some(workspace), Some(surface)) if !window.is_empty() && !workspace.is_empty() && !surface.is_empty() => {
                    Some([window, workspace, surface].map(str::to_owned))
                }
                _ => None,
            }
        });
    if let Some([window, workspace, surface]) = target
        && let Ok(output) = query(&["top", "--window", &window, "--workspace", &workspace, "--processes", "--id-format", "uuids", "--json"])
        && let Ok(top) = serde_json::from_slice::<serde_json::Value>(&output)
        && let Ok(shells) = std::fs::read_to_string("/etc/shells")
        && cmux_shell_is_idle(&top, &surface, &shells)
    {
        return (
            PathBuf::from("/bin/sh"),
            vec![
                "-c".into(),
                CMUX_FOCUSED_SCRIPT.into(),
                cmux_bin.to_string_lossy().into_owned(),
                window,
                workspace,
                surface,
                prepared.command.clone(),
                "/usr/bin/open".into(),
            ],
        );
    }
    terminal_invocation(Terminal::Cmux, prepared, cwd, title, cmux_bin)
}

fn cmux_shell_is_idle(top: &serde_json::Value, surface_id: &str, shells: &str) -> bool {
    if top["sample"]["enumeration_complete"] != true || top["sample"]["process_details"] != true {
        return false;
    }
    let surface = top["windows"].as_array().into_iter().flatten()
        .flat_map(|w| w["workspaces"].as_array().into_iter().flatten())
        .flat_map(|w| w["panes"].as_array().into_iter().flatten())
        .flat_map(|p| p["surfaces"].as_array().into_iter().flatten())
        .find(|s| s["id"].as_str().is_some_and(|id| id.eq_ignore_ascii_case(surface_id)));
    let Some(surface) = surface.filter(|s| s["type"] == "terminal" && s["tty"].as_str().is_some_and(|tty| !tty.is_empty())) else { return false };
    let Some(groups) = surface["foreground_pgids"].as_array() else { return false };
    let [group] = groups.as_slice() else { return false };
    let Some(group) = group.as_i64().filter(|group| *group > 0) else { return false };
    let Some(processes) = surface["processes"].as_array() else { return false };
    let mut pending: Vec<_> = processes.iter().collect();
    let mut foreground = None;
    while let Some(process) = pending.pop() {
        if let Some(children) = process["children"].as_array() {
            pending.extend(children);
        }
        if process["pgid"].as_i64() == Some(group) {
            if foreground.is_some() {
                return false;
            }
            foreground = Some(process);
        }
    }
    let Some(process) = foreground else { return false };
    if process["pid"].as_i64() != Some(group) || process["tpgid"].as_i64() != Some(group) {
        return false;
    }
    let Some(path) = process["path"].as_str().and_then(|path| Path::new(path).canonicalize().ok()) else { return false };
    shells.lines().map(str::trim).filter(|line| line.starts_with('/'))
        .filter_map(|shell| Path::new(shell).canonicalize().ok()).any(|shell| shell == path)
}

/// 生成启动终端的程序与参数；`cmux_bin` 为已解析的 cmux 路径，仅 cmux 使用。
pub fn terminal_invocation(
    terminal: Terminal,
    prepared: &PreparedLaunch,
    cwd: &Path,
    title: &str,
    cmux_bin: &Path,
) -> (PathBuf, Vec<String>) {
    let cmd = prepared.command.clone();
    let cwd = cwd.to_string_lossy().into_owned();
    let osascript = |script: &str, argv: Vec<String>| {
        let mut args = vec!["-e".to_string(), script.to_string()];
        args.extend(argv);
        (PathBuf::from(OSASCRIPT), args)
    };
    match terminal {
        Terminal::Terminal => osascript(TERMINAL_SCRIPT, vec![cmd]),
        Terminal::Iterm2 => osascript(ITERM_SCRIPT, vec![cmd]),
        Terminal::Ghostty => osascript(GHOSTTY_SCRIPT, vec![cwd, cmd]),
        Terminal::Cmux => (
            PathBuf::from("/bin/sh"),
            vec![
                "-c".to_string(),
                CMUX_SCRIPT.to_string(),
                cmux_bin.to_string_lossy().into_owned(),
                cwd,
                cmd,
                title.to_string(),
                "/usr/bin/open".to_string(),
                tr(
                    "连不上 cmux：可能是 cmux 还没启动，也可能是 cmux 只允许在它里面启动的程序控制它(默认设置)。用后台服务运行时，请在 cmux 设置 > Automation 中把 socket 控制模式改为 password；也可以在“设置”中改用其他终端",
                    "Cannot reach cmux: it may not be running, or it only lets programs started inside cmux control it (the default). When running as a background service, set the socket control mode to password in cmux Settings > Automation, or choose another terminal in Settings",
                )
                .to_string(),
            ],
        ),
    }
}

/// 等待终端响应的上限；首次控制某个 App 时 macOS 可能弹出自动化授权并阻塞 osascript。
pub const TERMINAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// 返回 (EOF, 是否读到数据)；非阻塞流暂时无数据时留待下一轮读取。
fn read_output(stream: &mut UnixStream, output: &mut Vec<u8>) -> io::Result<(bool, bool)> {
    let mut buffer = [0; 8192];
    match stream.read(&mut buffer) {
        Ok(0) => Ok((true, false)),
        Ok(n) => {
            output.extend_from_slice(&buffer[..n]);
            Ok((false, true))
        }
        Err(e) if matches!(e.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) => Ok((false, false)),
        Err(e) => Err(e),
    }
}

fn invocation_output(command: &mut Command, timeout: std::time::Duration, capture_stdout: bool) -> Result<Vec<u8>> {
    let deadline = std::time::Instant::now() + timeout;
    let (mut stdout, target) = if capture_stdout {
        let (reader, writer) = UnixStream::pair().context(tr("创建终端输出通道失败", "Failed to create terminal output channel"))?;
        reader.set_nonblocking(true).context(tr("创建终端输出通道失败", "Failed to create terminal output channel"))?;
        (Some(reader), std::process::Stdio::from(OwnedFd::from(writer)))
    } else {
        (None, std::process::Stdio::null())
    };
    let (mut stderr, writer) = UnixStream::pair().context(tr("创建终端输出通道失败", "Failed to create terminal output channel"))?;
    stderr.set_nonblocking(true).context(tr("创建终端输出通道失败", "Failed to create terminal output channel"))?;
    let program = PathBuf::from(command.get_program());
    let spawned = command
        .stdin(std::process::Stdio::null())
        .stdout(target)
        .stderr(std::process::Stdio::from(OwnedFd::from(writer)))
        .spawn();
    // Command 会保留写端供再次 spawn 使用；关闭父进程的副本，读端才能收到 EOF。
    command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let mut child = spawned
        .with_context(|| crate::t!("启动终端失败：无法执行 {}", "Failed to start the terminal: cannot run {}", program.display()))?;
    let timed_out = || anyhow!(crate::t!(
        "终端在 {} 秒内没有响应，可能正在等待 macOS 的自动化授权。请在系统弹窗中允许后重试，或使用复制的命令",
        "The terminal did not respond within {} seconds; it may be waiting for macOS automation permission. Allow it in the system prompt and try again, or use the copied command",
        timeout.as_secs().max(1)
    ));
    let mut output = Vec::new();
    let mut errors = Vec::new();
    let mut stdout_done = !capture_stdout;
    let mut stderr_done = false;
    let mut status = None;
    let result: Result<_> = (|| {
        loop {
            if std::time::Instant::now() >= deadline {
                return Err(timed_out());
            }
            let mut progressed = false;
            if !stdout_done && let Some(stream) = stdout.as_mut() {
                let (done, read) = read_output(stream, &mut output).context(tr("读取终端输出失败", "Failed to read terminal output"))?;
                stdout_done = done;
                progressed |= done || read;
            }
            if !stderr_done {
                match read_output(&mut stderr, &mut errors) {
                    Ok((done, read)) => { stderr_done = done; progressed |= done || read; }
                    Err(_) => { stderr_done = true; progressed = true; }
                }
            }
            if status.is_none() {
                status = child.try_wait()?;
            }
            if let Some(status) = &status && stdout_done {
                if status.success() {
                    return Ok(output);
                }
                if stderr_done {
                    let stderr = String::from_utf8(errors).unwrap_or_default();
                    bail!("{}", crate::t!("启动终端失败：{}", "Failed to start the terminal: {}", stderr.trim()));
                }
            }
            if !progressed {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    })();
    if result.is_err() && status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

/// 带超时执行启动程序，超时后结束子进程并返回说明。
pub fn run_invocation_with_timeout(program: &Path, args: &[String], timeout: std::time::Duration) -> Result<()> {
    invocation_output(Command::new(program).args(args), timeout, false).map(|_| ())
}

/// 执行启动程序，最多等待 `TERMINAL_TIMEOUT`；非零退出时返回包含 stderr 的错误。
pub fn run_invocation(program: &Path, args: &[String]) -> Result<()> {
    run_invocation_with_timeout(program, args, TERMINAL_TIMEOUT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared() -> PreparedLaunch {
        PreparedLaunch { script: "/data/launch/0123456789abcdef.sh".into(), command: "/bin/sh /data/launch/0123456789abcdef.sh".into() }
    }

    #[test]
    fn osascript_args_carry_dynamic_values_only_in_argv() {
        let cwd = Path::new("/work/it's \"quoted\"");
        for t in [Terminal::Terminal, Terminal::Iterm2, Terminal::Ghostty] {
            let (program, args) = terminal_invocation(t, &prepared(), cwd, "标题", Path::new("/opt/cmux"));
            assert_eq!(program, PathBuf::from(OSASCRIPT));
            assert_eq!(args[0], "-e");
            assert!(!args[1].contains("/data/launch") && !args[1].contains("/work/"), "脚本源码不得包含动态值");
            assert!(args[2..].contains(&prepared().command));
        }
        let (_, args) = terminal_invocation(Terminal::Ghostty, &prepared(), cwd, "标题", Path::new("/opt/cmux"));
        assert_eq!(args[2..], [cwd.to_str().unwrap().to_string(), prepared().command]);
    }

    #[test]
    fn cmux_focuses_workspace_and_activates_app() {
        let (program, args) = terminal_invocation(Terminal::Cmux, &prepared(), Path::new("/work/x"), "会话标题", Path::new("/opt/cmux"));
        assert_eq!(program, PathBuf::from("/bin/sh"));
        assert_eq!(args[0], "-c");
        assert!(args[1].contains("--focus true") && args[1].contains("-b com.cmuxterm.app"), "{}", args[1]);
        assert!(!args[1].contains("/work/") && !args[1].contains("/data/launch") && !args[1].contains("/opt/cmux"), "脚本源码不得包含动态值");
        assert_eq!(args[2..6], ["/opt/cmux", "/work/x", "/bin/sh /data/launch/0123456789abcdef.sh", "会话标题"].map(String::from));
        assert_eq!(args[6], "/usr/bin/open");
    }

    /// 替身 cmux 记录收到的参数后失败，`&&` 之后切到前台的步骤不会执行。
    #[test]
    fn cmux_passes_tricky_values_as_exact_args() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("args.txt");
        let stub = dir.path().join("cmux");
        // ping 表示 cmux 已在运行；其他命令记录参数后失败。
        std::fs::write(&stub, format!("#!/bin/sh\n[ \"$1\" = ping ] && exit 0\nprintf '%s\\n' \"$@\" > '{}'\nexit 7\n", log.display())).unwrap();
        std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let cwd = Path::new("/work/it's \"quoted\" $HOME");
        let title = "标题 $(echo 注入) `x`";
        let (program, args) = terminal_invocation(Terminal::Cmux, &prepared(), cwd, title, &stub);
        assert!(run_invocation(&program, &args).is_err());
        let got = std::fs::read_to_string(&log).unwrap();
        let expected = ["new-workspace", "--cwd", cwd.to_str().unwrap(), "--command", "/bin/sh /data/launch/0123456789abcdef.sh", "--name", title, "--focus", "true"];
        assert_eq!(got.lines().collect::<Vec<_>>(), expected);
    }

    const FOCUSED_CMUX: &str = r#"{
        "caller": {"window_id":"caller-window","workspace_id":"caller-workspace","surface_id":"caller-surface"},
        "focused": {"surface_type":"terminal","window_id":"focused-window","workspace_id":"focused-workspace","surface_id":"focused-surface"}
    }"#;

    fn idle_cmux_top() -> serde_json::Value {
        serde_json::json!({
            "sample": {"enumeration_complete": true, "process_details": true},
            "windows": [{"workspaces": [{"panes": [{"surfaces": [{
                "id": "focused-surface", "type": "terminal", "tty": "ttys007",
                "foreground_pgids": [42],
                "processes": [{"pid": 42, "pgid": 42, "tpgid": 42, "path": "/bin/sh", "children": []}]
            }]}]}]}]
        })
    }

    fn top_surface(top: &mut serde_json::Value) -> &mut serde_json::Value {
        &mut top["windows"][0]["workspaces"][0]["panes"][0]["surfaces"][0]
    }

    fn cmux_stub(dir: &Path, identity: &str, fail: &str) -> PathBuf {
        let cmux = dir.join("cmux");
        let calls = super::super::sh_quote(dir.join("calls").to_str().unwrap());
        let args = super::super::sh_quote(dir.join("args").to_str().unwrap());
        std::fs::write(dir.join("top.json"), idle_cmux_top().to_string()).unwrap();
        stub(&cmux, &format!(
            "printf '%s\\n' \"$1\" >> {calls}\n\
             if [ \"$1\" = {fail} ]; then echo failed >&2; exit 7; fi\n\
             if [ {fail} = slow-identify ] && [ \"$1\" = identify ]; then exec /bin/sleep 30; fi\n\
             if [ {fail} = slow-top ] && [ \"$1\" = top ]; then exec /bin/sleep 30; fi\n\
             if [ {fail} = clear ] && [ \"$1\" = send-key ] && [ \"$8\" = ctrl+c ]; then exit 7; fi\n\
             if [ {fail} = enter ] && [ \"$1\" = send-key ] && [ \"$8\" = enter ]; then exit 7; fi\n\
             case \"$1\" in\n\
               ping) exit 0 ;;\n\
               identify)\n\
                 [ -z \"${{CMUX_WORKSPACE_ID-}}${{CMUX_SURFACE_ID-}}${{CMUX_TAB_ID-}}\" ] || exit 8\n\
                 printf '%s\\n' {identity}\n\
                 exit 0 ;;\n\
               top)\n\
                 [ -z \"${{CMUX_WORKSPACE_ID-}}${{CMUX_SURFACE_ID-}}${{CMUX_TAB_ID-}}\" ] || exit 8\n\
                 printf '%s\\000' \"$@\" > {top_args}\n\
                 cat {top}\n\
                 exit $? ;;\n\
             esac\n\
             printf '%s\\000' \"$@\" >> {args}\n",
            fail = super::super::sh_quote(fail), identity = super::super::sh_quote(identity),
            top = super::super::sh_quote(dir.join("top.json").to_str().unwrap()),
            top_args = super::super::sh_quote(dir.join("top-args").to_str().unwrap()),
        ));
        stub(&dir.join("open"), &format!("printf 'open\\n' >> {calls}\n"));
        cmux
    }

    #[test]
    fn cmux_reuses_focused_terminal_and_pins_target() {
        let dir = tempfile::tempdir().unwrap();
        let cmux = cmux_stub(dir.path(), FOCUSED_CMUX, "");
        let mut launch = prepared();
        launch.command = format!("/bin/sh '/data/it's \"quoted\" $(touch {}) `bad`.sh'", dir.path().join("injected").display());
        let (program, mut args) = cmux_invocation(&launch, Path::new("/work/x"), "标题", &cmux);
        args[7] = dir.path().join("open").to_string_lossy().into_owned();
        run_invocation(&program, &args).unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("calls")).unwrap(), "identify\ntop\nsend-key\nsend\nsend-key\nopen\n");
        let top_args = std::fs::read(dir.path().join("top-args")).unwrap();
        assert_eq!(top_args, b"top\0--window\0focused-window\0--workspace\0focused-workspace\0--processes\0--id-format\0uuids\0--json\0");
        let sent = std::fs::read(dir.path().join("args")).unwrap();
        let got: Vec<_> = sent.split(|b| *b == 0).filter(|v| !v.is_empty()).map(|v| std::str::from_utf8(v).unwrap()).collect();
        assert_eq!(got, [
            "send-key", "--window", "focused-window", "--workspace", "focused-workspace", "--surface", "focused-surface", "ctrl+c",
            "send", "--window", "focused-window", "--workspace", "focused-workspace", "--surface", "focused-surface", &launch.command,
            "send-key", "--window", "focused-window", "--workspace", "focused-workspace", "--surface", "focused-surface", "enter",
        ]);
        assert!(!dir.path().join("injected").exists());
    }

    #[test]
    fn cmux_creates_workspace_without_usable_focused_terminal() {
        for identity in [
            "{}",
            r#"{"focused":null}"#,
            r#"{"focused":{"surface_type":"browser","window_id":"w","workspace_id":"ws","surface_id":"s"}}"#,
            r#"{"focused":{"surface_type":"terminal","window_id":"w","workspace_id":"ws"}}"#,
            r#"{"focused":{"surface_type":"terminal","window_id":"w","workspace_id":"ws","surface_id":""}}"#,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let cmux = cmux_stub(dir.path(), identity, "");
            let (program, mut args) = cmux_invocation(&prepared(), Path::new("/work/x"), "标题", &cmux);
            args[6] = dir.path().join("open").to_string_lossy().into_owned();
            run_invocation(&program, &args).unwrap();
            assert_eq!(std::fs::read_to_string(dir.path().join("calls")).unwrap(), "identify\nping\nnew-workspace\nopen\n", "{identity}");
        }
    }

    #[test]
    fn cmux_send_failure_does_not_create_workspace_or_activate_app() {
        for (fail, expected) in [
            ("clear", "identify\ntop\nsend-key\n"),
            ("send", "identify\ntop\nsend-key\nsend\n"),
            ("enter", "identify\ntop\nsend-key\nsend\nsend-key\n"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let cmux = cmux_stub(dir.path(), FOCUSED_CMUX, fail);
            let (program, mut args) = cmux_invocation(&prepared(), Path::new("/work/x"), "标题", &cmux);
            args[7] = dir.path().join("open").to_string_lossy().into_owned();
            assert!(run_invocation(&program, &args).is_err());
            assert_eq!(std::fs::read_to_string(dir.path().join("calls")).unwrap(), expected);
        }
    }

    #[test]
    fn cmux_idle_check_uses_foreground_job_and_registered_shell_path() {
        let mut top = idle_cmux_top();
        assert!(cmux_shell_is_idle(&top, "focused-surface", "/bin/sh\n"));
        assert!(!cmux_shell_is_idle(&top, "another-surface", "/bin/sh\n"));
        assert!(!cmux_shell_is_idle(&top, "focused-surface", ""));
        top_surface(&mut top)["processes"][0]["path"] = "/bin/cat".into();
        top_surface(&mut top)["processes"][0]["name"] = "sh".into();
        assert!(!cmux_shell_is_idle(&top, "focused-surface", "/bin/sh\n"));
    }

    #[test]
    fn cmux_idle_check_distinguishes_background_and_foreground_children() {
        let mut top = idle_cmux_top();
        top_surface(&mut top)["processes"][0]["children"] = serde_json::json!([
            {"pid": 43, "pgid": 43, "tpgid": 42, "path": "/bin/cat", "children": []}
        ]);
        assert!(cmux_shell_is_idle(&top, "focused-surface", "/bin/sh\n"));
        top_surface(&mut top)["processes"][0]["children"][0]["pgid"] = 42.into();
        assert!(!cmux_shell_is_idle(&top, "focused-surface", "/bin/sh\n"));
    }

    #[test]
    fn cmux_idle_check_rejects_incomplete_or_unattributed_process_state() {
        let mut top = idle_cmux_top();
        top["sample"]["enumeration_complete"] = false.into();
        assert!(!cmux_shell_is_idle(&top, "focused-surface", "/bin/sh\n"));
        top["sample"]["enumeration_complete"] = true.into();
        top_surface(&mut top)["foreground_pgids"] = serde_json::json!([]);
        assert!(!cmux_shell_is_idle(&top, "focused-surface", "/bin/sh\n"));
        top_surface(&mut top)["foreground_pgids"] = serde_json::json!([99]);
        assert!(!cmux_shell_is_idle(&top, "focused-surface", "/bin/sh\n"));
    }

    #[test]
    fn cmux_idle_check_resolves_registered_shell_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("shell-version");
        let alias = dir.path().join("shell");
        std::fs::write(&binary, "").unwrap();
        std::os::unix::fs::symlink(&binary, &alias).unwrap();
        let mut top = idle_cmux_top();
        top_surface(&mut top)["processes"][0]["path"] = binary.to_string_lossy().into_owned().into();
        assert!(cmux_shell_is_idle(&top, "focused-surface", alias.to_str().unwrap()));
    }

    #[test]
    fn cmux_creates_workspace_when_focused_terminal_is_busy_or_unknown() {
        for state in ["busy", "unavailable", "malformed"] {
            let dir = tempfile::tempdir().unwrap();
            let cmux = cmux_stub(dir.path(), FOCUSED_CMUX, if state == "unavailable" { "top" } else { "" });
            let mut top = idle_cmux_top();
            top_surface(&mut top)["processes"][0]["path"] = "/bin/cat".into();
            std::fs::write(dir.path().join("top.json"), if state == "malformed" { "invalid JSON".into() } else { top.to_string() }).unwrap();
            let (program, mut args) = cmux_invocation(&prepared(), Path::new("/work/x"), "标题", &cmux);
            args[6] = dir.path().join("open").to_string_lossy().into_owned();
            run_invocation(&program, &args).unwrap();
            assert_eq!(std::fs::read_to_string(dir.path().join("calls")).unwrap(), "identify\ntop\nping\nnew-workspace\nopen\n", "{state}");
        }
    }

    #[test]
    fn cmux_focus_probe_errors_fall_back_before_sending() {
        for (identity, fail) in [(FOCUSED_CMUX, "identify"), ("invalid JSON", "")] {
            let dir = tempfile::tempdir().unwrap();
            let cmux = cmux_stub(dir.path(), identity, fail);
            let (program, mut args) = cmux_invocation(&prepared(), Path::new("/work/x"), "标题", &cmux);
            args[6] = dir.path().join("open").to_string_lossy().into_owned();
            run_invocation(&program, &args).unwrap();
            assert_eq!(std::fs::read_to_string(dir.path().join("calls")).unwrap(), "identify\nping\nnew-workspace\nopen\n");
        }
    }

    #[test]
    fn cmux_probe_timeout_falls_back_without_sending() {
        for fail in ["slow-identify", "slow-top"] {
            let dir = tempfile::tempdir().unwrap();
            let cmux = cmux_stub(dir.path(), FOCUSED_CMUX, fail);
            let start = std::time::Instant::now();
            let (program, mut args) = cmux_invocation(&prepared(), Path::new("/work/x"), "标题", &cmux);
            assert!(start.elapsed() < std::time::Duration::from_secs(4));
            args[6] = dir.path().join("open").to_string_lossy().into_owned();
            run_invocation(&program, &args).unwrap();
            let expected = if fail == "slow-top" { "identify\ntop\nping\nnew-workspace\nopen\n" } else { "identify\nping\nnew-workspace\nopen\n" };
            assert_eq!(std::fs::read_to_string(dir.path().join("calls")).unwrap(), expected);
        }
    }

    #[test]
    fn captured_query_output_handles_large_responses_and_timeout() {
        let output = invocation_output(Command::new("/usr/bin/head").args(["-c", "262144", "/dev/zero"]), std::time::Duration::from_secs(3), true).unwrap();
        assert_eq!(output.len(), 262144);
        let start = std::time::Instant::now();
        assert!(invocation_output(Command::new("/bin/sleep").arg("30"), std::time::Duration::from_millis(100), true).is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(3));
    }

    #[test]
    fn output_deadline_covers_handles_inherited_by_descendants() {
        for (stream, capture_stdout) in [("stdout", true), ("stderr", true), ("stderr", false)] {
            let dir = tempfile::tempdir().unwrap();
            let pid_file = dir.path().join("holder.pid");
            let redirect = if stream == "stdout" { "2>/dev/null" } else { ">/dev/null" };
            let script = format!(
                "/bin/sleep 2 {redirect} & holder_pid=$!; printf '%s' \"$holder_pid\" > {}; printf done; printf failure >&2; exit {}",
                super::super::sh_quote(pid_file.to_str().unwrap()), if stream == "stdout" { 0 } else { 7 },
            );
            let start = std::time::Instant::now();
            let result = invocation_output(Command::new("/bin/sh").args(["-c", &script]), std::time::Duration::from_millis(100), capture_stdout);
            let elapsed = start.elapsed();
            let pid: u32 = std::fs::read_to_string(pid_file).unwrap().parse().unwrap();
            let _ = Command::new("/bin/kill").arg(pid.to_string()).output();
            assert!(result.is_err(), "{stream}: expected a timeout");
            assert!(elapsed < std::time::Duration::from_secs(1), "{stream}: {elapsed:?}");
        }
    }

    #[test]
    fn large_stdout_and_stderr_are_drained_before_failure() {
        let script = "/usr/bin/head -c 262144 /dev/zero & /usr/bin/head -c 262144 /dev/zero >&2; wait; exit 7";
        let error = invocation_output(Command::new("/bin/sh").args(["-c", script]), std::time::Duration::from_secs(3), true).unwrap_err().to_string();
        assert!(error.len() >= 262144, "stderr should be drained, got {} bytes", error.len());
    }

    #[test]
    fn successful_command_does_not_wait_for_inherited_stderr() {
        for capture_stdout in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let pid_file = dir.path().join("holder.pid");
            let script = format!(
                "/bin/sleep 5 >/dev/null & holder_pid=$!; printf '%s' \"$holder_pid\" > {}; printf done",
                super::super::sh_quote(pid_file.to_str().unwrap()),
            );
            let start = std::time::Instant::now();
            let result = invocation_output(Command::new("/bin/sh").args(["-c", &script]), std::time::Duration::from_secs(2), capture_stdout);
            let elapsed = start.elapsed();
            let pid: u32 = std::fs::read_to_string(pid_file).unwrap().parse().unwrap();
            let _ = Command::new("/bin/kill").arg(pid.to_string()).output();
            assert_eq!(result.unwrap(), if capture_stdout { b"done".to_vec() } else { Vec::new() });
            assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
        }
    }

    #[test]
    fn large_stderr_is_drained_before_failure() {
        let script = "/usr/bin/head -c 262144 /dev/zero >&2; exit 7";
        let error = run_invocation_with_timeout(Path::new("/bin/sh"), &["-c".into(), script.into()], std::time::Duration::from_secs(3)).unwrap_err().to_string();
        assert!(error.len() >= 262144, "stderr should be drained, got {} bytes", error.len());
    }

    /// 在临时应用目录下建一个应用；`cli` 为 true 时同时放入可执行的 cmux 命令行程序。
    fn fake_app(dir: &Path, name: &str, cli: bool) {
        let bin = dir.join(name).join("Contents/Resources/bin");
        std::fs::create_dir_all(&bin).unwrap();
        if cli {
            let p = bin.join("cmux");
            std::fs::write(&p, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn find_cmux_prefers_path_then_app_bundle() {
        let path_dir = tempfile::tempdir().unwrap();
        let apps = tempfile::tempdir().unwrap();
        let app_dirs = [apps.path().to_path_buf()];
        let err = find_cmux(std::ffi::OsStr::new(""), &app_dirs).unwrap_err();
        assert!(err.to_string().contains("请确认已安装 cmux"), "{err}");
        fake_app(apps.path(), "cmux.app", true);
        assert_eq!(find_cmux(std::ffi::OsStr::new(""), &app_dirs).unwrap(), apps.path().join("cmux.app/Contents/Resources/bin/cmux"));
        let on_path = path_dir.path().join("cmux");
        std::fs::write(&on_path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&on_path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert_eq!(find_cmux(path_dir.path().as_os_str(), &app_dirs).unwrap(), on_path);
    }

    #[test]
    fn terminal_problem_checks_apps() {
        let apps = tempfile::tempdir().unwrap();
        fake_app(apps.path(), "iTerm.app", false);
        let app_dirs = [apps.path().to_path_buf()];
        let empty = std::ffi::OsStr::new("");
        assert_eq!(terminal_problem(Terminal::Terminal, empty, &app_dirs), None);
        assert_eq!(terminal_problem(Terminal::Iterm2, empty, &app_dirs), None);
        assert!(terminal_problem(Terminal::Ghostty, empty, &app_dirs).is_some_and(|e| e.contains("Ghostty")));
        assert!(terminal_problem(Terminal::Cmux, empty, &app_dirs).is_some_and(|e| e.contains("cmux")));
    }

    #[test]
    fn pick_default_prefers_cmux_then_iterm_then_ghostty() {
        let apps = tempfile::tempdir().unwrap();
        let app_dirs = [apps.path().to_path_buf()];
        let empty = std::ffi::OsStr::new("");
        assert_eq!(pick_default_terminal(empty, &app_dirs, true), Terminal::Terminal);
        fake_app(apps.path(), "Ghostty.app", false);
        assert_eq!(pick_default_terminal(empty, &app_dirs, true), Terminal::Ghostty);
        fake_app(apps.path(), "iTerm.app", false);
        assert_eq!(pick_default_terminal(empty, &app_dirs, true), Terminal::Iterm2);
        fake_app(apps.path(), "cmux.app", true);
        assert_eq!(pick_default_terminal(empty, &app_dirs, true), Terminal::Cmux);
    }

    /// 写一个可执行的替身脚本。
    fn stub(path: &Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }

    /// cmux 没在运行时(ping 失败)先在后台打开应用，等 ping 成功再新建工作区，最后切到前台；已在运行时不再打开。
    #[test]
    fn cmux_starts_app_when_not_running() {
        let dir = tempfile::tempdir().unwrap();
        let (log, running) = (dir.path().join("log.txt"), dir.path().join("running"));
        let cmux = dir.path().join("cmux");
        stub(&cmux, &format!(
            "if [ \"$1\" = ping ]; then [ -f '{r}' ]; exit $?; fi\nprintf 'cmux %s\\n' \"$1\" >> '{l}'\n",
            r = running.display(), l = log.display()
        ));
        let open = dir.path().join("open");
        stub(&open, &format!("printf 'open %s\\n' \"$*\" >> '{l}'\ntouch '{r}'\n", l = log.display(), r = running.display()));
        let (program, mut args) = terminal_invocation(Terminal::Cmux, &prepared(), Path::new("/work/x"), "标题", &cmux);
        args[6] = open.to_string_lossy().into_owned();
        run_invocation(&program, &args).unwrap();
        let first = std::fs::read_to_string(&log).unwrap();
        assert_eq!(first.lines().collect::<Vec<_>>(), ["open -g -b com.cmuxterm.app", "cmux new-workspace", "open -b com.cmuxterm.app"]);
        std::fs::remove_file(&log).unwrap();
        run_invocation(&program, &args).unwrap();
        let second = std::fs::read_to_string(&log).unwrap();
        assert_eq!(second.lines().collect::<Vec<_>>(), ["cmux new-workspace", "open -b com.cmuxterm.app"]);
    }

    /// 打开 cmux 应用失败时立即报错，不再等满超时。
    #[test]
    fn cmux_open_failure_fails_fast() {
        let dir = tempfile::tempdir().unwrap();
        let cmux = dir.path().join("cmux");
        stub(&cmux, "echo 'Socket not found' >&2\nexit 1\n");
        let open = dir.path().join("open");
        stub(&open, "exit 1\n");
        let (program, mut args) = terminal_invocation(Terminal::Cmux, &prepared(), Path::new("/work/x"), "标题", &cmux);
        args[6] = open.to_string_lossy().into_owned();
        let start = std::time::Instant::now();
        let err = run_invocation(&program, &args).unwrap_err().to_string();
        assert!(start.elapsed() < std::time::Duration::from_secs(3));
        assert!(err.contains("cmux"), "{err}");
    }

    /// 本服务不是在 cmux 里启动的，cmux 默认不让它连接，首次运行不选 cmux。
    #[test]
    fn pick_default_skips_cmux_outside_cmux() {
        let apps = tempfile::tempdir().unwrap();
        fake_app(apps.path(), "cmux.app", true);
        fake_app(apps.path(), "iTerm.app", false);
        let app_dirs = [apps.path().to_path_buf()];
        let empty = std::ffi::OsStr::new("");
        assert_eq!(pick_default_terminal(empty, &app_dirs, false), Terminal::Iterm2);
        assert_eq!(pick_default_terminal(empty, &app_dirs, true), Terminal::Cmux);
    }

    #[test]
    fn run_invocation_times_out_and_kills() {
        let start = std::time::Instant::now();
        let err = run_invocation_with_timeout(Path::new("/bin/sleep"), &["30".into()], std::time::Duration::from_millis(300)).unwrap_err();
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        assert!(err.to_string().contains("自动化授权"), "{err}");
    }

    #[test]
    fn run_invocation_reports_stderr() {
        let err = run_invocation(Path::new("/bin/sh"), &["-c".into(), "echo 出错了 >&2; exit 3".into()]).unwrap_err();
        assert!(err.to_string().contains("出错了"), "{err}");
        run_invocation(Path::new("/bin/sh"), &["-c".into(), "exit 0".into()]).unwrap();
    }
}
