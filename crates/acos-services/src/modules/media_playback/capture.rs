use super::*;

const RULE_EXCLUSION_MASK: i32 = 0x8000;
const RULE_MATCH_USAGE: i32 = 1;
const RULE_MATCH_CAPTURE_PRESET: i32 = 2;
const RULE_MATCH_UID: i32 = 4;
const RULE_MATCH_USERID: i32 = 8;
const RULE_MATCH_SESSION: i32 = 16;
const ROUTE_FLAG_RENDER: i32 = 1;
const ROUTE_FLAG_LOOP_BACK: i32 = 2;
const MIX_TYPE_PLAYERS: i32 = 0;
const DEVICE_OUT_REMOTE_SUBMIX: i32 = 0x8000;
const DEVICE_IN_REMOTE_SUBMIX: i32 = 0x8000_0100u32 as i32;
const USAGE_VOICE_COMMUNICATION: i32 = 2;
const USAGE_VOICE_COMMUNICATION_SIGNALLING: i32 = 3;
const CAPTURE_PRESET_VOICE_COMMUNICATION: i32 = 7;
const FLAG_NO_MEDIA_PROJECTION: i32 = 0x400;
const FLAG_NO_SYSTEM_CAPTURE: i32 = 0x1000;
const FLAG_CALL_REDIRECTION: i32 = 0x1_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MixFormat {
    pub(super) property_mask: i32,
    pub(super) encoding: i32,
    pub(super) sample_rate: i32,
    pub(super) channel_mask: i32,
    pub(super) channel_index_mask: i32,
}

