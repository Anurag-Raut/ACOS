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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub netd_socket: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_bin: Option<PathBuf>,
}

impl NetworkPolicy {
    pub fn off() -> Self {
        Self {
            mode: NetworkMode::Off,
            block: Vec::new(),
            egress: None,
            netd_socket: None,
            session: None,
            dns: None,
            guest_pid: None,
            egress_bin: None,
        }
    }

    pub fn is_loopback_host(&self, host: &str) -> bool {
        let name = host.trim_end_matches('.');
        let name = name
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
            .unwrap_or(name);
        let lower = name.to_ascii_lowercase();
        lower == "localhost"
            || lower.ends_with(".localhost")
            || name
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
    }
}

pub fn host_blocked(rules: &[String], host: &str) -> bool {
    let raw = host.trim_end_matches('.');
    let raw = raw
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(raw);
    let name = raw.to_ascii_lowercase();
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
        assert!(policy.is_loopback_host("127.1.2.3"));
        assert!(policy.is_loopback_host("::1"));
        assert!(policy.is_loopback_host("[::1]"));
        assert!(policy.is_loopback_host("0.0.0.0"));
        assert!(policy.is_loopback_host("localhost"));
        assert!(policy.is_loopback_host("LOCALHOST."));
        assert!(policy.is_loopback_host("app.localhost"));
        assert!(!policy.is_loopback_host("192.0.2.1"));
        assert!(!policy.is_loopback_host("example.com"));
        assert!(!policy.is_loopback_host("localtest.me"));
        assert_eq!(policy.mode, NetworkMode::Off);
    }
}
