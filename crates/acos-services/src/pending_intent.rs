//! `PendingIntent` senders — the system side (MODNOTIF4 item 2).
//!
//! On Android a `PendingIntent` *is* an `IIntentSender` binder the system
//! service handed out: `PendingIntent.writeToParcel` writes only that strong
//! binder (`base/core/java/android/app/PendingIntent.java:1500`), and firing it
//! means calling `IIntentSender.send`. So an app can only create the content
//! intent of a notification when `IActivityManager.getIntentSender` answers a
//! real sender binder — which is what this module builds.
//!
//! ## What is modelled
//!
//! * [`SenderTable`] is the `mIntentSenderRecords` map of
//!   `ActivityManagerService`: one [`PendingIntentRecord`] per live sender, keyed
//!   the way `PendingIntentRecord.Key.equals` keys it — `(type, package,
//!   activity, who, requestCode, filter-equal intents, resolvedTypes,
//!   flags-without-the-three-ephemeral-bits, uid)`
//!   (`PendingIntentRecord.java:140-190`; `Intent.filterEquals` ignores extras,
//!   so the key comparison does too). Sender binder nodes are created on demand;
//!   there is no fixed pool size.
//! * `getIntentSender` semantics (`ActivityManagerService.getIntentSender`,
//!   `base/services/core/java/com/android/server/am/ActivityManagerService.java`):
//!   `FLAG_NO_CREATE` answers the existing record or `null`, never creating one;
//!   `FLAG_CANCEL_CURRENT` cancels the matching record and creates a new one;
//!   `FLAG_UPDATE_CURRENT` keeps the record but replaces its intent extras;
//!   without either flag no record is created when one already matches.
//! * `send` replays the record's intents through the paths ACOS already owns:
//!   `start_activity` for a `getActivity` sender, the broadcast delivery queue
//!   for `getBroadcast`, `start_service` for `getService`, and an
//!   `ActivityResultItem` for an `Activity.createPendingResult` sender.
//!   `FLAG_ONE_SHOT` cancels the record after the first send and a cancelled
//!   record refuses further sends — both are recorded as evidence, never
//!   silently ignored.
//! * `IActivityManager.sendIntentSender` (code 202, what `PendingIntent.send`
//!   calls) uses the same path and answers its result. A cancelled record
//!   answers `START_CANCELED`, which the app sees as `CanceledException`. The
//!   `OnFinished` receiver runs after the send; on a broadcast it runs after
//!   the last ordered receiver finishes, with the final result code, data and
//!   extras. An `IIntentSender` the system did not create is refused by name.
//! * `cancelIntentSender` (code 64) cancels the record. The node is freed when
//!   the guest released its last binder reference; a later `send` on a held
//!   binder is refused with the same cancelled status AOSP reports.
//!
//! ## The fill-in intent (PIFILLIN)
//!
//! `PendingIntent.send(context, code, intent)` hands `IIntentSender.send` a
//! **fill-in** intent, and the image's `PendingIntentRecord.sendInner` copies
//! the stored intent and merges the fill-in into the copy (the dex is
//! disassembled in `results/handoff/PIFULLIN/pending-intent-dex.txt`):
//!
//! * **mutable sender** (no `FLAG_IMMUTABLE`): `finalIntent.fillIn(intent,
//!   key.flags)` — the merge is [`crate::fill_in`], and the merged intent is
//!   what gets delivered (activity / broadcast / service).
//! * **immutable sender**: the framework skips the merge entirely, so the
//!   stored intent is delivered and the evidence records
//!   `fill_in_ignored: true`.

use acos_parcel::BinderId;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, Weak};

use crate::ams::{BroadcastSender, IntentFacts};
use crate::error::{Result, ServiceError};
use crate::value::Bundle;

/// `PendingIntent.FLAG_ONE_SHOT`.
pub const FLAG_ONE_SHOT: i32 = 0x4000_0000;
/// `PendingIntent.FLAG_NO_CREATE`.
pub const FLAG_NO_CREATE: i32 = 0x2000_0000;
/// `PendingIntent.FLAG_CANCEL_CURRENT`.
pub const FLAG_CANCEL_CURRENT: i32 = 0x1000_0000;
/// `PendingIntent.FLAG_UPDATE_CURRENT`.
pub const FLAG_UPDATE_CURRENT: i32 = 0x0800_0000;
/// `PendingIntent.FLAG_IMMUTABLE`.
pub const FLAG_IMMUTABLE: i32 = 0x0400_0000;
/// `PendingIntent.FLAG_MUTABLE`.
pub const FLAG_MUTABLE: i32 = 0x0200_0000;
/// `PendingIntent.FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT`.
pub const FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT: i32 = 0x0100_0000;

/// The three flags `getIntentSender` strips before keying the record
/// (`ActivityManagerService.getIntentSender`).
pub const EPHEMERAL_FLAGS: i32 = FLAG_NO_CREATE | FLAG_CANCEL_CURRENT | FLAG_UPDATE_CURRENT;

// `IActivityManager.getIntentSender`'s `type`, i.e. `ActivityManager.
// INTENT_SENDER_*` (`base/core/java/android/app/ActivityManager.java:603-632`).
// The broadcast value is **1**: an older build had these four shifted by one,
// which made every `getBroadcast` sender deliver as an activity start and every
// `getActivity` sender deliver as a broadcast. The values are pinned by
// `the_sender_types_are_the_frameworks` below.
/// `INTENT_SENDER_BROADCAST`.
pub const TYPE_BROADCAST: i32 = 1;
/// `INTENT_SENDER_ACTIVITY`.
pub const TYPE_ACTIVITY: i32 = 2;
/// `INTENT_SENDER_ACTIVITY_RESULT` (an activity sender whose result goes back
/// to `resultTo`; delivered as an activity start, see [`crate::ams`]).
pub const TYPE_ACTIVITY_RESULT: i32 = 3;
/// `INTENT_SENDER_SERVICE`.
pub const TYPE_SERVICE: i32 = 4;
/// `INTENT_SENDER_FOREGROUND_SERVICE`.
pub const TYPE_FOREGROUND_SERVICE: i32 = 5;

