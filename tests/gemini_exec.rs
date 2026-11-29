//! `gemini-exec` 端到端测试：用替身 Gemini 验证执行时复核清理开关与环境绑定。

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use agent_session_index::launch::gemini::{GeminiEnv, gemini_launch_plan};
use agent_session_index::launch::prepare;

const SELF_EXE: &str = env!("CARGO_BIN_EXE_agent-session-index");

struct Setup {
    _dir: tempfile::TempDir,
    root: PathBuf,
    env: GeminiEnv,
    stub: PathBuf,
    out: PathBuf,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let env = GeminiEnv {
        cli_home: root.join("home"),
        system_settings: root.join("sys/settings.json"),
        system_defaults: root.join("sys/system-defaults.json"),
    };
    let stub = root.join("fake-gemini");
    std::fs::write(
        &stub,
        "#!/bin/sh\n{ pwd -P; echo \"$GEMINI_CLI_HOME\"; echo \"$GEMINI_CLI_SYSTEM_SETTINGS_PATH\"; echo \"$GEMINI_CLI_SYSTEM_DEFAULTS_PATH\"; for a in \"$@\"; do echo \"$a\"; done; } > \"$OUT\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = root.join("out.txt");
    Setup { _dir: dir, root, env, stub, out }
}

fn set_retention(env: &GeminiEnv, enabled: bool) {
    let path = env.user_settings();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("{{\"general\":{{\"sessionRetention\":{{\"enabled\":{enabled}}}}}}}")).unwrap();
}

fn issue_script(s: &Setup) -> PathBuf {
    let ws = s.root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let plan = gemini_launch_plan(&s.env, Path::new(SELF_EXE), &s.stub, &ws, &["--resume".into(), "uuid-1".into()], "t");
    prepare(&plan, &s.root.join("launch")).unwrap().script
}

#[test]
fn exec_blocks_after_config_flips() {
    let s = setup();
    set_retention(&s.env, false);
    let script = issue_script(&s);
    set_retention(&s.env, true);
    let status = Command::new("/bin/sh").arg(&script).env("OUT", &s.out).status().unwrap();
    assert_eq!(status.code(), Some(3));
    assert!(!s.out.exists(), "清理开启时替身 Gemini 不得被调用");
    assert!(!script.exists(), "脚本应已自删");
}

#[test]
fn exec_env_matches_checked_values_even_if_terminal_env_differs() {
    let s = setup();
    set_retention(&s.env, false);
    let script = issue_script(&s);
    let status = Command::new("/bin/sh")
        .arg(&script)
        .env("OUT", &s.out)
        .env("GEMINI_CLI_HOME", "/wrong/home")
        .env("GEMINI_CLI_SYSTEM_SETTINGS_PATH", "relative/wrong.json")
        .current_dir("/")
        .status()
        .unwrap();
    assert!(status.success());
    let lines: Vec<String> = std::fs::read_to_string(&s.out).unwrap().lines().map(String::from).collect();
    assert_eq!(
        lines,
        vec![
            s.root.join("ws").to_string_lossy().into_owned(),
            s.env.cli_home.to_string_lossy().into_owned(),
            s.env.system_settings.to_string_lossy().into_owned(),
            s.env.system_defaults.to_string_lossy().into_owned(),
            "--resume".into(),
            "uuid-1".into(),
        ]
    );
}
