//! Control-only audio effects of the null audio sink.
//!
//! `DynamicsProcessing` and `Equalizer` exist as effect objects: an app can
//! create them, set and read back their parameters, enable them and share them
//! between handles, with AOSP's ownership and priority rules. No sample is ever
//! changed by them, so every reply that carries a level or a capture names the
//! effect as not processed.

use super::*;

const EFFECT_DESCRIPTOR: &str = "android.media.IEffect";
const EFFECT_CLIENT_DESCRIPTOR: &str = "android.media.IEffectClient";
pub(super) const DYNAMICS_PROCESSING: &str = "DynamicsProcessing";
const EQUALIZER: &str = "Equalizer";

const TX_EFFECT_ENABLE: u32 = 1;
const TX_EFFECT_DISABLE: u32 = 2;
const TX_EFFECT_COMMAND: u32 = 3;
const TX_EFFECT_DISCONNECT: u32 = 4;
const TX_EFFECT_GET_CBLK: u32 = 5;
const TX_EFFECT_GET_CONFIG: u32 = 6;

const TX_CLIENT_CONTROL_STATUS_CHANGED: u32 = 1;
const TX_CLIENT_ENABLE_STATUS_CHANGED: u32 = 2;
const TX_CLIENT_COMMAND_EXECUTED: u32 = 3;

const CMD_ENABLE: i32 = 3;
const CMD_DISABLE: i32 = 4;
const CMD_SET_PARAM: i32 = 5;
const CMD_SET_PARAM_DEFERRED: i32 = 6;
const CMD_SET_PARAM_COMMIT: i32 = 7;
const CMD_GET_PARAM: i32 = 8;

const PARAM_CHANNEL_COUNT: u32 = 0x10;
const PARAM_INPUT_GAIN: u32 = 0x20;
const PARAM_ARCHITECTURE: u32 = 0x30;
const PARAM_PRE_EQ: u32 = 0x40;
const PARAM_PRE_EQ_BAND: u32 = 0x45;
const PARAM_MBC: u32 = 0x50;
const PARAM_MBC_BAND: u32 = 0x55;
const PARAM_POST_EQ: u32 = 0x60;
const PARAM_POST_EQ_BAND: u32 = 0x65;
const PARAM_LIMITER: u32 = 0x70;

const CHANNELS: u32 = 2;
const PARAM_HEADER_BYTES: usize = 12;
const MAX_PARAM_BYTES: usize = 65_536;
const EFFECT_CBLK_BYTES: u64 = 4096;
const STATUS_PERMISSION_DENIED: i32 = -1;
const EFFECT_API_VERSION: i32 = 0x20000;
/// Insert effect, placed last in the chain, with volume control.
const EFFECT_FLAGS: i32 = 0x50;
/// Insert effect, placed first in the chain, with volume control.
const EQUALIZER_FLAGS: i32 = 0x48;

const EQ_PARAM_NUM_BANDS: u32 = 0;
const EQ_PARAM_LEVEL_RANGE: u32 = 1;
const EQ_PARAM_BAND_LEVEL: u32 = 2;
const EQ_PARAM_CENTER_FREQ: u32 = 3;
const EQ_PARAM_BAND_FREQ_RANGE: u32 = 4;
const EQ_PARAM_GET_BAND: u32 = 5;
const EQ_PARAM_CUR_PRESET: u32 = 6;
const EQ_PARAM_GET_NUM_OF_PRESETS: u32 = 7;
const EQ_PARAM_GET_PRESET_NAME: u32 = 8;
const EQ_PARAM_PROPERTIES: u32 = 9;
const EQ_BANDS: usize = 5;
const EQ_LEVEL_MIN: i16 = -1500;
const EQ_LEVEL_MAX: i16 = 1500;
const EQ_CUSTOM_PRESET: i32 = -1;
const EQ_PRESET_COUNT: usize = 10;
const EQ_BAND_FREQ_RANGE: [[i32; 2]; EQ_BANDS] = [
    [30_000, 120_000],
    [120_001, 460_000],
    [460_001, 1_800_000],
    [1_800_001, 7_000_000],
    [7_000_001, 20_000_000],
];
const EQ_CENTER_FREQ: [i32; EQ_BANDS] = [60_000, 230_000, 910_000, 3_600_000, 14_000_000];
const EQ_PRESET_NAMES: [&str; EQ_PRESET_COUNT] = [
    "Normal",
    "Classical",
    "Dance",
    "Flat",
    "Folk",
    "Heavy Metal",
    "Hip Hop",
    "Jazz",
    "Pop",
    "Rock",
];
const EQ_PRESET_GAINS: [[i32; EQ_BANDS]; EQ_PRESET_COUNT] = [
    [3, 0, 0, 0, 3],
    [5, 3, -2, 4, 4],
    [6, 0, 2, 4, 1],
    [0, 0, 0, 0, 0],
    [3, 0, 0, 2, -1],
    [4, 1, 9, 3, 0],
    [5, 3, 0, 1, 3],
    [4, 2, -2, 2, 5],
    [-1, 2, 5, 1, -2],
    [5, 3, -1, 3, 5],
];

