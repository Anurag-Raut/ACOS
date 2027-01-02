//! `system.notifications` — the notification layer as a module (MODNOTIF4).
//!
//! `core` answers `android.app.INotificationManager` with a *recorder*
//! (`declared::NotificationService`): it stores `(package, id)` and an empty
//! list for `getActiveNotifications`, because Raydo had no status bar. This
//! module is the real state: channels, posted notifications with the decoded
//! title/text/actions/channel and the content `PendingIntent` *sender*, the
//! `POST_NOTIFICATIONS` gate, foreground-service notifications, and control ops
//! an agent or scenario can drive (`list`, `tap`, `action`, `dismiss`).
//!
//! It takes the `notification` name over from `core` (same descriptor, so
//! `ServiceHost::end_scope` restores core's factory and binder on detach —
//! MODNOTIF2 proved that path).
//!
//! ## What Android does, and what this does
//!
//! * **`POST_NOTIFICATIONS`.** From API 33 a notification is dropped unless the
//!   app holds `android.permission.POST_NOTIFICATIONS`
//!   (`NotificationManagerService.enqueueNotificationInternal` →
//!   `checkDisqualifyingFeatures`). The gate reads the same
//!   [`crate::permissions::PermissionStore`] `IPermissionManager`,
//!   `PackageManager.checkPermission` and `ActivityManager.checkPermission` read
//!   (the store the `permissions` module writes), and `targetSdk < 33` is
//!   exempt exactly as AOSP is. A dropped notification is **recorded** — the app
//!   gets no exception, which is what a real device does.
//! * **`areNotificationsEnabled`** answers the same gate, so an app that checks
//!   it before posting sees the truth.
//! * **`tap`** fires the notification's content `PendingIntent` through the
//!   sender record (`AmsState::send_pending_intent`), i.e. the same delivery a
//!   real `IIntentSender.send` would perform: the target activity is started by
//!   the system. Whether the *guest* draws the second activity is the
//!   system→app `LaunchActivityItem` work (MPROC), so `tap` also reports the
//!   sender evidence (`start_result`) — the assertion an ART run can make today.
//! * **`action`** fires an action's `actionIntent` the same way (index-based,
//!   like `Notification.Action`).
//! * **`dismiss`/`cancelAll`** remove the record; a foreground-service
//!   notification cannot be dismissed (AOSP keeps it until the service stops —
//!   `NotificationManagerService.cancelNotificationWithTag` refuses to remove an
//!   FGS notification whose service is still running).
//!
//! Control ops: `list`, `tap {id|tag|title|text}`, `action {id, index}`,
//! `dismiss {id|tag}`. Launch config: `{"grant": [...]}` applies to the
//! permission store (the `permissions` module owns the store, so the config is
//! shared), `{"target_sdk": 34}` overrides the API level the gate uses.

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::error::{Result, ServiceError};
use crate::host::{CallResult, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::parcelable::parceled_list_of;
use crate::permissions::{PermissionStore, PERMISSION_GRANTED};
use crate::value::{Parcelable, Value as WireValue};

/// The `ServiceManager` name this module takes over from `core`.
pub const SERVICE_NAME: &str = "notification";
/// The AIDL descriptor of the interface it serves.
pub const DESCRIPTOR: &str = "android.app.INotificationManager";
/// The module id.
pub const MODULE_ID: &str = "system.notifications";
/// `android.permission.POST_NOTIFICATIONS` (`Manifest.permission`).
pub const POST_NOTIFICATIONS: &str = "android.permission.POST_NOTIFICATIONS";

/// SYSUI1: the guest system-UI app that draws the notification shade
/// (`com.android.systemui`, the package a real device's shade lives in).
pub const SHADE_PACKAGE: &str = "com.android.systemui";
/// SYSUI1: the shade activity (`package/class`, as a launch intent names it).
pub const SHADE_COMPONENT: &str = "com.android.systemui/.ShadeActivity";
/// SYSUI2: the shade activity's class (`ShadeActivity` in `com.android.systemui`).
pub const SHADE_ACTIVITY: &str = "com.android.systemui.ShadeActivity";
/// SYSUI1: the control op that opens the shade.
pub const OPEN_SHADE: &str = "open_shade";
/// SYSUI2: launch extra — one key per row, `"<package>:<user>:<id>:<tag>"` (`tag` may be empty).
pub const SHADE_EXTRA_KEYS: &str = "raydo.shade.keys";
/// SYSUI2: launch extra — one `android.title` per row.
pub const SHADE_EXTRA_TITLES: &str = "raydo.shade.titles";
/// SYSUI2: launch extra — one `android.text` per row.
pub const SHADE_EXTRA_TEXTS: &str = "raydo.shade.texts";
/// SYSUI2: launch extra — one comma-joined action-title list per row.
pub const SHADE_EXTRA_ACTIONS: &str = "raydo.shade.actions";
/// SYSUI2: result extra — the key of the row the user tapped.
pub const SHADE_EXTRA_TAPPED: &str = "raydo.shade.tapped";
/// SYSUI3: launch extra prefix — one full `android.app.Notification` payload per
/// row (`raydo.shade.notification.<i>`), so the guest rebuilds stock content views.
pub const SHADE_EXTRA_NOTIFICATION_PREFIX: &str = "raydo.shade.notification.";
/// SYSUI3: result extra — the shade operation (`tap`, `action`, `dismiss`,
/// `clear_all`, `reply`); absent means `tap`.
pub const SHADE_EXTRA_OP: &str = "raydo.shade.op";
/// SYSUI3: result extra — the action index the result names.
pub const SHADE_EXTRA_ACTION: &str = "raydo.shade.action";
/// SYSUI3: result extra — the `RemoteInput` result key of an inline reply.
pub const SHADE_EXTRA_REPLY_KEY: &str = "raydo.shade.reply_key";
/// SYSUI3: result extra — the inline reply text.
pub const SHADE_EXTRA_REPLY_TEXT: &str = "raydo.shade.reply_text";
/// SYSUI5: launch extra — the shade system app shows a heads-up notification.
pub const SHADE_EXTRA_HEADS_UP: &str = "raydo.shade.heads_up";
/// SYSUI5: launch extra — the heads-up stays until the user hides it (full-screen intent).
pub const SHADE_EXTRA_HEADS_UP_STICKY: &str = "raydo.shade.heads_up_sticky";
/// `Notification.CallStyle` template class name (`android.template`).
pub const CALL_STYLE_TEMPLATE: &str = "android.app.Notification$CallStyle";
/// `Notification.CallStyle` call type extra (`android.callType`).
pub const EXTRA_CALL_TYPE: &str = "android.callType";
/// `NotificationManager.IMPORTANCE_HIGH`.
pub const IMPORTANCE_HIGH: i32 = 4;
/// `config: {"shade_apk": …}` override for the shade system app.
pub const SHADE_APK_CONFIG: &str = "shade_apk";
/// Environment override for the shade system app.
pub const SHADE_APK_ENV: &str = "RAYDO_SYSTEMUI_APK";
/// Installed image-relative system-app APK (`tools/release/install.sh`).
pub const SHADE_APK_IMAGE_REL: &str = ".cache/boot/android-34/system-apps/com.android.systemui.apk";
/// Workspace-relative default build output.
pub const SHADE_APK_REL: &str = "fixtures/build/apps/systemui.apk";

/// The `ServiceManager` name -> descriptor pairs this module serves.
pub const SERVICES: &[ServiceProvide] = &[ServiceProvide {
    name: SERVICE_NAME,
    descriptor: DESCRIPTOR,
}];

const STATUS_BAR_NOTIFICATION: &str = "android.service.notification.StatusBarNotification";
const NOTIFICATION_FLAGS_FIELD: usize = 13;

/// `Notification.FLAG_ONGOING_EVENT`.
pub const FLAG_ONGOING_EVENT: i32 = 0x2;
/// `Notification.FLAG_FOREGROUND_SERVICE`.
pub const FLAG_FOREGROUND_SERVICE: i32 = 0x40;

const CONTROL_OPS: [ControlOp; 7] = [
    ControlOp {
        name: "list",
        args: "none — every posted notification with id/tag/title/text/channel/actions/content sender",
    },
    ControlOp {
        name: "tap",
        args: "{id} or {tag} or {title}/{text} — fire the content PendingIntent (starts the target activity)",
    },
    ControlOp {
        name: "action",
        args: "{id, index} — fire action `index`'s PendingIntent",
    },
    ControlOp {
        name: "dismiss",
        args: "{id} or {tag} — remove the notification, like a user swipe (ongoing and foreground-service notifications are refused)",
    },
    ControlOp {
        name: "state",
        args: "none — channels, posted, dropped (POST_NOTIFICATIONS), taps and the gate",
    },
    ControlOp {
        name: OPEN_SHADE,
        args: "none — open the notification shade: start the com.android.systemui system app's ShadeActivity with one stock content-view row per posted notification; top-edge swipe down, expandNotificationsPanel and Back/swipe-up/outside-close keep the app resumed and toggle its window focus; an IMPORTANCE_HIGH post opens a heads-up overlay",
    },
    ControlOp {
        name: "status_bar",
        args: "{} to query the optional status bar strip snapshot (enabled, visible, light_icons, icon_color, clock, timezone, offset_ms, notifications, battery_level, battery_charging, wifi_enabled, wifi_connected); {enabled: bool} to turn the strip on or off; launch config {status_bar: true} also opts in",
    },
];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "notification channels, POST_NOTIFICATIONS gate, posted records with stock content-view shade and heads-up rows in the system-UI app, taps/actions/inline replies fired through the real PendingIntent sender, dismiss/clear, and an opt-in status bar strip (launch config status_bar, off by default) drawing clock, notification, battery and Wi-Fi glyphs",
        services: SERVICES,
        replaces: &[SERVICE_NAME],
        process_initializers: &[],
        features: &[],
        providers: &[],
        broadcasts: &[],
        windows: &[],
        // SYSUI2: the shade is this module's system app (ADR-0029 amendment:
        // system UI comes from system apps in the guest).
        system_apps: &[SHADE_PACKAGE],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Real],
        budget: Budget {
            ram_mib: 1,
            startup_ms: 2,
        },
        attach: AttachMode::Hot,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

/// One action of a posted notification.
#[derive(Debug, Clone, PartialEq)]
pub struct PostedAction {
    /// The action's index in `Notification.actions`.
    pub index: usize,
    /// `Notification.Action.title` (`TextUtils` written).
    pub title: String,
    /// The `PendingIntent` sender binder, when the action has one.
    pub sender: Option<u64>,
    /// `RemoteInput` result keys the action carries, in order.
    pub remote_input_keys: Vec<String>,
}

