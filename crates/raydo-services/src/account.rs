//! `IAccountManager` shared account state and the bound authenticator protocol.
//!
//! Accounts live for the lifetime of a Session, outside any guest process, so
//! an app restart sees the same user data, tokens, passwords and visibility.
//! Ownership follows API 34 `AccountManagerService`: an app manages an account
//! type only when it declares an `android.accounts.AccountAuthenticator`
//! service for that type.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use raydo_parcel::{BinderId, Parcel};

use crate::error::{Result, ServiceError};
use crate::exception::{
    EX_BAD_PARCELABLE, EX_ILLEGAL_ARGUMENT, EX_NULL_POINTER, EX_SECURITY,
};
use crate::host::{CallResult, NodeRegistrar, PendingDelivery, ServiceObject, UnsupportedNote};
use crate::pms::{MetaDataValue, PmsState};
use crate::value::{Bundle, DynamicValue, Parcelable, Value};

/// Descriptor of `IAccountManager`.
pub const ACCOUNT_MANAGER_DESCRIPTOR: &str = "android.accounts.IAccountManager";
/// Descriptor of `IAccountAuthenticator`.
pub const ACCOUNT_AUTHENTICATOR_DESCRIPTOR: &str = "android.accounts.IAccountAuthenticator";
/// Descriptor of `IAccountAuthenticatorResponse`.
pub const ACCOUNT_AUTHENTICATOR_RESPONSE_DESCRIPTOR: &str =
    "android.accounts.IAccountAuthenticatorResponse";
/// Descriptor of `IAccountManagerResponse`.
pub const ACCOUNT_MANAGER_RESPONSE_DESCRIPTOR: &str = "android.accounts.IAccountManagerResponse";

const AUTHENTICATOR_META_DATA: &str = "android.accounts.AccountAuthenticator";
const ACTION_AUTHENTICATOR_INTENT: &str = "android.accounts.AccountAuthenticator";
const LOGIN_ACCOUNTS_CHANGED_ACTION: &str = "android.accounts.LOGIN_ACCOUNTS_CHANGED";
const ACTION_ACCOUNT_REMOVED: &str = "android.accounts.action.ACCOUNT_REMOVED";
const ACTION_VISIBLE_ACCOUNTS_CHANGED: &str = "android.accounts.action.VISIBLE_ACCOUNTS_CHANGED";

const KEY_ACCOUNT_NAME: &str = "authAccount";
const KEY_ACCOUNT_TYPE: &str = "accountType";
const KEY_ACCOUNT_ACCESS_ID: &str = "accountAccessId";
const KEY_AUTHTOKEN: &str = "authtoken";
const KEY_INTENT: &str = "intent";
const KEY_ACCOUNTS: &str = "accounts";
const KEY_AUTH_TOKEN_LABEL: &str = "authTokenLabelKey";
const KEY_BOOLEAN_RESULT: &str = "booleanResult";
const KEY_ERROR_CODE: &str = "errorCode";
const KEY_ERROR_MESSAGE: &str = "errorMessage";
const KEY_CALLER_UID: &str = "callerUid";
const KEY_CALLER_PID: &str = "callerPid";
const KEY_ANDROID_PACKAGE_NAME: &str = "androidPackageName";
const KEY_NOTIFY_ON_FAILURE: &str = "notifyOnAuthFailure";
const KEY_LAST_AUTHENTICATED_TIME: &str = "lastAuthenticatedTime";
const KEY_LEGACY_VISIBLE: &str = "android:accounts:key_legacy_visible";
const KEY_LEGACY_NOT_VISIBLE: &str = "android:accounts:key_legacy_not_visible";
const ACCOUNT_ACCESS_TOKEN_TYPE: &str =
    "com.android.AccountManager.ACCOUNT_ACCESS_TOKEN_TYPE";

const EXTRAS_ACCOUNT: &str = "account";
const EXTRAS_AUTH_TOKEN_TYPE: &str = "authTokenType";
const EXTRAS_REQUESTING_UID: &str = "requestingUid";
const GRANT_CREDENTIALS_PERMISSION_CLASS: &str = "android.accounts.GrantCredentialsPermissionActivity";

const VISIBILITY_UNDEFINED: i32 = 0;
const VISIBILITY_VISIBLE: i32 = 1;
const VISIBILITY_USER_MANAGED_VISIBLE: i32 = 2;
const VISIBILITY_NOT_VISIBLE: i32 = 3;
const VISIBILITY_USER_MANAGED_NOT_VISIBLE: i32 = 4;

const ERROR_CODE_REMOTE_EXCEPTION: i32 = 1;
const ERROR_CODE_INVALID_RESPONSE: i32 = 5;
const ERROR_CODE_BAD_ARGUMENTS: i32 = 7;

const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;
const FLAG_RECEIVER_REGISTERED_ONLY: i32 = 0x4000_0000;
const FLAG_RECEIVER_INCLUDE_BACKGROUND: i32 = 0x0100_0000;
const FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT: i32 = 0x0400_0000;

const SCHEDULE_CREATE_SERVICE: u32 = 3;
const SCHEDULE_BIND_SERVICE: u32 = 11;
const PROCESS_STATE_TOP: i32 = 2;
const USER_SYSTEM: u32 = 0;

/// One installed authenticator read from a service's meta-data XML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authenticator {
    /// Account type this service manages.
    pub account_type: String,
    /// Package that owns the service.
    pub package: String,
    /// Fully qualified service class.
    pub class: String,
    /// Owning package uid.
    pub uid: i32,
    /// `AuthenticatorDescription.labelId`.
    pub label_id: i32,
    /// `AuthenticatorDescription.iconId`.
    pub icon_id: i32,
    /// `AuthenticatorDescription.smallIconId`.
    pub small_icon_id: i32,
    /// `AuthenticatorDescription.accountPreferencesId`.
    pub account_preferences_id: i32,
    /// `AuthenticatorDescription.customTokens`.
    pub custom_tokens: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AccountKey {
    name: String,
    kind: String,
    access_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AccountEntry {
    key: AccountKey,
    password: Option<String>,
    user_data: BTreeMap<String, String>,
    tokens: BTreeMap<String, String>,
    previous_name: Option<String>,
    visibility: BTreeMap<String, i32>,
    last_authenticated_time: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PermissionGrant {
    account: AccountKey,
    auth_token_type: Option<String>,
    uid: u32,
}

#[derive(Debug, Clone)]
enum SessionKind {
    AddAccount {
        auth_token_type: Option<String>,
        required_features: Option<Vec<Option<String>>>,
        options: Option<Bundle>,
    },
    ConfirmCredentials {
        account: AccountKey,
        options: Option<Bundle>,
    },
    UpdateCredentials {
        account: AccountKey,
        auth_token_type: Option<String>,
        options: Option<Bundle>,
    },
    GetAuthToken {
        account: AccountKey,
        auth_token_type: String,
        options: Option<Bundle>,
        granted: bool,
    },
    GetAuthTokenLabel {
        auth_token_type: String,
    },
    EditProperties {
        account_type: String,
    },
    HasFeatures {
        account: AccountKey,
        features: Option<Vec<Option<String>>>,
    },
    RemoveAccount {
        account: AccountKey,
    },
    IsCredentialsUpdateSuggested {
        account: AccountKey,
        status_token: String,
    },
    FeaturesList {
        features: Option<Vec<Option<String>>>,
        accounts: Vec<AccountKey>,
        current: usize,
        matched: Vec<AccountKey>,
        get_one: bool,
    },
}

#[derive(Debug, Clone)]
struct AuthSession {
    id: u64,
    account_type: String,
    response_node: BinderId,
    response_binder: Option<BinderId>,
    token: BinderId,
    service_binder: Option<BinderId>,
    bind_sent: bool,
    closed: bool,
    expect_activity_launch: bool,
    strip_auth_token: bool,
    auth_details_required: bool,
    update_last_authenticated: bool,
    account_name: Option<String>,
    caller_uid: u32,
    kind: SessionKind,
    service_package: String,
    service_class: String,
    custom_tokens: bool,
    bind_seq: i64,
}

/// Outcome of a `publishService` reply owned by an account authenticator.
#[derive(Debug, Default)]
pub struct AccountPublishOutcome {
    /// Authenticator request deliveries.
    pub deliveries: Vec<PendingDelivery>,
    /// Broadcasts the session queued.
    pub broadcasts: Vec<crate::ams::IntentFacts>,
    /// Binders to retain.
    pub retained: Vec<BinderId>,
    /// Binders to release.
    pub released: Vec<BinderId>,
    /// Dynamic host nodes to drop.
    pub drop_nodes: Vec<BinderId>,
    /// Whether the token belonged to an account authenticator bind.
    pub owned: bool,
}

/// Shared account state of one Session.
impl std::fmt::Debug for AccountState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountState")
            .field("accounts", &self.accounts.len())
            .field("grants", &self.grants.len())
            .finish()
    }
}

pub struct AccountState {
    pms: Arc<Mutex<PmsState>>,
    nodes: NodeRegistrar,
    accounts: Vec<AccountEntry>,
    grants: Vec<PermissionGrant>,
    authenticators: Vec<Authenticator>,
    authenticators_loaded: bool,
    next_id: u64,
    next_bind_seq: i64,
    sessions: BTreeMap<u64, AuthSession>,
    app_threads: BTreeMap<String, u64>,
    listeners: BTreeMap<(Option<String>, String), u32>,
    deliveries: Vec<PendingDelivery>,
    broadcasts: Vec<crate::ams::IntentFacts>,
    retained: Vec<BinderId>,
    released: Vec<BinderId>,
    unsupported: Vec<UnsupportedNote>,
    spawn_requests: Vec<(String, String)>,
    stale_nodes: Vec<BinderId>,
    added_accounts: Vec<(String, String)>,
    persist_path: Option<PathBuf>,
}

impl AccountState {
    /// Create session account state over the package table and node factory.
    #[must_use]
    pub fn new(pms: Arc<Mutex<PmsState>>, nodes: NodeRegistrar) -> Self {
        Self {
            pms,
            nodes,
            accounts: Vec::new(),
            grants: Vec::new(),
            authenticators: Vec::new(),
            authenticators_loaded: false,
            next_id: 1,
            next_bind_seq: 1,
            sessions: BTreeMap::new(),
            app_threads: BTreeMap::new(),
            listeners: BTreeMap::new(),
            deliveries: Vec::new(),
            broadcasts: Vec::new(),
            retained: Vec::new(),
            released: Vec::new(),
            unsupported: Vec::new(),
            spawn_requests: Vec::new(),
            stale_nodes: Vec::new(),
            added_accounts: Vec::new(),
            persist_path: None,
        }
    }