type Uuid = (u32, u16, u16, u16, [u8; 6]);

const UUID_NULL: Uuid = (0xec71_78ec, 0xe5e1, 0x4432, 0xa3f4, [0x46, 0x57, 0xe6, 0x79, 0x52, 0x10]);
const DP_TYPE: Uuid = (0x7261_676f, 0x6d75, 0x7369, 0x6364, [0x28, 0xe2, 0xfd, 0x3a, 0xc3, 0x9e]);
const DP_UUID: Uuid = (0xe0e6_539b, 0x1781, 0x7261, 0x676f, [0x6d, 0x75, 0x73, 0x69, 0x63, 0x40]);
const EQ_TYPE: Uuid = (0x0bed_4300, 0xddd6, 0x11db, 0x8f34, [0x00, 0x02, 0xa5, 0xd5, 0xc5, 0x1b]);
const EQ_UUID: Uuid = (0xce77_2f20, 0x847d, 0x11df, 0xbb17, [0x00, 0x02, 0xa5, 0xd5, 0xc5, 0x1b]);

/// The AOSP effect types this Session refuses, by the first word of the type.
const REFUSED_TYPES: &[(u32, &str)] = &[
    (0xc2e5_d5f0, "EnvironmentalReverb"),
    (0x4738_2d60, "PresetReverb"),
    (0x0634_f220, "BassBoost"),
    (0x37cc_2c00, "Virtualizer"),
    (0x0a8a_bfe0, "AutomaticGainControl"),
    (0x7b49_1460, "AcousticEchoCanceler"),
    (0x58b4_b260, "NoiseSuppressor"),
    (0xfe31_99be, "LoudnessEnhancer"),
    (0x1411_e6d6, "HapticGenerator"),
    (0xe46b_26a0, "Visualizer"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EffectKind {
    DynamicsProcessing,
    Equalizer,
}

impl EffectKind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::DynamicsProcessing => DYNAMICS_PROCESSING,
            Self::Equalizer => EQUALIZER,
        }
    }
}

#[derive(Debug)]
struct EffectHandle {
    id: i32,
    priority: i32,
    owner_pid: i32,
    client: Option<BinderId>,
}

#[derive(Debug)]
struct EqualizerState {
    preset: i32,
    bands: [i32; EQ_BANDS],
}

impl Default for EqualizerState {
    fn default() -> Self {
        Self {
            preset: EQ_CUSTOM_PRESET,
            bands: EQ_PRESET_GAINS[0],
        }
    }
}

impl EqualizerState {
    fn set_preset(&mut self, preset: usize) {
        self.preset = preset as i32;
        self.bands = EQ_PRESET_GAINS[preset];
    }

    fn set_band(&mut self, band: usize, level: i32) {
        let rounded = if level > 0 {
            (level + 50) / 100
        } else {
            (level - 50) / 100
        };
        self.bands[band] = rounded;
        self.preset = EQ_CUSTOM_PRESET;
    }

    fn band_level(&self, band: usize) -> i16 {
        (self.bands[band] * 100) as i16
    }
}

/// One control-only effect of an audio session. The first handle is the one in
/// control.
#[derive(Debug)]
struct Effect {
    id: i32,
    kind: EffectKind,
    session_id: i32,
    enabled: bool,
    architecture: Option<[u32; 9]>,
    values: BTreeMap<[u32; 3], Vec<u32>>,
    equalizer: EqualizerState,
    handles: Vec<EffectHandle>,
}

#[derive(Debug, Default)]
pub(super) struct EffectTable {
    effects: Vec<Effect>,
    next_handle: i32,
    enabled_since_reset: Vec<&'static str>,
    refs: GuestRefs,
    deliveries: Vec<PendingDelivery>,
}

/// The number of parameter and value words of a `DynamicsProcessing` parameter.
fn param_shape(param: u32) -> Option<(usize, usize)> {
    Some(match param {
        PARAM_CHANNEL_COUNT => (1, 1),
        PARAM_ARCHITECTURE => (1, 9),
        PARAM_INPUT_GAIN => (2, 1),
        PARAM_PRE_EQ | PARAM_MBC | PARAM_POST_EQ => (2, 3),
        PARAM_LIMITER => (2, 8),
        PARAM_PRE_EQ_BAND | PARAM_POST_EQ_BAND => (3, 3),
        PARAM_MBC_BAND => (3, 11),
        _ => return None,
    })
}

/// Whether a stage is in use, and its band count (zero when it is not).
fn stage(arch: &[u32; 9], param: u32) -> (u32, u32) {
    let at = match param {
        PARAM_PRE_EQ | PARAM_PRE_EQ_BAND => 2,
        PARAM_MBC | PARAM_MBC_BAND => 4,
        _ => 6,
    };
    (arch[at], arch[at] * arch[at + 1])
}

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
        .collect()
}

fn floats(values: &[f32]) -> impl Iterator<Item = u32> + '_ {
    values.iter().map(|v| v.to_bits())
}