/// One posted notification.
#[derive(Debug, Clone, PartialEq)]
pub struct PostedNotification {
    /// The posting package.
    pub package: String,
    /// The posting user (`enqueueNotificationWithTag`'s `userId`).
    pub user_id: i32,
    pub uid: i32,
    pub initial_pid: i32,
    pub post_time: i64,
    /// `NotificationManager.notify(id, …)`.
    pub id: i32,
    /// `notify(tag, id, …)`.
    pub tag: Option<String>,
    /// `Notification.getChannelId()`.
    pub channel: Option<String>,
    /// `EXTRA_TITLE` (`android.title`) from the extras bundle.
    pub title: Option<String>,
    /// `EXTRA_TEXT` (`android.text`).
    pub text: Option<String>,
    /// `Notification.flags`.
    pub flags: i32,
    /// The actions, in order.
    pub actions: Vec<PostedAction>,
    /// The content `PendingIntent` sender binder.
    pub content_sender: Option<u64>,
    /// `true` when the notification is a foreground-service notification and the
    /// service is still running.
    pub foreground_service: bool,
    /// The channel importance at post time.
    pub importance: i32,
    /// `Notification.fullScreenIntent` is not null.
    pub full_screen_intent: bool,
    /// `Notification.getCategory()`.
    pub category: Option<String>,
    /// The style template class (`android.template`).
    pub template: Option<String>,
    /// The `android.callType` extra, when present.
    pub call_type: Option<i32>,
    /// The full decoded `android.app.Notification` payload, so the shade guest
    /// can rebuild stock content views from it.
    pub payload: Parcelable,
}

impl PostedNotification {
    fn set_flag(&mut self, flag: i32, on: bool) {
        let apply = |flags: i32| if on { flags | flag } else { flags & !flag };
        self.flags = apply(self.flags);
        if let Parcelable::Ordered { values, .. } = &mut self.payload {
            if let Some(WireValue::Int(flags)) = values.get_mut(NOTIFICATION_FLAGS_FIELD) {
                *flags = apply(*flags);
            }
        }
    }

    fn status_bar_notification(&self) -> WireValue {
        let absent = || WireValue::Cond {
            present: false,
            values: Vec::new(),
        };
        WireValue::Parcelable(Parcelable::ordered(
            STATUS_BAR_NOTIFICATION,
            vec![
                WireValue::Str(Some(self.package.clone())),
                WireValue::Str(Some(self.package.clone())),
                WireValue::Int(self.id),
                self.tag.as_ref().map_or_else(absent, |tag| WireValue::Cond {
                    present: true,
                    values: vec![WireValue::Str(Some(tag.clone()))],
                }),
                WireValue::Int(self.uid),
                WireValue::Int(self.initial_pid),
                WireValue::Parcelable(self.payload.clone()),
                WireValue::Parcelable(Parcelable::ordered(
                    "android.os.UserHandle",
                    vec![WireValue::Int(self.user_id)],
                )),
                WireValue::Long(self.post_time),
                absent(),
                absent(),
            ],
        ))
    }

    /// `true` when the notification is ongoing (`FLAG_ONGOING_EVENT`).
    #[must_use]
    pub fn is_ongoing(&self) -> bool {
        self.flags & FLAG_ONGOING_EVENT != 0
    }

    /// `BaseHeadsUpManager.isCriticalCallNotif`: a CallStyle incoming call or
    /// an ongoing notification in the call category.
    #[must_use]
    pub fn is_critical_call(&self) -> bool {
        let incoming_call = self.template.as_deref() == Some(CALL_STYLE_TEMPLATE)
            && self.call_type == Some(1);
        incoming_call || (self.is_ongoing() && self.category.as_deref() == Some("call"))
    }

    /// A JSON view (the control ops and the module report).
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "package": self.package,
            "id": self.id,
            "tag": self.tag,
            "channel": self.channel,
            "title": self.title,
            "text": self.text,
            "flags": self.flags,
            "foreground_service": self.foreground_service,
            "ongoing": self.is_ongoing(),
            "importance": self.importance,
            "full_screen_intent": self.full_screen_intent,
            "category": self.category,
            "template": self.template,
            "call_type": self.call_type,
            "critical_call": self.is_critical_call(),
            "actions": self.actions.iter().map(|a| json!({
                "index": a.index,
                "title": a.title,
                "sender": a.sender,
                "remote_inputs": a.remote_input_keys,
            })).collect::<Vec<_>>(),
            "content_intent_sender": self.content_sender,
        })
    }

    fn matches(&self, query: &TapQuery) -> bool {
        if let Some(id) = query.id {
            if self.id != id {
                return false;
            }
        }
        if let Some(tag) = &query.tag {
            if self.tag.as_deref() != Some(tag.as_str()) {
                return false;
            }
        }
        if let Some(title) = &query.title {
            if self.title.as_deref() != Some(title.as_str()) {
                return false;
            }
        }
        if let Some(text) = &query.text {
            if self.text.as_deref() != Some(text.as_str()) {
                return false;
            }
        }
        query.id.is_some() || query.tag.is_some() || query.title.is_some() || query.text.is_some()
    }
}

/// How a control op names the notification it acts on.
#[derive(Debug, Default, Clone)]
pub struct TapQuery {
    /// `NotificationManager.notify(id, …)`.
    pub id: Option<i32>,
    /// `notify(tag, id, …)`.
    pub tag: Option<String>,
    /// The `android.title` extra.
    pub title: Option<String>,
    /// The `android.text` extra.
    pub text: Option<String>,
}

/// One channel the app created.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelRecord {
    /// Posting package.
    pub package: String,
    /// `NotificationChannel.getId()`.
    pub id: String,
    /// `getName()`.
    pub name: Option<String>,
    /// `getImportance()`.
    pub importance: i32,
}

/// One notification the `POST_NOTIFICATIONS` gate dropped.
#[derive(Debug, Clone, PartialEq)]
pub struct DroppedNotification {
    /// Posting package.
    pub package: String,
    /// The id it would have had.
    pub id: i32,
    /// Why it was dropped.
    pub reason: String,
}

/// One `tap`/`action` that fired a sender.
#[derive(Debug, Clone, PartialEq)]
pub struct FiredNotification {
    /// The notification id.
    pub id: i32,
    /// The action index, or `None` for a content tap.
    pub action: Option<usize>,
    /// The sender binder that was fired.
    pub sender: u64,
    /// `Ok(status)` from the delivery path, or the structured error.
    pub result: std::result::Result<i32, String>,
}

/// One active heads-up entry, ranked by the stock `HeadsUpEntry.compareTo`.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveHeadsUp {
    /// The posted notification key (`<package>:<user>:<id>:<tag>`).
    pub key: String,
    /// Monotonic post sequence (newest wins after the stock classes).
    pub seq: u64,
    /// The notification has a full-screen intent (sticky and ranked first).
    pub full_screen_intent: bool,
    /// The notification is a critical call (`isCriticalCallNotif`).
    pub critical_call: bool,
}

fn heads_up_order(a: &ActiveHeadsUp, b: &ActiveHeadsUp) -> std::cmp::Ordering {
    b.full_screen_intent
        .cmp(&a.full_screen_intent)
        .then_with(|| b.critical_call.cmp(&a.critical_call))
        .then_with(|| b.seq.cmp(&a.seq))
        .then_with(|| a.key.cmp(&b.key))
}

/// The notification state a session's module owns.
#[derive(Debug, Default)]
pub struct NotificationStore {
    /// `mChannels` per package.
    pub channels: Vec<ChannelRecord>,
    /// Posted notifications, newest last.
    pub posted: Vec<PostedNotification>,
    /// Notifications the `POST_NOTIFICATIONS` gate dropped.
    pub dropped: Vec<DroppedNotification>,
    /// Every sender a `tap`/`action` fired.
    pub fired: Vec<FiredNotification>,
    /// Active heads-up entries; the top one is shown.
    pub heads_up: Vec<ActiveHeadsUp>,
    /// Monotonic heads-up post sequence.
    pub heads_up_seq: u64,
    /// The permission table the gate reads (`None` = no table, which is the
    /// conformance kit's bare host).
    pub permissions: Option<Arc<Mutex<PermissionStore>>>,
    /// The package the store speaks for (the session's app).
    pub package: String,
    /// The target SDK the gate uses (default: the image's API level, 34).
    pub target_sdk: i32,
    /// The optional status bar strip state to keep the notification count in.
    pub strip: Option<Arc<Mutex<crate::status_strip::StatusStripState>>>,
}

impl NotificationStore {
    /// A store for `package`.
    #[must_use]
    pub fn new(package: impl Into<String>) -> Self {
        Self {
            package: package.into(),
            target_sdk: 34,
            ..Self::default()
        }
    }

    /// `areNotificationsEnabled`: the `POST_NOTIFICATIONS` gate.
    ///
    /// AOSP (`NotificationManagerService.areNotificationsEnabledForPackageImpl`)
    /// exempts an app whose `targetSdk` is below 33 (the permission did not
    /// exist when it was written), and every app when no runtime table exists.
    #[must_use]
    pub fn notifications_enabled(&self) -> bool {
        let Some(store) = &self.permissions else {
            return true;
        };
        if self.target_sdk < 33 {
            return true;
        }
        let mut store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        store.check(POST_NOTIFICATIONS) == PERMISSION_GRANTED
    }

    /// The gate plus the record. Returns whether it was posted.
    pub fn post(&mut self, notification: PostedNotification) -> bool {
        if !self.notifications_enabled() {
            self.dropped.push(DroppedNotification {
                package: notification.package.clone(),
                id: notification.id,
                reason: format!(
                    "{POST_NOTIFICATIONS} is not granted (targetSdk {}); \
                     NotificationManagerService drops the notification",
                    self.target_sdk
                ),
            });
            return false;
        }
        // `notify(tag, id, …)` replaces the previous notification with the same
        // (package, tag, id) — `NotificationManagerService.enqueueNotification`.
        self.posted.retain(|posted| {
            !(posted.package == notification.package
                && posted.user_id == notification.user_id
                && posted.id == notification.id
                && posted.tag == notification.tag)
        });
        self.posted.push(notification);
        self.sync_strip();
        true
    }

