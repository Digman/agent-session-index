//! 五家 agent 共用的统一数据模型。

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// 支持的 AI Agent。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Codex,
    #[serde(rename = "opencode")]
    OpenCode,
    Grok,
    Gemini,
}

impl Agent {
    /// 全部 agent，顺序即页面展示顺序。
    pub const ALL: [Agent; 5] = [Agent::Claude, Agent::Codex, Agent::OpenCode, Agent::Grok, Agent::Gemini];

    /// 接口与配置中使用的标识。
    pub fn as_str(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::OpenCode => "opencode",
            Agent::Grok => "grok",
            Agent::Gemini => "gemini",
        }
    }

    /// 面向用户的产品名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
            Agent::OpenCode => "OpenCode",
            Agent::Grok => "Grok Build",
            Agent::Gemini => "Gemini CLI",
        }
    }
}

impl fmt::Display for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Agent {
    type Err = anyhow::Error;

    /// 解析接口与配置中的 agent 标识，未知标识返回错误。
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Agent::ALL
            .into_iter()
            .find(|a| a.as_str() == s)
            .ok_or_else(|| anyhow::anyhow!(crate::t!("不支持的 agent：{}", "Unsupported agent: {}", s)))
    }
}

/// 信息的发送方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    System,
}

impl Role {
    /// 索引库中保存的标识。
    pub fn as_str(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::System => "system",
        }
    }

    /// 从索引库标识还原，未知值按 system 处理。
    pub fn from_db(s: &str) -> Role {
        match s {
            "user" => Role::User,
            "assistant" => Role::Assistant,
            _ => Role::System,
        }
    }
}

/// 一条信息中的内容块。只有 `Text` 参与索引。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text { text: String },
    Thinking { text: String },
    ToolCall { name: String, input: String },
    ToolResult { output: String, is_error: bool },
}

/// 会话中的一条信息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    /// 毫秒级 Unix 时间。
    pub ts: Option<i64>,
    pub blocks: Vec<Block>,
}

impl Message {
    /// 拼接全部 `Text` 块，作为可搜索的正文。
    pub fn text(&self) -> String {
        let parts: Vec<&str> = self
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        parts.join("\n")
    }
}

/// 会话内容的完整程度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ContentLevel {
    #[default]
    Full,
    Preview,
}

impl ContentLevel {
    /// 索引库中保存的标识。
    pub fn as_str(self) -> &'static str {
        match self {
            ContentLevel::Full => "full",
            ContentLevel::Preview => "preview",
        }
    }
}

/// 会话元数据(方案第 6 节)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub agent: Agent,
    pub native_id: String,
    pub title: String,
    pub first_prompt: String,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    pub model: Option<String>,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
    pub message_count: u32,
    pub user_message_count: u32,
    pub is_subagent: bool,
    pub parent_native_id: Option<String>,
    pub archived: bool,
    pub content_level: ContentLevel,
    pub source_path: Option<String>,
}

impl SessionMeta {
    /// 只带必填字段的空元数据，其余字段由适配器逐项填写。
    pub fn new(agent: Agent, native_id: impl Into<String>) -> SessionMeta {
        SessionMeta {
            agent,
            native_id: native_id.into(),
            title: String::new(),
            first_prompt: String::new(),
            cwd: None,
            git_branch: None,
            model: None,
            created_at: None,
            updated_at: None,
            message_count: 0,
            user_message_count: 0,
            is_subagent: false,
            parent_native_id: None,
            archived: false,
            content_level: ContentLevel::Full,
            source_path: None,
        }
    }
}

/// `scan` 的结果：只含定位信息与指纹，不含正文。
#[derive(Debug, Clone, PartialEq)]
pub struct SessionStub {
    pub native_id: String,
    pub fingerprint: String,
    /// 适配器自行解释的定位路径(文件、目录或数据库)。
    pub location: PathBuf,
}

/// `load` 的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedSession {
    pub meta: SessionMeta,
    pub messages: Vec<Message>,
}

/// 数据目录检测结果，供导入向导展示。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Detection {
    pub home: PathBuf,
    pub exists: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_roundtrip_str() {
        for agent in Agent::ALL {
            assert_eq!(agent.as_str().parse::<Agent>().unwrap(), agent);
        }
        assert_eq!(Agent::OpenCode.as_str(), "opencode");
        assert_eq!(Agent::Claude.display_name(), "Claude Code");
        assert_eq!(Agent::Grok.display_name(), "Grok Build");
        assert!("cursor".parse::<Agent>().is_err());
    }

    #[test]
    fn message_text_joins_text_blocks_only() {
        let msg = Message {
            role: Role::Assistant,
            ts: None,
            blocks: vec![
                Block::Text { text: "第一段".into() },
                Block::Thinking { text: "思考".into() },
                Block::ToolCall { name: "Bash".into(), input: "ls".into() },
                Block::Text { text: "第二段".into() },
            ],
        };
        assert_eq!(msg.text(), "第一段\n第二段");
    }
}