    /// Load accounts saved for this Session and write every later change back.
    pub fn attach_state_file(&mut self, path: PathBuf) -> std::io::Result<()> {
        match std::fs::read(&path) {
            Ok(bytes) => {
                let doc: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("account state {} is not JSON: {error}", path.display()),
                    )
                })?;
                let mut accounts = Vec::new();
                if let Some(items) = doc.get("accounts").and_then(serde_json::Value::as_array) {
                    for item in items {
                        let Some(name) = item.get("name").and_then(serde_json::Value::as_str) else {
                            continue;
                        };
                        let Some(kind) = item.get("type").and_then(serde_json::Value::as_str) else {
                            continue;
                        };
                        let map_strings = |key: &str| {
                            item.get(key)
                                .and_then(serde_json::Value::as_object)
                                .map(|map| {
                                    map.iter()
                                        .filter_map(|(name, value)| {
                                            value
                                                .as_str()
                                                .map(|value| (name.clone(), value.to_string()))
                                        })
                                        .collect::<BTreeMap<_, _>>()
                                })
                                .unwrap_or_default()
                        };
                        let visibility = item
                            .get("visibility")
                            .and_then(serde_json::Value::as_object)
                            .map(|map| {
                                map.iter()
                                    .filter_map(|(package, value)| {
                                        value
                                            .as_i64()
                                            .and_then(|value| i32::try_from(value).ok())
                                            .map(|value| (package.clone(), value))
                                    })
                                    .collect::<BTreeMap<_, _>>()
                            })
                            .unwrap_or_default();
                        accounts.push(AccountEntry {
                            key: AccountKey {
                                name: name.to_string(),
                                kind: kind.to_string(),
                                access_id: item
                                    .get("access_id")
                                    .and_then(serde_json::Value::as_str)
                                    .map(str::to_string),
                            },
                            password: item
                                .get("password")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string),
                            user_data: map_strings("user_data"),
                            tokens: map_strings("tokens"),
                            previous_name: item
                                .get("previous_name")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string),
                            visibility,
                            last_authenticated_time: item
                                .get("last_authenticated_time")
                                .and_then(serde_json::Value::as_i64)
                                .unwrap_or(0),
                        });
                    }
                }
                let mut grants = Vec::new();
                if let Some(items) = doc.get("grants").and_then(serde_json::Value::as_array) {
                    for item in items {
                        let (Some(name), Some(kind)) = (
                            item.get("name").and_then(serde_json::Value::as_str),
                            item.get("type").and_then(serde_json::Value::as_str),
                        ) else {
                            continue;
                        };
                        let Some(uid) = item
                            .get("uid")
                            .and_then(serde_json::Value::as_u64)
                            .and_then(|uid| u32::try_from(uid).ok())
                        else {
                            continue;
                        };
                        grants.push(PermissionGrant {
                            account: AccountKey {
                                name: name.to_string(),
                                kind: kind.to_string(),
                                access_id: item
                                    .get("access_id")
                                    .and_then(serde_json::Value::as_str)
                                    .map(str::to_string),
                            },
                            auth_token_type: item
                                .get("auth_token_type")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string),
                            uid,
                        });
                    }
                }
                self.accounts = accounts;
                self.grants = grants;
                self.next_id = doc
                    .get("next_id")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(1)
                    .max(1);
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
        let accounts = self
            .accounts
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "name": entry.key.name,
                    "type": entry.key.kind,
                    "access_id": entry.key.access_id,
                    "password": entry.password,
                    "user_data": entry.user_data,
                    "tokens": entry.tokens,
                    "previous_name": entry.previous_name,
                    "visibility": entry.visibility,
                    "last_authenticated_time": entry.last_authenticated_time,
                })
            })
            .collect::<Vec<_>>();
        let grants = self
            .grants
            .iter()
            .map(|grant| {
                serde_json::json!({
                    "name": grant.account.name,
                    "type": grant.account.kind,
                    "access_id": grant.account.access_id,
                    "auth_token_type": grant.auth_token_type,
                    "uid": grant.uid,
                })
            })
            .collect::<Vec<_>>();
        let doc = serde_json::json!({
            "next_id": self.next_id,
            "accounts": accounts,
            "grants": grants,
        });
        if let Err(error) = serde_json::to_vec(&doc)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(path, bytes))
        {
            eprintln!("raydo-services: account state write {}: {error}", path.display());
        }
    }

    /// Remember the `IApplicationThread` an app process attached with.
    pub fn on_app_attached(&mut self, package: &str, thread: u64) -> Vec<PendingDelivery> {
        self.app_threads.insert(package.to_string(), thread);
        let pending: Vec<u64> = self
            .sessions
            .values()
            .filter(|session| {
                !session.bind_sent && session.service_package == package && !session.closed
            })
            .map(|session| session.id)
            .collect();
        let mut deliveries = Vec::new();
        for id in pending {
            deliveries.extend(self.queue_bind_deliveries(id, thread));
        }
        deliveries
    }

    /// Attach the primary app process when the transaction carried no package name.
    pub fn on_primary_app_attached(&mut self, thread: u64) -> Vec<PendingDelivery> {
        let package = self
            .pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .primary()
            .package
            .package_name
            .clone();
        self.on_app_attached(&package, thread)
    }

    /// Queue a process spawn for an authenticator package that is not attached.
    pub fn take_spawn_requests(&mut self) -> Vec<crate::ams::ProcessSpawnRequest> {
        std::mem::take(&mut self.spawn_requests)
            .into_iter()
            .map(|(package, class)| crate::ams::ProcessSpawnRequest {
                process_name: package.clone(),
                component: format!("{package}/{class}"),
                package,
                reason: "bindService".into(),
                isolated: false,
            })
            .collect()
    }

    /// Drain deliveries produced outside a transaction.
    pub fn take_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.deliveries)
    }

    /// Drain broadcasts queued by account operations.
    pub fn take_broadcasts(&mut self) -> Vec<crate::ams::IntentFacts> {
        std::mem::take(&mut self.broadcasts)
    }

    /// Drain binders the account state started holding.
    pub fn take_retained(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.retained)
    }

    /// Drain binders the account state dropped.
    pub fn take_released(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.released)
    }

    /// Drain non-fatal unsupported-API notes.
    pub fn take_unsupported(&mut self) -> Vec<UnsupportedNote> {
        std::mem::take(&mut self.unsupported)
    }

    /// Drain dynamic nodes the host must drop.
    pub fn take_stale_nodes(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.stale_nodes)
    }

    /// Whether `token` belongs to an in-flight account authenticator bind.
    #[must_use]
    pub fn owns_token(&self, token: u64) -> bool {
        self.sessions
            .values()
            .any(|session| !session.closed && session.token.0 == token)
    }

    /// Handle `IActivityManager.publishService` for an account authenticator bind.
    pub fn on_publish_service(&mut self, args: &[Value]) -> Result<AccountPublishOutcome> {
        let token = args
            .first()
            .and_then(Value::as_binder)
            .map(|b| b.0)
            .unwrap_or(0);
        let Some(session_id) = self
            .sessions
            .values()
            .find(|session| session.token.0 == token && !session.closed)
            .map(|session| session.id)
        else {
            return Ok(AccountPublishOutcome::default());
        };
        let service_binder = args
            .get(2)
            .and_then(Value::as_binder)
            .filter(|b| !b.is_null());
        let mut outcome = AccountPublishOutcome {
            owned: true,
            ..AccountPublishOutcome::default()
        };
        if let Some(binder) = service_binder {
            let previous = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.service_binder.replace(binder));
            match previous {
                Some(old) if old == binder => {}
                Some(old) => {
                    outcome.released.push(old);
                    outcome.retained.push(binder);
                }
                None => outcome.retained.push(binder),
            }
            if let Some(delivery) = self.build_authenticator_call(session_id) {
                outcome.deliveries.push(delivery);
            }
        } else {
            self.deliver_error(session_id, ERROR_CODE_REMOTE_EXCEPTION, "bind failure");
            let response_node = self
                .sessions
                .get(&session_id)
                .map(|session| session.response_node);
            if let Some(node) = response_node {
                outcome.drop_nodes.push(node);
            }
            self.close_session(session_id);
            outcome.drop_nodes.push(BinderId(token));
            outcome.deliveries.extend(self.take_deliveries());
            outcome.broadcasts.extend(self.take_broadcasts());
            outcome.retained.extend(self.take_retained());
            outcome.released.extend(self.take_released());
        }
        Ok(outcome)
    }

    fn load_authenticators(&mut self) -> Result<()> {
        if self.authenticators_loaded {
            return Ok(());
        }
        let packages = self
            .pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .packages
            .clone();
        let mut found = Vec::new();
        for package in packages {
            let package_name = package.package.package_name.clone();
            let uid = package.app.uid;
            let apk_path = package.apk_path.clone();
            for service in &package.services {
                let Some(entry) = service
                    .meta_data
                    .iter()
                    .find(|entry| entry.name == AUTHENTICATOR_META_DATA)
                else {
                    continue;
                };
                let MetaDataValue::Reference(resource_id) = entry.value else {
                    continue;
                };
                let Ok(apk) = crate::apk_facts::open_shared(&apk_path) else {
                    continue;
                };
                let Ok(Some(table)) = apk.resources() else {
                    continue;
                };
                let Some(path) = resolve_file_path(&table, resource_id) else {
                    continue;
                };
                let Some(bytes) = apk.entry_bytes(&path) else {
                    continue;
                };
                let Ok(document) = raydo_apk::axml::parse(&bytes) else {
                    continue;
                };
                if document.root.name != "account-authenticator" {
                    continue;
                }
                let root = &document.root;
                let Some(account_type) = string_attr(root, "accountType", &table) else {
                    continue;
                };
                let class = if service.name.starts_with('.') {
                    format!("{package_name}{}", service.name)
                } else if service.name.contains('.') {
                    service.name.clone()
                } else {
                    format!("{package_name}.{}", service.name)
                };
                found.push(Authenticator {
                    account_type,
                    package: package_name.clone(),
                    class,
                    uid,
                    label_id: resource_int_attr(root, "label"),
                    icon_id: resource_int_attr(root, "icon"),
                    small_icon_id: resource_int_attr(root, "smallIcon"),
                    account_preferences_id: resource_int_attr(root, "accountPreferences"),
                    custom_tokens: bool_attr(root, "customTokens", &table),
                });
            }
        }
        self.authenticators = found;
        self.authenticators_loaded = true;
        Ok(())
    }

    fn caller_packages(&self, uid: u32) -> Vec<String> {
        let Ok(uid) = i32::try_from(uid) else {
            return Vec::new();
        };
        self.pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .packages_for_uid(uid)
    }

    fn caller_package(&self, uid: u32) -> Option<String> {
        let packages = self.caller_packages(uid);
        let mut packages = packages.into_iter();
        let first = packages.next()?;
        let pms = self
            .pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut selected = first.clone();
        let mut oldest = pms
            .lookup(Some(&first))
            .map(|record| record.app.target_sdk)
            .unwrap_or(i32::MAX);
        for package in packages {
            let Some(record) = pms.lookup(Some(&package)) else {
                continue;
            };
            if record.app.target_sdk < oldest {
                oldest = record.app.target_sdk;
                selected = package;
            }
        }
        Some(selected)
    }

    fn package_uid(&self, package: &str) -> Option<i32> {
        self.pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .lookup(Some(package))
            .map(|record| record.app.uid)
    }

    fn package_exists(&self, package: &str) -> bool {
        self.package_uid(package).is_some()
    }

    fn check_package(&self, uid: u32, op_package: Option<&str>) -> Result<()> {
        let Some(package) = op_package.filter(|p| !p.is_empty()) else {
            return Ok(());
        };
        let packages = self.caller_packages(uid);
        if packages.iter().any(|p| p == package) || (packages.is_empty() && is_system_uid(uid)) {
            Ok(())
        } else {
            Err(android_error(
                EX_SECURITY,
                format!("Package {package} does not belong to uid {uid}"),
            ))
        }
    }

    fn signature_matches(&self, first_package: &str, second_package: &str) -> bool {
        if first_package == second_package {
            return true;
        }
        let pms = self
            .pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(first) = pms.lookup(Some(first_package)) else {
            return false;
        };
        let Some(second) = pms.lookup(Some(second_package)) else {
            return false;
        };
        crate::pms::compare_signatures(&first.package.signatures, &second.package.signatures)
            == crate::pms::SIGNATURE_MATCH
    }

    fn managed_types(&self, calling_uid: u32) -> Vec<String> {
        let caller_packages = self.caller_packages(calling_uid);
        let mut result = Vec::new();
        for auth in &self.authenticators {
            if result.contains(&auth.account_type) {
                continue;
            }
            if calling_uid == u32::try_from(auth.uid).unwrap_or(u32::MAX)
                || caller_packages
                    .iter()
                    .any(|package| self.signature_matches(package, &auth.package))
            {
                result.push(auth.account_type.clone());
            }
        }
        result
    }

    fn visible_types(&self) -> Vec<String> {
        let mut result = Vec::new();
        for auth in &self.authenticators {
            if !result.contains(&auth.account_type) {
                result.push(auth.account_type.clone());
            }
        }
        result
    }

    fn is_managed_by_caller(&self, account_type: &str, calling_uid: u32) -> bool {
        self.managed_types(calling_uid)
            .iter()
            .any(|kind| kind == account_type)
    }

    fn is_privileged(&self, uid: u32) -> bool {
        let Ok(uid_i32) = i32::try_from(uid) else {
            return false;
        };
        let pms = self
            .pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for package in pms.packages_for_uid(uid_i32) {
            if let Some(record) = pms.lookup(Some(&package)) {
                if record.app.private_flags & 0x8 != 0 {
                    return true;
                }
            }
        }
        false
    }

    fn check_permission(&self, uid: u32, permission: &str) -> bool {
        if is_system_uid(uid) || is_root_uid(uid) {
            return true;
        }
        let Ok(uid_i32) = i32::try_from(uid) else {
            return false;
        };
        let pms = self
            .pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(store) = pms.runtime_permissions.as_ref() {
            if store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .check_uid_permission(uid, permission)
                == crate::permissions::PERMISSION_GRANTED
            {
                return true;
            }
        }
        pms.packages_for_uid(uid_i32).iter().any(|package| {
            pms.lookup(Some(package)).is_some_and(|record| {
                record
                    .granted_permissions
                    .iter()
                    .any(|granted| granted == permission)
            })
        })
    }

    fn permission_is_granted(
        &self,
        account: &AccountKey,
        auth_token_type: Option<&str>,
        calling_uid: u32,
    ) -> bool {
        if is_system_uid(calling_uid) || self.is_privileged(calling_uid) {
            return true;
        }
        if self.is_managed_by_caller(&account.kind, calling_uid) {
            return true;
        }
        self.grants.iter().any(|grant| {
            grant.account.name == account.name
                && grant.account.kind == account.kind
                && grant.uid == calling_uid
                && match (grant.auth_token_type.as_deref(), auth_token_type) {
                    (None, _) | (Some(_), None) => true,
                    (Some(granted), Some(requested)) => granted == requested,
                }
        })
    }

    fn account_type_manages_contacts(&self, account_type: &str) -> bool {
        self.authenticators
            .iter()
            .find(|auth| auth.account_type == account_type)
            .is_some_and(|auth| self.check_permission(auth.uid as u32, "android.permission.WRITE_CONTACTS"))
    }

    fn resolve_visibility_for_package(&self, account: &AccountKey, package: &str) -> i32 {
        let Some(package_uid) = self.package_uid(package) else {
            return VISIBILITY_NOT_VISIBLE;
        };
        let package_uid = u32::try_from(package_uid).unwrap_or(u32::MAX);
        if is_system_uid(package_uid) {
            return VISIBILITY_VISIBLE;
        }
        let Some(auth) = self
            .authenticators
            .iter()
            .find(|auth| auth.account_type == account.kind)
        else {
            return VISIBILITY_USER_MANAGED_NOT_VISIBLE;
        };
        if package_uid == u32::try_from(auth.uid).unwrap_or(u32::MAX) {
            return VISIBILITY_VISIBLE;
        }
        let signature_match = self.signature_matches(package, &auth.package);
        if let Some(index) = self.account_index(account) {
            if let Some(value) = self.accounts[index].visibility.get(package) {
                if *value != VISIBILITY_UNDEFINED {
                    return *value;
                }
            }
        }
        let pre_o = self
            .pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .lookup(Some(package))
            .is_none_or(|record| record.app.target_sdk < 26);
        let privileged = self.is_privileged(package_uid)
            || self.check_permission(package_uid, "android.permission.GET_ACCOUNTS_PRIVILEGED");
        let legacy_eligible = signature_match
            || (pre_o && self.check_permission(package_uid, "android.permission.GET_ACCOUNTS"))
            || (self.check_permission(package_uid, "android.permission.READ_CONTACTS")
                && self.account_type_manages_contacts(&account.kind))
            || privileged;
        let legacy_key = if legacy_eligible {
            KEY_LEGACY_VISIBLE
        } else {
            KEY_LEGACY_NOT_VISIBLE
        };
        if let Some(index) = self.account_index(account) {
            if let Some(value) = self.accounts[index].visibility.get(legacy_key) {
                if *value != VISIBILITY_UNDEFINED {
                    return *value;
                }
            }
        }
        if legacy_eligible {
            VISIBILITY_USER_MANAGED_VISIBLE
        } else {
            VISIBILITY_USER_MANAGED_NOT_VISIBLE
        }
    }

    fn filtered_accounts(
        &self,
        account_type: Option<&str>,
        calling_uid: u32,
        calling_package: Option<&str>,
        include_managed_not_visible: bool,
    ) -> Vec<AccountKey> {
        let filter_package = calling_package
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .or_else(|| self.caller_package(calling_uid));
        let Some(filter_package) = filter_package else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in &self.accounts {
            if account_type.is_some_and(|kind| entry.key.kind != kind) {
                continue;
            }
            let visibility = self.resolve_visibility_for_package(&entry.key, &filter_package);
            if visibility == VISIBILITY_VISIBLE
                || visibility == VISIBILITY_USER_MANAGED_VISIBLE
                || (include_managed_not_visible
                    && visibility == VISIBILITY_USER_MANAGED_NOT_VISIBLE)
            {
                out.push(entry.key.clone());
            }
        }
        out
    }

    fn accounts_as_user_for_package(
        &self,
        account_type: Option<&str>,
        calling_uid: u32,
        calling_package: &str,
        package_uid: i32,
        op_package: &str,
        include_managed_not_visible: bool,
    ) -> Vec<AccountKey> {
        let managed = self.managed_types(calling_uid);
        let mut effective_uid = calling_uid;
        let mut effective_package = op_package.to_string();
        if package_uid != -1
            && (is_system_uid(calling_uid)
                || account_type.is_some_and(|kind| managed.iter().any(|m| m == kind)))
        {
            effective_uid = u32::try_from(package_uid).unwrap_or(calling_uid);
            effective_package = calling_package.to_string();
        }
        let visible_types = self.visible_types();
        if visible_types.is_empty() {
            return Vec::new();
        }
        let types: Vec<String> = match account_type {
            Some(kind) => {
                if !visible_types.iter().any(|visible| visible == kind) {
                    return Vec::new();
                }
                vec![kind.to_string()]
            }
            None => visible_types,
        };
        let mut out = Vec::new();
        for kind in types {
            out.extend(self.filtered_accounts(
                Some(&kind),
                effective_uid,
                Some(&effective_package),
                include_managed_not_visible,
            ));
        }
        out
    }

    fn account_index(&self, key: &AccountKey) -> Option<usize> {
        self.accounts
            .iter()
            .position(|entry| entry.key.name == key.name && entry.key.kind == key.kind)
    }

    fn account_exists(&self, key: &AccountKey) -> bool {
        self.account_index(key).is_some()
    }

    fn account_parcelable(entry: &AccountEntry) -> Parcelable {
        account_parcelable(
            &entry.key.name,
            &entry.key.kind,
            entry.key.access_id.as_deref(),
        )
    }

    fn queue_accounts_changed(&mut self) {
        let mut intent = crate::ams::IntentFacts::action(LOGIN_ACCOUNTS_CHANGED_ACTION);
        intent.flags =
            FLAG_RECEIVER_REGISTERED_ONLY_BEFORE_BOOT | FLAG_RECEIVER_INCLUDE_BACKGROUND;
        self.broadcasts.push(intent);
    }

    fn queue_visible_changed(&mut self, package: &str) {
        let mut intent = crate::ams::IntentFacts::action(ACTION_VISIBLE_ACCOUNTS_CHANGED);
        intent.package = Some(package.to_string());
        intent.flags = FLAG_RECEIVER_REGISTERED_ONLY;
        self.broadcasts.push(intent);
    }

    fn installed_packages(&self) -> Vec<String> {
        self.pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .packages
            .iter()
            .map(|package| package.package.package_name.clone())
            .collect()
    }

    fn visible_installed_packages(&self, account: &AccountKey) -> Vec<String> {
        self.installed_packages()
            .into_iter()
            .filter(|package| {
                is_visible(self.resolve_visibility_for_package(account, package))
            })
            .collect()
    }

    fn listener_packages(&self, account: &AccountKey) -> Vec<String> {
        self.listeners
            .iter()
            .filter(|((kind, _), count)| {
                **count > 0 && (kind.is_none() || kind.as_deref() == Some(account.kind.as_str()))
            })
            .map(|((_, package), _)| package.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn requesting_packages_with_visibility(
        &self,
        account: &AccountKey,
    ) -> Vec<(String, i32)> {
        self.listener_packages(account)
            .into_iter()
            .map(|package| {
                let visibility = self.resolve_visibility_for_package(account, &package);
                (package, visibility)
            })
            .collect()
    }

    fn queue_removed_for(&mut self, account: &AccountKey, packages: &[String]) {
        for package in packages {
            let mut intent = crate::ams::IntentFacts::action(ACTION_ACCOUNT_REMOVED);
            intent.flags = FLAG_RECEIVER_INCLUDE_BACKGROUND;
            intent.package = Some(package.clone());
            intent.extras.insert(
                KEY_ACCOUNT_NAME.to_string(),
                crate::ams::Extra::String(account.name.clone()),
            );
            intent.extras.insert(
                KEY_ACCOUNT_TYPE.to_string(),
                crate::ams::Extra::String(account.kind.clone()),
            );
            self.broadcasts.push(intent);
        }
    }

    fn notify_listeners_for_account(&mut self, account: &AccountKey) {
        let packages = self.listener_packages(account);
        for package in packages {
            let visibility = self.resolve_visibility_for_package(account, &package);
            if is_visible(visibility) {
                self.queue_visible_changed(&package);
            }
        }
    }

    fn notify_change(&mut self, account: &AccountKey) {
        self.notify_listeners_for_account(account);
        self.queue_accounts_changed();
    }

    fn add_account_internal(
        &mut self,
        key: &AccountKey,
        password: Option<String>,
        extras: Option<&Bundle>,
        visibility: Option<&[(String, i32)]>,
    ) -> bool {
        if key.name.chars().count() > 200 || key.kind.chars().count() > 200 {
            return false;
        }
        if self.account_index(key).is_some() || self.accounts.len() > 100 {
            return false;
        }
        let access_id = self.next_access_id();
        let mut user_data = BTreeMap::new();
        if let Some(extras) = extras {
            for (name, value) in &extras.entries {
                if let Some(text) = value.as_str() {
                    user_data.insert(name.clone(), text.to_string());
                }
            }
        }
        let mut stored_key = key.clone();
        stored_key.access_id = Some(access_id);
        let mut entry = AccountEntry {
            key: stored_key,
            password,
            user_data,
            tokens: BTreeMap::new(),
            previous_name: None,
            visibility: BTreeMap::new(),
            last_authenticated_time: 0,
        };
        if let Some(entries) = visibility {
            for (package, value) in entries {
                if special_visibility_key(package) || self.package_exists(package) {
                    entry.visibility.insert(package.clone(), *value);
                }
            }
        }
        let notification_key = entry.key.clone();
        self.accounts.push(entry);
        self.added_accounts
            .push((notification_key.name.clone(), notification_key.kind.clone()));
        self.notify_change(&notification_key);
        true
    }

    pub fn accounts_of_type(&self, account_type: &str) -> Vec<(String, String)> {
        self.accounts
            .iter()
            .filter(|entry| entry.key.kind == account_type)
            .map(|entry| (entry.key.name.clone(), entry.key.kind.clone()))
            .collect()
    }

    pub fn take_added_accounts(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.added_accounts)
    }

    fn next_access_id(&mut self) -> String {
        let id = self.next_id;
        self.next_id += 1;
        format!(
            "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
            id,
            (id >> 16) as u16,
            (id >> 4) & 0x0fff,
            id & 0x0fff,
            id.wrapping_mul(0x9e37_79b9)
        )
    }

    fn remove_account_internal(&mut self, account: &AccountKey) -> bool {
        let Some(idx) = self.account_index(account) else {
            return false;
        };
        let listener_packages = self
            .listener_packages(account)
            .into_iter()
            .filter(|package| {
                is_visible(self.resolve_visibility_for_package(account, package))
            })
            .collect::<Vec<_>>();
        let removed_packages = self.visible_installed_packages(account);
        let removed = self.accounts.remove(idx);
        for package in listener_packages {
            self.queue_visible_changed(&package);
        }
        self.queue_accounts_changed();
        self.queue_removed_for(&removed.key, &removed_packages);
        true
    }

    fn has_account_access_internal(&self, account: &AccountKey, uid: u32) -> bool {
        if is_system_uid(uid) || is_root_uid(uid) {
            return true;
        }
        let Some(package) = self.caller_package(uid) else {
            return false;
        };
        self.permission_is_granted(account, None, uid)
            || is_visible(self.resolve_visibility_for_package(account, &package))
    }

    pub fn account_accessible(&self, uid: u32, name: &str, kind: &str) -> bool {
        let key = AccountKey {
            name: name.to_string(),
            kind: kind.to_string(),
            access_id: None,
        };
        self.account_index(&key).is_some() && self.has_account_access_internal(&key, uid)
    }

    fn handle_call(
        &mut self,
        state: &Arc<Mutex<AccountState>>,
        method: &raydo_aidl::MethodInfo,
        args: &[Value],
    ) -> Result<Vec<Value>> {
        self.load_authenticators()?;
        let calling_uid = raydo_parcel::calling_uid();
        let calling_pid = raydo_parcel::calling_pid();
        match method.name.as_str() {
            "getPassword" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                if !self.is_managed_by_caller(&account.kind, calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot get secrets for accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let password = self
                    .account_index(&account)
                    .and_then(|idx| self.accounts[idx].password.clone());
                Ok(vec![Value::Str(password)])
            }
            "getUserData" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                let key = expect_string(args.get(1), "key cannot be null")?;
                if !self.is_managed_by_caller(&account.kind, calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot get user data for accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let value = self
                    .account_index(&account)
                    .and_then(|idx| self.accounts[idx].user_data.get(&key).cloned());
                Ok(vec![Value::Str(value)])
            }
            "getAuthenticatorTypes" => {
                let mut items = Vec::new();
                for auth in &self.authenticators {
                    items.push(Value::Parcelable(Parcelable::ordered(
                        "android.accounts.AuthenticatorDescription",
                        vec![
                            Value::Str(Some(auth.account_type.clone())),
                            Value::Str(Some(auth.package.clone())),
                            Value::Int(auth.label_id),
                            Value::Int(auth.icon_id),
                            Value::Int(auth.small_icon_id),
                            Value::Int(auth.account_preferences_id),
                            Value::Byte(i8::from(auth.custom_tokens)),
                        ],
                    )));
                }
                Ok(vec![Value::List(Some(items))])
            }
            "getAccountsForPackage" => {
                if !is_system_uid(calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "getAccountsForPackage() called from unauthorized uid {calling_uid} with uid={}",
                            args.get(1).and_then(Value::as_int).unwrap_or(-1)
                        ),
                    ));
                }
                let package = string_value(args.first());
                let package_uid = args.get(1).and_then(Value::as_int).unwrap_or(-1);
                let op_package = string_value(args.get(2)).unwrap_or_default();
                let Some(package) = package else {
                    return Ok(vec![accounts_reply(&[])]);
                };
                if !self.package_exists(&package) {
                    return Ok(vec![accounts_reply(&[])]);
                }
                let keys = self.accounts_as_user_for_package(
                    None,
                    calling_uid,
                    &package,
                    package_uid,
                    &op_package,
                    true,
                );
                Ok(vec![accounts_reply(&keys)])
            }
            "getAccountsByTypeForPackage" => {
                let kind = string_value(args.first());
                let package = string_value(args.get(1));
                let op_package = string_value(args.get(2)).unwrap_or_default();
                self.check_package(calling_uid, Some(&op_package))?;
                let Some(package) = package else {
                    return Ok(vec![accounts_reply(&[])]);
                };
                let Some(package_uid) = self.package_uid(&package) else {
                    return Ok(vec![accounts_reply(&[])]);
                };
                let managed = self.managed_types(calling_uid);
                if !is_system_uid(calling_uid)
                    && kind
                        .as_deref()
                        .is_some_and(|k| !managed.iter().any(|m| m == k))
                {
                    return Ok(vec![accounts_reply(&[])]);
                }
                let include_managed = is_system_uid(calling_uid) || kind.is_some();
                let keys = self.accounts_as_user_for_package(
                    kind.as_deref(),
                    calling_uid,
                    &package,
                    package_uid,
                    &op_package,
                    include_managed,
                );
                Ok(vec![accounts_reply(&keys)])
            }
            "getAccountsAsUser" => {
                let kind = string_value(args.first());
                let op_package = string_value(args.get(2)).unwrap_or_default();
                self.check_package(calling_uid, Some(&op_package))?;
                let keys = self.accounts_as_user_for_package(
                    kind.as_deref(),
                    calling_uid,
                    &op_package,
                    -1,
                    &op_package,
                    false,
                );
                Ok(vec![accounts_reply(&keys)])
            }
            "hasFeatures" => {
                let response = args.first().and_then(Value::as_binder);
                let account = expect_account(args.get(1), "account is null")?;
                let features = string_array_value(args.get(2));
                let op_package = string_value(args.get(4));
                self.check_package(calling_uid, op_package.as_deref())?;
                if !self.visible_types().iter().any(|kind| kind == &account.kind) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "caller uid {calling_uid} cannot access {} accounts",
                            account.kind
                        ),
                    ));
                }
                self.start_session(
                    state,
                    account.kind.clone(),
                    SessionKind::HasFeatures { account, features },
                    response,
                    false,
                    true,
                    false,
                    false,
                    None,
                )
            }
            "getAccountByTypeAndFeatures" => {
                let response = args.first().and_then(Value::as_binder);
                let account_type = expect_string(args.get(1), "accountType is null")?;
                let features = string_array_value(args.get(2));
                let op_package = string_value(args.get(3));
                self.check_package(calling_uid, op_package.as_deref())?;
                if features.as_ref().is_none_or(Vec::is_empty) {
                    let accounts = self.filtered_accounts(
                        Some(&account_type),
                        calling_uid,
                        op_package.as_deref(),
                        true,
                    );
                    self.deliver_get_one_accounts_result(response, &accounts);
                    return Ok(Vec::new());
                }
                let accounts = self.filtered_accounts(
                    Some(&account_type),
                    calling_uid,
                    op_package.as_deref(),
                    true,
                );
                if accounts.is_empty() {
                    self.deliver_get_one_accounts_result(response, &accounts);
                    return Ok(Vec::new());
                }
                self.start_session(
                    state,
                    account_type,
                    SessionKind::FeaturesList {
                        features,
                        accounts,
                        current: 0,
                        matched: Vec::new(),
                        get_one: true,
                    },
                    response,
                    false,
                    true,
                    false,
                    false,
                    None,
                )
            }
            "getAccountsByFeatures" => {
                let response = args.first().and_then(Value::as_binder);
                let account_type = expect_string(args.get(1), "accountType is null")?;
                let features = string_array_value(args.get(2));
                let op_package = string_value(args.get(3));
                self.check_package(calling_uid, op_package.as_deref())?;
                if !self.visible_types().iter().any(|kind| kind == &account_type) {
                    let bundle = accounts_bundle(&[]);
                    self.deliver_result(response, &bundle);
                    return Ok(Vec::new());
                }
                if features.as_ref().is_none_or(Vec::is_empty) {
                    let accounts = self.filtered_accounts(
                        Some(&account_type),
                        calling_uid,
                        op_package.as_deref(),
                        false,
                    );
                    let bundle = accounts_bundle(&accounts);
                    self.deliver_result(response, &bundle);
                    return Ok(Vec::new());
                }
                let accounts = self.filtered_accounts(
                    Some(&account_type),
                    calling_uid,
                    op_package.as_deref(),
                    false,
                );
                if accounts.is_empty() {
                    let bundle = accounts_bundle(&accounts);
                    self.deliver_result(response, &bundle);
                    return Ok(Vec::new());
                }
                self.start_session(
                    state,
                    account_type,
                    SessionKind::FeaturesList {
                        features,
                        accounts,
                        current: 0,
                        matched: Vec::new(),
                        get_one: false,
                    },
                    response,
                    false,
                    true,
                    false,
                    false,
                    None,
                )
            }
            "addAccountExplicitly" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                let op_package = string_value(args.get(3)).unwrap_or_default();
                if !self.is_managed_by_caller(&account.kind, calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid={calling_uid}, package={op_package} cannot explicitly add accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let password = string_value(args.get(1));
                let extras = typed_bundle(args.get(2));
                let added =
                    self.add_account_internal(&account, password, extras.as_ref(), None);
                Ok(vec![Value::Bool(added)])
            }
            "addAccountExplicitlyWithVisibility" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                let op_package = string_value(args.get(4)).unwrap_or_default();
                if !self.is_managed_by_caller(&account.kind, calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid={calling_uid}, package={op_package} cannot explicitly add accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let password = string_value(args.get(1));
                let extras = typed_bundle(args.get(2));
                let visibility = map_package_visibility(args.get(3));
                let added = self.add_account_internal(
                    &account,
                    password,
                    extras.as_ref(),
                    visibility.as_deref(),
                );
                Ok(vec![Value::Bool(added)])
            }
            "removeAccountAsUser" => {
                let response = args.first().and_then(Value::as_binder);
                let account = expect_account(args.get(1), "account cannot be null")?;
                let expect_activity_launch =
                    args.get(2).and_then(Value::as_bool).unwrap_or(false);
                if !self.is_managed_by_caller(&account.kind, calling_uid)
                    && !is_system_uid(calling_uid)
                {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot remove accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let account_name = account.name.clone();
                self.start_session(
                    state,
                    account.kind.clone(),
                    SessionKind::RemoveAccount { account },
                    response,
                    expect_activity_launch,
                    true,
                    false,
                    false,
                    Some(account_name),
                )
            }
            "removeAccountExplicitly" => {
                let Some(account) = read_account(args.first()) else {
                    return Ok(vec![Value::Bool(false)]);
                };
                if !self.is_managed_by_caller(&account.kind, calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot explicitly remove accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let removed = self.remove_account_internal(&account);
                Ok(vec![Value::Bool(removed)])
            }
            "invalidateAuthToken" => {
                let account_type = expect_string(args.first(), "accountType cannot be null")?;
                let token = expect_string(args.get(1), "authToken cannot be null")?;
                for entry in &mut self.accounts {
                    if entry.key.kind == account_type {
                        entry.tokens.retain(|_, value| value != &token);
                    }
                }
                Ok(Vec::new())
            }
            "peekAuthToken" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                let token_type = expect_string(args.get(1), "authTokenType cannot be null")?;
                if !self.is_managed_by_caller(&account.kind, calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot peek the authtokens associated with accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let token = self
                    .account_index(&account)
                    .and_then(|idx| self.accounts[idx].tokens.get(&token_type).cloned());
                Ok(vec![Value::Str(token)])
            }
            "setAuthToken" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                let token_type = expect_string(args.get(1), "authTokenType cannot be null")?;
                if !self.is_managed_by_caller(&account.kind, calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot set auth tokens associated with accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let token = string_value(args.get(2));
                if let Some(idx) = self.account_index(&account) {
                    if let Some(token) = token {
                        self.accounts[idx].tokens.insert(token_type, token);
                    } else {
                        self.accounts[idx].tokens.remove(&token_type);
                    }
                }
                Ok(Vec::new())
            }
            "setPassword" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                if !self.is_managed_by_caller(&account.kind, calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot set secrets for accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let password = string_value(args.get(1));
                if let Some(idx) = self.account_index(&account) {
                    self.accounts[idx].password = password;
                    self.accounts[idx].tokens.clear();
                    let key = self.accounts[idx].key.clone();
                    self.notify_change(&key);
                }
                Ok(Vec::new())
            }
            "clearPassword" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                if !self.is_managed_by_caller(&account.kind, calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot clear passwords for accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                if let Some(idx) = self.account_index(&account) {
                    self.accounts[idx].password = None;
                    self.accounts[idx].tokens.clear();
                    let key = self.accounts[idx].key.clone();
                    self.notify_change(&key);
                }
                Ok(Vec::new())
            }
            "setUserData" => {
                let account = expect_account(args.first(), "account is null")?;
                let key = expect_string(args.get(1), "key is null")?;
                if !self.is_managed_by_caller(&account.kind, calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot set user data for accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let value = string_value(args.get(2));
                if let Some(idx) = self.account_index(&account) {
                    if let Some(value) = value {
                        self.accounts[idx].user_data.insert(key, value);
                    } else {
                        self.accounts[idx].user_data.remove(&key);
                    }
                }
                Ok(Vec::new())
            }
            "updateAppPermission" => {
                if calling_uid % 100_000 != 1000 {
                    return Err(android_error(EX_SECURITY, ""));
                }
                let account = expect_account(args.first(), "account is null")?;
                let token_type = string_value(args.get(1));
                let uid = args
                    .get(2)
                    .and_then(Value::as_int)
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(0);
                let allowed = args.get(3).and_then(Value::as_bool).unwrap_or(false);
                self.grants.retain(|grant| {
                    !(grant.account.name == account.name
                        && grant.account.kind == account.kind
                        && grant.uid == uid
                        && grant.auth_token_type == token_type)
                });
                if allowed {
                    self.grants.push(PermissionGrant {
                        account,
                        auth_token_type: token_type,
                        uid,
                    });
                }
                Ok(Vec::new())
            }
            "getAuthToken" => {
                let response = args.first().and_then(Value::as_binder);
                let Some(account) = read_account(args.get(1)) else {
                    self.deliver_error_binder(
                        response,
                        ERROR_CODE_BAD_ARGUMENTS,
                        "account is null",
                    );
                    return Ok(Vec::new());
                };
                let Some(token_type) = string_value(args.get(2)) else {
                    self.deliver_error_binder(
                        response,
                        ERROR_CODE_BAD_ARGUMENTS,
                        "authTokenType is null",
                    );
                    return Ok(Vec::new());
                };
                let notify_on_auth_failure =
                    args.get(3).and_then(Value::as_bool).unwrap_or(false);
                let expect_activity_launch =
                    args.get(4).and_then(Value::as_bool).unwrap_or(false);
                let mut options = typed_bundle(args.get(5)).unwrap_or_default();
                let caller_pkg = bundle_string(&options, KEY_ANDROID_PACKAGE_NAME);
                let owned = self.caller_packages(calling_uid);
                if caller_pkg.is_none()
                    || !caller_pkg
                        .as_ref()
                        .is_some_and(|pkg| owned.iter().any(|owned| owned == pkg))
                {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "Uid {calling_uid} is attempting to illegally masquerade as package {}!",
                            caller_pkg.as_deref().unwrap_or("null")
                        ),
                    ));
                }
                options.put(
                    KEY_CALLER_UID,
                    Value::Int(i32::try_from(calling_uid).unwrap_or(-1)),
                );
                options.put(KEY_CALLER_PID, Value::Int(calling_pid));
                if notify_on_auth_failure {
                    options.put(KEY_NOTIFY_ON_FAILURE, Value::Bool(true));
                }
                let custom_tokens = self
                    .authenticators
                    .iter()
                    .find(|auth| auth.account_type == account.kind)
                    .is_some_and(|auth| auth.custom_tokens);
                let permission_granted = custom_tokens
                    || self.permission_is_granted(&account, Some(&token_type), calling_uid);
                if !custom_tokens && permission_granted {
                    if let Some(token) = self
                        .account_index(&account)
                        .and_then(|idx| self.accounts[idx].tokens.get(&token_type).cloned())
                    {
                        let mut bundle = Bundle::new();
                        bundle.put(KEY_AUTHTOKEN, Value::Str(Some(token)));
                        bundle.put(KEY_ACCOUNT_NAME, Value::Str(Some(account.name.clone())));
                        bundle.put(KEY_ACCOUNT_TYPE, Value::Str(Some(account.kind.clone())));
                        self.deliver_result(response, &bundle);
                        return Ok(Vec::new());
                    }
                }
                let account_name = account.name.clone();
                self.start_session(
                    state,
                    account.kind.clone(),
                    SessionKind::GetAuthToken {
                        account,
                        auth_token_type: token_type,
                        options: Some(options),
                        granted: permission_granted,
                    },
                    response,
                    expect_activity_launch,
                    false,
                    false,
                    false,
                    Some(account_name),
                )
            }
            "addAccount" | "addAccountAsUser" => {
                let response = args.first().and_then(Value::as_binder);
                let account_type = expect_string(args.get(1), "accountType is null")?;
                let auth_token_type = string_value(args.get(2));
                let required_features = string_array_value(args.get(3));
                let expect_activity_launch =
                    args.get(4).and_then(Value::as_bool).unwrap_or(false);
                let mut options = typed_bundle(args.get(5)).unwrap_or_default();
                options.put(
                    KEY_CALLER_UID,
                    Value::Int(i32::try_from(calling_uid).unwrap_or(-1)),
                );
                options.put(KEY_CALLER_PID, Value::Int(calling_pid));
                self.start_session(
                    state,
                    account_type,
                    SessionKind::AddAccount {
                        auth_token_type,
                        required_features,
                        options: Some(options),
                    },
                    response,
                    expect_activity_launch,
                    true,
                    false,
                    true,
                    None,
                )
            }
            "updateCredentials" => {
                let response = args.first().and_then(Value::as_binder);
                let account = expect_account(args.get(1), "account is null")?;
                let auth_token_type = string_value(args.get(2));
                let expect_activity_launch =
                    args.get(3).and_then(Value::as_bool).unwrap_or(false);
                let options = typed_bundle(args.get(4));
                let account_name = account.name.clone();
                self.start_session(
                    state,
                    account.kind.clone(),
                    SessionKind::UpdateCredentials {
                        account,
                        auth_token_type,
                        options,
                    },
                    response,
                    expect_activity_launch,
                    true,
                    false,
                    true,
                    Some(account_name),
                )
            }
            "editProperties" => {
                let response = args.first().and_then(Value::as_binder);
                let account_type = expect_string(args.get(1), "accountType is null")?;
                let expect_activity_launch =
                    args.get(2).and_then(Value::as_bool).unwrap_or(false);
                if !self.is_managed_by_caller(&account_type, calling_uid)
                    && !is_system_uid(calling_uid)
                {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot edit authenticator properites for account type: {account_type}"
                        ),
                    ));
                }
                self.start_session(
                    state,
                    account_type.clone(),
                    SessionKind::EditProperties { account_type },
                    response,
                    expect_activity_launch,
                    true,
                    false,
                    false,
                    None,
                )
            }
            "confirmCredentialsAsUser" => {
                let response = args.first().and_then(Value::as_binder);
                let account = expect_account(args.get(1), "account is null")?;
                let options = typed_bundle(args.get(2));
                let expect_activity_launch =
                    args.get(3).and_then(Value::as_bool).unwrap_or(false);
                let account_name = account.name.clone();
                self.start_session(
                    state,
                    account.kind.clone(),
                    SessionKind::ConfirmCredentials { account, options },
                    response,
                    expect_activity_launch,
                    true,
                    true,
                    true,
                    Some(account_name),
                )
            }
            "accountAuthenticated" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                if !self.is_managed_by_caller(&account.kind, calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot notify authentication for accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let Some(idx) = self.account_index(&account) else {
                    return Ok(vec![Value::Bool(false)]);
                };
                self.accounts[idx].last_authenticated_time = now_millis();
                Ok(vec![Value::Bool(true)])
            }
            "getAuthTokenLabel" => {
                let response = args.first().and_then(Value::as_binder);
                let account_type = expect_string(args.get(1), "accountType cannot be null")?;
                let auth_token_type =
                    expect_string(args.get(2), "authTokenType cannot be null")?;
                if calling_uid % 100_000 != 1000 {
                    return Err(android_error(EX_SECURITY, "can only call from system"));
                }
                self.start_session(
                    state,
                    account_type,
                    SessionKind::GetAuthTokenLabel { auth_token_type },
                    response,
                    false,
                    false,
                    false,
                    false,
                    None,
                )
            }
            "renameAccount" => {
                let response = args.first().and_then(Value::as_binder);
                let account = expect_account(args.get(1), "account is null")?;
                let new_name = string_value(args.get(2));
                if new_name
                    .as_ref()
                    .is_some_and(|name| name.chars().count() > 200)
                {
                    return Err(android_error(
                        EX_ILLEGAL_ARGUMENT,
                        "account name longer than 200",
                    ));
                }
                if !self.is_managed_by_caller(&account.kind, calling_uid) {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot rename accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let Some(new_name) = new_name else {
                    self.deliver_error_binder(
                        response,
                        ERROR_CODE_INVALID_RESPONSE,
                        "null account name",
                    );
                    return Ok(Vec::new());
                };
                let Some(idx) = self.account_index(&account) else {
                    self.deliver_error_binder(
                        response,
                        ERROR_CODE_INVALID_RESPONSE,
                        "renameAccount failed - old account does not exist",
                    );
                    return Ok(Vec::new());
                };
                if self
                    .accounts
                    .iter()
                    .any(|entry| entry.key.name == new_name && entry.key.kind == account.kind)
                {
                    self.deliver_error_binder(
                        response,
                        ERROR_CODE_INVALID_RESPONSE,
                        "renameAccount failed - account with new name already exists",
                    );
                    return Ok(Vec::new());
                }
                let old_key = self.accounts[idx].key.clone();
                let removed_packages = self.visible_installed_packages(&old_key);
                let access_id = self.next_access_id();
                self.accounts[idx].previous_name = Some(old_key.name.clone());
                self.accounts[idx].key.name = new_name.clone();
                self.accounts[idx].key.access_id = Some(access_id.clone());
                let new_key = self.accounts[idx].key.clone();
                let mut bundle = Bundle::new();
                bundle.put(KEY_ACCOUNT_NAME, Value::Str(Some(new_name)));
                bundle.put(KEY_ACCOUNT_TYPE, Value::Str(Some(old_key.kind.clone())));
                bundle.put(KEY_ACCOUNT_ACCESS_ID, Value::Str(Some(access_id)));
                self.deliver_result(response, &bundle);
                self.notify_listeners_for_account(&new_key);
                self.queue_accounts_changed();
                self.queue_removed_for(&old_key, &removed_packages);
                Ok(Vec::new())
            }
            "getPreviousName" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                let previous = self
                    .account_index(&account)
                    .and_then(|idx| self.accounts[idx].previous_name.clone());
                Ok(vec![Value::Str(previous)])
            }
            "someUserHasAccount" => {
                if calling_uid % 100_000 != 1000 {
                    return Err(android_error(
                        EX_SECURITY,
                        "Only system can check for accounts across users",
                    ));
                }
                let exists =
                    read_account(args.first()).is_some_and(|account| self.account_exists(&account));
                Ok(vec![Value::Bool(exists)])
            }
            "isCredentialsUpdateSuggested" => {
                let response = args.first().and_then(Value::as_binder);
                let account = expect_account(args.get(1), "account is null")?;
                let status_token = expect_string(args.get(2), "status token is empty")?;
                let account_name = account.name.clone();
                self.start_session(
                    state,
                    account.kind.clone(),
                    SessionKind::IsCredentialsUpdateSuggested {
                        account,
                        status_token,
                    },
                    response,
                    false,
                    false,
                    false,
                    false,
                    Some(account_name),
                )
            }
            "getPackagesAndVisibilityForAccount" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                if !self.is_managed_by_caller(&account.kind, calling_uid)
                    && !is_system_uid(calling_uid)
                {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot get secrets for account {account:?}"
                        ),
                    ));
                }
                let entries = self
                    .account_index(&account)
                    .map(|idx| {
                        self.accounts[idx]
                            .visibility
                            .iter()
                            .map(|(package, visibility)| {
                                (
                                    DynamicValue::String(Some(package.clone())),
                                    DynamicValue::Int(*visibility),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(vec![Value::Map(Some(entries))])
            }
            "setAccountVisibility" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                let package = expect_string(args.get(1), "packageName cannot be null")?;
                let new_visibility = args.get(2).and_then(Value::as_int).unwrap_or(0);
                if !self.is_managed_by_caller(&account.kind, calling_uid)
                    && !is_system_uid(calling_uid)
                {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot get secrets for accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let Some(idx) = self.account_index(&account) else {
                    return Ok(vec![Value::Bool(false)]);
                };
                let special = special_visibility_key(&package);
                if !special && !self.package_exists(&package) {
                    return Ok(vec![Value::Bool(false)]);
                }
                let packages_to_visibility = if special {
                    self.requesting_packages_with_visibility(&account)
                } else {
                    vec![(
                        package.clone(),
                        self.resolve_visibility_for_package(&account, &package),
                    )]
                };
                let account_removed_receivers = if special {
                    self.visible_installed_packages(&account)
                } else if packages_to_visibility
                    .first()
                    .is_some_and(|(_, visibility)| is_visible(*visibility))
                {
                    vec![package.clone()]
                } else {
                    Vec::new()
                };
                self.accounts[idx]
                    .visibility
                    .insert(package, new_visibility);
                for (requesting_package, old_visibility) in packages_to_visibility {
                    let current =
                        self.resolve_visibility_for_package(&account, &requesting_package);
                    if is_visible(old_visibility) != is_visible(current) {
                        self.queue_visible_changed(&requesting_package);
                    }
                }
                self.queue_removed_for(&account, &account_removed_receivers);
                self.queue_accounts_changed();
                Ok(vec![Value::Bool(true)])
            }
            "getAccountVisibility" => {
                let account = expect_account(args.first(), "account cannot be null")?;
                let package = expect_string(args.get(1), "packageName cannot be null")?;
                if !self.is_managed_by_caller(&account.kind, calling_uid)
                    && !is_system_uid(calling_uid)
                {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "uid {calling_uid} cannot get secrets for accounts of type: {}",
                            account.kind
                        ),
                    ));
                }
                let visibility = if special_visibility_key(&package) {
                    let stored = self
                        .account_index(&account)
                        .and_then(|idx| self.accounts[idx].visibility.get(&package).copied())
                        .unwrap_or(VISIBILITY_UNDEFINED);
                    if stored != VISIBILITY_UNDEFINED {
                        stored
                    } else if package == KEY_LEGACY_VISIBLE {
                        VISIBILITY_USER_MANAGED_VISIBLE
                    } else {
                        VISIBILITY_USER_MANAGED_NOT_VISIBLE
                    }
                } else if !self.package_exists(&package) {
                    VISIBILITY_NOT_VISIBLE
                } else {
                    self.resolve_visibility_for_package(&account, &package)
                };
                Ok(vec![Value::Int(visibility)])
            }
            "getAccountsAndVisibilityForPackage" => {
                let package = expect_string(args.first(), "packageName cannot be null")?;
                let account_type = string_value(args.get(1));
                let is_system = is_system_uid(calling_uid);
                let managed = self.managed_types(calling_uid);
                if (account_type.is_some()
                    && !managed
                        .iter()
                        .any(|kind| Some(kind.as_str()) == account_type.as_deref()))
                    || (account_type.is_none() && !is_system)
                {
                    return Err(android_error(
                        EX_SECURITY,
                        format!(
                            "getAccountsAndVisibilityForPackage() called from unauthorized uid {calling_uid} with packageName={package}"
                        ),
                    ));
                }
                if !self.package_exists(&package) {
                    return Ok(vec![Value::Map(Some(Vec::new()))]);
                }
                let types: Vec<String> = match account_type {
                    Some(kind) => vec![kind],
                    None => self.visible_types(),
                };
                let keys: Vec<AccountKey> = self
                    .accounts
                    .iter()
                    .filter(|entry| types.iter().any(|kind| kind == &entry.key.kind))
                    .map(|entry| entry.key.clone())
                    .collect();
                let mut entries = Vec::new();
                for key in keys {
                    let visibility = self.resolve_visibility_for_package(&key, &package);
                    entries.push((
                        DynamicValue::Parcelable(account_parcelable(
                            &key.name,
                            &key.kind,
                            key.access_id.as_deref(),
                        )),
                        DynamicValue::Int(visibility),
                    ));
                }
                Ok(vec![Value::Map(Some(entries))])
            }
            "registerAccountListener" | "unregisterAccountListener" => {
                let register = method.name == "registerAccountListener";
                let op_package = expect_string(args.get(1), "opPackageName cannot be null")?;
                self.check_package(calling_uid, Some(&op_package))?;
                let keys: Vec<Option<String>> = match string_array_value(args.first()) {
                    None => vec![None],
                    Some(items) => items.into_iter().collect(),
                };
                if register {
                    for kind in keys {
                        *self
                            .listeners
                            .entry((kind, op_package.clone()))
                            .or_insert(0) += 1;
                    }
                } else {
                    for kind in keys {
                        let Some(count) =
                            self.listeners.get_mut(&(kind.clone(), op_package.clone()))
                        else {
                            return Err(android_error(
                                EX_ILLEGAL_ARGUMENT,
                                "attempt to unregister wrong receiver",
                            ));
                        };
                        if *count <= 1 {
                            self.listeners.remove(&(kind, op_package.clone()));
                        } else {
                            *count -= 1;
                        }
                    }
                }
                Ok(Vec::new())
            }
            "hasAccountAccess" => {
                if calling_uid % 100_000 != 1000 {
                    return Err(android_error(EX_SECURITY, "Can be called only by system UID"));
                }
                let account = expect_account(args.first(), "account cannot be null")?;
                let package = expect_string(args.get(1), "packageName cannot be null")?;
                let user = args
                    .get(2)
                    .and_then(Value::as_parcelable)
                    .and_then(|parcelable| parcelable.field(0))
                    .and_then(Value::as_int)
                    .unwrap_or(USER_SYSTEM as i32);
                if user < 0 {
                    return Err(android_error(EX_ILLEGAL_ARGUMENT, "user must be concrete"));
                }
                let Some(package_uid) = self.package_uid(&package) else {
                    return Ok(vec![Value::Bool(false)]);
                };
                let package_uid = u32::try_from(package_uid).unwrap_or(calling_uid);
                let access = self.permission_is_granted(&account, None, package_uid)
                    || {
                        let visibility = self.resolve_visibility_for_package(&account, &package);
                        is_visible(visibility)
                    };
                Ok(vec![Value::Bool(access)])
            }
            "createRequestAccountAccessIntentSenderAsUser" => {
                if calling_uid % 100_000 != 1000 {
                    return Err(android_error(EX_SECURITY, "Can be called only by system UID"));
                }
                Err(unsupported(ACCOUNT_MANAGER_DESCRIPTOR, method))
            }
            "onAccountAccessed" => {
                if calling_uid % 100_000 == 1000 {
                    return Ok(Vec::new());
                }
                let token = string_value(args.first());
                let matching: Vec<AccountKey> = self
                    .accounts
                    .iter()
                    .filter(|entry| entry.key.access_id == token)
                    .map(|entry| entry.key.clone())
                    .collect();
                for account in matching {
                    if !self.has_account_access_internal(&account, calling_uid) {
                        self.grants.retain(|grant| {
                            !(grant.account.name == account.name
                                && grant.account.kind == account.kind
                                && grant.uid == calling_uid
                                && grant.auth_token_type.as_deref()
                                    == Some(ACCOUNT_ACCESS_TOKEN_TYPE))
                        });
                        self.grants.push(PermissionGrant {
                            account,
                            auth_token_type: Some(ACCOUNT_ACCESS_TOKEN_TYPE.to_string()),
                            uid: calling_uid,
                        });
                    }
                }
                Ok(Vec::new())
            }
            _ => Err(unsupported(ACCOUNT_MANAGER_DESCRIPTOR, method)),
        }
    }

    fn deliver_result(&mut self, response: Option<BinderId>, bundle: &Bundle) {
        let Some(response) = response else {
            return;
        };
        if let Some(delivery) = account_response_result(response, bundle) {
            self.deliveries.push(delivery);
        }
    }

    fn deliver_get_one_accounts_result(
        &mut self,
        response: Option<BinderId>,
        accounts: &[AccountKey],
    ) {
        match accounts {
            [account] => {
                let mut bundle = Bundle::new();
                bundle.put(KEY_ACCOUNT_NAME, Value::Str(Some(account.name.clone())));
                bundle.put(KEY_ACCOUNT_TYPE, Value::Str(Some(account.kind.clone())));
                self.deliver_result(response, &bundle);
            }
            _ => self.deliver_result(response, &Bundle::new()),
        }
    }

    fn deliver_error_binder(&mut self, response: Option<BinderId>, code: i32, message: &str) {
        let Some(response) = response else {
            return;
        };
        if let Some(delivery) = account_response_error(response, code, message) {
            self.deliveries.push(delivery);
        }
    }

    fn deliver_error(&mut self, session_id: u64, code: i32, message: &str) {
        let response = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.response_binder);
        self.deliver_error_binder(response, code, message);
    }

    #[allow(clippy::too_many_arguments)]
    fn start_session(
        &mut self,
        state: &Arc<Mutex<AccountState>>,
        account_type: String,
        kind: SessionKind,
        response_binder: Option<BinderId>,
        expect_activity_launch: bool,
        strip_auth_token: bool,
        auth_details_required: bool,
        update_last_authenticated: bool,
        account_name: Option<String>,
    ) -> Result<Vec<Value>> {
        let Some(authenticator) = self
            .authenticators
            .iter()
            .find(|auth| auth.account_type == account_type)
            .cloned()
        else {
            self.deliver_error_binder(response_binder, ERROR_CODE_REMOTE_EXCEPTION, "bind failure");
            return Ok(Vec::new());
        };
        let session_id = self.next_id;
        self.next_id += 1;
        let response_node = self
            .nodes
            .register_with(ACCOUNT_AUTHENTICATOR_RESPONSE_DESCRIPTOR, {
                let state = Arc::clone(state);
                move |_binder| {
                    Box::new(AccountResponseNode::new(Arc::clone(&state), session_id))
                        as Box<dyn ServiceObject>
                }
            });
        let token = self.nodes.register(
            "android.app.ServiceToken",
            Box::new(crate::service_bind::ServiceToken),
        );
        let bind_seq = self.next_bind_seq;
        self.next_bind_seq += 1;
        if let Some(response_binder) = response_binder {
            self.retained.push(response_binder);
        }
        let session = AuthSession {
            id: session_id,
            account_type,
            response_node,
            response_binder,
            token,
            service_binder: None,
            bind_sent: false,
            closed: false,
            expect_activity_launch,
            strip_auth_token,
            auth_details_required,
            update_last_authenticated,
            account_name,
            caller_uid: raydo_parcel::calling_uid(),
            kind,
            service_package: authenticator.package.clone(),
            service_class: authenticator.class.clone(),
            custom_tokens: authenticator.custom_tokens,
            bind_seq,
        };
        self.sessions.insert(session_id, session);
        if let Some(thread) = self.app_threads.get(&authenticator.package).copied() {
            let deliveries = self.queue_bind_deliveries(session_id, thread);
            self.deliveries.extend(deliveries);
        } else if !self
            .spawn_requests
            .iter()
            .any(|(package, _)| package == &authenticator.package)
        {
            self.spawn_requests
                .push((authenticator.package.clone(), authenticator.class.clone()));
        }
        Ok(Vec::new())
    }

    fn queue_bind_deliveries(&mut self, session_id: u64, thread: u64) -> Vec<PendingDelivery> {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return Vec::new();
        };
        if session.bind_sent || session.closed {
            return Vec::new();
        }
        let (service_info, app_info) = {
            let pms = self
                .pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(record) = pms.lookup(Some(&session.service_package)) else {
                return Vec::new();
            };
            let Some(service) = record
                .services
                .iter()
                .find(|service| service.name == session.service_class)
                .cloned()
            else {
                return Vec::new();
            };
            (service, record.app.clone())
        };
        let token = session.token;
        let package = session.service_package.clone();
        let class = session.service_class.clone();
        let bind_seq = session.bind_seq;
        let (Some(method_create), Some(method_bind)) = (
            raydo_aidl::lookup(crate::service_bind::APP_THREAD, SCHEDULE_CREATE_SERVICE),
            raydo_aidl::lookup(crate::service_bind::APP_THREAD, SCHEDULE_BIND_SERVICE),
        ) else {
            return Vec::new();
        };
        let create_args = vec![
            Value::Binder(Some(token)),
            Value::Parcelable(service_info.to_parcelable(&app_info)),
            Value::Parcelable(crate::service_bind::default_compat_info()),
            Value::Int(PROCESS_STATE_TOP),
        ];
        let Ok(create) = crate::codec::build_request(
            crate::service_bind::APP_THREAD,
            method_create,
            &create_args,
        ) else {
            return Vec::new();
        };
        let bind_args = vec![
            Value::Binder(Some(token)),
            Value::Parcelable(authenticator_bind_intent(&package, &class)),
            Value::Bool(false),
            Value::Int(PROCESS_STATE_TOP),
            Value::Long(bind_seq),
        ];
        let Ok(bind_req) = crate::codec::build_request(
            crate::service_bind::APP_THREAD,
            method_bind,
            &bind_args,
        ) else {
            return Vec::new();
        };
        session.bind_sent = true;
        vec![
            PendingDelivery {
                target: BinderId(thread),
                interface: crate::service_bind::APP_THREAD.to_string(),
                code: SCHEDULE_CREATE_SERVICE,
                method: "scheduleCreateService".into(),
                data: create,
            },
            PendingDelivery {
                target: BinderId(thread),
                interface: crate::service_bind::APP_THREAD.to_string(),
                code: SCHEDULE_BIND_SERVICE,
                method: "scheduleBindService".into(),
                data: bind_req,
            },
        ]
    }

    fn build_authenticator_call(&mut self, session_id: u64) -> Option<PendingDelivery> {
        let session = self.sessions.get(&session_id)?.clone();
        let service_binder = session.service_binder?;
        if service_binder.is_null() {
            return None;
        }
        let (code, method_name, data) = build_authenticator_request(&session)?;
        Some(PendingDelivery {
            target: service_binder,
            interface: ACCOUNT_AUTHENTICATOR_DESCRIPTOR.to_string(),
            code,
            method: method_name.into(),
            data,
        })
    }

    fn handle_response_continued(&mut self, session_id: u64) -> Result<()> {
        if let Some(session) = self.sessions.get_mut(&session_id) {
            if !session.closed {
                session.bind_sent = true;
            }
        }
        Ok(())
    }

    fn handle_response_error(
        &mut self,
        session_id: u64,
        code: i32,
        message: Option<String>,
    ) -> Result<()> {
        if !self.sessions.contains_key(&session_id) {
            return Ok(());
        }
        self.deliver_error(session_id, code, message.as_deref().unwrap_or(""));
        self.close_session(session_id);
        Ok(())
    }

    fn close_session(&mut self, session_id: u64) {
        let Some(mut session) = self.sessions.remove(&session_id) else {
            return;
        };
        session.closed = true;
        if let Some(response) = session.response_binder.take() {
            self.released.push(response);
        }
        if let Some(service_binder) = session.service_binder {
            self.released.push(service_binder);
        }
        self.stale_nodes.push(session.token);
        self.stale_nodes.push(session.response_node);
    }

    fn handle_response_result(&mut self, session_id: u64, input: Option<Bundle>) -> Result<()> {
        let Some(session) = self.sessions.get(&session_id).cloned() else {
            return Ok(());
        };
        if session.closed {
            return Ok(());
        }
        if matches!(session.kind, SessionKind::FeaturesList { .. }) {
            return self.handle_features_list_result(&session, input);
        }
        if matches!(session.kind, SessionKind::HasFeatures { .. }) {
            let Some(result) = input else {
                self.deliver_error(session_id, ERROR_CODE_INVALID_RESPONSE, "null bundle");
                self.close_session(session_id);
                return Ok(());
            };
            let response = session.response_binder;
            let mut answer = Bundle::new();
            answer.put(
                KEY_BOOLEAN_RESULT,
                Value::Bool(bundle_bool(&result, KEY_BOOLEAN_RESULT).unwrap_or(false)),
            );
            self.deliver_result(response, &answer);
            self.close_session(session_id);
            return Ok(());
        }
        let Some(mut result) = input else {
            self.deliver_error(session_id, ERROR_CODE_INVALID_RESPONSE, "null bundle returned");
            self.close_session(session_id);
            return Ok(());
        };
        if matches!(session.kind, SessionKind::IsCredentialsUpdateSuggested { .. }) {
            let response = session.response_binder;
            if let Some(code) = bundle_int(&result, KEY_ERROR_CODE) {
                if code > 0 {
                    let message = bundle_string(&result, KEY_ERROR_MESSAGE);
                    self.deliver_error_binder(response, code, message.as_deref().unwrap_or(""));
                    self.close_session(session_id);
                    return Ok(());
                }
            }
            if !bundle_has(&result, KEY_BOOLEAN_RESULT) {
                self.deliver_error_binder(
                    response,
                    ERROR_CODE_INVALID_RESPONSE,
                    "no result in response",
                );
                self.close_session(session_id);
                return Ok(());
            }
            let mut answer = Bundle::new();
            answer.put(
                KEY_BOOLEAN_RESULT,
                Value::Bool(bundle_bool(&result, KEY_BOOLEAN_RESULT).unwrap_or(false)),
            );
            self.deliver_result(response, &answer);
            self.close_session(session_id);
            return Ok(());
        }
        if matches!(session.kind, SessionKind::GetAuthTokenLabel { .. }) {
            let label = bundle_string(&result, KEY_AUTH_TOKEN_LABEL);
            let mut answer = Bundle::new();
            answer.put(KEY_AUTH_TOKEN_LABEL, Value::Str(label));
            result = answer;
        }
        if let SessionKind::GetAuthToken {
            account,
            auth_token_type,
            granted,
            ..
        } = &session.kind
        {
            if !*granted && bundle_has(&result, KEY_AUTH_TOKEN_LABEL) {
                let intent =
                    grant_credentials_permission_intent(account, auth_token_type, session.caller_uid);
                let mut bundle = Bundle::new();
                bundle.put(KEY_INTENT, Value::Parcelable(intent));
                self.deliver_result(session.response_binder, &bundle);
                self.close_session(session_id);
                return Ok(());
            }
            if let Some(token) = bundle_string(&result, KEY_AUTHTOKEN) {
                let name = bundle_string(&result, KEY_ACCOUNT_NAME);
                let kind = bundle_string(&result, KEY_ACCOUNT_TYPE);
                if name.as_deref().unwrap_or("").is_empty()
                    || kind.as_deref().unwrap_or("").is_empty()
                {
                    self.deliver_error(
                        session_id,
                        ERROR_CODE_INVALID_RESPONSE,
                        "the type and name should not be empty",
                    );
                    self.close_session(session_id);
                    return Ok(());
                }
                if !session.custom_tokens {
                    if let (Some(name), Some(kind)) = (name, kind) {
                        let key = AccountKey {
                            name,
                            kind,
                            access_id: None,
                        };
                        if let Some(idx) = self.account_index(&key) {
                            self.accounts[idx]
                                .tokens
                                .insert(auth_token_type.clone(), token);
                        }
                    }
                }
            }
        }
        if matches!(session.kind, SessionKind::RemoveAccount { .. }) {
            if bundle_bool(&result, KEY_BOOLEAN_RESULT).is_some()
                && !bundle_has(&result, KEY_INTENT)
            {
                let allowed = bundle_bool(&result, KEY_BOOLEAN_RESULT).unwrap_or(false);
                if allowed {
                    if let SessionKind::RemoveAccount { account } = &session.kind {
                        self.remove_account_internal(account);
                    }
                }
                self.deliver_result(session.response_binder, &result);
                self.close_session(session_id);
                return Ok(());
            }
        }
        if session.auth_details_required || session.update_last_authenticated {
            let success_confirm = bundle_bool(&result, KEY_BOOLEAN_RESULT).unwrap_or(false);
            let success_update = bundle_has(&result, KEY_ACCOUNT_NAME)
                && bundle_has(&result, KEY_ACCOUNT_TYPE);
            let account_index = session.account_name.as_ref().and_then(|name| {
                self.accounts
                    .iter()
                    .position(|entry| &entry.key.name == name && entry.key.kind == session.account_type)
            });
            if session.update_last_authenticated && (success_confirm || success_update) {
                if let Some(idx) = account_index {
                    self.accounts[idx].last_authenticated_time = now_millis();
                }
            }
            if session.auth_details_required {
                let last = account_index
                    .map(|idx| self.accounts[idx].last_authenticated_time)
                    .unwrap_or(-1);
                result.put(KEY_LAST_AUTHENTICATED_TIME, Value::Long(last));
            }
        }
        if let Some(code) = bundle_int(&result, KEY_ERROR_CODE) {
            if code > 0 {
                let message = bundle_string(&result, KEY_ERROR_MESSAGE);
                self.deliver_error(session_id, code, message.as_deref().unwrap_or(""));
                self.close_session(session_id);
                return Ok(());
            }
        }
        if session.strip_auth_token {
            result.entries.retain(|(key, _)| key != KEY_AUTHTOKEN);
        }
        let keep_open = session.expect_activity_launch && bundle_has(&result, KEY_INTENT);
        self.deliver_result(session.response_binder, &result);
        if !keep_open {
            self.close_session(session_id);
        }
        Ok(())
    }

    fn handle_features_list_result(
        &mut self,
        session: &AuthSession,
        input: Option<Bundle>,
    ) -> Result<()> {
        let Some(result) = input else {
            self.deliver_error(session.id, ERROR_CODE_INVALID_RESPONSE, "null bundle");
            self.close_session(session.id);
            return Ok(());
        };
        let mut updated = session.clone();
        let SessionKind::FeaturesList {
            accounts,
            current,
            matched,
            get_one,
            ..
        } = &mut updated.kind
        else {
            return Ok(());
        };
        if bundle_bool(&result, KEY_BOOLEAN_RESULT).unwrap_or(false) {
            if let Some(account) = accounts.get(*current) {
                matched.push(account.clone());
            }
        }
        *current += 1;
        if *current < accounts.len() {
            self.sessions.insert(session.id, updated);
            if let Some(delivery) = self.build_authenticator_call(session.id) {
                self.deliveries.push(delivery);
            }
            return Ok(());
        }
        let response = session.response_binder;
        if *get_one {
            let found = matched.clone();
            self.deliver_get_one_accounts_result(response, &found);
        } else {
            let bundle = accounts_bundle(matched);
            self.deliver_result(response, &bundle);
        }
        self.close_session(session.id);
        Ok(())
    }
}