    fn status_bar_notifications(&self, package: &str) -> Vec<WireValue> {
        self.posted
            .iter()
            .filter(|posted| posted.package == package)
            .map(PostedNotification::status_bar_notification)
            .collect()
    }

    /// Copy the posted count into the optional status bar strip state.
    pub fn sync_strip(&self) {
        if let Some(strip) = &self.strip {
            strip
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .notifications = self.posted.len();
        }
    }

    /// Record a heads-up arrival and answer whether the new entry takes the
    /// display (`Some(sticky)` when it replaces the active heads-up, `None`
    /// when a higher-ranked entry stays on screen).
    pub fn show_heads_up(
        &mut self,
        key: &str,
        importance: i32,
        full_screen_intent: bool,
        critical_call: bool,
    ) -> Option<bool> {
        self.heads_up.retain(|entry| entry.key != key);
        if importance < IMPORTANCE_HIGH {
            return None;
        }
        self.heads_up_seq = self.heads_up_seq.saturating_add(1);
        let candidate = ActiveHeadsUp {
            key: key.to_string(),
            seq: self.heads_up_seq,
            full_screen_intent,
            critical_call,
        };
        if let Some(current) = self.heads_up.first() {
            if heads_up_order(&candidate, current) != std::cmp::Ordering::Less {
                return None;
            }
        }
        let sticky = candidate.full_screen_intent;
        self.heads_up.clear();
        self.heads_up.push(candidate);
        Some(sticky)
    }

    /// The top heads-up entry by the stock ranking order.
    #[must_use]
    pub fn top_heads_up(&self) -> Option<&ActiveHeadsUp> {
        self.heads_up.iter().min_by(|a, b| heads_up_order(a, b))
    }

    fn prune_heads_up(&mut self) {
        self.heads_up.retain(|entry| {
            self.posted.iter().any(|posted| shade_key(posted) == entry.key)
        });
    }

    /// Remove one notification (`cancelNotificationWithTag`).
    pub fn cancel(&mut self, package: &str, tag: Option<&str>, id: i32) -> bool {
        let before = self.posted.len();
        self.posted.retain(|posted| {
            !(posted.package == package
                && posted.id == id
                && (tag.is_none() || posted.tag.as_deref() == tag))
        });
        self.prune_heads_up();
        let removed = self.posted.len() != before;
        self.sync_strip();
        removed
    }

    /// Remove every notification of `package`.
    pub fn cancel_all(&mut self, package: &str) -> usize {
        let before = self.posted.len();
        self.posted.retain(|posted| posted.package != package);
        self.prune_heads_up();
        self.sync_strip();
        before - self.posted.len()
    }

    /// The importance of a channel the package created (0 when unknown).
    #[must_use]
    pub fn channel_importance(&self, package: &str, channel: Option<&str>) -> i32 {
        let Some(channel) = channel else {
            return 0;
        };
        self.channels
            .iter()
            .find(|record| record.package == package && record.id == channel)
            .map(|record| record.importance)
            .unwrap_or(0)
    }

    /// The JSON the control op and the report use.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "package": self.package,
            "target_sdk": self.target_sdk,
            "notifications_enabled": self.notifications_enabled(),
            "channels": self.channels.iter().map(|c| json!({
                "package": c.package,
                "id": c.id,
                "name": c.name,
                "importance": c.importance,
            })).collect::<Vec<_>>(),
            "posted": self.posted.iter().map(PostedNotification::to_json).collect::<Vec<_>>(),
            "dropped": self.dropped.iter().map(|d| json!({
                "package": d.package,
                "id": d.id,
                "reason": d.reason,
            })).collect::<Vec<_>>(),
            "fired": self.fired.iter().map(|f| json!({
                "id": f.id,
                "action": f.action,
                "sender": f.sender,
                "result": match &f.result {
                    Ok(status) => json!({"start_result": status}),
                    Err(error) => json!({"error": error}),
                },
            })).collect::<Vec<_>>(),
            "heads_up": self.heads_up.iter().map(|entry| json!({
                "key": entry.key,
                "seq": entry.seq,
                "full_screen_intent": entry.full_screen_intent,
                "critical_call": entry.critical_call,
            })).collect::<Vec<_>>(),
            "top_heads_up": self.top_heads_up().map(|entry| entry.key.clone()),
        })
    }
}

/// Decoded pieces of an `android.app.Notification` payload.
///
/// Field indices are the MODNOTIF3 codec's (`parcelable.rs`,
/// `android.app.Notification`), which is byte-verified against the real
/// `writeToParcelImpl`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct NotificationFacts {
    /// `Notification.flags`.
    pub flags: i32,
    /// `Notification.number`.
    pub number: i32,
    /// `mChannelId`.
    pub channel: Option<String>,
    /// `android.title` from the extras bundle.
    pub title: Option<String>,
    /// `android.text` from the extras bundle.
    pub text: Option<String>,
    /// The content `PendingIntent` sender binder.
    pub content_sender: Option<u64>,
    /// `Notification.fullScreenIntent` is not null.
    pub full_screen_intent: bool,
    /// `Notification.getCategory()`.
    pub category: Option<String>,
    /// The style template class (`android.template`).
    pub template: Option<String>,
    /// The `android.callType` extra, when present.
    pub call_type: Option<i32>,
    /// The actions.
    pub actions: Vec<PostedAction>,
}

/// `Cond` field -> the first nested value.
fn cond_first<'a>(payload: &'a Parcelable, index: usize) -> Option<&'a WireValue> {
    match payload.field(index) {
        Some(WireValue::Cond {
            present: true,
            values,
        }) => values.first(),
        _ => None,
    }
}

/// `Cond[Str8]` field -> the string.
fn cond_string(payload: &Parcelable, index: usize) -> Option<String> {
    cond_first(payload, index)
        .and_then(WireValue::as_str)
        .map(str::to_string)
}

/// A `PendingIntent` field -> the sender binder id it wraps.
fn cond_sender(payload: &Parcelable, index: usize) -> Option<u64> {
    cond_first(payload, index)
        .and_then(WireValue::as_parcelable)
        .and_then(|intent| intent.field(0))
        .and_then(WireValue::as_binder)
        .map(|binder| binder.0)
}

/// Decode the notification payload the framework serialised.
///
/// Returns an error for a payload that is not a notification; every field the
/// app did not set is `None`, never a guess.
pub fn decode_notification(payload: &Parcelable) -> Result<NotificationFacts> {
    if payload.class() != Some("android.app.Notification") {
        return Err(ServiceError::BadRequest {
            interface: DESCRIPTOR.into(),
            method: "enqueueNotificationWithTag".into(),
            detail: format!(
                "expected an android.app.Notification payload, got {}",
                payload.class().unwrap_or("<none>")
            ),
        });
    }
    let extras = match payload.field(27) {
        Some(WireValue::Bundle(Some(bundle))) => bundle.clone(),
        _ => crate::value::Bundle::new(),
    };
    let string_extra = |key: &str| {
        extras
            .get(key)
            .and_then(WireValue::as_str)
            .map(str::to_string)
    };
    let actions = match payload.field(28) {
        Some(WireValue::List(Some(items))) => items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                item.as_parcelable().map(|action| {
                    let remote_input_keys = match action.field(4) {
                        Some(WireValue::List(Some(inputs))) => inputs
                            .iter()
                            .filter_map(|input| {
                                input
                                    .as_parcelable()
                                    .and_then(|input| input.field(0))
                                    .and_then(WireValue::as_str)
                                    .map(str::to_string)
                            })
                            .collect(),
                        _ => Vec::new(),
                    };
                    PostedAction {
                        index,
                        title: action
                            .field(1)
                            .and_then(WireValue::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        sender: cond_sender(&action, 2),
                        remote_input_keys,
                    }
                })
            })
            .collect(),
        _ => Vec::new(),
    };
    Ok(NotificationFacts {
        flags: payload.field(13).and_then(WireValue::as_int).unwrap_or(0),
        number: payload.field(5).and_then(WireValue::as_int).unwrap_or(0),
        channel: cond_string(payload, 34),
        title: string_extra("android.title"),
        text: string_extra("android.text"),
        content_sender: cond_sender(payload, 6),
        full_screen_intent: matches!(
            payload.field(22),
            Some(WireValue::Cond { present: true, .. })
        ),
        category: payload.field(24).and_then(WireValue::as_str).map(str::to_string),
        template: string_extra("android.template"),
        call_type: extras.get(EXTRA_CALL_TYPE).and_then(WireValue::as_int),
        actions,
    })
}

/// The module.
pub struct NotificationsModule {
    profile: Profile,
    store: Option<Arc<Mutex<NotificationStore>>>,
    fire: Option<crate::host::FireSender>,
    configured: Option<Value>,
}

impl NotificationsModule {
    /// A detached module.
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
            store: None,
            fire: None,
            configured: None,
        }
    }

    /// The manifest.
    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }
}

impl Default for NotificationsModule {
    fn default() -> Self {
        Self::new()
    }
}

/// The `INotificationManager` face, over the shared store.
pub struct NotificationsService {
    store: Arc<Mutex<NotificationStore>>,
    core: Option<crate::declared::NotificationService>,
    a11y: Option<Arc<Mutex<crate::misc::A11yState>>>,
    atms: Option<Arc<Mutex<crate::atms::AtmsState>>>,
}

impl NotificationsService {
    fn store(&self) -> std::sync::MutexGuard<'_, NotificationStore> {
        self.store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn core_call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        args: &[WireValue],
    ) -> Result<CallResult> {
        match &mut self.core {
            Some(core) => core.call(interface, method, args),
            None => Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            }),
        }
    }

    pub fn stop_foreground(&mut self, package: &str, id: i32, remove: bool, clear_ongoing: bool) {
        let mut store = self.store();
        if remove {
            store
                .posted
                .retain(|p| !(p.package == package && p.id == id && p.tag.is_none()));
            store.sync_strip();
            return;
        }
        for posted in store
            .posted
            .iter_mut()
            .filter(|p| p.package == package && p.id == id && p.tag.is_none())
        {
            posted.foreground_service = false;
            posted.set_flag(FLAG_FOREGROUND_SERVICE, false);
            if clear_ongoing {
                posted.set_flag(FLAG_ONGOING_EVENT, false);
            }
        }
    }
}

