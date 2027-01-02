//! MODFILL: the ART-path `IClipboard` clip transactions, byte level.
//!
//! The clip bytes are verbatim from an ART guest's own
//! `ClipData.writeToParcel(p, 0)` (the same capture `mproc_intents.rs` uses);
//! the argument order after the clip is the image's `IClipboard$Stub`
//! (`setPrimaryClip(ClipData, String pkg, String attributionTag, int userId,
//! int deviceId)`, `getPrimaryClip(pkg, tag, userId, deviceId)`).
//! Fail-before: before MODFILL `setPrimaryClip` answered
//! `bad request ... no parcelable codec for android.content.ClipData`.

use raydo_parcel::binder::BinderId;
use raydo_parcel::Parcel;
use raydo_services::clipboard::{ClipboardService, ClipboardState};
use raydo_services::host::ServiceObject;
use std::sync::{Arc, Mutex};

const DESCRIPTOR: &str = "android.content.IClipboard";
/// `ClipData.writeToParcel` of `ClipData.newPlainText(null, "Shared from Raydo")`.
const REAL_CLIP_DATA: &str =
    "01000000ffffffff010000000a00000074006500780074002f0070006c00610069006e00\
00000000ffffffff00000000000000000000000001000000000000000000000001000000\
01000000100000005368617265642066726f6d2041434f5300000000ffffffff00000000\
000000000000000000000000";

fn hex_bytes(hex: &str) -> Vec<u8> {
    let cleaned: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
    (0..cleaned.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&cleaned[i..i + 2], 16).expect("hex"))
        .collect()
}

fn code(method: &str) -> u32 {
    raydo_aidl::lookup_by_name(DESCRIPTOR, method)
        .unwrap_or_else(|| panic!("{method} is in the AIDL table"))
        .code
}

fn caller_tail(parcel: &mut Parcel) {
    parcel.write_string16("dev.raydo.test").unwrap();
    parcel.write_string16_opt(None).unwrap();
    parcel.write_int32(0); // userId
    parcel.write_int32(0); // deviceId
}

fn request_set(clip: &[u8]) -> Parcel {
    let mut p = Parcel::new();
    p.write_int32(1); // writeTypedObject presence
    p.write_raw_bytes(clip);
    caller_tail(&mut p);
    p.set_data_position(0);
    p
}

fn request_plain() -> Parcel {
    let mut p = Parcel::new();
    caller_tail(&mut p);
    p.set_data_position(0);
    p
}

fn service() -> (ClipboardService, Arc<Mutex<ClipboardState>>) {
    let state = Arc::new(Mutex::new(ClipboardState::new()));
    (ClipboardService::new(Arc::clone(&state)), state)
}

#[test]
fn set_then_get_stamps_the_description_and_preserves_the_clip() {
    let clip = hex_bytes(REAL_CLIP_DATA);
    let (mut service, state) = service();
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let mut reply = Parcel::new();
    assert!(service
        .raw_transact(DESCRIPTOR, code("setPrimaryClip"), &mut request_set(&clip), &mut reply)
        .unwrap());
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    assert!(state.lock().unwrap().has_primary_clip());
    assert!(
        state.lock().unwrap().has_clipboard_text(),
        "the text is read from the clip, not guessed"
    );
    let (description_len, stored) = {
        let state = state.lock().unwrap();
        let facts = state.description().expect("facts");
        assert_eq!(facts.label, "");
        assert_eq!(facts.mime_types, vec!["text/plain".to_string()]);
        assert_eq!(facts.text.as_deref(), Some("Shared from Raydo"));
        assert_eq!(facts.html, None);
        assert_eq!(facts.uri, None);
        let len = facts.description_bytes.len();
        (len, state.primary.as_ref().expect("clip").bytes.clone())
    };
    let mut original = Parcel::new();
    original.unmarshall(&clip);
    let original_shape =
        raydo_services::parcelable::read_clip_shape(&mut original).expect("original shape");
    assert_eq!(description_len, original_shape.description_len);
    let mut decoded = Parcel::new();
    decoded.unmarshall(&stored);
    let shape = raydo_services::parcelable::read_clip_shape(&mut decoded).expect("stored shape");
    assert_eq!(shape.text.as_deref(), Some("Shared from Raydo"));
    assert_eq!(shape.is_styled, original_shape.is_styled);
    assert!(
        shape.timestamp >= before && shape.timestamp <= after,
        "timestamp {} is in [{before}, {after}]",
        shape.timestamp
    );
    assert_eq!(shape.classification_status, 2, "classification not performed");
    assert_eq!(
        &stored[description_len..],
        &clip[original_shape.description_len..],
        "everything after the stamped description is unchanged"
    );

    let mut reply = Parcel::new();
    assert!(service
        .raw_transact(DESCRIPTOR, code("getPrimaryClip"), &mut request_plain(), &mut reply)
        .unwrap());
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_int32().unwrap(), 1, "typed object present");
    let rest = reply.marshall()[8..].to_vec();
    assert_eq!(rest, stored, "the stamped clip comes back unchanged");
}

