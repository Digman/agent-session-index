//! Gemini 启动前的清理检查与 `gemini-exec` 内部子命令(方案 10.4)。
//!
//! Gemini CLI 启动时会按保留期删除项目中的旧会话与工具输出，本工具只在能确认
//! 实际启动的 Gemini 已关闭清理时放行；服务端生成脚本前与 `gemini-exec` 执行前各检查一次。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use super::LaunchPlan;

/// macOS 上 Gemini 系统覆盖配置的默认路径。
pub const DEFAULT_SYSTEM_SETTINGS: &str = "/Library/Application Support/GeminiCli/settings.json";

/// 检查与执行共用的 Gemini 环境：主目录与两份系统配置路径，均为绝对路径。
#[derive(Debug, Clone, PartialEq)]
pub struct GeminiEnv {
    /// `GEMINI_CLI_HOME`，即 `.gemini` 的上级目录。
    pub cli_home: PathBuf,
    pub system_settings: PathBuf,
    pub system_defaults: PathBuf,
}

/// 检查未通过的原因。
#[derive(Debug, Clone, PartialEq)]
pub struct RetentionBlock {
    pub reason: String,
    pub user_settings: PathBuf,
}

impl RetentionBlock {
    /// 面向用户的完整说明(方案 10.4 第 4 条)。
    pub fn message(&self) -> String {
        crate::t!(
            "Gemini 启动时会按保留期自动清理该项目的历史会话与工具输出，可能删除原始数据，已阻止启动。原因：{}。\
             如需使用，请在 {} 中设置 \"general\": {{ \"sessionRetention\": {{ \"enabled\": false }} }} 关闭自动清理。",
            "Gemini cleans up this project's past sessions and tool outputs by its retention period when it starts, which may delete \
             original data, so the launch was blocked. Reason: {}. To use it, set \"general\": {{ \"sessionRetention\": {{ \"enabled\": false }} }} \
             in {} to turn off automatic cleanup.",
            self.reason,
            self.user_settings.display()
        )
    }
}

impl GeminiEnv {
    /// 由配置的 Gemini 主目录与本进程的环境变量构造；相对路径按 `base` 规范化。
    pub fn from_process(gemini_home: &Path, base: &Path) -> Result<GeminiEnv> {
        GeminiEnv::from_values(
            gemini_home,
            std::env::var_os("GEMINI_CLI_SYSTEM_SETTINGS_PATH"),
            std::env::var_os("GEMINI_CLI_SYSTEM_DEFAULTS_PATH"),
            base,
        )
    }

    /// `gemini_home` 的目录名必须是 `.gemini`；系统默认路径未设置时取系统覆盖路径同级的
    /// `system-defaults.json`。
    pub fn from_values(gemini_home: &Path, settings: Option<OsString>, defaults: Option<OsString>, base: &Path) -> Result<GeminiEnv> {
        if gemini_home.file_name().and_then(|n| n.to_str()) != Some(".gemini") {
            bail!(
                "{}",
                crate::t!(
                    "Gemini 主目录必须以 .gemini 结尾(当前为 {})，一期不支持其恢复与交接",
                    "The Gemini home directory must end with .gemini (currently {}); resuming and handing off are not supported otherwise",
                    gemini_home.display()
                )
            );
        }
        let Some(cli_home) = gemini_home.parent() else {
            bail!("{}", crate::t!("Gemini 主目录无效：{}", "Invalid Gemini home directory: {}", gemini_home.display()))
        };
        let absolute = |p: PathBuf| if p.is_absolute() { p } else { base.join(p) };
        let system_settings =
            absolute(settings.filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(DEFAULT_SYSTEM_SETTINGS)));
        let system_defaults = match defaults.filter(|s| !s.is_empty()) {
            Some(d) => absolute(PathBuf::from(d)),
            None => system_settings.with_file_name("system-defaults.json"),
        };
        Ok(GeminiEnv { cli_home: absolute(cli_home.to_path_buf()), system_settings, system_defaults })
    }

    /// 用户层配置文件路径。
    pub fn user_settings(&self) -> PathBuf {
        self.cli_home.join(".gemini/settings.json")
    }
}

/// 判定实际启动的 Gemini 是否已关闭清理；`workspace` 为启动时的工作目录。
pub fn retention_disabled(env: &GeminiEnv, workspace: &Path) -> Result<(), RetentionBlock> {
    let block = |reason: String| RetentionBlock { reason, user_settings: env.user_settings() };
    let system = read_layer(&env.system_settings).map_err(block)?;
    let workspace_layer = read_layer(&workspace.join(".gemini/settings.json")).map_err(block)?;
    let user = read_layer(&env.user_settings()).map_err(block)?;
    let defaults = read_layer(&env.system_defaults).map_err(block)?;
    if system == Some(true) {
        return Err(block(crate::t!("系统配置 {} 开启了清理", "the system settings {} enable cleanup", env.system_settings.display())));
    }
    if workspace_layer == Some(true) {
        return Err(block(crate::i18n::tr("工作区配置 .gemini/settings.json 开启了清理", "the workspace settings .gemini/settings.json enable cleanup").to_string()));
    }
    match system.or(user).or(defaults) {
        Some(false) => Ok(()),
        Some(true) => Err(block(crate::i18n::tr("用户配置开启了清理", "the user settings enable cleanup").to_string())),
        None => Err(block(
            crate::i18n::tr(
                "未设置 general.sessionRetention.enabled，Gemini 默认开启清理",
                "general.sessionRetention.enabled is not set, and Gemini enables cleanup by default",
            )
            .to_string(),
        )),
    }
}

