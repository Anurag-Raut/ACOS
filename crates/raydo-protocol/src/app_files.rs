//! App-data paths and launch-time file seeding shared by the CLI and MCP.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The app data subdirectories `raydo_files` and launch seeding may address.
pub const APP_DATA_DIRS: &[&str] = &["files", "shared_prefs", "databases", "cache", "no_backup"];

/// One host file seeded into the app's private data directory at launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppFile {
    /// Path relative to the app's data directory (`files/seed.txt`, ...).
    pub path: String,
    /// Host file to copy, under `RAYDO_ALLOWED_ROOTS`.
    pub host_path: String,
}

/// A validated path relative to one app's private data directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDataPath {
    text: String,
    first: String,
}

impl AppDataPath {
    /// Parse and validate a data-relative path.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.trim().is_empty() {
            return Err("path must not be empty".to_string());
        }
        if raw.contains('\0') {
            return Err("path must not contain NUL".to_string());
        }
        if raw.starts_with('/') {
            return Err(format!("path `{raw}` must be relative to the app data directory"));
        }
        let mut parts = Vec::new();
        for part in raw.split('/') {
            if part.is_empty() {
                return Err(format!("path `{raw}` has an empty path component"));
            }
            if part == "." || part == ".." {
                return Err(format!(
                    "path `{raw}` contains a `{part}` component; `..` and `.` are rejected"
                ));
            }
            parts.push(part);
        }
        let Some(first) = parts.first() else {
            return Err("path must not be empty".to_string());
        };
        if !APP_DATA_DIRS.contains(first) {
            return Err(format!(
                "path `{raw}` starts with `{first}`; allowed roots are {}",
                APP_DATA_DIRS.join(", ")
            ));
        }
        Ok(Self {
            text: raw.to_string(),
            first: (*first).to_string(),
        })
    }

    /// The path as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The components of the path, first (an allowed root) to last.
    #[must_use]
    pub fn components(&self) -> Vec<&str> {
        self.text.split('/').collect()
    }

    /// The first component (one of [`APP_DATA_DIRS`]).
    #[must_use]
    pub fn root(&self) -> &str {
        &self.first
    }
}

/// Whether a path lives in a directory Android keeps a live in-memory cache for.
#[must_use]
pub fn is_live_cached(path: &AppDataPath) -> bool {
    matches!(path.root(), "shared_prefs" | "databases")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_each_allowed_root_and_nested_files() {
        for root in APP_DATA_DIRS {
            let path = AppDataPath::parse(&format!("{root}/sub/file.bin")).unwrap();
            assert_eq!(path.root(), *root);
            assert_eq!(path.as_str(), format!("{root}/sub/file.bin"));
        }
        assert!(AppDataPath::parse("files").is_ok());
    }

    #[test]
    fn rejects_traversal_absolute_and_empty_components() {
        for bad in [
            "",
            "/files/x",
            "../files/x",
            "files/../x",
            "files/./x",
            "files//x",
            "files/x/",
            "..",
            ".",
        ] {
            assert!(AppDataPath::parse(bad).is_err(), "{bad}");
        }
        assert!(AppDataPath::parse("files/a\0b").is_err());
    }

    #[test]
    fn rejects_roots_outside_the_allowlist() {
        assert!(AppDataPath::parse("other/x").is_err());
        assert!(AppDataPath::parse("filesx/x").is_err());
        assert!(AppDataPath::parse("no_backup_evil/x").is_err());
    }

    #[test]
    fn live_cache_roots_are_named() {
        assert!(is_live_cached(&AppDataPath::parse("shared_prefs/a.xml").unwrap()));
        assert!(is_live_cached(&AppDataPath::parse("databases/db").unwrap()));
        assert!(!is_live_cached(&AppDataPath::parse("files/a.txt").unwrap()));
    }
}
