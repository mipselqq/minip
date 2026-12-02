use serde::{Deserialize, Serialize};
use std::fmt;

pub const DIRECT: &str = "default direct";
pub const PROXY: &str = "default proxy";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Direct,
    Proxy,
}

impl Action {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Proxy => "proxy",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "direct" => Some(Self::Direct),
            "proxy" => Some(Self::Proxy),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Policy {
    pub fallback: Action,
    pub rules: Vec<(String, Action)>,
}

#[derive(Debug, Serialize)]
pub struct SyntaxError {
    pub line: usize,
    pub message: &'static str,
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for SyntaxError {}

impl Policy {
    pub fn parse(text: &str) -> Result<Self, SyntaxError> {
        let mut fallback = None;
        let mut section = None;
        let mut rules = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let error = |message| SyntaxError {
                line: index + 1,
                message,
            };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if fallback.is_none() {
                fallback = line
                    .strip_prefix("default ")
                    .and_then(|value| Action::parse(value.trim()));
                if fallback.is_none() {
                    return Err(error("expected default direct or default proxy"));
                }
            } else if let Some(name) = line
                .strip_prefix('[')
                .and_then(|name| name.strip_suffix(']'))
            {
                section = Some(Action::parse(name).ok_or_else(|| error("unknown section"))?);
            } else if let Some(keyword) = line.strip_prefix("keyword:") {
                let keyword = keyword.trim();
                if keyword.is_empty() {
                    return Err(error("empty keyword"));
                }
                rules.push((
                    keyword.to_lowercase(),
                    section.ok_or_else(|| error("keyword outside a section"))?,
                ));
            } else {
                return Err(error("unexpected directive"));
            }
        }
        Ok(Self {
            fallback: fallback.ok_or(SyntaxError {
                line: 1,
                message: "missing default",
            })?,
            rules,
        })
    }

    pub fn for_hostname(&self, hostname: Option<&str>) -> Action {
        hostname
            .map(str::to_lowercase)
            .and_then(|hostname| {
                self.rules
                    .iter()
                    .find(|(keyword, _)| hostname.contains(keyword))
                    .map(|(_, action)| *action)
            })
            .unwrap_or(self.fallback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_match_and_fallback() {
        let policy = Policy::parse(
            "default direct\n[direct]\nkeyword:music.youtube.com\n[proxy]\nkeyword: YouTube.Com ",
        )
        .unwrap();
        assert_eq!(
            policy.for_hostname(Some("MUSIC.youtube.com")),
            Action::Direct
        );
        assert_eq!(policy.for_hostname(Some("notyoutube.com")), Action::Proxy);
        assert_eq!(policy.for_hostname(None), Action::Direct);
        assert_eq!(
            Policy::parse("default direct\n[proxy]\nkeyword: ")
                .unwrap_err()
                .line,
            3
        );
    }
}