#[test]
fn a_spanned_clip_stores_and_replays_its_text_and_spans() {
    let mut parcel = Parcel::new();
    parcel.write_int32(1);
    parcel.write_string8_opt(None).unwrap();
    parcel.write_int32(1);
    parcel.write_string16("text/plain").unwrap();
    raydo_services::parcelable::write_bundle(&mut parcel, None).unwrap();
    parcel.write_int64(0);
    parcel.write_bool(false);
    parcel.write_int32(2);
    raydo_services::parcelable::write_bundle(
        &mut parcel,
        Some(&raydo_services::value::Bundle::new()),
    )
    .unwrap();
    parcel.write_int32(0);
    parcel.write_int32(1);
    parcel.write_int32(0);
    parcel.write_string8("example").unwrap();
    parcel.write_int32(11);
    parcel.write_string16("http://example.com").unwrap();
    parcel.write_int32(0);
    parcel.write_int32(7);
    parcel.write_int32(33);
    parcel.write_int32(2);
    parcel.write_int32(0xffff_0000u32 as i32);
    parcel.write_int32(0);
    parcel.write_int32(7);
    parcel.write_int32(17);
    parcel.write_int32(0);
    parcel.write_string8_opt(None).unwrap();
    for _ in 0..4 {
        parcel.write_int32(0);
    }
    let clip = parcel.marshall();

    let (mut service, state) = service();
    let mut reply = Parcel::new();
    service
        .raw_transact(
            DESCRIPTOR,
            code("setPrimaryClip"),
            &mut request_set(&clip),
            &mut reply,
        )
        .unwrap();
    {
        let state = state.lock().unwrap();
        let facts = state.description().expect("facts");
        assert_eq!(facts.mime_types, vec!["text/plain".to_string()]);
        assert_eq!(facts.text.as_deref(), Some("example"));
        assert!(facts.has_text);
    }

    let mut reply = Parcel::new();
    service
        .raw_transact(DESCRIPTOR, code("getPrimaryClip"), &mut request_plain(), &mut reply)
        .unwrap();
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_int32().unwrap(), 1, "typed object present");
    // `ClipboardService.setPrimaryClipInternal` stamps the description.
    let stamp = 44..52;
    let mut stored = reply.marshall()[8..].to_vec();
    assert_ne!(stored[stamp.clone()], [0; 8], "the clip is stamped");
    stored[stamp].fill(0);
    assert_eq!(stored, clip);
}