/// 读取一层配置中的 `general.sessionRetention.enabled`：文件不存在或未设置返回 None；
/// 读取失败、不是严格 JSON 对象、值不是布尔值时返回原因。
fn read_layer(path: &Path) -> Result<Option<bool>, String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(crate::t!("读取配置失败 {}：{}", "Failed to read settings {}: {}", path.display(), e)),
    };
    let doc: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| crate::t!("配置文件无法解析(本工具只接受不含注释的 JSON)：{}", "Cannot parse the settings file (only JSON without comments is supported): {}", path.display()))?;
    if !doc.is_object() {
        return Err(crate::t!("配置文件无法解析：{}", "Cannot parse the settings file: {}", path.display()));
    }
    match &doc["general"]["sessionRetention"]["enabled"] {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Bool(b) => Ok(Some(*b)),
        _ => Err(crate::t!("{} 中 general.sessionRetention.enabled 不是布尔值", "general.sessionRetention.enabled in {} is not a boolean", path.display())),
    }
}

/// 构造经 `gemini-exec` 复核后再启动 Gemini 的启动计划。
pub fn gemini_launch_plan(env: &GeminiEnv, self_exe: &Path, gemini_bin: &Path, cwd: &Path, gemini_args: &[String], title: &str) -> LaunchPlan {
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let mut args = vec![
        "gemini-exec".to_string(),
        "--home".to_string(),
        s(&env.cli_home),
        "--system-settings".to_string(),
        s(&env.system_settings),
        "--system-defaults".to_string(),
        s(&env.system_defaults),
        "--cwd".to_string(),
        s(cwd),
        "--".to_string(),
        s(gemini_bin),
    ];
    args.extend(gemini_args.iter().cloned());
    LaunchPlan { cwd: cwd.to_path_buf(), program: self_exe.to_path_buf(), args, title: title.to_string(), clipboard: None }
}

/// `gemini-exec` 子命令的参数。
#[derive(Debug, Clone, clap::Args)]
pub struct GeminiExecArgs {
    /// `GEMINI_CLI_HOME`。
    #[arg(long)]
    pub home: PathBuf,
    #[arg(long)]
    pub system_settings: PathBuf,
    #[arg(long)]
    pub system_defaults: PathBuf,
    #[arg(long)]
    pub cwd: PathBuf,
    /// Gemini 程序及其参数。
    #[arg(last = true, required = true)]
    pub command: Vec<String>,
}

