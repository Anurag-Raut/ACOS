//! App accessibility events relayed to the bound service (A11YOV, OV4).
//!
//! An app's `AccessibilityManager.sendAccessibilityEvent` reaches
//! `IAccessibilityManager.sendAccessibilityEvent(in AccessibilityEvent, int)`.
//! AOSP's `AccessibilityManagerService` hands the event to every service
//! connection, whose `notifyAccessibilityEvent` filters it
//! (`wantsEventLocked`: event-type mask, package names, importance, data
//! sensitivity) and delivers it with its own connection id
//! (`notifyAccessibilityEventInternal`). This module is that path.
//!
//! The event parcel is the **image's** `AccessibilityEvent.writeToParcel`
//! layout. Only the prefix the filter needs is decoded; every other byte is
//! copied verbatim, with exactly two fields rewritten the way the system does:
//! `mConnectionId` (the service's connection id) and, for a service without
//! `canRetrieveWindowContent`, the source (window id and node id) cleared as
//! `AccessibilityEvent.setSource(null)` does.
//!
//! Limits, reported and never hidden: an event whose parcel carries binder
//! objects (a `Notification` with `PendingIntent`s) is not relayed from an app
//! (`unsupported_payload`), and `notificationTimeout` coalescing is not modelled
//! (events are delivered at once, a superset of what AOSP delivers).

use acos_parcel::{BinderId, Parcel};

use crate::error::Result;
use crate::host::PendingDelivery;
use crate::misc::A11yState;

/// `AccessibilityRecord.PROPERTY_IMPORTANT_FOR_ACCESSIBILITY`.
const PROPERTY_IMPORTANT: i32 = 1 << 9;
/// `AccessibilityRecord.PROPERTY_ACCESSIBILITY_DATA_SENSITIVE`.
const PROPERTY_DATA_SENSITIVE: i32 = 1 << 10;
/// `AccessibilityServiceInfo.FLAG_INCLUDE_NOT_IMPORTANT_VIEWS`.
pub const FLAG_INCLUDE_NOT_IMPORTANT_VIEWS: i32 = 1 << 1;
/// `AccessibilityWindowInfo.UNDEFINED_WINDOW_ID`.
const UNDEFINED_WINDOW_ID: i32 = -1;
/// `AccessibilityNodeInfo.UNDEFINED_NODE_ID`.
const UNDEFINED_NODE_ID: i64 = ((i32::MAX as i64) << 32) | i32::MAX as i64;
/// `Parcel.VAL_CHARSEQUENCE`.
const VAL_CHARSEQUENCE: i32 = 10;
const VAL_STRING: i32 = 0;
const VAL_NULL: i32 = -1;
/// The largest event parcel relayed (an event is a few hundred bytes).
pub const MAX_EVENT_BYTES: usize = 64 * 1024;

/// `AccessibilityCache.CACHE_CRITICAL_EVENTS_MASK`.
pub const CACHE_CRITICAL_EVENTS_MASK: i32 = (1 << 15)
    | (1 << 16)
    | (1 << 3)
    | (1 << 2)
    | (1 << 4)
    | 1
    | (1 << 13)
    | (1 << 11)
    | (1 << 12)
    | (1 << 22)
    | (1 << 5);

/// `AccessibilityEvent.TYPE_NOTIFICATION_STATE_CHANGED`.
pub const TYPE_NOTIFICATION_STATE_CHANGED: i32 = 1 << 6;

/// Why an event was not delivered (`dropped_by` in `list_events`).
pub mod drop {
    pub const NOT_BOUND: &str = "not_bound";
    pub const EVENT_TYPES: &str = "event_types";
    pub const PACKAGE_NAMES: &str = "package_names";
    pub const NOT_IMPORTANT: &str = "not_important";
    pub const DATA_SENSITIVE: &str = "data_sensitive";
    pub const NO_CAPABILITY: &str = "no_capability";
    pub const UNSUPPORTED_PAYLOAD: &str = "unsupported_payload";
    pub const MALFORMED: &str = "malformed";
}

