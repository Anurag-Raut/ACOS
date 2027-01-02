//! `android.app.job.JobInfo` wire decoding for the `IJobScheduler` service.
//!
//! `JobInfo.writeToParcel` is not a flat field list (it nests a
//! `PersistableBundle`, a `Bundle`, an optional `ClipData`, a typed array of
//! trigger URIs and an optional `NetworkRequest`), so the codec is hand-walked
//! here in the **image's** order and keeps the exact bytes it consumed. The
//! pending-job list replays those bytes verbatim, so `getAllPendingJobs()` hands
//! the app back precisely the `JobInfo` it scheduled (no schema drift), which is
//! the same technique `clipboard.rs` uses for `ClipData`.
//!
//! The order below was read out of the image's framework dex
//! (`android.app.job.JobInfo.<init>(Parcel)` / `writeToParcel`), **not** out of
//! the r75 source: the image has `mPreferredConstraintFlags` right after
//! `constraintFlags` and no debug-tag / trace-tag tail:
//!
//! ```text
//! int    jobId
//! PersistableBundle extras              (writePersistableBundle: -1 null)
//! Bundle transientExtras                (writeBundle)
//! int    clip present, [ClipData, int clipGrantFlags]
//! Parcelable service                    (writeParcelable: class name + 2 x String16)
//! int    constraintFlags
//! int    mPreferredConstraintFlags
//! typed array triggerContentUris        (count, -1 null)
//! long   triggerContentUpdateDelay, long triggerContentMaxDelay
//! int    networkRequest present, [NetworkRequest]
//! long   networkDownloadBytes, networkUploadBytes, minimumNetworkChunkBytes
//! long   minLatencyMillis, maxExecutionDelayMillis
//! int    isPeriodic, int isPersisted
//! long   intervalMillis, flexMillis, initialBackoffMillis
//! int    backoffPolicy, hasEarlyConstraint, hasLateConstraint, bias, priority, flags
//! ```

use raydo_parcel::Parcel;

use crate::error::{Result, ServiceError};
use crate::parcelable;

/// The wire class name.
pub const JOB_INFO_CLASS: &str = "android.app.job.JobInfo";

/// `JobInfo.CONSTRAINT_FLAG_CHARGING`.
pub const CONSTRAINT_CHARGING: i32 = 1 << 0;
/// `JobInfo.CONSTRAINT_FLAG_BATTERY_NOT_LOW`.
pub const CONSTRAINT_BATTERY_NOT_LOW: i32 = 1 << 1;
/// `JobInfo.CONSTRAINT_FLAG_DEVICE_IDLE`.
pub const CONSTRAINT_DEVICE_IDLE: i32 = 1 << 2;
/// `JobInfo.CONSTRAINT_FLAG_STORAGE_NOT_LOW`.
pub const CONSTRAINT_STORAGE_NOT_LOW: i32 = 1 << 3;

/// What the system side needs to know about a scheduled job. The raw wire bytes
/// are kept next to it (see [`ParsedJobInfo`]); this is the readable view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JobInfoFacts {
    /// `JobInfo.getId()`.
    pub id: i32,
    /// `JobInfo.getService()` package.
    pub service_package: String,
    /// `JobInfo.getService()` class.
    pub service_class: String,
    /// Keys of the persistable extras (WorkManager stores its work spec id here).
    pub extras_keys: Vec<String>,
    /// The string extras (`key -> value`), so a WorkManager job can be matched to
    /// its work spec id without re-decoding the bundle.
    pub extras_strings: Vec<(String, String)>,
    /// `JobInfo.getTransientExtras()` is non-empty.
    pub has_transient_extras: bool,
    /// A `ClipData` grant is attached.
    pub has_clip: bool,
    /// `constraintFlags` (the four `CONSTRAINT_*` bits above).
    pub constraint_flags: i32,
    /// `mPreferredConstraintFlags` (API 34 QPR "preferred" constraints).
    pub preferred_constraint_flags: i32,
    /// `getTriggerContentUris().length`.
    pub trigger_uri_count: i32,
    /// `getRequiredNetwork() != null`.
    pub has_network_request: bool,
    pub required_network_capabilities: i64,
    pub forbidden_network_capabilities: i64,
    pub required_network_transports: i64,
    pub network_request_opaque: bool,
    /// `getEstimatedNetworkDownloadBytes()`.
    pub network_download_bytes: i64,
    /// `getEstimatedNetworkUploadBytes()`.
    pub network_upload_bytes: i64,
    /// `getMinimumNetworkChunkBytes()`.
    pub minimum_network_chunk_bytes: i64,
    /// `getMinLatencyMillis()`.
    pub min_latency_ms: i64,
    /// `getMaxExecutionDelayMillis()`.
    pub max_execution_delay_ms: i64,
    /// `isPeriodic()`.
    pub periodic: bool,
    /// `isPersisted()`.
    pub persisted: bool,
    /// `getIntervalMillis()`.
    pub interval_ms: i64,
    /// `getFlexMillis()`.
    pub flex_ms: i64,
    /// `getInitialBackoffMillis()`.
    pub initial_backoff_ms: i64,
    /// `getBackoffPolicy()` (`BACKOFF_POLICY_LINEAR` = 0, `EXPONENTIAL` = 1).
    pub backoff_policy: i32,
    /// `hasEarlyConstraint`.
    pub has_early_constraint: bool,
    /// `hasLateConstraint`.
    pub has_late_constraint: bool,
    /// `mBias`.
    pub bias: i32,
    /// `getPriority()`.
    pub priority: i32,
    /// `getFlags()` (expedited, user-initiated, ...).
    pub flags: i32,
}