struct AccountResponseNode {
    state: Arc<Mutex<AccountState>>,
    session_id: u64,
    deliveries: Vec<PendingDelivery>,
    broadcasts: Vec<crate::ams::IntentFacts>,
}

impl AccountResponseNode {
    fn new(state: Arc<Mutex<AccountState>>, session_id: u64) -> Self {
        Self {
            state,
            session_id,
            deliveries: Vec::new(),
            broadcasts: Vec::new(),
        }
    }
}

impl ServiceObject for AccountResponseNode {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        Err(unsupported(interface, method))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        _reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != ACCOUNT_AUTHENTICATOR_RESPONSE_DESCRIPTOR {
            return Ok(false);
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match code {
            1 => {
                let present = data.read_int32()?;
                let bundle = if present == 0 {
                    None
                } else {
                    crate::parcelable::read_bundle(data)?
                };
                state.handle_response_result(self.session_id, bundle)?;
            }
            2 => {
                state.handle_response_continued(self.session_id)?;
            }
            3 => {
                let error_code = data.read_int32()?;
                let message = data.read_string16()?;
                state.handle_response_error(self.session_id, error_code, message)?;
            }
            _ => return Ok(false),
        }
        state.persist_state();
        self.deliveries.extend(state.take_deliveries());
        self.broadcasts.extend(state.take_broadcasts());
        Ok(true)
    }