/// The decoded prefix of one event parcel and the byte offsets of the fields the
/// system rewrites.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventView {
    /// `getEventType()`.
    pub event_type: i32,
    /// `getPackageName()`.
    pub package: Option<String>,
    /// `getEventTime()`.
    pub event_time: i64,
    /// `mBooleanProperties` of the event record.
    pub properties: i32,
    /// Byte offset of `mConnectionId`.
    pub connection_offset: usize,
    /// Byte offset of `mSourceWindowId` (followed by the `long` source node id),
    /// when the record tail decoded.
    pub source_offset: Option<usize>,
    /// The source window id, when the record tail decoded.
    pub source_window: Option<i32>,
    /// `getClassName()`, when it decoded.
    pub class_name: Option<String>,
}

fn read_char_sequence(parcel: &mut Parcel) -> Option<Option<String>> {
    // `TextUtils.writeToParcel`: `1` + `writeString8` for a plain CharSequence;
    // `0` introduces a Spanned one, whose spans this decoder does not follow.
    match parcel.read_int32().ok()? {
        1 => parcel.read_string8().ok(),
        _ => None,
    }
}

impl EventView {
    /// Decode `bytes` (the event's `writeToParcel` payload, after the
    /// `writeTypedObject` presence marker).
    #[must_use]
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let mut parcel = Parcel::new();
        parcel.write_raw_bytes(bytes);
        parcel.set_data_position(0);
        let _sealed = parcel.read_int32().ok()?;
        let event_type = parcel.read_int32().ok()?;
        // movementGranularity, action, contentChangeTypes, windowChangeTypes,
        // speechStateChangeTypes.
        for _ in 0..5 {
            parcel.read_int32().ok()?;
        }
        let package = read_char_sequence(&mut parcel)?;
        let event_time = parcel.read_int64().ok()?;
        let connection_offset = parcel.data_position();
        let _connection = parcel.read_int32().ok()?;
        let properties = parcel.read_int32().ok()?;
        let mut view = Self {
            event_type,
            package,
            event_time,
            properties,
            connection_offset,
            source_offset: None,
            source_window: None,
            class_name: None,
        };
        view.parse_record_tail(&mut parcel);
        Some(view)
    }

    fn parse_record_tail(&mut self, parcel: &mut Parcel) {
        // currentItemIndex .. removedCount: twelve ints.
        for _ in 0..12 {
            if parcel.read_int32().is_err() {
                return;
            }
        }
        let Some(class_name) = read_char_sequence(parcel) else {
            return;
        };
        self.class_name = class_name;
        if read_char_sequence(parcel).is_none() || read_char_sequence(parcel).is_none() {
            return;
        }
        // `writeParcelable(null)` is a null class name (`-1`).
        match parcel.read_int32() {
            Ok(-1) => {}
            _ => return,
        }
        let Ok(count) = parcel.read_int32() else {
            return;
        };
        if !(0..=64).contains(&count) {
            return;
        }
        for _ in 0..count {
            let Ok(tag) = parcel.read_int32() else {
                return;
            };
            let read = match tag {
                VAL_CHARSEQUENCE => read_char_sequence(parcel).is_some(),
                VAL_STRING => parcel.read_string16().is_ok(),
                VAL_NULL => true,
                _ => false,
            };
            if !read {
                return;
            }
        }
        let offset = parcel.data_position();
        let (Ok(window), Ok(_node), Ok(_display), Ok(_sealed)) = (
            parcel.read_int32(),
            parcel.read_int64(),
            parcel.read_int32(),
            parcel.read_int32(),
        ) else {
            return;
        };
        self.source_offset = Some(offset);
        self.source_window = Some(window);
    }

    /// `AccessibilityRecord.isImportantForAccessibility`.
    #[must_use]
    pub fn important(&self) -> bool {
        self.properties & PROPERTY_IMPORTANT != 0
    }

    /// `AccessibilityRecord.isAccessibilityDataSensitive`.
    #[must_use]
    pub fn data_sensitive(&self) -> bool {
        self.properties & PROPERTY_DATA_SENSITIVE != 0
    }
}

