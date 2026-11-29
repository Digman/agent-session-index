//! 配置文件与数据目录(方案第 15 节)。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::Agent;

/// 恢复会话时使用的终端。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Terminal {
    #[default]
    Terminal,
    Iterm2,
    Ghostty,
    Cmux,
}

/// 网页外观。跟随系统时由浏览器按系统的浅色或深色显示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

/// 界面语言。跟随系统时取 macOS 的首选语言(见 `i18n::system_lang`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    System,
    Zh,
    En,
}

/// 单个 agent 的配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentConfig {
    /// 数据根目录。
    pub home: PathBuf,
    /// CLI 路径或命令名，只能在配置文件中修改。未设置启动命令时用它启动；
    /// Codex 删除会话(`codex archive` 等后台操作)始终用它。
    pub bin: String,
    /// 启动命令，可在网页中修改，只用于在终端中恢复会话与接续，可带固定参数；
    /// 留空时使用 `bin`。旧配置文件没有该字段时视为留空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub launch: String,
}

/// 整个服务的配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub port: u16,
    pub terminal: Terminal,
    /// 服务启动时是否同步一次已导入的 agent，网页可改。
    pub sync_on_start: bool,
    /// 定时同步间隔(分钟)，0 表示关闭定时同步，网页可改。
    pub sync_interval_minutes: u32,
    /// 网页外观，网页可改。
    pub theme: Theme,
    /// 界面语言，网页可改；后端返回给页面的文字、导出与交接文件也按它生成。
    pub language: Language,
    pub agents: BTreeMap<Agent, AgentConfig>,
}

/// 定时同步间隔的上限(分钟)，即一天。
pub const MAX_SYNC_INTERVAL_MINUTES: u32 = 1440;

impl Default for Config {
    fn default() -> Self {
        let agents = Agent::ALL.into_iter().map(|a| (a, default_agent_config(a))).collect();
        Config {
            port: 7788,
            terminal: Terminal::Terminal,
            sync_on_start: true,
            sync_interval_minutes: 10,
            theme: Theme::System,
            language: Language::System,
            agents,
        }
    }
}

/// 各 agent 的默认数据目录与命令名。
fn default_agent_config(agent: Agent) -> AgentConfig {
    let home = home_dir();
    let (dir, bin) = match agent {
        Agent::Claude => (home.join(".claude"), "claude"),
        Agent::Codex => (home.join(".codex"), "codex"),
        Agent::OpenCode => (home.join(".local/share/opencode"), "opencode"),
        Agent::Grok => (home.join(".grok"), "grok"),
        Agent::Gemini => (home.join(".gemini"), "gemini"),
    };
    AgentConfig { home: dir, bin: bin.to_string(), launch: String::new() }
}

impl Config {
    /// 读取配置文件；文件不存在时返回默认值。`home` 中的 `~` 展开为用户主目录，
    /// 缺失的 agent 补默认配置。
    pub fn load(path: &Path) -> Result<Config> {
        let mut cfg = match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str::<Config>(&text)
                .with_context(|| crate::t!("配置文件格式错误：{}", "Invalid config file: {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(e).with_context(|| crate::t!("读取配置文件失败：{}", "Failed to read config file: {}", path.display())),
        };
        for agent in Agent::ALL {
            let entry = cfg.agents.entry(agent).or_insert_with(|| default_agent_config(agent));
            entry.home = expand_tilde(&entry.home);
        }
        Ok(cfg)
    }

    /// 写入配置文件，必要时创建上级目录。
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| crate::t!("创建目录失败：{}", "Failed to create directory: {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).context(crate::i18n::tr("序列化配置失败", "Failed to serialize config"))?;
        std::fs::write(path, text).with_context(|| crate::t!("写入配置文件失败：{}", "Failed to write config file: {}", path.display()))
    }

    /// 取某个 agent 的配置；`load` 与 `default` 保证五家都存在。
    pub fn agent(&self, agent: Agent) -> &AgentConfig {
        &self.agents[&agent]
    }
}

/// 配置文件与数据目录的位置。
#[derive(Debug, Clone, PartialEq)]
pub struct Paths {
    pub config_file: PathBuf,
    pub data_dir: PathBuf,
}

impl Paths {
    /// `AGENT_SESSION_INDEX_HOME` 设置时两者都放在其下，否则使用
    /// `~/.config/agent-session-index/config.toml` 与 `~/.local/share/agent-session-index/`。
    pub fn resolve() -> Paths {
        if let Some(root) = std::env::var_os("AGENT_SESSION_INDEX_HOME") {
            let root = PathBuf::from(root);
            return Paths { config_file: root.join("config.toml"), data_dir: root.join("data") };
        }
        let home = home_dir();
        Paths {
            config_file: home.join(".config/agent-session-index/config.toml"),
            data_dir: home.join(".local/share/agent-session-index"),
        }
    }

