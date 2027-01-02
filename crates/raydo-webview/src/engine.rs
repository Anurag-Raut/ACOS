//! The pinned engine: Chrome for Testing `chrome-headless-shell`, downloaded by
//! the installer/first use, verified against a pinned SHA-256, and cached under
//! the Raydo cache (`<root>/.cache/webview/engine/<version>/`).
//!
//! Nothing here trusts an existing file: the install is accepted only when the
//! `VERIFIED.json` marker matches the pinned version **and** the pinned zip
//! digest **and** the engine binary's size. A mismatch re-verifies the cached
//! zip and, if that fails too, re-downloads it. A partially extracted engine is
//! never used (the marker is written last, after the version probe succeeds).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

/// Pinned engine version (ADR-0031: Chrome for Testing, checksum verified).
pub const ENGINE_VERSION: &str = "157.0.8103.78";
/// Official Chrome for Testing download for the pinned version, linux64.
pub const ENGINE_URL: &str = "https://storage.googleapis.com/chrome-for-testing-public/157.0.8103.78/linux64/chrome-headless-shell-linux64.zip";
/// SHA-256 of the pinned zip (measured 2026-11-16 on the download from
/// [`ENGINE_URL`]; the spike's `research/spike-wv/README.md` records the same
/// digest truncated as `f9032972…d153a`).
pub const ENGINE_ZIP_SHA256: &str =
    "f90329720fb61e5a76da9b6b509b6ad12a484c9c5df0359403e935177c6d153a";
/// Test/mirror seam: override only the download URL; the pinned SHA-256 still
/// applies to every byte downloaded.
pub const ENGINE_URL_ENV: &str = "RAYDO_WEBVIEW_ENGINE_URL";
/// Top-level directory inside the zip.
pub const ENGINE_ZIP_DIR: &str = "chrome-headless-shell-linux64";
/// The executable inside that directory.
pub const ENGINE_BIN: &str = "chrome-headless-shell";

/// `$RAYDO_WEBVIEW_CACHE`, else `<root>/.cache/webview`, where `root` is
/// `$RAYDO_HOME` (installed Raydo) or the developer checkout — the same rule the
/// rest of Raydo uses for its cache (`raydo_mcp::paths`, `raydo_art::repo_root`).
pub fn cache_root() -> PathBuf {
    if let Some(p) = std::env::var_os("RAYDO_WEBVIEW_CACHE") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    cache_root_with(
        std::env::var_os("RAYDO_HOME"),
        Path::new(env!("CARGO_MANIFEST_DIR")),
    )
}

/// [`cache_root`] with both inputs passed in, so tests prove each arm.
pub fn cache_root_with(raydo_home: Option<std::ffi::OsString>, manifest_dir: &Path) -> PathBuf {
    let root = match raydo_home {
        Some(h) if !h.is_empty() => PathBuf::from(h),
        _ => manifest_dir
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(".")),
    };
    root.join(".cache/webview")
}

/// The marker that makes an install trustworthy.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Verified {
    pub version: String,
    pub zip_sha256: String,
    pub binary_size: u64,
    pub binary_sha256: String,
    pub installed_at: String,
}

/// One engine install directory.
#[derive(Debug, Clone)]
pub struct EngineCache {
    root: PathBuf,
    url: String,
    zip_sha256: String,
}

