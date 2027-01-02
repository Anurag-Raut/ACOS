//! Activity-manager service side: guest-initiated `startActivity`,
//! `startService`/`stopService`/`bindService`/`unbindService`,
//! `registerReceiver`/`unregisterReceiver`/`broadcastIntent`, and
//! `getContentProvider`/`publishContentProviders` acquisition.
//!
//! This is the state machine behind `android.app.IActivityManager` /
//! `android.app.IActivityTaskManager` for the methods the dogfood fixtures
//! (`service-provider`, `two-activity`) reach. It is intentionally VM-free:
//! like every other `raydo-services` module it consumes the decoded
//! [`raydo_aidl`] argument list and records the *typed* intent facts, pending
//! launches and pending binder deliveries. `raydo-runtime` materialises the real
//! framework objects (`Intent`, `ClientTransaction`, `IServiceConnection`
//! deliveries) from those facts.
//!
//! ## Intent facts
//!
//! A real AIDL `Intent` argument is written with `Intent.writeToParcel`. Rather
//! than duplicate that (large, versioned) layout here, `raydo-runtime::ams_java`
//! reads the real `android.content.Intent` object through the Java bridge and
//! reduces it to the typed [`IntentFacts`] this module consumes. The reduction
//! is lossless for the fields the fixtures use (action, data, package,
//! explicit component, categories, string/int/bool extras); an intent option
//! this module cannot honour is a structured error, never a silent success.
//!
//! ## Never fake
//!
//! * An implicit intent that matches zero or more than one declared component is
//!   a structured `SERVICE_ILLEGAL_STATE`, never a coin flip.
//! * `stopService` on a service that was never started returns `false`.
//! * `getContentProvider` for an authority with no published provider returns
//!   `null` (exactly what a real `ContentResolver.acquireProvider` sees).
//! * Any unsupported transaction (flag, launch mode, provider method) raises
//!   `UNSUPPORTED_ANDROID_API`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use raydo_aidl::MethodInfo;

use crate::error::{Result, ServiceError};
use crate::host::CallResult;
use crate::value::{Bundle, Parcelable, Value};

// ---------------------------------------------------------------------------
// Intent facts
// ---------------------------------------------------------------------------

/// The field indices of the facts AMS reads out of an `android.content.Intent`.
///
/// Since W35 the `Intent` parcelable is the **real** wire shape
/// (`parcelable::read_intent`/`write_intent`, `Intent.writeToParcel` order), so
/// these are that codec's indices — not a reduced six-slot prefix:
/// `action, data, type, identifier, flags, package, component, sourceBounds,
/// categories, selector, clipData, contentUserHint, extras, originalIntent`.
/// A caller that reduces an Intent by hand must produce the same 14 fields
/// (`to_parcelable` does), or `startActivity` resolves the wrong slot.
pub const INTENT_FIELD_ACTION: usize = crate::parcelable::INTENT_ACTION;
/// `Intent.mData` (rendered as a string; a non-null Uri is refused by the codec).
pub const INTENT_FIELD_DATA: usize = crate::parcelable::INTENT_DATA;
/// `Intent.mType` (the MIME type).
pub const INTENT_FIELD_TYPE: usize = crate::parcelable::INTENT_TYPE;
/// `Intent.mIdentifier`.
pub const INTENT_FIELD_IDENTIFIER: usize = crate::parcelable::INTENT_IDENTIFIER;
/// `Intent.mFlags`.
pub const INTENT_FIELD_FLAGS: usize = crate::parcelable::INTENT_FLAGS;
/// `Intent.mPackage`.
pub const INTENT_FIELD_PACKAGE: usize = crate::parcelable::INTENT_PACKAGE;
/// `Intent.mComponent` (`android.content.ComponentName`, 2 String16 fields).
pub const INTENT_FIELD_COMPONENT: usize = crate::parcelable::INTENT_COMPONENT;
/// `Intent.mCategories` (a String list).
pub const INTENT_FIELD_CATEGORIES: usize = crate::parcelable::INTENT_CATEGORIES;
/// `Intent.mExtras` (`Bundle`).
pub const INTENT_FIELD_EXTRAS: usize = crate::parcelable::INTENT_EXTRAS;
/// `Intent.mSourceBounds` (a `Rect` parcelable, or null).
pub const INTENT_FIELD_SOURCE_BOUNDS: usize = crate::parcelable::INTENT_SOURCE_BOUNDS;
/// `Intent.mSelector` (a nested `Intent`, or null).
pub const INTENT_FIELD_SELECTOR: usize = crate::parcelable::INTENT_SELECTOR;
/// `Intent.mClipData` (a `ClipData` parcelable, or null).
pub const INTENT_FIELD_CLIP_DATA: usize = crate::parcelable::INTENT_CLIP_DATA;
/// `Intent.mContentUserHint`.
pub const INTENT_FIELD_CONTENT_USER_HINT: usize = crate::parcelable::INTENT_CONTENT_USER_HINT;

/// The typed intent facts the AMS state machine resolves against.
///
/// These are the fields of the real `android.content.Intent` the session acts
/// on: the resolver needs action/data/type/categories/component/package, and
/// `Intent.fillIn` (PIFILLIN) needs every field the merge copies — including
/// `type`, `identifier`, `flags`, `selector`, `sourceBounds` and `clipData`.
/// A field the codec cannot carry (a non-null `Uri` body) stays a structured
/// refusal in [`crate::parcelable::read_intent`], never a silent `None`.
#[derive(Debug, Clone, PartialEq)]
pub struct IntentFacts {
    /// `Intent.getAction()`.
    pub action: Option<String>,
    /// `Intent.getDataString()`.
    pub data: Option<String>,
    /// `Intent.getType()` (the MIME type). MPROC1: the capture target records
    /// it and the intent-filter match uses it; `None` for an intent without a
    /// type, which is not the same as the wildcard `*/*`.
    pub mime_type: Option<String>,
    /// `Intent.getIdentifier()`. PIFILLIN: `fillIn` copies it when the target
    /// has none (or the caller asked for `FILL_IN_IDENTIFIER`), so the field is
    /// carried, not dropped.
    pub identifier: Option<String>,
    /// `Intent.getFlags()`. MPROC1 records it on a capture; the launch path
    /// takes the flag word from the transaction's own argument (they are the
    /// same value the framework wrote).
    pub flags: i32,
    /// `Intent.getPackage()`.
    pub package: Option<String>,
    /// Explicit component `(package, class)`.
    pub component: Option<(String, String)>,
    /// `Intent.getSourceBounds()` — `(left, top, right, bottom)`.
    pub source_bounds: Option<[i32; 4]>,
    /// `Intent.getCategories()`.
    pub categories: Vec<String>,
    /// `Intent.getSelector()`.
    pub selector: Option<Box<IntentFacts>>,
    /// `Intent.getClipData()`: presence only (the codec carries the parcelable
    /// value but does not interpret it).
    pub clip_data: Option<Parcelable>,
    /// `Intent.getContentUserHint()` (`UserHandle.USER_CURRENT` =-2 when unset).
    pub content_user_hint: i32,
    /// `Intent.getExtras()`, by value.
    pub extras: BTreeMap<String, Extra>,
}

/// One intent extra value.
#[derive(Debug, Clone, PartialEq)]
pub enum Extra {
    /// `putExtra(String)`.
    String(String),
    /// `putExtra(int)`.
    Int(i32),
    /// `putExtra(String, short)`: a `VAL_SHORT` bundle value, which
    /// `Bundle.getShort` casts to `java.lang.Short` (`BluetoothDevice`'s
    /// `EXTRA_RSSI` is read with `getShortExtra`).
    Short(i16),
    /// `putExtra(boolean)`.
    Bool(bool),
    /// `putExtra(String[])` — the permission names of a
    /// `REQUEST_PERMISSIONS` intent (`EXTRA_REQUEST_PERMISSIONS_NAMES`).
    Strings(Vec<String>),
    /// `putExtra(int[])` — the grant results a permission dialog returns
    /// (`EXTRA_REQUEST_PERMISSIONS_RESULTS`, PARCEL_FIELD `VAL_INTARRAY`).
    Ints(Vec<i32>),
    /// `putExtra(String, byte[])` (a `VAL_BYTEARRAY` bundle value).
    Bytes(Vec<u8>),
    /// `putExtra(String, Serializable)` of an `Object[]` of `byte[]`: the shape
    /// `SMS_RECEIVED` uses for its `pdus` extra (`Parcel.VAL_OBJECTARRAY`).
    ByteArrays(Vec<Vec<u8>>),
    /// `putExtra(long)`.
    Long(i64),
    /// A nested `Bundle` extra (e.g. `:settings:show_fragment_args` passed on
    /// `ACTION_ACCESSIBILITY_SETTINGS` intents).
    Bundle(Bundle),
    /// A parcelable extra (a `BluetoothDevice` on `ACTION_FOUND`). The payload
    /// is written with its class name, exactly like `Intent.putExtra(Parcelable)`.
    Parcelable(crate::value::Parcelable),
    /// Any other value (a `Serializable`, a list, an array, a binder, a float, a
    /// null): carried as its `writeValue` payload and delivered unchanged.
    Dynamic(crate::value::DynamicValue),
    /// An extra that exists but has no value Raydo can deliver. Every delivery
    /// that would carry it is refused; it never becomes null.
    Present,
}

impl Default for IntentFacts {
    fn default() -> Self {
        // `Intent()` leaves `mContentUserHint` at `UserHandle.USER_CURRENT`
        // (`-2`), which `Intent.writeToParcel` writes and `fillIn` compares
        // against; a `0` here would claim a user hint the frame never had.
        Self {
            action: None,
            data: None,
            mime_type: None,
            identifier: None,
            flags: 0,
            package: None,
            component: None,
            source_bounds: None,
            categories: Vec::new(),
            selector: None,
            clip_data: None,
            content_user_hint: crate::fill_in::USER_CURRENT,
            extras: BTreeMap::new(),
        }
    }
}

impl IntentFacts {
    /// An explicit-component intent (`new Intent(context, Class)`).
    #[must_use]
    pub fn explicit(package: impl Into<String>, class: impl Into<String>) -> Self {
        Self {
            component: Some((package.into(), class.into())),
            ..Self::default()
        }
    }

    /// An implicit intent with an action.
    #[must_use]
    pub fn action(action: impl Into<String>) -> Self {
        Self {
            action: Some(action.into()),
            ..Self::default()
        }
    }

    /// Add a category.
    #[must_use]
    pub fn with_category(mut self, category: impl Into<String>) -> Self {
        self.categories.push(category.into());
        self
    }

    /// `Intent.isExcludingStopped`: true only when exclude is set without include.
    #[must_use]
    pub fn is_excluding_stopped(&self) -> bool {
        self.flags & (FLAG_EXCLUDE_STOPPED_PACKAGES | FLAG_INCLUDE_STOPPED_PACKAGES)
            == FLAG_EXCLUDE_STOPPED_PACKAGES
    }

    /// Add a string extra.
    #[must_use]
    pub fn with_string_extra(mut self, key: &str, value: impl Into<String>) -> Self {
        self.extras
            .insert(key.to_string(), Extra::String(value.into()));
        self
    }

    /// The `content://` URIs that an `Intent` with a grant flag passes on: its
    /// data, and the URIs and nested intents of its `ClipData`
    /// (`checkGrantUriPermissionFromIntentUnlocked`).
    #[must_use]
    pub fn grantable_uris(&self) -> Vec<String> {
        let mut uris: Vec<String> = self.data.iter().cloned().collect();
        let items = self
            .clip_data
            .as_ref()
            .and_then(|clip| clip.field(crate::parcelable::CLIP_ITEMS));
        if let Some(Value::List(Some(items))) = items {
            for item in items.iter().filter_map(Value::as_parcelable) {
                let part = |index| item.field(index).and_then(Value::as_parcelable);
                match part(crate::parcelable::CLIP_ITEM_URI)
                    .and_then(|uri| uri.field(1))
                    .and_then(Value::as_str)
                {
                    Some(uri) => uris.push(uri.to_string()),
                    None => {
                        if let Some(intent) = part(crate::parcelable::CLIP_ITEM_INTENT) {
                            uris.extend(Self::from_parcelable(intent).grantable_uris());
                        }
                    }
                }
            }
        }
        uris.retain(|uri| uri.starts_with("content://"));
        uris
    }

    /// Reduce the typed `android.content.Intent` parcelable produced by
    /// `ams_java`.
    #[must_use]
    pub fn from_parcelable(p: &Parcelable) -> Self {
        let Some(f) = p.fields() else {
            return Self::default();
        };
        let component = f
            .get(INTENT_FIELD_COMPONENT)
            .and_then(Value::as_parcelable)
            .and_then(|c| {
                let package = c.field(0).and_then(Value::as_str)?.to_string();
                let class = c.field(1).and_then(Value::as_str)?.to_string();
                Some((package, class))
            });
        let categories = f
            .get(INTENT_FIELD_CATEGORIES)
            .map(string_list)
            .unwrap_or_default();
        let extras = f
            .get(INTENT_FIELD_EXTRAS)
            .and_then(Value::as_bundle)
            .map(reduce_extras)
            .unwrap_or_default();
        let selector = f
            .get(INTENT_FIELD_SELECTOR)
            .and_then(Value::as_parcelable)
            .filter(|p| !matches!(p, Parcelable::Null))
            .map(|p| Box::new(Self::from_parcelable(p)));
        let clip_data = f
            .get(INTENT_FIELD_CLIP_DATA)
            .and_then(Value::as_parcelable)
            .filter(|p| !matches!(p, Parcelable::Null))
            .cloned();
        let source_bounds = f
            .get(INTENT_FIELD_SOURCE_BOUNDS)
            .and_then(Value::as_parcelable)
            .filter(|p| !matches!(p, Parcelable::Null))
            .and_then(|p| {
                let values = p.fields()?;
                if values.len() != 4 {
                    return None;
                }
                Some([
                    values[0].as_int()?,
                    values[1].as_int()?,
                    values[2].as_int()?,
                    values[3].as_int()?,
                ])
            });
        Self {
            action: f
                .get(INTENT_FIELD_ACTION)
                .and_then(Value::as_str)
                .map(str::to_string),
            data: f
                .get(INTENT_FIELD_DATA)
                .and_then(Value::as_str)
                .map(str::to_string),
            mime_type: f
                .get(INTENT_FIELD_TYPE)
                .and_then(Value::as_str)
                .map(str::to_string),
            identifier: f
                .get(INTENT_FIELD_IDENTIFIER)
                .and_then(Value::as_str)
                .map(str::to_string),
            flags: f
                .get(INTENT_FIELD_FLAGS)
                .and_then(Value::as_int)
                .unwrap_or(0),
            package: f
                .get(INTENT_FIELD_PACKAGE)
                .and_then(Value::as_str)
                .map(str::to_string),
            component,
            source_bounds,
            categories,
            selector,
            clip_data,
            content_user_hint: f
                .get(INTENT_FIELD_CONTENT_USER_HINT)
                .and_then(Value::as_int)
                .unwrap_or(crate::fill_in::USER_CURRENT),
            extras,
        }
    }

    /// Encode the typed facts as the real `android.content.Intent` parcelable
    /// (all [`crate::parcelable::INTENT_FIELDS`] fields, in wire order), which is
    /// what [`from_parcelable`](Self::from_parcelable) reads and what
    /// `parcelable::write_intent` can serialise. Used by tests and by `ams_java`
    /// when it hands facts across.
    #[must_use]
    pub fn to_parcelable(&self) -> Parcelable {
        let component = self.component.as_ref().map(|(package, class)| {
            Parcelable::ordered(
                "android.content.ComponentName",
                vec![
                    Value::Str(Some(package.clone())),
                    Value::Str(Some(class.clone())),
                ],
            )
        });
        let source_bounds = self.source_bounds.map(|[left, top, right, bottom]| {
            Parcelable::ordered(
                "android.graphics.Rect",
                vec![
                    Value::Int(left),
                    Value::Int(top),
                    Value::Int(right),
                    Value::Int(bottom),
                ],
            )
        });
        // `Intent.writeToParcel` writes `mCategories.size()`, so an empty set and
        // a null set are the same bytes — but `fillIn` distinguishes them
        // (`other.mCategories != null`), and `Intent.readFromParcel` answers
        // null for count 0. Writing the empty list as null keeps the round trip
        // faithful to the wire.
        let categories = if self.categories.is_empty() {
            Value::StringList(None)
        } else {
            Value::StringList(Some(self.categories.iter().cloned().map(Some).collect()))
        };
        Parcelable::ordered(
            crate::parcelable::INTENT_CLASS,
            vec![
                Value::Str(self.action.clone()),
                Value::Str(self.data.clone()),
                Value::Str(self.mime_type.clone()),  // type
                Value::Str(self.identifier.clone()), // identifier
                Value::Int(self.flags),              // flags
                Value::Str(self.package.clone()),
                Value::Parcelable(component.unwrap_or(Parcelable::Null)),
                Value::Parcelable(source_bounds.unwrap_or(Parcelable::Null)),
                categories,
                Value::Parcelable(
                    self.selector
                        .as_deref()
                        .map(Self::to_parcelable)
                        .unwrap_or(Parcelable::Null),
                ),
                Value::Parcelable(self.clip_data.clone().unwrap_or(Parcelable::Null)),
                Value::Int(self.content_user_hint),
                // An Intent with no extras has a **null** `mExtras` (AOSP only
                // creates the Bundle on the first `putExtra`), and `fillIn`
                // distinguishes null from present for its `contentUserHint`
                // side effect. Writing the empty map as an empty bundle would
                // claim a bundle the original never had.
                Value::Bundle(if self.extras.is_empty() {
                    None
                } else {
                    Some(encode_extras(&self.extras))
                }),
                Value::Parcelable(Parcelable::Null), // originalIntent
            ],
        )
    }

    /// `Intent.fillIn(other, flags)` (AOSP `Intent.java:11530`), over the facts.
    ///
    /// The rules live in [`crate::fill_in::fill_in_value`], the one implementation
    /// of the AOSP method: this converts the facts to the real Intent value, runs
    /// it, and reduces the answer back, so the reduced path cannot drift from the
    /// byte-verified one. Returns the `FILL_IN_*` change mask AOSP returns.
    pub fn fill_in(&mut self, other: &Self, flags: i32) -> i32 {
        let mut target = self.to_parcelable();
        let changes =
            crate::fill_in::fill_in_value(&mut target, &other.to_parcelable(), flags).unwrap_or(0);
        *self = Self::from_parcelable(&target);
        changes
    }
}

fn string_list(value: &Value) -> Vec<String> {
    match value {
        Value::StringArray(Some(items)) | Value::StringList(Some(items)) => {
            items.iter().flatten().cloned().collect()
        }
        Value::List(Some(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

fn cond_string_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Cond {
            present: true,
            values,
        }) => values.first().map_or_else(Vec::new, string_list),
        _ => Vec::new(),
    }
}

fn cond_parcel_list(value: Option<&Value>) -> Vec<&Value> {
    match value {
        Some(Value::Cond {
            present: true,
            values,
        }) => match values.first() {
            Some(Value::List(Some(items))) => items.iter().collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn parse_data_patterns(value: Option<&Value>) -> Vec<DataPattern> {
    cond_parcel_list(value)
        .into_iter()
        .map(|item| {
            let p = item.as_parcelable();
            DataPattern {
                pattern: p
                    .and_then(|p| p.field(0))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                kind: p
                    .and_then(|p| p.field(1))
                    .and_then(Value::as_int)
                    .unwrap_or(0),
            }
        })
        .collect()
}

fn parse_data_authorities(value: Option<&Value>) -> Vec<DataAuthority> {
    cond_parcel_list(value)
        .into_iter()
        .map(|item| {
            let p = item.as_parcelable();
            DataAuthority {
                host: p
                    .and_then(|p| p.field(0))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                wild: p
                    .and_then(|p| p.field(2))
                    .and_then(Value::as_int)
                    .unwrap_or(0)
                    != 0,
                port: p
                    .and_then(|p| p.field(3))
                    .and_then(Value::as_int)
                    .unwrap_or(0),
            }
        })
        .collect()
}

#[must_use]
pub fn receiver_filter_from_parcelable(filter: Option<&Parcelable>) -> ReceiverFilter {
    let Some(filter) = filter else {
        return ReceiverFilter::default();
    };
    let mut data_types = cond_string_list(filter.field(3));
    for data_type in cond_string_list(filter.field(4)) {
        if !data_types.contains(&data_type) {
            data_types.push(data_type);
        }
    }
    ReceiverFilter {
        actions: filter.field(0).map(string_list).unwrap_or_default(),
        categories: cond_string_list(filter.field(1)),
        schemes: cond_string_list(filter.field(2)),
        data_types,
        scheme_specific_parts: parse_data_patterns(filter.field(6)),
        authorities: parse_data_authorities(filter.field(7)),
        paths: parse_data_patterns(filter.field(8)),
        priority: filter.field(9).and_then(Value::as_int).unwrap_or(0),
    }
}

fn categories_equal(a: &[String], b: &[String]) -> bool {
    let set_a: BTreeSet<&str> = a.iter().map(String::as_str).collect();
    let set_b: BTreeSet<&str> = b.iter().map(String::as_str).collect();
    set_a == set_b
}

pub(crate) fn intent_filter_equals(a: &IntentFacts, b: &IntentFacts) -> bool {
    a.action == b.action
        && a.data == b.data
        && a.mime_type == b.mime_type
        && a.identifier == b.identifier
        && a.package == b.package
        && a.component == b.component
        && categories_equal(&a.categories, &b.categories)
}

pub(crate) fn reduce_extras(bundle: &Bundle) -> BTreeMap<String, Extra> {
    bundle
        .entries
        .iter()
        .map(|(key, value)| (key.clone(), reduce_extra(value)))
        .collect()
}

/// One decoded `Bundle` value as an [`Extra`].
fn reduce_extra(value: &Value) -> Extra {
    match value {
        Value::Str(Some(s)) | Value::Str8(Some(s)) => Extra::String(s.clone()),
        Value::StringArray(Some(items)) if items.iter().all(Option::is_some) => {
            Extra::Strings(items.iter().flatten().cloned().collect())
        }
        Value::IntArray(Some(items)) => Extra::Ints(items.clone()),
        Value::Int(i) => Extra::Int(*i),
        Value::Long(l) => Extra::Long(*l),
        Value::Short(s) => Extra::Short(*s),
        Value::Bool(b) => Extra::Bool(*b),
        Value::ByteArray(Some(bytes)) => Extra::Bytes(bytes.clone()),
        Value::Bundle(Some(nested)) => Extra::Bundle(nested.clone()),
        Value::Parcelable(parcelable) => Extra::Parcelable(parcelable.clone()),
        Value::ObjectArray(Some(items))
            if items
                .iter()
                .all(|item| matches!(item, Value::ByteArray(Some(_)))) =>
        {
            Extra::ByteArrays(
                items
                    .iter()
                    .filter_map(|item| match item {
                        Value::ByteArray(Some(bytes)) => Some(bytes.clone()),
                        _ => None,
                    })
                    .collect(),
            )
        }
        Value::Skipped => Extra::Present,
        other => crate::parcelable::encodable_dynamic(other)
            .map_or(Extra::Present, Extra::Dynamic),
    }
}

pub(crate) fn encode_extras(extras: &BTreeMap<String, Extra>) -> Bundle {
    let mut bundle = Bundle::new();
    for (key, value) in extras {
        match value {
            Extra::String(s) => bundle.put(key, Value::Str(Some(s.clone()))),
            Extra::Int(i) => bundle.put(key, Value::Int(*i)),
            Extra::Long(l) => bundle.put(key, Value::Long(*l)),
            Extra::Short(s) => bundle.put(key, Value::Short(*s)),
            Extra::Bool(b) => bundle.put(key, Value::Bool(*b)),
            Extra::Strings(items) => bundle.put(
                key,
                Value::StringArray(Some(items.iter().cloned().map(Some).collect())),
            ),
            Extra::Ints(items) => bundle.put(key, Value::IntArray(Some(items.clone()))),
            Extra::Bytes(bytes) => bundle.put(key, Value::ByteArray(Some(bytes.clone()))),
            Extra::Bundle(nested) => bundle.put(key, Value::Bundle(Some(nested.clone()))),
            Extra::Parcelable(parcelable) => bundle.put(key, Value::Parcelable(parcelable.clone())),
            Extra::ByteArrays(pdus) => bundle.put(
                key,
                Value::ObjectArray(Some(
                    pdus.iter()
                        .map(|pdu| Value::ByteArray(Some(pdu.clone())))
                        .collect(),
                )),
            ),
            Extra::Dynamic(value) => bundle.put(key, Value::Dynamic(value.clone())),
            Extra::Present => bundle.put(
                key,
                Value::Dynamic(crate::value::DynamicValue::Skipped {
                    tag: crate::parcelable::val::NULL,
                }),
            ),
        }
    }
    bundle
}

// ---------------------------------------------------------------------------
// Manifest database and intent resolution
// ---------------------------------------------------------------------------

/// A reduced `<intent-filter>`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// `<action android:name>`.
    pub actions: Vec<String>,
    /// `<category android:name>`.
    pub categories: Vec<String>,
    /// `<data android:scheme>`.
    pub schemes: Vec<String>,
    /// `<data android:host>` + optional `<data android:port>`.
    pub authorities: Vec<DataAuthority>,
    /// `<data android:path>` / `pathPrefix` / `pathPattern`.
    pub paths: Vec<DataPattern>,
    /// `<data android:mimeType>`.
    pub mime_types: Vec<String>,
    /// `<intent-filter android:priority>`, the AOSP resolution priority.
    pub priority: i32,
}

impl Filter {
    fn from_apk(filter: &raydo_apk::manifest::IntentFilter) -> Self {
        let mut schemes = Vec::new();
        let mut mime_types = Vec::new();
        let mut authorities = Vec::new();
        let mut paths = Vec::new();
        for data in &filter.data {
            if let Some(scheme) = &data.scheme {
                schemes.push(scheme.clone());
            }
            if let Some(mime_type) = &data.mime_type {
                mime_types.push(mime_type.clone());
            }
            if let Some(host) = data.host.as_deref().filter(|h| !h.is_empty()) {
                let port = data
                    .port
                    .as_deref()
                    .and_then(|p| p.trim().parse::<i32>().ok())
                    .unwrap_or(-1);
                authorities.push(DataAuthority {
                    wild: host.starts_with('*'),
                    host: Some(host.to_string()),
                    port,
                });
            }
            if let Some(path) = data.path.as_deref() {
                paths.push(DataPattern {
                    pattern: Some(path.to_string()),
                    kind: 0,
                });
            }
            if let Some(path_prefix) = data.path_prefix.as_deref() {
                paths.push(DataPattern {
                    pattern: Some(path_prefix.to_string()),
                    kind: 1,
                });
            }
            if let Some(path_pattern) = data.path_pattern.as_deref() {
                paths.push(DataPattern {
                    pattern: Some(path_pattern.to_string()),
                    kind: 2,
                });
            }
            if let Some(suffix) = data.path_suffix.as_deref() {
                paths.push(DataPattern {
                    pattern: Some(suffix.to_string()),
                    kind: 4,
                });
            }
            if let Some(pat) = data.path_advanced_pattern.as_deref() {
                paths.push(DataPattern {
                    pattern: Some(pat.to_string()),
                    kind: 3,
                });
            }
        }
        Self {
            actions: filter.actions.clone(),
            categories: filter.categories.clone(),
            schemes,
            mime_types,
            authorities,
            paths,
            priority: filter.priority,
        }
    }

    /// Receiver matching: unlike activities, an implicit broadcast does not
    /// require `CATEGORY_DEFAULT`.
    #[must_use]
    pub fn matches_receiver(&self, intent: &IntentFacts) -> bool {
        if let Some(action) = &intent.action {
            if !self.actions.iter().any(|a| a == action) {
                return false;
            }
        }
        if !intent
            .categories
            .iter()
            .all(|c| self.categories.iter().any(|f| f == c))
        {
            return false;
        }
        self.matches_data(intent)
    }

    /// Android's matching rule (`IntentFilter.match`): every intent action,
    /// category, and data constraint (`scheme`, `host`, `port`, `path`,
    /// `pathPrefix`, `pathPattern`, `mimeType`) must match. An intent with no
    /// categories only matches a filter that declares `CATEGORY_DEFAULT`.
    #[must_use]
    pub fn matches(&self, intent: &IntentFacts) -> bool {
        if let Some(action) = &intent.action {
            if !self.actions.iter().any(|a| a == action) {
                return false;
            }
        }
        let categories = if intent.categories.is_empty() {
            vec!["android.intent.category.DEFAULT".to_string()]
        } else {
            intent.categories.clone()
        };
        if !categories
            .iter()
            .all(|c| self.categories.iter().any(|f| f == c))
        {
            return false;
        }
        self.matches_data(intent)
    }

    /// AOSP `IntentFilter.matchData` semantics for scheme, authority
    /// (host + optional port), path (`path` / `pathPrefix` / `pathPattern`),
    /// and MIME type.
    fn matches_data(&self, intent: &IntentFacts) -> bool {
        let parsed = intent.data.as_deref().and_then(parse_intent_data);
        let type_ = intent.mime_type.as_deref();
        if self.schemes.is_empty() && self.mime_types.is_empty() {
            return type_.is_none() && intent.data.is_none();
        }
        if !self.schemes.is_empty() {
            let Some(data) = parsed.as_ref() else {
                return false;
            };
            if !self
                .schemes
                .iter()
                .any(|s| s.eq_ignore_ascii_case(data.scheme))
            {
                return false;
            }
            if !self.authorities.is_empty() {
                let Some(host) = data.host.as_deref() else {
                    return false;
                };
                if !self
                    .authorities
                    .iter()
                    .any(|a| a.matches(host, data.port))
                {
                    return false;
                }
                // AOSP reads `mDataPaths` only after an authority matched: a
                // filter without a host ignores its paths.
                if !self.paths.is_empty() {
                    // `Uri.getPath()` is empty string for `https://host` (no
                    // slash) and `Some("/...")` when a path is present.
                    let path = data.path.as_deref().unwrap_or("");
                    if !self.paths.iter().any(|p| p.matches(path)) {
                        return false;
                    }
                }
            }
        } else if let Some(data) = parsed.as_ref() {
            // AOSP `IntentFilter.matchData`: when a filter specifies MIME types
            // without schemes, only `""`, `"content"`, or `"file"` URIs match.
            if !data.scheme.is_empty()
                && !data.scheme.eq_ignore_ascii_case("content")
                && !data.scheme.eq_ignore_ascii_case("file")
            {
                return false;
            }
        } else if intent.data.is_some() {
            return false;
        }
        if self.mime_types.is_empty() {
            return type_.is_none();
        }
        type_.is_some_and(|t| self.mime_types.iter().any(|d| mime_matches(d, t)))
    }

    /// `IntentFilter.handleAllWebDataURI()`: a filter that claims every
    /// HTTP(S) data URI is a browser filter.
    fn handles_all_web_data_uri(&self) -> bool {
        self.categories
            .iter()
            .any(|c| c == "android.intent.category.APP_BROWSER")
            || (self.actions.iter().any(|a| a == "android.intent.action.VIEW")
                && self
                    .categories
                    .iter()
                    .any(|c| c == "android.intent.category.BROWSABLE")
                && self
                    .schemes
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
                && self.authorities.is_empty())
    }

    /// Specificity score used to rank competing `<intent-filter>` matches for a
    /// deep link (higher = more specific: literal path > prefix > glob > host >
    /// wildcard host > port > scheme > MIME type). Only the authority and path
    /// alternatives that match `intent` count.
    #[must_use]
    pub fn specificity(&self, intent: &IntentFacts) -> u32 {
        let data = intent.data.as_deref().and_then(parse_intent_data);
        let host = data.as_ref().and_then(|d| d.host.as_deref());
        let port = data.as_ref().map_or(-1, |d| d.port);
        let path = data
            .as_ref()
            .and_then(|d| d.path.as_deref())
            .unwrap_or("");
        let scheme_bit = u32::from(!self.schemes.is_empty());
        let mime_bit = u32::from(!self.mime_types.is_empty());
        let auth_rank = self
            .authorities
            .iter()
            .filter(|a| !self.schemes.is_empty() && host.is_some_and(|h| a.matches(h, port)))
            .map(|a| {
                let base = if a.wild { 1u32 } else { 3u32 };
                base + u32::from(a.port != -1)
            })
            .max()
            .unwrap_or(0);
        let path_rank = self
            .paths
            .iter()
            .filter(|p| auth_rank > 0 && p.matches(path))
            .map(|p| match p.kind {
                0 => 4u32,
                1 => 3,
                2 | 4 => 2,
                _ => 1,
            })
            .max()
            .unwrap_or(0);
        (path_rank << 5) | (auth_rank << 2) | (scheme_bit << 1) | mime_bit
    }
}

/// How [`AmsState::open_url`] delivered a deep-link intent to the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenUrlDelivery {
    /// Delivered to an existing activity instance via `onNewIntent`
    /// (`NewIntentItem`).
    NewIntent,
    /// Queued a fresh `LaunchActivityItem` (`LaunchOrigin::Host`).
    Launch,
}

impl OpenUrlDelivery {
    /// Wire spelling for JSON replies.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NewIntent => "on_new_intent",
            Self::Launch => "launch",
        }
    }
}

/// Structured outcome of [`AmsState::open_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenUrlOutcome {
    /// Whether the intent went to `onNewIntent` or started a fresh Activity.
    pub delivery: OpenUrlDelivery,
    /// Resolved target package.
    pub package: String,
    /// Resolved target Activity class.
    pub class: String,
    /// Activity token (existing token for `NewIntent`, placeholder for `Launch`).
    pub token: u64,
    /// Task id owning the activity.
    pub task_id: i32,
    /// Normalized URI string delivered to the app.
    pub url: String,
}

impl OpenUrlOutcome {
    /// Wire JSON representation for `raydo_service_ctl` / `raydo view`.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "ok": true,
            "delivery": self.delivery.as_str(),
            "package": self.package,
            "class": self.class,
            "component": format!("{}/{}", self.package, self.class),
            "task_id": self.task_id,
            "url": self.url,
        })
    }
}

/// Why `am start` cannot start an activity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellStartError {
    /// The named component is not declared, or it is disabled
    /// (`START_CLASS_NOT_FOUND`).
    NoSuchClass { package: String, class: String },
    /// No exported activity matches the implicit intent
    /// (`START_INTENT_NOT_RESOLVED`).
    Unresolved,
    /// The activity is not exported and the shell uid does not own it.
    NotExported { package: String, class: String },
    /// The activity asks its callers for an app permission the shell never holds.
    NeedsPermission {
        package: String,
        class: String,
        permission: String,
    },
}

/// What a shell start did, as `ActivityManager.START_*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellStartOutcome {
    pub package: String,
    pub class: String,
    /// [`START_SUCCESS`], [`START_TASK_TO_FRONT`] or [`START_DELIVERED_TO_TOP`].
    pub start_result: i32,
    /// The activity token that receives the start.
    pub token: u64,
}

/// A declared activity/service/receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredComponent {
    /// Owning package.
    pub package: String,
    /// Fully-qualified class name.
    pub class: String,
    /// `android:exported`.
    pub exported: bool,
    /// Effective `android:permission` (application permission inherited).
    pub permission: Option<String>,
    /// `android:launchMode` (`standard`=0, `singleTop`=1, ...).
    pub launch_mode: i32,
    /// Intent filters.
    pub filters: Vec<Filter>,
}

impl DeclaredComponent {
    /// Build a declared component from an `raydo-apk` manifest component.
    fn from_apk(package: &str, c: &raydo_apk::manifest::Component) -> Self {
        Self {
            package: package.to_string(),
            class: raydo_apk::manifest::fq_name(package, &c.name),
            // `PackageParser`: an omitted `android:exported` is true exactly
            // when the component declares an intent filter.
            exported: c.exported.unwrap_or(!c.intent_filters.is_empty()),
            permission: c.permission.clone(),
            launch_mode: launch_mode_code(c.launch_mode.as_deref()),
            filters: c.intent_filters.iter().map(Filter::from_apk).collect(),
        }
    }
}

/// A declared content provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredProvider {
    /// Owning package.
    pub package: String,
    /// Fully-qualified class name.
    pub class: String,
    /// `android:authorities` (one entry per declared authority).
    pub authority: String,
    /// `android:exported`.
    pub exported: bool,
    /// Resolved `android:process` (package-relative names expanded).
    pub process_name: String,
    /// Effective read permission (`android:permission`).
    pub read_permission: String,
    /// Effective write permission (`android:permission`).
    pub write_permission: String,
    /// `android:grantUriPermissions`.
    pub grant_uri_permissions: bool,
    /// `android:initOrder`.
    pub init_order: i32,
}

impl DeclaredProvider {
    fn from_apk(package: &str, c: &raydo_apk::manifest::Component) -> Vec<Self> {
        let class = raydo_apk::manifest::fq_name(package, &c.name);
        let process_name = match c.process.as_deref() {
            Some(process) if process.starts_with(':') => format!("{package}{process}"),
            Some(process) => process.to_string(),
            None => package.to_string(),
        };
        let read_permission = c
            .read_permission
            .clone()
            .or_else(|| c.permission.clone())
            .unwrap_or_default();
        let write_permission = c
            .write_permission
            .clone()
            .or_else(|| c.permission.clone())
            .unwrap_or_default();
        let authorities = if c.authorities.is_empty() {
            vec![c.name.clone()]
        } else {
            c.authorities.clone()
        };
        authorities
            .into_iter()
            .map(|authority| Self {
                package: package.to_string(),
                class: class.clone(),
                authority,
                exported: c.exported.unwrap_or(false),
                process_name: process_name.clone(),
                read_permission: read_permission.clone(),
                write_permission: write_permission.clone(),
                grant_uri_permissions: c.grant_uri_permissions.unwrap_or(false),
                init_order: c.init_order.unwrap_or(0),
            })
            .collect()
    }
}

/// One installed package's reduced manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageRecord {
    /// Package name.
    pub package: String,
    /// uid.
    pub uid: i32,
    /// Manifest `targetSdkVersion`, when known.
    pub target_sdk: Option<u32>,
    /// Declared activities.
    pub activities: Vec<DeclaredComponent>,
    /// Declared services.
    pub services: Vec<DeclaredComponent>,
    /// Declared receivers.
    pub receivers: Vec<DeclaredComponent>,
    /// Declared providers.
    pub providers: Vec<DeclaredProvider>,
    /// Classes of the activities, aliases, services and receivers with
    /// `android:enabled="false"`. The package manager's queries apply it
    /// together with `setComponentEnabledSetting`
    /// ([`crate::pms::PmsState::is_component_enabled`]).
    pub disabled: std::collections::BTreeSet<String>,
    /// Component class name -> declaring split name for split-APK components.
    pub component_splits: std::collections::BTreeMap<String, String>,
    pub component_attribution_tags: std::collections::BTreeMap<String, Vec<String>>,
}

impl PackageRecord {
    /// Build from an `raydo-apk` manifest.
    #[must_use]
    pub fn from_manifest(manifest: &raydo_apk::manifest::Manifest, uid: i32) -> Self {
        let mut component_splits = std::collections::BTreeMap::new();
        let mut component_attribution_tags = std::collections::BTreeMap::new();
        for c in manifest
            .activities
            .iter()
            .chain(&manifest.services)
            .chain(&manifest.receivers)
            .chain(&manifest.providers)
        {
            let fq = raydo_apk::manifest::fq_name(&manifest.package, &c.name);
            if let Some(split_name) = &c.split_name {
                component_splits.insert(fq.clone(), split_name.clone());
            }
            if let Some(tags) = &c.attribution_tags {
                component_attribution_tags.insert(fq, tags.clone());
            }
        }
        Self {
            package: manifest.package.clone(),
            uid,
            target_sdk: manifest.target_sdk,
            activities: manifest
                .activities
                .iter()
                .map(|c| DeclaredComponent::from_apk(&manifest.package, c))
                .collect(),
            services: manifest
                .services
                .iter()
                .map(|c| DeclaredComponent::from_apk(&manifest.package, c))
                .collect(),
            receivers: manifest
                .receivers
                .iter()
                .map(|c| DeclaredComponent::from_apk(&manifest.package, c))
                .collect(),
            providers: manifest
                .providers
                .iter()
                .flat_map(|c| DeclaredProvider::from_apk(&manifest.package, c))
                .collect(),
            disabled: manifest
                .activities
                .iter()
                .chain(&manifest.services)
                .chain(&manifest.receivers)
                .filter(|c| c.enabled == Some(false))
                .map(|c| raydo_apk::manifest::fq_name(&manifest.package, &c.name))
                .collect(),
            component_splits,
            component_attribution_tags,
        }
    }

    /// Merge components declared in a split APK manifest into this package record.
    pub fn merge_split_manifest(&mut self, manifest: &raydo_apk::manifest::Manifest) {
        for c in &manifest.activities {
            let dc = DeclaredComponent::from_apk(&self.package, c);
            if let Some(split_name) = c.split_name.as_ref().or(manifest.split.as_ref()) {
                self.component_splits.insert(dc.class.clone(), split_name.clone());
            }
            if c.enabled == Some(false) {
                self.disabled.insert(dc.class.clone());
            }
            if !self.activities.iter().any(|existing| existing.class == dc.class) {
                self.activities.push(dc);
            }
        }
        for c in &manifest.services {
            let dc = DeclaredComponent::from_apk(&self.package, c);
            if let Some(split_name) = c.split_name.as_ref().or(manifest.split.as_ref()) {
                self.component_splits.insert(dc.class.clone(), split_name.clone());
            }
            if c.enabled == Some(false) {
                self.disabled.insert(dc.class.clone());
            }
            if !self.services.iter().any(|existing| existing.class == dc.class) {
                self.services.push(dc);
            }
        }
        for c in &manifest.receivers {
            let dc = DeclaredComponent::from_apk(&self.package, c);
            if let Some(split_name) = c.split_name.as_ref().or(manifest.split.as_ref()) {
                self.component_splits.insert(dc.class.clone(), split_name.clone());
            }
            if let Some(tags) = &c.attribution_tags {
                self.component_attribution_tags.insert(dc.class.clone(), tags.clone());
            }
            if c.enabled == Some(false) {
                self.disabled.insert(dc.class.clone());
            }
            if !self.receivers.iter().any(|existing| existing.class == dc.class) {
                self.receivers.push(dc);
            }
        }
        for c in &manifest.providers {
            let class = raydo_apk::manifest::fq_name(&self.package, &c.name);
            if let Some(split_name) = c.split_name.as_ref().or(manifest.split.as_ref()) {
                self.component_splits.insert(class.clone(), split_name.clone());
            }
            for dp in DeclaredProvider::from_apk(&self.package, c) {
                if !self.providers.iter().any(|existing| existing.class == dp.class && existing.authority == dp.authority) {
                    self.providers.push(dp);
                }
            }
        }
    }
}

fn manifest_string_attr(
    node: &raydo_apk::XmlNode,
    name: &str,
    resources: Option<&raydo_apk::arsc::ResourceTable>,
) -> Option<String> {
    match &node.attribute(name)?.value {
        raydo_apk::TypedValue::String(value) => Some(value.clone()),
        raydo_apk::TypedValue::Reference(id) => resources?.resolve_string(*id),
        raydo_apk::TypedValue::IntDec(value) => Some(value.to_string()),
        raydo_apk::TypedValue::IntHex(value) => Some(format!("{value:#x}")),
        _ => None,
    }
}

fn manifest_screen_orientation_name(name: &str) -> Option<i32> {
    let normalized = name.trim().to_ascii_lowercase();
    let value = match normalized.as_str() {
        "unspecified" => crate::atms::SCREEN_ORIENTATION_UNSPECIFIED,
        "landscape" => crate::atms::SCREEN_ORIENTATION_LANDSCAPE,
        "portrait" => crate::atms::SCREEN_ORIENTATION_PORTRAIT,
        "user" => crate::atms::SCREEN_ORIENTATION_USER,
        "behind" => crate::atms::SCREEN_ORIENTATION_BEHIND,
        "sensor" => crate::atms::SCREEN_ORIENTATION_SENSOR,
        "nosensor" => crate::atms::SCREEN_ORIENTATION_NOSENSOR,
        "sensorlandscape" => crate::atms::SCREEN_ORIENTATION_SENSOR_LANDSCAPE,
        "sensorportrait" => crate::atms::SCREEN_ORIENTATION_SENSOR_PORTRAIT,
        "reverselandscape" => crate::atms::SCREEN_ORIENTATION_REVERSE_LANDSCAPE,
        "reverseportrait" => crate::atms::SCREEN_ORIENTATION_REVERSE_PORTRAIT,
        "fullsensor" => crate::atms::SCREEN_ORIENTATION_FULL_SENSOR,
        "userlandscape" => crate::atms::SCREEN_ORIENTATION_USER_LANDSCAPE,
        "userportrait" => crate::atms::SCREEN_ORIENTATION_USER_PORTRAIT,
        "fulluser" => crate::atms::SCREEN_ORIENTATION_FULL_USER,
        "locked" => crate::atms::SCREEN_ORIENTATION_LOCKED,
        _ => normalized.parse::<i32>().ok()?,
    };
    crate::atms::is_valid_requested_orientation(value).then_some(value)
}

fn manifest_screen_orientation_from_resource(
    resources: Option<&raydo_apk::arsc::ResourceTable>,
    id: u32,
) -> Option<i32> {
    match resources?.resolve_value(id)? {
        raydo_apk::ResValue::IntDec(value) => Some(*value),
        raydo_apk::ResValue::IntHex(value) => Some(*value as i32),
        raydo_apk::ResValue::String(value) => manifest_screen_orientation_name(value),
        _ => None,
    }
}

fn manifest_screen_orientation(
    node: &raydo_apk::XmlNode,
    resources: Option<&raydo_apk::arsc::ResourceTable>,
) -> Option<i32> {
    let value = match &node.attribute("screenOrientation")?.value {
        raydo_apk::TypedValue::IntDec(value) => *value,
        raydo_apk::TypedValue::IntHex(value) => *value as i32,
        raydo_apk::TypedValue::String(value) => manifest_screen_orientation_name(value)?,
        raydo_apk::TypedValue::Reference(id) => {
            manifest_screen_orientation_from_resource(resources, *id)?
        }
        _ => return None,
    };
    crate::atms::is_valid_requested_orientation(value).then_some(value)
}

/// The installed-package manifest table.
#[derive(Debug, Clone, Default)]
pub struct ManifestDb {
    /// Installed packages.
    pub packages: Vec<PackageRecord>,
    pub non_resizeable_activities: std::collections::BTreeSet<(String, String)>,
    /// Activities whose manifest sets `android:supportsPictureInPicture="true"`.
    pub picture_in_picture_activities: std::collections::BTreeSet<(String, String)>,
    pub activity_aliases: std::collections::BTreeMap<(String, String), String>,
    /// Declared `android:screenOrientation` per `(package, activity class)`.
    pub activity_orientations: std::collections::BTreeMap<(String, String), i32>,
    /// Effective `android:taskAffinity` per `(package, activity class)`, only
    /// where it differs from the default (the package name). An empty string is
    /// AOSP's "no affinity".
    pub activity_affinities: std::collections::BTreeMap<(String, String), String>,
    /// Activities declared `android:noHistory="true"`.
    pub activity_no_history: std::collections::BTreeSet<(String, String)>,
    /// Activities declared `android:excludeFromRecents="true"`.
    pub activity_exclude_from_recents: std::collections::BTreeSet<(String, String)>,
    /// Declared `android:documentLaunchMode` (`DOCUMENT_LAUNCH_*`).
    pub activity_document_launch_modes: std::collections::BTreeMap<(String, String), i32>,
    /// Declared `android:lockTaskMode` (`LOCK_TASK_LAUNCH_MODE_*`).
    pub activity_lock_task_modes: std::collections::BTreeMap<(String, String), i32>,
    /// Declared `android:maxRecents`.
    pub activity_max_recents: std::collections::BTreeMap<(String, String), i32>,
    /// Activities declared `android:autoRemoveFromRecents="true"`.
    pub activity_auto_remove_from_recents: std::collections::BTreeSet<(String, String)>,
    /// Packages installed from a synthetic host manifest (not an APK).
    pub synthetic_packages: std::collections::BTreeSet<String>,
    pub service_processes: std::collections::BTreeMap<(String, String), (String, bool)>,
}

/// A named isolated instance is kept as `Class:instance`, like AOSP's
/// `ServiceRecord.instanceName`.
#[must_use]
pub fn declared_service_class(class: &str) -> &str {
    class.split_once(':').map_or(class, |(class, _)| class)
}

pub(crate) fn service_instance_arg<'a>(method: &str, arg: Option<&'a Value>) -> Option<&'a str> {
    arg.filter(|_| method == "bindServiceInstance")
        .and_then(Value::as_str)
}

impl ManifestDb {
    /// An empty database.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Load a package from an APK path, reading the shared open a launch holds.
    pub fn add_apk(&mut self, path: impl AsRef<std::path::Path>, uid: i32) -> Result<()> {
        let path = path.as_ref();
        let apk = crate::apk_facts::open_shared(path)
            .map_err(|e| ServiceError::Internal(format!("open {}: {e}", path.display())))?;
        let manifest = apk
            .manifest()
            .map_err(|e| ServiceError::Internal(format!("manifest {}: {e}", path.display())))?;
        let dom = apk
            .manifest_dom()
            .map_err(|e| ServiceError::Internal(format!("manifest dom {}: {e}", path.display())))?;
        let resources = apk.resources().ok().flatten();
        self.add_manifest_dom(&manifest, &dom, resources.as_ref(), uid);
        Ok(())
    }

    /// Load a package from a base APK and zero or more split APKs.
    pub fn add_package_apks(
        &mut self,
        base: impl AsRef<std::path::Path>,
        splits: &[std::path::PathBuf],
        uid: i32,
    ) -> Result<()> {
        self.add_apk(base, uid)?;
        for split_path in splits {
            let apk = crate::apk_facts::open_shared(split_path)
                .map_err(|e| ServiceError::Internal(format!("open {}: {e}", split_path.display())))?;
            let manifest = apk
                .manifest()
                .map_err(|e| ServiceError::Internal(format!("manifest {}: {e}", split_path.display())))?;
            let dom = apk
                .manifest_dom()
                .map_err(|e| ServiceError::Internal(format!("manifest dom {}: {e}", split_path.display())))?;
            let resources = apk.resources().ok().flatten();
            self.merge_split_manifest_dom(&manifest, &dom, resources.as_ref());
        }
        Ok(())
    }

    /// Merge a split APK manifest and its DOM activity attributes into an existing package.
    pub fn merge_split_manifest_dom(
        &mut self,
        manifest: &raydo_apk::manifest::Manifest,
        dom: &raydo_apk::XmlDocument,
        resources: Option<&raydo_apk::arsc::ResourceTable>,
    ) {
        if self.synthetic_packages.contains(&manifest.package) {
            return;
        }
        self.record_service_processes(manifest);
        self.record_manifest_activity_attributes(manifest);
        let app_default = manifest.application.resizeable_activity;
        for activity in &manifest.activities {
            let class = raydo_apk::manifest::fq_name(&manifest.package, &activity.name);
            if let Some(target) = activity.target_activity.as_deref() {
                self.activity_aliases.insert(
                    (manifest.package.clone(), class.clone()),
                    raydo_apk::manifest::fq_name(&manifest.package, target),
                );
            }
            if activity.resizeable_activity.or(app_default) == Some(false) {
                self.non_resizeable_activities
                    .insert((manifest.package.clone(), class.clone()));
            }
            if activity.kind == raydo_apk::manifest::ComponentKind::Activity
                && activity.supports_picture_in_picture == Some(true)
            {
                self.picture_in_picture_activities
                    .insert((manifest.package.clone(), class));
            }
        }
        if let Some(existing) = self
            .packages
            .iter_mut()
            .find(|p| p.package == manifest.package)
        {
            existing.merge_split_manifest(manifest);
        }
        let package = manifest.package.clone();
        let Some(application) = dom.root.children_named("application").next() else {
            return;
        };
        let affinity = |node: &raydo_apk::XmlNode, inherited: &str| {
            match manifest_string_attr(node, "taskAffinity", resources) {
                Some(name) if name.starts_with(':') => format!("{package}{name}"),
                Some(name) => name,
                None => inherited.to_string(),
            }
        };
        let application_affinity = affinity(application, &package);
        for node in &application.children {
            if node.name != "activity" {
                continue;
            }
            let Some(name) = manifest_string_attr(node, "name", resources) else {
                continue;
            };
            let class = raydo_apk::manifest::fq_name(&package, &name);
            let orientation = manifest_screen_orientation(node, resources)
                .unwrap_or(crate::atms::SCREEN_ORIENTATION_UNSPECIFIED);
            self.activity_orientations
                .insert((package.clone(), class.clone()), orientation);
            let task_affinity = affinity(node, &application_affinity);
            if task_affinity != package {
                self.activity_affinities
                    .insert((package.clone(), class), task_affinity);
            }
        }
    }

    /// Add a parsed manifest and its DOM-backed activity orientation table.
    pub fn add_manifest_dom(
        &mut self,
        manifest: &raydo_apk::manifest::Manifest,
        dom: &raydo_apk::XmlDocument,
        resources: Option<&raydo_apk::arsc::ResourceTable>,
        uid: i32,
    ) {
        self.add_manifest(manifest, uid);
        if self.synthetic_packages.contains(&manifest.package) {
            return;
        }
        let package = manifest.package.clone();
        self.activity_orientations
            .retain(|(declared_package, _), _| *declared_package != package);
        let Some(application) = dom.root.children_named("application").next() else {
            return;
        };
        // `ParsingPackageUtils`: an activity inherits the application's affinity,
        // which defaults to the package; a leading `:` is package-relative.
        let affinity = |node: &raydo_apk::XmlNode, inherited: &str| {
            match manifest_string_attr(node, "taskAffinity", resources) {
                Some(name) if name.starts_with(':') => format!("{package}{name}"),
                Some(name) => name,
                None => inherited.to_string(),
            }
        };
        let application_affinity = affinity(application, &package);
        for node in &application.children {
            if node.name != "activity" {
                continue;
            }
            let Some(name) = manifest_string_attr(node, "name", resources) else {
                continue;
            };
            let class = raydo_apk::manifest::fq_name(&package, &name);
            let orientation = manifest_screen_orientation(node, resources)
                .unwrap_or(crate::atms::SCREEN_ORIENTATION_UNSPECIFIED);
            self.activity_orientations
                .insert((package.clone(), class.clone()), orientation);
            let task_affinity = affinity(node, &application_affinity);
            if task_affinity != package {
                self.activity_affinities
                    .insert((package.clone(), class), task_affinity);
            }
        }
    }

    /// Forget a package's manifest-derived activity attributes.
    fn clear_activity_attributes(&mut self, package: &str) {
        self.non_resizeable_activities
            .retain(|(name, _)| name != package);
        self.picture_in_picture_activities
            .retain(|(name, _)| name != package);
        self.activity_aliases.retain(|(name, _), _| name != package);
        self.activity_orientations
            .retain(|(name, _), _| name != package);
        self.activity_affinities.retain(|(name, _), _| name != package);
        self.activity_no_history.retain(|(name, _)| name != package);
        self.activity_exclude_from_recents
            .retain(|(name, _)| name != package);
        self.activity_document_launch_modes
            .retain(|(name, _), _| name != package);
        self.activity_lock_task_modes
            .retain(|(name, _), _| name != package);
        self.activity_max_recents
            .retain(|(name, _), _| name != package);
        self.activity_auto_remove_from_recents
            .retain(|(name, _)| name != package);
    }

    fn record_service_processes(&mut self, manifest: &raydo_apk::manifest::Manifest) {
        for c in &manifest.services {
            let class = raydo_apk::manifest::fq_name(&manifest.package, &c.name);
            let base = match c.process.as_deref() {
                Some(p) if p.starts_with(':') => format!("{}{}", manifest.package, p),
                Some(p) => p.to_string(),
                None => manifest.package.clone(),
            };
            self.service_processes.insert(
                (manifest.package.clone(), class),
                (base, c.isolated_process.unwrap_or(false)),
            );
        }
    }

    #[must_use]
    pub fn service_process_name(&self, package: &str, class: &str) -> String {
        match self
            .service_processes
            .get(&(package.to_string(), declared_service_class(class).to_string()))
        {
            Some((base, true)) => format!("{base}:{class}"),
            Some((base, false)) => base.clone(),
            None => package.to_string(),
        }
    }

    #[must_use]
    pub fn service_isolated(&self, package: &str, class: &str) -> bool {
        self.service_processes
            .get(&(package.to_string(), declared_service_class(class).to_string()))
            .is_some_and(|(_, isolated)| *isolated)
    }

    /// Add a parsed manifest.
    pub fn add_manifest(&mut self, manifest: &raydo_apk::manifest::Manifest, uid: i32) {
        if self.synthetic_packages.contains(&manifest.package) {
            return;
        }
        self.clear_activity_attributes(&manifest.package);
        self.record_service_processes(manifest);
        self.record_manifest_activity_attributes(manifest);
        let app_default = manifest.application.resizeable_activity;
        for activity in &manifest.activities {
            let class = raydo_apk::manifest::fq_name(&manifest.package, &activity.name);
            if let Some(target) = activity.target_activity.as_deref() {
                self.activity_aliases.insert(
                    (manifest.package.clone(), class.clone()),
                    raydo_apk::manifest::fq_name(&manifest.package, target),
                );
            }
            if activity.resizeable_activity.or(app_default) == Some(false) {
                self.non_resizeable_activities
                    .insert((manifest.package.clone(), class.clone()));
            }
            if activity.kind == raydo_apk::manifest::ComponentKind::Activity
                && activity.supports_picture_in_picture == Some(true)
            {
                self.picture_in_picture_activities
                    .insert((manifest.package.clone(), class));
            }
        }
        if let Some(existing) = self
            .packages
            .iter_mut()
            .find(|p| p.package == manifest.package)
        {
            *existing = PackageRecord::from_manifest(manifest, uid);
        } else {
            self.packages
                .push(PackageRecord::from_manifest(manifest, uid));
        }
    }

    fn record_manifest_activity_attributes(&mut self, manifest: &raydo_apk::manifest::Manifest) {
        for activity in &manifest.activities {
            let key = (
                manifest.package.clone(),
                raydo_apk::manifest::fq_name(&manifest.package, &activity.name),
            );
            if activity.no_history == Some(true) {
                self.activity_no_history.insert(key.clone());
            }
            if activity.exclude_from_recents == Some(true) {
                self.activity_exclude_from_recents.insert(key.clone());
            }
            if let Some(mode) = activity.document_launch_mode {
                self.activity_document_launch_modes.insert(key.clone(), mode);
            }
            if let Some(mode) = activity.lock_task_mode {
                self.activity_lock_task_modes.insert(key.clone(), mode);
            }
            if let Some(max) = activity.max_recents {
                self.activity_max_recents.insert(key.clone(), max);
            }
            if activity.auto_remove_from_recents == Some(true) {
                self.activity_auto_remove_from_recents.insert(key);
            }
        }
    }

    #[must_use]
    pub fn is_resizeable_activity(&self, package: &str, class: &str) -> bool {
        let target = self.resolve_activity_alias(package, class);
        !self
            .non_resizeable_activities
            .contains(&(package.to_string(), target))
    }

    /// Whether the manifest sets `android:supportsPictureInPicture="true"` on
    /// the activity (or on the target of an activity alias).
    #[must_use]
    pub fn supports_picture_in_picture_activity(&self, package: &str, class: &str) -> bool {
        let target = self.resolve_activity_alias(package, class);
        self.picture_in_picture_activities
            .contains(&(package.to_string(), target))
    }

    #[must_use]
    pub fn resolve_activity_alias(&self, package: &str, class: &str) -> String {
        self.activity_aliases
            .get(&(package.to_string(), class.to_string()))
            .cloned()
            .unwrap_or_else(|| class.to_string())
    }

    /// The manifest `android:screenOrientation` for an activity or alias.
    #[must_use]
    pub fn activity_orientation_opt(&self, package: &str, class: &str) -> Option<i32> {
        let target = self.resolve_activity_alias(package, class);
        if let Some(orientation) = self
            .activity_orientations
            .get(&(package.to_string(), target.clone()))
        {
            return Some(*orientation);
        }
        self.package(package).and_then(|record| {
            record
                .activities
                .iter()
                .any(|component| component.class == target || component.class == class)
                .then_some(crate::atms::SCREEN_ORIENTATION_UNSPECIFIED)
        })
    }

    /// The manifest `android:screenOrientation` for an activity or alias.
    #[must_use]
    pub fn activity_orientation(&self, package: &str, class: &str) -> i32 {
        self.activity_orientation_opt(package, class)
            .unwrap_or(crate::atms::SCREEN_ORIENTATION_UNSPECIFIED)
    }

    /// `android:excludeFromRecents` of an activity or alias.
    #[must_use]
    pub fn activity_exclude_from_recents(&self, package: &str, class: &str) -> bool {
        let target = self.resolve_activity_alias(package, class);
        self.activity_exclude_from_recents
            .contains(&(package.to_string(), class.to_string()))
            || self
                .activity_exclude_from_recents
                .contains(&(package.to_string(), target))
    }

    /// `android:documentLaunchMode` of an activity or alias (`DOCUMENT_LAUNCH_*`).
    #[must_use]
    pub fn activity_document_launch_mode(&self, package: &str, class: &str) -> i32 {
        let target = self.resolve_activity_alias(package, class);
        self.activity_document_launch_modes
            .get(&(package.to_string(), class.to_string()))
            .or_else(|| {
                self.activity_document_launch_modes
                    .get(&(package.to_string(), target))
            })
            .copied()
            .unwrap_or(0)
    }

    /// `android:lockTaskMode` of an activity or alias (`LOCK_TASK_LAUNCH_MODE_*`).
    #[must_use]
    pub fn activity_lock_task_mode(&self, package: &str, class: &str) -> i32 {
        let target = self.resolve_activity_alias(package, class);
        self.activity_lock_task_modes
            .get(&(package.to_string(), class.to_string()))
            .or_else(|| {
                self.activity_lock_task_modes
                    .get(&(package.to_string(), target))
            })
            .copied()
            .unwrap_or(0)
    }

    /// `android:maxRecents` of an activity or alias, clamped the way
    /// `Task` clamps `ActivityInfo.maxRecents` (`[1, 24]`, default 8).
    #[must_use]
    pub fn activity_max_recents(&self, package: &str, class: &str) -> i32 {
        let target = self.resolve_activity_alias(package, class);
        let value = self
            .activity_max_recents
            .get(&(package.to_string(), class.to_string()))
            .or_else(|| {
                self.activity_max_recents
                    .get(&(package.to_string(), target))
            })
            .copied()
            .unwrap_or(DEFAULT_APP_RECENTS_LIMIT);
        value.clamp(1, MAX_APP_RECENTS_LIMIT)
    }

    /// `android:autoRemoveFromRecents` of an activity or alias.
    #[must_use]
    pub fn activity_auto_remove_from_recents(&self, package: &str, class: &str) -> bool {
        let target = self.resolve_activity_alias(package, class);
        self.activity_auto_remove_from_recents
            .contains(&(package.to_string(), class.to_string()))
            || self
                .activity_auto_remove_from_recents
                .contains(&(package.to_string(), target))
    }

    /// `ActivityInfo.taskAffinity` of an activity or alias; `None` when the
    /// manifest declares an empty affinity.
    #[must_use]
    pub fn activity_affinity<'a>(&'a self, package: &'a str, class: &str) -> Option<&'a str> {
        let target = self.resolve_activity_alias(package, class);
        self.activity_affinities
            .get(&(package.to_string(), target))
            .map_or(Some(package), |affinity| {
                (!affinity.is_empty()).then_some(affinity.as_str())
            })
    }

    fn task_root(&self, package: &str, class: &str) -> TaskRoot {
        TaskRoot {
            package: package.to_string(),
            class: self.resolve_activity_alias(package, class),
            affinity: self.activity_affinity(package, class).map(str::to_string),
        }
    }

    /// The record for a package.
    #[must_use]
    pub fn package(&self, name: &str) -> Option<&PackageRecord> {
        self.packages.iter().find(|p| p.package == name)
    }

    /// Refuse a synthetic manifest when its package or uid is already present.
    pub fn check_synthetic_manifest(
        &self,
        manifest: &raydo_apk::manifest::Manifest,
        uid: i32,
    ) -> Result<()> {
        if self.packages.iter().any(|p| p.package == manifest.package)
            || self.synthetic_packages.contains(&manifest.package)
        {
            return Err(ServiceError::BadRequest {
                interface: "android.app.IActivityTaskManager".into(),
                method: "seedSyntheticManifest".into(),
                detail: format!(
                    "package {} is already present in the activity manifest table",
                    manifest.package
                ),
            });
        }
        if self.packages.iter().any(|p| p.uid == uid) {
            return Err(ServiceError::BadRequest {
                interface: "android.app.IActivityTaskManager".into(),
                method: "seedSyntheticManifest".into(),
                detail: format!("uid {uid} is already assigned to another manifest package"),
            });
        }
        Ok(())
    }

    /// Add a synthetic host manifest and mark it as synthetic.
    pub fn add_synthetic_manifest(
        &mut self,
        manifest: &raydo_apk::manifest::Manifest,
        uid: i32,
    ) -> Result<()> {
        self.check_synthetic_manifest(manifest, uid)?;
        self.clear_activity_attributes(&manifest.package);
        self.record_manifest_activity_attributes(manifest);
        self.packages
            .push(PackageRecord::from_manifest(manifest, uid));
        self.synthetic_packages.insert(manifest.package.clone());
        Ok(())
    }

    /// Remove a marked synthetic manifest only when its uid matches.
    pub fn remove_package_if_uid(&mut self, package: &str, uid: i32) -> bool {
        if !self.synthetic_packages.contains(package) {
            return false;
        }
        let Some(index) = self
            .packages
            .iter()
            .position(|p| p.package == package && p.uid == uid)
        else {
            return false;
        };
        self.packages.remove(index);
        self.synthetic_packages.remove(package);
        self.clear_activity_attributes(package);
        true
    }

    /// Remove a package record by name (used on hot-detach of system apps).
    pub fn remove_package(&mut self, name: &str) -> bool {
        self.synthetic_packages.remove(name);
        self.clear_activity_attributes(name);
        let before = self.packages.len();
        self.packages.retain(|p| p.package != name);
        self.packages.len() != before
    }

    /// Flattened component names (`pkg/class`) of every installed service that
    /// declares `android.accessibilityservice.AccessibilityService`.
    #[must_use]
    pub fn accessibility_services(&self) -> Vec<String> {
        let mut out = Vec::new();
        for pkg in &self.packages {
            for svc in &pkg.services {
                let is_a11y = svc.filters.iter().any(|f| {
                    f.actions
                        .iter()
                        .any(|a| a == "android.accessibilityservice.AccessibilityService")
                });
                if is_a11y {
                    out.push(format!("{}/{}", pkg.package, svc.class));
                }
            }
        }
        out
    }

    /// Resolve an activity for the adb shell uid, which owns no app: the target
    /// must be declared, enabled and exported. Among several implicit matches the
    /// most specific filter wins, then the first installed package.
    pub fn resolve_shell_activity(
        &self,
        intent: &IntentFacts,
    ) -> std::result::Result<DeclaredComponent, ShellStartError> {
        let app_permission = |name: &String| !name.starts_with("android.permission.");
        let enabled = |c: &DeclaredComponent| {
            self.package(&c.package)
                .is_some_and(|record| !record.disabled.contains(&c.class))
        };
        if let Some((package, class)) = &intent.component {
            let component = self
                .component_by_class(package, class, ComponentKind::Activity)
                .filter(enabled)
                .ok_or_else(|| ShellStartError::NoSuchClass {
                    package: package.clone(),
                    class: class.clone(),
                })?;
            if !component.exported {
                return Err(ShellStartError::NotExported {
                    package: component.package,
                    class: component.class,
                });
            }
            if let Some(permission) = component.permission.clone().filter(app_permission) {
                return Err(ShellStartError::NeedsPermission {
                    package: component.package,
                    class: component.class,
                    permission,
                });
            }
            return Ok(component);
        }
        let open = |c: &DeclaredComponent| {
            c.exported && enabled(c) && !c.permission.as_ref().is_some_and(app_permission)
        };
        let specificity = |c: &DeclaredComponent| {
            c.filters
                .iter()
                .filter(|f| f.matches(intent))
                .map(|f| f.specificity(intent))
                .max()
        };
        self.matching_activities(intent)
            .into_iter()
            .filter(open)
            .rev()
            .max_by_key(specificity)
            .ok_or(ShellStartError::Unresolved)
    }

    /// Resolve an activity via explicit component or implicit filter.
    pub fn resolve_activity(&self, intent: &IntentFacts) -> Result<DeclaredComponent> {
        self.resolve_component(intent, ComponentKind::Activity)
    }

    /// Resolve an activity for a start, applying the API 34
    /// `FLAG_ACTIVITY_REQUIRE_DEFAULT` and `FLAG_ACTIVITY_REQUIRE_NON_BROWSER`
    /// rules (`ActivityTaskSupervisor.resolveIntent`,
    /// `ResolveIntentHelper.resolveIntentInternal`). `Ok(None)` means AOSP
    /// resolution returns null (`ActivityNotFoundException`): the start is
    /// `START_NOT_FOUND` and must not fall back to the capture stand-in.
    pub fn resolve_activity_start(
        &self,
        intent: &IntentFacts,
        filter_non_exported: bool,
    ) -> Result<Option<DeclaredComponent>> {
        if intent.component.is_some() {
            // Explicit starts resolve directly: `ResolveInfo.handleAllWebDataURI`
            // is not set for them and there is no chooser.
            return self.resolve_activity(intent).map(Some);
        }
        if intent.action.is_none() && intent.data.is_none() && intent.mime_type.is_none() {
            return Ok(None);
        }
        let require_default = intent.flags & REQUIRE_DEFAULT != 0;
        let require_non_browser = intent.flags & REQUIRE_NON_BROWSER != 0;
        let web = is_web_intent(intent);
        let mut matches = self.matching_activities(intent);
        let filtered_non_exported = filter_non_exported && intent.package.is_none();
        if filtered_non_exported {
            matches.retain(|component| component.exported);
        }
        if matches.is_empty() {
            if require_default || (require_non_browser && web) {
                return Ok(None);
            }
            if filtered_non_exported {
                return Err(ServiceError::IllegalState {
                    component: "ams",
                    detail: format!(
                        "no exported activity matches action {:?}",
                        intent.action
                    ),
                });
            }
            return self.resolve_activity(intent).map(Some);
        }
        if require_non_browser
            && web
            && matches
                .iter()
                .all(|component| self.component_handles_all_web_data(component, intent))
        {
            return Ok(None);
        }
        let priority = |component: &DeclaredComponent| {
            component
                .filters
                .iter()
                .filter(|filter| filter.matches(intent))
                .map(|filter| filter.priority)
                .max()
                .unwrap_or(0)
        };
        let specificity = |component: &DeclaredComponent| {
            component
                .filters
                .iter()
                .filter(|filter| filter.matches(intent))
                .map(|filter| filter.specificity(intent))
                .max()
                .unwrap_or(0)
        };
        if require_default && matches.len() > 1 {
            let best = matches
                .iter()
                .map(priority)
                .max()
                .expect("matching activities are not empty");
            let mut winners = matches
                .iter()
                .filter(|component| priority(component) == best);
            let first = winners.next().expect("a priority winner exists");
            if winners.next().is_some() {
                return Ok(None);
            }
            return Ok(Some(first.clone()));
        }
        if matches.len() == 1 {
            return Ok(Some(matches.into_iter().next().expect("one match")));
        }
        // Several components match: pick the highest priority, then the most
        // specific filter (a host-specific deep link beats a scheme-only
        // browser filter), as `resolve_shell_activity` and `open_url` do.
        let best_priority = matches
            .iter()
            .map(priority)
            .max()
            .expect("matching activities are not empty");
        let mut top = matches
            .iter()
            .filter(|component| priority(component) == best_priority);
        let first = top.next().expect("a priority winner exists");
        if top.next().is_none() {
            return Ok(Some(first.clone()));
        }
        let best_specificity = matches
            .iter()
            .filter(|component| priority(component) == best_priority)
            .map(specificity)
            .max()
            .expect("a specificity winner exists");
        let mut winners = matches
            .iter()
            .filter(|component| {
                priority(component) == best_priority
                    && specificity(component) == best_specificity
            });
        let first = winners.next().expect("a specificity winner exists");
        if winners.next().is_none() {
            return Ok(Some(first.clone()));
        }
        self.resolve_activity(intent).map(Some)
    }

    fn component_handles_all_web_data(
        &self,
        component: &DeclaredComponent,
        intent: &IntentFacts,
    ) -> bool {
        component
            .filters
            .iter()
            .any(|filter| filter.matches(intent) && filter.handles_all_web_data_uri())
    }

    /// `ActivityInfo.launchMode` of an activity or alias.
    #[must_use]
    pub fn activity_launch_mode(&self, package: &str, class: &str) -> i32 {
        let target = self.resolve_activity_alias(package, class);
        self.package(package)
            .and_then(|record| {
                record
                    .activities
                    .iter()
                    .find(|component| component.class == target || component.class == class)
            })
            .map_or(0, |component| component.launch_mode)
    }

    /// Resolve a service via explicit component or implicit filter, failing
    /// with a structured `IllegalState` when nothing matches. The
    /// `startService`/`bindService` paths use [`Self::find_service`] instead:
    /// the real `ActiveServices.retrieveServiceLocked` answers "not found"
    /// with a `null` result, never an exception.
    pub fn resolve_service(&self, intent: &IntentFacts) -> Result<DeclaredComponent> {
        self.find_service(intent)
            .ok_or_else(|| ServiceError::IllegalState {
                component: "ams",
                detail: format!("no service matches {:?}", intent.action),
            })
    }

    /// The service `intent` resolves to, or `None` when nothing matches.
    ///
    /// AOSP `ActiveServices.retrieveServiceLocked` asks
    /// `PackageManagerInternal.resolveService`, whose
    /// `ResolveIntentHelper.resolveServiceInternal` returns the **first**
    /// element of `queryIntentServicesInternal` (an arbitrary pick among equal
    /// priorities) or `null`. A `null` `ServiceInfo` is logged as
    /// "Unable to start service ...: not found" and the lookup returns `null`;
    /// `startServiceLocked` then returns a `null` `ComponentName`,
    /// `bindServiceLocked` returns `0` and `stopServiceLocked` returns `0`.
    #[must_use]
    pub fn find_service(&self, intent: &IntentFacts) -> Option<DeclaredComponent> {
        self.matching_services(intent).into_iter().next()
    }

    pub fn find_service_instance(
        &self,
        intent: &IntentFacts,
        instance: Option<&str>,
    ) -> Result<Option<DeclaredComponent>> {
        let Some(instance) = instance else {
            return Ok(self.find_service(intent));
        };
        let illegal = |message: String| {
            Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                message,
            ))
        };
        if instance.is_empty()
            || !instance
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
        {
            return illegal("Illegal instanceName".into());
        }
        if intent.component.is_none() {
            return illegal(format!(
                "Can't use custom instance name '{instance}' without expicit component in Intent"
            ));
        }
        let Some(mut component) = self.find_service(intent) else {
            return Ok(None);
        };
        if !self.service_isolated(&component.package, &component.class) {
            return illegal(format!(
                "Can't use instance name '{instance}' with non-isolated non-sdk sandbox service '{}'",
                component.class
            ));
        }
        component.class = format!("{}:{instance}", component.class);
        Ok(Some(component))
    }

    /// Every declared service matching `intent`, across every installed
    /// package (`PackageManager.queryIntentServices`). Empty is a legitimate
    /// "no match".
    #[must_use]
    pub fn matching_services(&self, intent: &IntentFacts) -> Vec<DeclaredComponent> {
        self.matching_filtered(intent, ComponentKind::Service)
    }

    /// Every declared manifest receiver matching `intent`, honouring an
    /// explicit component or package (`PackageManager.queryIntentReceivers`).
    /// [`Self::resolve_receivers`] drives broadcast delivery; this is the
    /// read-only query.
    #[must_use]
    pub fn matching_receivers(&self, intent: &IntentFacts) -> Vec<DeclaredComponent> {
        self.matching_filtered(intent, ComponentKind::Receiver)
    }

    /// Shared service/receiver query. Neither kind requires
    /// `CATEGORY_DEFAULT` (only `MATCH_DEFAULT_ONLY` activity queries do), and
    /// an implicit intent with no action, data or type matches nothing: the
    /// `IntentResolver` indexes filters by action, scheme and type.
    fn matching_filtered(
        &self,
        intent: &IntentFacts,
        kind: ComponentKind,
    ) -> Vec<DeclaredComponent> {
        if let Some((package, class)) = &intent.component {
            return self
                .component_by_class(package, class, kind)
                .into_iter()
                .collect();
        }
        if intent.action.is_none() && intent.data.is_none() && intent.mime_type.is_none() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for package in &self.packages {
            if let Some(filter_pkg) = &intent.package {
                if filter_pkg != &package.package {
                    continue;
                }
            }
            for component in package.components(kind) {
                if component
                    .filters
                    .iter()
                    .any(|f| f.matches_receiver(intent))
                {
                    out.push(component.clone());
                }
            }
        }
        out
    }

    /// Every declared activity matching `intent`, across every installed
    /// package. Unlike [`ManifestDb::resolve_activity`] this does not pick one
    /// and does not fail on zero or many: `IPackageManager.queryIntentActivities`
    /// returns the full list (empty is a legitimate "no match").
    #[must_use]
    pub fn matching_activities(&self, intent: &IntentFacts) -> Vec<DeclaredComponent> {
        if let Some((package, class)) = &intent.component {
            return self
                .component_by_class(package, class, ComponentKind::Activity)
                .into_iter()
                .collect();
        }
        if intent.action.is_none() && intent.data.is_none() && intent.mime_type.is_none() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for package in &self.packages {
            if let Some(filter_pkg) = &intent.package {
                if filter_pkg != &package.package {
                    continue;
                }
            }
            for component in &package.activities {
                if self.component_matches(component, intent) {
                    out.push(component.clone());
                }
            }
        }
        out
    }

    /// The highest priority of a manifest receiver's matching filters.
    #[must_use]
    pub fn receiver_priority(&self, component: &DeclaredComponent, intent: &IntentFacts) -> i32 {
        component
            .filters
            .iter()
            .filter(|filter| filter.matches_receiver(intent))
            .map(|filter| filter.priority)
            .max()
            .unwrap_or(0)
    }

    /// All manifest receivers matching `intent`.
    #[must_use]
    pub fn resolve_receivers(&self, intent: &IntentFacts) -> Vec<DeclaredComponent> {
        if let Some((package, class)) = &intent.component {
            return self
                .component_by_class(package, class, ComponentKind::Receiver)
                .into_iter()
                .collect();
        }
        let mut out = Vec::new();
        for package in &self.packages {
            for receiver in &package.receivers {
                if receiver.filters.iter().any(|f| f.matches_receiver(intent)) {
                    out.push(receiver.clone());
                }
            }
        }
        out
    }

    /// The provider declaring `authority`.
    #[must_use]
    pub fn resolve_provider(&self, authority: &str) -> Option<DeclaredProvider> {
        self.packages
            .iter()
            .flat_map(|p| p.providers.iter())
            .find(|p| p.authority == authority)
            .cloned()
    }

    fn resolve_component(
        &self,
        intent: &IntentFacts,
        kind: ComponentKind,
    ) -> Result<DeclaredComponent> {
        if let Some((package, class)) = &intent.component {
            let component = self
                .component_by_class(package, class, kind)
                .ok_or_else(|| ServiceError::IllegalState {
                    component: "ams",
                    detail: format!(
                        "explicit {} component {package}/{class} is not declared in the manifest",
                        kind.as_str()
                    ),
                })?;
            if !component.exported && component.package != *package {
                return Err(ServiceError::IllegalState {
                    component: "ams",
                    detail: format!("{} {class} is not exported", kind.as_str()),
                });
            }
            return Ok(component);
        }

        if intent.action.is_none() && intent.data.is_none() && intent.mime_type.is_none() {
            return Err(ServiceError::IllegalState {
                component: "ams",
                detail: format!("no {} matches an empty intent", kind.as_str()),
            });
        }
        let mut matches: Vec<DeclaredComponent> = Vec::new();
        for package in &self.packages {
            if let Some(filter_pkg) = &intent.package {
                if filter_pkg != &package.package {
                    continue;
                }
            }
            for component in package.components(kind) {
                if self.component_matches(component, intent) {
                    matches.push(component.clone());
                }
            }
        }
        match matches.len() {
            0 => Err(ServiceError::IllegalState {
                component: "ams",
                detail: format!("no {} matches action {:?}", kind.as_str(), intent.action),
            }),
            1 => Ok(matches.pop().expect("one match")),
            _ => Err(ServiceError::IllegalState {
                component: "ams",
                detail: format!(
                    "ambiguous {} resolution: {} candidates",
                    kind.as_str(),
                    matches.len()
                ),
            }),
        }
    }

    fn component_matches(&self, component: &DeclaredComponent, intent: &IntentFacts) -> bool {
        component.filters.iter().any(|f| f.matches(intent))
    }

    fn component_by_class(
        &self,
        package: &str,
        class: &str,
        kind: ComponentKind,
    ) -> Option<DeclaredComponent> {
        let record = self.package(package)?;
        let fqcn = raydo_apk::manifest::fq_name(package, class);
        record
            .components(kind)
            .iter()
            .find(|c| c.class == class || c.class == fqcn || c.class == format!("{package}.{class}"))
            .cloned()
    }
}

impl PackageRecord {
    fn components(&self, kind: ComponentKind) -> &[DeclaredComponent] {
        match kind {
            ComponentKind::Activity => &self.activities,
            ComponentKind::Service => &self.services,
            ComponentKind::Receiver => &self.receivers,
        }
    }
}

/// Which component table to resolve against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentKind {
    /// `<activity>`.
    Activity,
    /// `<service>`.
    Service,
    /// `<receiver>`.
    Receiver,
}

impl ComponentKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Activity => "activity",
            Self::Service => "service",
            Self::Receiver => "receiver",
        }
    }
}

fn launch_mode_code(mode: Option<&str>) -> i32 {
    match mode {
        Some("singleTop") => 1,
        Some("singleTask") => 2,
        Some("singleInstance") => 3,
        Some("singleInstancePerTask") => 4,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// State machine
// ---------------------------------------------------------------------------

/// `ActivityManager.START_SUCCESS`.
pub const START_SUCCESS: i32 = 0;
/// Private start marker for a start the host declined but answered with a
/// queued activity result (`ACTION_REQUEST_ENABLE`: `RESULT_CANCELED`). The
/// guest harness (`LaunchMain.START_DECLINED_WITH_RESULT`) hands the app
/// `START_SUCCESS` so it receives the queued result. Not a fatal start result.
pub const START_DECLINED_WITH_RESULT: i32 = 0x2000_0000;
/// `ActivityManager.START_TASK_TO_FRONT`.
pub const START_TASK_TO_FRONT: i32 = 2;
/// `ActivityManager.START_DELIVERED_TO_TOP`.
pub const START_DELIVERED_TO_TOP: i32 = 3;
/// `ActivityManager.START_RETURN_INTENT_TO_CALLER`.
pub const START_RETURN_INTENT_TO_CALLER: i32 = 1;
/// `ActivityManager.START_CANCELED`.
pub const START_CANCELED: i32 = -96;
/// `ActivityManager.START_FORWARD_AND_REQUEST_CONFLICT` (`FIRST_START_FATAL_ERROR_CODE + 7`):
/// both `FLAG_ACTIVITY_FORWARD_RESULT` and a `startActivityForResult` request.
pub const START_FORWARD_AND_REQUEST_CONFLICT: i32 = -93;
/// `ActivityManager.START_INTENT_NOT_RESOLVED` (`FIRST_START_FATAL_ERROR_CODE + 9 = -91`),
/// so `ActivityManager.isStartResultFatalError` is true and
/// `Instrumentation.checkStartActivityResult` throws `ActivityNotFoundException`.
pub const START_NOT_FOUND: i32 = -91;

/// Base of the start code for a captured intent a **guest** started: the code
/// is this plus the capture sequence number ([`captured_start_code`]).
///
/// Private to Raydo and not a fatal start result
/// (`ActivityManager.isStartResultFatalError`). The guest harness
/// (`LaunchMain.START_CAPTURED_BASE`) records the requesting activity under
/// that capture, so its scripted result can go to no other, and hands the app
/// `START_SUCCESS`: the capture target accepted the intent and the control
/// reply says `captured`. Host-originated starts get plain [`START_SUCCESS`].
pub const START_CAPTURED_BASE: i32 = 0x4000_0000;

/// [`START_CAPTURED_BASE`] carrying capture `seq`. A sequence number that does
/// not fit carries none, so the guest records no requester.
#[must_use]
pub fn captured_start_code(seq: u64) -> i32 {
    let seq = i32::try_from(seq)
        .ok()
        .filter(|&s| s < START_CAPTURED_BASE)
        .unwrap_or(0);
    START_CAPTURED_BASE + seq
}
/// `Service.START_NOT_STICKY`.
pub const START_NOT_STICKY: i32 = 2;

/// One activity record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityEntry {
    /// Binder token.
    pub token: u64,
    /// Owning package.
    pub package: String,
    /// Activity class.
    pub class: String,
    /// Task id.
    pub task_id: i32,
    /// `finished`.
    pub finished: bool,
    /// `onNewIntent` delivered (rather than a new instance).
    pub reused: bool,
}

/// One task/back-stack.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Task {
    /// Monotonic task id.
    pub id: i32,
    /// Activity tokens from bottom to top.
    pub activities: Vec<u64>,
    /// The activity that created the task. It stays the same when that activity
    /// finishes or a task clear gives the task a new root (AOSP `Task.setIntent`
    /// keeps the first identity; `relinquishTaskIdentity` is not modelled).
    /// `None` matches no lookup.
    pub root: Option<TaskRoot>,
    /// `Task.getBaseIntent()`: the launch intent of the task's root activity,
    /// including flags mutated by `IAppTask.setExcludeFromRecents` and the
    /// manifest attributes applied to it.
    pub base_intent: Option<IntentFacts>,
    /// `Task.autoRemoveRecents`: drop this task from recents when its last
    /// activity finishes.
    pub auto_remove_from_recents: bool,
    /// `Task.maxRecents`: document limit for this task (`[1, 24]`, 0 means
    /// the default 8 for tasks built directly in tests).
    pub max_recents: i32,
}

impl Task {
    /// `Task.maxRecents`, with the platform default for hand-built tasks.
    #[must_use]
    pub fn recents_limit(&self) -> i32 {
        if self.max_recents <= 0 {
            DEFAULT_APP_RECENTS_LIMIT
        } else {
            self.max_recents
        }
    }
}

/// The identity AOSP `FindTaskHelper` compares when it looks for a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRoot {
    /// Package of the original root.
    pub package: String,
    /// Class of the original root with an alias resolved (`Task.realActivity`).
    pub class: String,
    /// `Task.rootAffinity`; `None` for an empty affinity.
    pub affinity: Option<String>,
}

/// One started/bound service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceRecord {
    /// Owning package.
    pub package: String,
    /// Service class.
    pub class: String,
    /// `startService` has run.
    pub started: bool,
    /// Number of live `bindService` connections.
    pub bind_count: u32,
}

/// One `PatternMatcher` element of an `IntentFilter` (a scheme-specific part
/// or a path), reduced to the pair the matcher needs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DataPattern {
    /// `PatternMatcher.mPattern`.
    pub pattern: Option<String>,
    /// `PatternMatcher.mType` (`PATTERN_LITERAL` = 0, `PATTERN_PREFIX` = 1,
    /// `PATTERN_SIMPLE_GLOB` = 2, `PATTERN_ADVANCED_GLOB` = 3,
    /// `PATTERN_SUFFIX` = 4).
    pub kind: i32,
}

impl DataPattern {
    /// AOSP `PatternMatcher.match`.
    fn matches(&self, value: &str) -> bool {
        let Some(pattern) = self.pattern.as_deref() else {
            return false;
        };
        match self.kind {
            0 => pattern == value,
            1 => value.starts_with(pattern),
            // `PATTERN_SIMPLE_GLOB`: `*` and `.` wildcards, as
            // `PatternMatcher.matchPattern`.
            2 => glob_match(pattern, value),
            // `PATTERN_SUFFIX`.
            4 => value.ends_with(pattern),
            // An advanced glob is a superset this matcher does not model; a
            // filter that uses one must not silently match everything.
            _ => false,
        }
    }
}

/// `IntentFilter$AuthorityEntry`: `mOrigHost`, `mWild`, `mPort` (`-1` = any).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DataAuthority {
    /// The host (`*.example.com` when [`Self::wild`]).
    pub host: Option<String>,
    /// `-1` accepts any port.
    pub port: i32,
    /// The `*.host` form.
    pub wild: bool,
}

impl DataAuthority {
    fn matches(&self, host: &str, port: i32) -> bool {
        let Some(declared) = self.host.as_deref() else {
            return false;
        };
        if self.port != -1 && self.port != port {
            return false;
        }
        if self.wild {
            // `*.example.com` matches any sub-domain but not the domain itself
            // (`IntentFilter.AuthorityEntry.match` compares against
            // `mHost` = `.example.com`, case-insensitively).
            let suffix = declared.trim_start_matches('*');
            // Compare bytes: `host` comes from an untrusted URI, and slicing
            // the `str` at this offset panics inside a multi-byte character.
            let (host, suffix) = (host.as_bytes(), suffix.as_bytes());
            return host.len() > suffix.len()
                && host[host.len() - suffix.len()..].eq_ignore_ascii_case(suffix);
        }
        declared.eq_ignore_ascii_case(host)
    }
}

/// The `IntentFilter` facts a dynamic registration is matched on.
///
/// This is the subset of `IntentFilter` that
/// [`IntentFilter.match`](https://android.googlesource.com/platform/frameworks/base/+/refs/tags/android-14.0.0_r75/core/java/android/content/IntentFilter.java)
/// reads for a broadcast: action, categories, and the data triple
/// (scheme / scheme-specific part / authority+port / path) plus the MIME type
/// list. Priority is recorded but never used for **unordered** delivery: stock
/// orders only ordered broadcasts by it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReceiverFilter {
    /// `IntentFilter.mActions`.
    pub actions: Vec<String>,
    /// `IntentFilter.mCategories`.
    pub categories: Vec<String>,
    /// `IntentFilter.mDataSchemes`.
    pub schemes: Vec<String>,
    /// `IntentFilter.mStaticDataTypes` + `mDataTypes` (the filter's types).
    pub data_types: Vec<String>,
    /// `IntentFilter.mDataSchemeSpecificParts`.
    pub scheme_specific_parts: Vec<DataPattern>,
    /// `IntentFilter.mDataAuthorities`.
    pub authorities: Vec<DataAuthority>,
    /// `IntentFilter.mDataPaths`.
    pub paths: Vec<DataPattern>,
    /// `IntentFilter.mPriority` (recorded; unordered delivery ignores it).
    pub priority: i32,
}

/// A parsed `data` string: the parts `IntentFilter.matchData` compares.
struct IntentData<'a> {
    scheme: &'a str,
    rest: &'a str,
    host: Option<Cow<'a, str>>,
    port: i32,
    path: Option<Cow<'a, str>>,
}

/// `android.net.Uri.decode` (`UriCodec`): `%XX` octets are UTF-8, `+` stays,
/// and a bad escape or sequence becomes U+FFFD.
fn uri_decode(encoded: &str) -> Cow<'_, str> {
    if !encoded.contains('%') {
        return Cow::Borrowed(encoded);
    }
    let mut out = Vec::with_capacity(encoded.len());
    let mut chars = encoded.chars();
    'chars: while let Some(c) = chars.next() {
        if c != '%' {
            out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            continue;
        }
        let mut octet = 0u8;
        for _ in 0..2 {
            let Some(next) = chars.next() else {
                out.extend_from_slice("\u{fffd}".as_bytes());
                break 'chars;
            };
            let Some(digit) = next.to_digit(16) else {
                // `UriCodec` also keeps the partly read octet.
                out.extend_from_slice("\u{fffd}".as_bytes());
                break;
            };
            octet = octet * 16 + digit as u8;
        }
        out.push(octet);
    }
    Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

/// `Intent.isWebIntent()`: `ACTION_VIEW` with an `http` or `https` data URI.
fn is_web_intent(intent: &IntentFacts) -> bool {
    if intent.action.as_deref() != Some("android.intent.action.VIEW") {
        return false;
    }
    parse_intent_data(intent.data.as_deref().unwrap_or_default()).is_some_and(|data| {
        data.scheme.eq_ignore_ascii_case("http") || data.scheme.eq_ignore_ascii_case("https")
    })
}

/// Add `FLAG_ACTIVITY_BROUGHT_TO_FRONT` when the start reuses a task that was
/// not the front task (`ActivityStarter.getReusableTask`).
fn is_home_intent(intent: &IntentFacts) -> bool {
    intent.action.as_deref() == Some("android.intent.action.MAIN")
        && intent
            .categories
            .iter()
            .any(|category| category == "android.intent.category.HOME")
}

/// What a start does in a task that already exists.
enum TaskLaunch {
    /// Deliver `onNewIntent` to this activity.
    Deliver(u64),
    /// Only bring the task to the front.
    Front,
    /// Put a new activity on top of the task.
    Add,
}

fn with_brought_to_front(intent: &IntentFacts, brought: bool) -> IntentFacts {
    let mut delivered = intent.clone();
    if brought {
        delivered.flags |= BROUGHT_TO_FRONT;
    }
    delivered
}

fn parse_intent_data(data: &str) -> Option<IntentData<'_>> {
    let (scheme, rest) = data.split_once(':')?;
    let (host, port, path) = if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let authority = &after[..end];
        let tail = &after[end..];
        let path = if tail.starts_with('/') {
            let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
            Some(uri_decode(&tail[..path_end]))
        } else {
            None
        };
        let hostport = authority
            .rsplit_once('@')
            .map_or(authority, |(_, hp)| hp);
        let (host, port) = match hostport.rsplit_once(':') {
            Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => {
                (host, port.parse::<i32>().unwrap_or(-1))
            }
            _ => (hostport, -1),
        };
        (Some(uri_decode(host)), port, path)
    } else {
        (None, -1, None)
    };
    Some(IntentData {
        scheme,
        rest,
        host,
        port,
        path,
    })
}

impl ReceiverFilter {
    /// `IntentFilter.match(action, type, scheme, data)` — the AOSP answer as a
    /// boolean. Categories are the caller's subset rule (`matchCategories`).
    #[must_use]
    pub fn matches(&self, intent: &IntentFacts) -> bool {
        matches_filter_parts(
            &self.actions,
            &self.categories,
            &self.schemes,
            &self.data_types,
            &self.scheme_specific_parts,
            &self.authorities,
            &self.paths,
            intent,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn matches_filter_parts(
    actions: &[String],
    categories: &[String],
    schemes: &[String],
    data_types: &[String],
    scheme_specific_parts: &[DataPattern],
    authorities: &[DataAuthority],
    paths: &[DataPattern],
    intent: &IntentFacts,
) -> bool {
    if let Some(action) = &intent.action {
        if !actions.iter().any(|a| a == action) {
            return false;
        }
    }
    if !intent
        .categories
        .iter()
        .all(|c| categories.iter().any(|f| f == c))
    {
        return false;
    }
    matches_data_parts(
        schemes,
        data_types,
        scheme_specific_parts,
        authorities,
        paths,
        intent,
    )
}

#[allow(clippy::too_many_arguments)]
fn matches_data_parts(
    schemes: &[String],
    data_types: &[String],
    scheme_specific_parts: &[DataPattern],
    authorities: &[DataAuthority],
    paths: &[DataPattern],
    intent: &IntentFacts,
) -> bool {
    let parsed = intent.data.as_deref().and_then(parse_intent_data);
    let type_ = intent.mime_type.as_deref();
    if schemes.is_empty() && data_types.is_empty() {
        return type_.is_none() && intent.data.is_none();
    }
    if !schemes.is_empty() {
        let Some(data) = parsed.as_ref() else {
            return false;
        };
        if !schemes.iter().any(|s| s.eq_ignore_ascii_case(data.scheme)) {
            return false;
        }
        let ssp = uri_decode(data.rest.split_once('#').map_or(data.rest, |(ssp, _)| ssp));
        let ssp_matched = scheme_specific_parts.iter().any(|p| p.matches(&ssp));
        if !ssp_matched {
            if !authorities.is_empty() {
                let Some(host) = data.host.as_deref() else {
                    return false;
                };
                if !authorities.iter().any(|a| a.matches(host, data.port)) {
                    return false;
                }
                if !paths.is_empty() {
                    let path = data.path.as_deref().unwrap_or("");
                    if !paths.iter().any(|p| p.matches(path)) {
                        return false;
                    }
                }
            } else if !scheme_specific_parts.is_empty() {
                return false;
            }
        }
    } else if let Some(data) = parsed.as_ref() {
        if !data.scheme.is_empty()
            && !data.scheme.eq_ignore_ascii_case("content")
            && !data.scheme.eq_ignore_ascii_case("file")
        {
            return false;
        }
    } else if intent.data.is_some() {
        return false;
    }
    if data_types.is_empty() {
        return type_.is_none();
    }
    type_.is_some_and(|t| data_types.iter().any(|d| mime_matches(d, t)))
}

/// `IntentFilter.findMatchingType` for one filter type: `*/*` matches
/// anything, `x/*` matches every subtype of `x`.
fn mime_matches(filter: &str, intent: &str) -> bool {
    if filter == intent || intent == "*/*" || filter == "*" || filter == "*/*" {
        return true;
    }
    let Some((intent_major, intent_minor)) = intent.split_once('/') else {
        return false;
    };
    if intent_major.is_empty() {
        return false;
    }
    if filter == intent_major {
        return true;
    }
    if intent_minor == "*"
        && filter
            .split_once('/')
            .is_some_and(|(filter_major, _)| filter_major == intent_major)
    {
        return true;
    }
    filter
        .split_once('/')
        .is_some_and(|(filter_major, filter_minor)| {
            filter_minor == "*" && filter_major == intent_major
        })
}

/// `PatternMatcher.PATTERN_SIMPLE_GLOB`, exactly as
/// `PatternMatcher.matchPattern` reads it: `.` matches any one character,
/// `X*` matches zero or more occurrences of `X` (the character immediately
/// before the `*`), and `\\` escapes the next character. The whole string must
/// match.
fn glob_match(pattern: &str, value: &str) -> bool {
    fn walk(p: &[char], v: &[char]) -> bool {
        let Some(&first) = p.first() else {
            return v.is_empty();
        };
        let (token, after) = if first == '\\' {
            match p.get(1) {
                Some(&escaped) => (escaped, &p[2..]),
                None => return false,
            }
        } else if first == '*' {
            // A `*` never stands alone in `PATTERN_SIMPLE_GLOB`; a pattern that
            // starts with one matches nothing (`matchPattern`'s own refusal).
            return false;
        } else {
            (first, &p[1..])
        };
        if after.first() == Some(&'*') {
            let rest = &after[1..];
            if token == '.' {
                // `.*` is any run; the rest of the pattern decides how much.
                return (0..=v.len()).any(|skip| walk(rest, &v[skip..]));
            }
            let mut same = 0;
            while same < v.len() && v[same] == token {
                same += 1;
            }
            return (0..=same).any(|n| walk(rest, &v[n..]));
        }
        if token == '.' {
            return !v.is_empty() && walk(after, &v[1..]);
        }
        v.first() == Some(&token) && walk(after, &v[1..])
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let value: Vec<char> = value.chars().collect();
    walk(&pattern, &value)
}

/// One registered `IIntentReceiver`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiverRecord {
    /// `IIntentReceiver` binder.
    pub receiver: u64,
    /// Owning package (empty when the registering caller did not name one).
    pub package: String,
    /// Authenticated registering UID.
    pub uid: u32,
    /// Sender permission required by the registration.
    pub required_permission: Option<String>,
    /// The `IntentFilter` facts the broadcast is matched on.
    pub filter: ReceiverFilter,
    /// `registerReceiver` flags.
    pub flags: i32,
}

/// One skipped broadcast candidate. Diagnostics stay internal to AMS and
/// never include intent extras.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BroadcastSkipDiagnostic {
    /// Why the candidate was skipped.
    pub reason: String,
    /// Intent action, when present.
    pub action: Option<String>,
    /// Authenticated sender UID.
    pub sender_uid: u32,
    /// Receiver owner UID.
    pub receiver_uid: Option<u32>,
    /// Receiver package.
    pub receiver_package: String,
    /// Manifest receiver class, when applicable.
    pub receiver_class: Option<String>,
    /// Permission that failed the check, when applicable.
    pub permission: Option<String>,
}

/// One published content provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRecord {
    /// `android:authorities`.
    pub authority: String,
    /// Owning package.
    pub package: String,
    /// Provider class.
    pub class: String,
    /// The `IContentProvider` binder the app published (0 when not published).
    pub binder: u64,
    /// `android:initOrder` (higher values initialize first; default 0).
    pub init_order: i32,
}

/// Who asked for a recorded launch (MERGEFIX2).
///
/// The two sides of ADR-0029's launch seam own **different** launches, and a
/// launch must be delivered exactly once:
///
/// * [`LaunchOrigin::Guest`] — the guest's own `startActivity`. The guest's
///   start-activity guard (`LaunchMain`) materialises it in the process that
///   asked (`start-activity-launched`) and adopts the token it minted, exactly
///   as `ActivityThread` would after `scheduleTransaction`; a **primary**
///   process's activity token is a guest `Binder` and is reported back on
///   `activityResumed`/`finishActivity`, so the host must not mint a second one.
/// * [`LaunchOrigin::Host`] — `system_server` as the client: a module firing an
///   `IIntentSender` (the notification shade's row tap), the permission
///   dialog's start, a scripted result. No guest `startActivity` is behind it,
///   so only the host can deliver it (`Peer::take_host_transactions`).
///
/// A **spawned secondary** process is `RAYDOLAUNCH_HOST_SCHEDULES` and waits for
/// the host's transaction for every origin (MPROC7), which is why the filter is
/// per origin *and* per process (see [`AmsState::pending_launch_for_tag`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchOrigin {
    /// The guest asked (`IActivityTaskManager.startActivity…`).
    Guest,
    /// The host asked (a module's `IIntentSender`, the dialog's start).
    Host,
}

/// A `startActivity` the runtime must turn into a real `ClientTransaction`.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingLaunch {
    /// Activity token (`ActivityRecord.token`).
    pub token: u64,
    /// Owning package.
    pub package: String,
    /// Activity class.
    pub class: String,
    /// The resolved intent.
    pub intent: IntentFacts,
    /// Task the activity belongs to.
    pub task_id: i32,
    /// `startActivityForResult` result receiver (`0` when none).
    pub result_to: u64,
    /// `startActivityForResult` request code.
    pub request_code: i32,
    /// The AIDL `resultWho` string (`Activity.requestPermissions` passes
    /// `"@android:requestPermissions:"`; a normal launch passes null), which
    /// `Activity.dispatchActivityResult` uses to route the result.
    pub result_who: Option<String>,
    /// Who asked for this launch (MERGEFIX2): it decides which side delivers it.
    pub origin: LaunchOrigin,
    /// Process tag of the caller (`None` for host-origin launches).
    /// Cross-process launches targeting tag 0 (`caller_tag != Some(0)`) still
    /// need host delivery because tag 0's guest never marshalled them locally.
    pub caller_tag: Option<u32>,
    /// `ActivityRecord.launchedFromUid`: the uid of the process that asked.
    pub launched_from_uid: i32,
    /// `ActivityRecord.mShareIdentity`: `ActivityOptions.setShareIdentityEnabled`.
    pub share_identity: bool,
    /// Saved instance state the relaunched activity restores.
    pub state: Option<Bundle>,
    /// Persistent saved state the relaunched activity restores.
    pub persistent_state: Option<Bundle>,
}

/// The result link of an activity token (`ActivityRecord.resultTo`,
/// `requestCode`, `resultWho`): used by `FLAG_ACTIVITY_FORWARD_RESULT` to
/// transfer a trampoline's result target to the activity it starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultRoute {
    /// The caller activity waiting for the result (`0` when none).
    pub result_to: u64,
    /// `startActivityForResult` request code (`-1` for a plain start).
    pub request_code: i32,
    /// `resultWho` string (AOSP embedded id or permission prefix).
    pub result_who: Option<String>,
}

/// A `bindService` the runtime must deliver to the real `IServiceConnection`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingBind {
    /// The `IServiceConnection` binder.
    pub connection: u64,
    /// Owning package.
    pub package: String,
    /// Service class.
    pub class: String,
    /// The service binder (a real `Binder`; `0` when the service returned null).
    pub binder: u64,
    /// Bound with `Context.BIND_AUTO_CREATE`: only such a bind counts as live work
    /// for the process's idle cleanup (`isServiceNeededLocked`).
    pub auto_create: bool,
}

/// A process the launcher must start (MPROC4 step 3b).
///
/// On a device `ActivityManagerService.startProcessLocked` asks the zygote for a
/// new process as soon as a component resolves to a package that has none. Raydo
/// has no system process, so the resolution path records the request here and
/// the launcher (which owns the processes) drains it and spawns the guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessSpawnRequest {
    /// Package that needs a process (`ApplicationInfo.packageName`).
    pub package: String,
    /// The component that triggered it (`package/class`, class may be empty).
    pub component: String,
    /// Why the process is needed: `startActivity`, `startService`,
    /// `bindService`, `getContentProvider`.
    pub reason: String,
    pub process_name: String,
    pub isolated: bool,
}

/// A broadcast the host originates with optional required receiver permissions.
#[derive(Debug, Clone, PartialEq)]
pub struct HostBroadcast {
    /// The broadcast intent.
    pub intent: IntentFacts,
    /// Permissions every receiving app must hold.
    pub required_permissions: Vec<String>,
}

/// The authenticated sender of one broadcast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BroadcastSender {
    /// The calling uid.
    pub uid: u32,
    /// The validated calling package, or the empty string when unknown.
    pub package: String,
}

impl BroadcastSender {
    /// The identity of a host or system broadcast.
    #[must_use]
    pub fn system() -> Self {
        Self {
            uid: crate::permissions::SYSTEM_UID,
            package: "android".to_string(),
        }
    }
}

const ACTION_CLOSE_SYSTEM_DIALOGS: &str = "android.intent.action.CLOSE_SYSTEM_DIALOGS";

/// The uid of `com.android.shell`.
pub const SHELL_UID: u32 = 2000;

impl From<&raydo_protocol::LaunchIntent> for IntentFacts {
    fn from(intent: &raydo_protocol::LaunchIntent) -> Self {
        use raydo_protocol::ExtraValue;
        Self {
            action: intent.action.clone(),
            data: intent.data.clone(),
            mime_type: intent.mime_type.clone(),
            flags: intent.flags,
            package: intent.package.clone(),
            component: intent
                .component_parts()
                .map(|(package, class)| (package.to_string(), class.to_string())),
            categories: intent.categories.clone(),
            extras: intent
                .extras
                .iter()
                .map(|(key, value)| {
                    let extra = match value {
                        ExtraValue::String(v) => Extra::String(v.clone()),
                        ExtraValue::Int(v) => Extra::Int(*v),
                        ExtraValue::Long(v) => Extra::Long(*v),
                        ExtraValue::Float(v) => Extra::Dynamic(crate::value::DynamicValue::Float(*v)),
                        ExtraValue::Double(v) => Extra::Dynamic(crate::value::DynamicValue::Double(*v)),
                        ExtraValue::Boolean(v) => Extra::Bool(*v),
                        ExtraValue::StringArray(v) => Extra::Strings(v.clone()),
                        ExtraValue::Parcelable(_) => Extra::Present,
                    };
                    (key.clone(), extra)
                })
                .collect(),
            ..Self::default()
        }
    }
}

/// One stored sticky broadcast and its original sender.
#[derive(Debug, Clone, PartialEq)]
pub struct StickyBroadcast {
    /// The stored sticky intent.
    pub intent: IntentFacts,
    /// The sender that wrote the sticky record.
    pub sender: BroadcastSender,
}

/// A broadcast the runtime must deliver to an `IIntentReceiver`.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingReceiver {
    /// `IIntentReceiver` binder.
    pub receiver: u64,
    /// Owning package of the registered receiver.
    pub owner_package: String,
    /// Owning uid of the registered receiver.
    pub owner_uid: u32,
    /// The broadcast intent.
    pub intent: IntentFacts,
    /// The authenticated broadcast sender.
    pub sender: BroadcastSender,
    /// Ordered-broadcast result code.
    pub result_code: i32,
    /// Ordered-broadcast result data.
    pub result_data: Option<String>,
    /// Ordered-broadcast result extras.
    pub result_extras: Option<Bundle>,
    /// `true` when this receiver's delivery is ordered.
    pub ordered: bool,
    /// `true` for the cached sticky intent replayed at registration time.
    pub initial_sticky: bool,
}

impl PendingReceiver {
    /// The `IIntentReceiver.performReceive` delivery for one queued match.
    ///
    /// This is the ART host's side of a broadcast: the `Intent` is written with
    /// the real `android.content.Intent.writeToParcel` layout
    /// ([`crate::parcelable::write_intent`]), the `Bundle extras` parameter is
    /// the null typed-object (`0`), and the transaction is
    /// `IIntentReceiver.performReceive` (code 1, oneway). A host that receives
    /// this frame hands it to the app's `ReceiverDispatcher`, exactly as
    /// `system_server` does.
    pub fn receiver_delivery(&self) -> Result<crate::host::PendingDelivery> {
        let mut data = raydo_parcel::Parcel::new();
        data.write_interface_token("android.content.IIntentReceiver")
            .map_err(ServiceError::Parcel)?;
        // `performReceive(in Intent intent, ...)`: AIDL writes a parcelable as
        // `writeTypedObject` (presence word + `writeToParcel` body, no class
        // name).
        data.write_int32(1);
        crate::parcelable::write_intent(&mut data, &self.intent.to_parcelable())?;
        data.write_int32(self.result_code);
        data.write_string16_opt(self.result_data.as_deref())
            .map_err(ServiceError::Parcel)?;
        match &self.result_extras {
            Some(extras) => {
                data.write_int32(1);
                crate::parcelable::write_bundle(&mut data, Some(extras))?;
            }
            None => {
                data.write_int32(0);
            }
        }
        data.write_int32(i32::from(self.ordered));
        data.write_int32(i32::from(self.initial_sticky));
        data.write_int32(0); // sendingUser is user id 0; performReceive carries no sender fields
        Ok(crate::host::PendingDelivery {
            target: raydo_parcel::BinderId(self.receiver),
            interface: "android.content.IIntentReceiver".to_string(),
            code: 1,
            method: "performReceive".to_string(),
            data,
        })
    }
}

/// `Intent.FLAG_EXCLUDE_STOPPED_PACKAGES`: omit stopped packages from resolution.
pub const FLAG_EXCLUDE_STOPPED_PACKAGES: i32 = 0x0000_0010;

/// `Intent.FLAG_INCLUDE_STOPPED_PACKAGES`: include stopped packages even when
/// the exclude flag is also present.
pub const FLAG_INCLUDE_STOPPED_PACKAGES: i32 = 0x0000_0020;

/// `Intent.FLAG_RECEIVER_REGISTERED_ONLY`: only dynamically registered
/// receivers hear the broadcast; no manifest `<receiver>` is instantiated.
pub const FLAG_RECEIVER_REGISTERED_ONLY: i32 = 0x4000_0000;

/// `Intent.FLAG_RECEIVER_INCLUDE_BACKGROUND`: allow a manifest receiver of an
/// implicit broadcast to run without a foreground process.
pub const FLAG_RECEIVER_INCLUDE_BACKGROUND: i32 = 0x0100_0000;

/// `Intent.FLAG_RECEIVER_EXCLUDE_BACKGROUND`: never start a background process
/// for this broadcast's manifest receivers.
pub const FLAG_RECEIVER_EXCLUDE_BACKGROUND: i32 = 0x0080_0000;

/// `Intent.FLAG_RECEIVER_NO_ABORT`: an ordered receiver's abort is ignored.
pub const FLAG_RECEIVER_NO_ABORT: i32 = 0x0800_0000;

/// A manifest `<receiver>` a broadcast matched, which the **owning app
/// process** has to instantiate (`ActivityThread.handleReceiver`).
///
/// Stock `BroadcastQueue` copies the broadcast intent, sets the receiver's
/// component on the copy, resolves the package's `ActivityInfo` and asks that
/// process's `IApplicationThread.scheduleReceiver` to run it. Raydo's host has
/// no Java, so the same request is a `PendingDelivery`; a match with no running
/// process in its package is reported, never fabricated (a device would start
/// the process, which is the launcher's decision, not this host's).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingManifestReceiver {
    /// Owning package (`ActivityInfo.packageName`).
    pub package: String,
    /// Owning uid of the receiver package.
    pub owner_uid: u32,
    /// Fully-qualified receiver class (`ActivityInfo.name`).
    pub class: String,
    /// The broadcast intent (the host sets the component on a copy).
    pub intent: IntentFacts,
    /// The authenticated broadcast sender.
    pub sender: BroadcastSender,
    /// Whether manifest delivery may disclose the sender identity.
    pub share_identity: bool,
    /// Ordered-broadcast result code.
    pub result_code: i32,
    /// Ordered-broadcast result data.
    pub result_data: Option<String>,
    /// Ordered-broadcast result extras.
    pub result_extras: Option<Bundle>,
    /// `true` when this receiver's delivery is ordered.
    pub ordered: bool,
}

/// One receiver waiting its turn in an ordered broadcast.
#[derive(Debug, Clone, PartialEq)]
pub enum OrderedReceiverTarget {
    /// A registered `IIntentReceiver`.
    Dynamic(PendingReceiver),
    /// A manifest `<receiver>`.
    Manifest(PendingManifestReceiver),
}

/// The process that owns one receiver: its `IApplicationThread` when known,
/// else its uid (manifest receivers always use the uid).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OrderedProcess {
    app_thread: u64,
    uid: u32,
}

impl OrderedProcess {
    fn same_process(self, other: Self) -> bool {
        if self.app_thread != 0 && other.app_thread != 0 {
            self.app_thread == other.app_thread
        } else {
            self.uid != 0 && self.uid == other.uid
        }
    }
}

/// `BroadcastConstants.DEFAULT_TIMEOUT` (AOSP treats a receiver that does not
/// call `finishReceiver` within this time as timed out).
pub const ORDERED_BROADCAST_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(10);

/// `ActivityManagerService.BROADCAST_BG_TIMEOUT`: the time that a manifest receiver
/// of an unordered broadcast without `FLAG_RECEIVER_FOREGROUND` has.
pub const BACKGROUND_BROADCAST_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(60);

/// `Intent.FLAG_RECEIVER_FOREGROUND`.
const FLAG_RECEIVER_FOREGROUND: i32 = 0x1000_0000;

/// One broadcast in flight whose receivers call `finishReceiver`: an ordered
/// broadcast, or one manifest receiver of an unordered broadcast.
///
/// `BroadcastRecord.isAssumedDelivered` is true only for a registered receiver of an
/// unordered broadcast. A manifest receiver always finishes, so its process has no
/// other delivery until then. The finish names only the process, so two deliveries
/// at a time would mix up their results.
#[derive(Debug, Clone, PartialEq)]
pub struct OrderedBroadcastRecord {
    /// `false` for a manifest receiver of an unordered broadcast.
    pub ordered: bool,
    /// Receivers still to be delivered, in priority order.
    pub targets: std::collections::VecDeque<OrderedReceiverTarget>,
    /// The binder of the currently delivered dynamic receiver (`0` for manifest).
    pub current_receiver: u64,
    /// The `IApplicationThread` binder of the currently delivered receiver's
    /// process, as passed to `registerReceiver` (`0` when unknown).
    pub current_app_thread: u64,
    /// Owning uid of the current receiver.
    pub current_uid: u32,
    /// Deadline of the current receiver's delivery (`None` while queued).
    pub delivery_deadline: Option<std::time::Instant>,
    /// Broadcast intent.
    pub intent: IntentFacts,
    /// Current result code.
    pub result_code: i32,
    /// Current result data.
    pub result_data: Option<String>,
    /// Current result extras.
    pub result_extras: Option<Bundle>,
    /// Receiver that gets the final result (`0`: none).
    pub finished_receiver: u64,
    /// Authenticated sender.
    pub sender: BroadcastSender,
    /// Whether the final receiver may see the sender identity.
    pub share_identity: bool,
    /// `Intent.FLAG_RECEIVER_NO_ABORT`.
    pub no_abort: bool,
}

/// One activity result queued by an `Activity.createPendingResult` sender.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingActivityResult {
    /// Target activity token.
    pub target: u64,
    /// `resultWho`.
    pub who: Option<String>,
    /// Request code.
    pub request_code: i32,
    /// Result code.
    pub result_code: i32,
    /// Result data intent.
    pub data: Option<IntentFacts>,
}

/// The AMS state machine.
#[derive(Debug, Default)]
pub struct AmsState {
    /// Installed manifests.
    pub manifests: ManifestDb,
    /// Tasks (back stacks).
    pub tasks: Vec<Task>,
    /// Finished document tasks retained in recents (`autoRemoveRecents=false`).
    pub retained_tasks: Vec<Task>,
    /// Active tasks trimmed from recents by a task's `maxRecents` budget.
    pub hidden_recents: BTreeSet<i32>,
    /// Last activity/fronting sequence for each task, used to order recents.
    task_recency: BTreeMap<i32, u64>,
    /// Next recency sequence.
    next_recency: u64,
    /// Activity records.
    pub activities: Vec<ActivityEntry>,
    /// Started/bound services, keyed by `package/class`.
    pub services: BTreeMap<String, ServiceRecord>,
    /// Dynamically registered receivers.
    pub receivers: Vec<ReceiverRecord>,
    /// `IApplicationThread` binder each dynamic `IIntentReceiver` was
    /// registered from, keyed by its receiver binder.
    receiver_callers: BTreeMap<u64, u64>,
    pub sticky_broadcasts: BTreeMap<Option<String>, Vec<StickyBroadcast>>,
    /// Published providers, keyed by authority.
    pub providers: BTreeMap<String, ProviderRecord>,
    /// Pending launches for the runtime to materialise.
    pub pending_launches: Vec<PendingLaunch>,
    /// Launch facts of each activity token in the task stack, kept so a
    /// process that dies while its task records survive can be restarted.
    pub launch_facts: BTreeMap<u64, PendingLaunch>,
    /// Result routes of activities (`FLAG_ACTIVITY_FORWARD_RESULT`).
    pub result_routes: BTreeMap<u64, ResultRoute>,
    /// Activities whose `result_to` was cleared by result forwarding and that
    /// the ATMS record must clear in step.
    pub(crate) result_clears: Vec<u64>,
    /// Pending `IServiceConnection.connected` deliveries.
    pub pending_binds: Vec<PendingBind>,
    /// Pending `IIntentReceiver.performReceive` deliveries.
    pub pending_receivers: Vec<PendingReceiver>,
    /// Manifest receivers that matched: the owning process instantiates the
    /// class (`IApplicationThread.scheduleReceiver`), it is not an
    /// `IIntentReceiver` delivery.
    pub pending_manifest_receivers: Vec<PendingManifestReceiver>,
    /// Internal skip diagnostics for policy-filtered broadcast candidates.
    pub broadcast_skips: Vec<BroadcastSkipDiagnostic>,
    /// Ordered broadcasts waiting for receivers to call `finishReceiver`.
    pub ordered_broadcasts: Vec<OrderedBroadcastRecord>,
    /// Broadcasts waiting for their next receiver's process to finish its active
    /// receiver.
    pending_ordered_broadcasts: Vec<OrderedBroadcastRecord>,
    /// Activity results queued by `Activity.createPendingResult` senders.
    pub pending_activity_results: Vec<PendingActivityResult>,
    /// The image's protected-broadcast list, or why it cannot be read, resolved
    /// on the Session's first check that needs it.
    protected_broadcasts:
        std::sync::OnceLock<std::result::Result<&'static BTreeSet<String>, String>>,
    /// The session's one runtime-permission table (MODNOTIF2). Only the
    /// permission-controller request path in [`dispatch`] reads it; `None` in a
    /// bare unit-test state, where a request resolves as unsupported.
    pub runtime_permissions:
        Option<std::sync::Arc<std::sync::Mutex<crate::permissions::PermissionStore>>>,
    /// `am instrument` runs from the shell, whose permissions cover its process.
    pub instrumented: bool,
    /// The session's package-manager state, for component enabled settings.
    pub pms: Option<std::sync::Arc<std::sync::Mutex<crate::pms::PmsState>>>,
    /// The session's shared AppOps state, for broadcast `appOp` checks.
    pub appops: Option<std::sync::Arc<std::sync::Mutex<crate::declared::AppOpsState>>>,
    /// Next task id.
    next_task_id: i32,
    /// Next activity token.
    next_token: u64,
    /// Last `onNewIntent` records (evidence).
    pub new_intents: Vec<(u64, IntentFacts)>,
    /// MPROC1: the session's intent **capture target**. `Some` in a session
    /// (set by the standard registry); `None` in a bare state machine, where an
    /// unresolvable intent stays the structured `START_NOT_FOUND`.
    pub intents: Option<std::sync::Arc<std::sync::Mutex<crate::intents::IntentState>>>,
    /// v0.6.1: on-demand capability prompts recorded when an app hits an
    /// unhandled `android.settings.*` intent or an external intent is captured.
    pub prompts:
        Option<std::sync::Arc<std::sync::Mutex<crate::capability_prompts::CapabilityPromptState>>>,
    /// W53/WV3: `IActivityManager.addPackageDependency` records, i.e. the
    /// packages the calling guest process declared it depends on. On a device
    /// this is `ProcessRecord.pkgDeps` — the set AMS consults when a package is
    /// updated or removed, which is exactly why `WebViewFactory` registers
    /// `com.android.webview` before it reads that package's `PackageInfo` ("so
    /// that we will be killed if the package info goes out-of-date",
    /// `WebViewFactory.java:459`). Raydo has one guest process per session and
    /// does not uninstall packages while it runs, so the set is session state:
    /// recorded, never fabricated, and readable as evidence. Sorted, so the
    /// recorded order is deterministic.
    pub package_dependencies: BTreeSet<String>,
    /// `PendingIntent` senders: the `mIntentSenderRecords` map, addressed by the
    /// pool of `IIntentSender` binders `registry::install` registers
    /// (MODNOTIF4).
    pub intent_senders: crate::pending_intent::SenderTable,
    /// Pending `IResultReceiver.send` deliveries for cancelled senders.
    pub pending_intent_deliveries: Vec<crate::host::PendingDelivery>,
    /// MPROC7: `onNewIntent` deliveries the host still owes a process
    /// (`FLAG_ACTIVITY_SINGLE_TOP` to an activity that is already the top).
    pub pending_new_intents: Vec<(u64, IntentFacts)>,
    /// Tokens of existing paused/stopped activities that must be brought to the
    /// front (`ResumeActivityItem`) by a `NEW_TASK` / task-switch start.
    pub pending_resumes: Vec<u64>,
    /// User-leaving flag for each token in `pending_resumes`, from the
    /// `FLAG_ACTIVITY_NO_USER_ACTION` bit of the start that resumed it.
    pub pending_resume_user_leaving: BTreeMap<u64, bool>,
    /// Activities a `NEW_TASK | CLEAR_TASK` start removed from their task, bottom
    /// to top, that the ATMS still has to pause and destroy in the guest.
    pub pending_finishes: Vec<u64>,
    /// The activities of `pending_finishes` that a clear-top start removed. The
    /// resumed one is destroyed after its successor resumes, as on stock.
    pub(crate) cleared_by_top: BTreeSet<u64>,
    /// Requests that end with `RESULT_CANCELED` because of a start.
    pub(crate) cancelled_results: Vec<ResultRoute>,
    /// The intent the session's first activity was launched with (`None`: the
    /// stock launcher intent).
    pub primary_launch_intent: Option<IntentFacts>,
    /// MPROC4 step 3b: components that resolved to a package the service layer
    /// cannot run by itself. The launcher drains them and spawns the guest; a
    /// request names only what was resolved, never a pid, a tag or a command
    /// line (those belong to the launcher).
    pub spawn_requests: Vec<ProcessSpawnRequest>,
    /// MPROC8: the guest-initiated cross-process bind table (AOSP
    /// `ActiveServices`). Empty and inert until the session has real app
    /// processes, which the launcher states
    /// ([`crate::host::ServiceHost::set_host_side_services`]).
    pub host_services: crate::service_bind::HostServices,
    pub alarm: Option<std::sync::Arc<std::sync::Mutex<crate::alarm_manager::AlarmState>>>,
    /// Job scheduler state, for force-stop cleanup.
    pub jobs: Option<std::sync::Arc<std::sync::Mutex<crate::job_scheduler::JobState>>>,
    /// Core notification state, for force-stop cleanup.
    pub notification:
        Option<std::sync::Arc<std::sync::Mutex<crate::declared::NotificationState>>>,
    /// Attached notifications-module store, for force-stop cleanup.
    pub notification_store:
        Option<std::sync::Arc<std::sync::Mutex<crate::modules::notifications::NotificationStore>>>,
    /// Shortcut service state, for force-stop cleanup.
    pub shortcuts: Option<std::sync::Arc<std::sync::Mutex<crate::extras::ShortcutState>>>,
    /// Packages currently in the stopped state (`ApplicationInfo.FLAG_STOPPED`).
    pub stopped_packages: BTreeSet<String>,
    /// Persistent device-idle (battery optimization) allowlist packages.
    pub device_idle_whitelist: BTreeSet<String>,
    /// Temporary device-idle allowlist entries, keyed by package with expiry.
    pub device_idle_temp_whitelist: BTreeMap<String, std::time::Instant>,
    /// Active process state summaries (`AppExitInfoTracker.mActiveAppStateSummary`),
    /// keyed by calling uid and pid.
    pub process_state_summaries: BTreeMap<(u32, i32), Option<Vec<u8>>>,
}

/// `ActivityManagerService.MAX_STATE_DATA_SIZE`.
const MAX_STATE_DATA_SIZE: usize = 128;

impl AmsState {
    /// New empty state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_task_id: 1,
            next_token: 0x1000_0000,
            runtime_permissions: None,
            instrumented: false,
            pms: None,
            ..Self::default()
        }
    }

    /// Whether `package` is in the force-stopped state.
    #[must_use]
    pub fn is_package_stopped(&self, package: &str) -> bool {
        if self.stopped_packages.contains(package) {
            return true;
        }
        self.pms.as_ref().is_some_and(|pms| {
            pms.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_package_stopped(package)
        })
    }

    /// Clear the stopped state for `package` when a component starts or its
    /// process starts.
    pub fn clear_package_stopped(&mut self, package: &str) {
        self.stopped_packages.remove(package);
        if let Some(pms) = self.pms.as_ref() {
            pms.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .set_package_stopped(package, false);
        }
    }

    /// Whether `package` is on the persistent or a live temporary device-idle
    /// allowlist right now.
    #[must_use]
    pub fn package_on_device_idle_allowlist(
        &self,
        package: &str,
        now: std::time::Instant,
    ) -> bool {
        self.device_idle_whitelist.contains(package)
            || self
                .device_idle_temp_whitelist
                .get(package)
                .is_some_and(|expiry| *expiry > now)
    }

    /// Add or remove `package` from the persistent device-idle allowlist.
    pub fn set_device_idle_whitelist(&mut self, package: &str, enabled: bool) {
        if package.is_empty() {
            return;
        }
        if enabled {
            self.device_idle_whitelist.insert(package.to_string());
        } else {
            self.device_idle_whitelist.remove(package);
        }
    }

    /// Add `package` to the temporary allowlist for `duration`, or remove it
    /// when `remove` is true.
    pub fn set_device_idle_temp_whitelist(
        &mut self,
        package: &str,
        duration: Option<std::time::Duration>,
        remove: bool,
    ) {
        if package.is_empty() {
            return;
        }
        if remove {
            self.device_idle_temp_whitelist.remove(package);
        } else {
            let duration = duration.unwrap_or_else(|| std::time::Duration::from_secs(600));
            self.device_idle_temp_whitelist
                .insert(package.to_string(), std::time::Instant::now() + duration);
        }
    }

    /// Mark `package` stopped and remove its tasks, services, receivers,
    /// providers and queued work. Returns the receiver binders that were
    /// removed so the caller can release their host references.
    pub fn force_stop_package(&mut self, package: &str) -> Vec<u64> {
        if package.is_empty() {
            return Vec::new();
        }
        self.stopped_packages.insert(package.to_string());
        if let Some(pms) = self.pms.as_ref() {
            pms.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .set_package_stopped(package, true);
        }
        let tokens: BTreeSet<u64> = self
            .activities
            .iter()
            .filter(|activity| activity.package == package)
            .map(|activity| activity.token)
            .collect();
        self.activities
            .retain(|activity| activity.package != package);
        for task in &mut self.tasks {
            task.activities.retain(|token| !tokens.contains(token));
        }
        let is_target_task = |task: &Task| {
            task.root.as_ref().is_some_and(|root| root.package == package)
                || task.base_intent.as_ref().is_some_and(|intent| {
                    intent
                        .component
                        .as_ref()
                        .is_some_and(|(task_package, _)| task_package == package)
                })
        };
        let (removed_tasks, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.tasks)
            .into_iter()
            .partition(|task| task.activities.is_empty() || is_target_task(task));
        self.tasks = kept;
        let (removed_retained, kept_retained): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.retained_tasks)
                .into_iter()
                .partition(|task| task.activities.is_empty() || is_target_task(task));
        self.retained_tasks = kept_retained;
        for task in removed_tasks.into_iter().chain(removed_retained) {
            self.task_recency.remove(&task.id);
            self.hidden_recents.remove(&task.id);
        }
        self.pending_launches
            .retain(|launch| launch.package != package && !tokens.contains(&launch.token));
        self.launch_facts
            .retain(|token, facts| !tokens.contains(token) && facts.package != package);
        self.result_routes
            .retain(|token, route| !tokens.contains(token) && !tokens.contains(&route.result_to));
        self.pending_finishes
            .retain(|token| !tokens.contains(token));
        self.cleared_by_top
            .retain(|token| !tokens.contains(token));
        self.pending_resumes
            .retain(|token| !tokens.contains(token));
        self.pending_resume_user_leaving
            .retain(|token, _| !tokens.contains(token));
        self.pending_new_intents
            .retain(|(token, _)| !tokens.contains(token));
        self.pending_activity_results
            .retain(|result| !tokens.contains(&result.target));
        self.pending_binds.retain(|bind| bind.package != package);
        self.pending_manifest_receivers
            .retain(|receiver| receiver.package != package);
        let owner_uid = self.package_uid(package);
        let removed_receivers: BTreeSet<u64> = self
            .receivers
            .iter()
            .filter(|receiver| {
                receiver.package == package || (owner_uid != 0 && receiver.uid == owner_uid)
            })
            .map(|receiver| receiver.receiver)
            .collect();
        self.receivers
            .retain(|receiver| !removed_receivers.contains(&receiver.receiver));
        self.receiver_callers
            .retain(|receiver, _| !removed_receivers.contains(receiver));
        self.pending_receivers
            .retain(|receiver| !removed_receivers.contains(&receiver.receiver));
        self.process_died(None, (owner_uid != 0).then_some(owner_uid));
        for record in &mut self.ordered_broadcasts {
            record.targets.retain(|target| match target {
                OrderedReceiverTarget::Dynamic(receiver) => receiver.owner_package != package,
                OrderedReceiverTarget::Manifest(receiver) => receiver.package != package,
            });
        }
        self.ordered_broadcasts.retain(|record| {
            !(record.intent.component.as_ref().is_some_and(|(target, _)| target == package))
        });
        self.services.retain(|key, service| {
            !(service.package == package || key.starts_with(&format!("{package}/")))
        });
        self.providers.retain(|_, provider| provider.package != package);
        self.spawn_requests
            .retain(|request| request.package != package);
        self.host_services.force_stop_package(package);
        if let Some(alarm) = self.alarm.as_ref() {
            alarm
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove_matching_package(Some(package));
        }
        if let Some(jobs) = self.jobs.as_ref() {
            jobs.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .cancel_matching_package(Some(package));
        }
        if let Some(notification) = self.notification.as_ref() {
            notification
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .posted
                .retain(|(posted_package, _)| posted_package != package);
        }
        if let Some(store) = self.notification_store.as_ref() {
            store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .cancel_all(package);
        }
        if let Some(shortcuts) = self.shortcuts.as_ref() {
            shortcuts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove_package(package);
        }
        removed_receivers.into_iter().collect()
    }

    fn package_uid(&self, package: &str) -> u32 {
        if let Some(store) = self.runtime_permissions.as_ref() {
            if let Some(uid) = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .uid_for_package(package)
            {
                return uid;
            }
        }
        if let Some(record) = self.manifests.package(package) {
            if let Ok(uid) = u32::try_from(record.uid) {
                return uid;
            }
        }
        self.pms
            .as_ref()
            .and_then(|pms| {
                pms.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .lookup(Some(package))
                    .and_then(|record| u32::try_from(record.app.uid).ok())
            })
            .unwrap_or(0)
    }

    pub(crate) fn package_for_uid(&self, uid: u32) -> Option<String> {
        if let Some(store) = self.runtime_permissions.as_ref() {
            let store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let signed = i32::try_from(uid).ok();
            if signed.is_some_and(|owner| {
                store
                    .uid_grants
                    .iter()
                    .any(|(entry_uid, _, _)| *entry_uid == owner)
            }) {
                return store.package_for_uid(uid);
            }
        }
        let mut packages = BTreeSet::new();
        for record in &self.manifests.packages {
            if u32::try_from(record.uid).ok() == Some(uid) {
                packages.insert(record.package.clone());
            }
        }
        if packages.len() == 1 {
            packages.into_iter().next()
        } else {
            None
        }
    }

    /// Whether `uid` resolves implicit intents only to exported components
    /// (`IMPLICIT_INTENTS_ONLY_MATCH_EXPORTED_COMPONENTS`, enabled for
    /// targetSdk 34+ apps).
    fn caller_filters_non_exported_activities(&self) -> bool {
        let uid = raydo_parcel::calling_uid();
        let app_id = uid % 100_000;
        if app_id == 0 || app_id == crate::permissions::SYSTEM_UID {
            return false;
        }
        self.package_for_uid(uid)
            .and_then(|package| self.manifests.package(&package).map(|record| record.target_sdk))
            .flatten()
            .is_some_and(|sdk| sdk >= 34)
    }

    pub(crate) fn receiver_allowed_app_op(&self, code: i32, uid: u32, package: &str) -> bool {
        let Some(appops) = self.appops.as_ref() else {
            return true;
        };
        let store = self
            .runtime_permissions
            .as_ref()
            .map(|store| store.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let state = appops
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::declared::receiver_app_op_allowed(&state, code, uid, package, store.as_deref())
    }

    fn sender_for_uid(&self, uid: u32) -> BroadcastSender {
        if caller_is_system(uid) {
            return BroadcastSender::system();
        }
        BroadcastSender {
            uid,
            package: self.package_for_uid(uid).unwrap_or_default(),
        }
    }

    pub(crate) fn package_matches_uid(&self, package: &str, uid: u32) -> bool {
        let target_app_id = uid % 100_000;
        if let Some(store) = self.runtime_permissions.as_ref() {
            let store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if store
                .uid_grants
                .iter()
                .any(|(_, name, _)| name == package)
            {
                return store
                    .uid_for_package(package)
                    .is_some_and(|mapped| mapped % 100_000 == target_app_id);
            }
        }
        let mut uids = BTreeSet::new();
        for record in &self.manifests.packages {
            if record.package == package {
                match u32::try_from(record.uid) {
                    Ok(mapped) => {
                        uids.insert(mapped);
                    }
                    Err(_) => return false,
                }
            }
        }
        uids.len() == 1
            && uids
                .iter()
                .next()
                .is_some_and(|mapped| mapped % 100_000 == target_app_id)
    }

    fn component_permission(
        &self,
        permission: Option<&str>,
        uid: u32,
        owning_uid: Option<u32>,
        exported: bool,
    ) -> i32 {
        if let Some(store) = self.runtime_permissions.clone() {
            let store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.check_component_permission(permission, uid, owning_uid, exported)
        } else {
            crate::permissions::PermissionStore::default()
                .check_component_permission(permission, uid, owning_uid, exported)
        }
    }

    /// The image's protected-broadcast list. When it cannot be read, the first
    /// call prints the Session's one [`Self::protected_broadcast_warning`].
    fn framework_protected_broadcasts(&self) -> Option<&'static BTreeSet<String>> {
        let mut first = false;
        let list = self.protected_broadcasts.get_or_init(|| {
            first = true;
            framework_protected_broadcasts()
        });
        if first {
            if let Some(warning) = self.protected_broadcast_warning() {
                eprintln!("RAYDOAMS warning {warning}");
            }
        }
        list.as_ref().ok().copied()
    }

    /// The structured warning of a Session whose protected-broadcast checks fell
    /// back to [`PROTECTED_BROADCAST_ACTIONS`]; `None` when the image's list was
    /// read or no check needed it.
    #[must_use]
    pub fn protected_broadcast_warning(&self) -> Option<serde_json::Value> {
        let reason = self.protected_broadcasts.get()?.as_ref().err()?;
        Some(serde_json::json!({
            "code": "PROTECTED_BROADCAST_LIST_UNAVAILABLE",
            "reason": reason,
            "builtin_actions": PROTECTED_BROADCAST_ACTIONS.len(),
            "effect": "only the built-in protected broadcasts are refused for an app sender, and a receiver registered without RECEIVER_EXPORTED or RECEIVER_NOT_EXPORTED is not refused",
        }))
    }

    /// `ActivityManagerService.broadcastIntentLocked`: only system code may send a
    /// `<protected-broadcast>` of the framework manifest.
    fn enforce_protected_broadcast(
        &self,
        intent: &IntentFacts,
        sender: &BroadcastSender,
    ) -> Result<()> {
        let Some(action) = intent.action.as_deref() else {
            return Ok(());
        };
        if caller_is_system(sender.uid) {
            return Ok(());
        }
        if !PROTECTED_BROADCAST_ACTIONS.contains(&action)
            && !self
                .framework_protected_broadcasts()
                .is_some_and(|list| list.contains(action))
        {
            return Ok(());
        }
        Err(ServiceError::Android {
            code: crate::exception::EX_SECURITY,
            message: format!(
                "Permission Denial: not allowed to send broadcast {action} from pid={}, uid={}",
                raydo_parcel::calling_pid(),
                sender.uid
            ),
        })
    }

    /// `ActivityTaskManagerService.checkCanCloseSystemDialogs`: `Ok(false)` is a
    /// silently dropped request, which is what an app below target SDK 31 gets.
    fn check_can_close_system_dialogs(&self, sender: &BroadcastSender) -> Result<bool> {
        const PERMISSION: &str = "android.permission.BROADCAST_CLOSE_SYSTEM_DIALOGS";
        if caller_is_system(sender.uid)
            || self.instrumented
            || self.runtime_permissions.as_ref().is_some_and(|store| {
                store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .check_uid_permission(sender.uid, PERMISSION)
                    == crate::permissions::PERMISSION_GRANTED
            })
        {
            return Ok(true);
        }
        let target_sdk = self
            .manifests
            .package(&sender.package)
            .and_then(|record| record.target_sdk)
            .unwrap_or(0);
        if target_sdk < 31 {
            return Ok(false);
        }
        Err(ServiceError::android(
            crate::exception::EX_SECURITY,
            format!(
                "Permission Denial: {ACTION_CLOSE_SYSTEM_DIALOGS} broadcast from {} (pid={}, uid={}) requires {PERMISSION}.",
                sender.package,
                raydo_parcel::calling_pid(),
                sender.uid
            ),
        ))
    }

    fn validate_dynamic_registration(
        &self,
        uid: u32,
        package: &str,
        filter: &ReceiverFilter,
        flags: i32,
        receiver_is_null: bool,
    ) -> Result<()> {
        if crate::permissions::is_isolated_uid(uid) {
            return Err(ServiceError::Android {
                code: crate::exception::EX_SECURITY,
                message: format!("Permission Denial: registerReceiver from isolated uid {uid}"),
            });
        }
        if !receiver_is_null
            && !caller_is_system(uid)
            && package != "android"
            && !self.package_matches_uid(package, uid)
        {
            return Err(ServiceError::Android {
                code: crate::exception::EX_SECURITY,
                message: format!(
                    "Permission Denial: package {package} does not belong to uid {uid}"
                ),
            });
        }
        let explicit_export_state = flags & (RECEIVER_EXPORTED | RECEIVER_NOT_EXPORTED);
        if explicit_export_state == (RECEIVER_EXPORTED | RECEIVER_NOT_EXPORTED) {
            return Err(ServiceError::Android {
                code: crate::exception::EX_ILLEGAL_ARGUMENT,
                message: "Receiver can't specify both RECEIVER_EXPORTED and RECEIVER_NOT_EXPORTEDflag"
                    .into(),
            });
        }
        let change_applies = self
            .manifests
            .package(package)
            .and_then(|record| record.target_sdk)
            .is_some_and(|sdk| sdk >= 34);
        if change_applies
            && flags & RECEIVER_VISIBLE_TO_INSTANT_APPS != 0
            && flags & RECEIVER_NOT_EXPORTED != 0
        {
            return Err(ServiceError::Android {
                code: crate::exception::EX_ILLEGAL_ARGUMENT,
                message: "Receiver can't specify both RECEIVER_VISIBLE_TO_INSTANT_APPS and RECEIVER_NOT_EXPORTED flag"
                    .into(),
            });
        }
        if !receiver_is_null && explicit_export_state == 0 && change_applies {
            if let Some(protected) = self.framework_protected_broadcasts() {
                let only_protected = filter
                    .actions
                    .iter()
                    .all(|action| protected.contains(action));
                if !only_protected {
                    return Err(ServiceError::Android {
                        code: crate::exception::EX_SECURITY,
                        message: format!(
                            "{package}: One of RECEIVER_EXPORTED or RECEIVER_NOT_EXPORTED should be specified when a receiver isn't being registered exclusively for system broadcasts"
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    /// The first of the sender's `requiredPermissions` the receiving uid does
    /// not hold (`BroadcastSkipPolicy`: every one must be granted).
    fn missing_receiver_permission<'a>(
        &self,
        receiver_uid: u32,
        required: &'a [String],
    ) -> Option<&'a String> {
        required.iter().find(|permission| {
            // No app can hold a permission named ""; `component_permission`
            // would read it as "no permission needed".
            (permission.is_empty() && !caller_is_system(receiver_uid))
                || self.component_permission(Some(permission.as_str()), receiver_uid, None, true)
                    != crate::permissions::PERMISSION_GRANTED
        })
    }

    fn skip_dynamic_receiver(
        &mut self,
        receiver: &ReceiverRecord,
        sender: &BroadcastSender,
        action: Option<&str>,
        required_permissions: &[String],
        excluded_permissions: &[String],
        app_op: Option<i32>,
        implicit_export_required: bool,
    ) -> bool {
        let permission = receiver.required_permission.as_deref();
        if self.component_permission(permission, sender.uid, None, true)
            != crate::permissions::PERMISSION_GRANTED
        {
            self.broadcast_skips.push(BroadcastSkipDiagnostic {
                reason: if permission.is_some() {
                    "required sender permission".to_string()
                } else if crate::permissions::is_isolated_uid(sender.uid) {
                    "isolated sender".to_string()
                } else {
                    "sender not allowed".to_string()
                },
                action: action.map(str::to_string),
                sender_uid: sender.uid,
                receiver_uid: Some(receiver.uid),
                receiver_package: receiver.package.clone(),
                receiver_class: None,
                permission: permission.map(str::to_string),
            });
            return true;
        }
        if implicit_export_required && !receiver_exported(receiver.flags) {
            self.broadcast_skips.push(BroadcastSkipDiagnostic {
                reason: "implicit broadcast to non-exported receiver".to_string(),
                action: action.map(str::to_string),
                sender_uid: sender.uid,
                receiver_uid: Some(receiver.uid),
                receiver_package: receiver.package.clone(),
                receiver_class: None,
                permission: None,
            });
            return true;
        }
        if self.component_permission(
            None,
            sender.uid,
            Some(receiver.uid),
            receiver_exported(receiver.flags),
        ) != crate::permissions::PERMISSION_GRANTED
        {
            self.broadcast_skips.push(BroadcastSkipDiagnostic {
                reason: if crate::permissions::is_isolated_uid(sender.uid) {
                    "isolated sender".to_string()
                } else {
                    "not exported".to_string()
                },
                action: action.map(str::to_string),
                sender_uid: sender.uid,
                receiver_uid: Some(receiver.uid),
                receiver_package: receiver.package.clone(),
                receiver_class: None,
                permission: None,
            });
            return true;
        }
        if let Some(missing) = self.missing_receiver_permission(receiver.uid, required_permissions)
        {
            self.broadcast_skips.push(BroadcastSkipDiagnostic {
                reason: "required receiver permission".to_string(),
                action: action.map(str::to_string),
                sender_uid: sender.uid,
                receiver_uid: Some(receiver.uid),
                receiver_package: receiver.package.clone(),
                receiver_class: None,
                permission: Some(missing.clone()),
            });
            return true;
        }
        if let Some(code) = app_op {
            if !self.receiver_allowed_app_op(code, receiver.uid, &receiver.package) {
                self.broadcast_skips.push(BroadcastSkipDiagnostic {
                    reason: format!("receiver app op {code} denied"),
                    action: action.map(str::to_string),
                    sender_uid: sender.uid,
                    receiver_uid: Some(receiver.uid),
                    receiver_package: receiver.package.clone(),
                    receiver_class: None,
                    permission: None,
                });
                return true;
            }
        }
        if let Some(excluded) = excluded_permissions.iter().find(|permission| {
            self.component_permission(Some(permission.as_str()), receiver.uid, None, true)
                == crate::permissions::PERMISSION_GRANTED
        }) {
            self.broadcast_skips.push(BroadcastSkipDiagnostic {
                reason: format!("excluded receiver permission {excluded}"),
                action: action.map(str::to_string),
                sender_uid: sender.uid,
                receiver_uid: Some(receiver.uid),
                receiver_package: receiver.package.clone(),
                receiver_class: None,
                permission: Some(excluded.clone()),
            });
            return true;
        }
        false
    }

    /// AOSP `BroadcastSkipPolicy.isSignaturePerm`: the sender's required
    /// receiver permissions are non-empty and every one is a pure signature
    /// permission. Unknown or non-signature permissions do not qualify.
    fn required_permissions_are_signature(&self, permissions: &[String]) -> bool {
        if permissions.is_empty() {
            return false;
        }
        let store = self.runtime_permissions.as_ref().map(|store| {
            store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        permissions.iter().all(|permission| {
            let level = match store.as_deref() {
                Some(store) => store.permission_protection_level(permission),
                None => crate::permission_catalog::platform_protection_level(permission),
            };
            level.is_some_and(|level| (level & (0x0f | 0x10)) == 0x2)
        })
    }

    fn skip_manifest_receiver(
        &mut self,
        component: &DeclaredComponent,
        sender: &BroadcastSender,
        action: Option<&str>,
        required_permissions: &[String],
        excluded_permissions: &[String],
        app_op: Option<i32>,
        implicit_export_required: bool,
        disallow_background_start: bool,
    ) -> bool {
        let owner_uid = self
            .manifests
            .package(&component.package)
            .and_then(|record| u32::try_from(record.uid).ok());
        let Some(owner_uid) = owner_uid else {
            self.broadcast_skips.push(BroadcastSkipDiagnostic {
                reason: "unknown receiver owner".to_string(),
                action: action.map(str::to_string),
                sender_uid: sender.uid,
                receiver_uid: None,
                receiver_package: component.package.clone(),
                receiver_class: Some(component.class.clone()),
                permission: component.permission.clone(),
            });
            return true;
        };
        if let Some(pms) = &self.pms {
            let enabled = pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_component_enabled(&component.package, &component.class);
            if !enabled {
                self.broadcast_skips.push(BroadcastSkipDiagnostic {
                    reason: "component disabled".to_string(),
                    action: action.map(str::to_string),
                    sender_uid: sender.uid,
                    receiver_uid: Some(owner_uid),
                    receiver_package: component.package.clone(),
                    receiver_class: Some(component.class.clone()),
                    permission: component.permission.clone(),
                });
                return true;
            }
        }
        if implicit_export_required && !component.exported {
            self.broadcast_skips.push(BroadcastSkipDiagnostic {
                reason: "implicit broadcast to non-exported receiver".to_string(),
                action: action.map(str::to_string),
                sender_uid: sender.uid,
                receiver_uid: Some(owner_uid),
                receiver_package: component.package.clone(),
                receiver_class: Some(component.class.clone()),
                permission: None,
            });
            return true;
        }
        if self.component_permission(
            component.permission.as_deref(),
            sender.uid,
            Some(owner_uid),
            component.exported,
        ) != crate::permissions::PERMISSION_GRANTED
        {
            let reason = if crate::permissions::is_isolated_uid(sender.uid) {
                "isolated sender".to_string()
            } else if !component.exported {
                "not exported".to_string()
            } else if let Some(permission) = component.permission.as_deref() {
                format!("requires {permission}")
            } else {
                "sender not allowed".to_string()
            };
            self.broadcast_skips.push(BroadcastSkipDiagnostic {
                reason,
                action: action.map(str::to_string),
                sender_uid: sender.uid,
                receiver_uid: Some(owner_uid),
                receiver_package: component.package.clone(),
                receiver_class: Some(component.class.clone()),
                permission: component.permission.clone(),
            });
            return true;
        }
        let target_sdk = self
            .manifests
            .package(&component.package)
            .and_then(|record| record.target_sdk)
            .unwrap_or(0);
        if disallow_background_start && target_sdk >= 26 {
            self.broadcast_skips.push(BroadcastSkipDiagnostic {
                reason: "implicit broadcast to manifest receiver in background app".to_string(),
                action: action.map(str::to_string),
                sender_uid: sender.uid,
                receiver_uid: Some(owner_uid),
                receiver_package: component.package.clone(),
                receiver_class: Some(component.class.clone()),
                permission: None,
            });
            return true;
        }
        if let Some(missing) = self.missing_receiver_permission(owner_uid, required_permissions) {
            self.broadcast_skips.push(BroadcastSkipDiagnostic {
                reason: "required receiver permission".to_string(),
                action: action.map(str::to_string),
                sender_uid: sender.uid,
                receiver_uid: Some(owner_uid),
                receiver_package: component.package.clone(),
                receiver_class: Some(component.class.clone()),
                permission: Some(missing.clone()),
            });
            return true;
        }
        if let Some(code) = app_op {
            if !self.receiver_allowed_app_op(code, owner_uid, &component.package) {
                self.broadcast_skips.push(BroadcastSkipDiagnostic {
                    reason: format!("receiver app op {code} denied"),
                    action: action.map(str::to_string),
                    sender_uid: sender.uid,
                    receiver_uid: Some(owner_uid),
                    receiver_package: component.package.clone(),
                    receiver_class: Some(component.class.clone()),
                    permission: None,
                });
                return true;
            }
        }
        if let Some(excluded) = excluded_permissions.iter().find(|permission| {
            self.component_permission(Some(permission.as_str()), owner_uid, None, true)
                == crate::permissions::PERMISSION_GRANTED
        }) {
            self.broadcast_skips.push(BroadcastSkipDiagnostic {
                reason: format!("excluded receiver permission {excluded}"),
                action: action.map(str::to_string),
                sender_uid: sender.uid,
                receiver_uid: Some(owner_uid),
                receiver_package: component.package.clone(),
                receiver_class: Some(component.class.clone()),
                permission: Some(excluded.clone()),
            });
            return true;
        }
        false
    }

    /// Validate and install one dynamic receiver registration. A null receiver
    /// performs the sticky query without creating a record.
    pub fn install_dynamic_receiver(
        &mut self,
        receiver: u64,
        package: &str,
        uid: u32,
        required_permission: Option<String>,
        filter: ReceiverFilter,
        flags: i32,
    ) -> Result<Option<IntentFacts>> {
        let required_permission = required_permission.filter(|permission| !permission.is_empty());
        self.validate_dynamic_registration(uid, package, &filter, flags, receiver == 0)?;
        let stickies = self.matching_sticky_broadcast_records(&filter);
        if receiver == 0 {
            return Ok(stickies.into_iter().next().map(|sticky| sticky.intent));
        }
        let candidate = ReceiverRecord {
            receiver,
            package: package.to_string(),
            uid,
            required_permission: required_permission.clone(),
            filter: filter.clone(),
            flags,
        };
        let owner_package = candidate.package.clone();
        let owner_uid = candidate.uid;
        let mut allowed = Vec::new();
        for sticky in stickies {
            if !self.skip_dynamic_receiver(
                &candidate,
                &sticky.sender,
                sticky.intent.action.as_deref(),
                &[],
                &[],
                None,
                false,
            ) {
                allowed.push(sticky);
            }
        }
        self.receivers.retain(|record| record.receiver != receiver);
        self.receivers.push(candidate);
        let reply = allowed.first().map(|sticky| sticky.intent.clone());
        for sticky in allowed {
            self.pending_receivers.push(PendingReceiver {
                receiver,
                owner_package: owner_package.clone(),
                owner_uid,
                intent: sticky.intent,
                sender: sticky.sender,
                result_code: 0,
                result_data: None,
                result_extras: None,
                ordered: false,
                initial_sticky: true,
            });
        }
        Ok(reply)
    }

    fn sender_for_pending_intent_creator(
        &self,
        uid: u32,
        package: &str,
    ) -> Result<BroadcastSender> {
        if caller_is_system(uid) {
            return Ok(BroadcastSender::system());
        }
        if crate::permissions::is_isolated_uid(uid) {
            return Err(ServiceError::Android {
                code: crate::exception::EX_SECURITY,
                message: format!(
                    "Permission Denial: isolated uid {uid} cannot create a PendingIntent"
                ),
            });
        }
        if package.is_empty() || !self.package_matches_uid(package, uid) {
            return Err(ServiceError::Android {
                code: crate::exception::EX_SECURITY,
                message: format!(
                    "Permission Denial: package {package} does not belong to uid {uid}"
                ),
            });
        }
        Ok(BroadcastSender {
            uid,
            package: package.to_string(),
        })
    }

    /// Start (or reuse) an activity and queue the launch transaction.
    ///
    /// Launch flags come from `intent.flags`. Every API 34
    /// `Intent.FLAG_ACTIVITY_*` bit is accepted and delivered on the launched
    /// intent. Raydo honours the flags with an app-visible effect: task
    /// selection and reuse, launch modes, back stack, recents, result delivery
    /// and resolution checks. Plain and system-only flags with no visible
    /// emulator effect are accepted and documented. Unknown bits stay on the
    /// intent unchanged, as `ActivityStarter` reads only defined bits.
    ///
    /// `start_flags` is the separate Binder `startFlags` word. Only `0` and
    /// `ActivityManager.START_FLAG_ONLY_IF_NEEDED` (`0x1`) are accepted
    /// ([`check_start_flags`]); other bits are refused with a structured error.
    /// When the caller is the started component, the start returns
    /// `START_RETURN_INTENT_TO_CALLER` without a launch. In the `Intent`,
    /// `FLAG_GRANT_READ_URI_PERMISSION` (`0x1`),
    /// `FLAG_GRANT_WRITE_URI_PERMISSION` (`0x2`),
    /// `FLAG_GRANT_PERSISTABLE_URI_PERMISSION` (`0x40`), and
    /// `FLAG_GRANT_PREFIX_URI_PERMISSION` (`0x80`) are accepted and recorded
    /// on the launched intent.
    pub fn start_activity(
        &mut self,
        intent: &IntentFacts,
        start_flags: i32,
        result_to: u64,
        request_code: i32,
    ) -> Result<i32> {
        self.start_activity_with_who(intent, start_flags, result_to, request_code, None)
    }

    /// [`Self::start_activity`] for a launch **the host asked for**
    /// (`system_server` as the client: a module firing an `IIntentSender`, the
    /// permission dialog's start).
    ///
    /// The guest never sees this `startActivity` call, so it cannot materialise
    /// the launch itself; the peer delivers it
    /// ([`PendingLaunch::origin`], [`Self::pending_launch_for_tag`]).
    ///
    /// `launch_flags` are `Intent` flags the host adds, as `Intent.addFlags` does;
    /// there is no Binder `startFlags` word here.
    pub fn start_activity_from_host(
        &mut self,
        intent: &IntentFacts,
        launch_flags: i32,
        result_to: u64,
        request_code: i32,
    ) -> Result<i32> {
        let mut intent = intent.clone();
        intent.flags |= launch_flags;
        self.start_activity_origin_tagged(
            &intent,
            0,
            result_to,
            request_code,
            None,
            LaunchOrigin::Host,
            None,
        )
    }

    /// The live activities of every task, front task first, top activity first.
    #[must_use]
    pub fn activity_stack(&self) -> Vec<(i32, Vec<(String, String)>)> {
        self.tasks
            .iter()
            .rev()
            .map(|task| {
                let activities = task
                    .activities
                    .iter()
                    .rev()
                    .filter_map(|token| {
                        self.activities.iter().find(|a| a.token == *token && !a.finished)
                    })
                    .map(|a| (a.package.clone(), a.class.clone()))
                    .collect();
                (task.id, activities)
            })
            .filter(|(_, activities): &(i32, Vec<_>)| !activities.is_empty())
            .collect()
    }

    /// `am start`: start `intent` as the adb shell and say which of the three
    /// outcomes happened. Nothing is captured: an intent no exported activity
    /// handles is an error, as on a device.
    ///
    /// `am` always adds `NEW_TASK`; the start then follows the same task rules as
    /// any other.
    pub fn start_activity_from_shell(
        &mut self,
        intent: &IntentFacts,
    ) -> Result<std::result::Result<ShellStartOutcome, ShellStartError>> {
        let component = match self.manifests.resolve_shell_activity(intent) {
            Ok(component) => component,
            Err(refused) => return Ok(Err(refused)),
        };
        let front_task = self.tasks.last().map(|task| task.id);
        let mut intent = intent.clone();
        intent.component = Some((component.package.clone(), component.class.clone()));
        intent.flags |= NEW_TASK;
        let launches = self.pending_launches.len();
        let delivered = self.new_intents.len();
        let resumes = self.pending_resumes.len();
        let start_result = self.start_activity_from_host(&intent, 0, 0, -1)?;
        let token = if self.pending_launches.len() > launches {
            self.pending_launches[launches].token
        } else if self.new_intents.len() > delivered {
            self.new_intents[delivered].0
        } else if self.pending_resumes.len() > resumes {
            let token = self.pending_resumes[resumes];
            if self.tasks.last().map(|task| task.id) == front_task {
                self.pending_resumes.truncate(resumes);
            }
            token
        } else {
            return Err(ServiceError::Internal(
                "a shell start produced no launch, new intent or resume".into(),
            ));
        };
        Ok(Ok(ShellStartOutcome {
            package: component.package,
            class: component.class,
            start_result,
            token,
        }))
    }

    /// [`Self::start_activity`] with the AIDL `resultWho` string.
    ///
    /// `Activity.requestPermissions` starts the controller with
    /// `startActivityForResult(REQUEST_PERMISSIONS_WHO_PREFIX, …)`, so the
    /// caller's result record carries that string as `mResultWho`; the
    /// `ActivityResultItem` the host builds must hand it back or
    /// `Activity.dispatchActivityResult` never calls
    /// `onRequestPermissionsResult`.
    pub fn start_activity_with_who(
        &mut self,
        intent: &IntentFacts,
        start_flags: i32,
        result_to: u64,
        request_code: i32,
        result_who: Option<String>,
    ) -> Result<i32> {
        self.start_activity_origin(
            intent,
            start_flags,
            result_to,
            request_code,
            result_who,
            LaunchOrigin::Guest,
        )
    }

    /// Guest `startActivity` recording the calling process tag (`caller_tag`),
    /// so cross-process starts into tag 0 are delivered by the host.
    #[allow(clippy::too_many_arguments)]
    pub fn start_activity_with_caller(
        &mut self,
        intent: &IntentFacts,
        start_flags: i32,
        result_to: u64,
        request_code: i32,
        result_who: Option<String>,
        caller_tag: Option<u32>,
    ) -> Result<i32> {
        self.start_activity_with_caller_options(
            intent,
            start_flags,
            result_to,
            request_code,
            result_who,
            caller_tag,
            false,
        )
    }

    /// [`Self::start_activity_with_caller`] with the launch's share-identity option.
    #[allow(clippy::too_many_arguments)]
    pub fn start_activity_with_caller_options(
        &mut self,
        intent: &IntentFacts,
        start_flags: i32,
        result_to: u64,
        request_code: i32,
        result_who: Option<String>,
        caller_tag: Option<u32>,
        share_identity: bool,
    ) -> Result<i32> {
        self.start_activity_origin_tagged_options(
            intent,
            start_flags,
            result_to,
            request_code,
            result_who,
            LaunchOrigin::Guest,
            caller_tag,
            share_identity,
        )
    }

    /// [`Self::start_activity_with_who`] with the fact of **who** asked.
    #[allow(clippy::too_many_arguments)]
    pub fn start_activity_origin(
        &mut self,
        intent: &IntentFacts,
        start_flags: i32,
        result_to: u64,
        request_code: i32,
        result_who: Option<String>,
        origin: LaunchOrigin,
    ) -> Result<i32> {
        let caller_tag = match origin {
            LaunchOrigin::Guest => Some(crate::atms::PRIMARY_PROCESS_TAG),
            LaunchOrigin::Host => None,
        };
        self.start_activity_origin_tagged(
            intent,
            start_flags,
            result_to,
            request_code,
            result_who,
            origin,
            caller_tag,
        )
    }

    /// Full activity-start implementation with explicit `origin` and `caller_tag`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_activity_origin_tagged(
        &mut self,
        intent: &IntentFacts,
        start_flags: i32,
        result_to: u64,
        request_code: i32,
        result_who: Option<String>,
        origin: LaunchOrigin,
        caller_tag: Option<u32>,
    ) -> Result<i32> {
        self.start_activity_origin_tagged_options(
            intent,
            start_flags,
            result_to,
            request_code,
            result_who,
            origin,
            caller_tag,
            false,
        )
    }

    /// Replay a previously missed intent saved by `CapabilityPromptState`
    /// once the missing module (e.g. `system.settings`) has been attached.
    ///
    /// Dispatched with [`LaunchOrigin::Host`] and `FLAG_ACTIVITY_NEW_TASK` so
    /// the host schedules the newly-installed target package via
    /// `SecondaryPool` and brings it to the foreground.
    pub fn replay_saved_intent(&mut self, intent_id: u64) -> Result<i32> {
        let saved = self
            .prompts
            .as_ref()
            .and_then(|p| p.lock().ok().and_then(|p| p.saved_intent(intent_id)))
            .ok_or_else(|| ServiceError::IllegalState {
                component: "atms",
                detail: format!("saved intent {intent_id} not found (expired or invalid id)"),
            })?;
        const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;
        self.start_activity_from_host(&saved.intent, FLAG_ACTIVITY_NEW_TASK, 0, -1)
    }

    /// Deliver a host-initiated deep link (`ACTION_VIEW` + `CATEGORY_DEFAULT` +
    /// `CATEGORY_BROWSABLE`) to a matching installed Activity in the guest.
    ///
    /// Resolves `url` (with optional explicit `package` and `mime_type`
    /// overrides) against [`ManifestDb`]'s exported `<intent-filter>` entries.
    ///
    /// * If **no** installed exported activity matches, fails honestly with
    ///   [`ServiceError::StartNotFound`] — never falls back to external intent
    ///   capture or a synthetic success.
    /// * Otherwise the start follows the task and instance rules of
    ///   [`Self::start_activity_from_host`]. It has no source activity, so it
    ///   always has `NEW_TASK`.
    pub fn open_url(
        &mut self,
        url: &str,
        package: Option<&str>,
        mime_type: Option<&str>,
        flags: i32,
    ) -> Result<OpenUrlOutcome> {
        if flags & !(NEW_TASK | SINGLE_TOP | CLEAR_TOP | CLEAR_TASK) != 0 {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: "raydo.intents".into(),
                code: 0,
                method: format!(
                    "open_url flags {flags:#x} (honoured: FLAG_ACTIVITY_NEW_TASK \
                     {NEW_TASK:#x}, FLAG_ACTIVITY_SINGLE_TOP {SINGLE_TOP:#x}, \
                     FLAG_ACTIVITY_CLEAR_TOP {CLEAR_TOP:#x}, \
                     FLAG_ACTIVITY_CLEAR_TASK {CLEAR_TASK:#x})"
                ),
            });
        }
        let trimmed = url.trim();
        if trimmed.is_empty() || parse_intent_data(trimmed).is_none() {
            return Err(ServiceError::BadRequest {
                interface: "raydo.intents".into(),
                method: "open_url".into(),
                detail: format!("invalid URL {url:?}: expected a URI with a scheme (e.g. myapp://... or https://...)"),
            });
        }
        let mut intent = IntentFacts {
            action: Some("android.intent.action.VIEW".to_string()),
            data: Some(trimmed.to_string()),
            mime_type: mime_type
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            flags,
            package: package
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            categories: vec![
                "android.intent.category.DEFAULT".to_string(),
                "android.intent.category.BROWSABLE".to_string(),
            ],
            ..IntentFacts::default()
        };

        // Match activities against the manifest `<intent-filter>` table. The
        // host is an outside caller, so a non-exported activity is never a
        // candidate (AOSP refuses that start: `ActivityTaskSupervisor`,
        // "not exported from uid").
        let mut candidates: Vec<(u32, DeclaredComponent)> = self
            .manifests
            .matching_activities(&intent)
            .into_iter()
            .filter(|c| c.exported)
            .map(|c| {
                let score = c
                    .filters
                    .iter()
                    .filter(|f| f.matches(&intent))
                    .map(|f| f.specificity(&intent))
                    .max()
                    .unwrap_or(0);
                (score, c)
            })
            .collect();

        if candidates.is_empty() {
            let pkg_note = intent
                .package
                .as_deref()
                .map(|p| format!(" in package {p:?}"))
                .unwrap_or_default();
            return Err(ServiceError::StartNotFound {
                detail: format!(
                    "no installed exported activity matches ACTION_VIEW for URI \
                     {trimmed:?}{pkg_note}"
                ),
            });
        }

        // Stable sort descending by specificity so more specific path/authority
        // filters win while preserving install order on ties.
        candidates.sort_by(|a, b| b.0.cmp(&a.0));
        let component = candidates.remove(0).1;

        intent.component = Some((component.package.clone(), component.class.clone()));

        let launches = self.pending_launches.len();
        let delivered = self.new_intents.len();
        self.start_activity_from_host(&intent, 0, 0, -1)?;
        let (delivery, token) = if let Some(launch) = self.pending_launches.get(launches) {
            (OpenUrlDelivery::Launch, Some(launch.token))
        } else {
            (
                OpenUrlDelivery::NewIntent,
                self.new_intents.get(delivered).map(|(token, _)| *token),
            )
        };
        let (token, task_id) = token
            .and_then(|token| self.activities.iter().find(|a| a.token == token))
            .map(|a| (a.token, a.task_id))
            .ok_or_else(|| {
                ServiceError::Internal("open_url produced no launch and no new intent".into())
            })?;
        Ok(OpenUrlOutcome {
            delivery,
            package: component.package,
            class: component.class,
            token,
            task_id,
            url: trimmed.to_string(),
        })
    }

    /// Full activity-start implementation with explicit `origin` and `caller_tag`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_activity_origin_tagged_options(
        &mut self,
        intent: &IntentFacts,
        start_flags: i32,
        result_to: u64,
        request_code: i32,
        result_who: Option<String>,
        origin: LaunchOrigin,
        caller_tag: Option<u32>,
        share_identity: bool,
    ) -> Result<i32> {
        check_start_flags(start_flags, intent.flags)?;
        let mut result_to = result_to;
        let mut request_code = request_code;
        let mut result_who = result_who;
        let only_if_needed = start_flags & START_FLAG_ONLY_IF_NEEDED != 0;
        // `ActivityStarter.setInitialState` takes the launch flags from the
        // `Intent` alone (MPROC7: `Instrumentation.execStartActivity` passes 0 in
        // `startFlags`).
        let flags = intent.flags;
        let filter_non_exported = self.caller_filters_non_exported_activities();
        let component = match self
            .manifests
            .resolve_activity_start(intent, filter_non_exported)
        {
            Ok(Some(component)) => {
                self.clear_package_stopped(&component.package);
                component
            }
            Ok(None) => return Ok(START_NOT_FOUND),
            Err(ServiceError::IllegalState { .. }) => {
                let action = intent.action.as_deref().unwrap_or("");
                if action == crate::modules::bluetooth::ACTION_REQUEST_ENABLE
                    && intent.component.is_none()
                    && result_to != 0
                    && request_code >= 0
                {
                    self.pending_activity_results.push(PendingActivityResult {
                        target: result_to,
                        who: result_who.clone(),
                        request_code,
                        result_code: 0,
                        data: None,
                    });
                    return Ok(START_DECLINED_WITH_RESULT);
                }
                // MPROC1: nothing installed handles this intent. On a phone the
                // share sheet / browser / picker would; the session's capture
                // target stands in for it (no process, no fabricated app) and
                // `START_SUCCESS` is the honest answer because the intent was
                // accepted and its payload recorded. Anything the capture
                // target does not stand in for stays `START_NOT_FOUND`.
                let captured = self.intents.as_ref().and_then(|state| {
                    state.lock().ok().and_then(|mut state| {
                        state.capture_from(
                            crate::intents::CaptureOrigin {
                                process_tag: caller_tag
                                    .unwrap_or(crate::atms::PRIMARY_PROCESS_TAG),
                                requester: result_to,
                            },
                            intent,
                            flags,
                            request_code,
                            // AOSP's `Instrumentation.execStartActivity` passes
                            // requestCode `-1` for a plain `startActivity`, and
                            // `>= 0` only when the caller waits for a result
                            // (`startActivityForResult`). That — not the result
                            // token, which is the activity token either way —
                            // is what "waiting for a result" means.
                            request_code >= 0,
                            crate::intents::now_ms(),
                        )
                    })
                });
                return match captured {
                    Some(record) => {
                        if let Some(prompts) = self.prompts.as_ref() {
                            if let Ok(mut prompts) = prompts.lock() {
                                prompts.record_captured_intent(&record);
                            }
                        }
                        Ok(match origin {
                            LaunchOrigin::Guest => captured_start_code(record.seq),
                            LaunchOrigin::Host => START_SUCCESS,
                        })
                    }
                    None => {
                        // S3: a launch aimed at Google Play services / the Play
                        // Store that nothing handles is a probe answered absent.
                        self.note_gms_probe_intent(intent);
                        if crate::capability_prompts::settings_action_supported(action)
                            && self
                                .manifests
                                .package(crate::modules::settings::SETTINGS_PACKAGE)
                                .is_none()
                        {
                            let a11y_services = self.manifests.accessibility_services();
                            if let Some(prompts) = self.prompts.as_ref() {
                                if let Ok(mut prompts) = prompts.lock() {
                                    prompts.record_settings_intent_miss(
                                        intent,
                                        flags,
                                        result_to,
                                        request_code,
                                        result_who,
                                        caller_tag,
                                        &a11y_services,
                                        crate::intents::now_ms(),
                                    );
                                }
                            }
                        }
                        Err(ServiceError::IllegalState {
                            component: "atms",
                            detail: format!(
                                "no installed package handles action {:?} (and it is not an intent \
                                 the capture target stands in for)",
                                action
                            ),
                        })
                    }
                };
            }
            Err(other) => return Err(other),
        };
        let source_token = self
            .activities
            .iter()
            .find(|a| a.token == result_to && !a.finished)
            .map(|a| a.token);
        let source = source_token
            .and_then(|token| self.activities.iter().find(|a| a.token == token))
            .cloned();
        let source_single_instance = source.as_ref().is_some_and(|a| {
            self.manifests.activity_launch_mode(&a.package, &a.class) == 3
        });
        // `ActivityStarter.executeRequest`: `FLAG_ACTIVITY_FORWARD_RESULT`
        // transfers the source activity's result target to the activity being
        // started. A request code on the forwarding start is a conflict.
        if flags & FORWARD_RESULT != 0
            && self
                .activities
                .iter()
                .any(|a| a.token == result_to && !a.finished)
        {
            if request_code >= 0 {
                return Ok(START_FORWARD_AND_REQUEST_CONFLICT);
            }
            let source = result_to;
            let route = self.result_route_for(source).unwrap_or(ResultRoute {
                result_to: 0,
                request_code: -1,
                result_who: None,
            });
            let target_alive = route.result_to != 0
                && self
                    .activities
                    .iter()
                    .any(|a| a.token == route.result_to && !a.finished);
            result_to = if target_alive { route.result_to } else { 0 };
            result_who = route.result_who;
            request_code = route.request_code;
            self.clear_result_route(source);
        }
        // `ActivityStarter.setInitialState`: the flag matters only when the
        // caller (or the front task's top, for an unknown caller) is the
        // component being started; otherwise the start is always needed. When
        // the component matches, the activity is already there, so AOSP
        // returns `START_RETURN_INTENT_TO_CALLER` without a launch.
        if only_if_needed {
            let live = |token: &u64| {
                self.activities
                    .iter()
                    .find(|a| a.token == *token && !a.finished)
            };
            let caller = self
                .activities
                .iter()
                .find(|a| result_to != 0 && a.token == result_to)
                .or_else(|| self.tasks.last()?.activities.iter().rev().find_map(live));
            if caller.is_some_and(|caller| {
                caller.package == component.package
                    && self.manifests.resolve_activity_alias(&caller.package, &caller.class)
                        == self
                            .manifests
                            .resolve_activity_alias(&component.package, &component.class)
            }) {
                return Ok(START_RETURN_INTENT_TO_CALLER);
            }
        }
        // `ActivityRecord` adds the manifest `excludeFromRecents` flag, then
        // `ActivityStarter.adjustLaunchFlagsToDocumentMode` adjusts the
        // document flags before `mIntent.setFlags(mLaunchFlags)`.
        let mut has_result_to = result_to != 0 && request_code >= 0;
        let mut effective_flags = intent.flags;
        if self
            .manifests
            .activity_exclude_from_recents(&component.package, &component.class)
        {
            effective_flags |= EXCLUDE_FROM_RECENTS;
        }
        let document_mode = self
            .manifests
            .activity_document_launch_mode(&component.package, &component.class);
        if effective_flags & NEW_DOCUMENT != 0 && matches!(component.launch_mode, 2 | 3) {
            effective_flags &= !(NEW_DOCUMENT | MULTIPLE_TASK);
        } else {
            match document_mode {
                1 | 2 => effective_flags |= NEW_DOCUMENT,
                3 => effective_flags &= !(NEW_DOCUMENT | MULTIPLE_TASK),
                _ => {}
            }
        }
        if effective_flags & NEW_DOCUMENT != 0 && !has_result_to {
            effective_flags |= NEW_TASK;
        }
        if effective_flags & NEW_TASK != 0 && document_mode == 2 {
            effective_flags |= MULTIPLE_TASK;
        }
        // `sendNewTaskResultRequestIfNeeded`: a start into a new task cannot
        // answer its caller.
        if has_result_to && effective_flags & NEW_TASK != 0 {
            self.cancelled_results.push(ResultRoute {
                result_to,
                request_code,
                result_who: result_who.take(),
            });
            has_result_to = false;
            request_code = -1;
        }
        // `ActivityStarter.computeLaunchingTaskFlags`: a start without a source
        // activity, from a `singleInstance` activity, or of a `singleTask` or
        // `singleInstance` activity always has NEW_TASK. A source this state does
        // not know yet is still a source.
        if (source.is_none() && result_to == 0)
            || source_single_instance
            || matches!(component.launch_mode, 2 | 3)
        {
            effective_flags |= NEW_TASK;
        }
        // LAUNCH_ADJACENT needs a source and NEW_TASK. On a phone without
        // split-screen the kept flag launches normally, like AOSP with no
        // launch-adjacent root task.
        if source.is_none() || effective_flags & NEW_TASK == 0 {
            effective_flags &= !LAUNCH_ADJACENT;
        }
        // AOSP's `ActivityStarter` resolves an implicit intent and hands the
        // launch on with the component set (`intent.setComponent(aInfo
        // .getComponentName())`); `ActivityThread.performLaunchActivity` reads
        // `r.intent.getComponent()` and crashes on null. SYSUI1: the permission
        // request is an implicit action+package intent, so the resolution has to
        // land on the recorded launch exactly as it does on a device.
        let mut resolved_intent = IntentFacts {
            component: if intent.component.is_some() {
                intent.component.clone()
            } else {
                Some((component.package.clone(), component.class.clone()))
            },
            flags: effective_flags,
            ..intent.clone()
        };
        let flags = effective_flags;
        let not_top = if flags & PREVIOUS_IS_TOP != 0 {
            source_token
        } else {
            None
        };
        // `getReusableTask` and `computeTargetTask`.
        let reused = if !has_result_to
            && (flags & (NEW_TASK | MULTIPLE_TASK) == NEW_TASK
                || matches!(component.launch_mode, 2 | 3))
        {
            self.find_reusable_task(&component, &resolved_intent)
        } else {
            None
        };
        let target = reused.or_else(|| {
            if !has_result_to && flags & NEW_TASK != 0 {
                None
            } else {
                source
                    .as_ref()
                    .map(|a| a.task_id)
                    .or_else(|| self.tasks.last().map(|task| task.id))
            }
        });
        if let Some(task_id) = target {
            let moved_to_front = self.running_top(not_top).map(|(task, _)| task) != Some(task_id);
            resolved_intent = with_brought_to_front(&resolved_intent, moved_to_front);
            if reused.is_some() {
                self.update_task_on_home_flag(task_id, flags);
            }
            self.bring_task_to_front(task_id);
            let outcome = self.comply_activity_flags(
                task_id,
                reused.is_some(),
                &component,
                &resolved_intent,
                has_result_to,
            );
            let resumed = match outcome {
                TaskLaunch::Deliver(token) => {
                    self.deliver_new_intent(task_id, token, &component, &resolved_intent);
                    Some(token)
                }
                TaskLaunch::Front => {
                    let top = self.live_activities(task_id).last().copied();
                    self.pending_resumes.extend(top);
                    top
                }
                TaskLaunch::Add => None,
            };
            if let Some(token) = resumed {
                self.pending_resume_user_leaving
                    .insert(token, flags & NO_USER_ACTION == 0);
                self.finish_no_history_activities();
                return Ok(if moved_to_front {
                    START_TASK_TO_FRONT
                } else {
                    START_DELIVERED_TO_TOP
                });
            }
        }
        // `deliverToCurrentTopIfNeeded`.
        if flags & SINGLE_TOP != 0 || component.launch_mode == 1 {
            if let Some((task_id, token)) = self
                .running_top(not_top)
                .filter(|(_, token)| self.is_instance_of(*token, &component))
            {
                if has_result_to {
                    self.cancelled_results.push(ResultRoute {
                        result_to,
                        request_code,
                        result_who,
                    });
                }
                self.deliver_new_intent(task_id, token, &component, &resolved_intent);
                self.finish_no_history_activities();
                return Ok(START_DELIVERED_TO_TOP);
            }
        }
        let intent = &resolved_intent;
        let task_id = target.unwrap_or_else(|| self.create_task(&component, intent));
        self.bring_task_to_front(task_id);
        // A caller this start just cleared cannot receive a result.
        let result_to = if self.pending_finishes.contains(&result_to) {
            0
        } else {
            result_to
        };
        let token = self.next_token;
        self.next_token += 1;
        self.activities.push(ActivityEntry {
            token,
            package: component.package.clone(),
            class: component.class.clone(),
            task_id,
            finished: false,
            reused: false,
        });
        self.task_mut(task_id).activities.push(token);
        // MPROC4 step 3b: the activity lives in `component.package`'s process.
        // Record the need here; the launcher decides whether that process
        // already exists (it owns the processes and their tags).
        self.request_process(&component.package, &component.class, "startActivity");
        self.note_result_route(token, result_to, request_code, result_who.clone());
        self.pending_launches.push(PendingLaunch {
            token,
            package: component.package.clone(),
            class: component.class.clone(),
            intent: intent.clone(),
            task_id,
            result_to,
            request_code,
            result_who,
            origin,
            caller_tag,
            launched_from_uid: match origin {
                LaunchOrigin::Guest => {
                    i32::try_from(raydo_parcel::calling_uid()).unwrap_or(crate::atms::INVALID_UID)
                }
                LaunchOrigin::Host => crate::permissions::SYSTEM_UID as i32,
            },
            share_identity,
            state: None,
            persistent_state: None,
        });
        self.finish_no_history_activities();
        Ok(START_SUCCESS)
    }

    /// `IAppTask.startActivity` (`AppTaskImpl.startActivity`): launch an
    /// activity into the task named by `task_id` (`ActivityStarter.setInTask`).
    ///
    /// AOSP runs the same starter with `inTask` set and `sourceRecord == null`:
    /// an empty task adopts the new intent as its base intent; a non-empty task
    /// with `NEW_TASK` only comes to the front (delivering `onNewIntent` for a
    /// `singleTop` top); otherwise the new activity is added to that task's top.
    pub fn start_activity_in_task(
        &mut self,
        task_id: i32,
        intent: &IntentFacts,
        caller_tag: Option<u32>,
    ) -> Result<i32> {
        check_start_flags(0, intent.flags)?;
        let flags = intent.flags;
        let filter_non_exported = self.caller_filters_non_exported_activities();
        let component = match self
            .manifests
            .resolve_activity_start(intent, filter_non_exported)
        {
            Ok(Some(component)) => component,
            Ok(None) => return Ok(START_NOT_FOUND),
            Err(ServiceError::IllegalState { .. }) => return Ok(START_NOT_FOUND),
            Err(other) => return Err(other),
        };
        let Some(task_index) = self.tasks.iter().position(|task| task.id == task_id) else {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                format!("Unable to find task ID {task_id}"),
            ));
        };
        let intent = if intent.component.is_none() {
            let mut resolved = intent.clone();
            resolved.component = Some((component.package.clone(), component.class.clone()));
            resolved
        } else {
            intent.clone()
        };
        let intent = &intent;
        let live: Vec<u64> = self.tasks[task_index]
            .activities
            .iter()
            .copied()
            .filter(|token| {
                self.activities
                    .iter()
                    .any(|a| a.token == *token && !a.finished)
            })
            .collect();
        let matches_target = |a: &ActivityEntry| {
            !a.finished && a.package == component.package && a.class == component.class
        };
        if live.is_empty() {
            self.task_mut(task_id).base_intent = Some(intent.clone());
        } else if flags & NEW_TASK != 0 && flags & MULTIPLE_TASK == 0 {
            self.bring_task_to_front(task_id);
            if flags & REORDER_TO_FRONT != 0 && flags & CLEAR_TOP == 0 {
                if let Some(token) = self.reorder_to_front_in_task(task_id, &component) {
                    self.new_intents.push((token, intent.clone()));
                    self.pending_new_intents.push((token, intent.clone()));
                    self.finish_no_history_activities();
                    return Ok(START_DELIVERED_TO_TOP);
                }
            }
            let top = *live.last().expect("non-empty");
            let top_matches = self
                .activities
                .iter()
                .find(|a| a.token == top)
                .is_some_and(matches_target);
            if top_matches && (flags & SINGLE_TOP != 0 || component.launch_mode == 1) {
                self.new_intents.push((top, intent.clone()));
                self.pending_new_intents.push((top, intent.clone()));
                self.finish_no_history_activities();
                return Ok(START_DELIVERED_TO_TOP);
            }
            self.pending_resumes.push(top);
            self.pending_resume_user_leaving
                .insert(top, flags & NO_USER_ACTION == 0);
            self.finish_no_history_activities();
            return Ok(START_TASK_TO_FRONT);
        } else if flags & CLEAR_TOP != 0 {
            if let Some(position) = live.iter().rposition(|token| {
                self.activities
                    .iter()
                    .find(|a| a.token == *token)
                    .is_some_and(matches_target)
            }) {
                let target_token = live[position];
                let top = *live.last().expect("non-empty");
                let reuse = flags & SINGLE_TOP != 0
                    || matches!(component.launch_mode, 1 | 2);
                if target_token == top && reuse {
                    self.bring_task_to_front(task_id);
                    self.new_intents.push((target_token, intent.clone()));
                    self.pending_new_intents.push((target_token, intent.clone()));
                    self.finish_no_history_activities();
                    return Ok(START_DELIVERED_TO_TOP);
                }
                let first_removed = if reuse { position + 1 } else { position };
                let mut cleared: Vec<u64> = live[first_removed..].to_vec();
                cleared.reverse();
                self.finish_for_start(task_id, &cleared);
                self.cleared_by_top.extend(cleared);
                self.bring_task_to_front(task_id);
                if reuse {
                    self.new_intents.push((target_token, intent.clone()));
                    self.pending_new_intents.push((target_token, intent.clone()));
                    self.finish_no_history_activities();
                    return Ok(START_DELIVERED_TO_TOP);
                }
            }
        } else if flags & REORDER_TO_FRONT != 0 {
            if let Some(position) = live.iter().rposition(|token| {
                self.activities
                    .iter()
                    .find(|a| a.token == *token)
                    .is_some_and(matches_target)
            }) {
                let target_token = live[position];
                let was_top = position + 1 == live.len();
                let task = self.task_mut(task_id);
                task.activities.retain(|token| *token != target_token);
                task.activities.push(target_token);
                self.bring_task_to_front(task_id);
                self.new_intents.push((target_token, intent.clone()));
                self.pending_new_intents.push((target_token, intent.clone()));
                self.finish_no_history_activities();
                return Ok(if was_top {
                    START_DELIVERED_TO_TOP
                } else {
                    START_TASK_TO_FRONT
                });
            }
        } else if let Some(&top) = live.last() {
            let top_matches = self
                .activities
                .iter()
                .find(|a| a.token == top)
                .is_some_and(matches_target);
            if top_matches && (flags & SINGLE_TOP != 0 || component.launch_mode == 1) {
                self.bring_task_to_front(task_id);
                self.new_intents.push((top, intent.clone()));
                self.pending_new_intents.push((top, intent.clone()));
                self.finish_no_history_activities();
                return Ok(START_DELIVERED_TO_TOP);
            }
        }
        self.bring_task_to_front(task_id);
        let token = self.next_token;
        self.next_token += 1;
        self.activities.push(ActivityEntry {
            token,
            package: component.package.clone(),
            class: component.class.clone(),
            task_id,
            finished: false,
            reused: false,
        });
        self.task_mut(task_id).activities.push(token);
        self.request_process(&component.package, &component.class, "startActivity");
        self.pending_launches.push(PendingLaunch {
            token,
            package: component.package.clone(),
            class: component.class.clone(),
            intent: intent.clone(),
            task_id,
            result_to: 0,
            request_code: -1,
            result_who: None,
            origin: LaunchOrigin::Host,
            caller_tag,
            launched_from_uid: i32::try_from(raydo_parcel::calling_uid())
                .unwrap_or(crate::atms::INVALID_UID),
            share_identity: false,
            state: None,
            persistent_state: None,
        });
        self.finish_no_history_activities();
        Ok(START_SUCCESS)
    }

    /// `ActivityTaskSupervisor.startActivityFromRecents` for an empty task:
    /// add `FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY` to the task base intent and
    /// start its root in that task. A task with a live root only comes to the
    /// front and does not add the flag (AOSP returns `START_TASK_TO_FRONT`
    /// before reaching the starter).
    pub(crate) fn restore_task_from_recents(
        &mut self,
        task_id: i32,
        caller_tag: Option<u32>,
    ) -> bool {
        let Some(mut intent) = self
            .task_by_id(task_id)
            .and_then(|task| task.base_intent.clone())
        else {
            return false;
        };
        intent.flags |= LAUNCHED_FROM_HISTORY;
        if let Some(position) = self
            .retained_tasks
            .iter()
            .position(|task| task.id == task_id)
        {
            let task = self.retained_tasks.remove(position);
            self.tasks.push(task);
        }
        self.start_activity_in_task(task_id, &intent, caller_tag)
            .is_ok_and(|result| result != START_NOT_FOUND)
    }

    /// `IAppTask.setExcludeFromRecents`: add or clear
    /// `FLAG_ACTIVITY_EXCLUDE_FROM_RECENTS` on the task's base intent.
    pub fn set_task_exclude_from_recents(&mut self, task_id: i32, exclude: bool) -> bool {
        let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) else {
            return false;
        };
        let mut intent = task
            .base_intent
            .clone()
            .or_else(|| {
                task.root
                    .as_ref()
                    .map(|root| IntentFacts::explicit(&root.package, &root.class))
            })
            .unwrap_or_default();
        if exclude {
            intent.flags |= EXCLUDE_FROM_RECENTS;
        } else {
            intent.flags &= !EXCLUDE_FROM_RECENTS;
        }
        task.base_intent = Some(intent);
        true
    }

    /// True when the framework's permission request can be handed to the guest
    /// system app (SYSUI1).
    ///
    /// Three facts, all from real state: the session's runtime-permission table
    /// exists, the `permissions` module has dialogs on (`system_ui: dialogs`, the
    /// `real` profile's default), and an installed package answers
    /// `ACTION_REQUEST_PERMISSIONS`. When any is missing the caller keeps the
    /// structured `PERMISSION_UI_UNAVAILABLE` — the honest "the controller is
    /// not here" answer of MODNOTIF2, not a silent grant.
    #[must_use]
    pub fn permission_dialog_available(&self, intent: &IntentFacts) -> bool {
        let Some(store) = self.runtime_permissions.as_ref() else {
            return false;
        };
        if !store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dialogs_enabled()
        {
            return false;
        }
        self.manifests.resolve_activity(intent).is_ok()
    }

    /// Record the delivered request in the store (evidence the dialog was
    /// shown, exactly like `PackageInstaller`'s request log).
    pub fn record_permission_request(&mut self, request: &crate::permissions::PermissionsRequest) {
        if let Some(store) = self.runtime_permissions.as_ref() {
            store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_request(&request.permissions, &request.package);
        }
    }

    /// The launch intent the controller receives: the framework's own request
    /// intent plus the two facts the controller system app cannot read itself
    /// (it may only query *its own* permissions through `checkSelfPermission`).
    ///
    /// * `raydo.permission.GRANTED` — permissions already granted, which
    ///   `GrantPermissionsActivity` skips (`allRequestedPermissionsGranted` →
    ///   grant + finish without drawing);
    /// * `raydo.permission.FIXED` — denied with `FLAG_PERMISSION_USER_FIXED`
    ///   ("don't ask again"), which `GrantPermissionsActivity` also skips and
    ///   answers denied;
    /// * `raydo.permission.USER_SET` — `FLAG_PERMISSION_USER_SET` permissions,
    ///   for the group's "Don't allow & don't ask again" deny button.
    ///
    /// A real controller calls `IPermissionManager.getPermissionFlags` for these;
    /// Raydo passes them in the launch instead because the guest app cannot reach
    /// the hidden `IPermissionManager` stub. Same facts, one hop earlier.
    #[must_use]
    pub fn permission_dialog_intent(
        &self,
        request: &crate::permissions::PermissionsRequest,
        intent: &IntentFacts,
    ) -> IntentFacts {
        let mut intent = intent.clone();
        if let Some(store) = self.runtime_permissions.as_ref() {
            let store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let granted: Vec<String> = request
                .permissions
                .iter()
                .filter(|permission| store.check(permission) == crate::permissions::PERMISSION_GRANTED)
                .cloned()
                .collect();
            let fixed: Vec<String> = request
                .permissions
                .iter()
                .filter(|permission| store.never_ask_again(permission))
                .cloned()
                .collect();
            let user_set: Vec<String> = request
                .permissions
                .iter()
                .filter(|permission| {
                    store.entry(permission).is_some_and(|entry| entry.user_set)
                })
                .cloned()
                .collect();
            intent.extras.insert(
                crate::permissions::EXTRA_GRANTED.to_string(),
                Extra::Strings(granted),
            );
            intent.extras.insert(
                crate::permissions::EXTRA_FIXED.to_string(),
                Extra::Strings(fixed),
            );
            intent.extras.insert(
                crate::permissions::EXTRA_USER_SET.to_string(),
                Extra::Strings(user_set),
            );
            intent.extras.insert(
                crate::permissions::EXTRA_CALLING_PACKAGE.to_string(),
                Extra::String(store.package.clone()),
            );
        }
        intent
    }

    /// The structured answer to a `REQUEST_PERMISSIONS` intent (MODNOTIF2).
    ///
    /// Real Android shows `GrantPermissionsActivity` from
    /// `com.android.permissioncontroller`. Raydo does not install that system app
    /// yet, so this answers with the configured state's honest result:
    ///
    /// * all requested permissions already granted -> `state: "granted"`. On a
    ///   phone the controller grants immediately and returns
    ///   `onRequestPermissionsResult` without drawing anything; Raydo cannot
    ///   deliver that result (no `IApplicationThread` activity-result path), so
    ///   it says exactly that instead of answering success and leaving
    ///   `mHasCurrentPermissionsRequest` set forever.
    /// * otherwise -> `state: "denied"`: the dialog is the permission
    ///   controller app's, and it is not built.
    ///
    /// The request is recorded (a refusal is evidence), and nothing is granted.
    pub fn permission_ui_unavailable(
        &mut self,
        request: &crate::permissions::PermissionsRequest,
    ) -> ServiceError {
        let (state, detail) = match self.runtime_permissions.as_ref() {
            Some(store) => {
                let mut store = store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                store.refuse_request(&request.permissions, &request.package);
                if store.all_granted(&request.permissions) {
                    (
                        "granted".to_string(),
                        format!(
                            "every requested permission is already granted ({}); the controller would auto-grant and return, but Raydo cannot deliver onRequestPermissionsResult without the controller system app",
                            request.permissions.join(", ")
                        ),
                    )
                } else {
                    (
                        "denied".to_string(),
                        format!(
                            "{} is not granted and the dialog is the permission controller app's",
                            request
                                .permissions
                                .iter()
                                .filter(|p| store.check(p) != crate::permissions::PERMISSION_GRANTED)
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    )
                }
            }
            None => (
                "unknown".to_string(),
                "no runtime-permission table is published in this host".to_string(),
            ),
        };
        ServiceError::PermissionUiUnavailable {
            permissions: request.permissions.clone(),
            state,
            needs: format!(
                "a guest system app {} answering ACTION_REQUEST_PERMISSIONS (GrantPermissionsActivity), built on the multi-process work",
                request.package
            ),
            detail,
        }
    }

    /// Bind a real (guest-minted) activity token to the pending launch the host
    /// recorded for it (W38).
    ///
    /// `startActivity` records the launch under the host's placeholder token;
    /// the app thread keys its record on the `IBinder` the launch transaction
    /// carried, which is created in the guest. The first `activityResumed` for
    /// an unknown token adopts it here: the placeholder is rewritten in the task
    /// stack and the class is returned so the ATMS record carries the truth. The
    /// launch leaves `pending_launches` because the guest materialised it (it is
    /// no longer work the runtime owes).
    pub fn adopt_launch_token(&mut self, real: u64) -> Option<(u64, String)> {
        if self.activities.iter().any(|a| a.token == real) {
            return None;
        }
        // MERGEFIX2: adoption is the **guest's** half of the seam - it binds the
        // token it minted to the launch it asked for. A host-origin launch (the
        // shade's sender) was never the guest's to materialise; it stays queued
        // for the peer's host-built delivery.
        let index = self.pending_launches.iter().position(|launch| {
            launch.origin == LaunchOrigin::Guest
                && launch.caller_tag.unwrap_or(crate::atms::PRIMARY_PROCESS_TAG)
                    == crate::atms::PRIMARY_PROCESS_TAG
        })?;
        let pending = self.pending_launches.remove(index);
        let old = pending.token;
        self.rebind_activity_token(old, real);
        let mut facts = pending;
        facts.token = real;
        self.launch_facts.insert(real, facts);
        Some((old, self.launch_facts[&real].class.clone()))
    }

    /// Record the facts of a launch the host materialised for `token`.
    pub fn remember_materialised_launch(&mut self, launch: &PendingLaunch, token: u64) {
        let mut facts = launch.clone();
        facts.token = token;
        self.launch_facts.insert(token, facts);
    }

    /// The facts of the launch that created `token`.
    #[must_use]
    pub fn launch_facts_for(&self, token: u64) -> Option<&PendingLaunch> {
        self.launch_facts.get(&token)
    }

    /// Drop the remembered launch facts of an activity token.
    pub fn forget_launch_facts(&mut self, token: u64) {
        self.launch_facts.remove(&token);
    }

    /// Record (or clear) the result route of `token`.
    pub fn note_result_route(
        &mut self,
        token: u64,
        result_to: u64,
        request_code: i32,
        result_who: Option<String>,
    ) {
        if result_to == 0 && request_code < 0 && result_who.is_none() {
            self.result_routes.remove(&token);
        } else {
            self.result_routes.insert(
                token,
                ResultRoute {
                    result_to,
                    request_code,
                    result_who,
                },
            );
        }
    }

    /// The result route `token` was started with; a plain launch has none.
    #[must_use]
    pub fn result_route_for(&self, token: u64) -> Option<ResultRoute> {
        if let Some(route) = self.result_routes.get(&token) {
            return Some(route.clone());
        }
        if let Some(launch) = self.launch_facts.get(&token) {
            return Some(ResultRoute {
                result_to: launch.result_to,
                request_code: launch.request_code,
                result_who: launch.result_who.clone(),
            });
        }
        self.pending_launches
            .iter()
            .find(|launch| launch.token == token)
            .map(|launch| ResultRoute {
                result_to: launch.result_to,
                request_code: launch.request_code,
                result_who: launch.result_who.clone(),
            })
    }

    /// Clear `token`'s result route in AMS and queue the same clear for the
    /// ATMS activity record (`ActivityStarter` forwarding sets
    /// `sourceRecord.resultTo = null`).
    fn clear_result_route(&mut self, token: u64) {
        self.result_routes.remove(&token);
        if let Some(launch) = self.launch_facts.get_mut(&token) {
            launch.result_to = 0;
        }
        for launch in &mut self.pending_launches {
            if launch.token == token {
                launch.result_to = 0;
            }
        }
        if !self.result_clears.contains(&token) {
            self.result_clears.push(token);
        }
    }

    /// Drain token clears for `AtmsState` (`FLAG_ACTIVITY_FORWARD_RESULT`).
    pub(crate) fn take_result_clears(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.result_clears)
    }

    /// Whether `token` is a no-history activity (`android:noHistory` or
    /// `FLAG_ACTIVITY_NO_HISTORY`).
    fn activity_is_no_history(&self, token: u64) -> bool {
        let flags = self
            .launch_facts
            .get(&token)
            .or_else(|| {
                self.pending_launches
                    .iter()
                    .find(|launch| launch.token == token)
            })
            .map_or(0, |launch| launch.intent.flags);
        if flags & NO_HISTORY != 0 {
            return true;
        }
        self.activities
            .iter()
            .find(|activity| activity.token == token)
            .is_some_and(|activity| {
                self.manifests
                    .activity_no_history
                    .contains(&(activity.package.clone(), activity.class.clone()))
            })
    }

    /// Finish every no-history activity that is no longer the resumed top
    /// (`ActivityRecord.stopIfPossible` / `TaskFragment.startPausingLocked`).
    ///
    /// On a phone only the front task's live top is resumed; every other
    /// activity is stopped, so a no-history activity in that position finishes
    /// instead of staying in the back stack. The finish is queued on
    /// `pending_finishes` for the ATMS teardown (bottom to top).
    pub(crate) fn finish_no_history_activities(&mut self) {
        let front_top = self.tasks.iter().rev().find_map(|task| {
            task.activities
                .iter()
                .rev()
                .copied()
                .find(|token| {
                    self.activities
                        .iter()
                        .any(|activity| activity.token == *token && !activity.finished)
                })
        });
        let mut doomed = Vec::new();
        for task in &self.tasks {
            for token in &task.activities {
                if Some(*token) == front_top {
                    continue;
                }
                let live = self
                    .activities
                    .iter()
                    .any(|activity| activity.token == *token && !activity.finished);
                if live && self.activity_is_no_history(*token) {
                    doomed.push(*token);
                }
            }
        }
        for token in doomed {
            if self.finish_activity(token) {
                self.result_clears.push(token);
                self.pending_finishes.push(token);
            }
        }
    }

    /// MPROC7: the launch recorded for `package` that the host has not
    /// delivered yet (the first one in launch order).
    #[must_use]
    pub fn pending_launch_for(&self, package: &str) -> Option<&PendingLaunch> {
        self.pending_launches.iter().find(|l| l.package == package)
    }

    /// MERGEFIX2: the launch of `package` the **host** owes the process `tag`.
    ///
    /// Per-process, because the two processes of the ADR-0029 seam own
    /// different launches:
    ///
    /// * `tag 0` is the **primary** process. Its guest marshals its own
    ///   `LaunchActivityItem` and mints its own activity token (MPROC7's "the
    ///   primary process keeps the local path"), so the host owes it only what
    ///   the guest could not ask for itself: a [`LaunchOrigin::Host`] launch.
    ///   Delivering a guest's own launch again created the same activity
    ///   **twice** (two `MainActivity` instances, two `Application`-level
    ///   `React` roots: `refapp-backstack`'s first tap then never settled,
    ///   because the app re-rendered forever).
    /// * Any other tag is a spawned secondary: `RAYDOLAUNCH_HOST_SCHEDULES` makes
    ///   its guest wait for the host's transaction, whatever the origin
    ///   (MPROC7, `LaunchMain`'s `waiting-for-host-transaction`).
    #[must_use]
    pub fn pending_launch_for_tag(&self, tag: u32, package: &str) -> Option<&PendingLaunch> {
        self.pending_launches.iter().find(|launch| {
            launch.package == package
                && (tag != crate::atms::PRIMARY_PROCESS_TAG
                    || launch.origin == LaunchOrigin::Host
                    || launch.caller_tag != Some(crate::atms::PRIMARY_PROCESS_TAG))
        })
    }

    /// Record an externally launched activity (e.g. primary process's initial
    /// `MAIN` activity) into AMS's task/activity table once its guest token is
    /// known, so later `NEW_TASK` / `singleTask` switches find and resume it.
    pub fn register_adopted_activity(&mut self, token: u64, package: &str, class: &str) {
        if self.activities.iter().any(|a| a.token == token) {
            return;
        }
        // The primary root gets its own task, below any task that already exists.
        let task_id = self.next_task_id;
        self.next_task_id += 1;
        let max_recents = self.manifests.activity_max_recents(package, class);
        let base_intent = self.primary_launch_intent.clone().unwrap_or_else(|| {
            let mut intent = IntentFacts::explicit(package, class)
                .with_category("android.intent.category.LAUNCHER");
            intent.action = Some("android.intent.action.MAIN".into());
            intent.flags = NEW_TASK;
            intent
        });
        let auto_remove = self.auto_remove_for_flags(package, class, base_intent.flags);
        self.tasks.insert(
            0,
            Task {
                id: task_id,
                activities: vec![token],
                root: Some(self.manifests.task_root(package, class)),
                base_intent: Some(base_intent),
                auto_remove_from_recents: auto_remove,
                max_recents,
            },
        );
        self.touch_recency(task_id);
        self.activities.push(ActivityEntry {
            token,
            package: package.to_string(),
            class: class.to_string(),
            task_id,
            finished: false,
            reused: false,
        });
    }

    /// Drain the activities a task clear removed, bottom to top.
    ///
    /// A cleared activity whose launch the guest has not materialised yet stays
    /// queued: its token is a placeholder no process knows, and it is destroyed
    /// once the real token is bound ([`Self::rebind_activity_token`]).
    pub fn take_pending_finishes(&mut self) -> Vec<u64> {
        let (waiting, ready) = std::mem::take(&mut self.pending_finishes)
            .into_iter()
            .partition(|token| self.pending_launches.iter().any(|l| l.token == *token));
        self.pending_finishes = waiting;
        ready
    }

    /// The task a start of `component` reuses, front task first.
    ///
    /// `singleInstance` and `LAUNCH_ADJACENT` look for a live instance
    /// (`RootWindowContainer.findActivity`). Any other start takes a task the
    /// component created, with the same document data, else the first task that is
    /// not a document and was created with the same task affinity
    /// (`FindTaskResult`, [`Task::root`]). A task topped by a `singleInstance`
    /// activity never matches, and a home task matches only a home start.
    fn find_reusable_task(
        &self,
        component: &DeclaredComponent,
        intent: &IntentFacts,
    ) -> Option<i32> {
        let class = self
            .manifests
            .resolve_activity_alias(&component.package, &component.class);
        let affinity = self
            .manifests
            .activity_affinity(&component.package, &component.class);
        let adjacent = intent.flags & LAUNCH_ADJACENT != 0;
        let document = intent.flags & NEW_DOCUMENT != 0;
        let data = intent.data.as_ref().filter(|_| document);
        let home = is_home_intent(intent);
        let mut affinity_match = None;
        for task in self.tasks.iter().rev() {
            let live = self.live_activities(task.id);
            let (Some(root), Some(top)) = (task.root.as_ref(), live.last()) else {
                continue;
            };
            if component.launch_mode == 3 || adjacent {
                let same_filter = |token: u64| {
                    matches!(component.launch_mode, 2 | 3)
                        || self
                            .launch_facts
                            .get(&token)
                            .is_some_and(|facts| intent_filter_equals(&facts.intent, intent))
                };
                if live
                    .iter()
                    .any(|token| self.is_instance_of(*token, component) && same_filter(*token))
                {
                    return Some(task.id);
                }
                continue;
            }
            let single_instance = self.activities.iter().any(|a| {
                a.token == *top && self.manifests.activity_launch_mode(&a.package, &a.class) == 3
            });
            let exact = root.package == component.package && root.class == class;
            if single_instance || (home != Self::is_home_task(task) && !(home && exact)) {
                continue;
            }
            let base = task
                .base_intent
                .as_ref()
                .filter(|base| base.flags & NEW_DOCUMENT != 0);
            if exact && data == base.and_then(|base| base.data.as_ref()) {
                return Some(task.id);
            }
            if affinity_match.is_none()
                && !document
                && base.is_none()
                && affinity.is_some()
                && root.affinity.as_deref() == affinity
            {
                affinity_match = Some(task.id);
            }
        }
        affinity_match
    }

    /// `ActivityStarter.complyActivityFlags`: what a start does in its existing
    /// target task. Finishes the activities that the flags or the launch mode
    /// clear. `reused` is false when the task is only the caller's own.
    fn comply_activity_flags(
        &mut self,
        task_id: i32,
        reused: bool,
        component: &DeclaredComponent,
        intent: &IntentFacts,
        has_result_to: bool,
    ) -> TaskLaunch {
        let flags = intent.flags;
        let live = self.live_activities(task_id);
        let instance = live
            .iter()
            .rposition(|token| self.is_instance_of(*token, component));
        if flags & (NEW_TASK | CLEAR_TASK) == NEW_TASK | CLEAR_TASK {
            self.finish_for_start(task_id, &live);
            self.apply_task_intent(task_id, component, intent, true);
            return TaskLaunch::Add;
        }
        let into_document = flags & (NEW_DOCUMENT | MULTIPLE_TASK) == NEW_DOCUMENT;
        if flags & CLEAR_TOP != 0 || into_document || matches!(component.launch_mode, 2 | 3) {
            let Some(index) = instance else {
                return TaskLaunch::Add;
            };
            let keep = component.launch_mode != 0 || flags & SINGLE_TOP != 0 || into_document;
            let mut cleared = live[index + usize::from(keep)..].to_vec();
            cleared.reverse();
            self.finish_for_start(task_id, &cleared);
            self.cleared_by_top.extend(cleared);
            return if keep {
                TaskLaunch::Deliver(live[index])
            } else {
                TaskLaunch::Add
            };
        }
        if flags & REORDER_TO_FRONT != 0 {
            return self
                .reorder_to_front_in_task(task_id, component)
                .map_or(TaskLaunch::Add, TaskLaunch::Deliver);
        }
        let Some(task) = self.tasks.iter().find(|task| task.id == task_id) else {
            return TaskLaunch::Add;
        };
        let class = self
            .manifests
            .resolve_activity_alias(&component.package, &component.class);
        let creates_task = task
            .root
            .as_ref()
            .is_some_and(|root| root.package == component.package && root.class == class);
        if !creates_task {
            return if reused && flags & RESET_TASK_IF_NEEDED != 0 {
                TaskLaunch::Front
            } else {
                TaskLaunch::Add
            };
        }
        if let Some(top) = live.last().copied().filter(|_| {
            !has_result_to && (flags & SINGLE_TOP != 0 || component.launch_mode == 1)
        }) {
            if self.is_instance_of(top, component) {
                return TaskLaunch::Deliver(top);
            }
        }
        // `Task.isSameIntentFilter`: the component and the package are the task's
        // own, because either one can name an alias.
        let same_filter = task.base_intent.as_ref().is_some_and(|base| {
            let mut compared = intent.clone();
            compared.component.clone_from(&base.component);
            compared.package.clone_from(&base.package);
            intent_filter_equals(&compared, base)
        });
        if same_filter && reused {
            TaskLaunch::Front
        } else {
            TaskLaunch::Add
        }
    }

    /// Queue `onNewIntent` for `token`. The root of a task also gives the task
    /// its new intent.
    fn deliver_new_intent(
        &mut self,
        task_id: i32,
        token: u64,
        component: &DeclaredComponent,
        intent: &IntentFacts,
    ) {
        if self.live_activities(task_id).first() == Some(&token) {
            self.apply_task_intent(task_id, component, intent, false);
        }
        self.new_intents.push((token, intent.clone()));
        self.pending_new_intents.push((token, intent.clone()));
    }

    /// The unfinished activities of a task, bottom to top.
    fn live_activities(&self, task_id: i32) -> Vec<u64> {
        let live = |token: &u64| {
            self.activities
                .iter()
                .any(|a| a.token == *token && !a.finished)
        };
        self.tasks
            .iter()
            .find(|task| task.id == task_id)
            .map(|task| task.activities.iter().copied().filter(live).collect())
            .unwrap_or_default()
    }

    /// `topRunningNonDelayedActivityLocked(notTop)` of the front task that has
    /// one: the task and the activity.
    fn running_top(&self, not_top: Option<u64>) -> Option<(i32, u64)> {
        self.tasks.iter().rev().find_map(|task| {
            self.live_activities(task.id)
                .into_iter()
                .rev()
                .find(|token| Some(*token) != not_top)
                .map(|token| (task.id, token))
        })
    }

    /// Whether the unfinished activity `token` runs `component`, alias or not.
    fn is_instance_of(&self, token: u64, component: &DeclaredComponent) -> bool {
        self.activities.iter().any(|a| {
            a.token == token
                && !a.finished
                && a.package == component.package
                && self.manifests.resolve_activity_alias(&a.package, &a.class)
                    == self
                        .manifests
                        .resolve_activity_alias(&component.package, &component.class)
        })
    }

    /// Finish `tokens` of a task that a start keeps (`Task.mReuseTask`), in that
    /// order. A caller that waits for one of them gets `RESULT_CANCELED`, unless
    /// it is finished too.
    fn finish_for_start(&mut self, task_id: i32, tokens: &[u64]) {
        for activity in &mut self.activities {
            if tokens.contains(&activity.token) {
                activity.finished = true;
            }
        }
        for token in tokens {
            if let Some(route) = self.result_route_for(*token).filter(|route| {
                route.request_code >= 0
                    && self
                        .activities
                        .iter()
                        .any(|a| a.token == route.result_to && !a.finished)
            }) {
                self.cancelled_results.push(route);
            }
        }
        self.pending_finishes.extend(tokens);
        self.task_mut(task_id)
            .activities
            .retain(|token| !tokens.contains(token));
        self.pending_new_intents
            .retain(|(token, _)| !tokens.contains(token));
        self.pending_resumes.retain(|token| !tokens.contains(token));
        self.pending_resume_user_leaving
            .retain(|token, _| !tokens.contains(token));
    }

    /// Drain tokens of existing activities that a task-to-front start must resume.
    pub fn take_pending_resumes(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.pending_resumes)
    }

    /// Consume the user-leaving flag of the start that resumed `token`.
    pub fn take_resume_user_leaving(&mut self, token: u64) -> Option<bool> {
        self.pending_resume_user_leaving.remove(&token)
    }

    /// The user-leaving flag of the start that resumes `token`.
    pub(crate) fn resume_user_leaving(&self, token: u64) -> Option<bool> {
        self.pending_resume_user_leaving.get(&token).copied()
    }

    pub(crate) fn bring_task_to_front(&mut self, task_id: i32) {
        let returns_to_home = self.tasks.iter().find(|t| t.id == task_id).is_some_and(
            |task| !Self::is_home_task(task) && Self::task_returns_to_home(task),
        );
        if returns_to_home {
            if let Some(home_pos) = self
                .tasks
                .iter()
                .position(|task| task.id != task_id && Self::is_home_task(task))
            {
                let home = self.tasks.remove(home_pos);
                self.tasks.push(home);
            }
        }
        if let Some(pos) = self.tasks.iter().position(|t| t.id == task_id) {
            let task = self.tasks.remove(pos);
            self.tasks.push(task);
        }
        self.touch_recency(task_id);
    }

    /// `Task.moveActivityToFront`: move an existing live instance of
    /// `component` inside `task_id` to the top of the task. Returns its token
    /// when one was found (`None`: the caller adds a new instance).
    fn reorder_to_front_in_task(
        &mut self,
        task_id: i32,
        component: &DeclaredComponent,
    ) -> Option<u64> {
        let position = {
            let task = self.tasks.iter().find(|task| task.id == task_id)?;
            task.activities.iter().rposition(|token| {
                self.activities.iter().any(|a| {
                    a.token == *token
                        && !a.finished
                        && a.package == component.package
                        && a.class == component.class
                })
            })?
        };
        let task = self.tasks.iter_mut().find(|task| task.id == task_id)?;
        let token = task.activities.remove(position);
        task.activities.push(token);
        Some(token)
    }

    /// MPROC7: take one `onNewIntent` delivery owed to process `tag`
    /// (`singleTop` / `FLAG_ACTIVITY_SINGLE_TOP`). `new_intents` stays the
    /// evidence stream; this queue is what the peer drains into a
    /// `NewIntentItem`.
    ///
    /// An entry whose activity still waits for its launch stays queued: its
    /// token is a placeholder that names no process yet.
    pub fn take_pending_new_intent(&mut self, tag: u32) -> Option<(u64, IntentFacts)> {
        let index = self.pending_new_intents.iter().position(|(token, _)| {
            crate::atms::process_tag_of(*token) == tag
                && !self.pending_launches.iter().any(|l| l.token == *token)
        })?;
        Some(self.pending_new_intents.remove(index))
    }

    /// MPROC7: bind the recorded launch of placeholder token `old` to `new`.
    ///
    /// The host mints the activity token for a launch it encodes itself (a
    /// running process, or a freshly spawned secondary whose first launch is no
    /// longer marshalled by its guest). The placeholder `start_activity`
    /// recorded is rewritten in the task stack, so the caller's
    /// `activityResumed(new)` finds the record in `AtmsState` and the
    /// `startActivityForResult` receiver (`result_to`, an activity token) still
    /// names the right activity.
    pub fn bind_launch_token(&mut self, old: u64, new: u64) {
        self.rebind_activity_token(old, new);
        for launch in &mut self.pending_launches {
            if launch.token == old {
                launch.token = new;
            }
            if launch.result_to == old {
                launch.result_to = new;
            }
        }
    }

    /// Move everything keyed by an activity's token from `old` to `new`: its
    /// record, its task slot and the `onNewIntent` deliveries and task-clear
    /// finish queued for it.
    fn rebind_activity_token(&mut self, old: u64, new: u64) {
        for activity in &mut self.activities {
            if activity.token == old {
                activity.token = new;
            }
        }
        for task in &mut self.tasks {
            for token in &mut task.activities {
                if *token == old {
                    *token = new;
                }
            }
        }
        for (token, _) in &mut self.pending_new_intents {
            if *token == old {
                *token = new;
            }
        }
        for token in &mut self.pending_finishes {
            if *token == old {
                *token = new;
            }
        }
        for token in &mut self.result_clears {
            if *token == old {
                *token = new;
            }
        }
        if self.cleared_by_top.remove(&old) {
            self.cleared_by_top.insert(new);
        }
        for route in &mut self.cancelled_results {
            if route.result_to == old {
                route.result_to = new;
            }
        }
        if let Some(route) = self.result_routes.remove(&old) {
            self.result_routes.insert(new, route);
        }
        for route in self.result_routes.values_mut() {
            if route.result_to == old {
                route.result_to = new;
            }
        }
        for launch in &mut self.pending_launches {
            if launch.result_to == old {
                launch.result_to = new;
            }
        }
        if let Some(mut facts) = self.launch_facts.remove(&old) {
            facts.token = new;
            self.launch_facts.insert(new, facts);
        }
        for facts in self.launch_facts.values_mut() {
            if facts.result_to == old {
                facts.result_to = new;
            }
        }
    }

    /// MPROC7: mark the launch of `token` as delivered (it leaves the queue; the
    /// activity record now carries the lifecycle).
    pub fn take_launch(&mut self, token: u64) -> Option<PendingLaunch> {
        let index = self
            .pending_launches
            .iter()
            .position(|l| l.token == token)?;
        Some(self.pending_launches.remove(index))
    }

    /// `IActivityManager.addPackageDependency(String packageName)`: record that
    /// the calling process depends on `packageName`, exactly like
    /// `ActivityManagerService.addPackageDependency` adds it to the caller's
    /// `ProcessRecord.pkgDeps`.
    ///
    /// Android 14's AIDL method takes **one** `String` (transaction 96): the
    /// image's `IActivityManager$Stub$Proxy.addPackageDependency` writes
    /// `writeString(packageName)` and nothing else, and `IActivityManager$Stub`
    /// reads one `readString()` before `writeNoException()` (checked with
    /// `dexdump` of `.cache/boot/android-34/dex/framework/classes.dex`; the AOSP
    /// source cache agrees — the `(String, int)` overload is a later platform).
    /// The reply is void.
    ///
    /// Returns `true` when the dependency was newly recorded. A repeat is not an
    /// error (`pkgDeps` is a set on a device too); it does not change the set.
    pub fn add_package_dependency(&mut self, package_name: &str) -> bool {
        self.package_dependencies.insert(package_name.to_string())
    }

    /// `finishActivity`: pop the activity from its task. Returns whether the
    /// token existed and was unfinished.
    pub fn finish_activity(&mut self, token: u64) -> bool {
        let Some(activity) = self.activities.iter_mut().find(|a| a.token == token) else {
            return false;
        };
        if activity.finished {
            return false;
        }
        activity.finished = true;
        let task_id = activity.task_id;
        let mut empty_task = false;
        if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
            task.activities.retain(|t| *t != token);
            empty_task = task.activities.is_empty();
        }
        if empty_task {
            if let Some(index) = self.tasks.iter().position(|t| t.id == task_id) {
                let retained = !self.tasks[index].auto_remove_from_recents
                    && self.tasks[index]
                        .base_intent
                        .as_ref()
                        .is_some_and(|intent| intent.flags & NEW_DOCUMENT != 0)
                    && !self.hidden_recents.contains(&task_id);
                if retained {
                    let task = self.tasks.remove(index);
                    self.retained_tasks.push(task);
                    self.touch_recency(task_id);
                } else {
                    self.tasks.remove(index);
                    self.hidden_recents.remove(&task_id);
                    self.task_recency.remove(&task_id);
                }
            }
        }
        self.launch_facts.remove(&token);
        self.result_routes.remove(&token);
        true
    }

    /// `startService`: resolve and start the service. Returns the component.
    /// `IIntentSender.send`: replay the sender's stored intent(s).
    ///
    /// The record is looked up by the binder the caller used, so a cancelled
    /// record refuses (AOSP logs and returns; the refusal is recorded as
    /// evidence rather than thrown, exactly like `PendingIntentRecord.
    /// sendInner`). Delivery is the same path the app's own start would take:
    /// `start_activity` for a `getActivity` sender, [`AmsState::broadcast`] for
    /// `getBroadcast`, [`AmsState::start_service`] for `getService`.
    pub fn send_pending_intent(
        &mut self,
        binder: u64,
        code: i32,
    ) -> Result<crate::pending_intent::SendEvidence> {
        self.send_pending_intent_with_fill_in(binder, code, crate::pending_intent::FillIn::None)
    }

    /// [`Self::send_pending_intent`] with the caller's fill-in `Intent`, the
    /// way `PendingIntent.send(context, code, intent)` delivers it.
    ///
    /// The system side is `PendingIntentRecord.sendInner`
    /// (`services.dex`, disassembled in `results/handoff/PIFILLIN`):
    ///
    /// ```text
    /// finalIntent = new Intent(key.requestIntent)      // or new Intent()
    /// if ((key.flags & FLAG_IMMUTABLE) == 0) {         // 0x04000000 test
    ///     if (intent != null) finalIntent.fillIn(intent, key.flags);
    /// }
    /// ```
    ///
    /// so a **mutable** sender merges the fill-in through
    /// [`crate::fill_in::fill_in_value`] (with the record's flags as the
    /// `FILL_IN_*` mask, which — like AOSP — is 0 for every real
    /// `PendingIntent` flag, because those live above bit 8) and delivers the
    /// merged intent; an **immutable** sender ignores the fill-in entirely and
    /// the evidence records `fill_in_ignored`. Nothing is ever sent twice or
    /// half-merged.
    pub fn send_pending_intent_with_fill_in(
        &mut self,
        binder: u64,
        code: i32,
        fill_in: crate::pending_intent::FillIn<'_>,
    ) -> Result<crate::pending_intent::SendEvidence> {
        self.send_pending_intent_with_system_extras(binder, code, fill_in, &BTreeMap::new())
    }

    /// [`Self::send_pending_intent_with_fill_in`] plus extras the system itself
    /// attaches to every delivered intent, such as `AlarmManagerService`'s
    /// `EXTRA_ALARM_COUNT`. They are applied after the stored extras and the
    /// fill-in merge and regardless of `FLAG_IMMUTABLE`, while the caller's
    /// fill-in keeps its immutability protection unchanged.
    pub fn send_pending_intent_with_system_extras(
        &mut self,
        binder: u64,
        code: i32,
        fill_in: crate::pending_intent::FillIn<'_>,
        system_extras: &BTreeMap<String, Extra>,
    ) -> Result<crate::pending_intent::SendEvidence> {
        self.send_pending_intent_with_options(
            binder,
            code,
            fill_in,
            system_extras,
            &crate::pending_intent::SendOptions::default(),
        )
        .map(|(evidence, _)| evidence)
    }

    /// `PendingIntentRecord.sendInner`: replay the record behind `binder`.
    ///
    /// The last stored intent is the record's `requestIntent`; only it takes the
    /// fill-in. A `getActivities` record starts its intents bottom to top, each
    /// one from the activity before it. Every delivery carries the identity of
    /// the record's creator, not of the process that sends.
    ///
    /// Returns the evidence stored on the record and the result code of `send`:
    /// the start code of an activity, `START_CANCELED` for a cancelled record,
    /// `START_SUCCESS` otherwise. As on stock, a failed broadcast or service
    /// start is evidence only. A feature Raydo does not have is an error.
    pub fn send_pending_intent_with_options(
        &mut self,
        binder: u64,
        code: i32,
        fill_in: crate::pending_intent::FillIn<'_>,
        system_extras: &BTreeMap<String, Extra>,
        options: &crate::pending_intent::SendOptions,
    ) -> Result<(crate::pending_intent::SendEvidence, i32)> {
        use crate::pending_intent as pi;
        let Some(record) = self.intent_senders.record_cloned(binder) else {
            return Err(ServiceError::BadRequest {
                interface: pi::DESCRIPTOR.into(),
                method: "send".into(),
                detail: format!("binder {binder} is not a live pending-intent sender"),
            });
        };
        let immutable = record.flags & pi::FLAG_IMMUTABLE != 0;
        let mut intents = record.intents.clone();
        let mut fill_in_changes = 0;
        if let Some(last) = intents.last_mut() {
            if !immutable {
                if let Some(fill_in) = fill_in.intent() {
                    fill_in_changes = last.fill_in(fill_in, record.flags);
                }
                last.flags = (last.flags & !options.flags_mask)
                    | (options.flags_values & options.flags_mask);
            }
            last.flags |= options.launch_flags;
        }
        for intent in &mut intents {
            for (key, value) in system_extras {
                intent.extras.insert(key.clone(), value.clone());
            }
        }
        let intent = intents.last().cloned().unwrap_or_default();
        let mut finished_code = Some(0);
        let outcome = if record.cancelled {
            finished_code = None;
            Err("the pending intent was cancelled".to_string())
        } else {
            let result = match record.kind {
                pi::TYPE_ACTIVITY => self.start_pending_activities(&intents, &record, options),
                pi::TYPE_ACTIVITY_RESULT => {
                    self.pending_activity_results.push(PendingActivityResult {
                        target: record.activity,
                        who: record.who.clone(),
                        request_code: record.request_code,
                        result_code: code,
                        data: Some(intent.clone()),
                    });
                    Ok(START_SUCCESS)
                }
                pi::TYPE_BROADCAST => {
                    let required: Vec<String> =
                        options.required_permission.iter().cloned().collect();
                    finished_code = None;
                    self.broadcast_with_options(
                        &intent,
                        options.finished_receiver,
                        code,
                        None,
                        &record.sender,
                        BroadcastOptions {
                            share_identity: options.share_identity,
                            required_permissions: &required,
                            excluded_permissions: &[],
                            app_op: None,
                            result_extras: None,
                            allowed_uids: None,
                        },
                    )
                }
                pi::TYPE_SERVICE | pi::TYPE_FOREGROUND_SERVICE => self
                    .start_service_as(&intent, record.kind == pi::TYPE_FOREGROUND_SERVICE, None)
                    .map(|_| START_SUCCESS),
                other => Err(ServiceError::UnsupportedAndroidApi {
                    interface: pi::DESCRIPTOR.into(),
                    code: pi::TRANSACTION_SEND,
                    method: format!("send of sender type {other}"),
                }),
            };
            if let Err(error @ ServiceError::UnsupportedAndroidApi { .. }) = result {
                return Err(error);
            }
            result.map_err(|error| error.to_string())
        };
        let evidence = pi::SendEvidence {
            code,
            outcome,
            intent,
            refused_cancelled: record.cancelled,
            fill_in_ignored: fill_in.is_some() && immutable,
            fill_in: fill_in.intent().cloned(),
            fill_in_changes,
        };
        self.intent_senders.record_send(binder, evidence.clone());
        if let (Some(result_code), true) = (finished_code, options.finished_receiver != 0) {
            self.pending_receivers.push(PendingReceiver {
                receiver: options.finished_receiver,
                owner_package: String::new(),
                owner_uid: raydo_parcel::calling_uid(),
                intent: evidence.intent.clone(),
                sender: BroadcastSender::system(),
                result_code,
                result_data: None,
                result_extras: None,
                ordered: false,
                initial_sticky: false,
            });
        }
        let result = match &evidence.outcome {
            _ if record.cancelled => START_CANCELED,
            Ok(start) if record.kind == pi::TYPE_ACTIVITY => *start,
            Err(_) if record.kind == pi::TYPE_ACTIVITY => START_NOT_FOUND,
            _ => START_SUCCESS,
        };
        Ok((evidence, result))
    }

    /// Start the intents of an activity sender, bottom to top, with the uid of
    /// the record's creator. Stops at the first start that fails and returns the
    /// code of the last start.
    fn start_pending_activities(
        &mut self,
        intents: &[IntentFacts],
        record: &crate::pending_intent::PendingIntentRecord,
        options: &crate::pending_intent::SendOptions,
    ) -> Result<i32> {
        let mut result = START_SUCCESS;
        let mut result_to = options.result_to;
        for (index, intent) in intents.iter().enumerate() {
            let last = index + 1 == intents.len();
            let launches = self.pending_launches.len();
            result = self.start_activity_origin_tagged(
                intent,
                0,
                result_to,
                if last { options.request_code } else { -1 },
                if last { options.result_who.clone() } else { None },
                LaunchOrigin::Host,
                None,
            )?;
            for launch in self.pending_launches.iter_mut().skip(launches) {
                launch.launched_from_uid = record.uid;
                result_to = launch.token;
            }
            if result < START_SUCCESS {
                break;
            }
        }
        Ok(result)
    }

    /// `startService`. `Ok(None)` is AOSP's `null` `ComponentName` (the
    /// service did not resolve): `ContextImpl.startServiceCommon` hands it
    /// back unchanged, so the app sees `null`, not an exception.
    pub fn start_service(&mut self, intent: &IntentFacts) -> Result<Option<(String, String)>> {
        self.start_service_as(intent, false, None)
    }

    pub fn start_service_as(
        &mut self,
        intent: &IntentFacts,
        fg_required: bool,
        caller_tag: Option<u32>,
    ) -> Result<Option<(String, String)>> {
        let Some(component) = self.manifests.find_service(intent) else {
            self.note_gms_probe_intent(intent);
            return Ok(None);
        };
        if self.manifests.synthetic_packages.contains(&component.package) {
            return Ok(None);
        }
        self.clear_package_stopped(&component.package);
        // MPROC4 step 3b: the service's code runs in its package's process.
        let process_name = self
            .manifests
            .service_process_name(&component.package, &component.class);
        self.request_service_process(&component, "startService");
        self.host_services.record_start_in_process(
            &component.package,
            &component.class,
            &process_name,
            intent,
            fg_required,
            caller_tag,
        );
        let key = format!("{}/{}", component.package, component.class);
        self.services
            .entry(key)
            .and_modify(|s| s.started = true)
            .or_insert(ServiceRecord {
                package: component.package.clone(),
                class: component.class.clone(),
                started: true,
                bind_count: 0,
            });
        Ok(Some((component.package, component.class)))
    }

    /// Stop every started service of `packages` (AOSP
    /// `ActiveServices.stopInBackgroundLocked`), leaving bound connections
    /// alone. Returns whether any started service was stopped.
    pub fn stop_started_services_for_packages(&mut self, packages: &[String]) -> bool {
        let mut stopped = false;
        for package in packages {
            let classes: Vec<String> = if self.host_services.enabled {
                self.host_services
                    .starts
                    .records()
                    .iter()
                    .filter(|record| &record.package == package && record.start_requested)
                    .map(|record| record.class.clone())
                    .collect()
            } else {
                self.services
                    .values()
                    .filter(|service| &service.package == package && service.started)
                    .map(|service| service.class.clone())
                    .collect()
            };
            for class in classes {
                let key = format!("{package}/{class}");
                if let Some(service) = self.services.get_mut(&key) {
                    service.started = false;
                    if service.bind_count == 0 {
                        self.services.remove(&key);
                    }
                }
                self.host_services.record_stop(package, &class);
                stopped = true;
            }
        }
        stopped
    }

    /// `stopService`: stop a started service. Returns whether anything stopped
    /// (`false`, AOSP's `0`, also when the service does not resolve).
    pub fn stop_service(&mut self, intent: &IntentFacts) -> Result<bool> {
        let Some(component) = self.manifests.find_service(intent) else {
            self.note_gms_probe_intent(intent);
            return Ok(false);
        };
        let key = format!("{}/{}", component.package, component.class);
        let live = if self.host_services.enabled {
            self.host_services
                .service_is_live(&component.package, &component.class)
        } else {
            self.services.contains_key(&key)
        };
        if !live {
            return Ok(false);
        }
        if let Some(service) = self.services.get_mut(&key) {
            service.started = false;
            if service.bind_count == 0 {
                self.services.remove(&key);
            }
        }
        self.host_services
            .record_stop(&component.package, &component.class);
        Ok(true)
    }

    #[must_use]
    pub fn service_work_for_package(&self, package: &str) -> bool {
        if self.host_services.enabled {
            return self.host_services.package_has_service_work(package);
        }
        self.services
            .values()
            .any(|s| s.package == package && (s.started || s.bind_count > 0))
    }

    pub fn drop_binds_of_client(&mut self, tag: u32) {
        let (dead, kept): (Vec<PendingBind>, Vec<PendingBind>) =
            std::mem::take(&mut self.pending_binds)
                .into_iter()
                .partition(|p| crate::atms::process_tag_of(p.connection) == tag);
        self.pending_binds = kept;
        for pending in dead.into_iter().filter(|p| p.auto_create) {
            let key = format!("{}/{}", pending.package, pending.class);
            if let Some(service) = self.services.get_mut(&key) {
                service.bind_count = service.bind_count.saturating_sub(1);
                if service.bind_count == 0 && !service.started {
                    self.services.remove(&key);
                }
            }
        }
    }

    pub fn drop_stopped_started_services(&mut self) {
        for (package, class) in self.host_services.starts.take_stopped() {
            let key = format!("{package}/{class}");
            if let Some(service) = self.services.get_mut(&key) {
                service.started = false;
                if service.bind_count == 0 {
                    self.services.remove(&key);
                }
            }
        }
    }

    pub fn stop_service_token(&mut self, token: u64, start_id: i32) -> Option<bool> {
        let (package, class) = self
            .host_services
            .by_token(token)
            .map(|s| (s.package.clone(), s.class.clone()))?;
        let stopped = self.host_services.stop_service_token(token, start_id)?;
        if stopped {
            let key = format!("{package}/{class}");
            if let Some(service) = self.services.get_mut(&key) {
                service.started = false;
                if service.bind_count == 0 {
                    self.services.remove(&key);
                }
            }
        }
        Some(stopped)
    }

    /// `bindService`: resolve the service and queue `connected(connection, binder)`.
    /// Returns the synthetic service binder, or `None` when the service does
    /// not resolve (AOSP `bindServiceLocked` returns `0`, which
    /// `ContextImpl.bindServiceCommon` turns into `false`).
    pub fn bind_service(
        &mut self,
        connection: u64,
        intent: &IntentFacts,
        flags: i64,
        instance: Option<&str>,
    ) -> Result<Option<u64>> {
        let Some(component) = self.manifests.find_service_instance(intent, instance)? else {
            self.note_gms_probe_intent(intent);
            return Ok(None);
        };
        if self.manifests.synthetic_packages.contains(&component.package) {
            return Ok(None);
        }
        self.clear_package_stopped(&component.package);
        // MPROC4 step 3b: a bound service's code runs in its package's process.
        // Only `BIND_AUTO_CREATE` brings the service (and so its process) up
        // (`ActiveServices.bindServiceLocked`).
        let auto_create = flags & crate::service_bind::BIND_AUTO_CREATE != 0;
        if auto_create {
            self.request_service_process(&component, "bindService");
            let key = format!("{}/{}", component.package, component.class);
            self.services
                .entry(key)
                .and_modify(|s| s.bind_count += 1)
                .or_insert(ServiceRecord {
                    package: component.package.clone(),
                    class: component.class.clone(),
                    started: false,
                    bind_count: 1,
                });
        }
        // The service binder is named by the runtime's real `Binder`; Raydo's
        // VM-free layer names it with a stable synthetic id derived from the
        // connection so a delivery can be matched. The runtime replaces it with
        // the real local `Binder` when the guest `Service.onBind` returns one.
        let binder = 0x5000_0000_0000_0000 | (connection & 0x0000_ffff_ffff_ffff);
        self.pending_binds.push(PendingBind {
            connection,
            package: component.package,
            class: component.class,
            binder,
            auto_create,
        });
        Ok(Some(binder))
    }

    /// S3: a service/activity request that resolved to nothing and names a
    /// Google Play services package or action is a GMS probe answered
    /// "absent". Recorded in the session's capability-prompt state; nothing
    /// is attached and nothing is faked.
    fn note_gms_probe_intent(&self, intent: &IntentFacts) {
        let Some(prompts) = self.prompts.as_ref() else {
            return;
        };
        if let Ok(mut prompts) = prompts.lock() {
            prompts.record_gms_intent_probe(intent, crate::intents::now_ms(), |package| {
                self.manifests.package(package).is_some()
            });
        }
    }

    /// Record that `package` needs a process (MPROC4 step 3b).
    ///
    /// One entry per `(package, component, reason)`: a resolution storm from one
    /// guest must not turn into a spawn storm. The launcher dedups again against
    /// its live processes (it is the authority on what is already running).
    pub fn request_process(&mut self, package: &str, class: &str, reason: &str) {
        self.request_process_for(package, class, reason, package, false);
    }

    /// Queue a process for a provider authority resolution.
    pub fn request_provider_process(&mut self, package: &str, class: &str, process_name: &str) {
        self.request_process_for(package, class, "getContentProvider", process_name, false);
    }

    /// Ask the launcher for the process that runs a package-level component
    /// (`broadcast` receivers), matching AOSP's cold-start of a stopped or
    /// absent broadcast target.
    pub fn request_process_for_package(&mut self, package: &str, class: &str, reason: &str) {
        self.request_process_for(package, class, reason, package, false);
    }

    pub fn request_service_process(&mut self, component: &DeclaredComponent, reason: &str) {
        let process_name = self
            .manifests
            .service_process_name(&component.package, &component.class);
        let isolated = self
            .manifests
            .service_isolated(&component.package, &component.class);
        self.request_process_for(
            &component.package,
            &component.class,
            reason,
            &process_name,
            isolated,
        );
    }

    fn request_process_for(
        &mut self,
        package: &str,
        class: &str,
        reason: &str,
        process_name: &str,
        isolated: bool,
    ) {
        if package.is_empty() || self.manifests.synthetic_packages.contains(package) {
            return;
        }
        self.clear_package_stopped(package);
        let component = if class.is_empty() {
            package.to_string()
        } else {
            format!("{package}/{class}")
        };
        if self
            .spawn_requests
            .iter()
            .any(|r| r.component == component && r.reason == reason)
        {
            return;
        }
        self.spawn_requests.push(ProcessSpawnRequest {
            package: package.to_string(),
            component,
            reason: reason.to_string(),
            process_name: process_name.to_string(),
            isolated,
        });
    }

    /// Drain the queued spawn requests (the launcher's side of step 3b).
    pub fn take_spawn_requests(&mut self) -> Vec<ProcessSpawnRequest> {
        std::mem::take(&mut self.spawn_requests)
    }

    /// `unbindService`: drop one connection. Returns whether one was released.
    pub fn unbind_service(&mut self, connection: u64) -> bool {
        let (released, kept): (Vec<PendingBind>, Vec<PendingBind>) = std::mem::take(
            &mut self.pending_binds,
        )
        .into_iter()
        .partition(|p| p.connection == connection);
        self.pending_binds = kept;
        if released.is_empty() {
            return false;
        }
        for pending in released.into_iter().filter(|p| p.auto_create) {
            let key = format!("{}/{}", pending.package, pending.class);
            if let Some(service) = self.services.get_mut(&key) {
                service.bind_count = service.bind_count.saturating_sub(1);
                if service.bind_count == 0 && !service.started {
                    self.services.remove(&key);
                }
            }
        }
        true
    }

    /// `registerReceiver`: record a dynamic `IIntentReceiver`.
    ///
    /// `actions`/`categories` are the subset the runtime-side AMS bridge decodes;
    /// a caller that has the whole `IntentFilter` (the ART host decodes every
    /// fact through `IntentFilter.writeToParcel`) registers with
    /// [`Self::register_receiver_with_filter`] so data/type matching is the
    /// filter's own.
    pub fn register_receiver(
        &mut self,
        receiver: u64,
        package: &str,
        actions: Vec<String>,
        categories: Vec<String>,
        flags: i32,
    ) {
        self.register_receiver_with_filter(
            receiver,
            package,
            ReceiverFilter {
                actions,
                categories,
                ..ReceiverFilter::default()
            },
            flags,
        );
    }

    pub fn install_accepted_receiver(
        &mut self,
        receiver: u64,
        package: &str,
        uid: u32,
        required_permission: Option<String>,
        filter: ReceiverFilter,
        flags: i32,
    ) {
        if receiver == 0 {
            return;
        }
        let _ = flags;
        self.receivers.retain(|r| r.receiver != receiver);
        self.receivers.push(ReceiverRecord {
            receiver,
            package: package.to_string(),
            uid,
            required_permission: required_permission.filter(|permission| !permission.is_empty()),
            filter,
            flags,
        });
    }

    pub fn register_receiver_with_filter(
        &mut self,
        receiver: u64,
        package: &str,
        filter: ReceiverFilter,
        flags: i32,
    ) {
        self.install_accepted_receiver(receiver, package, 0, None, filter, flags);
    }

    pub fn set_sticky_broadcast(&mut self, intent: IntentFacts) {
        self.set_sticky_broadcast_with_sender(intent, BroadcastSender::system());
    }

    pub fn set_sticky_broadcast_with_sender(
        &mut self,
        intent: IntentFacts,
        sender: BroadcastSender,
    ) {
        let bucket = self
            .sticky_broadcasts
            .entry(intent.action.clone())
            .or_default();
        let record = StickyBroadcast { intent, sender };
        if let Some(existing) = bucket
            .iter_mut()
            .find(|item| intent_filter_equals(&item.intent, &record.intent))
        {
            *existing = record;
        } else {
            bucket.push(record);
        }
    }

    pub fn remove_sticky_broadcast(&mut self, action: &str) -> bool {
        self.sticky_broadcasts.remove(&Some(action.to_string())).is_some()
    }

    pub fn remove_sticky_broadcast_intent(&mut self, intent: &IntentFacts) -> bool {
        let Some(bucket) = self.sticky_broadcasts.get_mut(&intent.action) else {
            return false;
        };
        let before = bucket.len();
        bucket.retain(|item| !intent_filter_equals(&item.intent, intent));
        let removed = bucket.len() != before;
        if bucket.is_empty() {
            self.sticky_broadcasts.remove(&intent.action);
        }
        removed
    }

    #[must_use]
    pub fn matching_sticky_broadcast_records(
        &self,
        filter: &ReceiverFilter,
    ) -> Vec<StickyBroadcast> {
        let mut matched = Vec::new();
        if filter.actions.is_empty() {
            if let Some(bucket) = self.sticky_broadcasts.get(&None) {
                for record in bucket {
                    if filter.matches(&record.intent) {
                        matched.push(record.clone());
                    }
                }
            }
            return matched;
        }
        let mut seen = BTreeSet::new();
        for action in &filter.actions {
            if !seen.insert(action.as_str()) {
                continue;
            }
            if let Some(bucket) = self.sticky_broadcasts.get(&Some(action.clone())) {
                for record in bucket {
                    if filter.matches(&record.intent) {
                        matched.push(record.clone());
                    }
                }
            }
        }
        matched
    }

    #[must_use]
    pub fn matching_sticky_broadcasts(&self, filter: &ReceiverFilter) -> Vec<IntentFacts> {
        self.matching_sticky_broadcast_records(filter)
            .into_iter()
            .map(|record| record.intent)
            .collect()
    }

    #[must_use]
    pub fn matching_sticky_broadcast(&self, filter: &ReceiverFilter) -> Option<IntentFacts> {
        self.matching_sticky_broadcasts(filter).into_iter().next()
    }

    #[must_use]
    pub fn sticky_actions(&self) -> Vec<String> {
        self.sticky_broadcasts
            .iter()
            .filter(|(_, entries)| !entries.is_empty())
            .filter_map(|(action, _)| action.clone())
            .collect()
    }

    pub fn broadcast_to_receivers(&mut self, intent: &IntentFacts) -> Result<i32> {
        self.broadcast(intent, 0, 0, None, &BroadcastSender::system())
    }

    /// `unregisterReceiver`: drop a dynamic receiver.
    pub fn unregister_receiver(&mut self, receiver: u64) -> bool {
        let now = std::time::Instant::now();
        self.expire_ordered_broadcasts(now);
        let before = self.receivers.len();
        self.receivers.retain(|r| r.receiver != receiver);
        self.receiver_callers.remove(&receiver);
        self.pending_receivers
            .retain(|pending| pending.receiver != receiver);
        for record in &mut self.ordered_broadcasts {
            record.targets.retain(|target| {
                !matches!(target, OrderedReceiverTarget::Dynamic(r) if r.receiver == receiver)
            });
        }
        for record in &mut self.pending_ordered_broadcasts {
            record.targets.retain(|target| {
                !matches!(target, OrderedReceiverTarget::Dynamic(r) if r.receiver == receiver)
            });
        }
        if let Some(index) = self
            .ordered_broadcasts
            .iter()
            .position(|record| record.current_receiver == receiver)
        {
            let mut record = self.ordered_broadcasts.remove(index);
            record.delivery_deadline = None;
            self.deliver_or_queue_ordered_record(record, now);
        }
        self.start_waiting_ordered_broadcasts(now);
        self.receivers.len() != before
    }

    pub(crate) fn note_receiver_caller(&mut self, receiver: u64, caller: u64) {
        if receiver != 0 && caller != 0 {
            self.receiver_callers.insert(receiver, caller);
        }
    }

    /// `broadcastIntent`: queue deliveries to every matching dynamic and
    /// manifest receiver. Returns the number of receivers the intent reached.
    ///
    /// The rules are `BroadcastQueue`'s:
    ///
    /// * a package-targeted intent (`Intent.setPackage`) reaches only that
    ///   package's receivers — `BroadcastQueue` skips every other package's
    ///   registered receivers and manifest declarations;
    /// * `FLAG_RECEIVER_REGISTERED_ONLY` reaches only dynamically registered
    ///   receivers (no manifest `<receiver>` is instantiated);
    /// * every matching receiver is reached, in the same process or not, and
    ///   `IntentFilter.match` decides what "matching" means
    ///   ([`ReceiverFilter::matches`]);
    /// * a manifest match is queued as a [`PendingManifestReceiver`]: the
    ///   receiver class has to be instantiated **in its own app process**
    ///   (`IApplicationThread.scheduleReceiver` → `ActivityThread
    ///   .handleReceiver`), which the host does when it converts the queue;
    /// * an ordered broadcast (`resultTo != null`) delivers one receiver at a
    ///   time in descending filter priority. `finishReceiver` carries the
    ///   receiver's result code, data, extras and abort state to the next
    ///   receiver, and the final receiver (or the abort) delivers the result to
    ///   `resultTo`; `FLAG_RECEIVER_NO_ABORT` ignores abort. An unordered
    ///   broadcast queues every registered receiver at once, and each manifest
    ///   receiver when its process has no other delivery to finish;
    /// * a sticky broadcast needs a sticky store, and an ordered sticky
    ///   broadcast is refused with a structured `UNSUPPORTED_ANDROID_API`
    ///   rather than delivered as a non-sticky broadcast.
    pub fn broadcast(
        &mut self,
        intent: &IntentFacts,
        result_to: u64,
        result_code: i32,
        result_data: Option<String>,
        sender: &BroadcastSender,
    ) -> Result<i32> {
        self.broadcast_with_options(
            intent,
            result_to,
            result_code,
            result_data,
            sender,
            BroadcastOptions::default(),
        )
    }

    /// [`Self::broadcast`] with the caller's sender-sharing choice and the
    /// permissions a receiver must hold.
    pub fn broadcast_with_options(
        &mut self,
        intent: &IntentFacts,
        result_to: u64,
        result_code: i32,
        result_data: Option<String>,
        sender: &BroadcastSender,
        options: BroadcastOptions<'_>,
    ) -> Result<i32> {
        let now = std::time::Instant::now();
        self.expire_ordered_broadcasts(now);
        self.enforce_protected_broadcast(intent, sender)?;
        let registered_only = intent.flags & FLAG_RECEIVER_REGISTERED_ONLY != 0;
        let target = intent.package.as_deref().filter(|p| !p.is_empty());
        let action = intent.action.as_deref();
        let ordered = result_to != 0;
        let result_extras = options.result_extras.cloned();
        let exclude_stopped = intent.flags & FLAG_INCLUDE_STOPPED_PACKAGES == 0;
        let explicit_component = intent.component.is_some();
        let implicit = intent.package.as_deref().is_none_or(|p| p.is_empty())
            && !explicit_component;
        let auth_can_access_unexported = sender.uid % 100_000 == 0
            || sender.uid % 100_000 == crate::permissions::SYSTEM_UID;
        let implicit_export_required = implicit
            && !auth_can_access_unexported
            && self
                .manifests
                .package(&sender.package)
                .and_then(|record| record.target_sdk)
                .is_some_and(|sdk| sdk >= 34);
        let disallow_background_start = intent.flags & FLAG_RECEIVER_EXCLUDE_BACKGROUND != 0
            || (implicit
                && intent.flags & FLAG_RECEIVER_INCLUDE_BACKGROUND == 0
                && !self.required_permissions_are_signature(options.required_permissions));
        let mut targets: Vec<(i32, OrderedReceiverTarget)> = Vec::new();

        if !registered_only {
            for component in self.manifests.resolve_receivers(intent) {
                if let Some(target) = target {
                    if component.package != target {
                        continue;
                    }
                }
                if exclude_stopped
                    && !explicit_component
                    && self.is_package_stopped(&component.package)
                {
                    let owner_uid = self
                        .manifests
                        .package(&component.package)
                        .and_then(|record| u32::try_from(record.uid).ok());
                    self.broadcast_skips.push(BroadcastSkipDiagnostic {
                        reason: "package stopped".to_string(),
                        action: action.map(str::to_string),
                        sender_uid: sender.uid,
                        receiver_uid: owner_uid,
                        receiver_package: component.package.clone(),
                        receiver_class: Some(component.class.clone()),
                        permission: None,
                    });
                    continue;
                }
                if self.skip_manifest_receiver(
                    &component,
                    sender,
                    action,
                    options.required_permissions,
                    options.excluded_permissions,
                    options.app_op,
                    implicit_export_required,
                    disallow_background_start,
                ) {
                    continue;
                }
                let priority = self.manifests.receiver_priority(&component, intent);
                let owner_uid = self
                    .manifests
                    .package(&component.package)
                    .and_then(|record| u32::try_from(record.uid).ok())
                    .unwrap_or(0);
                if let Some(allowed) = options.allowed_uids {
                    if !allowed.contains(&owner_uid) {
                        continue;
                    }
                }
                targets.push((
                    priority,
                    OrderedReceiverTarget::Manifest(PendingManifestReceiver {
                        package: component.package.clone(),
                        owner_uid,
                        class: component.class.clone(),
                        intent: intent.clone(),
                        sender: sender.clone(),
                        share_identity: options.share_identity,
                        result_code,
                        result_data: result_data.clone(),
                        result_extras: result_extras.clone(),
                        ordered,
                    }),
                ));
            }
        }

        let mut dynamic: Vec<ReceiverRecord> = Vec::new();
        if intent.component.is_none() {
            for receiver in &self.receivers {
                if let Some(target) = target {
                    if !receiver.package.is_empty() && receiver.package != target {
                        continue;
                    }
                }
                if receiver.filter.matches(intent) {
                    dynamic.push(receiver.clone());
                }
            }
        }
        for receiver in dynamic {
            let owner_package = if receiver.package.is_empty() {
                self.package_for_uid(receiver.uid).unwrap_or_default()
            } else {
                receiver.package.clone()
            };
            if exclude_stopped && !explicit_component && self.is_package_stopped(&owner_package) {
                self.broadcast_skips.push(BroadcastSkipDiagnostic {
                    reason: "package stopped".to_string(),
                    action: action.map(str::to_string),
                    sender_uid: sender.uid,
                    receiver_uid: Some(receiver.uid),
                    receiver_package: owner_package,
                    receiver_class: None,
                    permission: None,
                });
                continue;
            }
            if let Some(allowed) = options.allowed_uids {
                if !allowed.contains(&receiver.uid) {
                    continue;
                }
            }
            if self.skip_dynamic_receiver(
                &receiver,
                sender,
                action,
                options.required_permissions,
                options.excluded_permissions,
                options.app_op,
                implicit_export_required,
            ) {
                continue;
            }
            targets.push((
                receiver.filter.priority,
                OrderedReceiverTarget::Dynamic(PendingReceiver {
                    receiver: receiver.receiver,
                    owner_package: receiver.package.clone(),
                    owner_uid: receiver.uid,
                    intent: intent.clone(),
                    sender: sender.clone(),
                    result_code,
                    result_data: result_data.clone(),
                    result_extras: result_extras.clone(),
                    ordered,
                    initial_sticky: false,
                }),
            ));
        }

        let matched = targets.len();
        if !ordered {
            for (_, target) in targets {
                match target {
                    OrderedReceiverTarget::Manifest(receiver) => {
                        let record = OrderedBroadcastRecord {
                            ordered: false,
                            intent: receiver.intent.clone(),
                            result_code: receiver.result_code,
                            result_data: receiver.result_data.clone(),
                            result_extras: receiver.result_extras.clone(),
                            sender: receiver.sender.clone(),
                            share_identity: receiver.share_identity,
                            targets: [OrderedReceiverTarget::Manifest(receiver)].into(),
                            current_receiver: 0,
                            current_app_thread: 0,
                            current_uid: 0,
                            delivery_deadline: None,
                            finished_receiver: 0,
                            no_abort: true,
                        };
                        self.deliver_or_queue_ordered_record(record, now);
                    }
                    OrderedReceiverTarget::Dynamic(receiver) => {
                        self.pending_receivers.push(receiver);
                    }
                }
            }
            return Ok(i32::try_from(matched).unwrap_or(i32::MAX));
        }

        targets.sort_by(|a, b| b.0.cmp(&a.0));
        let record = OrderedBroadcastRecord {
            ordered: true,
            targets: targets.into_iter().map(|(_, target)| target).collect(),
            current_receiver: 0,
            current_app_thread: 0,
            current_uid: 0,
            delivery_deadline: None,
            intent: intent.clone(),
            result_code,
            result_data,
            result_extras,
            finished_receiver: result_to,
            sender: sender.clone(),
            share_identity: options.share_identity,
            no_abort: intent.flags & FLAG_RECEIVER_NO_ABORT != 0,
        };
        self.deliver_or_queue_ordered_record(record, now);
        Ok(i32::try_from(matched).unwrap_or(i32::MAX))
    }

    fn ordered_target_process_with(
        callers: &BTreeMap<u64, u64>,
        target: &OrderedReceiverTarget,
    ) -> OrderedProcess {
        match target {
            OrderedReceiverTarget::Dynamic(receiver) => OrderedProcess {
                app_thread: callers.get(&receiver.receiver).copied().unwrap_or(0),
                uid: receiver.owner_uid,
            },
            OrderedReceiverTarget::Manifest(receiver) => OrderedProcess {
                app_thread: 0,
                uid: receiver.owner_uid,
            },
        }
    }

    fn ordered_target_process(&self, target: &OrderedReceiverTarget) -> OrderedProcess {
        Self::ordered_target_process_with(&self.receiver_callers, target)
    }

    fn active_ordered_process(record: &OrderedBroadcastRecord) -> OrderedProcess {
        OrderedProcess {
            app_thread: record.current_app_thread,
            uid: record.current_uid,
        }
    }

    fn ordered_process_busy(&self, process: OrderedProcess) -> bool {
        self.ordered_broadcasts
            .iter()
            .any(|record| Self::active_ordered_process(record).same_process(process))
    }

    fn deliver_or_queue_ordered_record(
        &mut self,
        mut record: OrderedBroadcastRecord,
        now: std::time::Instant,
    ) {
        let Some(target) = record.targets.front() else {
            record.delivery_deadline = None;
            self.queue_ordered_finish(record);
            return;
        };
        let process = self.ordered_target_process(target);
        if self.ordered_process_busy(process) {
            record.delivery_deadline = None;
            self.pending_ordered_broadcasts.push(record);
            return;
        }
        self.start_ordered_record(record, now);
    }

    fn start_ordered_record(
        &mut self,
        mut record: OrderedBroadcastRecord,
        now: std::time::Instant,
    ) {
        let Some(target) = record.targets.pop_front() else {
            return;
        };
        let process = self.ordered_target_process(&target);
        let timeout = if record.intent.flags & FLAG_RECEIVER_FOREGROUND == 0 {
            BACKGROUND_BROADCAST_TIMEOUT
        } else {
            ORDERED_BROADCAST_TIMEOUT
        };
        match target {
            OrderedReceiverTarget::Dynamic(mut receiver) => {
                receiver.ordered = true;
                receiver.result_code = record.result_code;
                receiver.result_data = record.result_data.clone();
                receiver.result_extras = record.result_extras.clone();
                record.current_receiver = receiver.receiver;
                record.current_app_thread = process.app_thread;
                record.current_uid = receiver.owner_uid;
                record.delivery_deadline = Some(now + timeout);
                self.ordered_broadcasts.push(record);
                self.pending_receivers.push(receiver);
            }
            OrderedReceiverTarget::Manifest(mut receiver) => {
                receiver.ordered = record.ordered;
                receiver.result_code = record.result_code;
                receiver.result_data = record.result_data.clone();
                receiver.result_extras = record.result_extras.clone();
                record.current_receiver = 0;
                record.current_app_thread = 0;
                record.current_uid = receiver.owner_uid;
                record.delivery_deadline = Some(now + timeout);
                self.ordered_broadcasts.push(record);
                self.pending_manifest_receivers.push(receiver);
            }
        }
    }

    fn start_waiting_ordered_broadcasts(&mut self, now: std::time::Instant) {
        let mut index = 0;
        while index < self.pending_ordered_broadcasts.len() {
            let runnable = {
                let record = &self.pending_ordered_broadcasts[index];
                match record.targets.front() {
                    None => true,
                    Some(target) => {
                        let process =
                            Self::ordered_target_process_with(&self.receiver_callers, target);
                        !self.ordered_process_busy(process)
                    }
                }
            };
            if runnable {
                let record = self.pending_ordered_broadcasts.remove(index);
                self.deliver_or_queue_ordered_record(record, now);
            } else {
                index += 1;
            }
        }
    }

    /// Fail ordered receivers whose delivery exceeded
    /// [`ORDERED_BROADCAST_TIMEOUT`] and release their processes. Current
    /// result fields stay as they were, like AOSP `DELIVERY_TIMEOUT`.
    pub fn expire_ordered_broadcasts(&mut self, now: std::time::Instant) -> bool {
        let mut expired = Vec::new();
        let mut index = 0;
        while index < self.ordered_broadcasts.len() {
            let timed_out = self.ordered_broadcasts[index]
                .delivery_deadline
                .is_some_and(|deadline| now >= deadline);
            if timed_out {
                expired.push(self.ordered_broadcasts.remove(index));
            } else {
                index += 1;
            }
        }
        if expired.is_empty() {
            return false;
        }
        for mut record in expired {
            record.delivery_deadline = None;
            if record.current_receiver != 0 {
                let receiver = record.current_receiver;
                self.pending_receivers
                    .retain(|pending| pending.receiver != receiver);
            } else {
                let uid = record.current_uid;
                self.pending_manifest_receivers
                    .retain(|receiver| receiver.owner_uid != uid);
            }
            self.deliver_or_queue_ordered_record(record, now);
        }
        self.start_waiting_ordered_broadcasts(now);
        true
    }

    /// Earliest delivery deadline of an active ordered receiver.
    #[must_use]
    pub fn next_ordered_broadcast_deadline(&self) -> Option<std::time::Instant> {
        self.ordered_broadcasts
            .iter()
            .filter_map(|record| record.delivery_deadline)
            .min()
    }

    /// Drop one dead process from `receiver_callers`, fail its active ordered
    /// receiver, skip its queued ordered targets and return the receiver
    /// binders it owned.
    pub fn process_died(&mut self, app_thread: Option<u64>, uid: Option<u32>) -> Vec<u64> {
        let now = std::time::Instant::now();
        let dead_thread = app_thread.filter(|thread| *thread != 0);
        let dead_uid = uid.filter(|uid| *uid != 0);
        if dead_thread.is_none() && dead_uid.is_none() {
            return Vec::new();
        }
        let mut dead_receivers = BTreeSet::new();
        for receiver in &self.receivers {
            let caller = self
                .receiver_callers
                .get(&receiver.receiver)
                .copied()
                .unwrap_or(0);
            let by_thread = dead_thread.is_some_and(|thread| caller == thread);
            let by_uid = caller == 0 && dead_uid.is_some_and(|uid| receiver.uid == uid);
            if by_thread || by_uid {
                dead_receivers.insert(receiver.receiver);
            }
        }
        for (&receiver, &caller) in &self.receiver_callers {
            if dead_thread.is_some_and(|thread| caller == thread) {
                dead_receivers.insert(receiver);
            }
        }
        let is_dead_process = |process: OrderedProcess| -> bool {
            match dead_thread {
                Some(thread) if process.app_thread != 0 => process.app_thread == thread,
                _ => dead_uid.is_some_and(|uid| process.uid == uid),
            }
        };
        {
            let callers = &self.receiver_callers;
            let target_dead = |target: &OrderedReceiverTarget| -> bool {
                is_dead_process(Self::ordered_target_process_with(callers, target))
            };
            for record in &mut self.ordered_broadcasts {
                record.targets.retain(|target| !target_dead(target));
            }
            for record in &mut self.pending_ordered_broadcasts {
                record.targets.retain(|target| !target_dead(target));
            }
        }
        let mut dead_active = Vec::new();
        let mut index = self.ordered_broadcasts.len();
        while index > 0 {
            index -= 1;
            if is_dead_process(Self::active_ordered_process(&self.ordered_broadcasts[index])) {
                dead_active.push(self.ordered_broadcasts.remove(index));
            }
        }
        dead_active.reverse();
        if !dead_receivers.is_empty() {
            self.pending_receivers
                .retain(|pending| !dead_receivers.contains(&pending.receiver));
        }
        if let Some(uid) = dead_uid {
            self.pending_manifest_receivers
                .retain(|receiver| receiver.owner_uid != uid);
        }
        self.receivers
            .retain(|receiver| !dead_receivers.contains(&receiver.receiver));
        self.receiver_callers
            .retain(|receiver, _| !dead_receivers.contains(receiver));
        for mut record in dead_active {
            record.delivery_deadline = None;
            self.deliver_or_queue_ordered_record(record, now);
        }
        self.start_waiting_ordered_broadcasts(now);
        dead_receivers.into_iter().collect()
    }

    fn queue_ordered_finish(&mut self, record: OrderedBroadcastRecord) {
        if record.finished_receiver == 0 {
            return;
        }
        self.pending_receivers.push(PendingReceiver {
            receiver: record.finished_receiver,
            owner_package: String::new(),
            owner_uid: raydo_parcel::calling_uid(),
            intent: record.intent,
            sender: BroadcastSender::system(),
            result_code: record.result_code,
            result_data: record.result_data,
            result_extras: record.result_extras,
            ordered: false,
            initial_sticky: false,
        });
    }

    /// Whether a manifest receiver is still the active receiver of an ordered
    /// broadcast record, so a deferred delivery is not stale after a timeout.
    pub(crate) fn manifest_receiver_still_active(
        &self,
        receiver: &PendingManifestReceiver,
    ) -> bool {
        self.ordered_broadcasts.iter().any(|record| {
            record.current_receiver == 0
                && record.current_uid == receiver.owner_uid
                && record.intent == receiver.intent
        })
    }

    /// The manifest receivers of unordered broadcasts that wait for their process,
    /// from the `first` waiting broadcast on.
    pub(crate) fn waiting_manifest_receivers(&self, first: usize) -> Vec<PendingManifestReceiver> {
        self.pending_ordered_broadcasts
            .iter()
            .skip(first)
            .filter(|record| !record.ordered)
            .filter_map(|record| match record.targets.front() {
                Some(OrderedReceiverTarget::Manifest(receiver)) => Some(receiver.clone()),
                _ => None,
            })
            .collect()
    }

    /// Start the waiting unordered manifest receivers of a broadcast that the Host
    /// sent, from the `first` waiting broadcast on, unless their process has an
    /// ordered receiver or an earlier broadcast waits for it.
    ///
    /// On a device the next activity starts only after the pause of the current one,
    /// so the receivers of a control op run before the activity that it starts. Raydo
    /// starts this activity at once. Unordered receivers have no results to mix up.
    pub(crate) fn start_injected_broadcasts(&mut self, first: usize) {
        let now = std::time::Instant::now();
        let waiting = self
            .pending_ordered_broadcasts
            .split_off(first.min(self.pending_ordered_broadcasts.len()));
        for mut record in waiting {
            let process = match (record.ordered, record.targets.front()) {
                (false, Some(target)) => Some(self.ordered_target_process(target)),
                _ => None,
            };
            let free = process.is_some_and(|process| {
                let ordered = self.ordered_broadcasts.iter().any(|active| {
                    active.ordered && Self::active_ordered_process(active).same_process(process)
                });
                let earlier = self.pending_ordered_broadcasts.iter().any(|waiting| {
                    waiting.targets.front().is_some_and(|target| {
                        self.ordered_target_process(target).same_process(process)
                    })
                });
                !ordered && !earlier
            });
            if free {
                self.start_ordered_record(record, now);
            } else {
                record.delivery_deadline = None;
                self.pending_ordered_broadcasts.push(record);
            }
        }
    }

    /// The number of broadcasts that wait for a busy process.
    pub(crate) fn waiting_broadcasts(&self) -> usize {
        self.pending_ordered_broadcasts.len()
    }

    /// A manifest receiver could not reach its process, so no `finishReceiver` comes:
    /// continue with the next receiver, as AOSP does after `DELIVERY_FAILURE`.
    pub(crate) fn manifest_receiver_undelivered(&mut self, receiver: &PendingManifestReceiver) {
        let now = std::time::Instant::now();
        let active = self.ordered_broadcasts.iter().position(|record| {
            record.current_receiver == 0
                && record.current_uid == receiver.owner_uid
                && record.ordered == receiver.ordered
                && record.intent == receiver.intent
        });
        if let Some(index) = active {
            let mut record = self.ordered_broadcasts.remove(index);
            record.delivery_deadline = None;
            self.deliver_or_queue_ordered_record(record, now);
            self.start_waiting_ordered_broadcasts(now);
        }
    }

    /// `IActivityManager.finishReceiver`: one receiver finished. Only an ordered
    /// broadcast takes the result (`BroadcastQueueModernImpl.finishReceiverLocked`).
    pub fn finish_receiver(
        &mut self,
        receiver: u64,
        result_code: i32,
        result_data: Option<String>,
        result_extras: Option<Bundle>,
        abort: bool,
    ) -> bool {
        let now = std::time::Instant::now();
        let caller_uid = raydo_parcel::calling_uid();
        let index = self.ordered_broadcasts.iter().position(|record| {
            if record.current_receiver != 0 {
                (record.current_app_thread != 0 && record.current_app_thread == receiver)
                    || record.current_receiver == receiver
            } else {
                caller_uid == 0 || record.current_uid == caller_uid
            }
        });
        let Some(index) = index else {
            return false;
        };
        let mut record = self.ordered_broadcasts.remove(index);
        if record.ordered {
            record.result_code = result_code;
            record.result_data = result_data;
            record.result_extras = result_extras;
        }
        record.delivery_deadline = None;
        if abort && !record.no_abort {
            self.queue_ordered_finish(record);
        } else {
            self.deliver_or_queue_ordered_record(record, now);
        }
        self.start_waiting_ordered_broadcasts(now);
        true
    }

    pub(crate) fn notify_cancelled_intent_senders(&mut self) {
        self.pending_intent_deliveries
            .extend(self.intent_senders.drain_cancel_listener_deliveries());
        let cancelled = self.intent_senders.drain_cancelled();
        if cancelled.is_empty() {
            return;
        }
        let Some(alarm) = self.alarm.clone() else {
            return;
        };
        let mut clock_changed = false;
        {
            let mut alarm = alarm
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for binder in cancelled {
                if alarm.remove(Some(raydo_parcel::BinderId(binder)), None) > 0
                    && alarm.take_clock_change()
                {
                    clock_changed = true;
                }
            }
        }
        if clock_changed {
            let intent = crate::alarm_manager::next_alarm_clock_intent();
            let _ = self.broadcast(&intent, 0, 0, None, &BroadcastSender::system());
        }
    }

    /// `getContentProvider`: the published provider holder for `authority`.
    #[must_use]
    pub fn get_content_provider(&self, authority: &str) -> Option<ProviderRecord> {
        if authority == "settings" {
            return Some(ProviderRecord {
                authority: "settings".into(),
                package: "com.android.providers.settings".into(),
                class: "SettingsProvider".into(),
                binder: 0,
                init_order: 0,
            });
        }
        self.providers.get(authority).cloned()
    }

    /// `publishContentProviders`: record the app's provider binders.
    pub fn publish_content_providers(&mut self, entries: Vec<ProviderRecord>) {
        for entry in entries {
            for auth in entry.authority.split(';').filter(|s| !s.is_empty()) {
                let mut cloned = entry.clone();
                cloned.authority = auth.to_string();
                self.providers.insert(auth.to_string(), cloned);
            }
        }
    }

    pub fn remove_content_providers_matching<F>(&mut self, mut predicate: F)
    where
        F: FnMut(&str, &ProviderRecord) -> bool,
    {
        self.providers
            .retain(|authority, record| !predicate(authority, record));
    }

    /// Drain the queued launches (runtime materialises the transactions).
    pub fn take_pending_launches(&mut self) -> Vec<PendingLaunch> {
        std::mem::take(&mut self.pending_launches)
    }

    /// Drain the queued `IServiceConnection` deliveries.
    pub fn take_pending_binds(&mut self) -> Vec<PendingBind> {
        std::mem::take(&mut self.pending_binds)
    }

    /// Drain the queued `IIntentReceiver` deliveries.
    pub fn take_pending_receivers(&mut self) -> Vec<PendingReceiver> {
        std::mem::take(&mut self.pending_receivers)
    }

    /// Drain the manifest-receiver matches the owning process must instantiate.
    pub fn take_pending_manifest_receivers(&mut self) -> Vec<PendingManifestReceiver> {
        std::mem::take(&mut self.pending_manifest_receivers)
    }

    fn auto_remove_for_flags(&self, package: &str, class: &str, flags: i32) -> bool {
        if self.manifests.activity_auto_remove_from_recents(package, class) {
            return true;
        }
        let document_mode = self.manifests.activity_document_launch_mode(package, class);
        flags & (NEW_DOCUMENT | RETAIN_IN_RECENTS) == NEW_DOCUMENT && document_mode == 0
    }

    fn create_task(&mut self, component: &DeclaredComponent, intent: &IntentFacts) -> i32 {
        let max_recents = self
            .manifests
            .activity_max_recents(&component.package, &component.class);
        let auto_remove =
            self.auto_remove_for_flags(&component.package, &component.class, intent.flags);
        let id = self.next_task_id;
        self.next_task_id += 1;
        self.tasks.push(Task {
            id,
            activities: Vec::new(),
            root: Some(
                self.manifests
                    .task_root(&component.package, &component.class),
            ),
            base_intent: Some(intent.clone()),
            auto_remove_from_recents: auto_remove,
            max_recents,
        });
        self.touch_recency(id);
        self.trim_document_recents_for(id);
        id
    }

    fn touch_recency(&mut self, task_id: i32) {
        self.hidden_recents.remove(&task_id);
        self.next_recency += 1;
        self.task_recency.insert(task_id, self.next_recency);
    }

    pub(crate) fn forget_task_recency(&mut self, task_id: i32) {
        self.hidden_recents.remove(&task_id);
        self.task_recency.remove(&task_id);
    }

    pub(crate) fn task_by_id(&self, task_id: i32) -> Option<&Task> {
        self.tasks
            .iter()
            .find(|t| t.id == task_id)
            .or_else(|| self.retained_tasks.iter().find(|t| t.id == task_id))
    }

    /// Front-to-back recent task ids: active and retained tasks in recency
    /// order, skipping tasks trimmed from recents.
    pub(crate) fn ordered_recent_task_ids(&self) -> Vec<i32> {
        // Active tasks already have their front-to-back order in `tasks`.
        let mut ordered: Vec<(i32, u64)> = self
            .tasks
            .iter()
            .rev()
            .filter(|task| !self.hidden_recents.contains(&task.id))
            .map(|task| {
                (
                    task.id,
                    self.task_recency.get(&task.id).copied().unwrap_or(0),
                )
            })
            .collect();
        let mut retained: Vec<(i32, u64)> = self
            .retained_tasks
            .iter()
            .map(|task| {
                (
                    task.id,
                    self.task_recency.get(&task.id).copied().unwrap_or(0),
                )
            })
            .collect();
        retained.sort_by(|a, b| b.1.cmp(&a.1));
        for entry in retained {
            let position = ordered
                .iter()
                .position(|(_, recency)| *recency < entry.1)
                .unwrap_or(ordered.len());
            ordered.insert(position, entry);
        }
        ordered.into_iter().map(|(id, _)| id).collect()
    }

    fn is_home_task(task: &Task) -> bool {
        task.base_intent.as_ref().is_some_and(is_home_intent)
    }

    fn task_returns_to_home(task: &Task) -> bool {
        task.base_intent.as_ref().is_some_and(|intent| {
            intent.flags & (NEW_TASK | TASK_ON_HOME) == NEW_TASK | TASK_ON_HOME
        })
    }

    fn apply_task_intent(
        &mut self,
        task_id: i32,
        component: &DeclaredComponent,
        intent: &IntentFacts,
        update_max_recents: bool,
    ) {
        let auto_remove = self.auto_remove_for_flags(
            &component.package,
            &component.class,
            intent.flags,
        );
        let max_recents = update_max_recents.then(|| {
            self.manifests
                .activity_max_recents(&component.package, &component.class)
        });
        if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
            task.base_intent = Some(intent.clone());
            task.auto_remove_from_recents = auto_remove;
            if let Some(max) = max_recents {
                task.max_recents = max;
            }
        }
    }

    fn update_task_on_home_flag(&mut self, task_id: i32, launch_flags: i32) {
        if let Some(intent) = self
            .tasks
            .iter_mut()
            .find(|t| t.id == task_id)
            .and_then(|task| task.base_intent.as_mut())
        {
            if launch_flags & TASK_ON_HOME != 0 {
                intent.flags |= TASK_ON_HOME;
            } else {
                intent.flags &= !TASK_ON_HOME;
            }
        }
    }

    /// `RecentTasks.findRemoveIndexForTask` / `removeForAddTask`: trim the
    /// oldest matching document recents entry beyond `maxRecents`.
    fn trim_document_recents_for(&mut self, new_task_id: i32) {
        let Some(new_task) = self.task_by_id(new_task_id).cloned() else {
            return;
        };
        let Some(intent) = new_task.base_intent.clone() else {
            return;
        };
        if intent.flags & NEW_DOCUMENT == 0 {
            return;
        }
        let multi_tasks_allowed = intent.flags & (NEW_TASK | NEW_DOCUMENT) != 0
            && intent.flags & MULTIPLE_TASK != 0;
        let mut max_recents = new_task.recents_limit() - 1;
        let new_affinity = new_task
            .root
            .as_ref()
            .and_then(|root| root.affinity.clone())
            .filter(|affinity| !affinity.is_empty());
        let mut candidate = None;
        for task_id in self.ordered_recent_task_ids() {
            if task_id == new_task_id {
                continue;
            }
            let Some(other) = self.task_by_id(task_id).cloned() else {
                continue;
            };
            let other_intent = other.base_intent.clone();
            let other_is_document = other_intent
                .as_ref()
                .is_some_and(|other_intent| other_intent.flags & NEW_DOCUMENT != 0);
            let same_affinity = new_affinity.is_some()
                && other
                    .root
                    .as_ref()
                    .and_then(|root| root.affinity.as_ref())
                    .is_some_and(|affinity| Some(affinity) == new_affinity.as_ref());
            let same_intent = other_intent
                .as_ref()
                .is_some_and(|other_intent| intent_filter_equals(&intent, other_intent));
            let both_documents = other_is_document;
            if !same_affinity && !same_intent && !both_documents {
                continue;
            }
            if both_documents {
                let same_activity = new_task.root.as_ref().zip(other.root.as_ref()).is_some_and(
                    |(left, right)| {
                        left.package == right.package && left.class == right.class
                    },
                );
                if !same_activity {
                    continue;
                }
                if max_recents > 0 {
                    max_recents -= 1;
                    if !same_intent || multi_tasks_allowed {
                        continue;
                    }
                }
            } else {
                // Document entries only trim other document entries.
                continue;
            }
            candidate = Some(task_id);
            break;
        }
        let Some(candidate) = candidate else {
            return;
        };
        if let Some(index) = self.tasks.iter().position(|t| t.id == candidate) {
            let has_live = !self.tasks[index].activities.is_empty();
            if has_live {
                self.hidden_recents.insert(candidate);
            } else {
                self.tasks.remove(index);
                self.task_recency.remove(&candidate);
            }
        } else {
            self.retained_tasks.retain(|task| task.id != candidate);
            self.task_recency.remove(&candidate);
        }
    }

    fn task_mut(&mut self, id: i32) -> &mut Task {
        self.tasks
            .iter_mut()
            .find(|t| t.id == id)
            .expect("task exists")
    }
}

// ---------------------------------------------------------------------------
// Activity start flags
// ---------------------------------------------------------------------------

/// `Intent.FLAG_ACTIVITY_NEW_TASK`.
const NEW_TASK: i32 = 0x1000_0000;
/// `Intent.FLAG_ACTIVITY_CLEAR_TOP`.
const CLEAR_TOP: i32 = 0x0400_0000;
/// `Intent.FLAG_ACTIVITY_SINGLE_TOP` (MPROC7).
const SINGLE_TOP: i32 = 0x2000_0000;
/// `Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED`: AOSP uses it inside
/// `ActivityStarter` only when an existing task is reused for a **new root**
/// (the task is reset to its root activity before the start,
/// `Task.resetTaskIfNeeded`). Raydo keeps one task per process and a launch is
/// always that task's root, so there is nothing to reset: accepting the flag is
/// the faithful read, not a silently ignored semantic difference, because
/// `NEW_TASK` already selects the same behaviour. RefApp's `LauncherActivity`
/// starts `MainActivity` with `NEW_TASK|RESET_TASK_IF_NEEDED` (`0x10200000`),
/// which is why the strict set below has to name it.
const RESET_TASK_IF_NEEDED: i32 = 0x0020_0000;
/// `Intent.FLAG_ACTIVITY_MULTIPLE_TASK`: with `NEW_TASK`, always start a fresh
/// task instead of bringing a matching task to the front.
const MULTIPLE_TASK: i32 = 0x0800_0000;
/// `Intent.FLAG_ACTIVITY_CLEAR_TASK`: AOSP (`Intent.java:7443`,
/// `ActivityStarter.java:2279`) honours it only together with
/// `FLAG_ACTIVITY_NEW_TASK`. Without `NEW_TASK` it is ignored.
const CLEAR_TASK: i32 = 0x0000_8000;
/// `Intent.FLAG_ACTIVITY_NO_ANIMATION`: C1 has no window transition animation,
/// so the flag has no visible effect; the intent keeps it for the app.
pub(crate) const NO_ANIMATION: i32 = 0x0001_0000;
/// `Intent.FLAG_ACTIVITY_NO_USER_ACTION`: clears `PauseActivityItem`'s
/// `mUserLeaving` (`ActivityStarter.java:2520`), so the previous activity does
/// not receive `onUserLeaveHint`.
pub(crate) const NO_USER_ACTION: i32 = 0x0004_0000;
/// `Intent.FLAG_ACTIVITY_NO_HISTORY`: the activity finishes instead of staying
/// in the back stack when it stops (`ActivityRecord.isNoHistory`,
/// `ActivityRecord.stopIfPossible`).
pub(crate) const NO_HISTORY: i32 = 0x4000_0000;
/// `Intent.FLAG_ACTIVITY_FORWARD_RESULT`: the started activity inherits the
/// caller's result target (`ActivityStarter.executeRequest`).
pub(crate) const FORWARD_RESULT: i32 = 0x0200_0000;
/// `Intent.FLAG_ACTIVITY_REORDER_TO_FRONT`: move an existing instance in the
/// task to the top instead of creating a second one
/// (`ActivityStarter.complyActivityFlags`, `Task.moveActivityToFront`).
pub(crate) const REORDER_TO_FRONT: i32 = 0x0002_0000;
/// `Intent.FLAG_ACTIVITY_EXCLUDE_FROM_RECENTS` (`Intent.java`).
pub(crate) const EXCLUDE_FROM_RECENTS: i32 = 0x0080_0000;
/// `Intent.FLAG_ACTIVITY_NEW_DOCUMENT` (also the deprecated
/// `FLAG_ACTIVITY_CLEAR_WHEN_TASK_RESET` bit).
pub(crate) const NEW_DOCUMENT: i32 = 0x0008_0000;
/// `Intent.FLAG_ACTIVITY_RETAIN_IN_RECENTS`.
pub(crate) const RETAIN_IN_RECENTS: i32 = 0x0000_2000;
/// `Intent.FLAG_ACTIVITY_TASK_ON_HOME`.
pub(crate) const TASK_ON_HOME: i32 = 0x0000_4000;
/// `Intent.FLAG_ACTIVITY_PREVIOUS_IS_TOP`.
pub(crate) const PREVIOUS_IS_TOP: i32 = 0x0100_0000;
/// `Intent.FLAG_ACTIVITY_BROUGHT_TO_FRONT`: the system sets it when a start
/// reuses an existing task that was not the front task
/// (`ActivityStarter.getReusableTask`).
pub(crate) const BROUGHT_TO_FRONT: i32 = 0x0040_0000;
/// `Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`: the system sets it when a
/// task without a running root activity is restored from recents
/// (`ActivityTaskSupervisor.startActivityFromRecents`).
pub(crate) const LAUNCHED_FROM_HISTORY: i32 = 0x0010_0000;
/// `Intent.FLAG_ACTIVITY_LAUNCH_ADJACENT`: split-screen adjacent launch.
/// `ActivityStarter.computeLaunchingTaskFlags` strips it without `NEW_TASK` or
/// a source activity; on a phone without split screen it launches normally.
pub(crate) const LAUNCH_ADJACENT: i32 = 0x0000_1000;
/// `Intent.FLAG_ACTIVITY_MATCH_EXTERNAL`: instant-app resolution hint. Raydo has
/// no instant apps, so the flag is carried unchanged and has no other effect.
pub(crate) const MATCH_EXTERNAL: i32 = 0x0000_0800;
/// `Intent.FLAG_ACTIVITY_REQUIRE_NON_BROWSER`: a web intent that only resolves
/// to browser filters returns `START_NOT_FOUND`.
pub(crate) const REQUIRE_NON_BROWSER: i32 = 0x0000_0400;
/// `Intent.FLAG_ACTIVITY_REQUIRE_DEFAULT`: an ambiguous implicit resolution
/// returns `START_NOT_FOUND` instead of showing the chooser.
pub(crate) const REQUIRE_DEFAULT: i32 = 0x0000_0200;
/// `ActivityTaskManager.getDefaultAppRecentsLimitStatic` (48 / 6).
const DEFAULT_APP_RECENTS_LIMIT: i32 = 8;
/// `ActivityTaskManager.getMaxAppRecentsLimitStatic` (48 / 2).
const MAX_APP_RECENTS_LIMIT: i32 = 24;
/// Plain `Intent` flags API 34 defines for activity starts: they stay on the
/// intent. Raydo has no background-start gate (`FROM_BACKGROUND`), no package
/// stopped state (`EXCLUDE_STOPPED_PACKAGES`/`INCLUDE_STOPPED_PACKAGES`), no
/// direct-boot locked user (`DIRECT_BOOT_AUTO`), and no resolution log channel
/// (`DEBUG_LOG_RESOLUTION`). None changes what the app sees.
pub(crate) const PLAIN_INTENT_FLAGS: i32 = 0x0000_0004
    | 0x0000_0008
    | 0x0000_0010
    | 0x0000_0020
    | 0x0000_0100;
/// `ActivityManager.START_FLAG_ONLY_IF_NEEDED` (`Activity.startActivityIfNeeded`),
/// the only Binder `startFlags` bit Raydo honours.
pub(crate) const START_FLAG_ONLY_IF_NEEDED: i32 = 1;

/// Four `Intent.FLAG_GRANT_*_URI_PERMISSION` bits (`Intent.java:7100-7166`):
/// the intent carries them to the launched activity unchanged. Raydo has no
/// cross-process content-URI permission check, so the grant needs no extra
/// state.
const INTENT_URI_GRANT_FLAGS: i32 = crate::intents::FLAG_GRANT_READ_URI_PERMISSION
    | crate::intents::FLAG_GRANT_WRITE_URI_PERMISSION
    | crate::intents::FLAG_GRANT_PERSISTABLE_URI_PERMISSION
    | crate::intents::FLAG_GRANT_PREFIX_URI_PERMISSION;

/// `ActivityStarter` ignores undefined `Intent` flag bits and carries them on
/// the launched intent. The named flags below are the API 34 activity flags
/// Raydo models; every other intent bit has no behaviour on the emulator phone.
const HONOURED_INTENT_FLAGS: i32 = NEW_TASK
    | CLEAR_TOP
    | SINGLE_TOP
    | RESET_TASK_IF_NEEDED
    | MULTIPLE_TASK
    | CLEAR_TASK
    | NO_HISTORY
    | FORWARD_RESULT
    | REORDER_TO_FRONT
    | EXCLUDE_FROM_RECENTS
    | NEW_DOCUMENT
    | RETAIN_IN_RECENTS
    | TASK_ON_HOME
    | PREVIOUS_IS_TOP
    | BROUGHT_TO_FRONT
    | LAUNCHED_FROM_HISTORY
    | LAUNCH_ADJACENT
    | MATCH_EXTERNAL
    | REQUIRE_NON_BROWSER
    | REQUIRE_DEFAULT
    | NO_USER_ACTION
    | NO_ANIMATION
    | INTENT_URI_GRANT_FLAGS;

/// `UserController.handleIncomingUser`: the root and system uids may use any
/// user, and `USER_CURRENT_OR_SELF` (-3) falls back to the caller's user.
pub(crate) fn registers_for_another_user(user_id: i32, calling_uid: u32) -> bool {
    const USER_CURRENT_OR_SELF: i32 = -3;
    user_id != USER_CURRENT_OR_SELF
        && !matches!(calling_uid, 0 | crate::permissions::SYSTEM_UID)
        && u32::try_from(user_id).ok() != Some(calling_uid / 100_000)
}

/// Refuse a start whose Binder `startFlags` hold a bit Raydo does not honour.
/// `Intent` flags are never refused: `ActivityStarter` only reads defined bits
/// and delivers the rest unchanged.
pub(crate) fn check_start_flags(start_flags: i32, intent_flags: i32) -> Result<()> {
    let _ = (
        intent_flags,
        HONOURED_INTENT_FLAGS,
        INTENT_URI_GRANT_FLAGS,
        PLAIN_INTENT_FLAGS,
        NO_ANIMATION,
        NO_USER_ACTION,
    );
    if start_flags & !(START_FLAG_ONLY_IF_NEEDED | NEW_TASK) == 0 {
        return Ok(());
    }
    let method = format!("startActivity startFlags {start_flags:#x}");
    Err(ServiceError::UnsupportedAndroidApi {
        interface: "android.app.IActivityManager".into(),
        code: 14,
        method,
    })
}

// ---------------------------------------------------------------------------
// AIDL argument indices
// ---------------------------------------------------------------------------

/// The argument positions of a `startActivity*` transaction, pinned against the
/// Android 14 bytecode (`.cache/boot/android-34/dex/framework/classes.dex`,
/// `IActivityManager$Stub$Proxy`/`IActivityTaskManager$Stub$Proxy`).
///
/// `IActivityManager.startActivity` writes, in order: caller, callingPackage,
/// `Intent`, resolvedType, resultTo, resultWho, **requestCode**, **startFlags**,
/// profilerInfo, bOptions. `IActivityManager.startActivityWithFeature` inserts
/// `callingFeatureId` after `callingPackage`; `IActivityTaskManager.startActivity`
/// already has that field. The proxy disassembly in the evidence command
/// `dexdump .../framework/classes.dex` shows `writeInt` (requestCode)
/// immediately followed by `writeInt` (startFlags), which is what these
/// indices encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartActivityArgs {
    /// `Intent` argument (a `writeTypedObject`).
    pub intent: usize,
    /// `resultTo` (`IBinder`).
    pub result_to: usize,
    /// `resultWho` (`String`).
    pub result_who: usize,
    /// `requestCode` (`int`).
    pub request_code: usize,
    /// `startFlags` (`int`).
    pub flags: usize,
    /// `bOptions` (`Bundle`, a typed object).
    pub options: usize,
}

/// Argument positions for `startActivity`/`startActivityWithFeature`/
/// `startActivityAsUser` on either activity-manager interface.
///
/// Returns `None` for any other method.
#[must_use]
pub fn start_activity_args(interface: &str, method: &str) -> Option<StartActivityArgs> {
    let method_offset = match method {
        "startActivity" | "startActivityAsUser" => 0,
        // `startActivityWithFeature` inserts `String callingFeatureId` after
        // `String callingPackage` on `IActivityManager` only.
        "startActivityWithFeature" => 1,
        _ => return None,
    };
    // `IActivityTaskManager` carries `callingFeatureId` on every start.
    let interface_offset = usize::from(interface.ends_with("IActivityTaskManager"));
    let base = method_offset + interface_offset;
    Some(StartActivityArgs {
        intent: 2 + base,
        result_to: 4 + base,
        result_who: 5 + base,
        request_code: 6 + base,
        flags: 7 + base,
        options: 9 + base,
    })
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// Dispatch an `IActivityManager`/`IActivityTaskManager` transaction to the
/// AMS state machine. Returns `Ok(None)` when the method is not an AMS method
/// (the caller then raises `UNSUPPORTED_ANDROID_API`).
pub fn dispatch(
    state: &mut AmsState,
    interface: &str,
    method: &MethodInfo,
    args: &[Value],
) -> Result<Option<CallResult>> {
    dispatch_with_caller(state, interface, method, args, Some(crate::atms::PRIMARY_PROCESS_TAG))
}

/// Dispatch an `IActivityManager`/`IActivityTaskManager` transaction with an
/// explicit `caller_tag` (used by `AtmsService::call` so cross-process calls
/// into tag 0 record the caller rather than pretending tag 0 asked itself).
pub const BROADCAST_OPTION_FLAGS: &str = "android:broadcast.flags";
pub const BROADCAST_OPTION_REQUIRE_ALL: &str = "android:broadcast.requireAllOfPermissions";
pub const BROADCAST_OPTION_REQUIRE_NONE: &str = "android:broadcast.requireNoneOfPermissions";
pub const BROADCAST_FLAG_SHARE_IDENTITY: i32 = 1 << 4;
pub const RECEIVER_VISIBLE_TO_INSTANT_APPS: i32 = 0x1;
pub const RECEIVER_EXPORTED: i32 = 0x2;
pub const RECEIVER_NOT_EXPORTED: i32 = 0x4;

/// `ActivityManager.BROADCAST_STICKY_CANT_HAVE_PERMISSION`.
const BROADCAST_STICKY_CANT_HAVE_PERMISSION: i32 = -1;

/// What a `broadcastIntent` caller asked for beyond the intent itself.
#[derive(Debug, Default, Clone, Copy)]
pub struct BroadcastOptions<'a> {
    /// `BroadcastOptions.setShareIdentityEnabled`.
    pub share_identity: bool,
    /// `requiredPermissions` (`sendBroadcast(intent, receiverPermission)`): the
    /// receiving app must hold every one of them.
    pub required_permissions: &'a [String],
    /// `excludedPermissions` (`BroadcastOptions.setRequireNoneOfPermissions`):
    /// a receiver holding any one of them is skipped.
    pub excluded_permissions: &'a [String],
    /// `appOp` (`sendOrderedBroadcast(..., appOp, ...)`): each receiver must
    /// be allowed this operation.
    pub app_op: Option<i32>,
    /// `resultExtras` (`broadcastIntent`'s initial result extras).
    pub result_extras: Option<&'a Bundle>,
    /// Optional package-visibility allowlist of receiver UIDs.
    pub allowed_uids: Option<&'a std::collections::BTreeSet<u32>>,
}

/// Protected actions Raydo itself sends, refused for a guest sender even when
/// the image's own list ([`framework_protected_broadcasts`]) cannot be read.
const PROTECTED_BROADCAST_ACTIONS: &[&str] = &[
    "android.intent.action.BATTERY_CHANGED",
    "android.intent.action.BATTERY_LOW",
    "android.intent.action.BATTERY_OKAY",
    "android.intent.action.ACTION_POWER_CONNECTED",
    "android.intent.action.ACTION_POWER_DISCONNECTED",
    "android.intent.action.DEVICE_STORAGE_LOW",
    "android.intent.action.DEVICE_STORAGE_OK",
    "android.intent.action.DEVICE_STORAGE_FULL",
    "android.intent.action.DEVICE_STORAGE_NOT_FULL",
    "android.intent.action.BOOT_COMPLETED",
    "android.intent.action.LOCALE_CHANGED",
    "android.intent.action.TIMEZONE_CHANGED",
    "android.intent.action.TIME_SET",
];

fn caller_is_system(uid: u32) -> bool {
    uid == 0 || uid == crate::permissions::SYSTEM_UID
}

fn receiver_exported(flags: i32) -> bool {
    flags & RECEIVER_NOT_EXPORTED == 0
}

/// The `<protected-broadcast>` names of a framework APK, or why they cannot be read.
fn load_protected_broadcasts(
    path: Option<std::path::PathBuf>,
) -> std::result::Result<BTreeSet<String>, String> {
    let path = path.ok_or_else(|| "framework-res.apk was not found".to_string())?;
    let manifest = raydo_apk::Apk::open(&path)
        .and_then(|apk| apk.manifest())
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if manifest.protected_broadcasts.is_empty() {
        return Err(format!("{}: no <protected-broadcast> entries", path.display()));
    }
    Ok(manifest.protected_broadcasts.into_iter().collect())
}

fn framework_protected_broadcasts() -> std::result::Result<&'static BTreeSet<String>, String> {
    static PROTECTED: std::sync::OnceLock<std::result::Result<BTreeSet<String>, String>> =
        std::sync::OnceLock::new();
    PROTECTED
        .get_or_init(|| {
            load_protected_broadcasts(crate::workspace_path(
                ".cache/boot/android-34/framework-res.apk",
            ))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// `IPackageManager.isProtectedBroadcast(String)`: whether `action` is one of
/// the platform's `<protected-broadcast>` actions.
pub(crate) fn is_protected_broadcast(action: &str) -> bool {
    PROTECTED_BROADCAST_ACTIONS.contains(&action)
        || framework_protected_broadcasts().is_ok_and(|set| set.contains(action))
}

fn broadcast_shares_identity(options: Option<&Bundle>) -> bool {
    options
        .and_then(|bundle| bundle.get(BROADCAST_OPTION_FLAGS))
        .and_then(Value::as_int)
        .is_some_and(|flags| flags & BROADCAST_FLAG_SHARE_IDENTITY != 0)
}

fn bundle_string_array(bundle: Option<&Bundle>, key: &str) -> Vec<String> {
    match bundle.and_then(|bundle| bundle.get(key)) {
        Some(Value::StringArray(Some(items))) | Some(Value::StringList(Some(items))) => {
            items.iter().flatten().cloned().collect()
        }
        _ => Vec::new(),
    }
}

fn ordered_broadcast_unsupported() -> ServiceError {
    ServiceError::UnsupportedAndroidApi {
        interface: "android.app.IActivityManager".into(),
        code: 14,
        method: "sticky ordered broadcast (a sticky broadcast cannot be delivered sequentially)"
            .into(),
    }
}

/// The `Bundle` a nullable typed-object argument carries.
fn typed_bundle_at(args: &[Value], index: usize) -> Option<Bundle> {
    match args.get(index) {
        Some(Value::Bundle(bundle)) => bundle.clone(),
        Some(Value::TypedObject(Parcelable::Ordered { class, values }))
            if class == "android.os.Bundle" =>
        {
            values.first().and_then(Value::as_bundle).cloned()
        }
        _ => None,
    }
}

/// Decode an `Intent` argument, or `None` when `value` does not hold one.
pub(crate) fn intent_from_value(value: &Value) -> Option<IntentFacts> {
    value
        .as_parcelable()
        .map(IntentFacts::from_parcelable)
        .or_else(|| value.as_bundle().map(intent_from_bundle))
}

pub fn dispatch_with_caller(
    state: &mut AmsState,
    interface: &str,
    method: &MethodInfo,
    args: &[Value],
    caller_tag: Option<u32>,
) -> Result<Option<CallResult>> {
    let value = |i: usize| args.get(i);
    let intent = |i: usize| -> Result<IntentFacts> {
        value(i)
            .and_then(intent_from_value)
            .ok_or_else(|| ServiceError::BadRequest {
                interface: interface.to_string(),
                method: method.name.clone(),
                detail: format!("arg {i}: expected a reduced android.content.Intent"),
            })
    };

    let reply = match method.name.as_str() {
        "startInstrumentation" => {
            let component = value(0)
                .and_then(Value::as_parcelable)
                .and_then(|parcelable| match parcelable {
                    Parcelable::Ordered { class, values }
                        if class == "android.content.ComponentName" =>
                    {
                        match (values.first().and_then(Value::as_str), values.get(1).and_then(Value::as_str)) {
                            (Some(package), Some(class)) => {
                                Some((package.to_string(), class.to_string()))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                });
            let declared = component.as_ref().is_some_and(|(package, class)| {
                state.pms.as_ref().is_some_and(|pms| {
                    let pms = pms.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    pms.lookup(Some(package)).is_some_and(|record| {
                        let fq = raydo_apk::manifest::fq_name(package, class);
                        record
                            .instrumentations
                            .iter()
                            .any(|inst| inst.name == *class || inst.name == fq)
                    })
                })
            });
            if declared {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: "startInstrumentation (active instrumentation is not supported)".into(),
                });
            }
            vec![Value::Bool(false)]
        }
        "startActivity" | "startActivityWithFeature" | "startActivityAsUser" => {
            let positions = start_activity_args(interface, &method.name).ok_or_else(|| {
                ServiceError::BadRequest {
                    interface: interface.to_string(),
                    method: method.name.clone(),
                    detail: "no startActivity argument layout".into(),
                }
            })?;
            let intent = intent(positions.intent)?;
            let start_flags = value(positions.flags).and_then(Value::as_int).unwrap_or(0);
            check_start_flags(start_flags, intent.flags)?;
            // MODNOTIF2 / SYSUI1: `Activity.requestPermissions` starts an Intent
            // at the permission controller package (`buildRequestPermissionsIntent`,
            // `PackageManager.java:7049`). ADR-0029 amendment: the dialog is the
            // `com.android.permissioncontroller` system app. The host routes the
            // framework's own request there when that package is installed in
            // this session and the `permissions` module has dialogs on; otherwise
            // the structured `PERMISSION_UI_UNAVAILABLE` stands (never a silent
            // grant, never "activity not found", which looks like an app bug).
            let intent = match crate::permissions::permission_request(&intent) {
                Some(request) => {
                    if !state.permission_dialog_available(&intent) {
                        return Err(state.permission_ui_unavailable(&request));
                    }
                    state.record_permission_request(&request);
                    state.permission_dialog_intent(&request, &intent)
                }
                None => intent,
            };
            let result_to = value(positions.result_to)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            let request_code = value(positions.request_code)
                .and_then(Value::as_int)
                .unwrap_or(0);
            let result_who = value(positions.result_who)
                .and_then(Value::as_str)
                .map(str::to_string);
            let share_identity = typed_bundle_at(args, positions.options)
                .and_then(|bundle| {
                    bundle
                        .get("android:activity.shareIdentity")
                        .and_then(Value::as_bool)
                })
                .unwrap_or(false);
            let code = match state.start_activity_with_caller_options(
                &intent,
                start_flags,
                result_to,
                request_code,
                result_who,
                caller_tag,
                share_identity,
            ) {
                Ok(code) => code,
                Err(ServiceError::IllegalState { .. }) => START_NOT_FOUND,
                Err(other) => return Err(other),
            };
            vec![Value::Int(code)]
        }
        "startActivityIntentSender" | "sendIntentSender" => {
            use crate::pending_intent::{FillIn, SendOptions, FLAG_IMMUTABLE};
            let starts_activity = method.name == "startActivityIntentSender";
            let binder = |i: usize| value(i).and_then(Value::as_binder).map_or(0, |b| b.0);
            let int = |i: usize| value(i).and_then(Value::as_int).unwrap_or(0);
            let string = |i: usize| value(i).and_then(Value::as_str).map(str::to_string);
            let sender = binder(1);
            let Some(immutable) = state
                .intent_senders
                .record(sender)
                .map(|record| record.flags & FLAG_IMMUTABLE != 0)
            else {
                if starts_activity {
                    return Ok(Some(CallResult {
                        reply: vec![Value::Int(START_CANCELED)],
                        deliveries: Vec::new(),
                    }));
                }
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: "sendIntentSender to an IIntentSender the system did not create".into(),
                });
            };
            let bundle = typed_bundle_at(args, if starts_activity { 10 } else { 8 });
            let launch_flags = bundle
                .as_ref()
                .and_then(|bundle| bundle.get("android.activity.pendingIntentLaunchFlags"))
                .and_then(Value::as_int)
                .unwrap_or(0)
                & (NEW_TASK | MULTIPLE_TASK);
            let options = if starts_activity {
                SendOptions {
                    result_to: binder(5),
                    result_who: string(6),
                    request_code: int(7),
                    flags_mask: int(8) & !INTENT_URI_GRANT_FLAGS,
                    flags_values: int(9),
                    launch_flags,
                    ..SendOptions::default()
                }
            } else {
                SendOptions {
                    finished_receiver: binder(6),
                    required_permission: string(7).filter(|name| !name.is_empty()),
                    share_identity: broadcast_shares_identity(bundle.as_ref()),
                    launch_flags,
                    ..SendOptions::default()
                }
            };
            let code = if starts_activity { 0 } else { int(3) };
            let fill_in = value(if starts_activity { 3 } else { 4 }).and_then(intent_from_value);
            let fill_in = match fill_in.as_ref() {
                Some(_) if immutable => FillIn::Ignored,
                Some(intent) => FillIn::Intent(intent),
                None => FillIn::None,
            };
            let (_, result) = state.send_pending_intent_with_options(
                sender,
                code,
                fill_in,
                &BTreeMap::new(),
                &options,
            )?;
            state.notify_cancelled_intent_senders();
            vec![Value::Int(result)]
        }
        "startService" => {
            let mut intent = intent(1)?;
            if intent.component.is_none() && intent.mime_type.is_none() {
                intent.mime_type = value(2)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            let fg_required = value(3).and_then(Value::as_bool).unwrap_or(false);
            vec![Value::TypedObject(
                match state.start_service_as(&intent, fg_required, caller_tag)? {
                    Some((package, class)) => component_name_parcelable(&package, &class),
                    None => Parcelable::Null,
                },
            )]
        }
        "stopService" => {
            let mut intent = intent(1)?;
            if intent.component.is_none() && intent.mime_type.is_none() {
                intent.mime_type = value(2)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            vec![Value::Int(i32::from(state.stop_service(&intent)?))]
        }
        "peekService" => {
            let intent = intent(0)?;
            let binder = state
                .manifests
                .find_service(&intent)
                .and_then(|component| {
                    state.host_services.services.iter().find(|service| {
                        !service.host_owned
                            && service.package == component.package
                            && service.class == component.class
                    })
                })
                .and_then(|service| {
                    service
                        .bindings
                        .iter()
                        .find(|binding| binding.received && binding.binder != 0)
                        .map(|binding| binding.binder)
                });
            vec![Value::Binder(binder.map(raydo_parcel::BinderId))]
        }
        "bindService" | "bindServiceInstance" => {
            let connection = value(4)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            let mut intent = intent(2)?;
            if intent.component.is_none() && intent.mime_type.is_none() {
                intent.mime_type = value(3)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            let flags = value(5).and_then(Value::as_long).unwrap_or(0);
            let result = i32::from(
                state
                    .bind_service(
                        connection,
                        &intent,
                        flags,
                        service_instance_arg(&method.name, value(6)),
                    )?
                    .is_some(),
            );
            vec![Value::Int(result)]
        }
        "serviceDoneExecuting" => {
            // `ActivityThread` reports the end of a service lifecycle call
            // (`SERVICE_DONE_EXECUTING_*`) here; AOSP's AMS has nothing left to
            // do for a service it started, so the call is a no-op with a void
            // reply. A system-initiated accessibility bind runs it right after
            // `Service.onCreate`.
            let int = |i: usize| value(i).and_then(Value::as_int).unwrap_or(0);
            if let Some(token) = value(0).and_then(Value::as_binder) {
                state
                    .host_services
                    .service_done_executing(token.0, int(1), int(2), int(3));
            }
            Vec::new()
        }
        "unbindFinished" if state.host_services.enabled => Vec::new(),
        "stopServiceToken" if state.host_services.enabled => {
            let token = value(1)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            let start_id = value(2).and_then(Value::as_int).unwrap_or(-1);
            vec![Value::Bool(
                state.stop_service_token(token, start_id).unwrap_or(false),
            )]
        }
        "setServiceForeground" if state.host_services.enabled => {
            let token = value(1)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            let int = |i: usize| value(i).and_then(Value::as_int).unwrap_or(0);
            state.host_services.set_service_foreground(
                token,
                int(2),
                value(3).and_then(Value::as_parcelable).cloned(),
                int(4),
                int(5),
            )?;
            Vec::new()
        }
        "getForegroundServiceType" if state.host_services.enabled => {
            let token = value(1)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            vec![Value::Int(state.host_services.foreground_service_type(token))]
        }
        "updateServiceGroup" => {
            // AOSP records the connection's service group/importance for LRU
            // trimming; Raydo does not evict connections by group, so the call
            // is accepted without changing state.
            Vec::new()
        }
        "unbindService" => {
            let connection = value(0)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            vec![Value::Bool(state.unbind_service(connection))]
        }
        "registerReceiver" | "registerReceiverWithFeature" => {
            let receiver_index = if method.name == "registerReceiver" {
                2
            } else {
                4
            };
            let filter_index = receiver_index + 1;
            let caller = value(0)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            let package = value(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let receiver = value(receiver_index)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            let filter = receiver_filter_from_parcelable(
                value(filter_index).and_then(Value::as_parcelable),
            );
            let required_permission = value(filter_index + 1)
                .and_then(Value::as_str)
                .map(str::to_string);
            let flags = value(filter_index + 3).and_then(Value::as_int).unwrap_or(0);
            let user_id = value(filter_index + 2)
                .and_then(Value::as_int)
                .unwrap_or(0);
            let calling_uid = raydo_parcel::calling_uid();
            if registers_for_another_user(user_id, calling_uid)
                && state.component_permission(
                    Some("android.permission.INTERACT_ACROSS_USERS_FULL"),
                    calling_uid,
                    None,
                    true,
                ) != crate::permissions::PERMISSION_GRANTED
            {
                return Err(ServiceError::android(
                    crate::exception::EX_SECURITY,
                    format!(
                        "Permission Denial: registerReceiver from {package} asks to run as user {user_id} but is calling from uid {calling_uid}; this requires android.permission.INTERACT_ACROSS_USERS_FULL"
                    ),
                ));
            }
            let sticky = state.install_dynamic_receiver(
                receiver,
                &package,
                calling_uid,
                required_permission,
                filter,
                flags,
            )?;
            state.note_receiver_caller(receiver, caller);
            let reply_intent = sticky
                .map(|intent| intent.to_parcelable())
                .unwrap_or(Parcelable::Null);
            vec![Value::TypedObject(reply_intent)]
        }
        "unregisterReceiver" => {
            let receiver = value(0)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            state.unregister_receiver(receiver);
            Vec::new()
        }
        "broadcastIntent" | "broadcastIntentWithFeature" => {
            // `IActivityManager.aidl`: `requiredPermissions` is argument 7 of
            // `broadcastIntent` and 8 of `broadcastIntentWithFeature`.
            let (intent_index, result_index, code_index, data_index, required_index, sticky_index) =
                if method.name == "broadcastIntent" {
                    (1, 3, 4, 5, 7, 11)
                } else {
                    (2, 4, 5, 6, 8, 14)
                };
            let intent = intent(intent_index)?;
            let result_to = value(result_index)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            let result_code = value(code_index).and_then(Value::as_int).unwrap_or(0);
            let result_data = value(data_index)
                .and_then(Value::as_str)
                .map(str::to_string);
            let result_extras = typed_bundle_at(args, result_index + 3);
            let sticky = matches!(value(sticky_index), Some(Value::Bool(true)));
            let app_op = value(sticky_index - 3).and_then(Value::as_int).and_then(|code| {
                (code >= 0 && code != 96).then_some(code)
            });
            let options_bundle = typed_bundle_at(args, sticky_index - 2);
            let share_identity = broadcast_shares_identity(options_bundle.as_ref());
            let sender = state.sender_for_uid(raydo_parcel::calling_uid());
            let mut required_permissions: Vec<String> = match value(required_index) {
                Some(Value::StringArray(Some(items))) => items.iter().flatten().cloned().collect(),
                _ => Vec::new(),
            };
            required_permissions.extend(bundle_string_array(
                options_bundle.as_ref(),
                BROADCAST_OPTION_REQUIRE_ALL,
            ));
            let mut excluded_permissions = bundle_string_array(
                options_bundle.as_ref(),
                BROADCAST_OPTION_REQUIRE_NONE,
            );
            if method.name == "broadcastIntentWithFeature" {
                if let Some(Value::StringArray(Some(items))) = value(required_index + 1) {
                    excluded_permissions.extend(items.iter().flatten().cloned());
                }
            }
            state.enforce_protected_broadcast(&intent, &sender)?;
            if intent.action.as_deref() == Some(ACTION_CLOSE_SYSTEM_DIALOGS)
                && !state.check_can_close_system_dialogs(&sender)?
            {
                return Ok(Some(CallResult {
                    reply: vec![Value::Int(0)],
                    deliveries: Vec::new(),
                }));
            }
            if sticky {
                if result_to != 0 {
                    return Err(ordered_broadcast_unsupported());
                }
                if !required_permissions.is_empty() {
                    // AOSP neither stores nor delivers this one.
                    return Ok(Some(CallResult {
                        reply: vec![Value::Int(BROADCAST_STICKY_CANT_HAVE_PERMISSION)],
                        deliveries: Vec::new(),
                    }));
                }
                state.set_sticky_broadcast_with_sender(intent.clone(), sender.clone());
            }
            let count = state.broadcast_with_options(
                &intent,
                result_to,
                result_code,
                result_data,
                &sender,
                BroadcastOptions {
                    share_identity,
                    required_permissions: &required_permissions,
                    excluded_permissions: &excluded_permissions,
                    app_op,
                    result_extras: result_extras.as_ref(),
                    allowed_uids: None,
                },
            )?;
            vec![Value::Int(count)]
        }
        "closeSystemDialogs" => {
            let sender = state.sender_for_uid(raydo_parcel::calling_uid());
            if state.check_can_close_system_dialogs(&sender)? {
                let mut intent = IntentFacts::action(ACTION_CLOSE_SYSTEM_DIALOGS);
                intent.flags = FLAG_RECEIVER_REGISTERED_ONLY | FLAG_RECEIVER_FOREGROUND;
                if let Some(reason) = value(0).and_then(Value::as_str) {
                    intent
                        .extras
                        .insert("reason".into(), Extra::String(reason.to_string()));
                }
                state.broadcast_to_receivers(&intent)?;
            }
            Vec::new()
        }
        "unbroadcastIntent" => {
            let intent = intent(1)?;
            let sender = state.sender_for_uid(raydo_parcel::calling_uid());
            state.enforce_protected_broadcast(&intent, &sender)?;
            state.remove_sticky_broadcast_intent(&intent);
            Vec::new()
        }
        "getContentProvider" | "getContentProviderExternal" => {
            // `getContentProvider(IApplicationThread, String callingPackage,
            // String name, ...)` and `getContentProviderExternal(String name, ...)`
            // both carry the authority as arg 1.
            let authority = value(1).and_then(Value::as_str).unwrap_or_default();
            match state.get_content_provider(authority) {
                Some(provider) => vec![Value::TypedObject(provider_holder_parcelable(&provider))],
                None => vec![Value::TypedObject(Parcelable::Null)],
            }
        }
        "publishContentProviders" => {
            // The list elements are `ContentProviderHolder`s reduced by
            // `ams_java` to `ProviderRecord`-shaped parcelables.
            if let Some(Value::List(Some(items))) = args.get(1) {
                let mut records = Vec::new();
                for item in items {
                    if let Some(p) = item.as_parcelable() {
                        if let Some(record) = provider_from_holder(p) {
                            records.push(record);
                        }
                    }
                }
                state.publish_content_providers(records);
            }
            Vec::new()
        }
        // W53/WV3 (wall 5 of the WebView provider load):
        // `WebViewFactory.getWebViewContextAndSetProvider` registers the chosen
        // provider package with AMS before it reads that package's
        // `PackageInfo`, so a provider update kills the process that holds a
        // stale record. The faithful answer is the recorded dependency and a
        // void reply (the transport writes `writeNoException` only).
        "addPackageDependency" => {
            let package =
                value(0)
                    .and_then(Value::as_str)
                    .ok_or_else(|| ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "arg 0: expected the package name (String)".into(),
                    })?;
            if package.is_empty() {
                // AOSP only records a name it can resolve; an empty dependency
                // is never a real package and would break the kill-on-update
                // contract the call exists for.
                return Err(ServiceError::BadRequest {
                    interface: interface.to_string(),
                    method: method.name.clone(),
                    detail: "arg 0: empty package name".into(),
                });
            }
            state.add_package_dependency(package);
            Vec::new()
        }
        // K2/R3: read-only queries. The guest's real memory state is the
        // host's `/proc/meminfo` (the guest runs in the host's memory cgroup);
        // an empty running-process list is the honest answer for a single
        // guest, and no other process belongs to this user in Raydo.
        "getMemoryInfo" => {
            let info = memory_info_parcelable();
            vec![Value::Cond {
                present: true,
                values: vec![Value::Parcelable(info)],
            }]
        }
        "getRunningAppProcesses" => vec![Value::List(Some(Vec::new()))],
        // No Monkey drives an Raydo session. React Native asks before it opens
        // its dev menu (`DevSupportManagerBase.showDevOptionsDialog`).
        "isUserAMonkey" => vec![Value::Bool(false)],
        // No prior process exits exist on a fresh single-session guest.
        "getHistoricalProcessExitReasons" => {
            vec![Value::TypedObject(crate::parcelable::parceled_list_of(
                Vec::new(),
            ))]
        }
        "getHistoricalProcessStartReasons" => {
            vec![Value::TypedObject(crate::parcelable::parceled_list_of(
                Vec::new(),
            ))]
        }
        "getProcessMemoryInfo" => {
            let pids = match args.first() {
                Some(Value::IntArray(Some(items))) => items.clone(),
                _ => Vec::new(),
            };
            let infos = pids
                .into_iter()
                .map(|pid| {
                    Value::Parcelable(process_memory_info_parcelable(
                        resolve_process_pid(pid),
                    ))
                })
                .collect();
            vec![Value::List(Some(infos))]
        }
        // MODNOTIF4: `PendingIntent` senders. The argument layout is the
        // decoded table's (`tables.rs:2068` for code 62, `:2091` for 63):
        // `(type, [featureId,] packageName, activity, who, requestCode,
        // Intent[] intents, String[] resolvedTypes, flags, Bundle options,
        // userId)`.
        "getIntentSender" | "getIntentSenderWithFeature" => {
            // HYG2/PROCUID §7: the `WithFeature` variant inserts the
            // `featureId` **after** the package
            // (`getIntentSenderWithFeature(int type, String packageName,
            // String featureId, IBinder token, ...)`, image AIDL code 63), so
            // the package is argument 1 in *both* forms and only the arguments
            // from `resultWho` on shift by one. Reading `1 + base` here took
            // the feature id as the package, which is null for every
            // `PendingIntent.getBroadcast/getActivity` (the framework passes a
            // null feature) — so the record's package was empty and
            // `PendingIntent.getCreatorPackage()` answered "".
            let base = usize::from(method.name == "getIntentSenderWithFeature");
            let kind = value(0).and_then(Value::as_int).unwrap_or(0);
            let package = value(1).and_then(Value::as_str).unwrap_or_default();
            let request_code = value(4 + base).and_then(Value::as_int).unwrap_or(0);
            let intents: Vec<IntentFacts> = match args.get(5 + base) {
                Some(Value::List(Some(items))) => items
                    .iter()
                    .filter_map(Value::as_parcelable)
                    .map(IntentFacts::from_parcelable)
                    .collect(),
                _ => Vec::new(),
            };
            let resolved_types: Vec<Option<String>> = match args.get(6 + base) {
                Some(Value::StringArray(Some(items))) => items.clone(),
                _ => vec![None; intents.len()],
            };
            let flags = value(7 + base).and_then(Value::as_int).unwrap_or(0);
            // `options` is a `Bundle` (the AIDL's last-but-one argument); its
            // one documented key for `PendingIntent` is the "pending intent
            // created for a shortcut/notification" marker, which the system
            // side stores and nothing in Raydo dereferences.
            let extras = match args.get(8 + base) {
                Some(Value::Bundle(Some(bundle))) if !bundle.is_empty() => Some(bundle.clone()),
                _ => None,
            };
            let activity = value(2 + base)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            let who = value(3 + base).and_then(Value::as_str).map(str::to_string);
            let sender = state
                .sender_for_pending_intent_creator(raydo_parcel::calling_uid(), package)?;
            let targets_u = state
                .manifests
                .package(package)
                .and_then(|record| record.target_sdk)
                .is_some_and(|sdk| sdk >= 34);
            if targets_u
                && kind != crate::pending_intent::TYPE_ACTIVITY_RESULT
                && crate::pending_intent::is_disallowed_mutable_implicit(flags, &intents)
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
            let binder = state.intent_senders.get_intent_sender_with_key(
                kind,
                package,
                request_code,
                flags,
                intents,
                resolved_types,
                extras,
                sender,
                activity,
                who,
            )?;
            state.notify_cancelled_intent_senders();
            vec![Value::Binder(binder.map(raydo_parcel::BinderId))]
        }
        // `ActivityManagerService.isIntentSenderTargetedToPackage` (image dex
        // `services/classes.dex`, disassembled in
        // `results/handoff/PIFILLIN/pending-intent-dex.txt`): the framework asks
        // this before it hands a `PendingIntent` to a system service that will
        // broadcast through it (`LocationManager.requestLocationUpdates` does).
        // The image's rule is exactly "no stored intent carries both a package
        // and a component"; a binder that is not a sender record is false.
        "isIntentSenderTargetedToPackage" => {
            let binder = value(0).and_then(Value::as_binder).map(|b| b.0);
            let targeted = binder
                .and_then(|binder| state.intent_senders.record(binder))
                .map(|record| {
                    !record
                        .intents
                        .iter()
                        .any(|intent| intent.package.is_some() && intent.component.is_some())
                })
                .unwrap_or(false);
            vec![Value::Bool(targeted)]
        }
        "cancelIntentSender" => {
            let binder = value(0)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            let _cancelled = state.intent_senders.cancel(binder);
            state.notify_cancelled_intent_senders();
            Vec::new()
        }
        "registerIntentSenderCancelListenerEx" => {
            let binder = value(0).and_then(Value::as_binder).map(|b| b.0).unwrap_or(0);
            let receiver = value(1).and_then(Value::as_binder).map(|b| b.0).unwrap_or(0);
            let registered = state
                .intent_senders
                .register_cancel_listener(binder, receiver);
            vec![Value::Bool(registered)]
        }
        "unregisterIntentSenderCancelListener" => {
            let binder = value(0).and_then(Value::as_binder).map(|b| b.0).unwrap_or(0);
            let receiver = value(1).and_then(Value::as_binder).map(|b| b.0).unwrap_or(0);
            state
                .intent_senders
                .unregister_cancel_listener(binder, receiver);
            Vec::new()
        }
        "queryIntentComponentsForIntentSender" => {
            let binder = value(0).and_then(Value::as_binder).map(|b| b.0).unwrap_or(0);
            let match_flags = value(1).and_then(Value::as_long).unwrap_or(0);
            let Some(record) = state.intent_senders.record(binder).cloned() else {
                return Ok(Some(CallResult {
                    reply: vec![Value::TypedObject(Parcelable::Null)],
                    deliveries: Vec::new(),
                }));
            };
            if record.kind == crate::pending_intent::TYPE_ACTIVITY_RESULT {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_STATE,
                    format!("Unsupported intent sender type: {}", record.kind),
                ));
            }
            let Some(intent) = record.intents.last() else {
                return Ok(Some(CallResult {
                    reply: vec![Value::TypedObject(Parcelable::Null)],
                    deliveries: Vec::new(),
                }));
            };
            let resolved_type = record.resolved_types.last().cloned().flatten();
            let parcelable = state
                .pms
                .as_ref()
                .map(|pms| {
                    let mut pms = pms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    crate::pms::query_intent_components_for_sender(
                        &mut pms,
                        record.kind,
                        intent,
                        resolved_type.as_deref(),
                        match_flags,
                    )
                })
                .unwrap_or(Parcelable::Null);
            vec![Value::TypedObject(parcelable)]
        }
        "getInfoForIntentSender" => {
            let binder = value(0)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            // `ActivityManager.PendingIntentInfo` — the image's four fields
            // (`PendingIntentInfo.writeToParcel`: creator package, creator uid,
            // immutable, intent-sender type), i.e. what
            // `ActivityManagerService.getInfoForIntentSender` answers from the
            // record (`r.key.packageName, r.uid, r.key.flags & FLAG_IMMUTABLE,
            // r.key.type`). The creator uid is the **record's** — the process
            // that called `getIntentSender` — not the fixture uid: a pending
            // intent created by a second app reported the primary package's uid
            // (PROCUID README §7 item 2), and `PendingIntent.getCreatorUid()`
            // reads exactly this field. A binder that is not a record answers
            // the empty package with `immutable=false, type=0, uid=0`.
            let record = state.intent_senders.record(binder);
            vec![Value::TypedObject(Parcelable::ordered(
                "android.app.ActivityManager$PendingIntentInfo",

                vec![
                    Value::Str(Some(record.map(|r| r.package.clone()).unwrap_or_default())),
                    Value::Int(record.map(|r| r.uid).unwrap_or(0)),
                    Value::Bool(
                        record
                            .map(|r| r.flags & crate::pending_intent::FLAG_IMMUTABLE != 0)
                            .unwrap_or(false),
                    ),
                    Value::Int(record.map(|r| r.kind).unwrap_or(0)),
                ],
            ))]
        }
        "finishReceiver" => {
            let receiver = value(0)
                .and_then(Value::as_binder)
                .map(|b| b.0)
                .unwrap_or(0);
            let code = value(1).and_then(Value::as_int).unwrap_or(0);
            let data = value(2).and_then(Value::as_str).map(str::to_string);
            let extras = typed_bundle_at(args, 3);
            let abort = matches!(value(4), Some(Value::Bool(true)));
            state.finish_receiver(receiver, code, data, extras, abort);
            Vec::new()
        }
        "setProcessStateSummary" => {
            let state_data = match value(0) {
                Some(Value::ByteArray(bytes)) => bytes.clone(),
                _ => None,
            };
            if state_data
                .as_ref()
                .is_some_and(|bytes| bytes.len() > MAX_STATE_DATA_SIZE)
            {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    "Data size is too large",
                ));
            }
            state.process_state_summaries.insert(
                (raydo_parcel::calling_uid(), raydo_parcel::calling_pid()),
                state_data,
            );
            Vec::new()
        }
        _ => return Ok(None),
    };

    Ok(Some(CallResult {
        reply,
        deliveries: Vec::new(),
    }))
}

/// `android.app.ActivityManager$MemoryInfo` from the host's real memory state.
fn memory_info_parcelable() -> crate::value::Parcelable {
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            match fields.next() {
                Some("MemTotal:") => {
                    total_kb = fields.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                }
                Some("MemAvailable:") => {
                    avail_kb = fields.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                }
                _ => {}
            }
        }
    }
    let total = total_kb.saturating_mul(1024);
    let avail = avail_kb.saturating_mul(1024);
    let threshold = total / 10;
    crate::value::Parcelable::ordered(
        "android.app.ActivityManager$MemoryInfo",
        vec![
            Value::Long(i64::try_from(avail).unwrap_or(0)),
            Value::Long(i64::try_from(total).unwrap_or(0)),
            Value::Long(i64::try_from(threshold).unwrap_or(0)),
            Value::Long(i64::try_from(total).unwrap_or(0)),
            Value::Int(i32::from(avail < threshold)),
            Value::Long(i64::try_from(total / 8).unwrap_or(0)),
            Value::Long(i64::try_from(total / 6).unwrap_or(0)),
            Value::Long(i64::try_from(total / 4).unwrap_or(0)),
            Value::Long(i64::try_from(total / 3).unwrap_or(0)),
        ],
    )
}

/// Resolve a pid sent by the guest to the host pid the memory reader can open.
fn resolve_process_pid(pid: i32) -> Option<i32> {
    if pid <= 0 {
        return None;
    }
    let calling_pid = raydo_parcel::calling_pid();
    let calling_uid = raydo_parcel::calling_uid();
    if pid == calling_pid {
        return Some(pid);
    }
    if calling_pid > 0 {
        if let Ok(status) = std::fs::read_to_string(format!("/proc/{calling_pid}/status")) {
            if crate::declared::proc_status_has_nspid(&status, calling_pid, pid) {
                return Some(calling_pid);
            }
        }
    }
    if matches!(calling_uid, 0 | 1000) && std::path::Path::new(&format!("/proc/{pid}")).exists() {
        return Some(pid);
    }
    None
}

/// Build `Debug.MemoryInfo` from the target process's real `/proc` counters.
fn process_memory_info_parcelable(host_pid: Option<i32>) -> crate::value::Parcelable {
    let mut categories = [[0i64; 9]; 3];
    let mut has_swap_pss = false;
    if let Some(pid) = host_pid {
        if let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/smaps")) {
            let mut category = 2usize;
            for line in text.lines() {
                if line.as_bytes().first().is_some_and(u8::is_ascii_hexdigit) {
                    let lower = line.to_ascii_lowercase();
                    category = if lower.contains("dalvik")
                        || lower.contains(".dex")
                        || lower.contains(".vdex")
                        || lower.contains(".oat")
                        || lower.contains(".art")
                    {
                        0
                    } else if lower.contains(".so")
                        || lower.contains("[heap]")
                        || lower.contains("libc_malloc")
                        || lower.contains("jemalloc")
                        || lower.contains("scudo")
                    {
                        1
                    } else {
                        2
                    };
                    continue;
                }
                let Some((key, rest)) = line.split_once(':') else {
                    continue;
                };
                let Some(kb) = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<i64>().ok())
                else {
                    continue;
                };
                let slot = match key {
                    "Pss" => 0,
                    "Rss" => 2,
                    "Private_Dirty" => 3,
                    "Shared_Dirty" => 4,
                    "Private_Clean" => 5,
                    "Shared_Clean" => 6,
                    "Swap" => 7,
                    "SwapPss" => {
                        has_swap_pss = true;
                        8
                    }
                    _ => continue,
                };
                categories[category][slot] += kb;
            }
        }
    }
    let int = |value: i64| Value::Int(i32::try_from(value).unwrap_or(i32::MAX));
    let mut fields = Vec::with_capacity(29);
    for category in &categories[..2] {
        fields.push(int(category[0]));
        fields.push(int(0));
        for slot in 2..9 {
            fields.push(int(category[slot]));
        }
    }
    let other = &categories[2];
    fields.push(int(other[0]));
    fields.push(int(0));
    for slot in 2..8 {
        fields.push(int(other[slot]));
    }
    fields.push(Value::Int(i32::from(has_swap_pss)));
    fields.push(int(other[8]));
    fields.push(Value::IntArray(Some(vec![0; 288])));
    crate::value::Parcelable::ordered("android.os.Debug$MemoryInfo", fields)
}

fn intent_from_bundle(bundle: &Bundle) -> IntentFacts {
    let Some(p) = bundle.get("intent").and_then(Value::as_parcelable) else {
        return IntentFacts::default();
    };
    IntentFacts::from_parcelable(p)
}

fn component_name_parcelable(package: &str, class: &str) -> Parcelable {
    Parcelable::ordered(
        "android.content.ComponentName",
        vec![
            Value::Str(Some(package.to_string())),
            Value::Str(Some(class.to_string())),
        ],
    )
}

fn provider_holder_parcelable(provider: &ProviderRecord) -> Parcelable {
    let app = crate::pms::AppInfo::hello_views_fallback(std::path::Path::new("provider.apk"));
    let info = crate::pms::ProviderInfo {
        name: provider.class.clone(),
        package_name: provider.package.clone(),
        authority: provider.authority.clone(),
        process_name: provider.package.clone(),
        read_permission: String::new(),
        write_permission: String::new(),
        exported: false,
        grant_uri_permissions: false,
        init_order: provider.init_order,
        meta_data: Vec::new(),
        attribution_tags: None,
    }
    .to_parcelable(&app);
    // `ContentProviderHolder.writeToParcel` (API 34).
    Parcelable::ordered(
        "android.app.ContentProviderHolder",
        vec![
            Value::Parcelable(info),
            Value::Binder(if provider.binder != 0 {
                Some(raydo_parcel::BinderId(provider.binder))
            } else {
                None
            }),
            Value::Binder(None),
            Value::Int(1), // noReleaseNeeded
            Value::Int(1), // mLocal
        ],
    )
}

pub(crate) fn provider_from_holder(holder: &Parcelable) -> Option<ProviderRecord> {
    let info = holder.field(0)?.as_parcelable()?;
    Some(ProviderRecord {
        class: info.field(0)?.as_str()?.to_string(),
        package: info.field(1)?.as_str()?.to_string(),
        authority: info.field(17)?.as_str()?.to_string(),
        binder: holder
            .field(1)
            .and_then(Value::as_binder)
            .map(|b| b.0)
            .unwrap_or(0),
        init_order: info.field(25).and_then(Value::as_int).unwrap_or(0),
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "ams_tests.rs"]
mod tests;