impl Effect {
    /// Read one parameter, with the defaults of AOSP's engine for a value that
    /// was not set. `None` is the engine's `-EINVAL`.
    fn get(&self, key: [u32; 3]) -> Option<Vec<u32>> {
        let [param, channel, band] = key;
        if param == PARAM_CHANNEL_COUNT {
            return Some(vec![CHANNELS]);
        }
        let arch = self.architecture.as_ref()?;
        if param == PARAM_ARCHITECTURE {
            return Some(arch.to_vec());
        }
        if channel >= CHANNELS {
            return None;
        }
        let stored = self.values.get(&key);
        match param {
            PARAM_INPUT_GAIN => Some(stored.cloned().unwrap_or_else(|| vec![0])),
            PARAM_PRE_EQ | PARAM_MBC | PARAM_POST_EQ => {
                let (in_use, bands) = stage(arch, param);
                Some(vec![in_use, stored.map_or(0, |v| v[0]), bands])
            }
            PARAM_LIMITER => Some(stored.cloned().unwrap_or_else(|| {
                let mut v = vec![arch[8], 0, 0];
                v.extend(floats(&[50.0, 120.0, 2.0, -30.0, 0.0]));
                v
            })),
            _ if band >= stage(arch, param).1 => None,
            PARAM_MBC_BAND => Some(stored.cloned().unwrap_or_else(|| {
                let mut v = vec![0];
                v.extend(floats(&[
                    1000.0, 50.0, 120.0, 2.0, -30.0, 0.0, -90.0, 1.0, 0.0, 0.0,
                ]));
                v
            })),
            _ => Some(stored.cloned().unwrap_or_else(|| {
                let mut v = vec![0];
                v.extend(floats(&[1000.0, 0.0]));
                v
            })),
        }
    }

    /// Store one parameter by the engine's rules: the architecture resets all
    /// values, a stage keeps only its `enabled` word, and a band outside the
    /// stage is ignored without an error.
    fn set(&mut self, key: [u32; 3], mut value: Vec<u32>) -> i32 {
        let [param, channel, band] = key;
        if param == PARAM_ARCHITECTURE {
            if value[0] != 0 && self.architecture.is_none() {
                return STATUS_BAD_VALUE;
            }
            value[0] = 0;
            for in_use in [2, 4, 6, 8] {
                value[in_use] = u32::from(value[in_use] != 0);
            }
            self.architecture = value.try_into().ok();
            self.values.clear();
            return 0;
        }
        let Some(arch) = self.architecture.as_ref() else {
            return STATUS_BAD_VALUE;
        };
        if param == PARAM_CHANNEL_COUNT || channel >= CHANNELS {
            return STATUS_BAD_VALUE;
        }
        match param {
            PARAM_INPUT_GAIN => {}
            PARAM_PRE_EQ | PARAM_MBC | PARAM_POST_EQ => value = vec![u32::from(value[1] != 0)],
            PARAM_LIMITER => {
                value[0] = u32::from(value[0] != 0);
                value[1] = u32::from(value[1] != 0);
            }
            _ if band >= stage(arch, param).1 => return 0,
            _ => value[0] = u32::from(value[0] != 0),
        }
        self.values.insert(key, value);
        0
    }

    fn equalizer_set(&mut self, param: &[u8], value: &[u8]) -> i32 {
        if param.len() < 4 {
            return STATUS_BAD_VALUE;
        }
        let id = u32::from_le_bytes([param[0], param[1], param[2], param[3]]);
        match id {
            EQ_PARAM_CUR_PRESET => {
                if value.len() < 2 {
                    return STATUS_BAD_VALUE;
                }
                let preset = i32::from(u16::from_le_bytes([value[0], value[1]]));
                if preset >= EQ_PRESET_COUNT as i32 {
                    return STATUS_BAD_VALUE;
                }
                self.equalizer.set_preset(preset as usize);
                0
            }
            EQ_PARAM_BAND_LEVEL => {
                if param.len() < 8 || value.len() < 2 {
                    return STATUS_BAD_VALUE;
                }
                let band = i32::from_le_bytes([param[4], param[5], param[6], param[7]]);
                if !(0..EQ_BANDS as i32).contains(&band) {
                    return STATUS_BAD_VALUE;
                }
                let level = i32::from(i16::from_le_bytes([value[0], value[1]]));
                self.equalizer.set_band(band as usize, level);
                0
            }
            EQ_PARAM_PROPERTIES => {
                if value.len() < 2 {
                    return STATUS_BAD_VALUE;
                }
                let preset = i32::from(i16::from_le_bytes([value[0], value[1]]));
                if preset >= EQ_PRESET_COUNT as i32 {
                    return STATUS_BAD_VALUE;
                }
                if preset >= 0 {
                    self.equalizer.set_preset(preset as usize);
                    return 0;
                }
                if value.len() < (2 + EQ_BANDS) * 2 {
                    return STATUS_BAD_VALUE;
                }
                let bands = i32::from(i16::from_le_bytes([value[2], value[3]]));
                if bands != EQ_BANDS as i32 {
                    return STATUS_BAD_VALUE;
                }
                for band in 0..EQ_BANDS {
                    let at = 4 + band * 2;
                    let level = i32::from(i16::from_le_bytes([value[at], value[at + 1]]));
                    self.equalizer.set_band(band, level);
                }
                0
            }
            _ => STATUS_BAD_VALUE,
        }
    }