#[test]
fn the_description_is_the_clips_leading_bytes() {
    let clip = hex_bytes(REAL_CLIP_DATA);
    let (mut service, state) = service();
    let mut reply = Parcel::new();
    service
        .raw_transact(DESCRIPTOR, code("setPrimaryClip"), &mut request_set(&clip), &mut reply)
        .unwrap();
    let facts = state.lock().unwrap().description().cloned().unwrap();
    assert_eq!(facts.mime_types, vec!["text/plain".to_string()]);
    assert_eq!(facts.item_count, 1);
    let at = facts.description_bytes.len();
    let mut original = Parcel::new();
    original.unmarshall(&clip);
    let shape = raydo_services::parcelable::read_clip_shape(&mut original).expect("original shape");
    assert_eq!(at, shape.description_len);
    // label(null: 1,-1) mime(1,"text/plain") extras(0|-1) timestamp isStyled
    // classification confidences — everything before the icon word. The
    // description is the clip's leading bytes with the stamped fields changed.
    assert_eq!(
        &facts.description_bytes[..shape.timestamp_offset],
        &clip[..shape.timestamp_offset]
    );
    assert_eq!(
        &facts.description_bytes[shape.classification_offset + 4..],
        &clip[shape.classification_offset + 4..at]
    );
    assert_eq!(&clip[at..at + 4], &0i32.to_le_bytes(), "icon word follows the description");
    assert_eq!(&clip[at + 4..at + 8], &1i32.to_le_bytes(), "then the item count");

    let mut reply = Parcel::new();
    service
        .raw_transact(
            DESCRIPTOR,
            code("getPrimaryClipDescription"),
            &mut request_plain(),
            &mut reply,
        )
        .unwrap();
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0);
    assert_eq!(reply.read_int32().unwrap(), 1);
    assert_eq!(
        &reply.marshall()[8..],
        &facts.description_bytes[..],
        "ClipDescription.CREATOR reads the stored description bytes"
    );
}

#[test]
fn a_listener_gets_one_oneway_change_per_set_and_one_per_real_clear() {
    let clip = hex_bytes(REAL_CLIP_DATA);
    let (mut service, state) = service();
    state.lock().unwrap().add_listener(Some(BinderId(77)));
    let mut reply = Parcel::new();
    service
        .raw_transact(DESCRIPTOR, code("setPrimaryClip"), &mut request_set(&clip), &mut reply)
        .unwrap();
    let deliveries = service.drain_raw_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target, BinderId(77));
    assert_eq!(deliveries[0].interface, "android.content.IOnPrimaryClipChangedListener");
    assert_eq!(deliveries[0].code, 1);
    assert!(service.drain_raw_deliveries().is_empty(), "drained once");

    let mut reply = Parcel::new();
    service
        .raw_transact(DESCRIPTOR, code("clearPrimaryClip"), &mut request_plain(), &mut reply)
        .unwrap();
    assert_eq!(service.drain_raw_deliveries().len(), 1);
    assert!(!state.lock().unwrap().has_primary_clip());
    // Clearing an empty clipboard changes nothing, so nothing is announced.
    let mut reply = Parcel::new();
    service
        .raw_transact(DESCRIPTOR, code("clearPrimaryClip"), &mut request_plain(), &mut reply)
        .unwrap();
    assert!(service.drain_raw_deliveries().is_empty());
}

#[test]
fn an_empty_clipboard_answers_null_for_the_clip_and_the_description() {
    let (mut service, _state) = service();
    for method in ["getPrimaryClip", "getPrimaryClipDescription"] {
        let mut reply = Parcel::new();
        service
            .raw_transact(DESCRIPTOR, code(method), &mut request_plain(), &mut reply)
            .unwrap();
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().unwrap(), 0, "{method}: no exception");
        assert_eq!(reply.read_int32().unwrap(), 0, "{method}: null object");
    }
}