    fn finished(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !state.sessions.contains_key(&self.session_id)
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.deliveries)
    }

    fn drain_broadcasts(&mut self) -> Vec<crate::ams::IntentFacts> {
        std::mem::take(&mut self.broadcasts)
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_retained()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_released()
    }

    fn drain_unsupported(&mut self) -> Vec<UnsupportedNote> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_unsupported()
    }
}

/// `IAccountManager` handler over the Session's shared account state.
pub struct AccountService {
    state: Arc<Mutex<AccountState>>,
}

impl AccountService {
    /// Wrap shared account state.
    #[must_use]
    pub fn new(state: Arc<Mutex<AccountState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for AccountService {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        args: &[Value],
    ) -> Result<CallResult> {
        if interface != ACCOUNT_MANAGER_DESCRIPTOR {
            return Err(unsupported(interface, method));
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reply = state.handle_call(&self.state, method, args)?;
        state.persist_state();
        let deliveries = state.take_deliveries();
        Ok(CallResult { reply, deliveries })
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn drain_broadcasts(&mut self) -> Vec<crate::ams::IntentFacts> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_broadcasts()
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_retained()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_released()
    }

    fn drain_unsupported(&mut self) -> Vec<UnsupportedNote> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_unsupported()
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_released()
    }
}

fn build_authenticator_request(session: &AuthSession) -> Option<(u32, &'static str, Parcel)> {
    let mut data = Parcel::new();
    data.write_interface_token(ACCOUNT_AUTHENTICATOR_DESCRIPTOR).ok()?;
    data.write_strong_binder(session.response_node);
    let (code, name) = match &session.kind {
        SessionKind::AddAccount {
            auth_token_type,
            required_features,
            options,
        } => {
            data.write_string16_opt(Some(&session.account_type)).ok()?;
            data.write_string16_opt(auth_token_type.as_deref()).ok()?;
            let feature_refs: Option<Vec<Option<&str>>> = required_features
                .as_ref()
                .map(|items| items.iter().map(|s| s.as_deref()).collect());
            data.write_string16_array_nullable(feature_refs.as_deref()).ok()?;
            write_optional_bundle(&mut data, options.as_ref()).ok()?;
            (1, "addAccount")
        }
        SessionKind::ConfirmCredentials { account, options } => {
            write_optional_account(&mut data, Some(account)).ok()?;
            write_optional_bundle(&mut data, options.as_ref()).ok()?;
            (2, "confirmCredentials")
        }
        SessionKind::GetAuthToken {
            account,
            auth_token_type,
            options,
            granted,
        } => {
            if *granted {
                write_optional_account(&mut data, Some(account)).ok()?;
                data.write_string16_opt(Some(auth_token_type)).ok()?;
                write_optional_bundle(&mut data, options.as_ref()).ok()?;
                (3, "getAuthToken")
            } else {
                data.write_string16_opt(Some(auth_token_type)).ok()?;
                (4, "getAuthTokenLabel")
            }
        }
        SessionKind::GetAuthTokenLabel { auth_token_type } => {
            data.write_string16_opt(Some(auth_token_type)).ok()?;
            (4, "getAuthTokenLabel")
        }
        SessionKind::UpdateCredentials {
            account,
            auth_token_type,
            options,
        } => {
            write_optional_account(&mut data, Some(account)).ok()?;
            data.write_string16_opt(auth_token_type.as_deref()).ok()?;
            write_optional_bundle(&mut data, options.as_ref()).ok()?;
            (5, "updateCredentials")
        }
        SessionKind::EditProperties { account_type } => {
            data.write_string16_opt(Some(account_type)).ok()?;
            (6, "editProperties")
        }
        SessionKind::HasFeatures { account, features } => {
            write_optional_account(&mut data, Some(account)).ok()?;
            let refs: Option<Vec<Option<&str>>> = features
                .as_ref()
                .map(|items| items.iter().map(|s| s.as_deref()).collect());
            data.write_string16_array_nullable(refs.as_deref()).ok()?;
            (7, "hasFeatures")
        }
        SessionKind::RemoveAccount { account } => {
            write_optional_account(&mut data, Some(account)).ok()?;
            (8, "getAccountRemovalAllowed")
        }
        SessionKind::IsCredentialsUpdateSuggested {
            account,
            status_token,
        } => {
            write_optional_account(&mut data, Some(account)).ok()?;
            data.write_string16_opt(Some(status_token)).ok()?;
            (14, "isCredentialsUpdateSuggested")
        }
        SessionKind::FeaturesList {
            accounts,
            current,
            features,
            ..
        } => {
            let account = accounts.get(*current)?;
            write_optional_account(&mut data, Some(account)).ok()?;
            let refs: Option<Vec<Option<&str>>> = features
                .as_ref()
                .map(|items| items.iter().map(|s| s.as_deref()).collect());
            data.write_string16_array_nullable(refs.as_deref()).ok()?;
            (7, "hasFeatures")
        }
    };
    Some((code, name, data))
}

fn grant_credentials_permission_intent(
    account: &AccountKey,
    auth_token_type: &str,
    caller_uid: u32,
) -> Parcelable {
    let mut extras = Bundle::new();
    extras.put(
        EXTRAS_ACCOUNT,
        Value::Parcelable(account_parcelable(
            &account.name,
            &account.kind,
            account.access_id.as_deref(),
        )),
    );
    extras.put(
        EXTRAS_AUTH_TOKEN_TYPE,
        Value::Str(Some(auth_token_type.to_string())),
    );
    extras.put(
        EXTRAS_REQUESTING_UID,
        Value::Int(i32::try_from(caller_uid).unwrap_or(-1)),
    );
    Parcelable::ordered(
        crate::parcelable::INTENT_CLASS,
        vec![
            Value::Str(None),
            Value::Str(None),
            Value::Str(None),
            Value::Str(None),
            Value::Int(FLAG_ACTIVITY_NEW_TASK),
            Value::Str(Some("android".to_string())),
            Value::Parcelable(Parcelable::ordered(
                "android.content.ComponentName",
                vec![
                    Value::Str(Some("android".to_string())),
                    Value::Str(Some(GRANT_CREDENTIALS_PERMISSION_CLASS.to_string())),
                ],
            )),
            Value::Parcelable(Parcelable::Null),
            Value::StringList(None),
            Value::Parcelable(Parcelable::Null),
            Value::Parcelable(Parcelable::Null),
            Value::Int(0),
            Value::Bundle(Some(extras)),
            Value::Parcelable(Parcelable::Null),
        ],
    )
}

fn unsupported(interface: &str, method: &raydo_aidl::MethodInfo) -> ServiceError {
    ServiceError::UnsupportedAndroidApi {
        interface: interface.to_string(),
        code: method.code,
        method: method.name.clone(),
    }
}

fn android_error(code: i32, message: impl Into<String>) -> ServiceError {
    ServiceError::Android {
        code,
        message: message.into(),
    }
}

fn is_system_uid(uid: u32) -> bool {
    uid / 100_000 == USER_SYSTEM && uid % 100_000 == 1000
}

fn is_root_uid(uid: u32) -> bool {
    uid / 100_000 == USER_SYSTEM && uid % 100_000 == 0
}

fn is_visible(visibility: i32) -> bool {
    visibility == VISIBILITY_VISIBLE || visibility == VISIBILITY_USER_MANAGED_VISIBLE
}

fn special_visibility_key(package: &str) -> bool {
    package == KEY_LEGACY_VISIBLE || package == KEY_LEGACY_NOT_VISIBLE
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(0))
        .unwrap_or(0)
}