/// `android.content.IIntentSender` transaction code of `send`
/// (`IIntentSender.aidl` has exactly one method).
pub const TRANSACTION_SEND: u32 = 1;

/// The fill-in `Intent` of one `IIntentSender.send`, as far as the sender can
/// use it.
///
/// The system side decides between merging and ignoring before it looks at the
/// body: `PendingIntentRecord.sendInner` skips `Intent.fillIn` entirely for a
/// `FLAG_IMMUTABLE` sender. That distinction is kept here so an immutable
/// sender's fill-in is neither decoded (a body this codec cannot read must not
/// fail a send the framework performs) nor merged, and the evidence still says
/// a fill-in was present.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FillIn<'a> {
    /// The caller sent no fill-in (`PendingIntent.send(context, code)`).
    None,
    /// A mutable sender received this fill-in: merge it.
    Intent(&'a IntentFacts),
    /// A fill-in arrived for an immutable sender: the framework ignores it.
    Ignored,
}

impl<'a> FillIn<'a> {
    /// Whether the caller sent a fill-in at all.
    #[must_use]
    pub fn is_some(self) -> bool {
        !matches!(self, Self::None)
    }

    /// The fill-in body, when it is one the sender may merge.
    #[must_use]
    pub fn intent(self) -> Option<&'a IntentFacts> {
        match self {
            Self::Intent(intent) => Some(intent),
            Self::None | Self::Ignored => None,
        }
    }
}

/// The arguments of `PendingIntentRecord.sendInner` beside the code and the
/// fill-in. The default is a plain `send`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SendOptions {
    /// The `IIntentReceiver` of `PendingIntent.OnFinished` (`0`: none).
    pub finished_receiver: u64,
    /// The permission a broadcast receiver must hold.
    pub required_permission: Option<String>,
    /// `BroadcastOptions.setShareIdentityEnabled`.
    pub share_identity: bool,
    /// The activity that gets the result of an activity sender (`0`: none).
    pub result_to: u64,
    /// The AIDL `resultWho` string.
    pub result_who: Option<String>,
    /// The request code of the result.
    pub request_code: i32,
    /// Intent flags `flags_values` may change (a mutable sender only).
    pub flags_mask: i32,
    /// The new values of the flags in `flags_mask`.
    pub flags_values: i32,
    /// `ActivityOptions.getPendingIntentLaunchFlags`, added to every sender.
    pub launch_flags: i32,
}

/// One `send` (or one refused `send`).
#[derive(Debug, Clone, PartialEq)]
pub struct SendEvidence {
    /// The `code` argument of `send` (`Activity.RESULT_*` when the sender
    /// belongs to an activity result).
    pub code: i32,
    /// `Ok(code)` for the `start_activity`/`start_service` answer, or the
    /// structured error the delivery path raised.
    pub outcome: std::result::Result<i32, String>,
    /// The intent that was replayed.
    pub intent: IntentFacts,
    /// `true` when the record was cancelled (AOSP logs and returns).
    pub refused_cancelled: bool,
    /// `true` when the send carried a non-null fill-in `Intent` and the sender
    /// is immutable: the image's `sendInner` skips `Intent.fillIn` for
    /// `FLAG_IMMUTABLE`, so the stored intent is delivered unchanged.
    pub fill_in_ignored: bool,
    /// The caller's fill-in intent, exactly as it was read off the wire.
    pub fill_in: Option<IntentFacts>,
    /// The `FILL_IN_*` bits `Intent.fillIn` reported (0 for an immutable
    /// sender, which never merges).
    pub fill_in_changes: i32,
}

/// One `PendingIntent` the system owns.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingIntentRecord {
    /// The sender type (`getIntentSender`'s first argument).
    pub kind: i32,
    /// The creating package.
    pub package: String,
    /// The **creating** process's uid, i.e. `PendingIntentRecord.uid`
    /// (`ActivityManagerService.getIntentSender` stores
    /// `Binder.getCallingUid()` in the record, not the package's primary uid).
    ///
    /// `getInfoForIntentSender` answers it as `PendingIntentInfo.mCreatorUid`,
    /// which is what `PendingIntent.getCreatorUid()` returns
    /// (`PendingIntent.java:1600` `getCachedInfo`). PROCUID README §7 item 2: it
    /// used to be the fixture uid for every record, so a pending intent created
    /// by a second app reported the primary package's uid.
    pub uid: i32,
    /// The caller's request code.
    pub request_code: i32,
    /// `PendingIntentRecord.Key.activity` (activity result senders).
    pub activity: u64,
    /// `PendingIntentRecord.Key.who` (activity result senders).
    pub who: Option<String>,
    /// The flags the record was created with (including
    /// `FLAG_ONE_SHOT`/`FLAG_IMMUTABLE`; the three ephemeral bits are stripped).
    pub flags: i32,
    /// The intents `getIntentSender` was given.
    pub intents: Vec<IntentFacts>,
    /// The resolved types, index-aligned with `intents`.
    pub resolved_types: Vec<Option<String>>,
    /// The authenticated creator identity preserved through every replay.
    pub sender: BroadcastSender,
    /// The creator's `ActivityOptions` bundle. It is never an intent extra.
    pub options: Option<Bundle>,
    /// `PendingIntentRecord.canceled`.
    pub cancelled: bool,
    /// `IResultReceiver` binders registered through `addCancelListener`.
    pub cancel_listeners: Vec<u64>,
    /// Every send the system performed (evidence).
    pub sends: Vec<SendEvidence>,
}