/// What a service asked to hear: the info it was bound with, or the one it set
/// since (`setServiceInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventFilter {
    pub event_types: i32,
    pub package_names: Vec<String>,
    pub flags: i32,
    pub can_retrieve_content: bool,
}

/// AOSP `wantsEventLocked`: the reason an event is not wanted, or `None`.
#[must_use]
pub fn not_wanted(filter: &EventFilter, view: &EventView) -> Option<&'static str> {
    if filter.event_types == 0 || filter.event_types & view.event_type != view.event_type {
        return Some(drop::EVENT_TYPES);
    }
    let window_defined = view.source_window != Some(UNDEFINED_WINDOW_ID);
    if window_defined && !view.important() && filter.flags & FLAG_INCLUDE_NOT_IMPORTANT_VIEWS == 0 {
        return Some(drop::NOT_IMPORTANT);
    }
    if view.data_sensitive() {
        return Some(drop::DATA_SENSITIVE);
    }
    if !filter.package_names.is_empty()
        && !view
            .package
            .as_ref()
            .is_some_and(|package| filter.package_names.iter().any(|p| p == package))
    {
        return Some(drop::PACKAGE_NAMES);
    }
    None
}

/// The event parcel the service receives: the app's bytes with the connection
/// id set (or the source cleared for a service without window-content access).
fn service_event(
    bytes: &[u8],
    view: &EventView,
    connection_id: i32,
    can_retrieve_content: bool,
    wants: bool,
) -> Option<Parcel> {
    let mut event = bytes.to_vec();
    let connection = view.connection_offset..view.connection_offset.checked_add(4)?;
    if connection.end > event.len() {
        return None;
    }
    if can_retrieve_content {
        event[connection].copy_from_slice(&connection_id.to_le_bytes());
    } else {
        event[connection].copy_from_slice(&(-1i32).to_le_bytes());
        let offset = view.source_offset?;
        let end = offset.checked_add(12)?;
        if end > event.len() {
            return None;
        }
        event[offset..offset + 4].copy_from_slice(&UNDEFINED_WINDOW_ID.to_le_bytes());
        event[offset + 4..end].copy_from_slice(&UNDEFINED_NODE_ID.to_le_bytes());
    }
    if let Some(offset) = view.source_offset {
        let sealed = offset.checked_add(16)?;
        if sealed + 4 > event.len() {
            return None;
        }
        event[sealed..sealed + 4].copy_from_slice(&1i32.to_le_bytes());
    }
    event[0..4].copy_from_slice(&1i32.to_le_bytes());
    let mut data = Parcel::new();
    data.write_interface_token(crate::a11y_bind::SERVICE_CLIENT)
        .ok()?;
    data.write_int32(1);
    data.write_raw_bytes(&event);
    data.write_int32(i32::from(wants));
    Some(data)
}

/// The decision for one event, for the log and for the delivery.
#[derive(Debug)]
pub struct Verdict {
    pub delivery: Option<PendingDelivery>,
    pub dropped_by: Option<&'static str>,
}

/// Run one app event through the bound service's connection.
///
/// `bytes` is `None` when the parcel could not be relayed (binder objects, too
/// large): the verdict is then a counted drop, never a silent one.
pub fn relay(state: &mut A11yState, bytes: Option<&[u8]>, event_type: i32) -> Verdict {
    let dropped = |reason| Verdict {
        delivery: None,
        dropped_by: Some(reason),
    };
    let Some(bound) = state.bound_service.clone() else {
        return dropped(drop::NOT_BOUND);
    };
    let Some(bytes) = bytes else {
        return dropped(drop::UNSUPPORTED_PAYLOAD);
    };
    let Some(view) = EventView::parse(bytes) else {
        return dropped(drop::MALFORMED);
    };
    debug_assert_eq!(view.event_type, event_type);
    let filter = state.event_filter();
    let wants_reason = not_wanted(&filter, &view);
    let required_for_cache =
        state.service_uses_cache && CACHE_CRITICAL_EVENTS_MASK & view.event_type != 0;
    if wants_reason.is_some() && !required_for_cache {
        return dropped(wants_reason.unwrap_or(drop::EVENT_TYPES));
    }
    let Some(data) = service_event(
        bytes,
        &view,
        bound.connection_id,
        filter.can_retrieve_content,
        wants_reason.is_none(),
    ) else {
        return dropped(drop::MALFORMED);
    };
    Verdict {
        delivery: Some(PendingDelivery {
            target: BinderId(bound.binder),
            interface: crate::a11y_bind::SERVICE_CLIENT.to_string(),
            code: crate::a11y_bind::SERVICE_CLIENT_ON_ACCESSIBILITY_EVENT,
            method: "onAccessibilityEvent".into(),
            data,
        }),
        dropped_by: None,
    }
}

