use raydo_parcel::{BinderId, Parcel};

use crate::error::Result;
use crate::host::PendingDelivery;
use crate::misc::A11yState;

const PROPERTY_IMPORTANT: i32 = 1 << 9;
const PROPERTY_DATA_SENSITIVE: i32 = 1 << 10;
pub const FLAG_INCLUDE_NOT_IMPORTANT_VIEWS: i32 = 1 << 1;
const UNDEFINED_WINDOW_ID: i32 = -1;
const UNDEFINED_NODE_ID: i64 = ((i32::MAX as i64) << 32) | i32::MAX as i64;
const VAL_CHARSEQUENCE: i32 = 10;
const VAL_STRING: i32 = 0;
const VAL_NULL: i32 = -1;
pub const MAX_EVENT_BYTES: usize = 64 * 1024;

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

pub const TYPE_NOTIFICATION_STATE_CHANGED: i32 = 1 << 6;

pub mod drop {
    pub const NOT_BOUND: &str = "not_bound";
    pub const EVENT_TYPES: &str = "event_types";
    pub const PACKAGE_NAMES: &str = "package_names";
    pub const NOT_IMPORTANT: &str = "not_important";
    pub const DATA_SENSITIVE: &str = "data_sensitive";
    pub const NO_CAPABILITY: &str = "no_capability";
    pub const UNSUPPORTED_PAYLOAD: &str = "unsupported_payload";
    pub const MALFORMED: &str = "malformed";
    pub const UNSUPPORTED_RECORD: &str = "unsupported_record";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventView {
    pub event_type: i32,
    pub package: Option<String>,
    pub event_time: i64,
    pub properties: i32,
    pub connection_offset: usize,
    pub source_offset: Option<usize>,
    pub source_window: Option<i32>,
    pub class_name: Option<String>,
}

fn read_char_sequence(parcel: &mut Parcel) -> Option<Option<String>> {
    match parcel.read_int32().ok()? {
        1 => parcel.read_string8().ok(),
        _ => None,
    }
}

impl EventView {
    #[must_use]
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let mut parcel = Parcel::new();
        parcel.write_raw_bytes(bytes);
        parcel.set_data_position(0);
        let _sealed = parcel.read_int32().ok()?;
        let event_type = parcel.read_int32().ok()?;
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

    #[must_use]
    pub fn important(&self) -> bool {
        self.properties & PROPERTY_IMPORTANT != 0
    }