impl PendingIntentRecord {
    /// `PendingIntentRecord.Key` equality, minus the ephemeral flags.
    ///
    /// `intents` compare with `Intent.filterEquals` (extras are not part of the
    /// key, which is why `FLAG_UPDATE_CURRENT` can replace them in place).
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn same_key(
        &self,
        kind: i32,
        package: &str,
        request_code: i32,
        flags: i32,
        intents: &[IntentFacts],
        resolved_types: &[Option<String>],
        uid: i32,
        activity: u64,
        who: Option<&str>,
    ) -> bool {
        self.kind == kind
            && self.package == package
            && self.request_code == request_code
            && self.flags == flags & !EPHEMERAL_FLAGS
            && self.uid == uid
            && self.activity == activity
            && self.who.as_deref() == who
            && self.resolved_types == resolved_types
            && self.intents.len() == intents.len()
            && self
                .intents
                .iter()
                .zip(intents)
                .all(|(a, b)| filter_equals(a, b))
    }

    /// The record as the control ops report it.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": self.kind,
            "package": self.package,
            "uid": self.uid,
            "request_code": self.request_code,
            "activity": self.activity,
            "who": self.who,
            "flags": self.flags,
            "cancelled": self.cancelled,
            "intents": self.intents.iter().map(intent_json).collect::<Vec<_>>(),
            "options": self.options.as_ref().map(|b| {
                b.entries.iter().map(|(k, v)| serde_json::json!([k, format!("{v:?}")])).collect::<Vec<_>>()
            }),
            "sends": self.sends.iter().map(|s| serde_json::json!({
                "code": s.code,
                "refused_cancelled": s.refused_cancelled,
                "fill_in_ignored": s.fill_in_ignored,
                "fill_in_changes": s.fill_in_changes,
                "fill_in": s.fill_in.as_ref().map(intent_json),
                "outcome": match &s.outcome {
                    Ok(code) => serde_json::json!({"start_result": code}),
                    Err(error) => serde_json::json!({"error": error}),
                },
                "intent": intent_json(&s.intent),
            })).collect::<Vec<_>>(),
        })
    }
}

fn intent_json(intent: &IntentFacts) -> serde_json::Value {
    serde_json::json!({
        "action": intent.action,
        "data": intent.data,
        "package": intent.package,
        "component": intent.component.as_ref().map(|(p, c)| format!("{p}/{c}")),
        "categories": intent.categories,
    })
}

/// `Intent.filterEquals`: action, data, type, identifier, package, component and
/// categories — **not** extras.
fn filter_equals(a: &IntentFacts, b: &IntentFacts) -> bool {
    a.action == b.action
        && a.data == b.data
        && a.package == b.package
        && a.component == b.component
        && a.categories == b.categories
}

/// The sender records plus the on-demand `IIntentSender` binder nodes that
/// address them.
///
/// A record allocates its node the first time `getIntentSender` creates it.
/// [crate::registry::install] publishes the host's [`crate::host::NodeRegistrar`]
/// and a weak handle to the session state, so a session pays nothing for
/// senders it never creates. `bind_nodes` remains the static test seam: the
/// preset ids are handed out first.
#[derive(Debug, Default)]
pub struct SenderTable {
    records: BTreeMap<u64, PendingIntentRecord>,
    preset_nodes: VecDeque<u64>,
    registrar: Option<crate::host::NodeRegistrar>,
    atms: Option<Weak<Mutex<crate::atms::AtmsState>>>,
    cancelled_senders: Vec<u64>,
    cancel_listener_deliveries: Vec<crate::host::PendingDelivery>,
}

impl SenderTable {
    /// Bind preset sender binders (tests and static fixtures).
    pub fn bind_nodes(&mut self, nodes: Vec<u64>) {
        self.preset_nodes = nodes.into_iter().collect();
    }

    /// Publish the session's node registrar and owning state (install time).
    pub fn configure(
        &mut self,
        registrar: crate::host::NodeRegistrar,
        atms: Weak<Mutex<crate::atms::AtmsState>>,
    ) {
        self.registrar = Some(registrar);
        self.atms = Some(atms);
    }

    fn allocate_node(&mut self) -> Result<u64> {
        if let Some(binder) = self.preset_nodes.pop_front() {
            return Ok(binder);
        }
        if let (Some(registrar), Some(atms)) = (self.registrar.as_ref(), self.atms.clone()) {
            let binder = registrar.register_with(DESCRIPTOR, move |binder| {
                Box::new(IntentSenderService::new(atms, binder.0))
            });
            return Ok(binder.0);
        }
        Err(ServiceError::ResourceLimit {
            what: "pending-intent senders without a node source".into(),
            limit: 0,
        })
    }

    /// The record behind a sender binder.
    #[must_use]
    pub fn record(&self, binder: u64) -> Option<&PendingIntentRecord> {
        self.records.get(&binder)
    }

    /// Every live record, with the binder that addresses it.
    #[must_use]
    pub fn list(&self) -> Vec<(u64, &PendingIntentRecord)> {
        self.records.iter().map(|(binder, record)| (*binder, record)).collect()
    }

    /// `IActivityManager.getIntentSender`.
    ///
    /// Returns the sender binder, or `None` for `FLAG_NO_CREATE` with no
    /// matching record (the framework's `null`). The caller does the delivery;
    /// see [`fire`].
    pub fn get_intent_sender(
        &mut self,
        kind: i32,
        package: &str,
        request_code: i32,
        flags: i32,
        intents: Vec<IntentFacts>,
        resolved_types: Vec<Option<String>>,
        options: Option<Bundle>,
        sender: BroadcastSender,
    ) -> Result<Option<u64>> {
        self.get_intent_sender_with_key(
            kind,
            package,
            request_code,
            flags,
            intents,
            resolved_types,
            options,
            sender,
            0,
            None,
        )
    }

