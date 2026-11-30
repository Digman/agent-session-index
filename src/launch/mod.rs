//! 启动脚本与命令构造(方案第 10 节)。终端中只输入 `/bin/sh <脚本路径>`，
//! 所有动态值都写在由 `/bin/sh` 精确解释的一次性脚本里。

pub mod gemini;
pub mod terminal;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

use crate::config::{AgentConfig, expand_tilde};

/// 一次启动所需的全部信息。
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchPlan {
    pub cwd: PathBuf,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub title: String,
    /// 启动前复制到剪贴板的文字(接续到不能带初始提问的 agent 时放交接提示)。
    pub clipboard: Option<String>,
}

/// 已生成的启动脚本及终端中要输入的命令。
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedLaunch {
    pub script: PathBuf,
    /// 固定为 `/bin/sh <脚本路径>`。
    pub command: String,
}

/// POSIX 单引号转义：整体用单引号包住，内部的 `'` 写作 `'\''`。
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// 解析 CLI 的绝对路径：绝对路径须存在，命令名在 `path_env` 中查找可执行文件。
/// 找不到时报错“找不到 <label> 的命令行程序”。
pub fn resolve_bin(bin: &str, path_env: &OsStr, label: &str) -> Result<PathBuf> {
    let candidate = Path::new(bin);
    if candidate.is_absolute() {
        if is_executable(candidate) {
            return Ok(candidate.to_path_buf());
        }
    } else if !bin.contains('/')
        && let Some(found) = std::env::split_paths(path_env).map(|d| d.join(bin)).find(|p| is_executable(p))
    {
        return Ok(found);
    }
    Err(anyhow!(crate::t!("找不到 {} 的命令行程序：{}", "Cannot find the command-line program for {}: {}", label, bin)))
}

/// 解析 agent 的启动命令，返回程序的绝对路径与固定参数(排在会话参数之前)。
///
/// `launch` 非空时按 shell 规则拆词(支持单双引号与反斜杠，但不经过任何 shell 执行)，
/// 首词为程序(开头的 `~` 展开为主目录)，其余为固定参数；为空时使用 `bin`，不拆词。
/// 引号不成对或找不到程序时报错。
pub fn resolve_launch(cfg: &AgentConfig, path_env: &OsStr, label: &str) -> Result<(PathBuf, Vec<String>)> {
    if cfg.launch.trim().is_empty() {
        return Ok((resolve_bin(&cfg.bin, path_env, label)?, Vec::new()));
    }
    let mut words = shlex::split(&cfg.launch)
        .filter(|w| !w.is_empty())
        .ok_or_else(|| anyhow!(crate::t!("{} 的启动命令格式错误，请检查引号是否成对", "The launch command for {} is malformed; check that quotes are paired", label)))?;
    let program = expand_tilde(Path::new(&words.remove(0)));
    Ok((resolve_bin(&program.to_string_lossy(), path_env, label)?, words))
}

