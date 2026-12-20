//! Optional in-process `gms` module: synthetic `com.google.android.gms` package
//! lifecycle and the `fcm` configuration surface (v0.10.0 G1/G2b).
//!
//! This slice installs the unsigned synthetic package, its SEND permission and
//! the exported FCM service record. It answers scripted `IMessenger` token
//! requests and exposes `status` and `set_token`; push delivery is not part of
//! this slice.

use std::sync::{Arc, Mutex, PoisonError};

use acos_parcel::Parcel;
use serde_json::{json, Value};

use crate::error::{Result, ServiceError};
use crate::host::{CallResult, PendingDelivery, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass,
};
use crate::parcelable;
use crate::pms::PmsState;
use crate::value::{Bundle, Value as WireValue};

pub const MODULE_ID: &str = "gms";
pub const SYNTHETIC_PACKAGE: &str = "com.google.android.gms";
pub const SEND_PERMISSION: &str = "com.google.android.c2dm.permission.SEND";
pub const ACTION_C2DM_RECEIVE: &str = "com.google.android.c2dm.intent.RECEIVE";
pub const ACTION_C2DM_REGISTER: &str = "com.google.android.c2dm.intent.REGISTER";
pub const MESSENGER_DESCRIPTOR: &str = "android.os.IMessenger";
/// Transaction code of the oneway `IMessenger.send(Message)` AIDL method.
pub const IMESSENGER_SEND: u32 = 1;
/// Two-way FCM registration request (`Message.what`).
pub const WHAT_TOKEN_REQUEST: i32 = 1;
/// FCM error returned when no token, delete or topic behaviour is configured.
pub const ERROR_SERVICE_NOT_AVAILABLE: &str = "SERVICE_NOT_AVAILABLE";
pub const FCM_SERVICE: &str = "com.google.android.gms.fcm.AcosFcmService";
pub const GMS_VERSION_CODE: i32 = 230_000_000;
pub const GMS_VERSION_NAME: &str = "23.0.0";
pub const GMS_TARGET_SDK: u32 = 34;
pub const MAX_TOKEN_BYTES: usize = 4096;

const BROADCASTS: &[&str] = &[ACTION_C2DM_RECEIVE];

const CONTROL_OPS: [ControlOp; 2] = [
    ControlOp {
        name: "status",
        args: "none — synthetic gms package, service, fcm token_set, counters and spoofed_signature",
    },
    ControlOp {
        name: "set_token",
        args: "{token: string} — scripted only; updates the FCM token and returns status",
    },
];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "0.1.0",
        summary: "synthetic unsigned com.google.android.gms package (versionCode 230000000, \
                  targetSdk 34), SEND permission reservation and exported AcosFcmService; fcm \
                  token config, scripted IMessenger token replies and status/set_token controls",
        services: &[],
        replaces: &[],
        process_initializers: &[],
        features: &[],
        providers: &[],
        broadcasts: BROADCASTS,
        windows: &[],
        system_apps: &[],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Stub, Profile::Scripted],
        budget: Budget {
            ram_mib: 1,
            startup_ms: 5,
        },
        attach: AttachMode::Hot,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

/// Build the synthetic `com.google.android.gms` manifest.
#[must_use]
pub fn synthetic_manifest() -> acos_apk::manifest::Manifest {
    acos_apk::manifest::Manifest {
        package: SYNTHETIC_PACKAGE.to_string(),
        version_code: Some(i64::from(GMS_VERSION_CODE)),
        version_code_major: None,
        version_name: Some(GMS_VERSION_NAME.to_string()),
        min_sdk: None,
        target_sdk: Some(GMS_TARGET_SDK),
        max_sdk: None,
        compile_sdk: None,
        uses_permissions: vec![acos_apk::manifest::UsesPermission {
            name: SEND_PERMISSION.to_string(),
            max_sdk: None,
        }],
        uses_features: Vec::new(),
        permissions: vec![acos_apk::manifest::DeclaredPermission {
            name: SEND_PERMISSION.to_string(),
            label: None,
            description: None,
            group: None,
            protection_level: Some("normal".to_string()),
            background_permission: None,
        }],
        protected_broadcasts: Vec::new(),
        application: acos_apk::manifest::ApplicationInfo {
            enabled: Some(true),
            ..acos_apk::manifest::ApplicationInfo::default()
        },
        activities: Vec::new(),
        services: vec![acos_apk::manifest::Component {
            kind: acos_apk::manifest::ComponentKind::Service,
            name: FCM_SERVICE.to_string(),
            authorities: Vec::new(),
            exported: Some(true),
            launch_mode: None,
            process: None,
            permission: None,
            foreground_service_type: None,
            grant_uri_permissions: None,
            init_order: None,
            label: None,
            label_ref: None,
            intent_filters: vec![acos_apk::manifest::IntentFilter {
                actions: vec![ACTION_C2DM_REGISTER.to_string()],
                categories: Vec::new(),
                data: Vec::new(),
            }],
            target_activity: None,
            enabled: Some(true),
            meta_data: Vec::new(),
            resizeable_activity: None,
        }],
        receivers: Vec::new(),
        providers: Vec::new(),
    }
}

