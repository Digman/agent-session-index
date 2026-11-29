//! 四种终端启动器(方案 10.2)。启动后都要把终端切到前台。动态值只通过 `osascript` 的 argv
//! 或 `/bin/sh -c` 的位置参数传递，不拼进脚本源码。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::PreparedLaunch;
use crate::config::Terminal;

const OSASCRIPT: &str = "/usr/bin/osascript";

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
/// `--focus` 只在 cmux 内切换工作区，不会激活 App，所以还要 `open -b`。
/// 经 `/bin/sh -c` 执行，动态值作为位置参数传入。argv：cmux 路径、工作目录、命令、标题。
const CMUX_SCRIPT: &str =
    r#""$0" new-workspace --cwd "$1" --command "$2" --name "$3" --focus true && exec /usr/bin/open -b com.cmuxterm.app"#;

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
            vec!["-c".to_string(), CMUX_SCRIPT.to_string(), cmux_bin.to_string_lossy().into_owned(), cwd, cmd, title.to_string()],
        ),
    }
}

/// 等待终端响应的上限；首次控制某个 App 时 macOS 可能弹出自动化授权并阻塞 osascript。
pub const TERMINAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// 带超时执行启动程序，超时后结束子进程并返回说明。
pub fn run_invocation_with_timeout(program: &Path, args: &[String], timeout: std::time::Duration) -> Result<()> {
    use std::io::Read;
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| crate::t!("启动终端失败：无法执行 {}", "Failed to start the terminal: cannot run {}", program.display()))?;
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "{}",
                crate::t!(
                    "终端在 {} 秒内没有响应，可能正在等待 macOS 的自动化授权。请在系统弹窗中允许后重试，或使用复制的命令",
                    "The terminal did not respond within {} seconds; it may be waiting for macOS automation permission. Allow it in the system prompt and try again, or use the copied command",
                    timeout.as_secs().max(1)
                )
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    if !status.success() {
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        bail!("{}", crate::t!("启动终端失败：{}", "Failed to start the terminal: {}", stderr.trim()));
    }
    Ok(())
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
        assert!(args[1].contains("--focus true") && args[1].contains("open -b com.cmuxterm.app"), "{}", args[1]);
        assert!(!args[1].contains("/work/") && !args[1].contains("/data/launch") && !args[1].contains("/opt/cmux"), "脚本源码不得包含动态值");
        assert_eq!(args[2..], ["/opt/cmux", "/work/x", "/bin/sh /data/launch/0123456789abcdef.sh", "会话标题"].map(String::from));
    }

    /// 替身 cmux 记录收到的参数后失败，`&&` 之后切到前台的步骤不会执行。
    #[test]
    fn cmux_passes_tricky_values_as_exact_args() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("args.txt");
        let stub = dir.path().join("cmux");
        std::fs::write(&stub, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 7\n", log.display())).unwrap();
        std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let cwd = Path::new("/work/it's \"quoted\" $HOME");
        let title = "标题 $(echo 注入) `x`";
        let (program, args) = terminal_invocation(Terminal::Cmux, &prepared(), cwd, title, &stub);
        assert!(run_invocation(&program, &args).is_err());
        let got = std::fs::read_to_string(&log).unwrap();
        let expected = ["new-workspace", "--cwd", cwd.to_str().unwrap(), "--command", "/bin/sh /data/launch/0123456789abcdef.sh", "--name", title, "--focus", "true"];
        assert_eq!(got.lines().collect::<Vec<_>>(), expected);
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