fn account_parcelable(name: &str, kind: &str, access_id: Option<&str>) -> Parcelable {
    Parcelable::ordered(
        "android.accounts.Account",
        vec![
            Value::Str(Some(name.to_string())),
            Value::Str(Some(kind.to_string())),
            Value::Str(access_id.map(str::to_string)),
        ],
    )
}

fn read_account(value: Option<&Value>) -> Option<AccountKey> {
    let parcelable = value?.as_parcelable()?;
    let name = parcelable.field(0)?.as_str()?.to_string();
    let kind = parcelable.field(1)?.as_str()?.to_string();
    let access_id = parcelable
        .field(2)
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(AccountKey {
        name,
        kind,
        access_id,
    })
}

fn expect_account(value: Option<&Value>, message: &str) -> Result<AccountKey> {
    let Some(value) = value else {
        return Err(android_error(EX_NULL_POINTER, message));
    };
    if matches!(
        value,
        Value::Parcelable(Parcelable::Null) | Value::TypedObject(Parcelable::Null)
    ) {
        return Err(android_error(EX_NULL_POINTER, message));
    }
    read_account(Some(value)).ok_or_else(|| android_error(EX_BAD_PARCELABLE, "bad Account"))
}

fn expect_string(value: Option<&Value>, message: &str) -> Result<String> {
    match value.and_then(Value::as_str) {
        Some(value) => Ok(value.to_string()),
        None => Err(android_error(EX_NULL_POINTER, message)),
    }
}