/// `Notification`'s class name, as `writeParcelable` and `setClassName` use it.
const NOTIFICATION_CLASS: &str = "android.app.Notification";

fn write_plain_text(parcel: &mut Parcel, text: Option<&str>) -> Result<()> {
    parcel.write_int32(1);
    parcel.write_string8_opt(text)?;
    Ok(())
}

/// The `TYPE_NOTIFICATION_STATE_CHANGED` event
/// `NotificationManagerService.sendAccessibilityEvent` builds when a
/// notification is posted: the posting package, `android.app.Notification` as
/// the class, and the `Notification` itself as the parcelable data, delivered to
/// the bound service when its filter wants it.
///
/// Built by the module that owns the notification (`system.notifications`),
/// because in AOSP it is `system_server` that originates it; nothing is sent
/// when accessibility is off or no service is bound.
pub fn relay_notification(
    state: &mut A11yState,
    package: &str,
    notification: &crate::value::Parcelable,
    event_time: i64,
) -> Verdict {
    let dropped = |reason| Verdict {
        delivery: None,
        dropped_by: Some(reason),
    };
    let Some(bound) = state.bound_service.clone() else {
        return dropped(drop::NOT_BOUND);
    };
    let view = EventView {
        event_type: TYPE_NOTIFICATION_STATE_CHANGED,
        package: Some(package.to_string()),
        event_time,
        properties: 0,
        connection_offset: 0,
        source_offset: None,
        source_window: Some(UNDEFINED_WINDOW_ID),
        class_name: Some(NOTIFICATION_CLASS.to_string()),
    };
    let filter = state.event_filter();
    let wants_reason = not_wanted(&filter, &view);
    let required_for_cache = state.service_uses_cache
        && CACHE_CRITICAL_EVENTS_MASK & TYPE_NOTIFICATION_STATE_CHANGED != 0;
    if wants_reason.is_some() && !required_for_cache {
        return dropped(wants_reason.unwrap_or(drop::EVENT_TYPES));
    }
    let mut data = Parcel::new();
    let built = (|| -> Result<()> {
        data.write_interface_token(crate::a11y_bind::SERVICE_CLIENT)?;
        data.write_int32(1);
        data.write_int32(1);
        data.write_int32(TYPE_NOTIFICATION_STATE_CHANGED);
        for _ in 0..5 {
            data.write_int32(0);
        }
        write_plain_text(&mut data, Some(package))?;
        data.write_int64(event_time);
        data.write_int32(if filter.can_retrieve_content {
            bound.connection_id
        } else {
            -1
        });
        data.write_int32(0);
        for value in [-1, -1, -1, -1, 0, 0, -1, -1, 0, 0, -1, -1] {
            data.write_int32(value);
        }
        write_plain_text(&mut data, Some(NOTIFICATION_CLASS))?;
        write_plain_text(&mut data, None)?;
        write_plain_text(&mut data, None)?;
        data.write_string16(NOTIFICATION_CLASS)?;
        crate::parcelable::write_payload(&mut data, notification)?;
        data.write_int32(0);
        data.write_int32(UNDEFINED_WINDOW_ID);
        data.write_int64(UNDEFINED_NODE_ID);
        data.write_int32(-1);
        data.write_int32(1);
        data.write_int32(0);
        data.write_int32(i32::from(wants_reason.is_none()));
        Ok(())
    })();
    if built.is_err() {
        return dropped(drop::MALFORMED);
    }
    Verdict {
        delivery: Some(PendingDelivery {
            target: BinderId(bound.binder),
            interface: crate::a11y_bind::SERVICE_CLIENT.to_string(),
            code: crate::a11y_bind::SERVICE_CLIENT_ON_ACCESSIBILITY_EVENT,
            method: "onAccessibilityEvent".into(),
            data,
        }),
        dropped_by: None,
    }
}

