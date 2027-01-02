use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_parcel::Parcel;

use crate::error::{Result, ServiceError};
use crate::exception::{write_exception, write_no_exception, EX_SECURITY};
use crate::host::{CallResult, ServiceObject};
use crate::parcelable::{self, parceled_list_of};
use crate::pms::PmsState;
use crate::value::{Parcelable, Value};

/// Descriptor of `android.app.IUriGrantsManager`.
pub const DESCRIPTOR: &str = "android.app.IUriGrantsManager";

const TX_TAKE_PERSISTABLE: u32 = 1;
const TX_RELEASE_PERSISTABLE: u32 = 2;
const TX_GRANT_FROM_OWNER: u32 = 3;
const TX_GET_GRANTED: u32 = 4;
const TX_CLEAR_GRANTED: u32 = 5;
const TX_GET_URI_PERMISSIONS: u32 = 6;

const MODE_READ: i32 = 0x1;
const MODE_WRITE: i32 = 0x2;
const MODE_PERSISTABLE: i32 = 0x40;
const MODE_PREFIX: i32 = 0x80;
const INVALID_TIME: i64 = i64::MIN;

#[derive(Debug, Clone)]
struct UriGrant {
    uri: String,
    target_package: String,
    from_package: String,
    target_user_id: i32,
    mode_flags: i32,
    persistable: bool,
    prefix: bool,
    persisted_time: Option<i64>,
}

impl UriGrant {
    fn covers(&self, uri: &str) -> bool {
        self.uri == uri
            || (self.prefix
                && uri
                    .strip_prefix(self.uri.trim_end_matches('/'))
                    .is_some_and(|rest| rest.starts_with('/')))
    }
}

fn content_authority(uri: &str) -> Option<&str> {
    let authority = uri.strip_prefix("content://")?.split(['/', '?', '#']).next()?;
    Some(authority.rsplit_once('@').map_or(authority, |(_, name)| name))
}

/// Session URI permission grant table shared by `IUriGrantsManager` and the
/// session control ops.
#[derive(Debug, Default)]
pub struct UriGrantStore {
    grants: Vec<UriGrant>,
    persist_path: Option<PathBuf>,
}