fn string_value(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::Str(Some(value))) | Some(Value::Str8(Some(value))) => Some(value.clone()),
        _ => None,
    }
}

fn string_array_value(value: Option<&Value>) -> Option<Vec<Option<String>>> {
    match value {
        Some(Value::StringArray(Some(items))) | Some(Value::StringList(Some(items))) => {
            Some(items.clone())
        }
        Some(Value::List(Some(items))) => Some(
            items
                .iter()
                .map(|item| item.as_str().map(str::to_string))
                .collect(),
        ),
        _ => None,
    }
}

fn accounts_reply(accounts: &[AccountKey]) -> Value {
    Value::List(Some(
        accounts
            .iter()
            .map(|account| {
                Value::Parcelable(account_parcelable(
                    &account.name,
                    &account.kind,
                    account.access_id.as_deref(),
                ))
            })
            .collect(),
    ))
}

fn accounts_bundle(accounts: &[AccountKey]) -> Bundle {
    let mut bundle = Bundle::new();
    bundle.put(
        KEY_ACCOUNTS,
        Value::Dynamic(DynamicValue::ParcelableArray(
            accounts
                .iter()
                .map(|account| {
                    account_parcelable(&account.name, &account.kind, account.access_id.as_deref())
                })
                .collect(),
        )),
    );
    bundle
}