    fn equalizer_get(
        &self,
        id: u32,
        param: &[u8],
        requested: usize,
    ) -> Option<Vec<u8>> {
        match id {
            EQ_PARAM_NUM_BANDS => {
                (requested >= 2).then(|| (EQ_BANDS as u16).to_le_bytes().to_vec())
            }
            EQ_PARAM_LEVEL_RANGE => (requested >= 4).then(|| {
                let mut value = Vec::with_capacity(4);
                value.extend(EQ_LEVEL_MIN.to_le_bytes());
                value.extend(EQ_LEVEL_MAX.to_le_bytes());
                value
            }),
            EQ_PARAM_BAND_LEVEL => {
                if param.len() < 8 || requested < 2 {
                    return None;
                }
                let band = i32::from_le_bytes([param[4], param[5], param[6], param[7]]);
                let band = usize::try_from(band).ok().filter(|b| *b < EQ_BANDS)?;
                Some(self.equalizer.band_level(band).to_le_bytes().to_vec())
            }
            EQ_PARAM_CENTER_FREQ => {
                if param.len() < 8 || requested < 4 {
                    return None;
                }
                let band = i32::from_le_bytes([param[4], param[5], param[6], param[7]]);
                let band = usize::try_from(band).ok().filter(|b| *b < EQ_BANDS)?;
                Some(EQ_CENTER_FREQ[band].to_le_bytes().to_vec())
            }
            EQ_PARAM_BAND_FREQ_RANGE => {
                if param.len() < 8 || requested < 8 {
                    return None;
                }
                let band = i32::from_le_bytes([param[4], param[5], param[6], param[7]]);
                let band = usize::try_from(band).ok().filter(|b| *b < EQ_BANDS)?;
                let mut value = Vec::with_capacity(8);
                value.extend(EQ_BAND_FREQ_RANGE[band][0].to_le_bytes());
                value.extend(EQ_BAND_FREQ_RANGE[band][1].to_le_bytes());
                Some(value)
            }
            EQ_PARAM_GET_BAND => {
                if param.len() < 8 || requested < 2 {
                    return None;
                }
                let frequency = u32::from_le_bytes([param[4], param[5], param[6], param[7]]);
                let band = if frequency < EQ_BAND_FREQ_RANGE[0][0] as u32 {
                    -22i32
                } else if frequency == EQ_BAND_FREQ_RANGE[0][0] as u32 {
                    0
                } else {
                    let mut band = 0usize;
                    for (index, range) in EQ_BAND_FREQ_RANGE.iter().enumerate() {
                        if frequency > range[0] as u32 && frequency <= range[1] as u32 {
                            band = index;
                        }
                    }
                    band as i32
                };
                Some((band as u16).to_le_bytes().to_vec())
            }
            EQ_PARAM_CUR_PRESET => (requested >= 2)
                .then(|| (self.equalizer.preset as u16).to_le_bytes().to_vec()),
            EQ_PARAM_GET_NUM_OF_PRESETS => {
                (requested >= 2).then(|| (EQ_PRESET_COUNT as u16).to_le_bytes().to_vec())
            }
            EQ_PARAM_GET_PRESET_NAME => {
                if param.len() < 8 || requested < 1 {
                    return None;
                }
                let preset = i32::from_le_bytes([param[4], param[5], param[6], param[7]]);
                let name = if preset == EQ_CUSTOM_PRESET {
                    "Custom"
                } else {
                    *EQ_PRESET_NAMES.get(usize::try_from(preset).ok()?)?
                };
                let mut bytes = name.as_bytes().to_vec();
                if bytes.len() >= requested {
                    bytes.truncate(requested - 1);
                }
                bytes.push(0);
                Some(bytes)
            }
            EQ_PARAM_PROPERTIES => (requested >= (2 + EQ_BANDS) * 2).then(|| {
                let mut value = Vec::with_capacity((2 + EQ_BANDS) * 2);
                value.extend((self.equalizer.preset as i16).to_le_bytes());
                value.extend((EQ_BANDS as i16).to_le_bytes());
                for band in 0..EQ_BANDS {
                    value.extend(self.equalizer.band_level(band).to_le_bytes());
                }
                value
            }),
            _ => None,
        }
    }

    fn equalizer_param_command(
        &mut self,
        set: bool,
        param: &[u8],
        vsize: usize,
        value_at: usize,
        cmd: &[u8],
    ) -> Vec<u8> {
        if set {
            let status = self.equalizer_set(param, &cmd[value_at..value_at + vsize]);
            return status.to_le_bytes().to_vec();
        }
        let mut reply = cmd.to_vec();
        reply.resize(value_at + vsize, 0);
        let value = if param.len() >= 4 {
            let id = u32::from_le_bytes([param[0], param[1], param[2], param[3]]);
            self.equalizer_get(id, param, vsize)
        } else {
            None
        };
        match value {
            Some(value) => {
                reply.truncate(value_at);
                reply[..4].copy_from_slice(&0i32.to_le_bytes());
                reply[8..12].copy_from_slice(&(value.len() as u32).to_le_bytes());
                reply.extend(value);
            }
            None => reply[..4].copy_from_slice(&STATUS_BAD_VALUE.to_le_bytes()),
        }
        reply
    }