impl UriGrantStore {
    /// Create an empty grant table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Load persisted grants and write later mutations back to `path`.
    pub fn attach_state_file(&mut self, path: PathBuf) -> std::io::Result<()> {
        match std::fs::read(&path) {
            Ok(bytes) => {
                let doc: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("URI grant state {} is not JSON: {error}", path.display()),
                    )
                })?;
                let mut grants = Vec::new();
                if let Some(items) = doc.as_array() {
                    for item in items {
                        let Some(uri) = item.get("uri").and_then(serde_json::Value::as_str) else {
                            continue;
                        };
                        let Some(target_package) = item
                            .get("target_package")
                            .and_then(serde_json::Value::as_str)
                        else {
                            continue;
                        };
                        grants.push(UriGrant {
                            uri: uri.to_string(),
                            target_package: target_package.to_string(),
                            from_package: item
                                .get("from_package")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            target_user_id: item
                                .get("target_user_id")
                                .and_then(serde_json::Value::as_i64)
                                .and_then(|value| i32::try_from(value).ok())
                                .unwrap_or(0),
                            mode_flags: item
                                .get("mode_flags")
                                .and_then(serde_json::Value::as_i64)
                                .and_then(|value| i32::try_from(value).ok())
                                .unwrap_or(0),
                            persistable: item
                                .get("persistable")
                                .and_then(serde_json::Value::as_bool)
                                .unwrap_or(false),
                            prefix: item
                                .get("prefix")
                                .and_then(serde_json::Value::as_bool)
                                .unwrap_or(false),
                            persisted_time: item
                                .get("persisted_time")
                                .and_then(serde_json::Value::as_i64),
                        });
                    }
                }
                self.grants = grants;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.persist_path = Some(path);
        Ok(())
    }

    fn persist_state(&self) {
        let Some(path) = self.persist_path.as_deref() else {
            return;
        };
        let items: Vec<serde_json::Value> = self
            .grants
            .iter()
            .map(|grant| {
                serde_json::json!({
                    "uri": grant.uri,
                    "target_package": grant.target_package,
                    "from_package": grant.from_package,
                    "target_user_id": grant.target_user_id,
                    "mode_flags": grant.mode_flags,
                    "persistable": grant.persistable,
                    "prefix": grant.prefix,
                    "persisted_time": grant.persisted_time,
                })
            })
            .collect();
        if let Ok(bytes) = serde_json::to_vec(&items) {
            if let Err(error) = std::fs::write(path, bytes) {
                eprintln!(
                    "raydo: write URI grant state {}: {error}",
                    path.display()
                );
            }
        }
    }

    /// Record a grant from `from_package` to `target_package`.
    pub fn grant(
        &mut self,
        uri: String,
        target_package: String,
        from_package: String,
        target_user_id: i32,
        mode: i32,
    ) {
        let mode_flags = mode & (MODE_READ | MODE_WRITE);
        let persistable = mode & MODE_PERSISTABLE != 0;
        let prefix = mode & MODE_PREFIX != 0;
        if let Some(existing) = self.grants.iter_mut().find(|grant| {
            grant.uri == uri
                && grant.target_package == target_package
                && grant.target_user_id == target_user_id
        }) {
            existing.mode_flags |= mode_flags;
            existing.persistable |= persistable;
            existing.prefix |= prefix;
            existing.from_package = from_package;
        } else if mode_flags != 0 || persistable {
            self.grants.push(UriGrant {
                uri,
                target_package,
                from_package,
                target_user_id,
                mode_flags,
                persistable,
                prefix,
                persisted_time: None,
            });
        }
        self.persist_state();
    }

    /// Answer `IActivityManager.checkUriPermission` for `uid`: root and system
    /// are granted everything, other uids need a matching grant for `package`.
    #[must_use]
    pub fn check(
        &self,
        uid: i32,
        package: Option<&str>,
        uri: &str,
        mode_flags: i32,
        user_id: i32,
    ) -> i32 {
        if uid == 0 || uid == i32::try_from(crate::permissions::SYSTEM_UID).unwrap_or(1000) {
            return crate::permissions::PERMISSION_GRANTED;
        }
        if package.is_none() || uri.is_empty() {
            return crate::permissions::PERMISSION_DENIED;
        }
        let requested = mode_flags & (MODE_READ | MODE_WRITE);
        if requested == 0 {
            return crate::permissions::PERMISSION_DENIED;
        }
        let granted = self.grants.iter().any(|grant| {
            grant.covers(uri)
                && grant.target_user_id == user_id
                && Some(grant.target_package.as_str()) == package
                && (grant.mode_flags & requested) == requested
        });
        if granted {
            crate::permissions::PERMISSION_GRANTED
        } else {
            crate::permissions::PERMISSION_DENIED
        }
    }

    /// `UriGrantsManagerService.checkAuthorityGrants`: any live grant for a URI
    /// of `authority` lets `package` open a provider that is not exported.
    #[must_use]
    pub fn holds_authority(&self, package: &str, authority: &str) -> bool {
        self.grants.iter().any(|grant| {
            grant.target_package == package
                && grant.mode_flags != 0
                && content_authority(&grant.uri) == Some(authority)
        })
    }

    /// Remove `mode_flags` from grants for `uri`. A `None` target package
    /// revokes matching grants for every package.
    pub fn revoke(
        &mut self,
        target_package: Option<&str>,
        uri: &str,
        user_id: i32,
        mode_flags: i32,
    ) {
        let requested = mode_flags & (MODE_READ | MODE_WRITE);
        if requested == 0 || uri.is_empty() {
            return;
        }
        for grant in &mut self.grants {
            if grant.uri == uri
                && grant.target_user_id == user_id
                && target_package.is_none_or(|package| grant.target_package == package)
            {
                grant.mode_flags &= !requested;
            }
        }
        self.grants
            .retain(|grant| grant.mode_flags != 0 || grant.persistable);
        self.persist_state();
    }
}

/// `android.app.IUriGrantsManager`: URI permission grants held in memory for
/// the session.
pub struct UriGrantsService {
    pms: Arc<Mutex<PmsState>>,
    store: Arc<Mutex<UriGrantStore>>,
}

impl UriGrantsService {
    /// Create the service over the session's package table.
    #[must_use]
    pub fn new(pms: Arc<Mutex<PmsState>>) -> Self {
        Self {
            pms,
            store: Arc::new(Mutex::new(UriGrantStore::new())),
        }
    }

    /// Create the service over an existing grant table.
    #[must_use]
    pub fn with_store(pms: Arc<Mutex<PmsState>>, store: Arc<Mutex<UriGrantStore>>) -> Self {
        Self { pms, store }
    }

    /// The session grant table.
    #[must_use]
    pub fn store(&self) -> Arc<Mutex<UriGrantStore>> {
        Arc::clone(&self.store)
    }

    fn package_for_uid(&self, uid: i32) -> Option<String> {
        self.pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .name_for_uid(uid)
    }

    fn caller_package(&self) -> Option<String> {
        let uid = i32::try_from(raydo_parcel::calling_uid()).ok()?;
        self.package_for_uid(uid)
    }