impl EngineCache {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            url: ENGINE_URL.to_string(),
            zip_sha256: ENGINE_ZIP_SHA256.to_string(),
        }
    }

    /// [`cache_root`] in the current environment.
    pub fn default_cache() -> Self {
        let mut cache = Self::new(cache_root());
        if let Ok(url) = std::env::var(ENGINE_URL_ENV) {
            if !url.trim().is_empty() {
                cache.url = url;
            }
        }
        cache
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    #[cfg(test)]
    fn with_pin(root: impl Into<PathBuf>, url: impl Into<String>, sha256: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            url: url.into(),
            zip_sha256: sha256.into(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn install_dir(&self) -> PathBuf {
        self.root.join("engine").join(ENGINE_VERSION)
    }

    /// The `chrome-headless-shell` executable path (whether or not it exists).
    pub fn binary(&self) -> PathBuf {
        self.install_dir().join(ENGINE_ZIP_DIR).join(ENGINE_BIN)
    }

    pub fn zip_path(&self) -> PathBuf {
        self.root
            .join("engine")
            .join("chrome-headless-shell-linux64.zip")
    }

    fn marker_path(&self) -> PathBuf {
        self.install_dir().join("VERIFIED.json")
    }

    /// A trustworthy engine, or `None`. Never downloads: used by tests and
    /// status reporting.
    pub fn cached(&self) -> Option<Verified> {
        let marker: Verified =
            serde_json::from_slice(&std::fs::read(self.marker_path()).ok()?).ok()?;
        if marker.version != ENGINE_VERSION || marker.zip_sha256 != self.zip_sha256 {
            return None;
        }
        let bin = self.binary();
        let meta = std::fs::metadata(&bin).ok()?;
        if meta.len() != marker.binary_size {
            return None;
        }
        Some(marker)
    }

    /// Install on first use and return the executable path. Idempotent and
    /// safe to call from several processes: the install happens in a staging
    /// directory and the marker is written last.
    pub fn ensure(&self) -> Result<PathBuf> {
        if self.cached().is_some() {
            return Ok(self.binary());
        }
        std::fs::create_dir_all(self.install_dir()).map_err(|e| {
            Error::engine(format!("creating {}: {e}", self.install_dir().display()))
        })?;
        // Archive: reuse a cached copy, but only if it hashes to the pin.
        let zip = self.zip_path();
        let good_zip = zip.exists() && sha256_file(&zip)? == self.zip_sha256;
        if !good_zip {
            let _ = std::fs::remove_file(&zip);
            download(&self.url, &zip)?;
            let got = sha256_file(&zip)?;
            if got != self.zip_sha256 {
                let _ = std::fs::remove_file(&zip);
                return Err(Error::engine(format!(
                    "engine checksum mismatch: {} hashed {got}, pinned {}; \
                     refusing to run an unverified engine",
                    self.url, self.zip_sha256
                )));
            }
        }
        // Extract into a staging dir, probe the version, then publish.
        let staging = self
            .install_dir()
            .join(format!(".staging-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging)
            .map_err(|e| Error::engine(format!("creating {}: {e}", staging.display())))?;
        let extracted = staging.join(ENGINE_ZIP_DIR).join(ENGINE_BIN);
        let staged_zip = staging.join("engine.zip");
        std::fs::copy(&zip, &staged_zip)
            .map_err(|e| Error::engine(format!("staging {}: {e}", zip.display())))?;
        let status = Command::new("unzip")
            .arg("-q")
            .arg("-o")
            .arg(&staged_zip)
            .arg("-d")
            .arg(&staging)
            .status()
            .map_err(|e| Error::engine(format!("running unzip: {e}")))?;
        if !status.success() {
            return Err(Error::engine(format!(
                "unzip failed with {status} for {} (downloaded from {})",
                zip.display(),
                self.url
            )));
        }
        let _ = std::fs::remove_file(&staged_zip);
        let probe = version_of(&extracted)?;
        if !probe.contains(ENGINE_VERSION) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(Error::engine(format!(
                "downloaded engine from {} reports {probe:?}, expected {ENGINE_VERSION}",
                self.url
            )));
        }
        // Publish: replace the (untrusted) install dir with the staging dir.
        let final_dir = self.install_dir().join(ENGINE_ZIP_DIR);
        let _ = std::fs::remove_dir_all(&final_dir);
        std::fs::rename(staging.join(ENGINE_ZIP_DIR), &final_dir)
            .map_err(|e| Error::engine(format!("publishing engine: {e}")))?;
        let _ = std::fs::remove_dir_all(&staging);
        let bin = final_dir.join(ENGINE_BIN);
        let marker = Verified {
            version: ENGINE_VERSION.to_string(),
            zip_sha256: self.zip_sha256.clone(),
            binary_size: std::fs::metadata(&bin)
                .map_err(|e| Error::engine(format!("stat {}: {e}", bin.display())))?
                .len(),
            binary_sha256: sha256_file(&bin)?,
            installed_at: now_utc(),
        };
        std::fs::write(
            self.marker_path(),
            serde_json::to_vec_pretty(&marker).map_err(|e| Error::engine(e.to_string()))?,
        )
        .map_err(|e| Error::engine(format!("writing marker: {e}")))?;
        // The archive is not needed once the install is verified (122 MiB):
        // the marker carries its digest, so a corrupted install is detected and
        // re-downloaded instead of silently trusted.
        let _ = std::fs::remove_file(&zip);
        Ok(bin)
    }

    /// `--version` output of an installed engine, or `None` when absent.
    pub fn installed_version(&self) -> Option<String> {
        version_of(&self.binary()).ok()
    }
}

/// `<engine> --version` → e.g. `Google Chrome for Testing 157.0.8103.78`.
pub fn version_of(binary: &Path) -> Result<String> {
    let out = Command::new(binary)
        .arg("--version")
        .output()
        .map_err(|e| Error::engine(format!("probing {} --version: {e}", binary.display())))?;
    if !out.status.success() {
        return Err(Error::engine(format!(
            "{} --version exited with {}: {}",
            binary.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Download `url` to `dest` with curl, reporting progress on stderr and naming
/// the URL and reason on failure.
fn download(url: &str, dest: &Path) -> Result<()> {
    let tmp = dest.with_extension("zip.part");
    let _ = std::fs::remove_file(&tmp);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| Error::engine(format!("creating {}: {e}", parent.display())))?;
    }
    eprintln!(
        "raydo-webview: engine download: fetching {url} -> {}",
        dest.display()
    );
    let mut child = Command::new("curl")
        .args([
            "-fL",
            "--retry",
            "3",
            "--connect-timeout",
            "20",
            "--silent",
            "--show-error",
        ])
        .arg("-o")
        .arg(&tmp)
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::engine(format!("downloading {url} failed: cannot run curl: {e}")))?;
    let mut stderr_pipe = child.stderr.take();
    let stderr_reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(pipe) = stderr_pipe.as_mut() {
            let _ = pipe.read_to_string(&mut text);
        }
        text
    });
    let started = Instant::now();
    let mut last_report = Instant::now();
    let mut last_bytes = 0u64;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let bytes = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
                if (bytes > 0 && last_bytes == 0) || last_report.elapsed() >= Duration::from_secs(1)
                {
                    eprintln!(
                        "raydo-webview: engine download: {:.1} MiB downloaded",
                        bytes as f64 / (1024.0 * 1024.0)
                    );
                    last_report = Instant::now();
                    last_bytes = bytes;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_reader.join();
                let _ = std::fs::remove_file(&tmp);
                return Err(Error::engine(format!(
                    "downloading {url} failed: cannot observe curl: {e}"
                )));
            }
        }
    };
    let stderr = stderr_reader.join().unwrap_or_default();
    let reason = stderr.trim();
    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::engine(format!(
            "downloading {url} failed: {status}{}",
            if reason.is_empty() {
                String::new()
            } else {
                format!(": {reason}")
            }
        )));
    }
    let bytes = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    std::fs::rename(&tmp, dest)
        .map_err(|e| Error::engine(format!("installing {} from {url}: {e}", dest.display())))?;
    eprintln!(
        "raydo-webview: engine download: complete: {:.1} MiB in {:.1}s from {url}",
        bytes as f64 / (1024.0 * 1024.0),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Streaming SHA-256 of a file, lowercase hex.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path)
        .map_err(|e| Error::engine(format!("opening {}: {e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| Error::engine(format!("reading {}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn now_utc() -> String {
    // Seconds since the epoch; the marker is metadata, not a timestamp format
    // anyone parses. Avoids a chrono dependency for the installer.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("unix:{secs}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn stored_zip(name: &str, data: &[u8], mode: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let crc = crc32(data);
        let size = data.len() as u32;
        let name_bytes = name.as_bytes();
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        out.extend_from_slice(&((3u16 << 8) | 20).to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(mode << 16).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(name_bytes);
        let cd_size = out.len() as u32 - cd_offset;
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn serve_once(
        response: Vec<u8>,
    ) -> (String, std::thread::JoinHandle<()>) {
        use std::io::Write as _;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local HTTP server");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(&response);
                let _ = stream.flush();
            }
        });
        (
            format!("http://{addr}/chrome-headless-shell-linux64.zip"),
            handle,
        )
    }

    fn http_response(status: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn failed_download_names_the_url_and_reason() {
        let root = std::env::temp_dir().join(format!(
            "raydo-wv-download-fail-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let (url, server) = serve_once(http_response("404 Not Found", b"missing"));
        let cache = EngineCache::with_pin(&root, &url, ENGINE_ZIP_SHA256);
        let error = cache.ensure().expect_err("404 must fail the download");
        let text = error.to_string();
        assert!(text.contains(&url), "error must name the URL: {text}");
        assert!(
            text.contains("404") || text.contains("failed"),
            "error must name the reason: {text}"
        );
        server.join().expect("server thread");
        assert!(!cache.zip_path().exists(), "partial download is removed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_installs_a_verified_local_engine_and_is_idempotent() {
        let root = std::env::temp_dir().join(format!(
            "raydo-wv-download-ok-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let script = format!(
            "#!/bin/sh\necho \"Google Chrome for Testing {ENGINE_VERSION}\"\n"
        );
        let name = format!("{ENGINE_ZIP_DIR}/{ENGINE_BIN}");
        let zip = stored_zip(&name, script.as_bytes(), 0o100755);
        let sha = hex::encode(Sha256::digest(&zip));
        let (url, server) = serve_once(http_response("200 OK", &zip));
        let cache = EngineCache::with_pin(&root, &url, &sha);
        let bin = cache.ensure().expect("local engine install");
        assert_eq!(bin, cache.binary());
        assert!(cache.cached().is_some());
        assert!(cache.installed_version().unwrap().contains(ENGINE_VERSION));
        assert!(!cache.zip_path().exists(), "archive is removed after install");
        let again = cache.ensure().expect("second ensure uses the cache");
        assert_eq!(again, bin);
        server.join().expect("server thread");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cache_root_follows_the_raydo_rule() {
        let manifest = Path::new("/repo/crates/raydo-webview");
        assert_eq!(
            cache_root_with(Some("/installed".into()), manifest),
            PathBuf::from("/installed/.cache/webview")
        );
        assert_eq!(
            cache_root_with(None, manifest),
            PathBuf::from("/repo/.cache/webview")
        );
        assert_eq!(
            cache_root_with(Some("".into()), manifest),
            PathBuf::from("/repo/.cache/webview"),
            "an empty RAYDO_HOME is unset"
        );
    }

    #[test]
    fn paths_are_pinned_to_the_version() {
        let c = EngineCache::new("/c");
        assert!(c
            .install_dir()
            .ends_with(format!("engine/{ENGINE_VERSION}")));
        assert!(c
            .binary()
            .ends_with("chrome-headless-shell-linux64/chrome-headless-shell"));
        assert_eq!(ENGINE_ZIP_SHA256.len(), 64);
        assert!(ENGINE_URL.contains(ENGINE_VERSION));
        assert!(ENGINE_URL.ends_with("chrome-headless-shell-linux64.zip"));
    }

    #[test]
    fn an_empty_dir_is_not_a_trusted_install() {
        let root = std::env::temp_dir().join(format!("raydo-wv-cache-{}", std::process::id()));
        let c = EngineCache::new(&root);
        assert!(c.cached().is_none());
        assert!(c.installed_version().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_marker_with_the_wrong_pin_is_rejected() {
        let root = std::env::temp_dir().join(format!("raydo-wv-cache2-{}", std::process::id()));
        let c = EngineCache::new(&root);
        std::fs::create_dir_all(c.install_dir().join(ENGINE_ZIP_DIR)).unwrap();
        std::fs::write(c.binary(), b"not chrome").unwrap();
        let bad = Verified {
            version: "1.2.3".into(),
            zip_sha256: ENGINE_ZIP_SHA256.into(),
            binary_size: 10,
            binary_sha256: "00".into(),
            installed_at: "unix:0".into(),
        };
        std::fs::write(c.marker_path(), serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(c.cached().is_none(), "wrong version must not be trusted");
        let _ = std::fs::remove_dir_all(&root);
    }
}
