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

    pub fn blocks_loopback(&self) -> bool {
        self.block.iter().any(|rule| rule_blocks_loopback(rule))
    }
}

fn rule_blocks_loopback(rule: &str) -> bool {
    let rule = rule.trim_end_matches('.').to_ascii_lowercase();
    if let Some(suffix) = rule.strip_prefix("*.") {
        if suffix == "localhost" || suffix.ends_with(".localhost") {
            return true;
        }
        let labels: Vec<&str> = suffix.split('.').collect();
        return !labels.is_empty()
            && labels.len() <= 3
            && labels
                .iter()
                .all(|label| !label.is_empty() && label.parse::<u8>().is_ok());
    }
    rule == "localhost"
        || rule.ends_with(".localhost")
        || rule
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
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

    #[test]
    fn only_loopback_block_rules_force_loopback_through_proxy() {
        let policy = |rules: &[&str]| NetworkPolicy {
            mode: NetworkMode::Real,
            block: rules.iter().map(|rule| rule.to_string()).collect(),
            egress: None,
        };
        assert!(!policy(&[]).blocks_loopback());
        assert!(!policy(&["example.com", "*.example.org"]).blocks_loopback());
        assert!(policy(&["localhost"]).blocks_loopback());
        assert!(policy(&["LOCALHOST."]).blocks_loopback());
        assert!(policy(&["*.localhost"]).blocks_loopback());
        assert!(policy(&["127.0.0.1"]).blocks_loopback());
        assert!(policy(&["::1"]).blocks_loopback());
        assert!(policy(&["*.0.0.1"]).blocks_loopback());
    }
}