    fn resolve_target_package(&self, to_package: Option<String>) -> Result<String> {
        if let Some(package) = to_package {
            if !package.is_empty() {
                return Ok(package);
            }
        }
        self.caller_package().ok_or_else(|| ServiceError::Android {
            code: EX_SECURITY,
            message: "caller is not an installed package".into(),
        })
    }

    fn write_uri_permission_item(grant: &UriGrant) -> Value {
        let uri = Parcelable::ordered(
            "android.net.Uri",
            vec![Value::Int(1), Value::Str8(Some(grant.uri.clone()))],
        );
        Value::Parcelable(Parcelable::ordered(
            "android.content.UriPermission",
            vec![
                Value::NamedParcelable(uri),
                Value::Int(grant.mode_flags),
                Value::Long(grant.persisted_time.unwrap_or(INVALID_TIME)),
            ],
        ))
    }

    fn write_granted_item(grant: &UriGrant) -> Value {
        let uri = Parcelable::ordered(
            "android.net.Uri",
            vec![Value::Int(1), Value::Str8(Some(grant.uri.clone()))],
        );
        Value::Parcelable(Parcelable::ordered(
            "android.app.GrantedUriPermission",
            vec![
                Value::NamedParcelable(uri),
                Value::Str(Some(grant.target_package.clone())),
            ],
        ))
    }

    fn write_slice(&self, reply: &mut Parcel, items: Vec<Value>) -> Result<()> {
        write_no_exception(reply);
        reply.write_int32(1);
        parcelable::write_payload(reply, &parceled_list_of(items))?;
        Ok(())
    }

    fn handle_take(
        &mut self,
        uri: Option<String>,
        mode_flags: i32,
        to_package: Option<String>,
        user_id: i32,
        reply: &mut Parcel,
    ) -> Result<()> {
        let Some(uri) = uri else {
            write_exception(reply, EX_SECURITY, "No persistable URI permission for null uri")?;
            return Ok(());
        };
        let target = match self.resolve_target_package(to_package) {
            Ok(package) => package,
            Err(error) => {
                write_exception(reply, EX_SECURITY, &error.to_string())?;
                return Ok(());
            }
        };
        let requested = mode_flags & (MODE_READ | MODE_WRITE);
        let mut store = self
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matching = store.grants.iter_mut().find(|grant| {
            grant.uri == uri
                && grant.target_package == target
                && grant.target_user_id == user_id
                && grant.persistable
                && (grant.mode_flags & requested) == requested
                && requested != 0
        });
        let Some(grant) = matching else {
            write_exception(
                reply,
                EX_SECURITY,
                &format!("No persistable permission grants found for {target} and {uri}"),
            )?;
            return Ok(());
        };
        if grant.persisted_time.is_none() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            grant.persisted_time = Some(now);
        }
        store.persist_state();
        write_no_exception(reply);
        Ok(())
    }

    fn handle_release(
        &mut self,
        uri: Option<String>,
        mode_flags: i32,
        to_package: Option<String>,
        user_id: i32,
        reply: &mut Parcel,
    ) -> Result<()> {
        let Some(uri) = uri else {
            write_exception(reply, EX_SECURITY, "No persistable URI permission for null uri")?;
            return Ok(());
        };
        let target = match self.resolve_target_package(to_package) {
            Ok(package) => package,
            Err(error) => {
                write_exception(reply, EX_SECURITY, &error.to_string())?;
                return Ok(());
            }
        };
        let requested = mode_flags & (MODE_READ | MODE_WRITE);
        let mut store = self
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(index) = store.grants.iter().position(|grant| {
            grant.uri == uri
                && grant.target_package == target
                && grant.target_user_id == user_id
                && grant.persisted_time.is_some()
                && (grant.mode_flags & requested) == requested
                && requested != 0
        }) else {
            write_exception(
                reply,
                EX_SECURITY,
                &format!("No persistable permission grants found for {target} and {uri}"),
            )?;
            return Ok(());
        };
        store.grants[index].persisted_time = None;
        store.grants[index].persistable = false;
        store.persist_state();
        write_no_exception(reply);
        Ok(())
    }
}

fn read_typed_uri(data: &mut Parcel) -> Result<Option<String>> {
    if data.read_int32()? == 0 {
        return Ok(None);
    }
    let payload = parcelable::read_payload("android.net.Uri", data)?;
    Ok(payload
        .field(1)
        .and_then(Value::as_str)
        .map(str::to_string))
}

fn read_string(data: &mut Parcel) -> Result<Option<String>> {
    Ok(data.read_string16()?)
}

