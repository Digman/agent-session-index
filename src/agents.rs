//! agent 登记表：每个 agent 的标识、名称、默认位置、能否删除、fork 差异与图标都只登记在这里，
//! 后端各处与 `GET /api/agents`(网页、Raycast)都从这张表取。新增 agent 的步骤见 CLAUDE.md。

use std::path::Path;

use crate::i18n::tr;
use crate::model::Agent;

/// 一个 agent 的登记信息。
#[derive(Debug)]
pub struct AgentSpec {
    pub agent: Agent,
    /// 接口与配置中使用的标识，例如 `claude`。
    pub id: &'static str,
    /// 面向用户的产品名称。
    pub name: &'static str,
    /// 默认数据目录，相对用户主目录。
    pub default_home: &'static str,
    /// 默认命令名。
    pub default_bin: &'static str,
    /// 能否在本工具中删除(移入回收区、批量清理)。
    pub deletable: bool,
    /// 能否从命令行 fork；为 false 时网页置灰 Fork、Raycast 不显示，`fork_note` 说明替代办法。
    pub forkable: bool,
    /// 没有能打开交互界面的命令行时，用桌面版链接打开会话的工作目录(参数为工作目录)：恢复与接续都不开终端，
    /// 由服务直接执行启动脚本；接续时交接提示复制到剪贴板，在桌面版中新建任务后粘贴发送。
    pub desktop_url: Option<fn(&Path) -> String>,
    /// 网页图标文件名(`web/icons/<名>.svg`)与深色版。
    pub icon: &'static str,
    pub icon_dark: Option<&'static str>,
    /// fork 方式与其他几家不同时的说明，按当前语言返回。
    pub fork_note: Option<fn() -> &'static str>,
}

/// 全部 agent，顺序与 `Agent` 枚举声明一致，即页面展示顺序。
pub const AGENTS: [AgentSpec; 7] = [
    AgentSpec {
        agent: Agent::Claude,
        id: "claude",
        name: "Claude Code",
        default_home: ".claude",
        default_bin: "claude",
        deletable: true,
        forkable: true,
        desktop_url: None,
        icon: "claude",
        icon_dark: None,
        fork_note: None,
    },
    AgentSpec {
        agent: Agent::Codex,
        id: "codex",
        name: "Codex",
        default_home: ".codex",
        default_bin: "codex",
        deletable: true,
        forkable: true,
        desktop_url: None,
        icon: "codex",
        icon_dark: Some("codex-dark"),
        fork_note: None,
    },
    AgentSpec {
        agent: Agent::OpenCode,
        id: "opencode",
        name: "OpenCode",
        default_home: ".local/share/opencode",
        default_bin: "opencode",
        deletable: false,
        forkable: true,
        desktop_url: None,
        icon: "opencode",
        icon_dark: None,
        fork_note: Some(opencode_fork_note),
    },
    AgentSpec {
        agent: Agent::Grok,
        id: "grok",
        name: "Grok Build",
        default_home: ".grok",
        default_bin: "grok",
        deletable: true,
        forkable: true,
        desktop_url: None,
        icon: "grok",
        icon_dark: None,
        fork_note: None,
    },
    AgentSpec {
        agent: Agent::Gemini,
        id: "gemini",
        name: "Gemini CLI",
        default_home: ".gemini",
        default_bin: "gemini",
        deletable: true,
        forkable: true,
        desktop_url: None,
        icon: "gemini",
        icon_dark: None,
        fork_note: Some(gemini_fork_note),
    },
    AgentSpec {
        agent: Agent::ZCode,
        id: "zcode",
        name: "ZCode",
        default_home: ".zcode",
        default_bin: "/Applications/ZCode.app/Contents/Resources/glm/zcode.cjs",
        deletable: false,
        forkable: false,
        desktop_url: Some(crate::sources::zcode::workspace_url),
        icon: "zcode",
        icon_dark: None,
        fork_note: Some(zcode_fork_note),
    },
    AgentSpec {
        agent: Agent::Antigravity,
        id: "antigravity",
        name: "Antigravity",
        default_home: ".gemini/antigravity-cli",
        default_bin: "agy",
        deletable: false,
        forkable: false,
        desktop_url: None,
        icon: "antigravity",
        icon_dark: None,
        fork_note: Some(antigravity_fork_note),
    },
];

fn opencode_fork_note() -> &'static str {
    tr("OpenCode 用精简界面 mini 打开", "OpenCode opens it in the minimal mini interface")
}

fn gemini_fork_note() -> &'static str {
    tr(
        "Gemini 没有 fork 命令：导入会话文件生成新会话，只带你和模型的文字消息，不带工具调用和结果",
        "Gemini has no fork command: the session file is imported as a new session with only your messages and the model's replies, without tool calls or results",
    )
}

fn zcode_fork_note() -> &'static str {
    tr(
        "ZCode 不能从命令行 fork：恢复会话后在 ZCode 中输入 /fork",
        "ZCode can't fork from the command line: resume the session, then type /fork in ZCode",
    )
}

fn antigravity_fork_note() -> &'static str {
    tr(
        "Antigravity 不能从命令行 fork：恢复会话后在 Antigravity 中输入 /fork",
        "Antigravity can't fork from the command line: resume the session, then type /fork in Antigravity",
    )
}

impl Agent {
    /// 该 agent 的登记信息；表的顺序与枚举声明一致(由测试保证)。
    pub fn spec(self) -> &'static AgentSpec {
        &AGENTS[self as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Agent;

    #[test]
    fn registry_covers_every_agent_in_order() {
        assert_eq!(AGENTS.iter().map(|s| s.agent).collect::<Vec<_>>(), Agent::ALL.to_vec());
        for spec in &AGENTS {
            assert_eq!(spec.id, spec.agent.as_str());
            let builtin = matches!(spec.agent, Agent::Claude | Agent::Codex | Agent::OpenCode | Agent::Grok | Agent::Gemini);
            assert_eq!(spec.deletable, matches!(spec.agent, Agent::Claude | Agent::Codex | Agent::Grok | Agent::Gemini), "{}", spec.id);
            assert_eq!(spec.forkable, builtin, "{}", spec.id);
            assert_eq!(spec.desktop_url.is_some(), spec.agent == Agent::ZCode, "{}", spec.id);
        }
        let z = Agent::ZCode.spec();
        assert_eq!((z.id, z.name, z.default_home), ("zcode", "ZCode", ".zcode"));
        assert_eq!(z.default_bin, "/Applications/ZCode.app/Contents/Resources/glm/zcode.cjs");
        assert!(!z.deletable && !z.forkable);
        assert!(z.fork_note.is_some_and(|f| f().contains("/fork")));
        let a = Agent::Antigravity.spec();
        assert_eq!((a.id, a.name, a.default_home, a.default_bin), ("antigravity", "Antigravity", ".gemini/antigravity-cli", "agy"));
        assert!(!a.deletable && !a.forkable);
        assert!(a.fork_note.is_some_and(|f| f().contains("/fork")));
        assert_eq!(Agent::Codex.spec().icon_dark, Some("codex-dark"));
        assert!(Agent::Claude.spec().fork_note.is_none());
        assert!(Agent::Gemini.spec().fork_note.is_some_and(|f| f().contains("导入会话文件")));
    }
}