/// `gemini-exec` 入口：复核通过后设置环境变量并以 Gemini 替换当前进程；
/// 未通过时输出原因并以状态 3 退出。
pub fn gemini_exec_main(args: GeminiExecArgs) -> ! {
    use std::os::unix::process::CommandExt;
    // 这是终端里单独运行的进程，输出语言按配置文件中的界面语言；读不到配置时用默认值。
    if let Ok(config) = crate::config::Config::load(&crate::config::Paths::resolve().config_file) {
        crate::i18n::set_lang(config.language.resolve());
    }
    let env = GeminiEnv { cli_home: args.home, system_settings: args.system_settings, system_defaults: args.system_defaults };
    if let Err(block) = retention_disabled(&env, &args.cwd) {
        eprintln!("{}", block.message());
        std::process::exit(3);
    }
    let (program, rest) = args.command.split_first().expect("clap 保证至少有一个参数");
    let err = std::process::Command::new(program)
        .args(rest)
        .current_dir(&args.cwd)
        .env("GEMINI_CLI_HOME", &env.cli_home)
        .env("GEMINI_CLI_SYSTEM_SETTINGS_PATH", &env.system_settings)
        .env("GEMINI_CLI_SYSTEM_DEFAULTS_PATH", &env.system_defaults)
        .exec();
    eprintln!("{}", crate::t!("启动 Gemini 失败：{}", "Failed to start Gemini: {}", err));
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Layers {
        dir: tempfile::TempDir,
        env: GeminiEnv,
        workspace: PathBuf,
    }

    fn layers() -> Layers {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let env = GeminiEnv {
            cli_home: root.join("home"),
            system_settings: root.join("sys/settings.json"),
            system_defaults: root.join("sys/system-defaults.json"),
        };
        let workspace = root.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        Layers { dir, env, workspace }
    }

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn enabled(v: serde_json::Value) -> String {
        json!({"general":{"sessionRetention":{"enabled": v}}}).to_string()
    }

    impl Layers {
        fn user(&self, body: &str) {
            write(&self.env.user_settings(), body);
        }
        fn system(&self, body: &str) {
            write(&self.env.system_settings, body);
        }
        fn defaults(&self, body: &str) {
            write(&self.env.system_defaults, body);
        }
        fn workspace(&self, body: &str) {
            write(&self.workspace.join(".gemini/settings.json"), body);
        }
        fn check(&self) -> Result<(), RetentionBlock> {
            retention_disabled(&self.env, &self.workspace)
        }
    }

    #[test]
    fn blocked_when_nothing_set() {
        let l = layers();
        assert!(l.check().is_err());
        l.user("{\"general\":{}}");
        assert!(l.check().is_err());
    }

    #[test]
    fn allowed_when_user_false() {
        let l = layers();
        l.user(&enabled(json!(false)));
        assert!(l.check().is_ok());
    }

    #[test]
    fn system_override_wins() {
        let l = layers();
        l.user(&enabled(json!(false)));
        l.system(&enabled(json!(true)));
        assert!(l.check().is_err());
        let l = layers();
        l.user(&enabled(json!(true)));
        l.system(&enabled(json!(false)));
        assert!(l.check().is_ok());
    }

    #[test]
    fn workspace_true_blocks_and_false_alone_not_enough() {
        let l = layers();
        l.user(&enabled(json!(false)));
        l.workspace(&enabled(json!(true)));
        assert!(l.check().is_err());
        let l = layers();
        l.workspace(&enabled(json!(false)));
        assert!(l.check().is_err());
    }

    #[test]
    fn user_true_overrides_system_default_false() {
        let l = layers();
        l.defaults(&enabled(json!(false)));
        assert!(l.check().is_ok());
        l.user(&enabled(json!(true)));
        assert!(l.check().is_err());
    }

    #[test]
    fn blocked_on_comment_bad_json_or_string_value() {
        let l = layers();
        l.user(&format!("// 注释\n{}", enabled(json!(false))));
        assert!(l.check().unwrap_err().reason.contains("无法解析"));
        let l = layers();
        l.user("{not json");
        assert!(l.check().is_err());
        let l = layers();
        l.user(&enabled(json!("false")));
        assert!(l.check().is_err());
        let l = layers();
        l.user(&enabled(json!(false)));
        l.defaults("[1, 2]");
        assert!(l.check().is_err(), "存在但不是对象的配置文件视为无法确认");
    }

    #[test]
    fn message_mentions_settings_path() {
        let l = layers();
        let msg = l.check().unwrap_err().message();
        assert!(msg.starts_with("Gemini 启动时会按保留期自动清理该项目的历史会话与工具输出，可能删除原始数据，已阻止启动。"), "{msg}");
        assert!(msg.contains(l.env.user_settings().to_str().unwrap()));
        assert!(msg.contains("\"enabled\": false"));
        drop(l.dir);
    }

    #[test]
    fn relative_env_paths_normalized_and_defaults_derived() {
        let base = Path::new("/srv/base");
        let env = GeminiEnv::from_values(Path::new("/Users/a/.gemini"), Some("rel/settings.json".into()), None, base).unwrap();
        assert_eq!(env.cli_home, PathBuf::from("/Users/a"));
        assert_eq!(env.system_settings, PathBuf::from("/srv/base/rel/settings.json"));
        assert_eq!(env.system_defaults, PathBuf::from("/srv/base/rel/system-defaults.json"));
        let env = GeminiEnv::from_values(Path::new("/Users/a/.gemini"), None, Some("/x/d.json".into()), base).unwrap();
        assert_eq!(env.system_settings, PathBuf::from(DEFAULT_SYSTEM_SETTINGS));
        assert_eq!(env.system_defaults, PathBuf::from("/x/d.json"));
    }

    #[test]
    fn home_must_be_dot_gemini() {
        let err = GeminiEnv::from_values(Path::new("/Users/a/gemini-data"), None, None, Path::new("/")).unwrap_err();
        assert!(err.to_string().contains(".gemini"), "{err}");
    }

    #[test]
    fn launch_plan_routes_through_gemini_exec() {
        let env = GeminiEnv { cli_home: "/h".into(), system_settings: "/s.json".into(), system_defaults: "/d.json".into() };
        let plan = gemini_launch_plan(&env, Path::new("/bin/agent-session-index"), Path::new("/bin/gemini"), Path::new("/w"), &["--resume".into(), "u1".into()], "标题");
        assert_eq!(plan.program, PathBuf::from("/bin/agent-session-index"));
        assert_eq!(plan.cwd, PathBuf::from("/w"));
        assert_eq!(
            plan.args,
            ["gemini-exec", "--home", "/h", "--system-settings", "/s.json", "--system-defaults", "/d.json", "--cwd", "/w", "--", "/bin/gemini", "--resume", "u1"]
                .map(String::from)
        );
    }
}