impl MixFormat {
    pub(super) fn channel_count(&self) -> usize {
        let mask_count = (self.channel_mask as u32).count_ones();
        let index_count = (self.channel_index_mask as u32).count_ones();
        if mask_count == 0 {
            index_count as usize
        } else if index_count != 0 && mask_count != index_count {
            0
        } else {
            mask_count as usize
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CriterionAttr {
    pub(super) usage: i32,
    pub(super) content_type: i32,
    pub(super) source: i32,
    pub(super) flags: i32,
    pub(super) tags: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Criterion {
    pub(super) rule: i32,
    pub(super) int_prop: i32,
    pub(super) attr: Option<CriterionAttr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MixRule {
    pub(super) allow_privileged: bool,
    pub(super) voice_allowed: bool,
    pub(super) target: i32,
    pub(super) criteria: Vec<Criterion>,
}

#[derive(Debug, Clone)]
pub(super) struct Mix {
    pub(super) route_flags: i32,
    pub(super) callback_flags: i32,
    pub(super) device_type: i32,
    pub(super) device_address: String,
    pub(super) registration: String,
    pub(super) format: MixFormat,
    pub(super) rule: MixRule,
    pub(super) token: Option<BinderId>,
}

#[derive(Debug, Clone)]
pub(super) struct Policy {
    pub(super) registration_id: String,
    pub(super) callback: BinderId,
    pub(super) projection: Option<BinderId>,
    pub(super) owner_pid: i32,
    pub(super) uid: u32,
    pub(super) mix_counter: u32,
    pub(super) mixes: Vec<Mix>,
    pub(super) has_focus_listener: bool,
    pub(super) is_focus_policy: bool,
    pub(super) is_test_focus_policy: bool,
    pub(super) is_volume_controller: bool,
}

pub(super) fn capture_policy_flags(policy: i32) -> i32 {
    match policy {
        crate::misc::ALLOW_CAPTURE_BY_SYSTEM => FLAG_NO_MEDIA_PROJECTION,
        crate::misc::ALLOW_CAPTURE_BY_NONE => FLAG_NO_MEDIA_PROJECTION | FLAG_NO_SYSTEM_CAPTURE,
        _ => 0,
    }
}

pub(super) fn extract_capture_address(tags: &str) -> Option<String> {
    let bytes = tags.as_bytes();
    let mut i = 0;
    while i + 5 <= bytes.len() {
        if &bytes[i..i + 5] == b"addr=" {
            let start = i + 5;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b';' {
                end += 1;
            }
            if end > start {
                return Some(tags[start..end].to_string());
            }
            i = end;
        } else {
            i += 1;
        }
    }
    None
}

fn attr_tags(values: &[Value]) -> String {
    let parcel_flags = values.get(4).and_then(Value::as_int).unwrap_or(0);
    let Some(value) = values.get(5) else {
        return String::new();
    };
    if parcel_flags & 1 != 0 {
        return value.as_str().unwrap_or("").to_string();
    }
    match value {
        Value::StringArray(Some(items)) | Value::StringList(Some(items)) => items
            .iter()
            .map(|s| s.as_deref().unwrap_or(""))
            .collect::<Vec<_>>()
            .join(";"),
        _ => String::new(),
    }
}

fn parse_criterion_attr(value: &Parcelable) -> std::result::Result<CriterionAttr, String> {
    let Parcelable::Ordered { class, values } = value else {
        return Err("AudioAttributes payload is not an ordered parcelable".into());
    };
    if class != crate::parcelable::AUDIO_ATTRIBUTES_CLASS || values.len() < 7 {
        return Err(format!(
            "expected {} with 7 fields, got {class} with {}",
            crate::parcelable::AUDIO_ATTRIBUTES_CLASS,
            values.len()
        ));
    }
    let int = |idx: usize| {
        values[idx]
            .as_int()
            .ok_or_else(|| "AudioAttributes field is not an int".to_string())
    };
    Ok(CriterionAttr {
        usage: int(0)?,
        content_type: int(1)?,
        source: int(2)?,
        flags: int(3)?,
        tags: attr_tags(&values[4..]),
    })
}

fn parse_criterion(value: &Parcelable) -> std::result::Result<Criterion, String> {
    let Parcelable::Ordered { class, values } = value else {
        return Err("AudioMixMatchCriterion payload is not an ordered parcelable".into());
    };
    if class != crate::parcelable::AUDIO_MIX_MATCH_CRITERION_CLASS || values.len() != 2 {
        return Err(format!(
            "expected {} with 2 fields, got {class} with {}",
            crate::parcelable::AUDIO_MIX_MATCH_CRITERION_CLASS,
            values.len()
        ));
    }
    let rule = values[0]
        .as_int()
        .ok_or_else(|| "criterion rule is not an int".to_string())?;
    let base = rule & !RULE_EXCLUSION_MASK;
    match base {
        RULE_MATCH_USAGE | RULE_MATCH_CAPTURE_PRESET => {
            let attr = values[1]
                .as_parcelable()
                .ok_or_else(|| "criterion AudioAttributes is missing".to_string())?;
            Ok(Criterion {
                rule,
                int_prop: 0,
                attr: Some(parse_criterion_attr(attr)?),
            })
        }
        RULE_MATCH_UID | RULE_MATCH_USERID | RULE_MATCH_SESSION => Ok(Criterion {
            rule,
            int_prop: values[1]
                .as_int()
                .ok_or_else(|| "criterion int property is not an int".to_string())?,
            attr: None,
        }),
        _ => Err(format!("unknown mix criterion rule 0x{rule:x}")),
    }
}

fn parse_rule(value: &Parcelable) -> std::result::Result<MixRule, String> {
    let Parcelable::Ordered { class, values } = value else {
        return Err("AudioMixingRule payload is not an ordered parcelable".into());
    };
    if class != crate::parcelable::AUDIO_MIXING_RULE_CLASS || values.len() < 4 {
        return Err(format!(
            "expected {} with at least 4 fields, got {class} with {}",
            crate::parcelable::AUDIO_MIXING_RULE_CLASS,
            values.len()
        ));
    }
    let allow_privileged = values[0]
        .as_bool()
        .ok_or_else(|| "rule allowPrivileged is not a bool".to_string())?;
    let voice_allowed = values[1]
        .as_bool()
        .ok_or_else(|| "rule voice allowed is not a bool".to_string())?;
    let target = values[2]
        .as_int()
        .ok_or_else(|| "rule target is not an int".to_string())?;
    if target != MIX_TYPE_PLAYERS && target != 1 {
        return Err(format!("invalid mix target {target}"));
    }
    let count = values[3]
        .as_int()
        .ok_or_else(|| "rule criteria count is not an int".to_string())?;
    if count < 0 || values.len() != 4 + count as usize {
        return Err(format!(
            "AudioMixingRule count {count} does not match {} criteria",
            values.len().saturating_sub(4)
        ));
    }
    let mut criteria = Vec::with_capacity(count as usize);
    for item in &values[4..] {
        let criterion = item
            .as_parcelable()
            .ok_or_else(|| "criterion is not a parcelable".to_string())?;
        criteria.push(parse_criterion(criterion)?);
    }
    Ok(MixRule {
        allow_privileged,
        voice_allowed,
        target,
        criteria,
    })
}

fn parse_format(value: &Parcelable) -> std::result::Result<MixFormat, String> {
    let Parcelable::Ordered { class, values } = value else {
        return Err("AudioFormat payload is not an ordered parcelable".into());
    };
    if class != crate::parcelable::AUDIO_FORMAT_CLASS || values.len() != 5 {
        return Err(format!(
            "expected {} with 5 fields, got {class} with {}",
            crate::parcelable::AUDIO_FORMAT_CLASS,
            values.len()
        ));
    }
    let int = |idx: usize| {
        values[idx]
            .as_int()
            .ok_or_else(|| "AudioFormat field is not an int".to_string())
    };
    Ok(MixFormat {
        property_mask: int(0)?,
        encoding: int(1)?,
        sample_rate: int(2)?,
        channel_mask: int(3)?,
        channel_index_mask: int(4)?,
    })
}

fn parse_mix(value: &Parcelable) -> std::result::Result<Mix, String> {
    let Parcelable::Ordered { class, values } = value else {
        return Err("AudioMix payload is not an ordered parcelable".into());
    };
    if class != crate::parcelable::AUDIO_MIX_CLASS || values.len() != 7 {
        return Err(format!(
            "expected {} with 7 fields, got {class} with {}",
            crate::parcelable::AUDIO_MIX_CLASS,
            values.len()
        ));
    }
    let int = |idx: usize| {
        values[idx]
            .as_int()
            .ok_or_else(|| "AudioMix field is not an int".to_string())
    };
    let route_flags = int(0)?;
    let callback_flags = int(1)?;
    let mut device_type = int(2)?;
    let mut device_address = values[3].as_str().unwrap_or("").to_string();
    let format_value = values[4]
        .as_parcelable()
        .ok_or_else(|| "AudioMix format is not a parcelable".to_string())?;
    let rule_value = values[5]
        .as_parcelable()
        .ok_or_else(|| "AudioMix rule is not a parcelable".to_string())?;
    let format = parse_format(format_value)?;
    let rule = parse_rule(rule_value)?;
    let token = values[6].as_binder().filter(|id| !id.is_null());
    if route_flags & ROUTE_FLAG_LOOP_BACK != 0 {
        if device_type == 0 {
            device_type = if rule.target == MIX_TYPE_PLAYERS {
                DEVICE_OUT_REMOTE_SUBMIX
            } else {
                DEVICE_IN_REMOTE_SUBMIX
            };
        } else if device_type != DEVICE_OUT_REMOTE_SUBMIX
            && device_type != DEVICE_IN_REMOTE_SUBMIX
        {
            return Err(format!("device {device_type} is not supported for loopback mix"));
        }
    }
    Ok(Mix {
        route_flags,
        callback_flags,
        device_type,
        registration: device_address.clone(),
        device_address,
        format,
        rule,
        token,
    })
}

pub(super) fn parse_policy_config(
    value: Option<&Parcelable>,
) -> std::result::Result<Vec<Mix>, String> {
    let Some(value) = value else {
        return Err("AudioPolicyConfig is null".into());
    };
    let Parcelable::Ordered { class, values } = value else {
        return Err("AudioPolicyConfig is not an ordered parcelable".into());
    };
    if class != crate::parcelable::AUDIO_POLICY_CONFIG_CLASS || values.is_empty() {
        return Err(format!(
            "expected {}, got {class}",
            crate::parcelable::AUDIO_POLICY_CONFIG_CLASS
        ));
    }
    let count = values[0]
        .as_int()
        .ok_or_else(|| "AudioPolicyConfig mix count is not an int".to_string())?;
    if count < 0 || values.len() != 1 + count as usize {
        return Err(format!(
            "AudioPolicyConfig count {count} does not match {} mixes",
            values.len().saturating_sub(1)
        ));
    }
    let mut mixes = Vec::with_capacity(count as usize);
    for item in &values[1..] {
        let mix = item
            .as_parcelable()
            .ok_or_else(|| "AudioPolicyConfig mix is not a parcelable".to_string())?;
        mixes.push(parse_mix(mix)?);
    }
    Ok(mixes)
}

fn criteria_consistent(criteria: &[Criterion]) -> bool {
    for criterion in criteria {
        if criterion.rule & RULE_EXCLUSION_MASK == 0 {
            continue;
        }
        let opposite = criterion.rule & !RULE_EXCLUSION_MASK;
        if criteria.iter().any(|other| other.rule == opposite) {
            return false;
        }
    }
    true
}

fn set_mix_registration(mix: &mut Mix, registration_id: &str, counter: &mut u32) {
    if mix.route_flags & ROUTE_FLAG_LOOP_BACK != 0 {
        let type_id = if mix.rule.target == MIX_TYPE_PLAYERS { "p" } else { "r" };
        let registration = format!("{registration_id}mix{type_id}:{}", *counter);
        *counter = counter.wrapping_add(1);
        mix.device_type = if mix.rule.target == MIX_TYPE_PLAYERS {
            DEVICE_OUT_REMOTE_SUBMIX
        } else {
            DEVICE_IN_REMOTE_SUBMIX
        };
        mix.device_address = registration.clone();
        mix.registration = registration;
    } else if mix.route_flags & ROUTE_FLAG_RENDER != 0 {
        mix.registration = mix.device_address.clone();
    } else {
        mix.device_address.clear();
        mix.registration.clear();
    }
}

pub(super) fn prepare_register_mixes(
    policies: &[Policy],
    registration_id: &str,
    counter: &mut u32,
    mixes: &mut [Mix],
) -> std::result::Result<(), String> {
    for mix in mixes.iter_mut() {
        set_mix_registration(mix, registration_id, counter);
    }
    for (index, mix) in mixes.iter().enumerate() {
        if mix.route_flags == (ROUTE_FLAG_RENDER | ROUTE_FLAG_LOOP_BACK)
            && mix.rule.target != MIX_TYPE_PLAYERS
        {
            return Err("only capture of playback is allowed in LOOP_BACK & RENDER mode".into());
        }
        if mix.route_flags & ROUTE_FLAG_LOOP_BACK != 0 {
            let duplicate = policies.iter().flat_map(|p| p.mixes.iter()).any(|other| {
                other.device_type == mix.device_type && other.device_address == mix.device_address
            }) || mixes[..index].iter().any(|other| {
                other.device_type == mix.device_type && other.device_address == mix.device_address
            });
            if duplicate {
                return Err("mix already registered for device".into());
            }
        }
        if let Some(token) = mix.token {
            let duplicate = policies
                .iter()
                .flat_map(|p| p.mixes.iter())
                .any(|other| other.token == Some(token))
                || mixes[..index].iter().any(|other| other.token == Some(token));
            if duplicate {
                return Err("same mix already registered".into());
            }
        }
        if !criteria_consistent(&mix.rule.criteria) {
            return Err("mix contains inconsistent criteria".into());
        }
    }
    Ok(())
}

fn contains_match_usage(rule: &MixRule, usage: i32) -> bool {
    rule.criteria.iter().any(|criterion| {
        criterion.rule == RULE_MATCH_USAGE
            && criterion
                .attr
                .as_ref()
                .is_some_and(|attr| attr.usage == usage)
    })
}

fn mix_is_for_call_redirection(rule: &MixRule) -> bool {
    rule.criteria.iter().any(|criterion| {
        let Some(attr) = criterion.attr.as_ref() else {
            return false;
        };
        if attr.flags & FLAG_CALL_REDIRECTION == 0 {
            return false;
        }
        (criterion.rule == RULE_MATCH_USAGE
            && matches!(
                attr.usage,
                USAGE_VOICE_COMMUNICATION | USAGE_VOICE_COMMUNICATION_SIGNALLING
            ))
            || (criterion.rule == RULE_MATCH_CAPTURE_PRESET
                && attr.source == CAPTURE_PRESET_VOICE_COMMUNICATION)
    })
}

fn privileged_format_ok(format: &MixFormat) -> bool {
    if !(1..=16_000).contains(&format.sample_rate) {
        return false;
    }
    if format.channel_count() != 1 {
        return false;
    }
    let bytes_per_sample = match format.encoding {
        2 => 2,
        3 => 1,
        4 | 21 | 22 => 4,
        _ => return false,
    };
    bytes_per_sample <= 2
}

fn policy_register_allowed(
    st: &MediaPlaybackState,
    uid: u32,
    mixes: &mut [Mix],
    has_focus_access: bool,
    is_volume_controller: bool,
    projection: Option<BinderId>,
) -> bool {
    let mut require_valid_projection = false;
    let mut require_capture_audio_or_media_output = false;
    let mut require_modify_routing = has_focus_access || is_volume_controller || mixes.is_empty();
    let mut require_call_audio_interception = false;
    let mut voice_mixes = Vec::new();
    for (index, mix) in mixes.iter().enumerate() {
        if mix.rule.allow_privileged {
            if !privileged_format_ok(&mix.format) {
                return false;
            }
            require_capture_audio_or_media_output = true;
        }
        let loopback_render =
            mix.route_flags == (ROUTE_FLAG_RENDER | ROUTE_FLAG_LOOP_BACK);
        if loopback_render && contains_match_usage(&mix.rule, USAGE_VOICE_COMMUNICATION) {
            voice_mixes.push(index);
        }
        if loopback_render && projection.is_some() {
            require_valid_projection = true;
        } else if mix_is_for_call_redirection(&mix.rule) {
            require_call_audio_interception = true;
        } else if contains_match_usage(&mix.rule, USAGE_VOICE_COMMUNICATION) {
            require_modify_routing = true;
        }
    }
    if require_capture_audio_or_media_output
        && !st.has_permission(uid, "android.permission.CAPTURE_MEDIA_OUTPUT")
        && !st.has_permission(uid, "android.permission.CAPTURE_AUDIO_OUTPUT")
    {
        return false;
    }
    if !voice_mixes.is_empty() {
        if !st.has_permission(uid, "android.permission.CAPTURE_VOICE_COMMUNICATION_OUTPUT") {
            return false;
        }
        for index in voice_mixes {
            mixes[index].rule.voice_allowed = true;
        }
    }
    if require_valid_projection {
        let can_project = projection.is_some_and(|id| {
            st.projection
                .as_ref()
                .is_some_and(|state| state.can_project_audio(id))
        });
        if !can_project {
            return false;
        }
    }
    if require_modify_routing
        && !st.has_permission(uid, "android.permission.MODIFY_AUDIO_ROUTING")
    {
        return false;
    }
    if require_call_audio_interception
        && !st.has_permission(uid, "android.permission.CALL_AUDIO_INTERCEPTION")
    {
        return false;
    }
    true
}

fn hash_i32(hash: &mut u32, value: i32) {
    *hash ^= value as u32;
    *hash = hash.wrapping_mul(16_777_619);
}

fn config_hash(mixes: &[Mix]) -> i32 {
    let mut hash = 2_166_136_261u32;
    hash_i32(&mut hash, mixes.len() as i32);
    for mix in mixes {
        hash_i32(&mut hash, mix.route_flags);
        hash_i32(&mut hash, mix.rule.target);
        hash_i32(&mut hash, i32::from(mix.rule.allow_privileged));
        hash_i32(&mut hash, i32::from(mix.rule.voice_allowed));
        hash_i32(&mut hash, mix.format.property_mask);
        hash_i32(&mut hash, mix.format.encoding);
        hash_i32(&mut hash, mix.format.sample_rate);
        hash_i32(&mut hash, mix.format.channel_mask);
        hash_i32(&mut hash, mix.format.channel_index_mask);
        hash_i32(&mut hash, mix.rule.criteria.len() as i32);
        for criterion in &mix.rule.criteria {
            hash_i32(&mut hash, criterion.rule);
            hash_i32(&mut hash, criterion.int_prop);
            if let Some(attr) = &criterion.attr {
                hash_i32(&mut hash, attr.usage);
                hash_i32(&mut hash, attr.content_type);
                hash_i32(&mut hash, attr.source);
                hash_i32(&mut hash, attr.flags);
                for byte in attr.tags.bytes() {
                    hash_i32(&mut hash, i32::from(byte));
                }
            }
        }
    }
    hash as i32
}

fn policy_refs(policy: &Policy) -> Vec<BinderId> {
    let mut refs = vec![policy.callback];
    if let Some(projection) = policy.projection {
        if !projection.is_null() {
            refs.push(projection);
        }
    }
    for mix in &policy.mixes {
        if let Some(token) = mix.token {
            if !token.is_null() {
                refs.push(token);
            }
        }
    }
    refs
}

pub(super) fn refs_in_use(
    policies: &[Policy],
    focus_stack: &[super::FocusClient],
    submix_full_volume: &[(BinderId, i32)],
    id: BinderId,
) -> bool {
    if id.is_null() {
        return false;
    }
    focus_stack
        .iter()
        .any(|client| client.dispatcher == Some(id) || client.token == Some(id))
        || submix_full_volume.iter().any(|(callback, _)| *callback == id)
        || policies.iter().any(|policy| {
            policy.callback == id
                || policy.projection == Some(id)
                || policy.mixes.iter().any(|mix| mix.token == Some(id))
        })
}

fn release_policy_refs(st: &mut MediaPlaybackState, policy: &Policy) {
    for id in policy_refs(policy) {
        if !refs_in_use(&st.policies, &st.focus_stack, &st.submix_full_volume, id) {
            st.refs.release(id);
        }
    }
}

pub(super) fn register_audio_policy(
    st: &mut MediaPlaybackState,
    uid: u32,
    pid: i32,
    config: Option<&Parcelable>,
    callback: Option<BinderId>,
    has_focus_listener: bool,
    is_focus_policy: bool,
    is_test_focus_policy: bool,
    is_volume_controller: bool,
    projection: Option<BinderId>,
) -> Option<String> {
    let callback = callback.filter(|id| !id.is_null())?;
    let projection = projection.filter(|id| !id.is_null());
    let mut mixes = parse_policy_config(config).ok()?;
    if !policy_register_allowed(
        st,
        uid,
        &mut mixes,
        has_focus_listener || is_focus_policy || is_test_focus_policy,
        is_volume_controller,
        projection,
    ) {
        st.push_event("policy_rejected", json!({ "uid": uid, "reason": "permission" }));
        return None;
    }
    if st.policies.iter().any(|policy| policy.callback == callback) {
        st.push_event("policy_rejected", json!({ "uid": uid, "reason": "duplicate_callback" }));
        return None;
    }
    let registration_id = format!("{}:ap:{}", config_hash(&mixes), st.next_policy_id);
    st.next_policy_id = st.next_policy_id.wrapping_add(1);
    let mut counter = 0u32;
    if let Err(detail) = prepare_register_mixes(&st.policies, &registration_id, &mut counter, &mut mixes) {
        st.push_event(
            "policy_rejected",
            json!({ "uid": uid, "reason": "mixes", "detail": detail }),
        );
        return None;
    }
    let policy = Policy {
        registration_id: registration_id.clone(),
        callback,
        projection,
        owner_pid: pid,
        uid,
        mix_counter: counter,
        mixes,
        has_focus_listener,
        is_focus_policy,
        is_test_focus_policy,
        is_volume_controller,
    };
    for id in policy_refs(&policy) {
        st.refs.hold(id);
    }
    let mix_count = policy.mixes.len();
    st.policies.push(policy);
    st.push_event(
        "policy_register",
        json!({
            "registration_id": registration_id,
            "uid": uid,
            "mix_count": mix_count,
            "has_focus_listener": has_focus_listener,
            "is_focus_policy": is_focus_policy,
            "is_volume_controller": is_volume_controller,
        }),
    );
    Some(registration_id)
}

pub(super) fn unregister_audio_policy(st: &mut MediaPlaybackState, callback: Option<BinderId>) {
    let Some(callback) = callback.filter(|id| !id.is_null()) else {
        return;
    };
    let Some(index) = st
        .policies
        .iter()
        .position(|policy| policy.callback == callback)
    else {
        return;
    };
    let policy = st.policies.remove(index);
    release_policy_refs(st, &policy);
    st.push_event(
        "policy_unregister",
        json!({ "registration_id": policy.registration_id }),
    );
}

fn mixes_equal(left: &Mix, right: &Mix) -> bool {
    left.route_flags == right.route_flags
        && left.rule == right.rule
        && left.format == right.format
        && left.token == right.token
}

pub(super) fn add_mix_for_policy(
    st: &mut MediaPlaybackState,
    uid: u32,
    config: Option<&Parcelable>,
    callback: Option<BinderId>,
) -> i32 {
    if !st.has_permission(uid, "android.permission.MODIFY_AUDIO_ROUTING") {
        return -1;
    }
    let Some(callback) = callback.filter(|id| !id.is_null()) else {
        return -1;
    };
    let Some(index) = st
        .policies
        .iter()
        .position(|policy| policy.callback == callback)
    else {
        return -1;
    };
    let Ok(mut mixes) = parse_policy_config(config) else {
        return -1;
    };
    let registration_id = st.policies[index].registration_id.clone();
    let mut counter = st.policies[index].mix_counter;
    if prepare_register_mixes(&st.policies, &registration_id, &mut counter, &mut mixes).is_err() {
        return -1;
    }
    let tokens: Vec<BinderId> = mixes
        .iter()
        .filter_map(|mix| mix.token)
        .filter(|id| !id.is_null())
        .collect();
    st.policies[index].mix_counter = counter;
    st.policies[index].mixes.extend(mixes);
    for token in tokens {
        st.refs.hold(token);
    }
    st.push_event(
        "policy_add_mix",
        json!({ "registration_id": registration_id, "result": 0 }),
    );
    0
}

pub(super) fn remove_mix_for_policy(
    st: &mut MediaPlaybackState,
    uid: u32,
    config: Option<&Parcelable>,
    callback: Option<BinderId>,
) -> i32 {
    if !st.has_permission(uid, "android.permission.MODIFY_AUDIO_ROUTING") {
        return -1;
    }
    let Some(callback) = callback.filter(|id| !id.is_null()) else {
        return -1;
    };
    let Some(index) = st
        .policies
        .iter()
        .position(|policy| policy.callback == callback)
    else {
        return -1;
    };
    let Ok(mixes) = parse_policy_config(config) else {
        return -1;
    };
    if mixes.is_empty() {
        return 0;
    }
    let mut remaining = st.policies[index].mixes.clone();
    for mix in &mixes {
        let Some(pos) = remaining.iter().position(|stored| mixes_equal(stored, mix)) else {
            return -1;
        };
        remaining.remove(pos);
    }
    let mut removed = Vec::new();
    for mix in &mixes {
        if let Some(pos) = st.policies[index]
            .mixes
            .iter()
            .position(|stored| mixes_equal(stored, mix))
        {
            removed.push(st.policies[index].mixes.remove(pos));
        }
    }
    for mix in removed {
        if let Some(token) = mix.token {
            if !refs_in_use(&st.policies, &st.focus_stack, &st.submix_full_volume, token) {
                st.refs.release(token);
            }
        }
    }
    st.push_event(
        "policy_remove_mix",
        json!({
            "registration_id": st.policies[index].registration_id,
            "result": 0,
        }),
    );
    0
}

pub(super) fn prune_policies_for_pid(st: &mut MediaPlaybackState, pid: i32) -> usize {
    let mut removed = Vec::new();
    st.policies.retain(|policy| {
        if policy.owner_pid == pid {
            removed.push(policy.clone());
            false
        } else {
            true
        }
    });
    for policy in &removed {
        release_policy_refs(st, policy);
        st.push_event(
            "policy_owner_died",
            json!({ "registration_id": policy.registration_id, "pid": pid }),
        );
    }
    removed.len()
}

pub(super) fn policies_json(policies: &[Policy]) -> JsonValue {
    JsonValue::Array(
        policies
            .iter()
            .map(|policy| {
                let mixes: Vec<JsonValue> = policy
                    .mixes
                    .iter()
                    .map(|mix| {
                        json!({
                            "route_flags": mix.route_flags,
                            "mix_type": mix.rule.target,
                            "device_type": mix.device_type,
                            "device_address": mix.device_address,
                            "registration": mix.registration,
                            "encoding": mix.format.encoding,
                            "sample_rate": mix.format.sample_rate,
                            "channel_count": mix.format.channel_count(),
                            "allow_privileged": mix.rule.allow_privileged,
                            "voice_allowed": mix.rule.voice_allowed,
                            "criteria_count": mix.rule.criteria.len(),
                        })
                    })
                    .collect();
                json!({
                    "registration_id": policy.registration_id,
                    "callback": policy.callback.0,
                    "projection": policy.projection.map(|id| id.0),
                    "owner_pid": policy.owner_pid,
                    "uid": policy.uid,
                    "has_focus_listener": policy.has_focus_listener,
                    "is_focus_policy": policy.is_focus_policy,
                    "is_volume_controller": policy.is_volume_controller,
                    "mixes": mixes,
                })
            })
            .collect(),
    )
}

pub(super) fn validate_recording_mix(
    policies: &[Policy],
    address: &str,
    sample_rate: i32,
    pcm_type: i8,
    channels: usize,
) -> std::result::Result<(), String> {
    let mix = policies
        .iter()
        .flat_map(|policy| policy.mixes.iter())
        .find(|mix| mix.device_address == address)
        .ok_or_else(|| format!("createRecord: no registered audio policy mix for address {address}"))?;
    if mix.rule.target != MIX_TYPE_PLAYERS {
        return Err("createRecord: audio policy mix is not a player mix".into());
    }
    if mix.route_flags & ROUTE_FLAG_LOOP_BACK == 0 {
        return Err("createRecord: audio policy mix is not a loopback mix".into());
    }
    if !(1..=2).contains(&channels) {
        return Err(format!(
            "createRecord: channel count {channels} is not supported for playback capture"
        ));
    }
    let mix_channels = mix.format.channel_count();
    if !(1..=2).contains(&mix_channels) {
        return Err(format!(
            "createRecord: mix channel count {mix_channels} is not supported for playback capture"
        ));
    }
    if mix.format.sample_rate != sample_rate {
        return Err(format!(
            "createRecord: sample rate {sample_rate} does not match mix rate {}",
            mix.format.sample_rate
        ));
    }
    let expected = record::java_encoding(pcm_type);
    if mix.format.encoding != expected {
        return Err(format!(
            "createRecord: encoding does not match mix encoding {}",
            mix.format.encoding
        ));
    }
    Ok(())
}

fn find_mix<'a>(policies: &'a [Policy], address: &str) -> Option<&'a Mix> {
    policies
        .iter()
        .flat_map(|policy| policy.mixes.iter())
        .find(|mix| mix.device_address == address)
}

fn criterion_matches(criterion: &Criterion, track: &AudioTrackRecord) -> bool {
    match criterion.rule & !RULE_EXCLUSION_MASK {
        RULE_MATCH_USAGE => criterion
            .attr
            .as_ref()
            .is_some_and(|attr| attr.usage == track.usage),
        RULE_MATCH_CAPTURE_PRESET => criterion
            .attr
            .as_ref()
            .is_some_and(|attr| attr.source == track.source),
        RULE_MATCH_UID => i64::from(track.owner_uid) == i64::from(criterion.int_prop),
        RULE_MATCH_USERID => {
            i64::from(track.owner_uid / 100_000) == i64::from(criterion.int_prop)
        }
        RULE_MATCH_SESSION => track.session_id == criterion.int_prop,
        _ => false,
    }
}

fn criteria_match(criteria: &[Criterion], track: &AudioTrackRecord) -> bool {
    for criterion in criteria {
        if criterion.rule & RULE_EXCLUSION_MASK != 0 && criterion_matches(criterion, track) {
            return false;
        }
    }
    let mut present = 0i32;
    let mut matched = 0i32;
    for criterion in criteria {
        if criterion.rule & RULE_EXCLUSION_MASK != 0 {
            continue;
        }
        let base = criterion.rule & !RULE_EXCLUSION_MASK;
        present |= base;
        if criterion_matches(criterion, track) {
            matched |= base;
        }
    }
    present == matched
}

fn track_encoding(track: &AudioTrackRecord) -> i32 {
    if track.is_float_pcm {
        4
    } else {
        match track.bits_per_sample {
            8 => 3,
            16 => 2,
            24 => 21,
            32 => 22,
            _ => 0,
        }
    }
}

fn mix_format_linear(mix: &Mix) -> bool {
    matches!(mix.format.encoding, 1 | 2 | 3 | 4 | 21 | 22)
}

fn mix_matches_track(
    mix: &Mix,
    track: &AudioTrackRecord,
    audio: &crate::misc::AudioState,
) -> bool {
    if mix.rule.target != MIX_TYPE_PLAYERS {
        return false;
    }
    let loopback = mix.route_flags & ROUTE_FLAG_LOOP_BACK != 0;
    let render = mix.route_flags & ROUTE_FLAG_RENDER != 0;
    if loopback && render {
        if !matches!(track.usage, 0 | 1 | 2 | 14) {
            return false;
        }
        let attr_flags =
            track.attr_flags | capture_policy_flags(audio.capture_policy(track.owner_uid));
        if attr_flags & FLAG_NO_SYSTEM_CAPTURE != 0 {
            return false;
        }
        if track.usage == USAGE_VOICE_COMMUNICATION {
            if !mix.rule.voice_allowed {
                return false;
            }
        } else if !mix.rule.allow_privileged && attr_flags & FLAG_NO_MEDIA_PROJECTION != 0 {
            return false;
        }
    }
    if !loopback {
        let same_encoding = track_encoding(track) == mix.format.encoding;
        if !(mix_format_linear(mix) || same_encoding) {
            return false;
        }
    }
    if extract_capture_address(&track.tags).as_deref() == Some(mix.device_address.as_str()) {
        return true;
    }
    criteria_match(&mix.rule.criteria, track)
}

fn decode_track_channels(
    track: &AudioTrackRecord,
    bytes: &[u8],
    frame_count: usize,
    channels: usize,
) -> Vec<Vec<f32>> {
    let mut decoded = vec![vec![0.0f32; frame_count]; channels];
    let frame_size = track.frame_size.max(1);
    let bytes_per_sample = (frame_size / channels).max(1);
    for frame in 0..frame_count {
        let base = frame * frame_size;
        for (channel, samples) in decoded.iter_mut().enumerate() {
            let offset = base + channel * bytes_per_sample;
            if offset + bytes_per_sample > bytes.len() {
                continue;
            }
            let sample = &bytes[offset..offset + bytes_per_sample];
            samples[frame] = if track.is_float_pcm && bytes_per_sample == 4 {
                let value = f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]);
                if value.is_finite() {
                    value.clamp(-1.0, 1.0)
                } else {
                    0.0
                }
            } else {
                match bytes_per_sample {
                    1 => (f32::from(sample[0]) - 128.0) / 128.0,
                    2 => f32::from(i16::from_le_bytes([sample[0], sample[1]])) / 32_768.0,
                    3 => {
                        let raw = (i32::from_le_bytes([0, sample[0], sample[1], sample[2]]) << 8)
                            >> 8;
                        raw as f32 / 8_388_608.0
                    }
                    4 => {
                        i32::from_le_bytes([
                            sample[0], sample[1], sample[2], sample[3],
                        ]) as f32
                            / 2_147_483_648.0
                    }
                    _ => 0.0,
                }
            };
        }
    }
    decoded
}

pub(super) fn route_playback_capture(
    tracks: &mut [AudioTrackRecord],
    records: &mut [record::AudioRecordRecord],
    policies: &[Policy],
    audio: &crate::misc::AudioState,
) {
    let active: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(_, rec)| {
            rec.state == record::RecordState::Recording && rec.capture_address.is_some()
        })
        .map(|(index, _)| index)
        .collect();
    if active.is_empty() {
        for track in tracks.iter_mut() {
            track.emitted_pcm.clear();
            track.emitted_pcm_dropped = 0;
        }
        for rec in records.iter_mut() {
            rec.capture_phases.clear();
        }
        return;
    }
    let live_ids: Vec<u32> = tracks
        .iter()
        .filter(|track| track.state != TrackState::Released)
        .map(|track| track.id)
        .collect();
    for (index, rec) in records.iter_mut().enumerate() {
        if active.contains(&index) {
            rec.capture_phases
                .retain(|track_id, _| live_ids.contains(track_id));
        } else {
            rec.capture_phases.clear();
        }
    }
    let active_mixes: Vec<(usize, Option<Mix>)> = active
        .iter()
        .map(|&index| {
            let address = records[index].capture_address.as_deref().unwrap_or("");
            (index, find_mix(policies, address).cloned())
        })
        .collect();
    let mut accum: BTreeMap<usize, Vec<f32>> = BTreeMap::new();
    for track in tracks.iter_mut() {
        let bytes: Vec<u8> = track.emitted_pcm.drain(..).collect();
        if bytes.is_empty() || track.frame_size == 0 {
            continue;
        }
        let frame_count = bytes.len() / track.frame_size;
        if frame_count == 0 {
            continue;
        }
        let track_channels = track.channels.max(1);
        let decoded = decode_track_channels(track, &bytes, frame_count, track_channels);
        let mono: Vec<f32> = if track_channels == 1 {
            decoded[0].clone()
        } else {
            (0..frame_count)
                .map(|frame| {
                    decoded
                        .iter()
                        .map(|samples| samples[frame])
                        .sum::<f32>()
                        / track_channels as f32
                })
                .collect()
        };
        for (rec_index, mix) in &active_mixes {
            let Some(mix) = mix else {
                continue;
            };
            if !mix_matches_track(mix, track, audio) {
                continue;
            }
            let rec = &mut records[*rec_index];
            let rec_channels = rec.channels.max(1);
            let step = f64::from(track.sample_rate.max(1)) / f64::from(rec.sample_rate.max(1));
            let mut phase = rec.capture_phases.get(&track.id).copied().unwrap_or(0.0);
            let out = accum.entry(*rec_index).or_default();
            let mut out_frame = 0usize;
            let mut pos = phase;
            while pos < frame_count as f64 {
                let index = pos.floor() as usize;
                if index < frame_count {
                    let base = out_frame * rec_channels;
                    let needed = base + rec_channels;
                    if out.len() < needed {
                        out.resize(needed, 0.0);
                    }
                    if rec_channels == 1 {
                        out[base] += mono[index];
                    } else if track_channels == 1 {
                        for channel in 0..rec_channels {
                            out[base + channel] += decoded[0][index];
                        }
                    } else {
                        for channel in 0..rec_channels {
                            if channel < track_channels {
                                out[base + channel] += decoded[channel][index];
                            }
                        }
                    }
                    out_frame += 1;
                }
                pos += step;
            }
            phase = pos - frame_count as f64;
            rec.capture_phases.insert(track.id, phase.max(0.0));
        }
    }
    for (rec_index, _) in &active_mixes {
        let Some(samples) = accum.remove(rec_index) else {
            continue;
        };
        if samples.is_empty() {
            continue;
        }
        let rec = &mut records[*rec_index];
        let mut encoded = Vec::with_capacity(samples.len() * rec.frame_size.max(1));
        for sample in samples {
            record::encode_sample(&mut encoded, sample, rec.pcm_type);
        }
        push_ring_bounded(
            &mut rec.capture_pcm,
            &mut rec.capture_dropped_bytes,
            &encoded,
            super::MAX_PCM_CAPTURED_BYTES,
            rec.frame_size.max(1),
        );
    }
}