    /// Run `SET_PARAM` or `GET_PARAM` on an `effect_param_t` block: status,
    /// parameter size, value size, then the parameter padded to four bytes and
    /// the value. Returns the reply, or the status when the block is not valid.
    fn param_command(
        &mut self,
        set: bool,
        cmd: &[u8],
        max_reply: usize,
    ) -> std::result::Result<Vec<u8>, i32> {
        if cmd.len() < PARAM_HEADER_BYTES || max_reply > MAX_PARAM_BYTES {
            return Err(STATUS_BAD_VALUE);
        }
        let header = words(&cmd[..PARAM_HEADER_BYTES]);
        let (psize, vsize) = (header[1] as usize, header[2] as usize);
        let value_at = PARAM_HEADER_BYTES.saturating_add(psize.next_multiple_of(4));
        let end = value_at.saturating_add(vsize);
        let limit = if set { cmd.len() } else { max_reply };
        if end > limit || cmd.len() < PARAM_HEADER_BYTES + psize || (set && max_reply != 4) {
            return Err(STATUS_BAD_VALUE);
        }
        let param_bytes = &cmd[PARAM_HEADER_BYTES..PARAM_HEADER_BYTES + psize];
        if self.kind == EffectKind::Equalizer {
            return Ok(self.equalizer_param_command(set, param_bytes, vsize, value_at, cmd));
        }
        let param = words(param_bytes);
        let shape = param.first().and_then(|p| param_shape(*p));
        let mut key = [0u32; 3];
        for (slot, word) in key.iter_mut().zip(&param) {
            *slot = *word;
        }
        if set {
            let status = match shape {
                Some((p, v)) if param.len() >= p && vsize >= v * 4 => {
                    key[p..].fill(0);
                    self.set(key, words(&cmd[value_at..value_at + v * 4]))
                }
                _ => STATUS_BAD_VALUE,
            };
            return Ok(status.to_le_bytes().to_vec());
        }
        let Some((p, v)) = shape.filter(|(p, _)| cmd.len() == PARAM_HEADER_BYTES + p * 4) else {
            return Err(STATUS_BAD_VALUE);
        };
        let value = if param.len() == p && vsize >= v * 4 { self.get(key) } else { None };
        let mut reply = cmd.to_vec();
        reply.resize(end, 0);
        match value {
            Some(value) => {
                reply.truncate(value_at);
                reply[..4].copy_from_slice(&0i32.to_le_bytes());
                reply[8..12].copy_from_slice(&((v * 4) as u32).to_le_bytes());
                reply.extend(value.iter().flat_map(|w| w.to_le_bytes()));
            }
            None => reply[..4].copy_from_slice(&STATUS_BAD_VALUE.to_le_bytes()),
        }
        Ok(reply)
    }
}

impl EffectTable {
    /// Add a handle on the session's effect. A handle takes control when its
    /// priority is at least that of every other handle.
    fn create(
        &mut self,
        effect_id: i32,
        kind: EffectKind,
        session_id: i32,
        priority: i32,
        client: Option<BinderId>,
    ) -> (i32, &Effect) {
        self.next_handle += 1;
        let handle = EffectHandle {
            id: self.next_handle,
            priority,
            owner_pid: raydo_parcel::calling_pid(),
            client,
        };
        if let Some(client) = client {
            self.refs.hold(client);
        }
        let index = match self
            .effects
            .iter()
            .position(|e| e.session_id == session_id && e.kind == kind)
        {
            Some(index) => index,
            None => {
                self.effects.push(Effect {
                    id: effect_id,
                    kind,
                    session_id,
                    enabled: false,
                    architecture: None,
                    values: BTreeMap::new(),
                    equalizer: EqualizerState::default(),
                    handles: Vec::new(),
                });
                self.effects.len() - 1
            }
        };
        let effect = &mut self.effects[index];
        let at = effect
            .handles
            .iter()
            .position(|h| h.priority <= priority)
            .unwrap_or(effect.handles.len());
        if at == 0 {
            if let Some(old) = effect.handles.first() {
                notify(&mut self.deliveries, old, TX_CLIENT_CONTROL_STATUS_CHANGED, |p| {
                    p.write_bool(false);
                    Ok(())
                });
            }
        }
        effect.handles.insert(at, handle);
        (self.next_handle, effect)
    }

    fn holds(&self, handle: i32) -> bool {
        self.effects.iter().any(|e| e.handles.iter().any(|h| h.id == handle))
    }

    /// Drop the handles that match. Control goes to the next handle, and an
    /// effect without a handle is removed.
    fn remove_handles(&mut self, gone: impl Fn(&EffectHandle) -> bool) {
        for effect in &mut self.effects {
            let owner = effect.handles.first().map(|h| h.id);
            for old in effect.handles.extract_if(.., |h| gone(h)) {
                if let Some(client) = old.client {
                    self.refs.release(client);
                }
            }
            if let Some(next) = effect.handles.first().filter(|h| Some(h.id) != owner) {
                notify(&mut self.deliveries, next, TX_CLIENT_CONTROL_STATUS_CHANGED, |p| {
                    p.write_bool(true);
                    Ok(())
                });
            }
        }
        self.effects.retain(|e| !e.handles.is_empty());
    }