fn rejected(detail: impl Into<String>) -> ServiceError {
    ServiceError::ModuleRejected {
        module: MODULE_ID,
        detail: detail.into(),
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn validate_token(field: &str, text: &str) -> Result<()> {
    if text.is_empty() {
        return Err(rejected(format!("{field} must not be empty")));
    }
    if text.len() > MAX_TOKEN_BYTES {
        return Err(rejected(format!(
            "{field} exceeds {MAX_TOKEN_BYTES} UTF-8 bytes"
        )));
    }
    Ok(())
}

fn parse_config(config: &ModuleConfig) -> Result<Option<String>> {
    let value = config.to_json();
    let map = match &value {
        Value::Null => return Ok(None),
        Value::Object(map) => map,
        other => {
            return Err(rejected(format!(
                "config must be an object, got {}",
                json_type(other)
            )));
        }
    };
    let mut token = None;
    for (key, value) in map {
        if key != "fcm" {
            return Err(rejected(format!(
                "unknown config key {key:?}; accepted key: fcm"
            )));
        }
        let Value::Object(fcm) = value else {
            return Err(rejected(format!(
                "fcm config must be an object, got {}",
                json_type(value)
            )));
        };
        for (fcm_key, fcm_value) in fcm {
            if fcm_key != "token" {
                return Err(rejected(format!(
                    "unknown fcm config key {fcm_key:?}; accepted key: token"
                )));
            }
            let Value::String(text) = fcm_value else {
                return Err(rejected(format!(
                    "fcm.token must be a string, got {}",
                    json_type(fcm_value)
                )));
            };
            validate_token("fcm.token", text)?;
            token = Some(text.clone());
        }
    }
    Ok(token)
}

fn parse_set_token_args(args: &Value) -> Result<String> {
    let Value::Object(map) = args else {
        return Err(rejected(format!(
            "set_token requires an object with token, got {}",
            json_type(args)
        )));
    };
    for key in map.keys() {
        if key != "token" {
            return Err(rejected(format!(
                "unknown set_token argument {key:?}; accepted key: token"
            )));
        }
    }
    let Some(value) = map.get("token") else {
        return Err(rejected("set_token requires token"));
    };
    let Value::String(text) = value else {
        return Err(rejected(format!(
            "set_token token must be a string, got {}",
            json_type(value)
        )));
    };
    validate_token("token", text)?;
    Ok(text.clone())
}

fn ensure_empty_args(op: &str, args: &Value) -> Result<()> {
    match args {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        Value::Object(map) => {
            let keys: Vec<&str> = map.keys().map(String::as_str).collect();
            Err(rejected(format!(
                "{op} takes no arguments, got unexpected keys: {keys:?}"
            )))
        }
        other => Err(rejected(format!(
            "{op} takes no arguments, got {}",
            json_type(other)
        ))),
    }
}

fn bundle_entry<'a>(bundle: &'a Bundle, key: &str) -> Option<&'a Bundle> {
    match bundle.get(key) {
        Some(WireValue::Bundle(Some(nested))) => Some(nested),
        _ => None,
    }
}

fn string_entry<'a>(bundle: &'a Bundle, key: &str) -> Option<&'a str> {
    match bundle.get(key) {
        Some(WireValue::Str(Some(text))) => Some(text),
        _ => None,
    }
}