fn map_package_visibility(value: Option<&Value>) -> Option<Vec<(String, i32)>> {
    let Value::Map(Some(entries)) = value? else {
        return None;
    };
    let mut out = Vec::new();
    for (key, visibility) in entries {
        let package = match key {
            DynamicValue::String(Some(package)) => package.clone(),
            _ => continue,
        };
        let visibility = match visibility {
            DynamicValue::Int(value) => *value,
            _ => continue,
        };
        out.push((package, visibility));
    }
    Some(out)
}

fn bundle_string(bundle: &Bundle, key: &str) -> Option<String> {
    match bundle.get(key) {
        Some(Value::Str(Some(value))) | Some(Value::Str8(Some(value))) => Some(value.clone()),
        _ => None,
    }
}

fn bundle_bool(bundle: &Bundle, key: &str) -> Option<bool> {
    match bundle.get(key) {
        Some(Value::Bool(value)) => Some(*value),
        _ => None,
    }
}

fn bundle_int(bundle: &Bundle, key: &str) -> Option<i32> {
    match bundle.get(key) {
        Some(Value::Int(value)) => Some(*value),
        _ => None,
    }
}

fn bundle_has(bundle: &Bundle, key: &str) -> bool {
    bundle.get(key).is_some()
}

fn account_response_result(target: BinderId, result: &Bundle) -> Option<PendingDelivery> {
    let mut data = Parcel::new();
    data.write_interface_token(ACCOUNT_MANAGER_RESPONSE_DESCRIPTOR).ok()?;
    data.write_int32(1);
    crate::parcelable::write_bundle(&mut data, Some(result)).ok()?;
    Some(PendingDelivery {
        target,
        interface: ACCOUNT_MANAGER_RESPONSE_DESCRIPTOR.to_string(),
        code: 1,
        method: "onResult".to_string(),
        data,
    })
}

fn account_response_error(target: BinderId, code: i32, message: &str) -> Option<PendingDelivery> {
    let mut data = Parcel::new();
    data.write_interface_token(ACCOUNT_MANAGER_RESPONSE_DESCRIPTOR).ok()?;
    data.write_int32(2);
    data.write_int32(code);
    data.write_string16_opt(Some(message)).ok()?;
    Some(PendingDelivery {
        target,
        interface: ACCOUNT_MANAGER_RESPONSE_DESCRIPTOR.to_string(),
        code: 2,
        method: "onError".to_string(),
        data,
    })
}

fn typed_bundle(value: Option<&Value>) -> Option<Bundle> {
    if let Some(bundle) = value.and_then(Value::as_bundle) {
        return Some(bundle.clone());
    }
    let Some(Value::TypedObject(Parcelable::Ordered { class, values })) = value else {
        return None;
    };
    if class != "android.os.Bundle" && class != "android.os.PersistableBundle" {
        return None;
    }
    values.first().and_then(Value::as_bundle).cloned()
}

fn write_optional_bundle(data: &mut Parcel, bundle: Option<&Bundle>) -> Result<()> {
    match bundle {
        Some(bundle) => {
            data.write_int32(1);
            crate::parcelable::write_bundle(data, Some(bundle))
        }
        None => {
            data.write_int32(0);
            Ok(())
        }
    }
}

fn write_optional_account(data: &mut Parcel, account: Option<&AccountKey>) -> Result<()> {
    match account {
        Some(account) => {
            data.write_int32(1);
            crate::parcelable::write_payload(
                data,
                &account_parcelable(&account.name, &account.kind, account.access_id.as_deref()),
            )
        }
        None => {
            data.write_int32(0);
            Ok(())
        }
    }
}

fn authenticator_bind_intent(package: &str, class: &str) -> Parcelable {
    Parcelable::ordered(
        crate::parcelable::INTENT_CLASS,
        vec![
            Value::Str(Some(ACTION_AUTHENTICATOR_INTENT.to_string())),
            Value::Str(None),
            Value::Str(None),
            Value::Str(None),
            Value::Int(0),
            Value::Str(None),
            Value::Parcelable(Parcelable::ordered(
                "android.content.ComponentName",
                vec![
                    Value::Str(Some(package.to_string())),
                    Value::Str(Some(class.to_string())),
                ],
            )),
            Value::Parcelable(Parcelable::Null),
            Value::StringList(None),
            Value::Parcelable(Parcelable::Null),
            Value::Parcelable(Parcelable::Null),
            Value::Int(0),
            Value::Bundle(None),
            Value::Parcelable(Parcelable::Null),
        ],
    )
}

fn resolve_file_path(table: &raydo_apk::ResourceTable, id: u32) -> Option<String> {
    let mut id = id;
    for _ in 0..16 {
        match &table.resolve(id)?.value {
            raydo_apk::ResValue::String(path) => return Some(path.clone()),
            raydo_apk::ResValue::Reference(next) => id = *next,
            _ => return None,
        }
    }
    None
}

fn string_attr(
    root: &raydo_apk::XmlNode,
    name: &str,
    table: &raydo_apk::ResourceTable,
) -> Option<String> {
    match root.attribute(name).map(|attr| &attr.value) {
        Some(raydo_apk::TypedValue::String(value)) => Some(value.clone()),
        Some(raydo_apk::TypedValue::Reference(id)) => resolve_string(table, *id),
        _ => None,
    }
}

fn resolve_string(table: &raydo_apk::ResourceTable, id: u32) -> Option<String> {
    let mut id = id;
    for _ in 0..16 {
        match &table.resolve(id)?.value {
            raydo_apk::ResValue::String(value) => return Some(value.clone()),
            raydo_apk::ResValue::Reference(next) => id = *next,
            _ => return None,
        }
    }
    None
}

fn resource_int_attr(root: &raydo_apk::XmlNode, name: &str) -> i32 {
    match root.attribute(name).map(|attr| &attr.value) {
        Some(raydo_apk::TypedValue::Reference(id)) => i32::try_from(*id).unwrap_or(0),
        Some(raydo_apk::TypedValue::IntDec(value)) => *value,
        Some(raydo_apk::TypedValue::IntHex(value)) => *value as i32,
        Some(raydo_apk::TypedValue::Boolean(value)) => i32::from(*value),
        _ => 0,
    }
}