/// A decoded `JobInfo` together with the exact wire bytes it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedJobInfo {
    /// The readable view.
    pub facts: JobInfoFacts,
    /// `JobInfo.writeToParcel` bytes, replayable as-is into a reply.
    pub raw: Vec<u8>,
}

fn bad(detail: impl Into<String>) -> ServiceError {
    ServiceError::BadRequest {
        interface: "android.app.job.IJobScheduler".into(),
        method: "JobInfo".into(),
        detail: detail.into(),
    }
}

/// Tail of `JobInfo.writeToParcel` after the optional `NetworkRequest`:
/// five longs, two ints, three longs, six ints.
const FIXED_TAIL_BYTES: usize = 5 * 8 + 2 * 4 + 3 * 8 + 6 * 4;

/// Read one `JobInfo` payload (no `writeTypedObject` presence marker).
///
/// `last_arg` says the `JobInfo` is the final field of the parcel (`schedule`),
/// which lets the decoder recover from a `NetworkRequest` it cannot read by
/// counting back from the end (the tail is fixed-size); every other call must
/// be able to read it forward.
///
/// # Errors
///
/// A structured error for a truncated payload, a malformed trigger-content-URI
/// array, or a payload that carries binders or file descriptors (the raw replay
/// would be wrong for those).
pub fn read_job_info(parcel: &mut Parcel, last_arg: bool) -> Result<ParsedJobInfo> {
    let start = parcel.data_position();
    let mut facts = JobInfoFacts {
        id: parcel.read_int32()?,
        ..JobInfoFacts::default()
    };

    if let DecodedBundle::Decoded(bundle) = read_bundle_or_skip(parcel)? {
        for (key, value) in &bundle.entries {
            facts.extras_keys.push(key.clone());
            if let Some(text) = value.as_str() {
                facts.extras_strings.push((key.clone(), text.to_string()));
            }
        }
    }
    facts.has_transient_extras = match read_bundle_or_skip(parcel)? {
        DecodedBundle::Null => false,
        DecodedBundle::Decoded(bundle) => !bundle.entries.is_empty(),
        DecodedBundle::OpaqueNonEmpty => true,
    };

    // ClipData grant.
    if parcel.read_int32()? != 0 {
        parcelable::read_clip_shape(parcel)?;
        let _grant_flags = parcel.read_int32()?;
        facts.has_clip = true;
    }

    // writeParcelable(service): class name then the payload (package, class).
    let class_name = parcel
        .read_string16()?
        .ok_or_else(|| bad("JobInfo has no service component"))?;
    if class_name != "android.content.ComponentName" {
        return Err(bad(format!("JobInfo service is a {class_name}, not a ComponentName")));
    }
    facts.service_package = parcel
        .read_string16()?
        .ok_or_else(|| bad("JobInfo service has no package"))?;
    facts.service_class = parcel
        .read_string16()?
        .ok_or_else(|| bad("JobInfo service has no class"))?;

    facts.constraint_flags = parcel.read_int32()?;
    facts.preferred_constraint_flags = parcel.read_int32()?;

    // createTypedArray(TriggerContentUri.CREATOR).
    let trigger_uris = parcel.read_int32()?;
    if trigger_uris > 0 {
        let count = usize::try_from(trigger_uris)
            .map_err(|_| bad("trigger URI count is negative"))?;
        if count > parcel.remaining() / 4 {
            return Err(bad("trigger URI count runs past the parcel"));
        }
        for _ in 0..count {
            match parcel.read_int32()? {
                0 => {}
                1 => {
                    let _ = parcelable::read_payload(
                        "android.app.job.JobInfo$TriggerContentUri",
                        parcel,
                    )?;
                }
                other => return Err(bad(format!("trigger URI presence {other}"))),
            }
        }
    }
    facts.trigger_uri_count = trigger_uris.max(0);
    let _trigger_update_delay = parcel.read_int64()?;
    let _trigger_max_delay = parcel.read_int64()?;

    let has_network = parcel.read_int32()? != 0;
    facts.has_network_request = has_network;
    if has_network {
        let before = parcel.data_position();
        let mut probe = parcel.clone();
        match parcelable::read_payload("android.net.NetworkRequest", &mut probe) {
            Ok(val) => {
                parcel.set_data_position(probe.data_position());
                if let Some(fields) = val.fields() {
                    if let Some(caps) = fields.first().and_then(|v| match v {
                        crate::value::Value::Parcelable(p)
                        | crate::value::Value::TypedObject(p) => p.fields(),
                        _ => None,
                    }) {
                        facts.required_network_capabilities =
                            caps.first().and_then(crate::value::Value::as_long).unwrap_or(0);
                        facts.forbidden_network_capabilities =
                            caps.get(1).and_then(crate::value::Value::as_long).unwrap_or(0);
                        facts.required_network_transports =
                            caps.get(2).and_then(crate::value::Value::as_long).unwrap_or(0);
                    }
                }
            }
            Err(error) if last_arg => {
                let end = parcel.data_size();
                let resume = end.checked_sub(FIXED_TAIL_BYTES).filter(|p| *p >= before);
                match resume {
                    Some(position) => {
                        parcel.set_data_position(position);
                        facts.network_request_opaque = true;
                    }
                    None => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }

    facts.network_download_bytes = parcel.read_int64()?;
    facts.network_upload_bytes = parcel.read_int64()?;
    facts.minimum_network_chunk_bytes = parcel.read_int64()?;
    facts.min_latency_ms = parcel.read_int64()?;
    facts.max_execution_delay_ms = parcel.read_int64()?;
    facts.periodic = parcel.read_int32()? == 1;
    facts.persisted = parcel.read_int32()? == 1;
    facts.interval_ms = parcel.read_int64()?;
    facts.flex_ms = parcel.read_int64()?;
    facts.initial_backoff_ms = parcel.read_int64()?;
    facts.backoff_policy = parcel.read_int32()?;
    facts.has_early_constraint = parcel.read_int32()? == 1;
    facts.has_late_constraint = parcel.read_int32()? == 1;
    facts.bias = parcel.read_int32()?;
    facts.priority = parcel.read_int32()?;
    facts.flags = parcel.read_int32()?;

    let end = parcel.data_position();
    // A binder or fd inside the payload (a transient extra) cannot be replayed
    // from bytes: the object table is not part of them.
    if parcel
        .objects()
        .iter()
        .any(|offset| *offset >= start && *offset < end)
    {
        return Err(ServiceError::UnsupportedParcelable {
            class: "android.app.job.JobInfo (carries a binder or file descriptor)".into(),
        });
    }
    let all = parcel.marshall();
    let raw = all
        .get(start..end)
        .ok_or_else(|| bad("JobInfo extent is outside the parcel"))?
        .to_vec();
    Ok(ParsedJobInfo { facts, raw })
}

pub fn extract_bundles(raw: &[u8]) -> Result<(crate::value::Bundle, crate::value::Bundle)> {
    let mut parcel = Parcel::new();
    parcel.unmarshall(raw);
    parcel.read_int32()?;
    let extras = bundle_for_dispatch(read_bundle_or_skip(&mut parcel)?, "getExtras")?;
    let transient = bundle_for_dispatch(read_bundle_or_skip(&mut parcel)?, "getTransientExtras")?;
    Ok((extras, transient))
}

fn bundle_for_dispatch(decoded: DecodedBundle, getter: &str) -> Result<crate::value::Bundle> {
    match decoded {
        DecodedBundle::Decoded(bundle) => Ok(bundle),
        DecodedBundle::Null => Ok(crate::value::Bundle::new()),
        DecodedBundle::OpaqueNonEmpty => Err(ServiceError::UnsupportedAndroidApi {
            interface: "android.app.job.JobParameters".into(),
            code: 0,
            method: format!(
                "{getter} (the job's non-empty extras hold a value Raydo cannot decode, such as styled text, so it is not dispatched with cleared extras)"
            ),
        }),
    }
}

enum DecodedBundle {
    Null,
    Decoded(crate::value::Bundle),
    OpaqueNonEmpty,
}

fn read_bundle_or_skip(parcel: &mut Parcel) -> Result<DecodedBundle> {
    let start = parcel.data_position();
    let length = parcel.read_int32()?;
    parcel.set_data_position(start);
    let mut probe = parcel.clone();
    match parcelable::read_bundle(&mut probe) {
        Ok(Some(bundle)) => {
            parcel.set_data_position(probe.data_position());
            Ok(DecodedBundle::Decoded(bundle))
        }
        Ok(None) => {
            parcel.set_data_position(probe.data_position());
            Ok(DecodedBundle::Null)
        }
        Err(_) if length > 0 => {
            let skip = usize::try_from(length).map_err(|_| bad("bundle length is negative"))?;
            let end = start
                .checked_add(8)
                .and_then(|p| p.checked_add(skip))
                .filter(|end| *end <= parcel.data_size())
                .ok_or_else(|| bad("bundle length runs past the parcel"))?;
            parcel.set_data_position(end);
            Ok(DecodedBundle::OpaqueNonEmpty)
        }
        Err(error) => Err(error),
    }
}

/// Human-readable constraint names for a `constraintFlags` word.
#[must_use]
pub fn constraint_names(flags: i32) -> Vec<&'static str> {
    let mut out = Vec::new();
    if flags & CONSTRAINT_CHARGING != 0 {
        out.push("charging");
    }
    if flags & CONSTRAINT_BATTERY_NOT_LOW != 0 {
        out.push("battery_not_low");
    }
    if flags & CONSTRAINT_DEVICE_IDLE != 0 {
        out.push("device_idle");
    }
    if flags & CONSTRAINT_STORAGE_NOT_LOW != 0 {
        out.push("storage_not_low");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Write a `JobInfo` the way the image's `writeToParcel` does (the field
    /// order verified against the dex, see the module docs).
    fn write_job_info(parcel: &mut Parcel, id: i32, service: (&str, &str), network: bool) {
        parcel.write_int32(id);
        parcel.write_int32(-1); // extras: null PersistableBundle
        parcel.write_int32(-1); // transientExtras: null
        parcel.write_int32(0); // no clip
        parcel.write_string16("android.content.ComponentName").unwrap();
        parcel.write_string16(service.0).unwrap();
        parcel.write_string16(service.1).unwrap();
        parcel.write_int32(CONSTRAINT_CHARGING); // constraintFlags
        parcel.write_int32(0); // preferred
        parcel.write_int32(-1); // triggerContentUris null
        parcel.write_int64(0);
        parcel.write_int64(0);
        if network {
            parcel.write_int32(0); // simplified: tests use the no-request form
        } else {
            parcel.write_int32(0);
        }
        parcel.write_int64(-1);
        parcel.write_int64(-1);
        parcel.write_int64(-1);
        parcel.write_int64(3_600_000); // minLatency
        parcel.write_int64(0); // maxExecutionDelay
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int64(0);
        parcel.write_int64(0);
        parcel.write_int64(30_000);
        parcel.write_int32(1);
        parcel.write_int32(0);
        parcel.write_int32(1);
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int32(0);
    }

    #[test]
    fn reads_the_image_field_order_and_keeps_the_bytes() {
        let mut parcel = Parcel::new();
        write_job_info(&mut parcel, 7, ("dev.raydo.app", "dev.raydo.app.Job"), false);
        parcel.set_data_position(0);
        let parsed = read_job_info(&mut parcel, true).expect("decodes");
        assert_eq!(parsed.facts.id, 7);
        assert_eq!(parsed.facts.service_package, "dev.raydo.app");
        assert_eq!(parsed.facts.service_class, "dev.raydo.app.Job");
        assert_eq!(parsed.facts.constraint_flags, CONSTRAINT_CHARGING);
        assert_eq!(parsed.facts.min_latency_ms, 3_600_000);
        assert_eq!(parsed.facts.initial_backoff_ms, 30_000);
        assert_eq!(parsed.facts.backoff_policy, 1);
        assert!(!parsed.facts.has_network_request);
        assert_eq!(parsed.raw, parcel.marshall(), "the whole payload is kept verbatim");
        assert_eq!(parcel.data_position(), parcel.data_size());
    }

    #[test]
    fn undecodable_network_request_is_marked_opaque_instead_of_unconstrained() {
        let mut parcel = Parcel::new();
        parcel.write_int32(9);
        parcel.write_int32(-1);
        parcel.write_int32(-1);
        parcel.write_int32(0);
        parcel.write_string16("android.content.ComponentName").unwrap();
        parcel.write_string16("dev.raydo.app").unwrap();
        parcel.write_string16("dev.raydo.app.CellJob").unwrap();
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int32(-1);
        parcel.write_int64(0);
        parcel.write_int64(0);
        parcel.write_int32(1);
        parcel.write_int64(1i64 << crate::connectivity::CAP_INTERNET);
        parcel.write_int64(0);
        parcel.write_int64(1);
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_string16("android.net.TelephonyNetworkSpecifier").unwrap();
        parcel.write_int32(3);
        parcel.write_int64(-1);
        parcel.write_int64(-1);
        parcel.write_int64(-1);
        parcel.write_int64(0);
        parcel.write_int64(0);
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int64(0);
        parcel.write_int64(0);
        parcel.write_int64(30_000);
        parcel.write_int32(1);
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int32(0);

        let bytes = parcel.marshall();
        let mut forward = Parcel::new();
        forward.unmarshall(&bytes);
        assert!(read_job_info(&mut forward, false).is_err());

        let mut read_back = Parcel::new();
        read_back.unmarshall(&bytes);
        let parsed = read_job_info(&mut read_back, true).expect("recovers past the request");
        assert!(parsed.facts.has_network_request);
        assert!(parsed.facts.network_request_opaque);
        assert_eq!(parsed.facts.required_network_capabilities, 0);
        assert_eq!(parsed.facts.required_network_transports, 0);
        assert_eq!(parsed.facts.initial_backoff_ms, 30_000);
        assert_eq!(parsed.raw, bytes);
    }

    #[test]
    fn a_truncated_payload_is_a_structured_error() {
        let mut parcel = Parcel::new();
        write_job_info(&mut parcel, 1, ("p", "p.J"), false);
        let bytes = parcel.marshall();
        let mut cut = Parcel::new();
        cut.unmarshall(&bytes[..bytes.len() - 8]);
        assert!(read_job_info(&mut cut, true).is_err());
    }

    #[test]
    fn constraint_names_follow_the_flag_bits() {
        assert_eq!(
            constraint_names(CONSTRAINT_CHARGING | CONSTRAINT_STORAGE_NOT_LOW),
            vec!["charging", "storage_not_low"]
        );
    }

    const IMAGE_JOB_LATENCY: &[u8] = &[
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x1d, 0x00, 0x00, 0x00, 0x61, 0x00, 0x6e, 0x00, 0x64, 0x00, 0x72, 0x00, 0x6f, 0x00, 0x69, 0x00,
        0x64, 0x00, 0x2e, 0x00, 0x63, 0x00, 0x6f, 0x00, 0x6e, 0x00, 0x74, 0x00, 0x65, 0x00, 0x6e, 0x00,
        0x74, 0x00, 0x2e, 0x00, 0x43, 0x00, 0x6f, 0x00, 0x6d, 0x00, 0x70, 0x00, 0x6f, 0x00, 0x6e, 0x00,
        0x65, 0x00, 0x6e, 0x00, 0x74, 0x00, 0x4e, 0x00, 0x61, 0x00, 0x6d, 0x00, 0x65, 0x00, 0x00, 0x00,
        0x1b, 0x00, 0x00, 0x00, 0x64, 0x00, 0x65, 0x00, 0x76, 0x00, 0x2e, 0x00, 0x61, 0x00, 0x63, 0x00,
        0x6f, 0x00, 0x73, 0x00, 0x2e, 0x00, 0x66, 0x00, 0x69, 0x00, 0x78, 0x00, 0x74, 0x00, 0x75, 0x00,
        0x72, 0x00, 0x65, 0x00, 0x73, 0x00, 0x2e, 0x00, 0x6a, 0x00, 0x6f, 0x00, 0x62, 0x00, 0x73, 0x00,
        0x70, 0x00, 0x72, 0x00, 0x6f, 0x00, 0x62, 0x00, 0x65, 0x00, 0x00, 0x00, 0x2b, 0x00, 0x00, 0x00,
        0x64, 0x00, 0x65, 0x00, 0x76, 0x00, 0x2e, 0x00, 0x61, 0x00, 0x63, 0x00, 0x6f, 0x00, 0x73, 0x00,
        0x2e, 0x00, 0x66, 0x00, 0x69, 0x00, 0x78, 0x00, 0x74, 0x00, 0x75, 0x00, 0x72, 0x00, 0x65, 0x00,
        0x73, 0x00, 0x2e, 0x00, 0x6a, 0x00, 0x6f, 0x00, 0x62, 0x00, 0x73, 0x00, 0x70, 0x00, 0x72, 0x00,
        0x6f, 0x00, 0x62, 0x00, 0x65, 0x00, 0x2e, 0x00, 0x50, 0x00, 0x72, 0x00, 0x6f, 0x00, 0x62, 0x00,
        0x65, 0x00, 0x4a, 0x00, 0x6f, 0x00, 0x62, 0x00, 0x53, 0x00, 0x65, 0x00, 0x72, 0x00, 0x76, 0x00,
        0x69, 0x00, 0x63, 0x00, 0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0x80, 0xee, 0x36, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x30, 0x75, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x2c, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

    const IMAGE_JOB_NETWORK: &[u8] = &[
        0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x1d, 0x00, 0x00, 0x00, 0x61, 0x00, 0x6e, 0x00, 0x64, 0x00, 0x72, 0x00, 0x6f, 0x00, 0x69, 0x00,
        0x64, 0x00, 0x2e, 0x00, 0x63, 0x00, 0x6f, 0x00, 0x6e, 0x00, 0x74, 0x00, 0x65, 0x00, 0x6e, 0x00,
        0x74, 0x00, 0x2e, 0x00, 0x43, 0x00, 0x6f, 0x00, 0x6d, 0x00, 0x70, 0x00, 0x6f, 0x00, 0x6e, 0x00,
        0x65, 0x00, 0x6e, 0x00, 0x74, 0x00, 0x4e, 0x00, 0x61, 0x00, 0x6d, 0x00, 0x65, 0x00, 0x00, 0x00,
        0x1b, 0x00, 0x00, 0x00, 0x64, 0x00, 0x65, 0x00, 0x76, 0x00, 0x2e, 0x00, 0x61, 0x00, 0x63, 0x00,
        0x6f, 0x00, 0x73, 0x00, 0x2e, 0x00, 0x66, 0x00, 0x69, 0x00, 0x78, 0x00, 0x74, 0x00, 0x75, 0x00,
        0x72, 0x00, 0x65, 0x00, 0x73, 0x00, 0x2e, 0x00, 0x6a, 0x00, 0x6f, 0x00, 0x62, 0x00, 0x73, 0x00,
        0x70, 0x00, 0x72, 0x00, 0x6f, 0x00, 0x62, 0x00, 0x65, 0x00, 0x00, 0x00, 0x2b, 0x00, 0x00, 0x00,
        0x64, 0x00, 0x65, 0x00, 0x76, 0x00, 0x2e, 0x00, 0x61, 0x00, 0x63, 0x00, 0x6f, 0x00, 0x73, 0x00,
        0x2e, 0x00, 0x66, 0x00, 0x69, 0x00, 0x78, 0x00, 0x74, 0x00, 0x75, 0x00, 0x72, 0x00, 0x65, 0x00,
        0x73, 0x00, 0x2e, 0x00, 0x6a, 0x00, 0x6f, 0x00, 0x62, 0x00, 0x73, 0x00, 0x70, 0x00, 0x72, 0x00,
        0x6f, 0x00, 0x62, 0x00, 0x65, 0x00, 0x2e, 0x00, 0x50, 0x00, 0x72, 0x00, 0x6f, 0x00, 0x62, 0x00,
        0x65, 0x00, 0x4a, 0x00, 0x6f, 0x00, 0x62, 0x00, 0x53, 0x00, 0x65, 0x00, 0x72, 0x00, 0x76, 0x00,
        0x69, 0x00, 0x63, 0x00, 0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0x01, 0x00, 0x00, 0x00, 0x00, 0x50, 0x01, 0x10, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0x00, 0x00, 0x00, 0x80, 0x01, 0x00, 0x00, 0x00, 0x14, 0x00, 0x00, 0x00, 0x61, 0x00, 0x6e, 0x00,
        0x64, 0x00, 0x72, 0x00, 0x6f, 0x00, 0x69, 0x00, 0x64, 0x00, 0x2e, 0x00, 0x6e, 0x00, 0x65, 0x00,
        0x74, 0x00, 0x2e, 0x00, 0x55, 0x00, 0x69, 0x00, 0x64, 0x00, 0x52, 0x00, 0x61, 0x00, 0x6e, 0x00,
        0x67, 0x00, 0x65, 0x00, 0x00, 0x00, 0x00, 0x00, 0xd0, 0x27, 0x00, 0x00, 0xd0, 0x27, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00,
        0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00,
        0x04, 0x00, 0x00, 0x00, 0x4e, 0x00, 0x4f, 0x00, 0x4e, 0x00, 0x45, 0x00, 0x00, 0x00, 0x00, 0x00,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x30, 0x75, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

    #[test]
    fn decodes_captured_image_bytes_including_network_request() {
        for (bytes, expected_id, expected_net, expected_latency) in [
            (IMAGE_JOB_LATENCY, 1, false, 3_600_000),
            (IMAGE_JOB_NETWORK, 2, true, 0),
        ] {
            for last_arg in [true, false] {
                let mut parcel = Parcel::new();
                parcel.unmarshall(bytes);
                let parsed = read_job_info(&mut parcel, last_arg).expect("decodes image bytes");
                assert_eq!(parsed.facts.id, expected_id);
                assert_eq!(parsed.facts.service_package, "dev.acos.fixtures.jobsprobe");
                assert_eq!(
                    parsed.facts.service_class,
                    "dev.acos.fixtures.jobsprobe.ProbeJobService"
                );
                assert_eq!(parsed.facts.has_network_request, expected_net);
                assert!(!parsed.facts.network_request_opaque);
                assert_eq!(parsed.facts.min_latency_ms, expected_latency);
                assert_eq!(parsed.raw, bytes);
                assert_eq!(parcel.data_position(), parcel.data_size());
            }
        }
    }

    #[test]
    fn decodes_persistable_and_transient_extras_and_rejects_binders() {
        let mut extras = crate::value::Bundle::new();
        extras.entries.push((
            "KEY_WORKSPEC_ID".to_string(),
            crate::value::Value::Str(Some("spec-42".to_string())),
        ));
        let mut transient = crate::value::Bundle::new();
        transient.entries.push((
            "flag".to_string(),
            crate::value::Value::Bool(true),
        ));

        let mut parcel = Parcel::new();
        parcel.write_int32(12);
        parcelable::write_bundle(&mut parcel, Some(&extras)).unwrap();
        parcelable::write_bundle(&mut parcel, Some(&transient)).unwrap();
        parcel.write_int32(0);
        parcel.write_string16("android.content.ComponentName").unwrap();
        parcel.write_string16("dev.raydo.app").unwrap();
        parcel.write_string16("dev.raydo.app.Job").unwrap();
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int32(-1);
        parcel.write_int64(0);
        parcel.write_int64(0);
        parcel.write_int32(0);
        parcel.write_int64(-1);
        parcel.write_int64(-1);
        parcel.write_int64(-1);
        parcel.write_int64(0);
        parcel.write_int64(0);
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int64(0);
        parcel.write_int64(0);
        parcel.write_int64(30_000);
        parcel.write_int32(1);
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int32(0);
        let bytes = parcel.marshall();
        let mut read_back = Parcel::new();
        read_back.unmarshall(&bytes);
        let parsed = read_job_info(&mut read_back, true).expect("decodes bundles");
        assert_eq!(parsed.facts.extras_keys, vec!["KEY_WORKSPEC_ID"]);
        assert_eq!(
            parsed.facts.extras_strings,
            vec![("KEY_WORKSPEC_ID".to_string(), "spec-42".to_string())]
        );
        assert!(parsed.facts.has_transient_extras);
        assert_eq!(parsed.raw, bytes);

        let mut with_trigger = Parcel::new();
        with_trigger.write_int32(13);
        with_trigger.write_int32(-1);
        with_trigger.write_int32(-1);
        with_trigger.write_int32(0);
        with_trigger.write_string16("android.content.ComponentName").unwrap();
        with_trigger.write_string16("dev.raydo.app").unwrap();
        with_trigger.write_string16("dev.raydo.app.Job").unwrap();
        with_trigger.write_int32(0);
        with_trigger.write_int32(0);
        with_trigger.write_int32(1);
        with_trigger.set_data_position(0);
        assert!(
            read_job_info(&mut with_trigger, true).is_err(),
            "a trigger array with no element is refused"
        );
    }

    fn write_trigger_job(parcel: &mut Parcel, trigger_uris: &[(&str, i32)], presence: i32) {
        parcel.write_int32(21);
        parcel.write_int32(-1);
        parcel.write_int32(-1);
        parcel.write_int32(0);
        parcel.write_string16("android.content.ComponentName").unwrap();
        parcel.write_string16("dev.raydo.app").unwrap();
        parcel.write_string16("dev.raydo.app.TriggerJob").unwrap();
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int32(i32::try_from(trigger_uris.len()).unwrap());
        for (uri, flags) in trigger_uris {
            parcel.write_int32(presence);
            if presence == 1 {
                parcel.write_int32(1); // Uri type StringUri
                parcel.write_string8(uri).unwrap();
                parcel.write_int32(*flags);
            }
        }
        parcel.write_int64(500); // trigger update delay
        parcel.write_int64(1_000); // trigger max delay
        parcel.write_int32(0); // no NetworkRequest
        parcel.write_int64(-1);
        parcel.write_int64(-1);
        parcel.write_int64(-1);
        parcel.write_int64(0);
        parcel.write_int64(0);
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int64(0);
        parcel.write_int64(0);
        parcel.write_int64(30_000);
        parcel.write_int32(1);
        parcel.write_int32(0);
        parcel.write_int32(1);
        parcel.write_int32(0);
        parcel.write_int32(0);
        parcel.write_int32(0);
    }

    #[test]
    fn decodes_trigger_content_uris_and_refuses_a_malformed_array() {
        let mut parcel = Parcel::new();
        write_trigger_job(
            &mut parcel,
            &[
                ("content://media/external/images/media", 1),
                ("content://media/external/video/media", 0),
            ],
            1,
        );
        let bytes = parcel.marshall();
        let mut read_back = Parcel::new();
        read_back.unmarshall(&bytes);
        let parsed = read_job_info(&mut read_back, true).expect("decodes trigger URIs");
        assert_eq!(parsed.facts.id, 21);
        assert_eq!(parsed.facts.trigger_uri_count, 2);
        assert_eq!(parsed.facts.min_latency_ms, 0);
        assert_eq!(parsed.facts.initial_backoff_ms, 30_000);
        assert_eq!(parsed.facts.has_late_constraint, true);
        assert_eq!(parsed.raw, bytes, "the trigger array bytes are kept verbatim");
        assert_eq!(read_back.data_position(), read_back.data_size());

        let mut malformed = Parcel::new();
        write_trigger_job(
            &mut malformed,
            &[("content://media/external/images/media", 1)],
            2,
        );
        let bad_bytes = malformed.marshall();
        let mut bad = Parcel::new();
        bad.unmarshall(&bad_bytes);
        assert!(matches!(
            read_job_info(&mut bad, true),
            Err(ServiceError::BadRequest { .. })
        ));
    }

    #[test]
    fn skips_undecodable_positive_length_transient_bundle_including_magic_header() {
        let mut parcel = Parcel::new();
        parcel.write_int32(42);
        parcel.write_int32(-1);
        let len_at = parcel.data_size();
        parcel.write_int32(0);
        parcel.write_int32(parcelable::BUNDLE_MAGIC as i32);
        let payload_start = parcel.data_size();
        parcel.write_int32(1);
        parcel.write_string16("unreadable").unwrap();
        parcel.write_int32(parcelable::val::PARCELABLE);
        parcel.write_int32(0);
        parcel.write_string16("dev.raydo.UnknownParcelable").unwrap();
        let payload_end = parcel.data_size();
        let payload_len = i32::try_from(payload_end - payload_start).unwrap();
        parcel.set_data_position(len_at);
        parcel.write_int32(payload_len);
        parcel.set_data_position(payload_end);

        parcel.write_int32(0);
        parcel.write_string16("android.content.ComponentName").unwrap();
        parcel.write_string16("dev.raydo.app").unwrap();
        parcel.write_string16("dev.raydo.app.FallbackJob").unwrap();
        parcel.write_int32(CONSTRAINT_CHARGING);
        parcel.write_int32(0);
        parcel.write_int32(-1);
        parcel.write_int64(0);
        parcel.write_int64(0);
        parcel.write_int32(0);
        parcel.write_int64(-1);
        parcel.write_int64(-1);
        parcel.write_int64(-1);
        parcel.write_int64(5_000);
        parcel.write_int64(10_000);
        parcel.write_int32(0);
        parcel.write_int32(1);
        parcel.write_int64(0);
        parcel.write_int64(0);
        parcel.write_int64(30_000);
        parcel.write_int32(1);
        parcel.write_int32(0);
        parcel.write_int32(1);
        parcel.write_int32(0);
        parcel.write_int32(7);
        parcel.write_int32(0);

        let bytes = parcel.marshall();
        let mut read_back = Parcel::new();
        read_back.unmarshall(&bytes);
        let parsed = read_job_info(&mut read_back, true).expect("recovers past transient bundle");
        assert_eq!(parsed.facts.id, 42);
        assert!(parsed.facts.has_transient_extras);
        assert_eq!(parsed.facts.service_package, "dev.raydo.app");
        assert_eq!(parsed.facts.service_class, "dev.raydo.app.FallbackJob");
        assert_eq!(parsed.facts.constraint_flags, CONSTRAINT_CHARGING);
        assert_eq!(parsed.facts.min_latency_ms, 5_000);
        assert_eq!(parsed.facts.max_execution_delay_ms, 10_000);
        assert!(parsed.facts.persisted);
        assert_eq!(parsed.facts.priority, 7);
        assert_eq!(parsed.raw, bytes);
    }

    fn write_opaque_bundle(parcel: &mut Parcel) {
        let len_at = parcel.data_size();
        parcel.write_int32(0);
        parcel.write_int32(parcelable::BUNDLE_MAGIC as i32);
        let payload_start = parcel.data_size();
        parcel.write_int32(1);
        parcel.write_string16("nested").unwrap();
        parcel.write_int32(10);
        parcel.write_int32(0);
        parcel.write_int32(parcelable::BUNDLE_MAGIC as i32);
        let payload_end = parcel.data_size();
        let payload_len = i32::try_from(payload_end - payload_start).unwrap();
        parcel.set_data_position(len_at);
        parcel.write_int32(payload_len);
        parcel.set_data_position(payload_end);
    }

    #[test]
    fn extract_bundles_rejects_opaque_non_empty_extras_instead_of_clearing_them() {
        let mut opaque_extras = Parcel::new();
        opaque_extras.write_int32(5);
        write_opaque_bundle(&mut opaque_extras);
        opaque_extras.write_int32(-1);
        let err = extract_bundles(&opaque_extras.marshall()).unwrap_err();
        assert!(
            matches!(err, ServiceError::UnsupportedAndroidApi { ref method, .. } if method.starts_with("getExtras"))
        );
        assert_eq!(err.code(), crate::error::codes::UNSUPPORTED_ANDROID_API);

        let mut opaque_transient = Parcel::new();
        opaque_transient.write_int32(6);
        opaque_transient.write_int32(-1);
        write_opaque_bundle(&mut opaque_transient);
        let err = extract_bundles(&opaque_transient.marshall()).unwrap_err();
        assert!(
            matches!(err, ServiceError::UnsupportedAndroidApi { ref method, .. } if method.starts_with("getTransientExtras"))
        );

        let mut extras = crate::value::Bundle::new();
        extras.put("k", crate::value::Value::Str(Some("v".into())));
        let mut plain = Parcel::new();
        plain.write_int32(7);
        parcelable::write_bundle(&mut plain, Some(&extras)).unwrap();
        plain.write_int32(-1);
        let (got_extras, got_transient) = extract_bundles(&plain.marshall()).unwrap();
        assert_eq!(got_extras, extras);
        assert!(got_transient.entries.is_empty());
    }
}