/// 是否为当前用户可执行的普通文件。
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// 路径是否只含 `A-Z a-z 0-9 . _ / -`，在 fish、zsh、bash 中无需引号且解释一致。
pub fn is_safe_outer_path(p: &Path) -> bool {
    p.to_str().is_some_and(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-')))
}

/// 在 `launch_dir` 下生成一次性启动脚本(权限 0700，文件名为 16 位随机十六进制)；`clipboard` 有值时
/// 在启动程序前用 pbcopy 把它复制到剪贴板。
pub fn write_launch_script(launch_dir: &Path, cwd: &Path, program: &Path, args: &[String], clipboard: Option<&str>) -> Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(launch_dir)
        .with_context(|| crate::t!("创建启动脚本目录失败：{}", "Failed to create the launch script directory: {}", launch_dir.display()))?;
    let mut body = String::from("#!/bin/sh\nrm -- \"$0\" || exit 1\n");
    body.push_str(&format!("cd -- {} || exit 1\n", sh_quote(&cwd.to_string_lossy())));
    if let Some(text) = clipboard {
        body.push_str(&format!("printf '%s' {} | /usr/bin/pbcopy\n", sh_quote(text)));
    }
    body.push_str(&format!("exec {}", sh_quote(&program.to_string_lossy())));
    for a in args {
        body.push(' ');
        body.push_str(&sh_quote(a));
    }
    body.push('\n');
    let path = launch_dir.join(format!("{:016x}.sh", rand::random::<u64>()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&path)
        .with_context(|| crate::t!("创建启动脚本失败：{}", "Failed to create the launch script: {}", path.display()))?;
    file.write_all(body.as_bytes())?;
    Ok(path)
}

/// 删除修改时间早于 `older_than` 的启动脚本。
pub fn cleanup_old_scripts(launch_dir: &Path, older_than: Duration) {
    let Ok(entries) = std::fs::read_dir(launch_dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age >= older_than);
        if old && path.extension().and_then(|e| e.to_str()) == Some("sh") {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 校验工作目录与外层命令路径后生成启动脚本。
pub fn prepare(plan: &LaunchPlan, launch_dir: &Path) -> Result<PreparedLaunch> {
    if !plan.cwd.is_dir() {
        bail!("{}", crate::t!("工作目录已不存在：{}", "Working directory no longer exists: {}", plan.cwd.display()));
    }
    if !launch_dir.is_absolute() || !is_safe_outer_path(launch_dir) {
        bail!(
            "{}",
            crate::t!(
                "数据目录路径包含特殊字符，无法生成启动命令：{}(可用 AGENT_SESSION_INDEX_HOME 换到普通路径)",
                "The data directory path contains special characters, so a launch command cannot be generated: {} (use AGENT_SESSION_INDEX_HOME to move it to a plain path)",
                launch_dir.display()
            )
        );
    }
    let script = write_launch_script(launch_dir, &plan.cwd, &plan.program, &plan.args, plan.clipboard.as_deref())?;
    Ok(PreparedLaunch { command: format!("/bin/sh {}", script.display()), script })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// 替身程序：把物理工作目录与每个参数逐行写入 `$OUT`。
    fn stub_program(dir: &Path) -> PathBuf {
        let path = dir.join("stub.sh");
        std::fs::write(&path, "#!/bin/sh\npwd -P > \"$OUT\"\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$OUT\"; done\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn tricky_args() -> Vec<String> {
        ["--resume", "id with space", "it's", "back\\slash", "中文参数", "$HOME;rm -rf x", "`date`"].map(String::from).to_vec()
    }

    #[test]
    fn sh_quote_cases() {
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        assert_eq!(sh_quote(""), "''");
    }

    #[test]
    fn script_runs_stub_with_exact_cwd_and_args() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("dir with 'quote' 空格");
        std::fs::create_dir(&cwd).unwrap();
        let launch = dir.path().join("launch");
        let script = write_launch_script(&launch, &cwd, &stub_program(dir.path()), &tricky_args(), None).unwrap();
        let out = dir.path().join("out.txt");
        let status = std::process::Command::new("/bin/sh").arg(&script).env("OUT", &out).status().unwrap();
        assert!(status.success());
        let lines: Vec<String> = std::fs::read_to_string(&out).unwrap().lines().map(String::from).collect();
        assert_eq!(PathBuf::from(&lines[0]), cwd.canonicalize().unwrap());
        assert_eq!(lines[1..].to_vec(), tricky_args());
        assert!(!script.exists(), "脚本执行后应已删除");
    }

    #[test]
    fn script_exits_when_self_delete_fails() {
        let dir = tempfile::tempdir().unwrap();
        let launch = dir.path().join("launch");
        let script = write_launch_script(&launch, dir.path(), &stub_program(dir.path()), &[], None).unwrap();
        std::fs::set_permissions(&launch, std::fs::Permissions::from_mode(0o500)).unwrap();
        let out = dir.path().join("out.txt");
        let status = std::process::Command::new("/bin/sh").arg(&script).env("OUT", &out).status().unwrap();
        std::fs::set_permissions(&launch, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!status.success());
        assert!(!out.exists(), "自删失败时不得启动程序");
    }

    #[test]
    fn script_passes_sh_n_and_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_launch_script(&dir.path().join("l"), dir.path(), Path::new("/bin/echo"), &tricky_args(), None).unwrap();
        assert!(std::process::Command::new("/bin/sh").arg("-n").arg(&script).status().unwrap().success());
        assert_eq!(std::fs::metadata(&script).unwrap().permissions().mode() & 0o777, 0o700);
        let name = script.file_name().unwrap().to_str().unwrap();
        assert!(name.len() == 19 && name.ends_with(".sh"), "{name}");
    }

    #[test]
    fn script_copies_clipboard_text_before_exec() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_launch_script(dir.path(), dir.path(), Path::new("/bin/echo"), &[], Some("交接 'x'")).unwrap();
        let body = std::fs::read_to_string(&script).unwrap();
        assert!(body.ends_with("printf '%s' '交接 '\\''x'\\''' | /usr/bin/pbcopy\nexec '/bin/echo'\n"), "{body}");
    }

    #[test]
    fn prepare_builds_plain_command() {
        let dir = tempfile::tempdir().unwrap();
        let launch = dir.path().canonicalize().unwrap().join("launch");
        let plan = LaunchPlan { cwd: dir.path().to_path_buf(), program: "/bin/echo".into(), args: vec![], title: "t".into(), clipboard: None };
        let p = prepare(&plan, &launch).unwrap();
        assert_eq!(p.command, format!("/bin/sh {}", p.script.display()));
    }

    #[test]
    fn unsafe_outer_path_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let launch = dir.path().join("带 空格");
        let plan = LaunchPlan { cwd: dir.path().to_path_buf(), program: "/bin/echo".into(), args: vec![], title: "t".into(), clipboard: None };
        let err = prepare(&plan, &launch).unwrap_err().to_string();
        assert!(err.contains("数据目录路径包含特殊字符"), "{err}");
        assert!(is_safe_outer_path(Path::new("/Users/a/.local/share/agent-session-index/launch/0a1b.sh")));
        assert!(!is_safe_outer_path(Path::new("/tmp/a\\b")));
    }

    #[test]
    fn missing_cwd_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let plan = LaunchPlan { cwd: dir.path().join("gone"), program: "/bin/echo".into(), args: vec![], title: "t".into(), clipboard: None };
        let err = prepare(&plan, &dir.path().join("l")).unwrap_err().to_string();
        assert!(err.starts_with("工作目录已不存在："), "{err}");
    }

    #[test]
    fn resolve_bin_from_path() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("fakeagent");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.path().join("notexec"), "").unwrap();
        let path_env = std::env::join_paths(["/nonexistent", dir.path().to_str().unwrap()]).unwrap();
        assert_eq!(resolve_bin("fakeagent", &path_env, "Claude Code").unwrap(), bin);
        assert_eq!(resolve_bin(bin.to_str().unwrap(), &path_env, "Claude Code").unwrap(), bin);
        let err = resolve_bin("notexec", &path_env, "Claude Code").unwrap_err().to_string();
        assert_eq!(err, "找不到 Claude Code 的命令行程序：notexec");
    }

    /// 在临时目录放一个可执行替身，返回 (目录, 替身路径, 只含该目录的 PATH)。
    fn fake_path() -> (tempfile::TempDir, PathBuf, std::ffi::OsString) {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("fakeagent");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path_env = std::env::join_paths([dir.path()]).unwrap();
        (dir, bin, path_env)
    }

    fn agent_cfg(bin: &str, launch: &str) -> AgentConfig {
        AgentConfig { home: PathBuf::from("/h"), bin: bin.into(), launch: launch.into() }
    }

    #[test]
    fn launch_falls_back_to_bin_when_unset() {
        let (_dir, bin, path_env) = fake_path();
        for launch in ["", "  "] {
            let (program, args) = resolve_launch(&agent_cfg("fakeagent", launch), &path_env, "Claude Code").unwrap();
            assert_eq!(program, bin);
            assert!(args.is_empty());
        }
    }

    #[test]
    fn launch_command_split_into_program_and_fixed_args() {
        let (_dir, bin, path_env) = fake_path();
        let cfg = agent_cfg("/usr/bin/false", "fakeagent --model 'big model' \"x;y\"");
        let (program, args) = resolve_launch(&cfg, &path_env, "Claude Code").unwrap();
        assert_eq!(program, bin);
        assert_eq!(args, ["--model", "big model", "x;y"]);
    }

    #[test]
    fn launch_command_errors() {
        let (_dir, _bin, path_env) = fake_path();
        let err = resolve_launch(&agent_cfg("fakeagent", "fakeagent 'oops"), &path_env, "Claude Code").unwrap_err().to_string();
        assert_eq!(err, "Claude Code 的启动命令格式错误，请检查引号是否成对");
        let err = resolve_launch(&agent_cfg("fakeagent", "nosuch --x"), &path_env, "Claude Code").unwrap_err().to_string();
        assert_eq!(err, "找不到 Claude Code 的命令行程序：nosuch");
        let err = resolve_launch(&agent_cfg("fakeagent", "~/as-nosuch-dir/cc"), &path_env, "Claude Code").unwrap_err().to_string();
        let expanded = crate::config::home_dir().join("as-nosuch-dir/cc");
        assert_eq!(err, format!("找不到 Claude Code 的命令行程序：{}", expanded.display()), "程序路径中的 ~ 展开为主目录");
    }

    #[test]
    fn cleanup_removes_only_old_scripts() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_launch_script(dir.path(), dir.path(), Path::new("/bin/echo"), &[], None).unwrap();
        cleanup_old_scripts(dir.path(), Duration::from_secs(3600));
        assert!(script.exists());
        cleanup_old_scripts(dir.path(), Duration::ZERO);
        assert!(!script.exists());
    }
}