impl ServiceObject for UriGrantsService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != DESCRIPTOR {
            return Ok(false);
        }
        match code {
            TX_TAKE_PERSISTABLE => {
                let uri = read_typed_uri(data)?;
                let mode_flags = data.read_int32()?;
                let to_package = read_string(data)?;
                let user_id = data.read_int32()?;
                self.handle_take(uri, mode_flags, to_package, user_id, reply)?;
                Ok(true)
            }
            TX_RELEASE_PERSISTABLE => {
                let uri = read_typed_uri(data)?;
                let mode_flags = data.read_int32()?;
                let to_package = read_string(data)?;
                let user_id = data.read_int32()?;
                self.handle_release(uri, mode_flags, to_package, user_id, reply)?;
                Ok(true)
            }
            TX_GRANT_FROM_OWNER => {
                let _owner = data.read_strong_binder()?;
                let from_uid = data.read_int32()?;
                let target_pkg = read_string(data)?.unwrap_or_default();
                let uri = read_typed_uri(data)?;
                let mode = data.read_int32()?;
                let _source_user_id = data.read_int32()?;
                let target_user_id = data.read_int32()?;
                if let Some(uri) = uri {
                    let from_package = self.package_for_uid(from_uid).unwrap_or_default();
                    self.store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .grant(
                            uri,
                            target_pkg,
                            from_package,
                            target_user_id,
                            mode,
                        );
                }
                write_no_exception(reply);
                Ok(true)
            }
            TX_GET_GRANTED => {
                let package = read_string(data)?;
                let user_id = data.read_int32()?;
                let items = self
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .grants
                    .iter()
                    .filter(|grant| grant.target_user_id == user_id)
                    .filter(|grant| {
                        package
                            .as_deref()
                            .is_none_or(|name| grant.target_package == name)
                    })
                    .map(UriGrantsService::write_granted_item)
                    .collect();
                self.write_slice(reply, items)?;
                Ok(true)
            }
            TX_CLEAR_GRANTED => {
                let package = read_string(data)?;
                let user_id = data.read_int32()?;
                let mut store = self
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                store.grants.retain(|grant| {
                    grant.target_user_id != user_id
                        || package
                            .as_deref()
                            .is_some_and(|name| grant.target_package != name)
                });
                store.persist_state();
                write_no_exception(reply);
                Ok(true)
            }
            TX_GET_URI_PERMISSIONS => {
                let package = read_string(data)?.unwrap_or_default();
                let incoming = data.read_int32()? != 0;
                let persisted_only = data.read_int32()? != 0;
                let items = self
                    .store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .grants
                    .iter()
                    .filter(|grant| {
                        if incoming {
                            grant.target_package == package
                        } else {
                            grant.from_package == package
                        }
                    })
                    .filter(|grant| !persisted_only || grant.persisted_time.is_some())
                    .map(UriGrantsService::write_uri_permission_item)
                    .collect();
                self.write_slice(reply, items)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_grants_reload_from_state_file() {
        let dir = std::env::temp_dir().join(format!(
            "raydo-uri-grants-test-{}-{}",
            std::process::id(),
            crate::intents::now_ms()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("grants.json");
        let mut store = UriGrantStore::new();
        store.attach_state_file(path.clone()).expect("attach");
        store.grant(
            "content://com.android.externalstorage.documents/tree/primary%3AMusic".into(),
            "org.example.app".into(),
            "com.android.externalstorage".into(),
            0,
            MODE_READ | MODE_WRITE | MODE_PERSISTABLE,
        );
        let mut reloaded = UriGrantStore::new();
        reloaded.attach_state_file(path).expect("reload");
        assert_eq!(reloaded.grants.len(), 1);
        assert_eq!(
            reloaded.grants[0].uri,
            "content://com.android.externalstorage.documents/tree/primary%3AMusic"
        );
        assert_eq!(reloaded.grants[0].target_package, "org.example.app");
        assert_eq!(reloaded.grants[0].mode_flags, MODE_READ | MODE_WRITE);
        assert!(reloaded.grants[0].persistable);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_grant_opens_its_authority_and_a_prefix_grant_its_children() {
        let mut store = UriGrantStore::new();
        let mut grant = |uri: &str, mode| {
            store.grant(uri.into(), "org.example.app".into(), String::new(), 0, mode);
        };
        grant("content://one.example.com/a", MODE_READ);
        grant("content://0@two.example.com/tree", MODE_READ | MODE_PREFIX);
        assert!(store.holds_authority("org.example.app", "one.example.com"));
        assert!(store.holds_authority("org.example.app", "two.example.com"));
        assert!(!store.holds_authority("org.example.app", "one"));
        assert!(!store.holds_authority("org.example.other", "one.example.com"));
        let check = |uri| store.check(10_100, Some("org.example.app"), uri, MODE_READ, 0) == 0;
        assert!(check("content://0@two.example.com/tree/child"));
        assert!(!check("content://0@two.example.com/treehouse"));
        assert!(!check("content://one.example.com/a/child"));
    }
}