fn bool_entry(bundle: &Bundle, key: &str) -> Option<bool> {
    match bundle.get(key) {
        Some(WireValue::Bool(value)) => Some(*value),
        _ => None,
    }
}

struct SendRequest {
    what: i32,
    arg1: i32,
    one_way: bool,
    package: String,
    request: Bundle,
    reply_to: acos_parcel::BinderId,
}

fn decode_send(data: &mut Parcel) -> Result<Option<SendRequest>> {
    if data.read_int32()? != 1 {
        return Ok(None);
    }
    let what = data.read_int32()?;
    let arg1 = data.read_int32()?;
    let _arg2 = data.read_int32()?;
    if data.read_int32()? != 0 {
        return Ok(None);
    }
    let _when = data.read_int64()?;
    let Some(envelope) = parcelable::read_bundle(data)? else {
        return Ok(None);
    };
    let Some(reply_to) = data.read_strong_binder()? else {
        return Ok(None);
    };
    let _sending_uid = data.read_int32()?;
    let _work_source_uid = data.read_int32()?;
    if data.remaining() != 0 {
        return Ok(None);
    }
    let Some(one_way) = bool_entry(&envelope, "oneWay") else {
        return Ok(None);
    };
    let Some(package) = string_entry(&envelope, "pkg") else {
        return Ok(None);
    };
    if package.is_empty() {
        return Ok(None);
    }
    let Some(request) = bundle_entry(&envelope, "data") else {
        return Ok(None);
    };
    Ok(Some(SendRequest {
        what,
        arg1,
        one_way,
        package: package.to_string(),
        request: request.clone(),
        reply_to,
    }))
}

fn encode_reply(what: i32, arg1: i32, bundle: &Bundle) -> Result<Parcel> {
    let mut parcel = Parcel::new();
    parcel.write_interface_token(MESSENGER_DESCRIPTOR)?;
    parcel.write_int32(1);
    parcel.write_int32(what);
    parcel.write_int32(arg1);
    parcel.write_int32(0);
    parcel.write_int32(0);
    parcel.write_int64(0);
    parcelable::write_bundle(&mut parcel, Some(bundle))?;
    parcel.write_strong_binder_opt(None);
    parcel.write_int32(0);
    parcel.write_int32(0);
    parcel.set_data_position(0);
    Ok(parcel)
}

fn is_plain_token_request(request: &Bundle) -> bool {
    if request
        .entries
        .iter()
        .any(|(key, _)| key == "delete" || key == "gcm.topic")
    {
        return false;
    }
    !matches!(
        request.get("scope"),
        Some(WireValue::Str(Some(scope))) if scope.starts_with("/topics/")
    )
}

struct GmsMessengerNode {
    profile: Profile,
    token: Arc<Mutex<Option<String>>>,
    pms: Arc<Mutex<PmsState>>,
    pending: Vec<PendingDelivery>,
}

impl GmsMessengerNode {
    fn caller_owns_package(&self, package: &str) -> bool {
        let Ok(uid) = i32::try_from(acos_parcel::calling_uid()) else {
            return false;
        };
        let pms = self.pms.lock().unwrap_or_else(PoisonError::into_inner);
        pms.packages_for_uid(uid)
            .iter()
            .any(|name| name == package)
    }

    fn response_bundle(&self, request: &SendRequest) -> Bundle {
        if self.profile != Profile::Scripted || request.what != WHAT_TOKEN_REQUEST {
            let mut bundle = Bundle::new();
            bundle.put("unsupported", WireValue::Bool(true));
            return bundle;
        }
        let token = if is_plain_token_request(&request.request) {
            self.token
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        } else {
            None
        };
        let mut data = Bundle::new();
        if let Some(token) = token.filter(|text| !text.is_empty()) {
            data.put("registration_id", WireValue::Str(Some(token)));
        } else {
            data.put(
                "error",
                WireValue::Str(Some(ERROR_SERVICE_NOT_AVAILABLE.to_string())),
            );
        }
        let mut outer = Bundle::new();
        outer.put("data", WireValue::Bundle(Some(data)));
        outer
    }
}