    /// [`Self::get_intent_sender`] with the remaining `PendingIntentRecord.Key`
    /// identity (`activity` token and `who`).
    #[allow(clippy::too_many_arguments)]
    pub fn get_intent_sender_with_key(
        &mut self,
        kind: i32,
        package: &str,
        request_code: i32,
        flags: i32,
        intents: Vec<IntentFacts>,
        resolved_types: Vec<Option<String>>,
        options: Option<Bundle>,
        sender: BroadcastSender,
        activity: u64,
        who: Option<String>,
    ) -> Result<Option<u64>> {
        if !matches!(
            kind,
            TYPE_BROADCAST
                | TYPE_ACTIVITY
                | TYPE_ACTIVITY_RESULT
                | TYPE_SERVICE
                | TYPE_FOREGROUND_SERVICE
        ) {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: "android.app.IActivityManager".into(),
                code: 62,
                method: format!("getIntentSender type {kind}"),
            });
        }
        if intents.is_empty() {
            return Err(ServiceError::BadRequest {
                interface: "android.app.IActivityManager".into(),
                method: "getIntentSender".into(),
                detail: "an empty intent array cannot be sent".into(),
            });
        }
        if kind != TYPE_ACTIVITY_RESULT
            && flags & FLAG_NO_CREATE == 0
            && flags & FLAG_MUTABLE != 0
            && flags & FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT == 0
            && intents
                .iter()
                .any(|intent| intent.component.is_none() && intent.package.is_none())
        {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                format!(
                    "{package}: Targeting U+ (version 34 and above) disallows creating or \
                     retrieving a PendingIntent with FLAG_MUTABLE, an implicit Intent within \
                     and without FLAG_NO_CREATE and FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT for \
                     security reasons. To retrieve an already existing PendingIntent, use \
                     FLAG_NO_CREATE, however, to create a new PendingIntent with an implicit \
                     Intent use FLAG_IMMUTABLE."
                ),
            ));
        }
        let key_flags = flags & !EPHEMERAL_FLAGS;
        let uid = acos_parcel::calling_uid() as i32;
        let found = self.records.iter().find_map(|(binder, record)| {
            (!record.cancelled
                && record.same_key(
                    kind,
                    package,
                    request_code,
                    flags,
                    &intents,
                    &resolved_types,
                    uid,
                    activity,
                    who.as_deref(),
                ))
            .then_some(*binder)
        });

        if let Some(binder) = found {
            if flags & FLAG_NO_CREATE != 0 {
                return Ok(Some(binder));
            }
            if flags & FLAG_CANCEL_CURRENT == 0 {
                if flags & FLAG_UPDATE_CURRENT != 0 {
                    if let Some(record) = self.records.get_mut(&binder) {
                        let mut intents = intents;
                        if let (Some(new), Some(old)) = (intents.last_mut(), record.intents.last())
                        {
                            let extras = std::mem::take(&mut new.extras);
                            *new = old.clone();
                            new.extras = extras;
                        }
                        record.intents = intents;
                        record.resolved_types = resolved_types;
                    }
                }
                return Ok(Some(binder));
            }
            self.mark_cancelled(binder);
        } else if flags & FLAG_NO_CREATE != 0 {
            return Ok(None);
        }

        let binder = self.allocate_node()?;
        self.records.insert(
            binder,
            PendingIntentRecord {
                kind,
                package: package.to_string(),
                uid,
                request_code,
                flags: key_flags,
                intents,
                resolved_types,
                sender,
                options,
                cancelled: false,
                cancel_listeners: Vec::new(),
                sends: Vec::new(),
                activity,
                who,
            },
        );
        Ok(Some(binder))
    }

    fn mark_cancelled(&mut self, binder: u64) -> bool {
        let listeners = match self.records.get_mut(&binder) {
            Some(record) if !record.cancelled => {
                record.cancelled = true;
                std::mem::take(&mut record.cancel_listeners)
            }
            _ => return false,
        };
        self.cancelled_senders.push(binder);
        for receiver in listeners {
            self.cancel_listener_deliveries
                .push(result_receiver_delivery(receiver));
        }
        true
    }

    /// `IActivityManager.cancelIntentSender`: cancel the record behind `binder`.
    pub fn cancel(&mut self, binder: u64) -> bool {
        self.mark_cancelled(binder)
    }

    /// Cancel every live record created by `package`.
    pub fn cancel_package(&mut self, package: &str) -> usize {
        let binders: Vec<u64> = self
            .records
            .iter()
            .filter(|(_, record)| record.package == package && !record.cancelled)
            .map(|(binder, _)| *binder)
            .collect();
        let mut cancelled = 0;
        for binder in binders {
            if self.mark_cancelled(binder) {
                cancelled += 1;
            }
        }
        cancelled
    }

    /// Store the evidence of one send against the record behind `binder`.
    pub fn record_send(&mut self, binder: u64, evidence: SendEvidence) {
        let cancelled = self
            .records
            .get(&binder)
            .is_some_and(|record| record.flags & FLAG_ONE_SHOT != 0 && !record.cancelled);
        if cancelled {
            self.mark_cancelled(binder);
        }
        if let Some(record) = self.records.get_mut(&binder) {
            record.sends.push(evidence);
        }
    }

    /// `IActivityManager.registerIntentSenderCancelListenerEx`: register the
    /// caller's `IResultReceiver` for cancellation of the record behind `binder`.
    pub fn register_cancel_listener(&mut self, binder: u64, receiver: u64) -> bool {
        match self.records.get_mut(&binder) {
            Some(record) if !record.cancelled => {
                if !record.cancel_listeners.contains(&receiver) {
                    record.cancel_listeners.push(receiver);
                }
                true
            }
            Some(_) => false,
            None => true,
        }
    }

    /// `IActivityManager.unregisterIntentSenderCancelListener`.
    pub fn unregister_cancel_listener(&mut self, binder: u64, receiver: u64) {
        if let Some(record) = self.records.get_mut(&binder) {
            record
                .cancel_listeners
                .retain(|listener| *listener != receiver);
        }
    }

    /// Drain the `IResultReceiver.send` deliveries queued by cancellations.
    pub fn drain_cancel_listener_deliveries(&mut self) -> Vec<crate::host::PendingDelivery> {
        std::mem::take(&mut self.cancel_listener_deliveries)
    }

    /// The guest released its reference to a sender node. The record is
    /// dropped when AOSP already freed it (cancelled or one-shot used).
    pub fn guest_released(&mut self, binder: u64) -> bool {
        match self.records.get(&binder) {
            Some(record) if record.cancelled => {
                self.records.remove(&binder);
                true
            }
            _ => false,
        }
    }

    /// The record behind `binder`, cloned, for a caller that must drop the
    /// borrow before delivering.
    #[must_use]
    pub fn record_cloned(&self, binder: u64) -> Option<PendingIntentRecord> {
        self.record(binder).cloned()
    }

    pub fn drain_cancelled(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.cancelled_senders)
    }
}

