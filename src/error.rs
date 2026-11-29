//! 需要用户处理的冲突；接口层据此返回 409，而不是 500。

use std::fmt;

/// 由用户操作或数据状态引起、需要用户处理的冲突，错误信息为面向用户的中文说明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict(pub String);

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Conflict {}

/// 构造冲突错误，便于 `return Err(conflict(..))`。
pub fn conflict(msg: impl Into<String>) -> anyhow::Error {
    Conflict(msg.into()).into()
}