#[test]
fn a_uri_item_is_stored_and_an_icon_is_refused_by_name() {
    // The real clip with the first item's Uri slot (4th int from the end:
    // intent, uri, activityInfo, textLinks) set to a StringUri.
    let mut clip = hex_bytes(REAL_CLIP_DATA);
    let len = clip.len();
    clip.truncate(len - 12); // drop uri/activityInfo/textLinks (all 0)
    clip.extend_from_slice(&1i32.to_le_bytes()); // uri present
    clip.extend_from_slice(&1i32.to_le_bytes()); // StringUri
    let uri = "content://dev.raydo.test/file";
    clip.extend_from_slice(&(uri.len() as i32).to_le_bytes());
    let mut text = uri.as_bytes().to_vec();
    text.push(0);
    while text.len() % 4 != 0 {
        text.push(0);
    }
    clip.extend_from_slice(&text);
    clip.extend_from_slice(&0i32.to_le_bytes()); // activityInfo
    clip.extend_from_slice(&0i32.to_le_bytes()); // textLinks
    let (mut service, state) = service();
    let mut reply = Parcel::new();
    service
        .raw_transact(DESCRIPTOR, code("setPrimaryClip"), &mut request_set(&clip), &mut reply)
        .unwrap();
    {
        let state = state.lock().unwrap();
        let facts = state.description().expect("facts");
        assert!(facts.has_uri);
        assert_eq!(facts.uri.as_deref(), Some(uri));
        assert_eq!(facts.text.as_deref(), Some("Shared from Raydo"));
        assert_eq!(facts.html, None);
    }

    // An icon Bitmap is a named refusal, not a misread.
    let mut with_icon = hex_bytes(REAL_CLIP_DATA);
    let at = state.lock().unwrap().description().unwrap().description_bytes.len();
    with_icon[at..at + 4].copy_from_slice(&1i32.to_le_bytes());
    let mut reply = Parcel::new();
    let error = service
        .raw_transact(DESCRIPTOR, code("setPrimaryClip"), &mut request_set(&with_icon), &mut reply)
        .expect_err("an icon is not modelled");
    assert!(matches!(error, raydo_services::ServiceError::UnsupportedParcelable { .. }));
}

#[test]
fn the_clip_writer_matches_the_framework_text_layout() {
    let mut parcel = Parcel::new();
    raydo_services::parcelable::write_clip_data(
        &mut parcel,
        None,
        "text/plain",
        Some("Shared from Raydo"),
        None,
        None,
    )
    .expect("write clip");
    assert_eq!(parcel.marshall(), hex_bytes(REAL_CLIP_DATA));
}

#[test]
fn the_clip_writer_round_trips_html_and_uri_shapes() {
    let mut parcel = Parcel::new();
    raydo_services::parcelable::write_clip_data(
        &mut parcel,
        Some("site"),
        "text/html",
        Some("plain fallback"),
        Some("<b>bold</b>"),
        None,
    )
    .expect("write html clip");
    let bytes = parcel.marshall();
    let mut decoded = Parcel::new();
    decoded.unmarshall(&bytes);
    let shape = raydo_services::parcelable::read_clip_shape(&mut decoded).expect("decode");
    assert_eq!(decoded.data_position(), bytes.len());
    assert_eq!(shape.label, "site");
    assert_eq!(shape.mime_types, vec!["text/html".to_string()]);
    assert_eq!(shape.item_count, 1);
    assert_eq!(shape.text.as_deref(), Some("plain fallback"));
    assert_eq!(shape.html.as_deref(), Some("<b>bold</b>"));
    assert_eq!(shape.uri, None);
    assert!(shape.has_text);
    assert!(!shape.has_uri);
    assert!(!shape.has_intent);
    assert!(shape.description_len > 0 && shape.description_len < bytes.len());

    let mut parcel = Parcel::new();
    raydo_services::parcelable::write_clip_data(
        &mut parcel,
        None,
        "text/uri-list",
        None,
        None,
        Some("content://dev.raydo.test/file"),
    )
    .expect("write uri clip");
    let bytes = parcel.marshall();
    let mut decoded = Parcel::new();
    decoded.unmarshall(&bytes);
    let shape = raydo_services::parcelable::read_clip_shape(&mut decoded).expect("decode");
    assert_eq!(decoded.data_position(), bytes.len());
    assert_eq!(shape.label, "");
    assert_eq!(shape.mime_types, vec!["text/uri-list".to_string()]);
    assert_eq!(shape.item_count, 1);
    assert_eq!(shape.text, None);
    assert_eq!(shape.html, None);
    assert_eq!(shape.uri.as_deref(), Some("content://dev.raydo.test/file"));
    assert!(!shape.has_text);
    assert!(shape.has_uri);
    assert!(!shape.has_intent);
}