/// The binder id of a sender node.
#[must_use]
pub fn binder_id(id: u64) -> BinderId {
    BinderId(id)
}

fn result_receiver_delivery(receiver: u64) -> crate::host::PendingDelivery {
    let info = acos_aidl::lookup_by_name("com.android.internal.os.IResultReceiver", "send")
        .expect("IResultReceiver.send is in the AIDL table");
    let args = vec![
        crate::value::Value::Int(0),
        crate::value::Value::Bundle(None),
    ];
    let data =
        crate::codec::build_request("com.android.internal.os.IResultReceiver", info, &args)
            .unwrap_or_default();
    crate::host::PendingDelivery {
        target: acos_parcel::BinderId(receiver),
        interface: "com.android.internal.os.IResultReceiver".into(),
        code: info.code,
        method: info.name.clone(),
        data,
    }
}

/// One `android.content.IIntentSender` node.
///
/// The descriptor has no entry in the decoded `acos-aidl` tables
/// (`IIntentSender.aidl` is a hand-written AIDL interface with a single oneway
/// method), so the node serves the transaction itself: code
/// [`TRANSACTION_SEND`] replays the record behind *this* slot. The reply body is
/// empty (oneway); a refusal is evidence on the record, exactly as
/// `PendingIntentRecord.sendInner` logs and returns.
pub struct IntentSenderService {
    atms: Weak<Mutex<crate::atms::AtmsState>>,
    binder: u64,
}

/// The AIDL descriptor of the sender node.
pub const DESCRIPTOR: &str = "android.content.IIntentSender";

impl IntentSenderService {
    /// A node for `binder` over the session's ATMS state.
    #[must_use]
    pub fn new(
        atms: Weak<Mutex<crate::atms::AtmsState>>,
        binder: u64,
    ) -> Self {
        Self { atms, binder }
    }
}