/// Decode `IAccessibilityManager.sendAccessibilityEvent`'s argument parcel (the
/// position is after the interface token): the event type and time, the event
/// bytes when they can be relayed, and a flag for "no event at all".
pub fn read_send_args(parcel: &mut Parcel) -> Result<(i32, i64, Option<Vec<u8>>)> {
    let present = parcel.read_int32()?;
    if present == 0 {
        parcel.set_data_position(parcel.data_size());
        return Ok((0, 0, None));
    }
    let has_objects = !parcel.objects().is_empty();
    let remaining = parcel.remaining();
    // The event, then `int userId`.
    let all = parcel.read_raw_bytes(remaining)?;
    if all.len() < 12 {
        return Ok((0, 0, None));
    }
    let event = &all[..all.len() - 4];
    let event_type = i32::from_le_bytes(event[4..8].try_into().expect("four bytes"));
    let view = EventView::parse(event);
    let time = view.as_ref().map_or(0, |v| v.event_time);
    if has_objects || event.len() > MAX_EVENT_BYTES {
        return Ok((event_type, time, None));
    }
    Ok((event_type, time, Some(event.to_vec())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_text(parcel: &mut Parcel, text: Option<&str>) {
        parcel.write_int32(1);
        parcel.write_string8_opt(text).expect("string8");
    }

    /// An event as `AccessibilityEvent.writeToParcel` writes it.
    pub(crate) fn sample_event(
        event_type: i32,
        package: &str,
        class_name: &str,
        window: i32,
        properties: i32,
    ) -> Vec<u8> {
        sample_event_texts(
            event_type,
            package,
            class_name,
            window,
            properties,
            &[Some(Some("label"))],
        )
    }

    fn sample_event_texts(
        event_type: i32,
        package: &str,
        class_name: &str,
        window: i32,
        properties: i32,
        texts: &[Option<Option<&str>>],
    ) -> Vec<u8> {
        let mut p = Parcel::new();
        p.write_int32(1);
        p.write_int32(event_type);
        for _ in 0..5 {
            p.write_int32(0);
        }
        push_text(&mut p, Some(package));
        p.write_int64(1234);
        p.write_int32(-1);
        p.write_int32(properties);
        for _ in 0..12 {
            p.write_int32(-1);
        }
        push_text(&mut p, Some(class_name));
        push_text(&mut p, None);
        push_text(&mut p, None);
        p.write_int32(-1);
        p.write_int32(texts.len() as i32);
        for text in texts {
            match text {
                Some(Some(value)) => {
                    p.write_int32(VAL_CHARSEQUENCE);
                    push_text(&mut p, Some(value));
                }
                Some(None) => {
                    p.write_int32(VAL_STRING);
                    p.write_string16("plain").unwrap();
                }
                None => p.write_int32(VAL_NULL),
            }
        }
        p.write_int32(window);
        p.write_int64(77);
        p.write_int32(0);
        p.write_int32(0);
        p.write_int32(0);
        p.set_data_position(0);
        let len = p.data_size();
        p.read_raw_bytes(len).expect("bytes")
    }

    #[test]
    fn the_prefix_and_the_tail_decode() {
        let bytes = sample_event(32, "pkg.a", "pkg.a.Main", 5, PROPERTY_IMPORTANT);
        let view = EventView::parse(&bytes).expect("parse");
        assert_eq!(view.event_type, 32);
        assert_eq!(view.package.as_deref(), Some("pkg.a"));
        assert_eq!(view.class_name.as_deref(), Some("pkg.a.Main"));
        assert_eq!(view.event_time, 1234);
        assert_eq!(view.source_window, Some(5));
        assert!(view.important());
        let offset = view.connection_offset;
        assert_eq!(&bytes[offset..offset + 4], &(-1i32).to_le_bytes());
    }

    fn filter(types: i32) -> EventFilter {
        EventFilter {
            event_types: types,
            package_names: Vec::new(),
            flags: 0,
            can_retrieve_content: true,
        }
    }

    #[test]
    fn every_aosp_filter_branch() {
        let important = sample_event(32, "pkg.a", "C", 5, PROPERTY_IMPORTANT);
        let view = EventView::parse(&important).expect("parse");
        assert_eq!(not_wanted(&filter(32), &view), None);
        assert_eq!(not_wanted(&filter(-1), &view), None);
        assert_eq!(not_wanted(&filter(0), &view), Some(drop::EVENT_TYPES));
        assert_eq!(not_wanted(&filter(1), &view), Some(drop::EVENT_TYPES));
        let mut named = filter(32);
        named.package_names = vec!["pkg.b".into()];
        assert_eq!(not_wanted(&named, &view), Some(drop::PACKAGE_NAMES));
        named.package_names = vec!["pkg.a".into()];
        assert_eq!(not_wanted(&named, &view), None);

        let quiet = sample_event(32, "pkg.a", "C", 5, 0);
        let quiet = EventView::parse(&quiet).expect("parse");
        assert_eq!(not_wanted(&filter(32), &quiet), Some(drop::NOT_IMPORTANT));
        let mut every_view = filter(32);
        every_view.flags = FLAG_INCLUDE_NOT_IMPORTANT_VIEWS;
        assert_eq!(not_wanted(&every_view, &quiet), None);
        let no_window = sample_event(32, "pkg.a", "C", -1, 0);
        let no_window = EventView::parse(&no_window).expect("parse");
        assert_eq!(not_wanted(&filter(32), &no_window), None);

        let sensitive = sample_event(
            32,
            "pkg.a",
            "C",
            5,
            PROPERTY_IMPORTANT | PROPERTY_DATA_SENSITIVE,
        );
        let sensitive = EventView::parse(&sensitive).expect("parse");
        assert_eq!(
            not_wanted(&filter(32), &sensitive),
            Some(drop::DATA_SENSITIVE)
        );
    }

    #[test]
    fn the_connection_id_is_patched_and_the_rest_is_verbatim() {
        let bytes = sample_event(32, "pkg.a", "C", 5, PROPERTY_IMPORTANT);
        let view = EventView::parse(&bytes).expect("parse");
        let mut data = service_event(&bytes, &view, 9, true, true).expect("event");
        data.set_data_position(0);
        data.enforce_interface(crate::a11y_bind::SERVICE_CLIENT)
            .unwrap();
        assert_eq!(data.read_int32().unwrap(), 1);
        let body = data.read_raw_bytes(bytes.len()).unwrap();
        assert_eq!(
            &body[view.connection_offset..view.connection_offset + 4],
            &9i32.to_le_bytes()
        );
        let mut expected = bytes.clone();
        expected[view.connection_offset..view.connection_offset + 4]
            .copy_from_slice(&9i32.to_le_bytes());
        let tail = view.source_offset.expect("source") + 16;
        expected[tail..tail + 4].copy_from_slice(&1i32.to_le_bytes());
        assert_eq!(body, expected);
        assert_eq!(data.read_int32().unwrap(), 1);
    }

    #[test]
    fn a_service_without_content_access_gets_no_source() {
        let bytes = sample_event(32, "pkg.a", "C", 5, PROPERTY_IMPORTANT);
        let view = EventView::parse(&bytes).expect("parse");
        let mut data = service_event(&bytes, &view, 9, false, true).expect("event");
        data.set_data_position(0);
        data.enforce_interface(crate::a11y_bind::SERVICE_CLIENT)
            .unwrap();
        data.read_int32().unwrap();
        let body = data.read_raw_bytes(bytes.len()).unwrap();
        let again = EventView::parse(&body).expect("parse");
        assert_eq!(again.source_window, Some(UNDEFINED_WINDOW_ID));
        let offset = again.source_offset.unwrap();
        assert_eq!(
            &body[offset + 4..offset + 12],
            &UNDEFINED_NODE_ID.to_le_bytes()
        );
        assert_eq!(
            &body[view.connection_offset..view.connection_offset + 4],
            &(-1i32).to_le_bytes()
        );
    }

    #[test]
    fn a_truncated_event_is_malformed_not_delivered() {
        let bytes = sample_event(32, "pkg.a", "C", 5, PROPERTY_IMPORTANT);
        assert!(EventView::parse(&bytes[..20]).is_none());
    }

    #[test]
    fn text_lists_with_strings_charsequences_and_nulls_decode() {
        let texts = [Some(Some("a")), Some(None), None, Some(Some("b"))];
        let bytes = sample_event_texts(32, "pkg.a", "C", 9, PROPERTY_IMPORTANT, &texts);
        let view = EventView::parse(&bytes).expect("parse");
        assert_eq!(view.source_window, Some(9));
        assert!(view.source_offset.is_some());
        let only_null = sample_event_texts(32, "pkg.a", "C", 4, PROPERTY_IMPORTANT, &[None]);
        assert_eq!(
            EventView::parse(&only_null).expect("parse").source_window,
            Some(4)
        );
        let empty = sample_event_texts(32, "pkg.a", "C", 3, PROPERTY_IMPORTANT, &[]);
        assert_eq!(
            EventView::parse(&empty).expect("parse").source_window,
            Some(3)
        );
    }

    #[test]
    fn a_parcel_cut_inside_the_source_ids_has_no_source_and_never_panics() {
        let bytes = sample_event(32, "pkg.a", "C", 5, PROPERTY_IMPORTANT);
        let full = EventView::parse(&bytes).expect("parse");
        let window_end = full.source_offset.expect("source") + 4;
        for cut in [window_end, window_end + 4, window_end + 7] {
            let view = EventView::parse(&bytes[..cut]).expect("prefix parses");
            assert_eq!(view.source_offset, None, "cut at {cut}");
            assert!(service_event(&bytes[..cut], &view, 9, false, true).is_none());
        }
        let sealed_cut = full.source_offset.expect("source") + 16;
        assert!(EventView::parse(&bytes[..sealed_cut])
            .expect("prefix")
            .source_offset
            .is_none());
        let mut forged = full.clone();
        forged.source_offset = Some(bytes.len() - 2);
        assert!(service_event(&bytes, &forged, 9, false, true).is_none());
        forged.connection_offset = bytes.len();
        assert!(service_event(&bytes, &forged, 9, true, true).is_none());
    }

    #[test]
    fn a_delivered_event_is_sealed_in_its_record_too() {
        let bytes = sample_event(32, "pkg.a", "C", 5, PROPERTY_IMPORTANT);
        let view = EventView::parse(&bytes).expect("parse");
        let tail = view.source_offset.expect("source") + 16;
        assert_eq!(&bytes[tail..tail + 4], &0i32.to_le_bytes());
        for content in [true, false] {
            let mut data = service_event(&bytes, &view, 9, content, true).expect("event");
            data.set_data_position(0);
            data.enforce_interface(crate::a11y_bind::SERVICE_CLIENT)
                .unwrap();
            data.read_int32().unwrap();
            let body = data.read_raw_bytes(bytes.len()).unwrap();
            assert_eq!(&body[0..4], &1i32.to_le_bytes());
            assert_eq!(&body[tail..tail + 4], &1i32.to_le_bytes());
        }
    }

    #[test]
    fn a_service_without_content_access_never_sees_the_guest_connection_id() {
        let mut bytes = sample_event(32, "pkg.a", "C", 5, PROPERTY_IMPORTANT);
        let view = EventView::parse(&bytes).expect("parse");
        bytes[view.connection_offset..view.connection_offset + 4]
            .copy_from_slice(&777i32.to_le_bytes());
        let mut data = service_event(&bytes, &view, 9, false, true).expect("event");
        data.set_data_position(0);
        data.enforce_interface(crate::a11y_bind::SERVICE_CLIENT)
            .unwrap();
        data.read_int32().unwrap();
        let body = data.read_raw_bytes(bytes.len()).unwrap();
        assert_eq!(
            &body[view.connection_offset..view.connection_offset + 4],
            &(-1i32).to_le_bytes()
        );
    }
}