/// The channel payload's id/name/importance (`parcelable.rs`,
/// `android.app.NotificationChannel`: byte-conditional id, name).
fn channel_record(package: &str, payload: &Parcelable) -> Option<ChannelRecord> {
    let id = cond_string(payload, 0)?;
    Some(ChannelRecord {
        package: package.to_string(),
        id,
        name: cond_string(payload, 1),
        importance: payload.field(3).and_then(WireValue::as_int).unwrap_or(0),
    })
}

impl ServiceObject for NotificationsService {
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        args: &[WireValue],
    ) -> Result<CallResult> {
        if interface != DESCRIPTOR {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let string = |index: usize| -> String {
            args.get(index)
                .and_then(WireValue::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let int =
            |index: usize| -> i32 { args.get(index).and_then(WireValue::as_int).unwrap_or(0) };
        let mut event_deliveries = Vec::new();
        let reply = match method.name.as_str() {
            // `enqueueNotificationWithTag(String pkg, String opPkg, String tag,
            //  int id, Notification notification, int userId)`
            "enqueueNotificationWithTag" => {
                let package = string(0);
                let tag = args.get(2).and_then(WireValue::as_str).map(str::to_string);
                let id = int(3);
                let user_id = int(5);
                let payload = args
                    .get(4)
                    .and_then(WireValue::as_parcelable)
                    .ok_or_else(|| ServiceError::BadRequest {
                        interface: DESCRIPTOR.into(),
                        method: method.name.clone(),
                        detail: "arg 4 is the android.app.Notification payload".into(),
                    })?;
                let facts = decode_notification(payload)?;
                let package_for_event = package.clone();
                let mut store = self.store();
                // The gate is per package: a notification posted for a package
                // other than the session's app is judged by that app's state,
                // which Raydo does not model — refuse instead of guessing.
                if !store.package.is_empty() && package != store.package {
                    return Err(ServiceError::BadRequest {
                        interface: DESCRIPTOR.into(),
                        method: method.name.clone(),
                        detail: format!(
                            "the session posts for {:?}; {package:?} has no runtime state",
                            store.package
                        ),
                    });
                }
                let importance = store.channel_importance(&package, facts.channel.as_deref());
                let key = shade_key_for(&package, user_id, id, tag.as_deref());
                let full_screen_intent = facts.full_screen_intent;
                let critical_call = (facts.template.as_deref() == Some(CALL_STYLE_TEMPLATE)
                    && facts.call_type == Some(1))
                    || (facts.flags & FLAG_ONGOING_EVENT != 0
                        && facts.category.as_deref() == Some("call"));
                let running_foreground = store.posted.iter().any(|posted| {
                    posted.foreground_service
                        && posted.package == package
                        && posted.id == id
                        && posted.tag == tag
                });
                let mut notification = PostedNotification {
                    package: package.clone(),
                    user_id,
                    uid: i32::try_from(raydo_parcel::calling_uid()).unwrap_or(0),
                    initial_pid: raydo_parcel::calling_pid(),
                    post_time: crate::clipboard::now_millis(),
                    id,
                    tag,
                    channel: facts.channel,
                    title: facts.title,
                    text: facts.text,
                    flags: facts.flags,
                    actions: facts.actions,
                    content_sender: facts.content_sender,
                    foreground_service: facts.flags & FLAG_FOREGROUND_SERVICE != 0,
                    importance,
                    full_screen_intent,
                    category: facts.category,
                    template: facts.template,
                    call_type: facts.call_type,
                    payload: payload.clone(),
                };
                if running_foreground {
                    notification.foreground_service = true;
                    notification.set_flag(FLAG_FOREGROUND_SERVICE, true);
                }
                let posted = store.post(notification);
                let heads_up_sticky = if posted {
                    store.show_heads_up(&key, importance, full_screen_intent, critical_call)
                } else {
                    None
                };
                drop(store);
                if let Some(sticky) = heads_up_sticky {
                    if let Some(atms) = self.atms.clone() {
                        launch_heads_up_at(&atms, &self.store, &key, sticky)?;
                    }
                }
                if let Some(a11y) = &self.a11y {
                    let mut a11y = a11y
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if a11y.enabled {
                        let time = crate::misc::A11yState::uptime_ms();
                        let verdict = crate::a11y_event::relay_notification(
                            &mut a11y,
                            &package_for_event,
                            payload,
                            time,
                        );
                        a11y.record_event_outcome(
                            crate::a11y_event::TYPE_NOTIFICATION_STATE_CHANGED,
                            time,
                            verdict.dropped_by,
                        );
                        event_deliveries.extend(verdict.delivery);
                        event_deliveries.extend(verdict.automation);
                    }
                }
                Vec::new()
            }
            // `cancelNotificationWithTag(String pkg, String opPkg, String tag,
            //  int id, int userId)`
            "cancelNotificationWithTag" => {
                let package = string(0);
                let tag = args.get(2).and_then(WireValue::as_str).map(str::to_string);
                let id = int(3);
                let mut store = self.store();
                let blocked = store
                    .posted
                    .iter()
                    .find(|posted| {
                        posted.package == package
                            && posted.id == id
                            && (tag.is_none() || posted.tag == tag)
                    })
                    .map(|posted| posted.foreground_service)
                    .unwrap_or(false);
                if blocked {
                    // `NotificationManagerService.cancelNotificationWithTag`
                    // keeps a foreground-service notification while its service
                    // runs; the app must stop the service.
                    store.dropped.push(DroppedNotification {
                        package,
                        id,
                        reason: "the notification belongs to a running foreground service".into(),
                    });
                } else {
                    store.cancel(&package, tag.as_deref(), id);
                }
                Vec::new()
            }
            // `cancelAllNotifications(String pkg, int userId)`
            "cancelAllNotifications" => {
                let package = string(0);
                let mut store = self.store();
                let keep: Vec<PostedNotification> = store
                    .posted
                    .iter()
                    .filter(|posted| posted.package == package && posted.foreground_service)
                    .cloned()
                    .collect();
                store.cancel_all(&package);
                for notification in keep {
                    store.posted.push(notification);
                }
                store.sync_strip();
                Vec::new()
            }
            "areNotificationsEnabled" | "areNotificationsEnabledForPackage" => {
                vec![WireValue::Bool(self.store().notifications_enabled())]
            }
            "getActiveNotifications" | "getActiveNotificationsWithAttribution" => {
                vec![WireValue::List(Some(self.store().status_bar_notifications(&string(0))))]
            }
            "getAppActiveNotifications" => vec![WireValue::TypedObject(parceled_list_of(
                self.store().status_bar_notifications(&string(0)),
            ))],
            "deleteNotificationChannel" => {
                let (package, channel) = (string(0), string(1));
                let mut store = self.store();
                let in_channel = |posted: &PostedNotification| {
                    posted.package == package && posted.channel.as_deref() == Some(channel.as_str())
                };
                if store.posted.iter().any(|posted| posted.foreground_service && in_channel(posted)) {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!("Not allowed to delete channel {channel} with a foreground service"),
                    ));
                }
                store.posted.retain(|posted| !in_channel(posted));
                store
                    .channels
                    .retain(|record| record.package != package || record.id != channel);
                store.prune_heads_up();
                store.sync_strip();
                drop(store);
                return self.core_call(interface, method, args);
            }
            "createNotificationChannels"
            | "createNotificationChannelsForPackage" => {
                let package = string(0);
                let slice_index = if method.name == "createNotificationChannels" {
                    1
                } else {
                    2
                };
                let items: Vec<Parcelable> = args
                    .get(slice_index)
                    .and_then(WireValue::as_parcelable)
                    .and_then(crate::parcelable::parceled_list_items)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(WireValue::as_parcelable)
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                let mut store = self.store();
                for payload in items {
                    let Some(record) = channel_record(&package, &payload) else {
                        continue;
                    };
                    store
                        .channels
                        .retain(|channel| channel.package != package || channel.id != record.id);
                    store.channels.push(record);
                }
                drop(store);
                return self.core_call(interface, method, args);
            }
            "getPackageImportance" => {
                let enabled = self.store().notifications_enabled();
                // `IMPORTANCE_NONE` (0) when the app cannot post; the default
                // `IMPORTANCE_DEFAULT` (3) otherwise.
                vec![WireValue::Int(if enabled { 3 } else { 0 })]
            }
            "canShowBadge" => vec![WireValue::Bool(self.store().notifications_enabled())],
            "getZenMode" => vec![WireValue::Int(0)],
            "getHintsFromListenerNoToken" => vec![WireValue::Int(0)],
            "isNotificationListenerAccessGranted" | "isNotificationPolicyAccessGranted" => {
                vec![WireValue::Bool(false)]
            }
            "getEnabledNotificationListeners" => vec![WireValue::List(Some(Vec::new()))],
            _ => return self.core_call(interface, method, args),
        };
        Ok(CallResult {
            reply,
            deliveries: event_deliveries,
        })
    }
}

