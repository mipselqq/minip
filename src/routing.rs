use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt, net::IpAddr, sync::Arc};
use url::Url;

pub const DIRECT: &str = "default direct";
pub const PROXY: &str = "default proxy";
pub(crate) const COPY_HELP: &str = include_str!("routing_help.txt");
pub(crate) const DEFAULT_ROUTE: &str = "proxy_all";

#[derive(Serialize)]
pub(crate) struct Builtin {
    pub id: &'static str,
    pub name: &'static str,
    pub text: &'static str,
}

pub(crate) const BUILTINS: [Builtin; 2] = [
    Builtin {
        id: "direct_all",
        name: "Direct All",
        text: DIRECT,
    },
    Builtin {
        id: DEFAULT_ROUTE,
        name: "Proxy All",
        text: PROXY,
    },
];

pub(crate) fn builtin(id: &str) -> Option<&'static Builtin> {
    BUILTINS.iter().find(|rule| rule.id == id)
}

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

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Matcher {
    Keyword(String),
    Domain(String),
    Suffix(String),
    Regex(String),
    Ip(IpNet),
}

impl Matcher {
    pub(crate) fn parse(kind: &str, value: &str) -> Result<Self, &'static str> {
        let value = value.trim();
        if value.is_empty() || value.contains(['\r', '\n', '\0']) {
            return Err("expected a nonempty rule value on one line");
        }
        match kind {
            "keyword" => Ok(Self::Keyword(value.to_lowercase())),
            "domain" | "suffix" => {
                let host = if kind == "suffix" {
                    value.strip_prefix('.').unwrap_or(value)
                } else {
                    value
                };
                if !host.split('.').all(|label| {
                    !label.is_empty()
                        && label
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                }) {
                    return Err("expected a domain name");
                }
                Ok(if kind == "domain" {
                    Self::Domain(value.to_ascii_lowercase())
                } else {
                    Self::Suffix(value.to_ascii_lowercase())
                })
            }
            "regex" => {
                if value.contains(", ") || value.contains(" ,") {
                    return Err("portable domain regexes cannot contain spaces next to commas");
                }
                Ok(Self::Regex(value.to_owned()))
            }
            "ip" => (if value.contains('/') {
                value.parse::<IpNet>().ok().map(|network| network.trunc())
            } else {
                value.parse::<IpAddr>().ok().map(IpNet::from)
            })
            .map(Self::Ip)
            .ok_or("expected an IPv4 or IPv6 address or CIDR"),
            _ => Err("unexpected directive"),
        }
    }

    pub fn to_rule(&self) -> String {
        match self {
            Self::Keyword(value) => format!("keyword:{value}"),
            Self::Domain(value) => format!("domain:{value}"),
            Self::Suffix(value) => format!("suffix:{value}"),
            Self::Regex(value) => format!("regex:{value}"),
            Self::Ip(value) => format!("ip:{value}"),
        }
    }

    pub(crate) fn subdomain_regex(suffix: &str) -> String {
        format!("(?i){}$", regex::escape(suffix))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Policy {
    pub fallback: Action,
    pub rules: Vec<(Matcher, Action)>,
    pub block_quic: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Ruleset {
    pub checked_at: i64,
    pub rules: Vec<Matcher>,
}

pub(crate) type Rulesets = BTreeMap<String, Arc<Ruleset>>;

#[derive(Clone, Debug)]
pub(crate) struct RulesetRef {
    pub line: usize,
    pub url: Url,
}

impl RulesetRef {
    pub fn key(&self) -> &str {
        self.url.as_str()
    }
}

enum Rule {
    Inline(Matcher),
    Ruleset(RulesetRef),
}

pub(crate) struct Document {
    fallback: Action,
    rules: Vec<(Rule, Action)>,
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
    pub(crate) fn blocks_quic(&self, action: Action) -> bool {
        self.block_quic && action == Action::Proxy
    }

    pub(crate) fn destinations(&self) -> impl Iterator<Item = (Option<&Matcher>, Action)> {
        self.rules
            .iter()
            .map(|(matcher, action)| (Some(matcher), *action))
            .chain(std::iter::once((None, self.fallback)))
    }

    pub fn parse(text: &str) -> Result<Self, SyntaxError> {
        Document::parse(text)?.resolve(&Rulesets::new())
    }

    pub fn for_hostname(&self, hostname: Option<&str>) -> Action {
        hostname
            .map(str::to_lowercase)
            .and_then(|hostname| {
                self.rules
                    .iter()
                    .find(|(matcher, _)| match matcher {
                        Matcher::Keyword(keyword) => hostname.contains(keyword),
                        Matcher::Domain(domain) => hostname == *domain,
                        Matcher::Suffix(suffix) if suffix.starts_with('.') => {
                            hostname.ends_with(suffix)
                        }
                        Matcher::Suffix(suffix) => {
                            hostname == *suffix
                                || hostname
                                    .strip_suffix(suffix)
                                    .is_some_and(|part| part.ends_with('.'))
                        }
                        Matcher::Regex(pattern) => {
                            regex::Regex::new(pattern).is_ok_and(|regex| regex.is_match(&hostname))
                        }
                        Matcher::Ip(_) => false,
                    })
                    .map(|(_, action)| *action)
            })
            .unwrap_or(self.fallback)
    }
}

impl Document {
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
            if line.is_empty() || line.starts_with('#') {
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
            } else if let Some((kind, value)) = line.split_once(':') {
                let action = section.ok_or_else(|| error("rule outside a section"))?;
                let rule = if kind == "srs" {
                    Rule::Ruleset(RulesetRef {
                        line: index + 1,
                        url: ruleset_url(value.trim()).map_err(error)?,
                    })
                } else {
                    Rule::Inline(Matcher::parse(kind, value).map_err(error)?)
                };
                rules.push((rule, action));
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

    pub fn sources(&self) -> impl Iterator<Item = &RulesetRef> {
        self.rules.iter().filter_map(|(rule, _)| match rule {
            Rule::Ruleset(source) => Some(source),
            Rule::Inline(_) => None,
        })
    }

    pub fn resolve(&self, cached: &Rulesets) -> Result<Policy, SyntaxError> {
        let mut rules = Vec::new();
        for (rule, action) in &self.rules {
            match rule {
                Rule::Inline(matcher) => rules.push((matcher.clone(), *action)),
                Rule::Ruleset(source) => {
                    let ruleset = cached.get(source.key()).ok_or(SyntaxError {
                        line: source.line,
                        message: "ruleset has not been loaded",
                    })?;
                    rules.extend(ruleset.rules.iter().cloned().map(|rule| (rule, *action)));
                }
            }
        }
        Ok(Policy {
            fallback: self.fallback,
            rules,
            block_quic: false,
        })
    }
}

pub(crate) fn ruleset_url(value: &str) -> Result<Url, &'static str> {
    let url = Url::parse(value).map_err(|_| "expected an HTTP(S) ruleset URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("expected an HTTP(S) ruleset URL without credentials or a fragment");
    }
    Ok(url)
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