impl ServiceObject for GmsMessengerNode {
    fn call(
        &mut self,
        interface: &str,
        method: &acos_aidl::MethodInfo,
        _args: &[crate::value::Value],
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
        _reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != MESSENGER_DESCRIPTOR || code != IMESSENGER_SEND {
            return Ok(false);
        }
        let Ok(Some(request)) = decode_send(data) else {
            return Ok(true);
        };
        if request.what == WHAT_TOKEN_REQUEST && request.one_way {
            return Ok(true);
        }
        if !self.caller_owns_package(&request.package) {
            return Ok(true);
        }
        let bundle = self.response_bundle(&request);
        let Ok(data) = encode_reply(request.what, request.arg1, &bundle) else {
            return Ok(true);
        };
        self.pending.push(PendingDelivery {
            target: request.reply_to,
            interface: MESSENGER_DESCRIPTOR.to_string(),
            code: IMESSENGER_SEND,
            method: "send".to_string(),
            data,
        });
        Ok(true)
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.pending)
    }
}

/// The optional synthetic GMS module.
pub struct GmsModule {
    profile: Profile,
    token: Option<String>,
    token_cell: Option<Arc<Mutex<Option<String>>>>,
    synthetic_uid: Option<i32>,
    pushes: u64,
    pending_acks: u64,
    rejected_acks: u64,
}

impl GmsModule {
    /// A detached module with no token and zero counters.
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
            token: None,
            token_cell: None,
            synthetic_uid: None,
            pushes: 0,
            pending_acks: 0,
            rejected_acks: 0,
        }
    }

    /// The static manifest.
    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }

    fn reset(&mut self) {
        self.profile = Profile::Off;
        self.token = None;
        self.token_cell = None;
        self.synthetic_uid = None;
        self.pushes = 0;
        self.pending_acks = 0;
        self.rejected_acks = 0;
    }

    fn status_json(&self) -> Value {
        json!({
            "module": MODULE_ID,
            "profile": self.profile.as_str(),
            "label": format!("gms:{}(fcm)", self.profile.as_str()),
            "synthetic_package": SYNTHETIC_PACKAGE,
            "version_code": GMS_VERSION_CODE,
            "version_name": GMS_VERSION_NAME,
            "service": FCM_SERVICE,
            "fcm": {
                "token_set": self.token.is_some(),
            },
            "pushes": self.pushes,
            "pending_acks": self.pending_acks,
            "rejected_acks": self.rejected_acks,
            "spoofed_signature": false,
        })
    }
}