impl Module for NotificationsModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if profile != Profile::Real {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "{profile} is not implemented: the notification records and the sender-backed tap are real; use `real`"
                ),
            });
        }
        let status_bar = match config.get("status_bar") {
            None => false,
            Some(Value::Bool(enabled)) => *enabled,
            Some(other) => {
                return Err(ServiceError::ModuleRejected {
                    module: MODULE_ID,
                    detail: format!(
                        "status_bar config must be a boolean, got {other}"
                    ),
                });
            }
        };
        let store = Arc::new(Mutex::new(NotificationStore::new(
            config.string("package").unwrap_or("").to_string(),
        )));
        host.set_status_strip_enabled(status_bar);
        {
            let mut store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // The gate reads the session's one permission table. A bare host
            // (the conformance kit) has none, and then the gate is open — the
            // same answer AOSP gives an app with no runtime-permission state.
            store.permissions = host.permission_store();
            store.strip = host.status_strip_state();
            store.sync_strip();
            if let Some(sdk) = config.get("target_sdk").and_then(Value::as_i64) {
                store.target_sdk =
                    i32::try_from(sdk).map_err(|_| ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!("target_sdk {sdk} is out of range"),
                    })?;
            }
        }
        self.fire = host.pending_intent_fire();
        // SYSUI2: the shade's row tap. The shade system app answers with the
        // tapped key; this module owns the records (which notification the key
        // names, and that the row leaves the list) while the sender table and
        // the activity start stay in the AMS, so the seam is one closure that
        // answers the senders to fire.
        if let Some(atms) = host.atms() {
            let sink_store = Arc::clone(&store);
            let mut guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.ams.notification_store = Some(Arc::clone(&store));
            guard
                .system_ui_result_sink
                .set(Arc::new(move |facts: &crate::ams::IntentFacts| {
                    shade_result_fires(&sink_store, facts)
                }));
        }
        if let (Some(atms), Some(statusbar)) = (host.atms(), host.statusbar_state()) {
            let hook_store = Arc::clone(&store);
            statusbar
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .set_expand_hook(Some(Arc::new(move || {
                    open_shade_at(&atms, &hook_store).map(|_| ())
                })));
        }
        self.configured = Some(json!({
            "package": config.string("package"),
            "target_sdk": config.get("target_sdk"),
            "status_bar": status_bar,
            "has_permission_store": host.permission_store().is_some(),
            "has_sender_delivery": self.fire.is_some(),
        }));
        // Registered through the factory path so the decoded argument list
        // reaches `call`; the descriptor is the one `core` registered, which is
        // what makes the takeover an overwrite `end_scope` restores.
        let service_store = Arc::clone(&store);
        let service_a11y = host.accessibility_state();
        let service_atms = host.atms();
        let core_state = host.notification_state();
        host.register(SERVICE_NAME, DESCRIPTOR, move |_wiring| {
            Box::new(NotificationsService {
                store: Arc::clone(&service_store),
                core: core_state.clone().map(crate::declared::NotificationService::new),
                a11y: service_a11y.clone(),
                atms: service_atms.clone(),
            }) as Box<dyn ServiceObject>
        });
        self.store = Some(store);
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, host: &mut ServiceHost) -> Result<()> {
        // `end_scope` reinstates core's `INotificationManager` factory and
        // binder. The records are dropped with the module: a notification is
        // the module's state, and core's recorder answers again. The shade's
        // result seam goes with it (ADR-0029: no registration left behind).
        if let Some(atms) = host.atms() {
            let mut guard = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.ams.notification_store = None;
            guard.system_ui_result_sink.clear();
        }
        if let Some(statusbar) = host.statusbar_state() {
            statusbar
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .set_expand_hook(None);
        }
        host.set_status_strip_enabled(false);
        self.store = None;
        self.fire = None;
        self.configured = None;
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, host: &mut ServiceHost, op: &str, args: &Value) -> Result<Value> {
        let Some(store) = self.store.as_ref() else {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("module is off, so {op:?} was not applied"),
            });
        };
        let query = TapQuery {
            id: args.get("id").and_then(Value::as_i64).map(|v| v as i32),
            tag: args.get("tag").and_then(Value::as_str).map(str::to_string),
            title: args
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string),
            text: args.get("text").and_then(Value::as_str).map(str::to_string),
        };
        match op {
            "list" | "state" => Ok(store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .to_json()),
            "tap" | "action" => {
                let action_index = if op == "action" {
                    Some(
                        args.get("index")
                            .and_then(Value::as_i64)
                            .map(|v| v as usize)
                            .ok_or_else(|| ServiceError::ModuleRejected {
                                module: MODULE_ID,
                                detail: "action needs an integer `index`".into(),
                            })?,
                    )
                } else {
                    None
                };
                let target = {
                    let store = store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let matches: Vec<&PostedNotification> = store
                        .posted
                        .iter()
                        .filter(|posted| posted.matches(&query))
                        .collect();
                    match matches.len() {
                        0 => {
                            return Err(ServiceError::ModuleRejected {
                                module: MODULE_ID,
                                detail: format!(
                                    "no posted notification matches {op} {query:?}; `list` shows what is posted"
                                ),
                            })
                        }
                        1 => matches[0].clone(),
                        n => {
                            return Err(ServiceError::ModuleRejected {
                                module: MODULE_ID,
                                detail: format!(
                                    "{n} posted notifications match {query:?}; name one with `id`"
                                ),
                            })
                        }
                    }
                };
                let sender = match action_index {
                    None => target.content_sender,
                    Some(index) => target
                        .actions
                        .iter()
                        .find(|action| action.index == index)
                        .and_then(|action| action.sender),
                }
                .ok_or_else(|| ServiceError::ModuleRejected {
                    module: MODULE_ID,
                    detail: format!(
                        "notification {} has no {} PendingIntent",
                        target.id,
                        action_index
                            .map_or_else(|| "content".to_string(), |i| format!("action {i}"))
                    ),
                })?;
                let Some(fire) = self.fire.clone() else {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "no sender delivery is published on this host (no AMS)".into(),
                    });
                };
                // A notification action/content intent carries no fill-in:
                // `NotificationManagerService` fires it with `send(code)`.
                let evidence = fire(sender, 0, None)?;
                let fired = FiredNotification {
                    id: target.id,
                    action: action_index,
                    sender,
                    result: evidence.outcome.clone(),
                };
                store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .fired
                    .push(fired.clone());
                Ok(json!({
                    "notification": target.to_json(),
                    "fired": {
                        "id": fired.id,
                        "action": fired.action,
                        "sender": fired.sender,
                        "intent": {
                            "action": evidence.intent.action,
                            "data": evidence.intent.data,
                            "component": evidence.intent.component.as_ref()
                                .map(|(p, c)| format!("{p}/{c}")),
                        },
                        "result": match &fired.result {
                            Ok(status) => json!({"start_result": status}),
                            Err(error) => json!({"error": error}),
                        },
                    },
                }))
            }
            "dismiss" => {
                let mut store = store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let target = store
                    .posted
                    .iter()
                    .find(|posted| posted.matches(&query))
                    .cloned()
                    .ok_or_else(|| ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!("no posted notification matches dismiss {query:?}"),
                    })?;
                if target.foreground_service {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!(
                            "notification {} belongs to a running foreground service; stop the service instead",
                            target.id
                        ),
                    });
                }
                if target.flags & FLAG_ONGOING_EVENT != 0 {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!(
                            "notification {} is ongoing (FLAG_ONGOING_EVENT) and cannot be dismissed",
                            target.id
                        ),
                    });
                }
                store.cancel(&target.package, target.tag.as_deref(), target.id);
                Ok(json!({"dismissed": target.to_json(), "remaining": store.posted.len()}))
            }
            "status_bar" => {
                let enabled = match args {
                    Value::Null => None,
                    Value::Object(map) => {
                        if map.is_empty() {
                            None
                        } else if map.len() == 1 {
                            match map.get("enabled") {
                                Some(Value::Bool(enabled)) => Some(*enabled),
                                Some(other) => {
                                    return Err(ServiceError::ModuleRejected {
                                        module: MODULE_ID,
                                        detail: format!(
                                            "status_bar `enabled` must be a boolean, got {other}"
                                        ),
                                    });
                                }
                                None => {
                                    return Err(ServiceError::ModuleRejected {
                                        module: MODULE_ID,
                                        detail: "status_bar accepts {} or {enabled: bool}".into(),
                                    });
                                }
                            }
                        } else {
                            return Err(ServiceError::ModuleRejected {
                                module: MODULE_ID,
                                detail: "status_bar accepts {} or {enabled: bool}".into(),
                            });
                        }
                    }
                    other => {
                        return Err(ServiceError::ModuleRejected {
                            module: MODULE_ID,
                            detail: format!(
                                "status_bar accepts {{}} or {{enabled: bool}}, got {other}"
                            ),
                        });
                    }
                };
                if let Some(enabled) = enabled {
                    host.set_status_strip_enabled(enabled);
                }
                {
                    let mut store = store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    store.strip = host.status_strip_state();
                    store.sync_strip();
                }
                Ok(host.status_strip_snapshot())
            }
            OPEN_SHADE => open_shade(host, store),
            other => Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "unknown control op {other:?}; this module implements {}",
                    CONTROL_OPS
                        .iter()
                        .map(|op| op.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        }
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile.is_attached() {
            if let Some(store) = &self.store {
                let store = store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let strip = store
                    .strip
                    .as_ref()
                    .map(|strip| {
                        strip
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .enabled
                    })
                    .unwrap_or(false);
                report.reason = Some(format!(
                    "real notification records: {} posted, {} dropped by the POST_NOTIFICATIONS gate, {} sender(s) fired; optional status bar strip {} (launch config status_bar or control status_bar)",
                    store.posted.len(),
                    store.dropped.len(),
                    store.fired.len(),
                    if strip { "on" } else { "off" },
                ));
            }
        }
        report
    }
}

/// The shade row key of a notification: `"<package>:<user>:<id>:<tag>"`
/// (`tag` may be empty). Package and user scope the key so two apps posting
/// the same id/tag cannot address each other's rows.
fn shade_key_for(package: &str, user_id: i32, id: i32, tag: Option<&str>) -> String {
    format!("{package}:{user_id}:{id}:{}", tag.unwrap_or_default())
}

fn shade_key(posted: &PostedNotification) -> String {
    shade_key_for(&posted.package, posted.user_id, posted.id, posted.tag.as_deref())
}

/// Parse a shade row key back into `(package, user, id, tag)`.
fn shade_key_parts(key: &str) -> Option<(String, i32, i32, Option<String>)> {
    let mut parts = key.splitn(4, ':');
    let package = parts.next()?;
    if package.is_empty() {
        return None;
    }
    let user_id = parts.next()?.parse::<i32>().ok()?;
    let id = parts.next()?.parse::<i32>().ok()?;
    let tag = parts.next()?;
    Some((
        package.to_string(),
        user_id,
        id,
        if tag.is_empty() {
            None
        } else {
            Some(tag.to_string())
        },
    ))
}

/// SYSUI2: open the shade — start the `com.android.systemui` system app's
/// `ShadeActivity` with one row per posted notification.
///
/// This is the system's own start (`AmsState::start_activity`, the same call a
/// guest `startActivity` makes): the launcher spawns the system app's process
/// lazily on the queued need and the host delivers the launch, exactly like the
/// permission dialog. No row is invented: the extras are the posted records'
/// own id/tag, `android.title`, `android.text` and action titles.
fn open_shade(host: &mut ServiceHost, store: &Arc<Mutex<NotificationStore>>) -> Result<Value> {
    let Some(atms) = host.atms() else {
        return Err(ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: "no activity manager is published on this host, so the shade system app \
                     cannot be started"
                .into(),
        });
    };
    open_shade_at(&atms, store)
}

