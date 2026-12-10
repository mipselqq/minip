use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use std::{fmt, net::IpAddr};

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Matcher {
    Keyword(String),
    Ip(IpNet),
}

#[derive(Clone, Debug)]
pub struct Policy {
    pub fallback: Action,
    pub rules: Vec<(Matcher, Action)>,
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
                    Matcher::Keyword(keyword.to_lowercase()),
                    section.ok_or_else(|| error("keyword outside a section"))?,
                ));
            } else if let Some(value) = line.strip_prefix("ip:") {
                let action = section.ok_or_else(|| error("IP rule outside a section"))?;
                let value = value.trim();
                let network = if value.contains('/') {
                    value.parse::<IpNet>().ok().map(|network| network.trunc())
                } else {
                    value.parse::<IpAddr>().ok().map(IpNet::from)
                }
                .ok_or_else(|| error("expected an IPv4 or IPv6 address or CIDR"))?;
                rules.push((Matcher::Ip(network), action));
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
                    .find(|(matcher, _)| {
                        matches!(matcher, Matcher::Keyword(keyword) if hostname.contains(keyword))
                    })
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

    #[test]
    fn ip_rules_accept_exact_addresses_and_canonicalize_networks() {
        let policy = Policy::parse(
            "default direct\n[proxy]\nip:192.0.2.5/24\nip:2001:db8::1\n[direct]\nip:192.0.2.1",
        )
        .unwrap();
        let routes = policy
            .rules
            .iter()
            .map(|(matcher, action)| match matcher {
                Matcher::Ip(network) => (network.to_string(), *action),
                _ => panic!("expected an IP matcher"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            routes,
            [
                ("192.0.2.0/24".into(), Action::Proxy),
                ("2001:db8::1/128".into(), Action::Proxy),
                ("192.0.2.1/32".into(), Action::Direct)
            ]
        );
        for invalid in ["", "example.test", "192.0.2.1/33", "2001:db8::/129"] {
            let error =
                Policy::parse(&format!("default direct\n[proxy]\nip:{invalid}")).unwrap_err();
            assert_eq!(error.line, 3);
        }
        assert_eq!(
            Policy::parse("default direct\nip:192.0.2.1")
                .unwrap_err()
                .line,
            2
        );
    }
}