    /// 索引库路径。
    pub fn index_db(&self) -> PathBuf {
        self.data_dir.join("index.db")
    }

    /// 回收区目录。
    pub fn trash_dir(&self) -> PathBuf {
        self.data_dir.join("trash")
    }

    /// 启动脚本目录。
    pub fn launch_dir(&self) -> PathBuf {
        self.data_dir.join("launch")
    }

    /// 交接文件目录。
    pub fn handoff_dir(&self) -> PathBuf {
        self.data_dir.join("handoff")
    }
}

/// 用户主目录；取不到时退回当前目录，避免启动失败。
pub fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// 展开以 `~/` 开头或等于 `~` 的路径。
pub fn expand_tilde(path: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => home_dir().join(rest),
        Err(_) => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_when_file_missing() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::load(&dir.path().join("none.toml")).unwrap();
        assert_eq!(cfg.port, 7788);
        assert_eq!(cfg.terminal, Terminal::Terminal);
        assert_eq!(cfg.agents.len(), 5);
        assert_eq!(cfg.agent(Agent::Claude).home, home_dir().join(".claude"));
        assert_eq!(cfg.agent(Agent::OpenCode).home, home_dir().join(".local/share/opencode"));
        assert_eq!(cfg.agent(Agent::Gemini).bin, "gemini");
    }

    #[test]
    fn agent_session_index_home_overrides_paths() {
        // 只在本测试中设置环境变量；其他测试不读取该变量。
        unsafe { std::env::set_var("AGENT_SESSION_INDEX_HOME", "/tmp/as-home") };
        let paths = Paths::resolve();
        unsafe { std::env::remove_var("AGENT_SESSION_INDEX_HOME") };
        assert_eq!(paths.config_file, PathBuf::from("/tmp/as-home/config.toml"));
        assert_eq!(paths.data_dir, PathBuf::from("/tmp/as-home/data"));
    }

    #[test]
    fn save_then_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/config.toml");
        let mut cfg = Config { port: 9000, terminal: Terminal::Cmux, ..Config::default() };
        cfg.agents.get_mut(&Agent::Claude).unwrap().launch = "CC --model 'big model'".into();
        cfg.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("launch =").count(), 1, "未设置的启动命令不写入配置文件：{text}");
        assert_eq!(Config::load(&path).unwrap(), cfg);
    }

    #[test]
    fn sync_settings_default_on_and_old_file_compatible() {
        let cfg = Config::default();
        assert!(cfg.sync_on_start);
        assert_eq!(cfg.sync_interval_minutes, 10);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "terminal = \"cmux\"\n").unwrap();
        let old = Config::load(&path).unwrap();
        assert!(old.sync_on_start, "旧配置文件没有同步设置时按默认开启");
        assert_eq!(old.sync_interval_minutes, 10);
        let changed = Config { sync_on_start: false, sync_interval_minutes: 0, ..old };
        changed.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("sync_on_start = false") && text.contains("sync_interval_minutes = 0"), "{text}");
        assert_eq!(Config::load(&path).unwrap(), changed);
    }

    #[test]
    fn appearance_defaults_follow_system_and_old_file_compatible() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "terminal = \"cmux\"\n").unwrap();
        let old = Config::load(&path).unwrap();
        assert_eq!(old.theme, Theme::System, "旧配置文件没有外观设置时跟随系统");
        assert_eq!(old.language, Language::System);
        let changed = Config { theme: Theme::Dark, language: Language::En, ..old };
        changed.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("theme = \"dark\"") && text.contains("language = \"en\""), "{text}");
        assert_eq!(Config::load(&path).unwrap(), changed);
    }

    #[test]
    fn tilde_is_expanded_and_missing_agents_filled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "terminal = \"iterm2\"\n[agents.claude]\nhome = \"~/alt-claude\"\nbin = \"/opt/claude\"\n").unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.terminal, Terminal::Iterm2);
        assert_eq!(cfg.agent(Agent::Claude).home, home_dir().join("alt-claude"));
        assert_eq!(cfg.agent(Agent::Claude).bin, "/opt/claude");
        assert_eq!(cfg.agent(Agent::Claude).launch, "", "旧配置文件没有 launch 字段时视为未设置");
        assert_eq!(cfg.agent(Agent::Codex).home, home_dir().join(".codex"));
    }
}