    #[must_use]
    pub fn data_sensitive(&self) -> bool {
        self.properties & PROPERTY_DATA_SENSITIVE != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventFilter {
    pub event_types: i32,
    pub package_names: Vec<String>,
    pub flags: i32,
    pub can_retrieve_content: bool,
}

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
    let sealed = view.source_offset?.checked_add(16)?;
    if sealed.checked_add(4)? > event.len() {
        return None;
    }
    event[sealed..sealed + 4].copy_from_slice(&1i32.to_le_bytes());
    event[0..4].copy_from_slice(&1i32.to_le_bytes());
    let mut data = Parcel::new();
    data.write_interface_token(crate::a11y_bind::SERVICE_CLIENT)
        .ok()?;
    data.write_int32(1);
    data.write_raw_bytes(&event);
    data.write_int32(i32::from(wants));
    Some(data)
}

#[derive(Debug)]
pub struct Verdict {
    pub delivery: Option<PendingDelivery>,
    pub automation: Option<PendingDelivery>,
    pub dropped_by: Option<&'static str>,
}

fn client_delivery(client: u64, data: Parcel) -> PendingDelivery {
    PendingDelivery {
        target: BinderId(client),
        interface: crate::a11y_bind::SERVICE_CLIENT.to_string(),
        code: crate::a11y_bind::SERVICE_CLIENT_ON_ACCESSIBILITY_EVENT,
        method: "onAccessibilityEvent".into(),
        data,
    }
}

pub fn relay(state: &mut A11yState, bytes: Option<&[u8]>, event_type: i32) -> Verdict {
    let dropped = |reason| Verdict {
        delivery: None,
        automation: None,
        dropped_by: Some(reason),
    };
    if state.bound_service.is_none()
        && state.role_client(crate::misc::A11yRole::Automation).is_none()
    {
        return dropped(drop::NOT_BOUND);
    }
    let Some(bytes) = bytes else {
        return dropped(drop::UNSUPPORTED_PAYLOAD);
    };
    let Some(view) = EventView::parse(bytes) else {
        return dropped(drop::MALFORMED);
    };
    debug_assert_eq!(view.event_type, event_type);
    if view.source_offset.is_none() {
        return dropped(drop::UNSUPPORTED_RECORD);
    }
    let mut delivery = None;
    let mut automation = None;
    let mut service_dropped = Some(drop::NOT_BOUND);
    if let Some(bound) = state.bound_service.clone() {
        let filter = state.event_filter();
        let wants_reason = not_wanted(&filter, &view);
        let required_for_cache =
            state.service_uses_cache && CACHE_CRITICAL_EVENTS_MASK & view.event_type != 0;
        if wants_reason.is_some() && !required_for_cache {
            service_dropped = Some(wants_reason.unwrap_or(drop::EVENT_TYPES));
        } else if let Some(data) = service_event(
            bytes,
            &view,
            bound.connection_id,
            filter.can_retrieve_content,
            wants_reason.is_none(),
        ) {
            delivery = Some(client_delivery(bound.binder, data));
            service_dropped = None;
        } else {
            service_dropped = Some(drop::MALFORMED);
        }
    }
    let mut automation_dropped = Some(drop::NOT_BOUND);
    if let Some(client) = state.role_client(crate::misc::A11yRole::Automation) {
        let filter = state.event_filter_for(crate::misc::A11yRole::Automation);
        let wants_reason = not_wanted(&filter, &view);
        if wants_reason.is_some() {
            automation_dropped = Some(wants_reason.unwrap_or(drop::EVENT_TYPES));
        } else if let Some(data) = service_event(
            bytes,
            &view,
            state.role_connection_id(crate::misc::A11yRole::Automation),
            filter.can_retrieve_content,
            true,
        ) {
            automation = Some(client_delivery(client, data));
            automation_dropped = None;
        } else {
            automation_dropped = Some(drop::MALFORMED);
        }
    }
    let dropped_by = if delivery.is_some() || automation.is_some() {
        None
    } else {
        service_dropped.or(automation_dropped)
    };
    Verdict {
        delivery,
        automation,
        dropped_by,
    }
}

const NOTIFICATION_CLASS: &str = "android.app.Notification";

fn write_plain_text(parcel: &mut Parcel, text: Option<&str>) -> Result<()> {
    parcel.write_int32(1);
    parcel.write_string8_opt(text)?;
    Ok(())
}

pub fn relay_notification(
    state: &mut A11yState,
    package: &str,
    notification: &crate::value::Parcelable,
    event_time: i64,
) -> Verdict {
    let dropped = |reason| Verdict {
        delivery: None,
        automation: None,
        dropped_by: Some(reason),
    };
    if state.bound_service.is_none()
        && state.role_client(crate::misc::A11yRole::Automation).is_none()
    {
        return dropped(drop::NOT_BOUND);
    }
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
    let build = |connection_id: i32,
                 can_retrieve_content: bool,
                 wants: bool|
     -> Result<Parcel> {
        let mut data = Parcel::new();
        data.write_interface_token(crate::a11y_bind::SERVICE_CLIENT)?;
        data.write_int32(1);
        data.write_int32(1);
        data.write_int32(TYPE_NOTIFICATION_STATE_CHANGED);
        for _ in 0..5 {
            data.write_int32(0);
        }
        write_plain_text(&mut data, Some(package))?;
        data.write_int64(event_time);
        data.write_int32(if can_retrieve_content {
            connection_id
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
        data.write_int32(i32::from(wants));
        Ok(data)
    };
    let mut delivery = None;
    let mut automation = None;
    let mut service_dropped = Some(drop::NOT_BOUND);
    if let Some(bound) = state.bound_service.clone() {
        let filter = state.event_filter();
        let wants_reason = not_wanted(&filter, &view);
        let required_for_cache = state.service_uses_cache
            && CACHE_CRITICAL_EVENTS_MASK & TYPE_NOTIFICATION_STATE_CHANGED != 0;
        if wants_reason.is_some() && !required_for_cache {
            service_dropped = Some(wants_reason.unwrap_or(drop::EVENT_TYPES));
        } else if let Ok(data) = build(
            bound.connection_id,
            filter.can_retrieve_content,
            wants_reason.is_none(),
        ) {
            delivery = Some(client_delivery(bound.binder, data));
            service_dropped = None;
        } else {
            service_dropped = Some(drop::MALFORMED);
        }
    }
    let mut automation_dropped = Some(drop::NOT_BOUND);
    if let Some(client) = state.role_client(crate::misc::A11yRole::Automation) {
        let filter = state.event_filter_for(crate::misc::A11yRole::Automation);
        let wants_reason = not_wanted(&filter, &view);
        if wants_reason.is_some() {
            automation_dropped = Some(wants_reason.unwrap_or(drop::EVENT_TYPES));
        } else if let Ok(data) = build(
            state.role_connection_id(crate::misc::A11yRole::Automation),
            filter.can_retrieve_content,
            true,
        ) {
            automation = Some(client_delivery(client, data));
            automation_dropped = None;
        } else {
            automation_dropped = Some(drop::MALFORMED);
        }
    }
    let dropped_by = if delivery.is_some() || automation.is_some() {
        None
    } else {
        service_dropped.or(automation_dropped)
    };
    Verdict {
        delivery,
        automation,
        dropped_by,
    }
}

const TOAST_CLASS: &str = "android.widget.Toast";

pub fn relay_toast(
    state: &mut A11yState,
    package: &str,
    text: &str,
    event_time: i64,
) -> Verdict {
    let dropped = |reason| Verdict {
        delivery: None,
        automation: None,
        dropped_by: Some(reason),
    };
    if state.bound_service.is_none()
        && state.role_client(crate::misc::A11yRole::Automation).is_none()
    {
        return dropped(drop::NOT_BOUND);
    }
    let view = EventView {
        event_type: TYPE_NOTIFICATION_STATE_CHANGED,
        package: Some(package.to_string()),
        event_time,
        properties: 0,
        connection_offset: 0,
        source_offset: None,
        source_window: Some(UNDEFINED_WINDOW_ID),
        class_name: Some(TOAST_CLASS.to_string()),
    };
    let build = |connection_id: i32,
                 can_retrieve_content: bool,
                 wants: bool|
     -> Result<Parcel> {
        let mut data = Parcel::new();
        data.write_interface_token(crate::a11y_bind::SERVICE_CLIENT)?;
        data.write_int32(1);
        data.write_int32(1);
        data.write_int32(TYPE_NOTIFICATION_STATE_CHANGED);
        for _ in 0..5 {
            data.write_int32(0);
        }
        write_plain_text(&mut data, Some(package))?;
        data.write_int64(event_time);
        data.write_int32(if can_retrieve_content {
            connection_id
        } else {
            -1
        });
        data.write_int32(0);
        for value in [-1, -1, -1, -1, 0, 0, -1, -1, 0, 0, -1, -1] {
            data.write_int32(value);
        }
        write_plain_text(&mut data, Some(TOAST_CLASS))?;
        write_plain_text(&mut data, None)?;
        write_plain_text(&mut data, None)?;
        data.write_string16_opt(None)?;
        data.write_int32(1);
        data.write_int32(VAL_CHARSEQUENCE);
        write_plain_text(&mut data, Some(text))?;
        data.write_int32(UNDEFINED_WINDOW_ID);
        data.write_int64(UNDEFINED_NODE_ID);
        data.write_int32(-1);
        data.write_int32(1);
        data.write_int32(0);
        data.write_int32(i32::from(wants));
        Ok(data)
    };
    let mut delivery = None;
    let mut automation = None;
    let mut service_dropped = Some(drop::NOT_BOUND);
    if let Some(bound) = state.bound_service.clone() {
        let filter = state.event_filter();
        let wants_reason = not_wanted(&filter, &view);
        let required_for_cache = state.service_uses_cache
            && CACHE_CRITICAL_EVENTS_MASK & TYPE_NOTIFICATION_STATE_CHANGED != 0;
        if wants_reason.is_some() && !required_for_cache {
            service_dropped = Some(wants_reason.unwrap_or(drop::EVENT_TYPES));
        } else if let Ok(data) = build(
            bound.connection_id,
            filter.can_retrieve_content,
            wants_reason.is_none(),
        ) {
            delivery = Some(client_delivery(bound.binder, data));
            service_dropped = None;
        } else {
            service_dropped = Some(drop::MALFORMED);
        }
    }
    let mut automation_dropped = Some(drop::NOT_BOUND);
    if let Some(client) = state.role_client(crate::misc::A11yRole::Automation) {
        let filter = state.event_filter_for(crate::misc::A11yRole::Automation);
        let wants_reason = not_wanted(&filter, &view);
        if wants_reason.is_some() {
            automation_dropped = Some(wants_reason.unwrap_or(drop::EVENT_TYPES));
        } else if let Ok(data) = build(
            state.role_connection_id(crate::misc::A11yRole::Automation),
            filter.can_retrieve_content,
            true,
        ) {
            automation = Some(client_delivery(client, data));
            automation_dropped = None;
        } else {
            automation_dropped = Some(drop::MALFORMED);
        }
    }
    let dropped_by = if delivery.is_some() || automation.is_some() {
        None
    } else {
        service_dropped.or(automation_dropped)
    };
    Verdict {
        delivery,
        automation,
        dropped_by,
    }
}

pub fn read_send_args(parcel: &mut Parcel) -> Result<(i32, i64, Option<Vec<u8>>)> {
    let present = parcel.read_int32()?;
    if present == 0 {
        parcel.set_data_position(parcel.data_size());
        return Ok((0, 0, None));
    }
    let has_objects = !parcel.objects().is_empty();
    let remaining = parcel.remaining();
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

    fn bound_state() -> A11yState {
        let mut state = A11yState::new();
        let pending = crate::misc::A11yPendingBind {
            component: "p/.S".into(),
            package: "p".into(),
            class: "p.S".into(),
            token: 1,
            seq: 0,
            info: crate::value::Parcelable::Null,
        };
        state.bind_service(&pending, 0x5_0000_0003, 1, 0xf1, 0x1a11);
        state.service_config = Some(crate::a11y_config::A11yServiceConfig {
            event_types: -1,
            feedback_type: 0,
            notification_timeout: 0,
            flags: 0,
            capabilities: 1,
        });
        state
    }

    #[test]
    fn toast_event_carries_toast_class_package_and_text() {
        let mut state = bound_state();
        let verdict = relay_toast(&mut state, "pkg.a", "hello", 42);
        let delivery = verdict.delivery.expect("bound service receives the event");
        let mut data = delivery.data;
        data.set_data_position(0);
        data.enforce_interface(crate::a11y_bind::SERVICE_CLIENT)
            .unwrap();
        assert_eq!(data.read_int32().unwrap(), 1);
        let remaining = data.data_size() - data.data_position();
        let bytes = data.read_raw_bytes(remaining).unwrap();
        let view = EventView::parse(&bytes).expect("parse");
        assert_eq!(view.event_type, TYPE_NOTIFICATION_STATE_CHANGED);
        assert_eq!(view.package.as_deref(), Some("pkg.a"));
        assert_eq!(view.class_name.as_deref(), Some(TOAST_CLASS));
        assert_eq!(view.event_time, 42);
        assert_eq!(view.source_window, Some(UNDEFINED_WINDOW_ID));
        assert!(view.source_offset.is_some());
        let encoded = bytes
            .windows(b"hello".len())
            .any(|window| window == b"hello");
        assert!(encoded, "event text list contains the toast text");
    }

    #[test]
    fn an_event_whose_record_tail_cannot_be_parsed_is_dropped_never_delivered_unsealed() {
        let mut state = bound_state();
        let good = sample_event(32, "pkg.a", "C", 5, PROPERTY_IMPORTANT);
        assert!(relay(&mut state, Some(&good), 32).delivery.is_some());

        let texts = vec![None; 70];
        let long = sample_event_texts(32, "pkg.a", "C", 5, PROPERTY_IMPORTANT, &texts);
        let view = EventView::parse(&long).expect("the prefix parses");
        assert_eq!(view.source_offset, None);
        let verdict = relay(&mut state, Some(&long), 32);
        assert!(verdict.delivery.is_none());
        assert_eq!(verdict.dropped_by, Some(drop::UNSUPPORTED_RECORD));
        assert!(service_event(&long, &view, 9, true, true).is_none());
    }
}
