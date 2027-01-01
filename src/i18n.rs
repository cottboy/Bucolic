//! 界面语言。显示给用户的文字都按编号从 locales 目录的翻译文件里取，代码里不直接写文字。
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    fmt::{Debug, Display},
    sync::{
        LazyLock,
        atomic::{AtomicU8, Ordering::Relaxed},
    },
};

/// 软件支持的界面语言，System 表示启动时跟随系统语言。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[default]
    System,
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en")]
    En,
}

impl Language {
    pub const ALL: [Self; 2] = [Self::ZhCn, Self::En];

    /// System 换成系统实际使用的语言。
    pub fn resolve(self) -> Self {
        match self {
            Self::System => system(),
            other => other,
        }
    }

    /// 界面框架自带控件使用的语言代码。
    pub fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            _ => "en",
        }
    }

    /// 语言自己的名字，任何界面语言下都这样写。
    pub fn native_name(self) -> &'static str {
        match self {
            Self::ZhCn => "简体中文",
            _ => "English",
        }
    }
}

fn system() -> Language {
    #[cfg(windows)]
    {
        // 取当前用户的界面语言，主语言编号 0x04 为中文。
        let id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
        if id & 0x3ff == 0x04 { Language::ZhCn } else { Language::En }
    }
    #[cfg(not(windows))]
    {
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|name| std::env::var(name).ok())
            .unwrap_or_default();
        if locale.to_ascii_lowercase().starts_with("zh") { Language::ZhCn } else { Language::En }
    }
}

static SYSTEM: LazyLock<Language> = LazyLock::new(system);
// 0 表示还没设置过，此时跟随系统。
static CURRENT: AtomicU8 = AtomicU8::new(0);

/// 切换界面语言，之后取到的文字立即改变。
pub fn set_language(language: Language) {
    CURRENT.store(
        match language {
            Language::En => 2,
            Language::ZhCn => 1,
            Language::System => 0,
        },
        Relaxed,
    );
}

pub fn language() -> Language {
    match CURRENT.load(Relaxed) {
        2 => Language::En,
        1 => Language::ZhCn,
        _ => *SYSTEM,
    }
}

type Table = HashMap<String, String>;

// 翻译文件按模块分层书写，这里展开成 "模块.名字" 的编号。
fn load(text: &str) -> Table {
    fn flatten(prefix: &str, value: &Value, out: &mut Table) {
        match value {
            Value::Object(group) => {
                for (name, value) in group {
                    flatten(&format!("{prefix}{name}."), value, out);
                }
            }
            Value::String(text) => {
                out.insert(prefix.strip_suffix('.').unwrap_or(prefix).to_owned(), text.clone());
            }
            other => panic!("翻译文件里只能放文字：{prefix} ({other})"),
        }
    }
    let mut out = Table::new();
    flatten("", &serde_json::from_str(text).expect("翻译文件不是有效的 JSON"), &mut out);
    out
}

static ZH: LazyLock<Table> = LazyLock::new(|| load(include_str!("../locales/zh-CN.json")));
static EN: LazyLock<Table> = LazyLock::new(|| load(include_str!("../locales/en.json")));

/// 按编号取当前语言的文字，另一种语言作为后备。
pub fn t(key: &'static str) -> &'static str {
    let (first, second) = if language() == Language::En { (&*EN, &*ZH) } else { (&*ZH, &*EN) };
    match first.get(key).or_else(|| second.get(key)) {
        Some(text) => text,
        None => key,
    }
}

/// tr! 的参数，既能按显示方式也能按调试方式输出。
pub trait Argument: Display + Debug {
    fn display(&self) -> &dyn Display;
    fn debug(&self) -> &dyn Debug;
}
impl<T: Display + Debug> Argument for T {
    fn display(&self) -> &dyn Display {
        self
    }
    fn debug(&self) -> &dyn Debug {
        self
    }
}

/// 按编号取文字，并把 {0} {1} 依次换成给出的内容。
/// 数量后跟名词时可写成 {0[file|files]}，数量为 1 用前一种写法。
pub fn format(key: &'static str, args: &[&dyn Argument]) -> String {
    let template = t(key);
    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(at) = rest.find(['{', '}']) {
        let (head, tail) = rest.split_at(at);
        out.push_str(head);
        rest = tail;
        // {{ 和 }} 表示文字里的花括号本身。
        if rest.starts_with("{{") || rest.starts_with("}}") {
            out.push_str(&rest[..1]);
            rest = &rest[2..];
            continue;
        }
        let Some(close) = rest[1..].find('}').map(|i| i + 1) else {
            out.push_str(rest);
            return out;
        };
        let inner = &rest[1..close];
        let plural = inner.split_once('[').and_then(|(index, forms)| {
            forms.strip_suffix(']').and_then(|f| f.split_once('|')).map(|(one, many)| (index, one, many))
        });
        let argument = |index: &str| index.parse::<usize>().ok().and_then(|i| args.get(i));
        let text = match plural {
            Some((index, one, many)) => argument(index).map_or_else(
                || rest[..=close].to_owned(),
                |arg| {
                    let value = arg.display().to_string();
                    format!("{value}{}", if value == "1" { one } else { many })
                },
            ),
            None => {
                let (index, spec) = inner.split_once(':').unwrap_or((inner, ""));
                argument(index).map_or_else(
                    || rest[..=close].to_owned(),
                    |arg| match spec {
                        "#" => format!("{:#}", arg.display()),
                        "?" => format!("{:?}", arg.debug()),
                        "#?" => format!("{:#?}", arg.debug()),
                        _ if spec.strip_prefix('.').is_some_and(|n| n.parse::<usize>().is_ok()) => {
                            let digits = spec[1..].parse::<usize>().unwrap();
                            format!("{:.digits$}", arg.display())
                        }
                        _ => format!("{}", arg.display()),
                    },
                )
            }
        };
        out.push_str(&text);
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

/// 取一条文字；带参数时按顺序填入 {0} {1}。
#[macro_export]
macro_rules! tr {
    ($key:literal $(,)?) => { $crate::i18n::t($key) };
    ($key:literal, $($arg:expr),+ $(,)?) => {
        $crate::i18n::format($key, &[$(&$arg as &dyn $crate::i18n::Argument),+])
    };
}