    pub(super) fn process_died(&mut self, pid: i32) {
        self.remove_handles(|h| h.owner_pid == pid);
    }

    pub(super) fn clear(&mut self) {
        self.remove_handles(|_| true);
        self.deliveries.clear();
        self.enabled_since_reset.clear();
    }

    /// Start a new measurement: only an effect that is enabled now counts.
    pub(super) fn reset(&mut self) {
        self.enabled_since_reset.clear();
        for effect in self.effects.iter().filter(|e| e.enabled) {
            let name = effect.kind.name();
            if !self.enabled_since_reset.contains(&name) {
                self.enabled_since_reset.push(name);
            }
        }
    }

    pub(super) fn drain_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.deliveries)
    }

    pub(super) fn refs(&mut self) -> &mut GuestRefs {
        &mut self.refs
    }

    pub(super) fn to_json(&self) -> JsonValue {
        self.effects
            .iter()
            .map(|e| {
                json!({
                    "name": e.kind.name(),
                    "effect_id": e.id,
                    "session_id": e.session_id,
                    "enabled": e.enabled,
                    "handles": e.handles.len(),
                    "processed": false,
                })
            })
            .collect()
    }

    pub(super) fn mark(&self) -> Option<String> {
        (!self.enabled_since_reset.is_empty()).then(|| self.enabled_since_reset.join(","))
    }

    /// The note that every level and capture carries when an effect was enabled
    /// while the samples were measured.
    pub(super) fn note(&self) -> Option<String> {
        let mark = self.mark()?;
        let verb = if self.enabled_since_reset.len() == 1 { "was" } else { "were" };
        Some(format!(
            "{mark} {verb} enabled, processed: false: the samples are measured before the effect"
        ))
    }

    /// Enable or disable the effect for the handle in control and tell the
    /// other handles. Returns the binder status.
    fn set_enabled(&mut self, handle: i32, enabled: bool) -> i32 {
        let Some(effect) = self.effects.iter_mut().find(|e| e.handles.iter().any(|h| h.id == handle))
        else {
            return STATUS_NO_INIT;
        };
        if effect.handles[0].id != handle {
            return STATUS_INVALID_OPERATION;
        }
        if effect.enabled != enabled {
            effect.enabled = enabled;
            if enabled {
                let name = effect.kind.name();
                if !self.enabled_since_reset.contains(&name) {
                    self.enabled_since_reset.push(name);
                }
            }
            for other in &effect.handles[1..] {
                notify(&mut self.deliveries, other, TX_CLIENT_ENABLE_STATUS_CHANGED, |p| {
                    p.write_bool(enabled);
                    Ok(())
                });
            }
        }
        0
    }

    /// `IEffect.command`: the status and the response bytes.
    fn command(&mut self, handle: i32, code: i32, cmd: &[u8], max_reply: i32) -> (i32, Vec<u8>) {
        let Some(effect) = self.effects.iter_mut().find(|e| e.handles.iter().any(|h| h.id == handle))
        else {
            return (STATUS_NO_INIT, Vec::new());
        };
        if effect.handles[0].id != handle && code != CMD_GET_PARAM {
            return (STATUS_INVALID_OPERATION, Vec::new());
        }
        let max_reply = usize::try_from(max_reply).unwrap_or(usize::MAX);
        if matches!(code, CMD_ENABLE | CMD_DISABLE) {
            if max_reply < 4 {
                return (STATUS_BAD_VALUE, Vec::new());
            }
            return (self.set_enabled(handle, code == CMD_ENABLE), vec![0; 4]);
        }
        match effect.param_command(code == CMD_SET_PARAM, cmd, max_reply) {
            Err(status) => (status, Vec::new()),
            Ok(reply) => {
                if code == CMD_SET_PARAM {
                    for other in &effect.handles[1..] {
                        notify(&mut self.deliveries, other, TX_CLIENT_COMMAND_EXECUTED, |p| {
                            p.write_int32(code);
                            p.write_byte_array(Some(cmd))?;
                            p.write_byte_array(Some(&reply))?;
                            Ok(())
                        });
                    }
                }
                (0, reply)
            }
        }
    }
}

/// Queue one oneway `IEffectClient` call when the handle has a client.
fn notify(
    deliveries: &mut Vec<PendingDelivery>,
    handle: &EffectHandle,
    code: u32,
    write: impl FnOnce(&mut Parcel) -> Result<()>,
) {
    let Some(target) = handle.client else {
        return;
    };
    let mut data = Parcel::new();
    if data.write_interface_token(EFFECT_CLIENT_DESCRIPTOR).is_err() || write(&mut data).is_err() {
        return;
    }
    let method = match code {
        TX_CLIENT_CONTROL_STATUS_CHANGED => "controlStatusChanged",
        TX_CLIENT_ENABLE_STATUS_CHANGED => "enableStatusChanged",
        _ => "commandExecuted",
    };
    deliveries.push(PendingDelivery {
        target,
        interface: EFFECT_CLIENT_DESCRIPTOR.to_string(),
        code,
        method: method.to_string(),
        data,
    });
}

