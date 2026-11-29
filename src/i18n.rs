//! 界面语言。后端返回给页面显示的文字(错误说明、内容完整度)、导出与交接文件、终端输出都按当前语言生成。
//!
//! 语言是整个进程共用的一个值：本工具是单人使用的本机服务，网页设置里改了语言后对所有请求生效。
//! 启动服务时与修改设置后由 `set_lang` 设置；没有设置过时为中文，测试依赖这一点，不随本机语言变化。

use std::sync::atomic::{AtomicU8, Ordering};

use crate::config::Language;

/// 实际使用的语言。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    /// 网页 `<html lang>` 的取值。
    pub fn html(self) -> &'static str {
        match self {
            Lang::Zh => "zh-CN",
            Lang::En => "en",
        }
    }
}

static LANG: AtomicU8 = AtomicU8::new(0);

/// 当前语言。
pub fn lang() -> Lang {
    if LANG.load(Ordering::Relaxed) == 1 { Lang::En } else { Lang::Zh }
}

/// 切换当前语言。
pub fn set_lang(lang: Lang) {
    LANG.store(u8::from(lang == Lang::En), Ordering::Relaxed);
}

/// 按当前语言在两段固定文字中选一段。
pub fn tr(zh: &'static str, en: &'static str) -> &'static str {
    match lang() {
        Lang::Zh => zh,
        Lang::En => en,
    }
}

/// 按当前语言格式化文字：`t!("中文 {}", "English {}", 参数…)`，两段模板的参数相同。
/// 参数必须显式传入：经宏传入的格式字符串不能直接引用作用域里的变量名。
#[macro_export]
macro_rules! t {
    ($zh:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        match $crate::i18n::lang() {
            $crate::i18n::Lang::Zh => format!($zh $(, $arg)*),
            $crate::i18n::Lang::En => format!($en $(, $arg)*),
        }
    };
}

impl Language {
    /// 设置中的语言换算为实际语言；跟随系统时读取 macOS 的首选语言。
    pub fn resolve(self) -> Lang {
        match self {
            Language::Zh => Lang::Zh,
            Language::En => Lang::En,
            Language::System => system_lang(),
        }
    }
}

/// macOS 的首选语言：读取 `defaults read -g AppleLanguages` 的第一项，读不到时看环境变量 `LANG`；
/// 中文(含繁体)为中文，其他语言都用英文。
pub fn system_lang() -> Lang {
    let listed = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleLanguages"])
        .output()
        .ok()
        .and_then(|o| parse_apple_languages(&String::from_utf8_lossy(&o.stdout)));
    listed.unwrap_or_else(|| {
        if std::env::var("LANG").is_ok_and(|l| l.starts_with("zh")) { Lang::Zh } else { Lang::En }
    })
}

/// 解析 `defaults read -g AppleLanguages` 的输出，例如 `(\n    "zh-Hans-CN",\n    en\n)`，取第一项。
fn parse_apple_languages(out: &str) -> Option<Lang> {
    let first = out.lines().map(|l| l.trim().trim_matches(|c| c == '"' || c == ',')).find(|l| !l.is_empty() && *l != "(")?;
    if first == ")" {
        return None;
    }
    Some(if first.starts_with("zh") { Lang::Zh } else { Lang::En })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_languages_first_entry_decides() {
        assert_eq!(parse_apple_languages("(\n    \"zh-Hans-CN\",\n    \"en-CN\"\n)\n"), Some(Lang::Zh));
        assert_eq!(parse_apple_languages("(\n    \"zh-Hant-TW\"\n)\n"), Some(Lang::Zh));
        assert_eq!(parse_apple_languages("(\n    \"en-US\",\n    \"zh-Hans-CN\"\n)\n"), Some(Lang::En));
        assert_eq!(parse_apple_languages("(\n    ja\n)\n"), Some(Lang::En));
        assert_eq!(parse_apple_languages("(\n)\n"), None);
        assert_eq!(parse_apple_languages(""), None);
    }
}