fn open_shade_at(
    atms: &Arc<Mutex<crate::atms::AtmsState>>,
    store: &Arc<Mutex<NotificationStore>>,
) -> Result<Value> {
    let (keys, titles, texts, actions, payloads) = {
        let store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut keys = Vec::with_capacity(store.posted.len());
        let mut titles = Vec::with_capacity(store.posted.len());
        let mut texts = Vec::with_capacity(store.posted.len());
        let mut actions = Vec::with_capacity(store.posted.len());
        let mut payloads = Vec::with_capacity(store.posted.len());
        for posted in &store.posted {
            keys.push(shade_key(posted));
            titles.push(posted.title.clone().unwrap_or_default());
            texts.push(posted.text.clone().unwrap_or_default());
            actions.push(
                posted
                    .actions
                    .iter()
                    .map(|action| action.title.clone())
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            payloads.push(posted.payload.clone());
        }
        (keys, titles, texts, actions, payloads)
    };
    let rows = keys.len();
    let start_result = launch_shade_activity(
        atms, keys.clone(), titles, texts, actions, payloads, false, false,
    )?;
    Ok(json!({
        "shade": {
            "component": SHADE_COMPONENT,
            "rows": rows,
            "keys": keys,
            "start_result": start_result,
        }
    }))
}

fn launch_heads_up_at(
    atms: &Arc<Mutex<crate::atms::AtmsState>>,
    store: &Arc<Mutex<NotificationStore>>,
    key: &str,
    sticky: bool,
) -> Result<Value> {
    let (key, title, text, action, payload) = {
        let store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(posted) = store
            .posted
            .iter()
            .find(|posted| shade_key(posted) == key)
            .cloned()
        else {
            return Ok(json!({"heads_up": null}));
        };
        (
            shade_key(&posted),
            posted.title.clone().unwrap_or_default(),
            posted.text.clone().unwrap_or_default(),
            posted
                .actions
                .iter()
                .map(|action| action.title.clone())
                .collect::<Vec<_>>()
                .join(", "),
            posted.payload.clone(),
        )
    };
    let start_result = launch_shade_activity(
        atms,
        vec![key.clone()],
        vec![title],
        vec![text],
        vec![action],
        vec![payload],
        true,
        sticky,
    )?;
    Ok(json!({
        "heads_up": {
            "component": SHADE_COMPONENT,
            "key": key,
            "sticky": sticky,
            "start_result": start_result,
        }
    }))
}

fn launch_shade_activity(
    atms: &Arc<Mutex<crate::atms::AtmsState>>,
    keys: Vec<String>,
    titles: Vec<String>,
    texts: Vec<String>,
    actions: Vec<String>,
    payloads: Vec<Parcelable>,
    heads_up: bool,
    sticky: bool,
) -> Result<i32> {
    let mut intent = crate::ams::IntentFacts::default();
    intent.component = Some((SHADE_PACKAGE.to_string(), SHADE_ACTIVITY.to_string()));
    intent.package = Some(SHADE_PACKAGE.to_string());
    let flags = if heads_up {
        FLAG_ACTIVITY_NEW_TASK | FLAG_ACTIVITY_SINGLE_TOP
    } else {
        FLAG_ACTIVITY_NEW_TASK
    };
    intent.flags = flags;
    intent.extras.insert(
        SHADE_EXTRA_KEYS.to_string(),
        crate::ams::Extra::Strings(keys),
    );
    intent.extras.insert(
        SHADE_EXTRA_TITLES.to_string(),
        crate::ams::Extra::Strings(titles),
    );
    intent.extras.insert(
        SHADE_EXTRA_TEXTS.to_string(),
        crate::ams::Extra::Strings(texts),
    );
    intent.extras.insert(
        SHADE_EXTRA_ACTIONS.to_string(),
        crate::ams::Extra::Strings(actions),
    );
    if heads_up {
        intent.extras.insert(
            SHADE_EXTRA_HEADS_UP.to_string(),
            crate::ams::Extra::Bool(true),
        );
        if sticky {
            intent.extras.insert(
                SHADE_EXTRA_HEADS_UP_STICKY.to_string(),
                crate::ams::Extra::Bool(true),
            );
        }
    }
    for (index, payload) in payloads.into_iter().enumerate() {
        intent.extras.insert(
            format!("{SHADE_EXTRA_NOTIFICATION_PREFIX}{index}"),
            crate::ams::Extra::Parcelable(payload),
        );
    }
    atms.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .ams
        .start_activity_from_host(&intent, flags, 0, -1)
}

/// `Intent.FLAG_ACTIVITY_NEW_TASK`: the shade is a top-level window.
const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;

/// `Intent.FLAG_ACTIVITY_SINGLE_TOP`: a new heads-up replaces the visible one.
const FLAG_ACTIVITY_SINGLE_TOP: i32 = 0x2000_0000;

/// SYSUI2/SYSUI3: interpret the shade's result and apply it to the records.
///
/// `tap` fires the content sender and cancels the notification unless it is
/// ongoing or a foreground service. `action` fires the action sender and keeps
/// the notification. `reply` fires the action sender with a `RemoteInput`
/// results clip fill-in. `dismiss` refuses ongoing and foreground-service
/// notifications. `clear_all` removes every dismissible notification.
fn shade_result_fires(
    store: &Arc<Mutex<NotificationStore>>,
    facts: &crate::ams::IntentFacts,
) -> Vec<crate::host::SystemUiFire> {
    let op = match facts.extras.get(SHADE_EXTRA_OP) {
        Some(crate::ams::Extra::String(op)) => op.as_str(),
        _ => "tap",
    };
    let action_index = match facts.extras.get(SHADE_EXTRA_ACTION) {
        Some(crate::ams::Extra::Int(index)) => Some(*index),
        _ => None,
    };
    let mut store = store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if op == "heads_up_hidden" {
        match facts.extras.get(SHADE_EXTRA_TAPPED) {
            Some(crate::ams::Extra::String(key)) => {
                store.heads_up.retain(|entry| entry.key != *key);
            }
            _ => store.heads_up.clear(),
        }
        return Vec::new();
    }
    if op == "clear_all" {
        store
            .posted
            .retain(|posted| posted.foreground_service || posted.flags & FLAG_ONGOING_EVENT != 0);
        store.prune_heads_up();
        store.sync_strip();
        return Vec::new();
    }
    let Some(crate::ams::Extra::String(key)) = facts.extras.get(SHADE_EXTRA_TAPPED) else {
        return Vec::new();
    };
    let Some((package, user_id, id, tag)) = shade_key_parts(key) else {
        return Vec::new();
    };
    let Some(posted) = store
        .posted
        .iter()
        .find(|posted| {
            posted.package == package
                && posted.user_id == user_id
                && posted.id == id
                && posted.tag.as_deref() == tag.as_deref()
        })
        .cloned()
    else {
        return Vec::new();
    };
    store.heads_up.retain(|entry| entry.key != *key);
    let locked = posted.foreground_service || posted.flags & FLAG_ONGOING_EVENT != 0;
    match op {
        "dismiss" => {
            if !locked {
                store.cancel(&posted.package, posted.tag.as_deref(), posted.id);
            }
            Vec::new()
        }
        "action" => {
            let Some(index) = action_index else {
                return Vec::new();
            };
            let Some(action) = posted.actions.iter().find(|a| a.index as i32 == index) else {
                return Vec::new();
            };
            action
                .sender
                .map(|sender| crate::host::SystemUiFire {
                    sender,
                    fill_in: None,
                })
                .into_iter()
                .collect()
        }
        "reply" => {
            let Some(index) = action_index else {
                return Vec::new();
            };
            let Some(action) = posted.actions.iter().find(|a| a.index as i32 == index) else {
                return Vec::new();
            };
            let reply_key = match facts.extras.get(SHADE_EXTRA_REPLY_KEY) {
                Some(crate::ams::Extra::String(key)) => key,
                _ => return Vec::new(),
            };
            if !action.remote_input_keys.iter().any(|key| key == reply_key) {
                return Vec::new();
            }
            let reply_text = match facts.extras.get(SHADE_EXTRA_REPLY_TEXT) {
                Some(crate::ams::Extra::String(text)) => text,
                _ => return Vec::new(),
            };
            let fill_in = crate::ams::IntentFacts {
                clip_data: Some(crate::parcelable::remote_input_results_clip(
                    reply_key, reply_text,
                )),
                ..crate::ams::IntentFacts::default()
            };
            action
                .sender
                .map(|sender| crate::host::SystemUiFire {
                    sender,
                    fill_in: Some(fill_in),
                })
                .into_iter()
                .collect()
        }
        _ => {
            let Some(sender) = posted.content_sender else {
                return Vec::new();
            };
            if !locked {
                store.cancel(&posted.package, posted.tag.as_deref(), posted.id);
            }
            vec![crate::host::SystemUiFire {
                sender,
                fill_in: None,
            }]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_PACKAGE: &str = "dev.acos.fixtures.notifpermprobe";

    fn posted(
        id: i32,
        tag: Option<&str>,
        flags: i32,
        content_sender: Option<u64>,
        actions: Vec<PostedAction>,
    ) -> PostedNotification {
        posted_by(TEST_PACKAGE, 0, id, tag, flags, content_sender, actions)
    }

    fn posted_by(
        package: &str,
        user_id: i32,
        id: i32,
        tag: Option<&str>,
        flags: i32,
        content_sender: Option<u64>,
        actions: Vec<PostedAction>,
    ) -> PostedNotification {
        PostedNotification {
            package: package.into(),
            user_id,
            uid: 10_000,
            initial_pid: 1,
            post_time: 0,
            id,
            tag: tag.map(str::to_string),
            channel: None,
            title: None,
            text: None,
            flags,
            actions,
            content_sender,
            foreground_service: false,
            importance: 0,
            full_screen_intent: false,
            category: None,
            template: None,
            call_type: None,
            payload: Parcelable::Null,
        }
    }

    fn action(index: usize, sender: u64, remote_input_keys: &[&str]) -> PostedAction {
        PostedAction {
            index,
            title: format!("action-{index}"),
            sender: Some(sender),
            remote_input_keys: remote_input_keys.iter().map(|key| (*key).to_string()).collect(),
        }
    }

    fn shade_facts(op: &str, tapped: Option<&str>, action: Option<i32>) -> crate::ams::IntentFacts {
        let mut facts = crate::ams::IntentFacts::default();
        facts
            .extras
            .insert(SHADE_EXTRA_OP.to_string(), crate::ams::Extra::String(op.to_string()));
        if let Some(key) = tapped {
            facts.extras.insert(
                SHADE_EXTRA_TAPPED.to_string(),
                crate::ams::Extra::String(key.to_string()),
            );
        }
        if let Some(index) = action {
            facts
                .extras
                .insert(SHADE_EXTRA_ACTION.to_string(), crate::ams::Extra::Int(index));
        }
        facts
    }

    fn mod_key(package: &str, user_id: i32, id: i32, tag: Option<&str>) -> String {
        shade_key_for(package, user_id, id, tag)
    }

    #[test]
    fn shade_tap_fires_content_sender_and_cancels_dismissible() {
        let store = Arc::new(Mutex::new(NotificationStore::new("pkg")));
        store
            .lock()
            .expect("lock")
            .posted
            .push(posted(7, Some("probe"), 0, Some(42), Vec::new()));
        let fires = shade_result_fires(&store, &shade_facts("tap", Some(&mod_key(TEST_PACKAGE, 0, 7, Some("probe"))), Some(-1)));
        assert_eq!(fires.len(), 1);
        assert_eq!(fires[0].sender, 42);
        assert!(fires[0].fill_in.is_none());
        assert!(store.lock().expect("lock").posted.is_empty());
    }

    #[test]
    fn shade_tap_ongoing_fires_content_sender_and_keeps_record() {
        let store = Arc::new(Mutex::new(NotificationStore::new("pkg")));
        store
            .lock()
            .expect("lock")
            .posted
            .push(posted(8, None, FLAG_ONGOING_EVENT, Some(43), Vec::new()));
        let fires = shade_result_fires(&store, &shade_facts("tap", Some(&mod_key(TEST_PACKAGE, 0, 8, None)), None));
        assert_eq!(fires.len(), 1);
        assert_eq!(fires[0].sender, 43);
        assert_eq!(store.lock().expect("lock").posted.len(), 1);
    }

    #[test]
    fn shade_tap_missing_key_or_sender_is_a_noop() {
        let store = Arc::new(Mutex::new(NotificationStore::new("pkg")));
        store
            .lock()
            .expect("lock")
            .posted
            .push(posted(9, Some("t"), 0, None, Vec::new()));
        assert!(shade_result_fires(&store, &shade_facts("tap", Some(&mod_key(TEST_PACKAGE, 0, 404, None)), None)).is_empty());
        assert!(shade_result_fires(&store, &shade_facts("tap", Some(&mod_key(TEST_PACKAGE, 0, 9, Some("t"))), None)).is_empty());
        assert_eq!(store.lock().expect("lock").posted.len(), 1);
    }

    #[test]
    fn shade_action_fires_action_sender_and_keeps_record() {
        let store = Arc::new(Mutex::new(NotificationStore::new("pkg")));
        store
            .lock()
            .expect("lock")
            .posted
            .push(posted(
                10,
                None,
                0,
                Some(50),
                vec![action(0, 51, &[]), action(1, 52, &[])],
            ));
        let fires = shade_result_fires(&store, &shade_facts("action", Some(&mod_key(TEST_PACKAGE, 0, 10, None)), Some(1)));
        assert_eq!(fires.len(), 1);
        assert_eq!(fires[0].sender, 52);
        assert!(fires[0].fill_in.is_none());
        assert_eq!(store.lock().expect("lock").posted.len(), 1);
    }

    #[test]
    fn shade_action_unknown_index_does_not_fire() {
        let store = Arc::new(Mutex::new(NotificationStore::new("pkg")));
        store
            .lock()
            .expect("lock")
            .posted
            .push(posted(11, None, 0, Some(60), vec![action(0, 61, &[])]));
        assert!(shade_result_fires(&store, &shade_facts("action", Some(&mod_key(TEST_PACKAGE, 0, 11, None)), Some(3))).is_empty());
        assert!(shade_result_fires(&store, &shade_facts("action", Some(&mod_key(TEST_PACKAGE, 0, 11, None)), None)).is_empty());
    }

    #[test]
    fn shade_reply_fires_action_with_remote_input_results_fill_in() {
        let store = Arc::new(Mutex::new(NotificationStore::new("pkg")));
        store
            .lock()
            .expect("lock")
            .posted
            .push(posted(12, None, 0, Some(70), vec![action(0, 71, &["reply_key"])]));
        let mut facts = shade_facts("reply", Some(&mod_key(TEST_PACKAGE, 0, 12, None)), Some(0));
        facts.extras.insert(
            SHADE_EXTRA_REPLY_KEY.to_string(),
            crate::ams::Extra::String("reply_key".into()),
        );
        facts.extras.insert(
            SHADE_EXTRA_REPLY_TEXT.to_string(),
            crate::ams::Extra::String("hi there".into()),
        );
        let fires = shade_result_fires(&store, &facts);
        assert_eq!(fires.len(), 1);
        assert_eq!(fires[0].sender, 71);
        let fill_in = fires[0].fill_in.as_ref().expect("fill in");
        assert_eq!(fill_in.flags, 0);
        assert_eq!(
            fill_in.clip_data,
            Some(crate::parcelable::remote_input_results_clip(
                "reply_key",
                "hi there"
            ))
        );
        assert_eq!(store.lock().expect("lock").posted.len(), 1);
    }

    #[test]
    fn shade_reply_rejects_unknown_key_or_missing_text() {
        let store = Arc::new(Mutex::new(NotificationStore::new("pkg")));
        store
            .lock()
            .expect("lock")
            .posted
            .push(posted(13, None, 0, Some(80), vec![action(0, 81, &["reply_key"])]));
        let mut unknown = shade_facts("reply", Some(&mod_key(TEST_PACKAGE, 0, 13, None)), Some(0));
        unknown.extras.insert(
            SHADE_EXTRA_REPLY_KEY.to_string(),
            crate::ams::Extra::String("other".into()),
        );
        unknown.extras.insert(
            SHADE_EXTRA_REPLY_TEXT.to_string(),
            crate::ams::Extra::String("hi".into()),
        );
        assert!(shade_result_fires(&store, &unknown).is_empty());
        let mut missing_text = shade_facts("reply", Some(&mod_key(TEST_PACKAGE, 0, 13, None)), Some(0));
        missing_text.extras.insert(
            SHADE_EXTRA_REPLY_KEY.to_string(),
            crate::ams::Extra::String("reply_key".into()),
        );
        assert!(shade_result_fires(&store, &missing_text).is_empty());
    }

    #[test]
    fn shade_dismiss_removes_dismissible_and_refuses_ongoing() {
        let store = Arc::new(Mutex::new(NotificationStore::new("pkg")));
        {
            let mut store = store.lock().expect("lock");
            store
                .posted
                .push(posted(14, Some("normal"), 0, Some(90), Vec::new()));
            store
                .posted
                .push(posted(15, Some("locked"), FLAG_ONGOING_EVENT, Some(91), Vec::new()));
        }
        assert!(shade_result_fires(&store, &shade_facts("dismiss", Some(&mod_key(TEST_PACKAGE, 0, 15, Some("locked"))), None)).is_empty());
        assert_eq!(store.lock().expect("lock").posted.len(), 2);
        assert!(shade_result_fires(&store, &shade_facts("dismiss", Some(&mod_key(TEST_PACKAGE, 0, 14, Some("normal"))), None)).is_empty());
        let remaining = store.lock().expect("lock");
        assert_eq!(remaining.posted.len(), 1);
        assert_eq!(remaining.posted[0].id, 15);
    }

    #[test]
    fn shade_keys_scope_package_and_user_for_same_id_and_tag() {
        let store = Arc::new(Mutex::new(NotificationStore::new("")));
        let first = posted_by(
            "dev.acos.fixtures.first",
            0,
            1,
            Some("same"),
            0,
            Some(100),
            vec![action(0, 101, &[])],
        );
        let second = posted_by(
            "dev.acos.fixtures.second",
            0,
            1,
            Some("same"),
            0,
            Some(200),
            vec![action(0, 201, &["reply"])],
        );
        let first_key = shade_key(&first);
        let second_key = shade_key(&second);
        assert_ne!(first_key, second_key);
        assert_eq!(
            shade_key_parts(&second_key),
            Some((
                "dev.acos.fixtures.second".to_string(),
                0,
                1,
                Some("same".to_string())
            ))
        );
        assert_ne!(
            shade_key_parts(&mod_key("dev.acos.fixtures.second", 10, 1, Some("same"))),
            shade_key_parts(&second_key)
        );
        {
            let mut store = store.lock().expect("lock");
            store.posted.push(first.clone());
            store.posted.push(second.clone());
        }
        // An unscoped legacy key or a key for another package must not match.
        assert!(shade_result_fires(
            &store,
            &shade_facts("action", Some("1:same"), Some(0))
        )
        .is_empty());
        assert!(shade_result_fires(
            &store,
            &shade_facts(
                "action",
                Some(&mod_key("dev.acos.fixtures.third", 0, 1, Some("same"))),
                Some(0)
            )
        )
        .is_empty());

        let fires = shade_result_fires(&store, &shade_facts("action", Some(&second_key), Some(0)));
        assert_eq!(fires.len(), 1);
        assert_eq!(fires[0].sender, 201, "action goes to the second package");

        let mut reply = shade_facts("reply", Some(&second_key), Some(0));
        reply.extras.insert(
            SHADE_EXTRA_REPLY_KEY.to_string(),
            crate::ams::Extra::String("reply".into()),
        );
        reply.extras.insert(
            SHADE_EXTRA_REPLY_TEXT.to_string(),
            crate::ams::Extra::String("hello".into()),
        );
        let fires = shade_result_fires(&store, &reply);
        assert_eq!(fires.len(), 1);
        assert_eq!(fires[0].sender, 201, "reply goes to the second package");
        assert!(fires[0].fill_in.is_some());

        assert!(shade_result_fires(&store, &shade_facts("dismiss", Some(&second_key), None)).is_empty());
        let remaining = store.lock().expect("lock");
        assert_eq!(remaining.posted.len(), 1);
        assert_eq!(remaining.posted[0].package, "dev.acos.fixtures.first");
    }

    #[test]
    fn shade_clear_all_keeps_ongoing_and_foreground_service_records() {
        let store = Arc::new(Mutex::new(NotificationStore::new("pkg")));
        {
            let mut store = store.lock().expect("lock");
            store
                .posted
                .push(posted(16, None, 0, Some(100), Vec::new()));
            store
                .posted
                .push(posted(17, None, FLAG_ONGOING_EVENT, Some(101), Vec::new()));
            let mut fgs = posted(18, None, 0, Some(102), Vec::new());
            fgs.foreground_service = true;
            store.posted.push(fgs);
        }
        assert!(shade_result_fires(&store, &shade_facts("clear_all", None, None)).is_empty());
        let remaining = store.lock().expect("lock");
        let ids: Vec<i32> = remaining.posted.iter().map(|posted| posted.id).collect();
        assert_eq!(ids, vec![17, 18]);
    }

    #[test]
    fn channel_importance_reads_the_channel_record_for_the_package() {
        let mut store = NotificationStore::new("pkg");
        store.channels.push(ChannelRecord {
            package: "pkg".into(),
            id: "default".into(),
            name: Some("Default".into()),
            importance: 3,
        });
        store.channels.push(ChannelRecord {
            package: "pkg".into(),
            id: "high".into(),
            name: Some("High".into()),
            importance: IMPORTANCE_HIGH,
        });
        assert_eq!(store.channel_importance("pkg", Some("high")), 4);
        assert_eq!(store.channel_importance("pkg", Some("default")), 3);
        assert_eq!(store.channel_importance("pkg", Some("missing")), 0);
        assert_eq!(store.channel_importance("pkg", None), 0);
        assert_eq!(store.channel_importance("other", Some("high")), 0);
    }

    #[test]
    fn heads_up_replacement_follows_stock_ranking() {
        let mut store = NotificationStore::new("pkg");
        assert_eq!(store.show_heads_up("8:normal", 4, false, false), Some(false));
        assert_eq!(store.show_heads_up("9:fsi", 4, true, false), Some(true));
        assert_eq!(store.top_heads_up().map(|entry| entry.key.as_str()), Some("9:fsi"));
        assert_eq!(store.show_heads_up("10:call", 4, false, true), None);
        assert_eq!(store.top_heads_up().map(|entry| entry.key.as_str()), Some("9:fsi"));
        assert_eq!(store.heads_up.len(), 1);

        let mut store = NotificationStore::new("pkg");
        assert_eq!(store.show_heads_up("8:normal", 4, false, false), Some(false));
        assert_eq!(store.show_heads_up("10:call", 4, false, true), Some(false));
        assert_eq!(store.top_heads_up().map(|entry| entry.key.as_str()), Some("10:call"));
        assert_eq!(store.show_heads_up("11:newer", 4, false, false), None);
        assert_eq!(store.top_heads_up().map(|entry| entry.key.as_str()), Some("10:call"));
        assert_eq!(store.heads_up.len(), 1);
        assert_eq!(store.show_heads_up("12:newer", 3, false, false), None);
    }

    #[test]
    fn the_manifest_is_valid_and_declares_the_takeover() {
        manifest_ref().validate().expect("valid manifest");
        assert_eq!(manifest_ref().replaces, &["notification"]);
    }

    #[test]
    fn resolves_installed_prefix_before_checkout_and_respects_overrides() {
        let env = crate::test_env::EnvGuard::new(&["RAYDO_HOME", SHADE_APK_ENV]);
        let home = crate::test_env::TempDir::new("notifications-home");
        let installed_apk = home.path().join(SHADE_APK_IMAGE_REL);
        std::fs::create_dir_all(installed_apk.parent().expect("parent"))
            .expect("create system-apps dir");
        std::fs::write(&installed_apk, b"fake-apk").expect("write installed systemui apk");

        env.set("RAYDO_HOME", home.path());
        env.remove(SHADE_APK_ENV);

        let default_cfg = ModuleConfig::default();
        assert_eq!(shade_apk(&default_cfg), installed_apk);
        assert_eq!(
            system_app_apk(MODULE_ID, SHADE_PACKAGE, &default_cfg),
            Some(installed_apk.clone())
        );
        assert_eq!(system_app_apk(MODULE_ID, "com.other", &default_cfg), None);

        let empty_cfg = ModuleConfig::from_json(MODULE_ID, &json!({ SHADE_APK_CONFIG: "" }))
            .expect("empty cfg");
        env.set(SHADE_APK_ENV, "");
        assert_eq!(shade_apk(&empty_cfg), installed_apk);

        let env_override = home.path().join("env-override.apk");
        env.set(SHADE_APK_ENV, &env_override);
        assert_eq!(shade_apk(&default_cfg), env_override);

        let cfg_override = home.path().join("cfg-override.apk");
        let cfg = ModuleConfig::from_json(
            MODULE_ID,
            &json!({ SHADE_APK_CONFIG: cfg_override.to_string_lossy() }),
        )
        .expect("cfg");
        assert_eq!(shade_apk(&cfg), cfg_override);
    }

    #[test]
    fn get_notification_delegate_returns_null_string() {
        let mut svc = NotificationsService {
            store: Arc::new(Mutex::new(NotificationStore::new("com.example.app"))),
            core: Some(crate::declared::NotificationService::new(Arc::default())),
            a11y: None,
            atms: None,
        };
        let method = raydo_aidl::MethodInfo {
            code: 139,
            name: "getNotificationDelegate".to_string(),
            signature: "(Ljava/lang/String;)Ljava/lang/String;".to_string(),
            return_type: "Ljava/lang/String;".to_string(),
            oneway: false,
            args: Vec::new(),
            reply: Vec::new(),
            incomplete: None,
        };
        let reply = svc
            .call(
                DESCRIPTOR,
                &method,
                &[WireValue::Str(Some("com.example.app".into()))],
            )
            .expect("getNotificationDelegate should succeed");
        assert_eq!(reply.reply, vec![WireValue::Str(None)]);
    }

    #[test]
    fn channels_are_shared_with_core_and_a_foreground_channel_stays() {
        let package = || WireValue::Str(Some(TEST_PACKAGE.into()));
        let core = Arc::new(Mutex::new(crate::declared::NotificationState::new()));
        let mut svc = NotificationsService {
            store: Arc::new(Mutex::new(NotificationStore::new(TEST_PACKAGE))),
            core: Some(crate::declared::NotificationService::new(Arc::clone(&core))),
            a11y: None,
            atms: None,
        };
        let channel = Parcelable::ordered(
            "android.app.NotificationChannel",
            vec![
                WireValue::Cond { present: true, values: vec![WireValue::Str(Some("work".into()))] },
                WireValue::Cond { present: false, values: Vec::new() },
                WireValue::Str(None),
                WireValue::Int(4),
            ],
        );
        let method = |name: &str| raydo_aidl::lookup_by_name(DESCRIPTOR, name).expect("AIDL");
        svc.call(
            DESCRIPTOR,
            method("createNotificationChannels"),
            &[package(), WireValue::TypedObject(parceled_list_of(vec![WireValue::Parcelable(channel)]))],
        )
        .expect("create");
        assert_eq!(core.lock().unwrap().channels.len(), 1);
        let mut foreground = posted(7, None, FLAG_FOREGROUND_SERVICE, None, Vec::new());
        foreground.channel = Some("work".into());
        foreground.foreground_service = true;
        svc.store().posted.push(foreground);
        let delete = [package(), WireValue::Str(Some("work".into()))];
        assert!(svc.call(DESCRIPTOR, method("deleteNotificationChannel"), &delete).is_err());
        svc.stop_foreground(TEST_PACKAGE, 7, false, false);
        svc.call(DESCRIPTOR, method("deleteNotificationChannel"), &delete).expect("delete");
        assert!(core.lock().unwrap().channels.is_empty());
        assert!(svc.store().posted.is_empty());
    }

    #[test]
    fn set_notification_delegate_round_trips_through_get() {
        let mut svc = NotificationsService {
            store: Arc::new(Mutex::new(NotificationStore::new("com.example.app"))),
            core: Some(crate::declared::NotificationService::new(Arc::default())),
            a11y: None,
            atms: None,
        };
        let get = raydo_aidl::lookup_by_name(DESCRIPTOR, "getNotificationDelegate")
            .expect("AIDL getNotificationDelegate");
        let set = raydo_aidl::lookup_by_name(DESCRIPTOR, "setNotificationDelegate")
            .expect("AIDL setNotificationDelegate");
        assert_eq!((set.code, get.code), (138, 139));
        let pkg = WireValue::Str(Some("com.example.app".into()));
        let get_delegate = |svc: &mut NotificationsService| {
            svc.call(DESCRIPTOR, get, std::slice::from_ref(&pkg))
                .expect("get")
                .reply
        };
        assert_eq!(get_delegate(&mut svc), vec![WireValue::Str(None)]);
        svc.call(
            DESCRIPTOR,
            set,
            &[pkg.clone(), WireValue::Str(Some("com.del".into()))],
        )
        .expect("set");
        assert_eq!(
            get_delegate(&mut svc),
            vec![WireValue::Str(Some("com.del".into()))]
        );
        // Another package's delegate is independent.
        let other = svc
            .call(DESCRIPTOR, get, &[WireValue::Str(Some("com.other".into()))])
            .expect("get other")
            .reply;
        assert_eq!(other, vec![WireValue::Str(None)]);
        svc.call(DESCRIPTOR, set, &[pkg.clone(), WireValue::Str(None)])
            .expect("clear");
        assert_eq!(get_delegate(&mut svc), vec![WireValue::Str(None)]);
    }
}

/// Resolve the host APK path for `system.notifications`'s shade app.
///
/// Order: `config: {"shade_apk": ...}`, then `RAYDO_SYSTEMUI_APK`, then the
/// installed image path (`SHADE_APK_IMAGE_REL` via `workspace_path`, checking
/// `$RAYDO_HOME` first), then the workspace fixture build (`SHADE_APK_REL`).
#[must_use]
pub fn shade_apk(config: &ModuleConfig) -> std::path::PathBuf {
    if let Some(path) = config
        .string(SHADE_APK_CONFIG)
        .filter(|path| !path.is_empty())
    {
        return std::path::PathBuf::from(path);
    }
    if let Some(path) = std::env::var_os(SHADE_APK_ENV) {
        if !path.is_empty() {
            return std::path::PathBuf::from(path);
        }
    }
    if let Some(image) = crate::workspace_path(SHADE_APK_IMAGE_REL) {
        return image;
    }
    crate::workspace_path(SHADE_APK_REL).unwrap_or_else(|| std::path::PathBuf::from(SHADE_APK_REL))
}

/// The host APK a module's declared **system app** installs
/// (`crate::module::system_apks`). The shade app is SYSUI1's system app.
#[must_use]
pub fn system_app_apk(
    module: &str,
    app: &str,
    config: &ModuleConfig,
) -> Option<std::path::PathBuf> {
    (module == MODULE_ID && app == SHADE_PACKAGE).then(|| shade_apk(config))
}