fn write_uuid(parcel: &mut Parcel, uuid: Uuid) -> Result<()> {
    parcel.write_parcelable_marker(true);
    write_parcelable_sized(parcel, |p| {
        p.write_int32(uuid.0 as i32);
        for part in [uuid.1, uuid.2, uuid.3] {
            p.write_int32(i32::from(part));
        }
        p.write_byte_array(Some(&uuid.4))?;
        Ok(())
    })
}

pub(super) fn read_uuid(data: &mut Parcel) -> Result<Uuid> {
    let mut uuid = UUID_NULL;
    if data.read_parcelable_marker()? {
        read_parcelable_bounded(data, |p, _| {
            uuid.0 = p.read_int32()? as u32;
            uuid.1 = p.read_int32()? as u16;
            uuid.2 = p.read_int32()? as u16;
            uuid.3 = p.read_int32()? as u16;
            if let Some(node) = p.read_byte_array()?.and_then(|n| n.try_into().ok()) {
                uuid.4 = node;
            }
            Ok(())
        })?;
    }
    Ok(uuid)
}

/// Write one effect descriptor of this Session.
pub(super) fn write_effect_descriptor(parcel: &mut Parcel, kind: EffectKind) -> Result<()> {
    let (type_uuid, uuid, flags, cpu_load, memory_usage, name, implementor) = match kind {
        EffectKind::DynamicsProcessing => (
            DP_TYPE,
            DP_UUID,
            EFFECT_FLAGS,
            0,
            1,
            "Dynamics Processing",
            "The Android Open Source Project",
        ),
        EffectKind::Equalizer => (EQ_TYPE, EQ_UUID, EQUALIZER_FLAGS, 220, 25, EQUALIZER, "NXP Software Ltd."),
    };
    parcel.write_parcelable_marker(true);
    write_parcelable_sized(parcel, |p| {
        write_uuid(p, type_uuid)?;
        write_uuid(p, uuid)?;
        p.write_int32(EFFECT_API_VERSION);
        p.write_int32(flags);
        p.write_int32(cpu_load);
        p.write_int32(memory_usage);
        p.write_string16(name)?;
        p.write_string16(implementor)?;
        Ok(())
    })
}

pub(super) fn effect_kind(type_uuid: Uuid, uuid: Uuid) -> Option<EffectKind> {
    if uuid == DP_UUID || (uuid == UUID_NULL && type_uuid == DP_TYPE) {
        Some(EffectKind::DynamicsProcessing)
    } else if uuid == EQ_UUID || (uuid == UUID_NULL && type_uuid == EQ_TYPE) {
        Some(EffectKind::Equalizer)
    } else {
        None
    }
}

pub(super) fn effect_by_index(index: i32) -> Option<EffectKind> {
    match index {
        0 => Some(EffectKind::DynamicsProcessing),
        1 => Some(EffectKind::Equalizer),
        _ => None,
    }
}

/// `IAudioFlingerService.createEffect`: a new handle on the session's effect,
/// or a refusal that names the effect type.
pub(super) fn create_effect(
    state: &Arc<Mutex<MediaPlaybackState>>,
    nodes: &NodeRegistrar,
    data: &mut Parcel,
    reply: &mut Parcel,
) -> Result<bool> {
    let refuse = |what: String| {
        Err(unsupported(AUDIO_FLINGER_DESCRIPTOR, TX_AF_CREATE_EFFECT, format!("createEffect: {what}")))
    };
    let (mut type_uuid, mut uuid) = (UUID_NULL, UUID_NULL);
    let (mut client, mut priority, mut session_id, mut probe) = (None, 0, 0, false);
    if data.read_parcelable_marker()? {
        read_parcelable_bounded(data, |p, end| {
            if p.read_parcelable_marker()? {
                read_parcelable_bounded(p, |p, _| {
                    type_uuid = read_uuid(p)?;
                    uuid = read_uuid(p)?;
                    Ok(())
                })?;
            }
            client = p.read_strong_binder()?;
            priority = p.read_int32()?;
            let _output = p.read_int32()?;
            session_id = p.read_int32()?;
            p.set_data_position(end.saturating_sub(8));
            probe = p.read_bool()?;
            Ok(())
        })?;
    }
    let Some(kind) = effect_kind(type_uuid, uuid) else {
        let name = REFUSED_TYPES.iter().find(|(low, _)| *low == type_uuid.0);
        return refuse(format!(
            "{} is not available; the null audio sink has only control-only {EQUALIZER} and {DYNAMICS_PROCESSING}",
            name.map_or_else(|| format!("effect type {:08x}", type_uuid.0), |(_, n)| (*n).to_string()),
        ));
    };
    match session_id {
        0 => {
            let uid = raydo_parcel::calling_uid();
            if !lock(state).has_permission(uid, "android.permission.MODIFY_AUDIO_SETTINGS") {
                let message = "Request requires android.permission.MODIFY_AUDIO_SETTINGS";
                write_service_specific(reply, message, STATUS_PERMISSION_DENIED)?;
                return Ok(true);
            }
        }
        -2 => {
            write_service_specific(reply, "createEffect: session", STATUS_PERMISSION_DENIED)?;
            return Ok(true);
        }
        i32::MIN..=-1 => {
            write_service_specific(reply, "createEffect: session", STATUS_BAD_VALUE)?;
            return Ok(true);
        }
        _ => {}
    }
    let cblk = ParcelFd::memfd_sealed_sized("raydo-effect-cblk", EFFECT_CBLK_BYTES)
        .map_err(|e| ServiceError::Internal(format!("memfd_sized failed: {e}")))?;

    let mut st = lock(state);
    if st.profile == Profile::Stub {
        return refuse("media.playback:stub has no audio effects".to_string());
    }
    let new_id = st.next_unique_id;
    st.next_unique_id = st.next_unique_id.saturating_add(1);
    let (mut effect_id, mut enabled, mut in_control, mut binder) = (new_id, false, true, None);
    if !probe {
        let (handle, effect) = st.effects.create(new_id, kind, session_id, priority, client);
        (effect_id, enabled) = (effect.id, effect.enabled);
        in_control = effect.handles[0].id == handle;
        st.push_event(
            "effect_create",
            json!({ "name": kind.name(), "session_id": session_id, "in_control": in_control, "processed": false }),
        );
        let node = EffectNode { handle, cblk, state: Arc::clone(state) };
        binder = Some(nodes.register(EFFECT_DESCRIPTOR, Box::new(node)));
    }
    drop(st);
    write_status_ok(reply);
    reply.write_parcelable_marker(true);
    write_parcelable_sized(reply, |p| {
        p.write_int32(effect_id);
        p.write_bool(enabled);
        p.write_strong_binder_opt(binder);
        write_effect_descriptor(p, kind)?;
        p.write_bool(!in_control);
        Ok(())
    })?;
    Ok(true)
}

