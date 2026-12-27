//! Per-Session network rules applied to the WebView engine.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    Off,
    Real,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkPolicy {
    pub mode: NetworkMode,
    #[serde(default)]
    pub block: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress: Option<PathBuf>,
}

impl NetworkPolicy {
    pub fn off() -> Self {
        Self {
            mode: NetworkMode::Off,
            block: Vec::new(),
            egress: None,
        }
    }

    pub fn is_loopback_host(&self, host: &str) -> bool {
        let name = host.trim_end_matches('.');
        name.eq_ignore_ascii_case("localhost")
            || name
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    }
}

pub fn host_blocked(rules: &[String], host: &str) -> bool {
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if name.is_empty() {
        return false;
    }
    rules.iter().any(|rule| {
        if let Some(suffix) = rule.strip_prefix("*.") {
            name.len() > suffix.len() + 1
                && name.ends_with(suffix)
                && name.as_bytes()[name.len() - suffix.len() - 1] == b'.'
        } else {
            name == *rule
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deny_rules_match_exact_and_wildcard_names() {
        let rules = vec![
            "blocked.test".to_string(),
            "*.wild.test".to_string(),
        ];
        assert!(host_blocked(&rules, "blocked.test"));
        assert!(host_blocked(&rules, "BLOCKED.TEST."));
        assert!(host_blocked(&rules, "a.wild.test"));
        assert!(host_blocked(&rules, "a.b.wild.test"));
        assert!(!host_blocked(&rules, "wild.test"));
        assert!(!host_blocked(&rules, "notwild.test"));
        assert!(!host_blocked(&rules, ""));
    }

    #[test]
    fn off_identifies_loopback_hosts() {
        let policy = NetworkPolicy::off();
        assert!(policy.is_loopback_host("127.0.0.1"));
        assert!(policy.is_loopback_host("::1"));
        assert!(policy.is_loopback_host("localhost"));
        assert!(!policy.is_loopback_host("192.0.2.1"));
        assert!(!policy.is_loopback_host("example.com"));
        assert_eq!(policy.mode, NetworkMode::Off);
    }
}