impl Default for GmsModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for GmsModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if profile != Profile::Stub && profile != Profile::Scripted {
            return Err(rejected(format!(
                "profile {profile} is not implemented; gms implements stub and scripted"
            )));
        }
        let token = parse_config(config)?;
        let manifest = synthetic_manifest();
        let uid = match host.install_synthetic_package(&manifest) {
            Ok(uid) => uid,
            Err(error) => {
                host.clear_host_owned_binds_for(SYNTHETIC_PACKAGE);
                self.reset();
                return Err(error);
            }
        };
        let pms = match host.pms_state() {
            Some(pms) => pms,
            None => {
                host.clear_host_owned_binds_for(SYNTHETIC_PACKAGE);
                let _ = host.remove_synthetic_package(SYNTHETIC_PACKAGE, uid);
                self.reset();
                return Err(rejected("package service is unavailable after synthetic install"));
            }
        };
        let token_cell = Arc::new(Mutex::new(token.clone()));
        host.register_dynamic(
            MESSENGER_DESCRIPTOR,
            Box::new(GmsMessengerNode {
                profile,
                token: Arc::clone(&token_cell),
                pms,
                pending: Vec::new(),
            }),
        );
        self.profile = profile;
        self.token = token;
        self.token_cell = Some(token_cell);
        self.synthetic_uid = Some(uid);
        self.pushes = 0;
        self.pending_acks = 0;
        self.rejected_acks = 0;
        Ok(())
    }

    fn detach(&mut self, host: &mut ServiceHost) -> Result<()> {
        host.clear_host_owned_binds_for(SYNTHETIC_PACKAGE);
        if let Some(uid) = self.synthetic_uid.take() {
            let _ = host.remove_synthetic_package(SYNTHETIC_PACKAGE, uid);
        }
        self.reset();
        Ok(())
    }

    fn control(&mut self, _host: &mut ServiceHost, op: &str, args: &Value) -> Result<Value> {
        if !self.profile.is_attached() {
            return Err(rejected(format!(
                "module is off, so {op:?} was not applied; attach gms:scripted"
            )));
        }
        match op {
            "status" => {
                ensure_empty_args("status", args)?;
                Ok(self.status_json())
            }
            "set_token" => {
                if self.profile == Profile::Stub {
                    return Err(rejected(
                        "profile stub rejects set_token; attach gms:scripted",
                    ));
                }
                let token = parse_set_token_args(args)?;
                if let Some(cell) = &self.token_cell {
                    *cell.lock().unwrap_or_else(PoisonError::into_inner) = Some(token.clone());
                }
                self.token = Some(token);
                Ok(self.status_json())
            }
            other => Err(rejected(format!(
                "unknown control op {other:?}; gms implements status and set_token"
            ))),
        }
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile == Profile::Off {
            report.reason = Some(
                "module is off; no synthetic com.google.android.gms package, SEND grant or FCM \
                 service is installed; attach gms:scripted"
                    .to_string(),
            );
            return report;
        }
        report.reason = Some(format!(
            "synthetic unsigned com.google.android.gms package with fcm profile {} (no signature \
             spoofing, no FCM connection)",
            self.profile.as_str()
        ));
        report.details = Some(self.status_json());
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(value: Value) -> ModuleConfig {
        ModuleConfig::from_json(MODULE_ID, &value).expect("object config")
    }

    fn expect_rejected(config: &ModuleConfig, must_not_contain: Option<&str>) -> String {
        let error = parse_config(config).expect_err("config must be rejected");
        assert!(matches!(error, ServiceError::ModuleRejected { .. }));
        let text = error.to_string();
        if let Some(secret) = must_not_contain {
            assert!(!text.contains(secret), "error leaked token: {text}");
        }
        text
    }

    #[test]
    fn config_accepts_empty_and_valid_fcm_tokens_without_exposing_them() {
        assert_eq!(parse_config(&ModuleConfig::default()).unwrap(), None);
        assert_eq!(parse_config(&config(Value::Null)).unwrap(), None);
        assert_eq!(
            parse_config(&config(json!({"fcm": {}}))).unwrap(),
            None
        );
        let token = "secret-fcm-token-value";
        let parsed = parse_config(&config(json!({"fcm": {"token": token}})))
            .expect("token accepted")
            .expect("token set");
        assert_eq!(parsed, token);

        let mut module = GmsModule::new();
        module.profile = Profile::Scripted;
        module.token = Some(token.to_string());
        let status = module.status_json().to_string();
        assert!(!status.contains(token), "status leaked token: {status}");
        assert_eq!(status.matches("\"token_set\":true").count(), 1);
    }

    #[test]
    fn config_rejects_unknown_keys_wrong_types_and_invalid_tokens() {
        expect_rejected(
            &config(json!({"token": "leak-me"})),
            Some("leak-me"),
        );
        expect_rejected(
            &config(json!({"fcm": {"other": "leak-me"}})),
            Some("leak-me"),
        );
        expect_rejected(
            &config(json!({"fcm": "leak-me"})),
            Some("leak-me"),
        );
        expect_rejected(&config(json!({"fcm": null})), None);
        expect_rejected(&config(json!({"fcm": []})), None);
        expect_rejected(&config(json!({"fcm": {"token": null}})), None);
        expect_rejected(&config(json!({"fcm": {"token": 123}})), None);
        expect_rejected(&config(json!({"fcm": {"token": true}})), None);
        expect_rejected(&config(json!({"fcm": {"token": ""}})), None);
        let oversized = "x".repeat(MAX_TOKEN_BYTES + 1);
        let error = expect_rejected(
            &config(json!({"fcm": {"token": oversized}})),
            Some(&oversized),
        );
        assert!(error.contains("4096"));
        let max = "y".repeat(MAX_TOKEN_BYTES);
        assert_eq!(
            parse_config(&config(json!({"fcm": {"token": max}}))).unwrap(),
            Some(max)
        );
    }

    #[test]
    fn set_token_args_validate_and_stub_refuses_without_mutation() {
        assert_eq!(
            parse_set_token_args(&json!({"token": "new-token"})).unwrap(),
            "new-token"
        );
        let secret = "set-token-secret-value";
        let oversized = "x".repeat(MAX_TOKEN_BYTES + 1);
        let bad = [
            (json!(null), "object"),
            (json!("text"), "object"),
            (json!({"token": ""}), "empty"),
            (json!({"token": 123}), "string"),
            (json!({"token": true}), "string"),
            (json!({"token": null}), "string"),
            (json!({"token": secret, "extra": 1}), "unknown"),
            (json!({"other": secret}), "unknown"),
            (json!({}), "requires"),
            (json!({"token": oversized}), "4096"),
        ];
        for (args, needle) in bad {
            let error = parse_set_token_args(&args).expect_err("invalid set_token args");
            assert!(matches!(error, ServiceError::ModuleRejected { .. }));
            let text = error.to_string();
            assert!(text.contains(needle), "{args:?}: {text}");
            assert!(!text.contains(secret), "error leaked token: {text}");
            assert!(!text.contains(&oversized), "error leaked oversized token");
        }
        let max = "z".repeat(MAX_TOKEN_BYTES);
        assert_eq!(
            parse_set_token_args(&json!({"token": max})).unwrap(),
            max
        );

        let mut module = GmsModule::new();
        module.profile = Profile::Stub;
        module.token = Some("stub-token".to_string());
        let mut host = ServiceHost::new();
        let error = module
            .control(&mut host, "set_token", &json!({"token": "replacement"}))
            .expect_err("stub rejects set_token");
        assert!(matches!(error, ServiceError::ModuleRejected { .. }));
        assert!(!error.to_string().contains("replacement"));
        assert_eq!(module.token.as_deref(), Some("stub-token"));
        assert_eq!(module.profile, Profile::Stub);
    }

    #[test]
    fn synthetic_manifest_describes_the_unsigned_gms_package() {
        let manifest = synthetic_manifest();
        assert_eq!(manifest.package, SYNTHETIC_PACKAGE);
        assert_eq!(manifest.version_code, Some(230_000_000));
        assert_eq!(manifest.version_name.as_deref(), Some("23.0.0"));
        assert_eq!(manifest.target_sdk, Some(34));
        assert_eq!(manifest.permissions.len(), 1);
        assert_eq!(manifest.permissions[0].name, SEND_PERMISSION);
        assert_eq!(
            manifest.permissions[0].protection_level.as_deref(),
            Some("normal")
        );
        assert_eq!(manifest.uses_permissions.len(), 1);
        assert_eq!(manifest.uses_permissions[0].name, SEND_PERMISSION);
        assert_eq!(manifest.activities.len(), 0);
        assert_eq!(manifest.receivers.len(), 0);
        assert_eq!(manifest.providers.len(), 0);
        assert_eq!(manifest.services.len(), 1);
        let service = &manifest.services[0];
        assert_eq!(service.name, FCM_SERVICE);
        assert_eq!(service.exported, Some(true));
        assert_eq!(service.intent_filters.len(), 1);
        assert_eq!(
            service.intent_filters[0].actions,
            vec![ACTION_C2DM_REGISTER.to_string()]
        );
    }

    #[test]
    fn off_module_reports_off_and_refuses_status() {
        let mut module = GmsModule::new();
        let report = module.report();
        assert!(!report.attached);
        assert_eq!(report.profile, None);
        assert!(report.reason.as_deref().is_some_and(|r| !r.is_empty()));
        assert!(report.details.is_none());
        let mut host = ServiceHost::new();
        let error = module
            .control(&mut host, "status", &Value::Null)
            .expect_err("off module refuses");
        assert!(matches!(error, ServiceError::ModuleRejected { .. }));
    }

    #[test]
    fn manifest_is_valid_with_stub_and_scripted_profiles() {
        let manifest = manifest_ref();
        manifest.validate().expect("valid manifest");
        assert_eq!(manifest.id, "gms");
        assert_eq!(manifest.version, "0.1.0");
        assert_eq!(manifest.profiles, &[Profile::Stub, Profile::Scripted]);
        assert_eq!(
            crate::module::default_profile(manifest),
            Profile::Scripted
        );
        assert_eq!(manifest.budget.ram_mib, 1);
        assert_eq!(manifest.budget.startup_ms, 5);
        assert_eq!(manifest.attach, AttachMode::Hot);
        assert_eq!(manifest.security, SecurityClass::InProcess);
    }
}