struct EffectNode {
    handle: i32,
    cblk: ParcelFd,
    state: Arc<Mutex<MediaPlaybackState>>,
}

impl ServiceObject for EffectNode {
    fn serves_raw(&self, interface: &str, _method: &str) -> bool {
        interface == EFFECT_DESCRIPTOR
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, _args: &[Value]) -> Result<CallResult> {
        Err(unsupported(interface, method.code, &method.name))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != EFFECT_DESCRIPTOR {
            return Ok(false);
        }
        let mut st = lock(&self.state);
        if st.detached {
            return Err(unsupported(interface, code, "detached"));
        }
        match code {
            TX_EFFECT_ENABLE | TX_EFFECT_DISABLE => {
                let status = st.effects.set_enabled(self.handle, code == TX_EFFECT_ENABLE);
                write_status_ok(reply);
                reply.write_int32(status);
            }
            TX_EFFECT_COMMAND => {
                let command = data.read_int32()?;
                let bytes = data.read_byte_array()?.unwrap_or_default();
                let max_reply = data.read_int32()?;
                if matches!(command, CMD_SET_PARAM_DEFERRED | CMD_SET_PARAM_COMMIT) {
                    return Err(unsupported(interface, code, "command: deferred parameters"));
                }
                let (status, response) = match command {
                    CMD_ENABLE | CMD_DISABLE | CMD_SET_PARAM | CMD_GET_PARAM => {
                        st.effects.command(self.handle, command, &bytes, max_reply)
                    }
                    _ => (STATUS_BAD_VALUE, Vec::new()),
                };
                write_status_ok(reply);
                reply.write_int32(status);
                reply.write_byte_array(Some(&response))?;
            }
            TX_EFFECT_DISCONNECT => {
                st.effects.remove_handles(|h| h.id == self.handle);
                write_status_ok(reply);
            }
            TX_EFFECT_GET_CBLK => {
                write_status_ok(reply);
                reply.write_parcelable_marker(true);
                write_shared_file_region(reply, self.cblk.as_fd(), 0, EFFECT_CBLK_BYTES as i64, true)?;
            }
            TX_EFFECT_GET_CONFIG => {
                write_status_ok(reply);
                reply.write_int32(0);
                reply.write_parcelable_marker(true);
                write_parcelable_sized(reply, |p| {
                    let config = OutputAttrSummary { pcm_type: 4, ..OutputAttrSummary::default() };
                    write_audio_config_base(p, &config)?;
                    write_audio_config_base(p, &config)?;
                    p.write_bool(false);
                    Ok(())
                })?;
            }
            _ => return Err(unsupported(interface, code, format!("tx_{code}"))),
        }
        Ok(true)
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        lock(&self.state).effects.drain_deliveries()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        lock(&self.state).effects.refs().drain_released()
    }

    fn finished(&self) -> bool {
        let st = lock(&self.state);
        st.detached || !st.effects.holds(self.handle)
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        let mut st = lock(&self.state);
        st.effects.remove_handles(|h| h.id == self.handle);
        st.effects.refs().drain_released()
    }

    fn release_scope_refs(&mut self) -> Vec<BinderId> {
        self.release_all_refs()
    }
}