fn bool_attr(
    root: &raydo_apk::XmlNode,
    name: &str,
    table: &raydo_apk::ResourceTable,
) -> bool {
    match root.attribute(name).map(|attr| &attr.value) {
        Some(raydo_apk::TypedValue::Boolean(value)) => *value,
        Some(raydo_apk::TypedValue::Reference(id)) => match resolve_string(table, *id) {
            Some(value) => value == "true",
            None => false,
        },
        Some(raydo_apk::TypedValue::IntDec(value)) => *value != 0,
        Some(raydo_apk::TypedValue::IntHex(value)) => *value != 0,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Wiring;

    const OWNER: &str = "dev.acos.fixtures.accountprobe";
    const READER: &str = "dev.acos.fixtures.reader";
    const OWNER_UID: u32 = 10_100;
    const READER_UID: u32 = 10_200;
    const ACCOUNT_TYPE: &str = "dev.acos.fixtures.accountprobe";

    struct CallerGuard;

    impl CallerGuard {
        fn set(uid: u32) -> Self {
            raydo_parcel::registry::push_calling_identity(uid, 4321);
            Self
        }
    }

    impl Drop for CallerGuard {
        fn drop(&mut self) {
            let _ = raydo_parcel::registry::pop_calling_identity();
        }
    }

    fn add_package(pms: &mut PmsState, package: &str, uid: i32, target_sdk: i32) {
        let mut record = pms.packages[0].clone();
        record.app.package_name = package.to_string();
        record.app.uid = uid;
        record.app.target_sdk = target_sdk;
        record.package.package_name = package.to_string();
        record.package.application = record.app.clone();
        record.manifest.package = package.to_string();
        record.manifest.uid = uid;
        pms.packages.push(record);
        pms.uid_packages.push((uid, package.to_string()));
    }

    fn state_with_authenticator() -> Arc<Mutex<AccountState>> {
        let mut pms = PmsState::new();
        pms.packages[0].app.package_name = OWNER.to_string();
        pms.packages[0].app.uid = OWNER_UID as i32;
        pms.packages[0].package.package_name = OWNER.to_string();
        pms.packages[0].package.application = pms.packages[0].app.clone();
        pms.packages[0].manifest.package = OWNER.to_string();
        pms.packages[0].manifest.uid = OWNER_UID as i32;
        pms.uid_packages = vec![(OWNER_UID as i32, OWNER.to_string())];
        add_package(&mut pms, READER, READER_UID as i32, 34);
        let pms = Arc::new(Mutex::new(pms));
        let mut state = AccountState::new(Arc::clone(&pms), Wiring::default().nodes);
        state.authenticators.push(Authenticator {
            account_type: ACCOUNT_TYPE.to_string(),
            package: OWNER.to_string(),
            class: format!("{OWNER}.ProbeAuthenticator"),
            uid: OWNER_UID as i32,
            label_id: 0,
            icon_id: 0,
            small_icon_id: 0,
            account_preferences_id: 0,
            custom_tokens: false,
        });
        state.authenticators_loaded = true;
        Arc::new(Mutex::new(state))
    }

    fn account_value(name: &str) -> Value {
        Value::TypedObject(account_parcelable(name, ACCOUNT_TYPE, None))
    }

    fn typed_bundle_value(bundle: &Bundle) -> Value {
        Value::TypedObject(Parcelable::ordered(
            "android.os.Bundle",
            vec![Value::Bundle(Some(bundle.clone()))],
        ))
    }

    fn call(
        state: &Arc<Mutex<AccountState>>,
        uid: u32,
        method: &str,
        args: &[Value],
    ) -> Result<Vec<Value>> {
        let _caller = CallerGuard::set(uid);
        let method = raydo_aidl::lookup_by_name(ACCOUNT_MANAGER_DESCRIPTOR, method)
            .expect("IAccountManager method");
        let mut guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.handle_call(state, method, args)
    }

    fn take_deliveries(state: &Arc<Mutex<AccountState>>) -> Vec<PendingDelivery> {
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_deliveries()
    }

    fn take_broadcasts(state: &Arc<Mutex<AccountState>>) -> Vec<crate::ams::IntentFacts> {
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_broadcasts()
    }

    fn is_security_error(result: Result<Vec<Value>>) -> bool {
        matches!(result, Err(ServiceError::Android { code, .. }) if code == EX_SECURITY)
    }

    fn response_bundle(delivery: &mut PendingDelivery) -> (i32, Bundle) {
        delivery.data.set_data_position(0);
        delivery
            .data
            .enforce_interface(ACCOUNT_MANAGER_RESPONSE_DESCRIPTOR)
            .unwrap();
        let present = delivery.data.read_int32().unwrap();
        let bundle = crate::parcelable::read_bundle(&mut delivery.data)
            .unwrap()
            .unwrap_or_default();
        (present, bundle)
    }

    fn answer_authenticator_response(
        state: &Arc<Mutex<AccountState>>,
        session_id: u64,
        bundle: Option<&Bundle>,
    ) -> Vec<PendingDelivery> {
        let mut node = AccountResponseNode::new(Arc::clone(state), session_id);
        let mut data = Parcel::new();
        match bundle {
            Some(bundle) => {
                data.write_int32(1);
                crate::parcelable::write_bundle(&mut data, Some(bundle)).unwrap();
            }
            None => data.write_int32(0),
        }
        data.set_data_position(0);
        let mut reply = Parcel::new();
        node.raw_transact(
            ACCOUNT_AUTHENTICATOR_RESPONSE_DESCRIPTOR,
            1,
            &mut data,
            &mut reply,
        )
        .unwrap();
        node.drain_raw_deliveries()
    }

    #[test]
    fn account_ownership_state_tokens_visibility_and_notifications() {
        let state = state_with_authenticator();
        let extras = Bundle::new();
        let extras = {
            let mut bundle = extras;
            bundle.put("seed", Value::Str(Some("yes".into())));
            bundle
        };
        let args = vec![
            account_value("alice"),
            Value::Str(Some("pw".into())),
            typed_bundle_value(&extras),
            Value::Str(Some(OWNER.into())),
        ];
        assert_eq!(
            call(&state, OWNER_UID, "addAccountExplicitly", &args).unwrap(),
            vec![Value::Bool(true)]
        );
        assert_eq!(
            call(&state, OWNER_UID, "addAccountExplicitly", &args).unwrap(),
            vec![Value::Bool(false)]
        );
        assert!(is_security_error(call(
            &state,
            READER_UID,
            "addAccountExplicitly",
            &args
        )));
        let account = account_value("alice");
        assert!(is_security_error(call(
            &state,
            READER_UID,
            "getPassword",
            std::slice::from_ref(&account)
        )));
        assert_eq!(
            call(
                &state,
                OWNER_UID,
                "getPassword",
                std::slice::from_ref(&account)
            )
            .unwrap(),
            vec![Value::Str(Some("pw".into()))]
        );
        assert_eq!(
            call(
                &state,
                OWNER_UID,
                "getUserData",
                &[account.clone(), Value::Str(Some("seed".into()))]
            )
            .unwrap(),
            vec![Value::Str(Some("yes".into()))]
        );
        assert_eq!(
            call(
                &state,
                OWNER_UID,
                "setUserData",
                &[
                    account.clone(),
                    Value::Str(Some("k".into())),
                    Value::Str(Some("v".into()))
                ]
            )
            .unwrap(),
            Vec::new()
        );
        assert_eq!(
            call(
                &state,
                OWNER_UID,
                "getUserData",
                &[account.clone(), Value::Str(Some("k".into()))]
            )
            .unwrap(),
            vec![Value::Str(Some("v".into()))]
        );
        call(
            &state,
            OWNER_UID,
            "setAuthToken",
            &[
                account.clone(),
                Value::Str(Some("tok".into())),
                Value::Str(Some("secret".into())),
            ],
        )
        .unwrap();
        assert_eq!(
            call(
                &state,
                OWNER_UID,
                "peekAuthToken",
                &[account.clone(), Value::Str(Some("tok".into()))]
            )
            .unwrap(),
            vec![Value::Str(Some("secret".into()))]
        );
        call(
            &state,
            OWNER_UID,
            "invalidateAuthToken",
            &[Value::Str(Some(ACCOUNT_TYPE.into())), Value::Str(Some("secret".into()))],
        )
        .unwrap();
        assert_eq!(
            call(
                &state,
                OWNER_UID,
                "peekAuthToken",
                &[account.clone(), Value::Str(Some("tok".into()))]
            )
            .unwrap(),
            vec![Value::Str(None)]
        );

        let reader_args = vec![
            Value::Str(Some(ACCOUNT_TYPE.into())),
            Value::Int(0),
            Value::Str(Some(READER.into())),
        ];
        assert_eq!(
            call(&state, READER_UID, "getAccountsAsUser", &reader_args).unwrap(),
            vec![Value::List(Some(Vec::new()))]
        );
        call(
            &state,
            OWNER_UID,
            "setAccountVisibility",
            &[
                account.clone(),
                Value::Str(Some(READER.into())),
                Value::Int(VISIBILITY_VISIBLE),
            ],
        )
        .unwrap();
        let Value::List(Some(list)) =
            call(&state, READER_UID, "getAccountsAsUser", &reader_args).unwrap().remove(0)
        else {
            panic!("accounts reply must be a list");
        };
        assert_eq!(list.len(), 1);
        let by_system = call(
            &state,
            1000,
            "getAccountsByTypeForPackage",
            &[
                Value::Str(Some(ACCOUNT_TYPE.into())),
                Value::Str(Some(OWNER.into())),
                Value::Str(None),
            ],
        )
        .unwrap();
        let Value::List(Some(system_list)) = &by_system[0] else {
            panic!("accounts reply must be a list");
        };
        assert_eq!(system_list.len(), 1);

        call(
            &state,
            READER_UID,
            "registerAccountListener",
            &[Value::StringArray(None), Value::Str(Some(READER.into()))],
        )
        .unwrap();
        let _ = take_broadcasts(&state);
        call(
            &state,
            OWNER_UID,
            "renameAccount",
            &[
                Value::Binder(Some(BinderId(0x9100))),
                account.clone(),
                Value::Str(Some("bob".into())),
            ],
        )
        .unwrap();
        let deliveries = take_deliveries(&state);
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].target, BinderId(0x9100));
        let mut renamed = deliveries.into_iter().next().unwrap();
        let (present, bundle) = response_bundle(&mut renamed);
        assert_eq!(present, 1);
        assert_eq!(
            bundle_string(&bundle, KEY_ACCOUNT_NAME).as_deref(),
            Some("bob")
        );
        assert_eq!(
            call(
                &state,
                OWNER_UID,
                "getPreviousName",
                &[account_value("bob")]
            )
            .unwrap(),
            vec![Value::Str(Some("alice".into()))]
        );
        let broadcasts = take_broadcasts(&state);
        assert!(broadcasts.iter().any(|intent| {
            intent.action.as_deref() == Some(ACTION_VISIBLE_ACCOUNTS_CHANGED)
                && intent.package.as_deref() == Some(READER)
        }));
        assert!(broadcasts.iter().any(|intent| {
            intent.action.as_deref() == Some(LOGIN_ACCOUNTS_CHANGED_ACTION)
                && intent.package.is_none()
        }));
        assert!(broadcasts.iter().any(|intent| {
            intent.action.as_deref() == Some(ACTION_ACCOUNT_REMOVED)
                && intent.package.as_deref() == Some(READER)
                && intent.extras.get(KEY_ACCOUNT_NAME)
                    == Some(&crate::ams::Extra::String("alice".into()))
        }));
        assert!(is_security_error(call(
            &state,
            4_000_000,
            "someUserHasAccount",
            &[account_value("bob")]
        )));
        assert_eq!(
            call(&state, 1000, "someUserHasAccount", &[account_value("bob")]).unwrap(),
            vec![Value::Bool(true)]
        );
    }

    #[test]
    fn has_features_calls_authenticator_and_answers_response() {
        let state = state_with_authenticator();
        let response = BinderId(0x9001);
        call(
            &state,
            OWNER_UID,
            "hasFeatures",
            &[
                Value::Binder(Some(response)),
                account_value("alice"),
                Value::StringArray(Some(vec![Some("f1".into())])),
                Value::Int(0),
                Value::Str(Some(OWNER.into())),
            ],
        )
        .unwrap();
        let (session_id, token) = {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = guard.sessions.values().next().expect("hasFeatures session");
            (session.id, session.token)
        };
        let outcome = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_publish_service(&[
                Value::Binder(Some(token)),
                Value::Parcelable(Parcelable::Null),
                Value::Binder(Some(BinderId(0x7001))),
            ])
            .unwrap();
        assert!(outcome.owned);
        assert_eq!(outcome.deliveries.len(), 1);
        assert_eq!(outcome.deliveries[0].interface, ACCOUNT_AUTHENTICATOR_DESCRIPTOR);
        assert_eq!(outcome.deliveries[0].method, "hasFeatures");
        assert_eq!(outcome.deliveries[0].code, 7);
        assert_eq!(outcome.deliveries[0].target, BinderId(0x7001));

        let bundle = Bundle::new();
        let deliveries = answer_authenticator_response(&state, session_id, Some(&bundle));
        assert_eq!(deliveries.len(), 1);
        let mut delivery = deliveries.into_iter().next().unwrap();
        assert_eq!(delivery.target, response);
        assert_eq!(delivery.interface, ACCOUNT_MANAGER_RESPONSE_DESCRIPTOR);
        let (_, result) = response_bundle(&mut delivery);
        assert_eq!(
            bundle_bool(&result, KEY_BOOLEAN_RESULT),
            Some(false)
        );
        assert!(!state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .contains_key(&session_id));

        call(
            &state,
            OWNER_UID,
            "hasFeatures",
            &[
                Value::Binder(Some(BinderId(0x9002))),
                account_value("alice"),
                Value::StringArray(Some(vec![Some("f1".into())])),
                Value::Int(0),
                Value::Str(Some(OWNER.into())),
            ],
        )
        .unwrap();
        let session_id = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .values()
            .next()
            .expect("hasFeatures session")
            .id;
        let deliveries = answer_authenticator_response(&state, session_id, None);
        assert_eq!(deliveries.len(), 1);
        let mut delivery = deliveries.into_iter().next().unwrap();
        delivery.data.set_data_position(0);
        delivery
            .data
            .enforce_interface(ACCOUNT_MANAGER_RESPONSE_DESCRIPTOR)
            .unwrap();
        assert_eq!(delivery.data.read_int32().unwrap(), 2);
        assert_eq!(delivery.data.read_int32().unwrap(), ERROR_CODE_INVALID_RESPONSE);
        assert_eq!(
            delivery.data.read_string16().unwrap().as_deref(),
            Some("null bundle")
        );
    }

    #[test]
    fn get_auth_token_without_grant_returns_grant_credentials_intent() {
        let state = state_with_authenticator();
        let args = vec![
            account_value("alice"),
            Value::Str(Some("pw".into())),
            typed_bundle_value(&Bundle::new()),
            Value::Str(Some(OWNER.into())),
        ];
        assert_eq!(
            call(&state, OWNER_UID, "addAccountExplicitly", &args).unwrap(),
            vec![Value::Bool(true)]
        );
        let mut options = Bundle::new();
        options.put(
            KEY_ANDROID_PACKAGE_NAME,
            Value::Str(Some(READER.into())),
        );
        let response = BinderId(0x9010);
        call(
            &state,
            READER_UID,
            "getAuthToken",
            &[
                Value::Binder(Some(response)),
                account_value("alice"),
                Value::Str(Some("oauth".into())),
                Value::Bool(false),
                Value::Bool(false),
                typed_bundle_value(&options),
            ],
        )
        .unwrap();
        let session_id = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .values()
            .next()
            .expect("getAuthToken session")
            .id;
        let token = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sessions
            .values()
            .next()
            .unwrap()
            .token;
        let outcome = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_publish_service(&[
                Value::Binder(Some(token)),
                Value::Parcelable(Parcelable::Null),
                Value::Binder(Some(BinderId(0x7002))),
            ])
            .unwrap();
        assert_eq!(outcome.deliveries.len(), 1);
        assert_eq!(outcome.deliveries[0].method, "getAuthTokenLabel");
        assert_eq!(outcome.deliveries[0].code, 4);
        let mut result = Bundle::new();
        result.put(
            KEY_AUTH_TOKEN_LABEL,
            Value::Str(Some("OAuth label".into())),
        );
        let deliveries = answer_authenticator_response(&state, session_id, Some(&result));
        assert_eq!(deliveries.len(), 1);
        let mut delivery = deliveries.into_iter().next().unwrap();
        assert_eq!(delivery.target, response);
        let (_, bundle) = response_bundle(&mut delivery);
        let Some(Value::Parcelable(intent)) = bundle.get(KEY_INTENT) else {
            panic!("grant credentials result must carry KEY_INTENT");
        };
        let Parcelable::Ordered { class, values } = intent else {
            panic!("grant credentials intent must be ordered");
        };
        assert_eq!(class, crate::parcelable::INTENT_CLASS);
        assert_eq!(values.len(), 14);
    }
}