/// A `Spanned` clip item carries span type ids and payloads between the text
/// and the span terminator. The clipboard reader skips them, keeps the
/// description's `isStyledText` flag, and still stamps timestamp/classification.
#[test]
fn spanned_item_text_is_read_and_the_styled_flag_survives() {
    let mut p = Parcel::new();
    // ClipDescription: label "label", one mime type, no extras.
    p.write_int32(1);
    p.write_string8("label").unwrap();
    p.write_int32(1);
    p.write_string16("text/plain").unwrap();
    p.write_int32(-1);
    p.write_int64(0);
    p.write_bool(true); // isStyledText
    p.write_int32(1); // CLASSIFICATION_NOT_COMPLETE
    p.write_int32(0); // empty confidence Bundle
    p.write_int32(0); // no icon
    p.write_int32(1); // one item
    // Text: Spanned kind 0, text, then UnderlineSpan (type 6, no payload) and
    // StyleSpan (type 7, two ints), each with start/end/flags, then terminator.
    p.write_int32(0);
    p.write_string8("Hello this is some text").unwrap();
    p.write_int32(6);
    p.write_int32(0);
    p.write_int32(5);
    p.write_int32(0);
    p.write_int32(7);
    p.write_int32(1);
    p.write_int32(1);
    p.write_int32(6);
    p.write_int32(10);
    p.write_int32(0);
    p.write_int32(0);
    p.write_string8_opt(None).unwrap(); // html
    for _ in 0..4 {
        p.write_int32(0); // intent, uri, activityInfo, textLinks
    }
    let clip = p.marshall();
    let mut original = Parcel::new();
    original.unmarshall(&clip);
    let original_shape =
        raydo_services::parcelable::read_clip_shape(&mut original).expect("parse spanned clip");
    assert_eq!(original_shape.text.as_deref(), Some("Hello this is some text"));
    assert!(original_shape.is_styled);

    let (mut service, state) = service();
    let mut reply = Parcel::new();
    service
        .raw_transact(DESCRIPTOR, code("setPrimaryClip"), &mut request_set(&clip), &mut reply)
        .unwrap();
    let facts = state.lock().unwrap().description().cloned().unwrap();
    assert_eq!(facts.text.as_deref(), Some("Hello this is some text"));
    let desc = &facts.description_bytes;
    assert_eq!(desc.len(), original_shape.description_len);
    let ts = original_shape.timestamp_offset;
    assert_eq!(desc[ts + 8], 1, "the styled flag is preserved after stamping");
    let stamp = i64::from_le_bytes(desc[ts..ts + 8].try_into().unwrap());
    assert!(stamp > 0, "timestamp is stamped");
    let class_at = original_shape.classification_offset;
    let class = i32::from_le_bytes(desc[class_at..class_at + 4].try_into().unwrap());
    assert_eq!(class, 2, "classification not performed");

    let mut reply = Parcel::new();
    service
        .raw_transact(
            DESCRIPTOR,
            code("getPrimaryClipDescription"),
            &mut request_plain(),
            &mut reply,
        )
        .unwrap();
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0);
    assert_eq!(reply.read_int32().unwrap(), 1);
    assert_eq!(&reply.marshall()[8..], &desc[..], "description bytes keep the styled flag");
}