impl crate::host::ServiceObject for IntentSenderService {
    fn call(
        &mut self,
        interface: &str,
        method: &acos_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<crate::host::CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: format!("{interface} (IIntentSender is a raw node)"),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut acos_parcel::Parcel,
        _reply: &mut acos_parcel::Parcel,
    ) -> Result<bool> {
        if interface != DESCRIPTOR {
            return Ok(false);
        }
        if code != TRANSACTION_SEND {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: DESCRIPTOR.to_string(),
                code,
                method: format!("IIntentSender code {code} (only send is modelled)"),
            });
        }
        // `send(int code, in Intent intent, String resolvedType, in IBinder
        // whitelistToken, IIntentReceiver finishedReceiver, String
        // requiredPermission, in Bundle options)`. The `code` argument is what
        // the evidence reports.
        let code_arg = data.read_int32().unwrap_or(0);
        // The fill-in is a nullable parcelable (`writeTypedObject`): a `1`
        // marker means an `Intent` body follows. An **immutable** sender never
        // merges it (`PendingIntentRecord.sendInner` skips `fillIn` for
        // `FLAG_IMMUTABLE`), so its body is not decoded at all — a body this
        // codec cannot read (an extra that hides a binder, a malformed
        // field shape) must not turn a send the framework would
        // perform into an error. A **mutable** sender
        // does merge it, so its body must decode: an unreadable fill-in is the
        // structured `UnsupportedParcelable`, never a send without it.
        let has_fill_in = data.read_parcelable_marker().unwrap_or(false);
        let atms = self.atms.upgrade().ok_or_else(|| ServiceError::BadRequest {
            interface: DESCRIPTOR.into(),
            method: "send".into(),
            detail: "the session state for this sender is gone".into(),
        })?;
        let mutable = {
            let state = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .ams
                .intent_senders
                .record(self.binder)
                .map(|record| record.flags & FLAG_IMMUTABLE == 0)
                .unwrap_or(false)
        };
        let fill_in_facts = if has_fill_in && mutable {
            let value = crate::parcelable::read_intent(data)?;
            Some(IntentFacts::from_parcelable(&value))
        } else {
            None
        };
        let fill_in = match &fill_in_facts {
            Some(facts) => FillIn::Intent(facts),
            None if has_fill_in => FillIn::Ignored,
            None => FillIn::None,
        };
        let mut state = atms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let evidence = state
            .ams
            .send_pending_intent_with_fill_in(self.binder, code_arg, fill_in);
        state.ams.notify_cancelled_intent_senders();
        state.enqueue_pending_resumes();
        state.flush_pending_activity_results();
        match evidence {
            Err(error @ ServiceError::UnsupportedAndroidApi { .. }) => Err(error),
            _ => Ok(true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::ServiceObject as _;

    fn activity(package: &str, class: &str) -> IntentFacts {
        IntentFacts::explicit(package, class)
    }

    fn table() -> SenderTable {
        let mut table = SenderTable::default();
        table.bind_nodes(vec![100, 101, 102, 103]);
        table
    }

    /// The sender `type` values are `ActivityManager.INTENT_SENDER_*`
    /// (`base/core/java/android/app/ActivityManager.java:603-632`), and the
    /// framework really sends them: the image's
    /// `PendingIntent.getBroadcastAsUser` passes `1`
    /// (`framework/classes.dex`, disassembled in
    /// `results/handoff/PIFILLIN/pending-intent-dex.txt`).
    #[test]
    fn the_sender_types_are_the_frameworks() {
        assert_eq!(TYPE_BROADCAST, 1);
        assert_eq!(TYPE_ACTIVITY, 2);
        assert_eq!(TYPE_ACTIVITY_RESULT, 3);
        assert_eq!(TYPE_SERVICE, 4);
        assert_eq!(TYPE_FOREGROUND_SERVICE, 5);
    }

    #[test]
    fn the_same_key_returns_the_same_sender_and_no_create_never_creates() {
        let mut table = table();
        let intent = activity("dev.acos.fixtures.notif", "MainActivity");
        let first = table
            .get_intent_sender(
                TYPE_ACTIVITY,
                "dev.acos.fixtures.notif",
                7,
                FLAG_IMMUTABLE,
                vec![intent.clone()],
                vec![None],
                None,
                BroadcastSender::system(),
            )
            .expect("allocate")
            .expect("a binder");
        let again = table
            .get_intent_sender(
                TYPE_ACTIVITY,
                "dev.acos.fixtures.notif",
                7,
                FLAG_IMMUTABLE,
                vec![intent.clone()],
                vec![None],
                None,
                BroadcastSender::system(),
            )
            .expect("reuse")
            .expect("a binder");
        assert_eq!(first, again, "an equal key is the same record");
        assert_eq!(table.list().len(), 1);

        // NO_CREATE for a key that does not exist answers null.
        let missing = table
            .get_intent_sender(
                TYPE_ACTIVITY,
                "dev.acos.fixtures.notif",
                8,
                FLAG_NO_CREATE,
                vec![intent.clone()],
                vec![None],
                None,
                BroadcastSender::system(),
            )
            .expect("no-create");
        assert!(missing.is_none(), "FLAG_NO_CREATE never creates a record");
        assert_eq!(table.list().len(), 1);
        // NO_CREATE for a key that does exist answers its binder. The key keeps
        // every flag but the three ephemeral ones, so the lookup has to pass the
        // same `FLAG_IMMUTABLE` the record was created with (AOSP: `flags &=
        // ~(NO_CREATE|CANCEL_CURRENT|UPDATE_CURRENT)`).
        let existing = table
            .get_intent_sender(
                TYPE_ACTIVITY,
                "dev.acos.fixtures.notif",
                7,
                FLAG_IMMUTABLE | FLAG_NO_CREATE,
                vec![intent],
                vec![None],
                None,
                BroadcastSender::system(),
            )
            .expect("no-create")
            .expect("the existing record");
        assert_eq!(existing, first);
    }

    #[test]
    fn update_current_replaces_the_extras_and_cancel_current_replaces_the_record() {
        let mut table = table();
        let intent = activity("dev.acos.fixtures.notif", "MainActivity");
        let binder = table
            .get_intent_sender(
                TYPE_ACTIVITY,
                "dev.acos.fixtures.notif",
                3,
                FLAG_UPDATE_CURRENT,
                vec![intent.clone().with_string_extra("title", "first")],
                vec![None],
                None,
                BroadcastSender::system(),
            )
            .expect("allocate")
            .expect("a binder");
        let update = |table: &mut SenderTable, flags| {
            table
                .get_intent_sender(
                    TYPE_ACTIVITY,
                    "dev.acos.fixtures.notif",
                    3,
                    flags,
                    vec![intent.clone().with_string_extra("title", "second")],
                    vec![None],
                    None,
                    BroadcastSender::system(),
                )
                .expect("update")
                .expect("a binder")
        };
        let title = |table: &SenderTable| {
            table.record(binder).expect("record").intents[0]
                .extras
                .get("title")
                .cloned()
        };
        assert_eq!(update(&mut table, 0), binder);
        assert_eq!(title(&table), Some(crate::ams::Extra::String("first".into())));
        assert_eq!(update(&mut table, FLAG_UPDATE_CURRENT), binder);
        assert_eq!(title(&table), Some(crate::ams::Extra::String("second".into())));

        // CANCEL_CURRENT cancels the record and allocates a new slot.
        let cancelled = table
            .get_intent_sender(
                TYPE_ACTIVITY,
                "dev.acos.fixtures.notif",
                3,
                FLAG_CANCEL_CURRENT,
                vec![intent.clone()],
                vec![None],
                None,
                BroadcastSender::system(),
            )
            .expect("cancel current")
            .expect("a binder");
        assert_ne!(cancelled, binder, "CANCEL_CURRENT allocates a new record");
        assert!(
            table.record(binder).map(|r| r.cancelled).unwrap_or(false)
                || table.record(binder).is_none(),
            "the previous record is cancelled"
        );
    }

    #[test]
    fn cancel_and_one_shot_are_evidence_not_silence() {
        let mut table = table();
        let intent = activity("dev.acos.fixtures.notif", "MainActivity");
        let binder = table
            .get_intent_sender(
                TYPE_BROADCAST,
                "dev.acos.fixtures.notif",
                1,
                FLAG_ONE_SHOT,
                vec![intent.clone()],
                vec![None],
                None,
                BroadcastSender::system(),
            )
            .expect("allocate")
            .expect("a binder");
        table.record_send(
            binder,
            SendEvidence {
                code: 0,
                outcome: Ok(0),
                intent,
                refused_cancelled: false,
                fill_in_ignored: false,
                fill_in: None,
                fill_in_changes: 0,
            },
        );
        let record = table.record(binder).expect("record");
        assert!(record.cancelled, "FLAG_ONE_SHOT cancels after one send");
        assert_eq!(record.sends.len(), 1);
        assert!(
            !table.cancel(binder),
            "an already-cancelled record is not cancelled twice"
        );
    }

    #[test]
    fn senders_are_created_on_demand_beyond_sixteen() {
        let mut table = SenderTable::default();
        let host = crate::host::ServiceHost::new();
        table.configure(host.node_registrar(), Weak::new());
        let mut binders = std::collections::BTreeSet::new();
        for request in 0..200 {
            let binder = table
                .get_intent_sender(
                    TYPE_SERVICE,
                    "dev.acos.fixtures.notif",
                    request,
                    0,
                    vec![IntentFacts::explicit("pkg", format!("Service{request}"))],
                    vec![None],
                    None,
                    BroadcastSender::system(),
                )
                .expect("allocate")
                .expect("a binder");
            assert!(binders.insert(binder), "every live sender has its own node");
        }
        assert_eq!(binders.len(), 200);
        let first = *binders.iter().next().expect("a sender");
        assert!(table.cancel(first));
        assert!(!table.guest_released(0xffff), "unknown nodes are never dropped");
        assert!(table.guest_released(first), "a cancelled sender frees its node");
        assert!(table.record(first).is_none());
        let live = *binders.iter().nth(1).expect("a second sender");
        assert!(!table.guest_released(live), "a live record keeps its node");
        assert!(table.record(live).is_some());
    }

    /// `send`'s request body: `code`, the nullable fill-in marker and the real
    /// `Intent.writeToParcel` body.
    fn send_request(code: i32, fill_in: Option<&IntentFacts>) -> acos_parcel::Parcel {
        let mut parcel = acos_parcel::Parcel::new();
        parcel.write_int32(code);
        parcel.write_parcelable_marker(fill_in.is_some());
        if let Some(fill_in) = fill_in {
            crate::parcelable::write_intent(&mut parcel, &fill_in.to_parcelable())
                .expect("encode the fill-in");
        }
        // A request parcel arrives at position 0; `write_*` leaves the cursor at
        // the end.
        parcel.set_data_position(0);
        parcel
    }

    /// A request whose fill-in body is one this codec refuses (a non-null
    /// `android.net.Uri`), to prove the sender decision comes *before* the
    /// decode.
    /// LAUNCHEXTRAS: a fill-in Intent whose one extra is a Parcelable class the
    /// codec has no spec for and whose length word does not cover the class name,
    /// so it cannot be carried as opaque bytes either. This is the "unreadable body" the mutable sender
    /// must refuse; it used to be a non-null `Uri` presence word, which the
    /// Intent codec now reads (the image's StringUri shape), so the fixture uses
    /// the refusal that still exists: an extra whose type cannot be encoded.
    fn unreadable_fill_in_request(code: i32) -> acos_parcel::Parcel {
        let mut parcel = acos_parcel::Parcel::new();
        parcel.write_int32(code);
        parcel.write_parcelable_marker(true);
        parcel.write_string8_opt(None).expect("action"); // mAction
        parcel.write_int32(0); // mData: null Uri
        parcel.write_string8_opt(None).expect("type"); // mType
        parcel.write_string8_opt(None).expect("identifier"); // mIdentifier
        parcel.write_int32(0); // mFlags
        parcel.write_string8_opt(None).expect("package"); // mPackage
        parcel.write_string16_opt(None).expect("component"); // mComponent (null)
        parcel.write_int32(0); // mSourceBounds
        parcel.write_int32(0); // mCategories
        parcel.write_int32(0); // mSelector
        parcel.write_int32(0); // mClipData
        parcel.write_int32(0); // mContentUserHint
        // Extras, written by hand: one `VAL_PARCELABLE` whose class has no codec.
        // The writer refuses such a class (that is the point), so the wire shape
        // is assembled directly: [bundle length][magic][size] then
        // [String16 key][VAL_PARCELABLE][value length][String16 class].
        let length_at = parcel.data_size();
        parcel.write_int32(0); // Bundle length, patched below
        parcel.write_int32(crate::parcelable::BUNDLE_MAGIC as i32);
        parcel.write_int32(1); // one entry
        parcel.write_string16("unknown").expect("key");
        parcel.write_int32(crate::parcelable::val::PARCELABLE);
        parcel.write_int32(0); // VAL_PARCELABLE body length
        parcel
            .write_string16("dev.acos.fixtures.NoSuchParcelableCodec")
            .expect("class");
        let end = parcel.data_size();
        parcel.set_data_position(length_at);
        parcel.write_int32(i32::try_from(end - length_at - 4).expect("bundle length"));
        parcel.set_data_position(end);
        parcel.set_data_position(0);
        parcel
    }

    fn sender_node(
        flags: i32,
    ) -> (
        IntentSenderService,
        u64,
        std::sync::Arc<std::sync::Mutex<crate::atms::AtmsState>>,
    ) {
        let state = std::sync::Arc::new(std::sync::Mutex::new(crate::atms::AtmsState::new()));
        let host = crate::host::ServiceHost::new();
        let binder = {
            let mut guard = state.lock().expect("state");
            guard
                .ams
                .intent_senders
                .configure(host.node_registrar(), std::sync::Arc::downgrade(&state));
            guard
                .ams
                .intent_senders
                .get_intent_sender(
                    TYPE_ACTIVITY,
                    "dev.acos.fixtures.notif",
                    0,
                    flags,
                    vec![activity("dev.acos.fixtures.notif", "Target")],
                    vec![None],
                    None,
                    BroadcastSender::system(),
                )
                .expect("getIntentSender")
                .expect("a binder")
        };
        (
            IntentSenderService::new(std::sync::Arc::downgrade(&state), binder),
            binder,
            state,
        )
    }

    /// PIFILLIN: `PendingIntentRecord.sendInner` merges a caller's fill-in into
    /// a **mutable** sender and delivers the merged intent. The extras merge is
    /// the observable: the fill-in's key lands in the delivered intent and the
    /// evidence reports both the fill-in and the `FILL_IN_*` change mask.
    #[test]
    fn a_fill_in_on_a_mutable_sender_is_merged_and_delivered() {
        let (mut node, binder, state_handle) = sender_node(FLAG_MUTABLE);
        let fill_in =
            IntentFacts::action("fill.action").with_string_extra("location", "37.4220,-122.0841");
        let mut data = send_request(0, Some(&fill_in));
        let mut reply = acos_parcel::Parcel::new();
        node.raw_transact(DESCRIPTOR, TRANSACTION_SEND, &mut data, &mut reply)
            .expect("a mutable sender merges the fill-in");
        let state = state_handle.lock().expect("state");
        let record = state.ams.intent_senders.record(binder).expect("record");
        assert_eq!(record.sends.len(), 1, "the send is recorded once");
        let evidence = &record.sends[0];
        assert!(
            !evidence.fill_in_ignored,
            "a mutable sender never ignores it"
        );
        assert_eq!(evidence.fill_in_changes, crate::fill_in::FILL_IN_ACTION);
        assert_eq!(
            evidence.intent.action.as_deref(),
            Some("fill.action"),
            "the delivered intent is the merged one"
        );
        assert!(
            matches!(
                evidence.intent.extras.get("location"),
                Some(crate::ams::Extra::String(value)) if value == "37.4220,-122.0841"
            ),
            "the fill-in's extra reached the delivered intent: {:?}",
            evidence.intent.extras
        );
        // The stored record is not mutated (AOSP merges into a copy).
        assert_eq!(
            record.intents[0].action, None,
            "the record still replays its stored intent"
        );
    }

    /// The immutable case the notification tap uses: `sendInner` skips
    /// `Intent.fillIn` for `FLAG_IMMUTABLE`, so the stored intent is delivered
    /// unchanged and the evidence names the ignored fill-in.
    #[test]
    fn a_fill_in_on_an_immutable_sender_is_ignored_and_named() {
        let (mut node, binder, state_handle) = sender_node(FLAG_IMMUTABLE);
        let fill_in = IntentFacts::action("fill.action").with_string_extra("k", "v");
        let mut data = send_request(0, Some(&fill_in));
        let mut reply = acos_parcel::Parcel::new();
        node.raw_transact(DESCRIPTOR, TRANSACTION_SEND, &mut data, &mut reply)
            .expect("an immutable sender still sends");
        let state = state_handle.lock().expect("state");
        let record = state.ams.intent_senders.record(binder).expect("record");
        assert_eq!(record.sends.len(), 1);
        let evidence = &record.sends[0];
        assert!(
            evidence.fill_in_ignored,
            "the fill-in is named on the evidence"
        );
        assert_eq!(evidence.fill_in_changes, 0, "nothing was merged");
        assert_eq!(evidence.code, 0);
        assert_eq!(
            evidence.intent.action, None,
            "the stored intent was delivered"
        );
        assert!(evidence.intent.extras.is_empty());
    }

    /// The sender decision comes **before** the decode: an immutable sender's
    /// fill-in is ignored, so a body this codec cannot read must not fail a
    /// send the framework performs. A mutable sender must read it, and an
    /// unreadable fill-in there is the structured refusal.
    #[test]
    fn an_unreadable_fill_in_is_ignored_by_an_immutable_sender_and_refused_by_a_mutable_one() {
        let (mut immutable, _, _state) = sender_node(FLAG_IMMUTABLE);
        let mut data = unreadable_fill_in_request(0);
        let mut reply = acos_parcel::Parcel::new();
        immutable
            .raw_transact(DESCRIPTOR, TRANSACTION_SEND, &mut data, &mut reply)
            .expect("an immutable sender never reads the fill-in it ignores");

        let (mut mutable, binder, state_handle) = sender_node(FLAG_MUTABLE);
        let mut data = unreadable_fill_in_request(0);
        let mut reply = acos_parcel::Parcel::new();
        let error = mutable
            .raw_transact(DESCRIPTOR, TRANSACTION_SEND, &mut data, &mut reply)
            .expect_err("a mutable sender cannot merge a body it cannot read");
        assert_eq!(
            error.code(),
            crate::codes::SERVICE_UNSUPPORTED_PARCELABLE,
            "the refusal is the unreadable parcelable, not a silent send: {error:?}"
        );
        let state = state_handle.lock().expect("state");
        let record = state.ams.intent_senders.record(binder).expect("record");
        assert!(
            record.sends.is_empty(),
            "a refused send is not evidence of a delivery: {:?}",
            record.sends
        );
    }
}
