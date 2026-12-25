//! WMOS CoreAudio / WASAPI-Style Multi-App Spatial Audio Routing Graph.
//!
//! Pure-integer (`i16`/`i32`/`i64`, Q14/Q15 fixed-point, zero floating-point)
//! consumer audio engine supporting:
//! - Up to 8 concurrent application audio sessions with independent volume,
//!   stereo pan (`-100..=100`), mute, and audio focus role (`Media`, `System`,
//!   `VoiceCall`, `Alarm`).
//! - Automatic Audio Focus / Ducking: active `VoiceCall` or `Alarm` sessions
//!   automatically duck `Media` streams by 50% (exact Q15 half-gain).
//! - Pure-integer Q14 3-band shelf/peak equalizer (`-12..=+12 dB` for Bass,
//!   Mid, and Treble at 48 kHz with exact flat unity reconstruction).
//! - Headphone Binaural Spatial Crossfeed (delayed opposite-ear head-shadow
//!   low-pass blend with automatic engagement on headphone endpoints).
//! - Smooth hyperbolic soft-knee peak limiter preventing `i16` hard-clipping
//!   distortion on summed full-scale streams.
//! - Hot-switchable output endpoint routing (`BuiltInSpeaker`, `HeadphoneJack`,
//!   `HdmiDisplayPort`, `BluetoothA2dp`).

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Maximum concurrent application audio streams in a routing graph.
#[allow(dead_code)]
pub const MAX_AUDIO_SESSIONS: usize = 8;

/// Q15 unity gain constant (`1.0` in signed 1.15 fixed-point).
#[allow(dead_code)]
pub const Q15_ONE: i32 = 32_768;

/// Q14 unity coefficient constant (`1.0` in signed 1.14 fixed-point).
#[allow(dead_code)]
pub const Q14_ONE: i32 = 16_384;

/// Minimum and maximum per-band EQ gain in decibels.
#[allow(dead_code)]
pub const EQ_MIN_DB: i8 = -12;
#[allow(dead_code)]
pub const EQ_MAX_DB: i8 = 12;

/// Soft-knee peak limiter engagement threshold (linear PCM amplitude).
#[allow(dead_code)]
pub const LIMITER_THRESHOLD: i32 = 28_000;

/// Soft-knee peak limiter hard ceiling (maximum `i16` magnitude).
#[allow(dead_code)]
pub const LIMITER_CEILING: i32 = 32_767;

/// Interaural delay line length for headphone spatial crossfeed (~333 us @ 48 kHz).
const CROSSFEED_DELAY_SAMPLES: usize = 16;

/// Head-shadow one-pole low-pass alpha in Q14 (~1.8 kHz @ 48 kHz).
const CROSSFEED_LP_ALPHA_Q14: i64 = 3_495;

/// 3-band crossover low-pass alpha in Q14 (~250 Hz @ 48 kHz: 1 - exp(-2*pi*250/48000)).
const EQ_LOW_ALPHA_Q14: i32 = 528;

/// 3-band crossover high-band split alpha in Q14 (~4000 Hz @ 48 kHz: 1 - exp(-2*pi*4000/48000)).
const EQ_HIGH_ALPHA_Q14: i32 = 6_678;

/// Exact Q14 linear amplitude lookup table for `-12..=+12 dB`: `round(10^(dB/20) * 16384)`.
const DB_TO_Q14: [i32; 25] = [
    4_115,  // -12 dB
    4_618,  // -11 dB
    5_181,  // -10 dB
    5_813,  //  -9 dB
    6_523,  //  -8 dB
    7_318,  //  -7 dB
    8_211,  //  -6 dB
    9_213,  //  -5 dB
    10_338, //  -4 dB
    11_599, //  -3 dB
    13_014, //  -2 dB
    14_602, //  -1 dB
    16_384, //   0 dB (exact unity)
    18_383, //  +1 dB
    20_626, //  +2 dB
    23_143, //  +3 dB
    25_967, //  +4 dB
    29_135, //  +5 dB
    32_690, //  +6 dB
    36_679, //  +7 dB
    41_155, //  +8 dB
    46_176, //  +9 dB
    51_811, // +10 dB
    58_133, // +11 dB
    65_226, // +12 dB
];

/// Semantic role of an application audio stream for priority focus and ducking.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioRole {
    Media,
    System,
    VoiceCall,
    Alarm,
}

#[allow(dead_code)]
impl AudioRole {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Media => "Media",
            Self::System => "System",
            Self::VoiceCall => "VoiceCall",
            Self::Alarm => "Alarm",
        }
    }

    /// Returns `true` if an active stream with this role ducks `Media` streams.
    pub const fn triggers_ducking(self) -> bool {
        matches!(self, Self::VoiceCall | Self::Alarm)
    }
}

/// Physical or wireless audio output device endpoint.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioEndpoint {
    BuiltInSpeaker,
    HeadphoneJack,
    HdmiDisplayPort,
    UsbAudio,
    BluetoothA2dp,
}

/// Static list of all supported CoreAudio output endpoints in priority presentation order.
#[allow(dead_code)]
pub const AVAILABLE_ENDPOINTS: [AudioEndpoint; 5] = [
    AudioEndpoint::BuiltInSpeaker,
    AudioEndpoint::HeadphoneJack,
    AudioEndpoint::HdmiDisplayPort,
    AudioEndpoint::UsbAudio,
    AudioEndpoint::BluetoothA2dp,
];

/// Smooth pure-integer crossfade ramp length (samples) for wired analog/speaker transitions.
#[allow(dead_code)]
pub const CROSSFADE_RAMP_WIRED_SAMPLES: u16 = 64;

/// Smooth pure-integer crossfade ramp length (samples) for digital/USB/HDMI/Bluetooth transitions.
#[allow(dead_code)]
pub const CROSSFADE_RAMP_DIGITAL_SAMPLES: u16 = 128;

#[allow(dead_code)]
impl AudioEndpoint {
    pub const fn name(self) -> &'static str {
        match self {
            Self::BuiltInSpeaker => "Built-In Speaker",
            Self::HeadphoneJack => "Headphone Jack",
            Self::HdmiDisplayPort => "HDMI / DisplayPort",
            Self::UsbAudio => "USB Audio DAC",
            Self::BluetoothA2dp => "Bluetooth A2DP",
        }
    }

    /// Returns `true` for personal listening endpoints that benefit from headphone crossfeed.
    pub const fn is_headphone(self) -> bool {
        matches!(self, Self::HeadphoneJack | Self::BluetoothA2dp)
    }

    /// Returns the smooth crossfade fade-in ramp length in stereo frames when switching to this sink.
    pub const fn switch_crossfade_samples(self) -> u16 {
        match self {
            Self::BuiltInSpeaker | Self::HeadphoneJack => CROSSFADE_RAMP_WIRED_SAMPLES,
            Self::HdmiDisplayPort | Self::UsbAudio | Self::BluetoothA2dp => {
                CROSSFADE_RAMP_DIGITAL_SAMPLES
            }
        }
    }
}

/// Returns the static list of available CoreAudio output endpoints.
#[allow(dead_code)]
pub const fn list_available_endpoints() -> &'static [AudioEndpoint] {
    &AVAILABLE_ENDPOINTS
}

/// Spatial crossfeed activation policy.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrossfeedMode {
    /// Automatically active on headphone endpoints (`HeadphoneJack`, `BluetoothA2dp`).
    Auto,
    /// Always enabled regardless of endpoint.
    ForceOn,
    /// Always bypassed regardless of endpoint.
    ForceOff,
}

/// Per-application audio session descriptor inside the routing graph.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioSession {
    pub id: u32,
    pub app_name: String,
    pub volume_pct: u8,
    pub pan_i8: i8,
    pub muted: bool,
    pub role: AudioRole,
    pub ducking_active: bool,
}

#[allow(dead_code)]
impl AudioSession {
    /// Computes effective left and right channel Q15 gains `(gain_l, gain_r)`
    /// incorporating mute, volume percentage, 50% focus ducking, and stereo balance pan.
    pub fn channel_gains_q15(&self) -> (i32, i32) {
        if self.muted || self.volume_pct == 0 {
            return (0, 0);
        }
        let vol = self.volume_pct.min(100) as i32;
        let mut base_q15 = (vol * Q15_ONE) / 100;
        if self.role == AudioRole::Media && self.ducking_active {
            base_q15 >>= 1;
        }
        let pan = self.pan_i8.clamp(-100, 100) as i32;
        let (pan_l_q15, pan_r_q15) = if pan < 0 {
            (Q15_ONE, (Q15_ONE * (100 + pan)) / 100)
        } else if pan > 0 {
            ((Q15_ONE * (100 - pan)) / 100, Q15_ONE)
        } else {
            (Q15_ONE, Q15_ONE)
        };
        let gain_l = ((base_q15 as i64 * pan_l_q15 as i64 + (Q15_ONE as i64 / 2)) >> 15) as i32;
        let gain_r = ((base_q15 as i64 * pan_r_q15 as i64 + (Q15_ONE as i64 / 2)) >> 15) as i32;
        (gain_l, gain_r)
    }
}

/// User-facing 3-band equalizer settings in whole decibels (`-12..=+12 dB`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EqSettings {
    pub bass_db: i8,
    pub mid_db: i8,
    pub treble_db: i8,
}

#[allow(dead_code)]
impl EqSettings {
    pub const FLAT: Self = Self {
        bass_db: 0,
        mid_db: 0,
        treble_db: 0,
    };

    pub const fn new(bass_db: i8, mid_db: i8, treble_db: i8) -> Self {
        Self {
            bass_db: clamp_i8(bass_db, EQ_MIN_DB, EQ_MAX_DB),
            mid_db: clamp_i8(mid_db, EQ_MIN_DB, EQ_MAX_DB),
            treble_db: clamp_i8(treble_db, EQ_MIN_DB, EQ_MAX_DB),
        }
    }

    pub const fn is_flat(self) -> bool {
        self.bass_db == 0 && self.mid_db == 0 && self.treble_db == 0
    }

    /// Derives exact Q14 integer filter and gain coefficients for this EQ setting.
    pub const fn to_q14_coeffs(self) -> EqQ14Coeffs {
        EqQ14Coeffs {
            low_alpha_q14: EQ_LOW_ALPHA_Q14,
            high_alpha_q14: EQ_HIGH_ALPHA_Q14,
            bass_gain_q14: db_to_q14(self.bass_db),
            mid_gain_q14: db_to_q14(self.mid_db),
            treble_gain_q14: db_to_q14(self.treble_db),
        }
    }
}

/// Precomputed Q14 integer filter coefficients for the 3-band EQ.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EqQ14Coeffs {
    pub low_alpha_q14: i32,
    pub high_alpha_q14: i32,
    pub bass_gain_q14: i32,
    pub mid_gain_q14: i32,
    pub treble_gain_q14: i32,
}

/// Per-channel state for the pure-integer Q14 3-band shelf/peak filter bank.
#[derive(Clone, Copy, Debug, Default)]
struct EqChannelState {
    low_q14: i64,
    high_q14: i64,
}

impl EqChannelState {
    const fn new() -> Self {
        Self {
            low_q14: 0,
            high_q14: 0,
        }
    }

    fn reset(&mut self) {
        self.low_q14 = 0;
        self.high_q14 = 0;
    }

    #[inline]
    fn process(&mut self, sample: i32, coeffs: EqQ14Coeffs) -> i32 {
        let x_q14 = (sample as i64) << 14;
        self.low_q14 += ((x_q14 - self.low_q14) * (coeffs.low_alpha_q14 as i64)) >> 14;
        self.high_q14 += ((x_q14 - self.high_q14) * (coeffs.high_alpha_q14 as i64)) >> 14;

        let bass_q14 = self.low_q14;
        let mid_q14 = self.high_q14 - self.low_q14;
        let treble_q14 = x_q14 - self.high_q14;

        let sum_q14 = (bass_q14 * (coeffs.bass_gain_q14 as i64)
            + mid_q14 * (coeffs.mid_gain_q14 as i64)
            + treble_q14 * (coeffs.treble_gain_q14 as i64))
            >> 14;
        ((sum_q14 + 8_192) >> 14) as i32
    }
}

/// Stereo delayed head-shadow crossfeed filter for natural headphone imaging.
#[derive(Clone, Debug)]
struct SpatialCrossfeedState {
    delay_l: [i32; CROSSFEED_DELAY_SAMPLES],
    delay_r: [i32; CROSSFEED_DELAY_SAMPLES],
    cursor: usize,
    lp_l_q14: i64,
    lp_r_q14: i64,
}

impl SpatialCrossfeedState {
    const fn new() -> Self {
        Self {
            delay_l: [0; CROSSFEED_DELAY_SAMPLES],
            delay_r: [0; CROSSFEED_DELAY_SAMPLES],
            cursor: 0,
            lp_l_q14: 0,
            lp_r_q14: 0,
        }
    }

    fn reset(&mut self) {
        self.delay_l = [0; CROSSFEED_DELAY_SAMPLES];
        self.delay_r = [0; CROSSFEED_DELAY_SAMPLES];
        self.cursor = 0;
        self.lp_l_q14 = 0;
        self.lp_r_q14 = 0;
    }

    #[inline]
    fn process(&mut self, in_l: i32, in_r: i32, amount_pct: u8) -> (i32, i32) {
        let delayed_l = self.delay_l[self.cursor];
        let delayed_r = self.delay_r[self.cursor];
        self.delay_l[self.cursor] = in_l;
        self.delay_r[self.cursor] = in_r;
        self.cursor = (self.cursor + 1) % CROSSFEED_DELAY_SAMPLES;

        let dl_q14 = (delayed_l as i64) << 14;
        let dr_q14 = (delayed_r as i64) << 14;
        self.lp_l_q14 += ((dl_q14 - self.lp_l_q14) * CROSSFEED_LP_ALPHA_Q14) >> 14;
        self.lp_r_q14 += ((dr_q14 - self.lp_r_q14) * CROSSFEED_LP_ALPHA_Q14) >> 14;

        let shadow_l = ((self.lp_l_q14 + 8_192) >> 14) as i64;
        let shadow_r = ((self.lp_r_q14 + 8_192) >> 14) as i64;

        // Maximum 30% opposite-ear crossfeed at 100% strength (~9830/32768).
        let pct = amount_pct.min(100) as i64;
        let cross_q15 = (pct * 9_830) / 100;
        let direct_q15 = (Q15_ONE as i64) - (cross_q15 >> 1);

        let out_l = ((in_l as i64 * direct_q15 + shadow_r * cross_q15 + 16_384) >> 15) as i32;
        let out_r = ((in_r as i64 * direct_q15 + shadow_l * cross_q15 + 16_384) >> 15) as i32;
        (out_l, out_r)
    }
}

/// Telemetry returned by [`CoreAudioGraph::mix_frame_stereo`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioMixMetrics {
    pub peak_l: u16,
    pub peak_r: u16,
    pub active_sessions: usize,
    pub clipped_prevented: u32,
}

/// Multi-app audio routing graph, mixer, 3-band Q14 EQ, spatial crossfeed, and limiter.
#[allow(dead_code)]
pub struct CoreAudioGraph {
    sessions: [Option<AudioSession>; MAX_AUDIO_SESSIONS],
    next_session_id: u32,
    endpoint: AudioEndpoint,
    previous_endpoint: AudioEndpoint,
    endpoint_switches: u32,
    crossfade_total: u16,
    crossfade_remaining: u16,
    master_volume_pct: u8,
    master_muted: bool,
    eq_settings: EqSettings,
    eq_coeffs: EqQ14Coeffs,
    eq_l: EqChannelState,
    eq_r: EqChannelState,
    crossfeed_mode: CrossfeedMode,
    crossfeed_amount_pct: u8,
    crossfeed: SpatialCrossfeedState,
}

#[allow(dead_code)]
impl CoreAudioGraph {
    /// Creates a new audio routing graph defaulting to `BuiltInSpeaker`, 100% master
    /// volume, flat 3-band EQ, and automatic headphone spatial crossfeed.
    pub const fn new() -> Self {
        Self {
            sessions: [None, None, None, None, None, None, None, None],
            next_session_id: 1,
            endpoint: AudioEndpoint::BuiltInSpeaker,
            previous_endpoint: AudioEndpoint::BuiltInSpeaker,
            endpoint_switches: 0,
            crossfade_total: 0,
            crossfade_remaining: 0,
            master_volume_pct: 100,
            master_muted: false,
            eq_settings: EqSettings::FLAT,
            eq_coeffs: EqSettings::FLAT.to_q14_coeffs(),
            eq_l: EqChannelState::new(),
            eq_r: EqChannelState::new(),
            crossfeed_mode: CrossfeedMode::Auto,
            crossfeed_amount_pct: 45,
            crossfeed: SpatialCrossfeedState::new(),
        }
    }

    /// Registers a new application audio session. Returns `None` if all 8 slots are occupied.
    pub fn create_session(&mut self, app_name: &str, role: AudioRole) -> Option<u32> {
        let slot = self.sessions.iter_mut().find(|s| s.is_none())?;
        let id = self.next_session_id;
        self.next_session_id = self.next_session_id.wrapping_add(1).max(1);
        *slot = Some(AudioSession {
            id,
            app_name: String::from(app_name),
            volume_pct: 100,
            pan_i8: 0,
            muted: false,
            role,
            ducking_active: false,
        });
        self.refresh_ducking();
        Some(id)
    }

    /// Closes an existing audio session by ID and updates focus ducking state.
    pub fn close_session(&mut self, id: u32) -> bool {
        let mut removed = false;
        for slot in &mut self.sessions {
            if slot.as_ref().is_some_and(|s| s.id == id) {
                *slot = None;
                removed = true;
                break;
            }
        }
        if removed {
            self.refresh_ducking();
        }
        removed
    }

    /// Looks up an immutable reference to a session by ID.
    pub fn session(&self, id: u32) -> Option<&AudioSession> {
        self.sessions
            .iter()
            .filter_map(|s| s.as_ref())
            .find(|s| s.id == id)
    }

    /// Returns a snapshot vector of all active registered sessions.
    pub fn sessions(&self) -> Vec<AudioSession> {
        self.sessions.iter().filter_map(|s| s.clone()).collect()
    }

    /// Returns the number of currently registered sessions (`0..=8`).
    pub fn session_count(&self) -> usize {
        self.sessions.iter().filter(|s| s.is_some()).count()
    }

    /// Sets per-session volume (`0..=100`, clamped) and updates ducking state.
    pub fn set_session_volume(&mut self, id: u32, volume_pct: u8) -> bool {
        let mut found = false;
        for slot in &mut self.sessions {
            if let Some(s) = slot.as_mut() {
                if s.id == id {
                    s.volume_pct = volume_pct.min(100);
                    found = true;
                    break;
                }
            }
        }
        if found {
            self.refresh_ducking();
        }
        found
    }

    /// Sets per-session stereo balance pan (`-100..=100`, clamped).
    pub fn set_session_pan(&mut self, id: u32, pan_i8: i8) -> bool {
        for slot in &mut self.sessions {
            if let Some(s) = slot.as_mut() {
                if s.id == id {
                    s.pan_i8 = pan_i8.clamp(-100, 100);
                    return true;
                }
            }
        }
        false
    }

    /// Mutes or unmutes a session and refreshes automatic ducking state.
    pub fn set_session_muted(&mut self, id: u32, muted: bool) -> bool {
        let mut found = false;
        for slot in &mut self.sessions {
            if let Some(s) = slot.as_mut() {
                if s.id == id {
                    s.muted = muted;
                    found = true;
                    break;
                }
            }
        }
        if found {
            self.refresh_ducking();
        }
        found
    }

    /// Sets master output volume (`0..=100`, clamped).
    pub fn set_master_volume(&mut self, volume_pct: u8) {
        self.master_volume_pct = volume_pct.min(100);
    }

    /// Returns current master output volume (`0..=100`).
    pub fn master_volume(&self) -> u8 {
        self.master_volume_pct
    }

    /// Sets master mute flag.
    pub fn set_master_muted(&mut self, muted: bool) {
        self.master_muted = muted;
    }

    /// Returns whether master output is muted.
    pub fn is_master_muted(&self) -> bool {
        self.master_muted
    }

    /// Hot-switches the active physical or wireless audio endpoint.
    /// Resets headphone crossfeed delay state on transitions to prevent switching clicks.
    pub fn set_active_endpoint(&mut self, endpoint: AudioEndpoint) {
        if self.endpoint != endpoint {
            self.previous_endpoint = self.endpoint;
            self.endpoint = endpoint;
            self.endpoint_switches = self.endpoint_switches.saturating_add(1);
            self.crossfeed.reset();
        }
    }

    /// Hot-switches to `next`, preserving all active audio sessions, configuring spatial crossfeed
    /// automatically for headphone/Bluetooth endpoints, incrementing the transition counter, and
    /// arming a smooth pure-integer crossfade fade-in ramp. Returns the ramp length in samples
    /// (`0` if `next` is already the active endpoint).
    pub fn hot_switch_endpoint(&mut self, next: AudioEndpoint) -> u16 {
        if self.endpoint == next {
            return 0;
        }
        let ramp_len = next.switch_crossfade_samples();
        self.previous_endpoint = self.endpoint;
        self.endpoint = next;
        self.endpoint_switches = self.endpoint_switches.saturating_add(1);
        self.crossfeed.reset();
        if self.crossfeed_mode == CrossfeedMode::Auto
            && next.is_headphone()
            && self.crossfeed_amount_pct == 0
        {
            self.crossfeed_amount_pct = 45;
        }
        self.crossfade_total = ramp_len;
        self.crossfade_remaining = ramp_len;
        ramp_len
    }

    /// Returns the static list of available output endpoints supported by the routing graph.
    pub const fn list_available_endpoints() -> &'static [AudioEndpoint] {
        &AVAILABLE_ENDPOINTS
    }

    /// Returns the previous output endpoint prior to the most recent switch.
    pub fn previous_endpoint(&self) -> AudioEndpoint {
        self.previous_endpoint
    }

    /// Returns the remaining pure-integer crossfade ramp samples after `hot_switch_endpoint`.
    pub fn crossfade_remaining_samples(&self) -> u16 {
        self.crossfade_remaining
    }

    /// Returns the currently routed output device endpoint.
    pub fn active_endpoint(&self) -> AudioEndpoint {
        self.endpoint
    }

    /// Returns the total number of hot endpoint switches performed.
    pub fn endpoint_switch_count(&self) -> u32 {
        self.endpoint_switches
    }

    /// Configures the 3-band equalizer (`-12..=+12 dB` per band).
    pub fn set_eq(&mut self, settings: EqSettings) {
        let clamped = EqSettings::new(settings.bass_db, settings.mid_db, settings.treble_db);
        self.eq_settings = clamped;
        self.eq_coeffs = clamped.to_q14_coeffs();
    }

    /// Resets EQ filter delay state (useful between disjoint audio streams or diagnostics).
    pub fn reset_dsp_state(&mut self) {
        self.eq_l.reset();
        self.eq_r.reset();
        self.crossfeed.reset();
    }

    /// Returns current 3-band EQ settings.
    pub fn eq(&self) -> EqSettings {
        self.eq_settings
    }

    /// Returns active Q14 integer EQ coefficients.
    pub fn eq_coeffs_q14(&self) -> EqQ14Coeffs {
        self.eq_coeffs
    }

    /// Configures headphone spatial crossfeed mode (`Auto`, `ForceOn`, `ForceOff`).
    pub fn set_crossfeed_mode(&mut self, mode: CrossfeedMode) {
        self.crossfeed_mode = mode;
    }

    /// Configures spatial crossfeed blend intensity (`0..=100`).
    pub fn set_crossfeed_strength(&mut self, amount_pct: u8) {
        self.crossfeed_amount_pct = amount_pct.min(100);
    }

    /// Returns `true` when spatial crossfeed is currently active for the routed endpoint.
    pub fn is_crossfeed_active(&self) -> bool {
        match self.crossfeed_mode {
            CrossfeedMode::Auto => self.endpoint.is_headphone(),
            CrossfeedMode::ForceOn => true,
            CrossfeedMode::ForceOff => false,
        }
    }

    /// Returns `true` if a priority `VoiceCall` or `Alarm` stream is currently ducking `Media`.
    pub fn is_ducking_active(&self) -> bool {
        self.has_priority_focus()
    }

    /// Recomputes `ducking_active` across all sessions based on active priority streams.
    fn refresh_ducking(&mut self) {
        let duck = self.has_priority_focus();
        for slot in &mut self.sessions {
            if let Some(s) = slot.as_mut() {
                s.ducking_active = duck && s.role == AudioRole::Media;
            }
        }
    }

    fn has_priority_focus(&self) -> bool {
        self.sessions.iter().any(|slot| {
            slot.as_ref().is_some_and(|s| {
                s.role.triggers_ducking() && !s.muted && s.volume_pct > 0
            })
        })
    }

    /// Mixes concurrent session PCM slices into interleaved stereo `out_interleaved`
    /// (`[L0, R0, L1, R1, ...]`).
    ///
    /// Each `(session_id, samples)` entry is interpreted as:
    /// - Interleaved stereo if `samples.len() == frames * 2` (`frames = out_interleaved.len() / 2`).
    /// - Mono (panned into L/R according to `session.pan_i8`) otherwise.
    ///
    /// Pipeline order:
    /// 1. Per-session volume, 50% automatic focus ducking, and stereo panning (Q15).
    /// 2. Multi-app stereo bus accumulation (`i32` headroom).
    /// 3. Master volume scaling (Q15).
    /// 4. Pure-integer Q14 3-band EQ (`Bass`, `Mid`, `Treble`).
    /// 5. Headphone spatial crossfeed (when active for the current endpoint/mode).
    /// 6. Hyperbolic soft-knee peak limiter preventing `i16` clipping distortion.
    pub fn mix_frame_stereo(
        &mut self,
        inputs: &[(u32, &[i16])],
        out_interleaved: &mut [i16],
    ) -> AudioMixMetrics {
        self.refresh_ducking();

        let frames = out_interleaved.len() / 2;
        if frames == 0 {
            return AudioMixMetrics {
                peak_l: 0,
                peak_r: 0,
                active_sessions: 0,
                clipped_prevented: 0,
            };
        }

        // Pre-resolve active input streams and their Q15 stereo gains once per buffer.
        let mut active_inputs: [Option<(&[i16], i32, i32, bool)>; MAX_AUDIO_SESSIONS] =
            [None; MAX_AUDIO_SESSIONS];
        let mut active_count: usize = 0;

        for &(sid, samples) in inputs {
            if active_count >= MAX_AUDIO_SESSIONS {
                break;
            }
            if let Some(session) = self.session(sid) {
                let (gl, gr) = session.channel_gains_q15();
                if (gl != 0 || gr != 0) && !samples.is_empty() {
                    let is_stereo = samples.len() == frames * 2;
                    active_inputs[active_count] = Some((samples, gl, gr, is_stereo));
                    active_count += 1;
                }
            }
        }

        let master_q15: i64 = if self.master_muted || self.master_volume_pct == 0 {
            0
        } else {
            ((self.master_volume_pct.min(100) as i64) * (Q15_ONE as i64)) / 100
        };

        let run_eq = !self.eq_settings.is_flat();
        let coeffs = self.eq_coeffs;
        let run_crossfeed = self.is_crossfeed_active() && self.crossfeed_amount_pct > 0;
        let cf_amount = self.crossfeed_amount_pct;

        let mut peak_l: u16 = 0;
        let mut peak_r: u16 = 0;
        let mut clipped_prevented: u32 = 0;

        for frame in 0..frames {
            let mut sum_l: i64 = 0;
            let mut sum_r: i64 = 0;

            for entry in active_inputs[..active_count].iter().flatten() {
                let (samples, gl, gr, is_stereo) = *entry;
                let (in_l, in_r) = if is_stereo {
                    (samples[frame * 2] as i64, samples[frame * 2 + 1] as i64)
                } else if frame < samples.len() {
                    let mono = samples[frame] as i64;
                    (mono, mono)
                } else {
                    (0, 0)
                };
                sum_l += (in_l * (gl as i64) + 16_384) >> 15;
                sum_r += (in_r * (gr as i64) + 16_384) >> 15;
            }

            let mut bus_l = ((sum_l * master_q15 + 16_384) >> 15) as i32;
            let mut bus_r = ((sum_r * master_q15 + 16_384) >> 15) as i32;

            if run_eq {
                bus_l = self.eq_l.process(bus_l, coeffs);
                bus_r = self.eq_r.process(bus_r, coeffs);
            } else {
                // Keep filter states aligned with signal during flat pass-through
                // so engaging EQ mid-stream produces no step transient.
                let _ = self.eq_l.process(bus_l, coeffs);
                let _ = self.eq_r.process(bus_r, coeffs);
            }

            if run_crossfeed {
                let (cf_l, cf_r) = self.crossfeed.process(bus_l, bus_r, cf_amount);
                bus_l = cf_l;
                bus_r = cf_r;
            }

            if self.crossfade_remaining > 0 && self.crossfade_total > 0 {
                let done = (self.crossfade_total - self.crossfade_remaining + 1) as i64;
                let ramp_q15 = (done * (Q15_ONE as i64)) / (self.crossfade_total as i64);
                bus_l = ((bus_l as i64 * ramp_q15 + 16_384) >> 15) as i32;
                bus_r = ((bus_r as i64 * ramp_q15 + 16_384) >> 15) as i32;
                self.crossfade_remaining -= 1;
            }

            let (out_l, lim_l) = soft_peak_limit(bus_l);
            let (out_r, lim_r) = soft_peak_limit(bus_r);
            if lim_l {
                clipped_prevented = clipped_prevented.saturating_add(1);
            }
            if lim_r {
                clipped_prevented = clipped_prevented.saturating_add(1);
            }

            out_interleaved[frame * 2] = out_l;
            out_interleaved[frame * 2 + 1] = out_r;

            let mag_l = out_l.unsigned_abs();
            let mag_r = out_r.unsigned_abs();
            if mag_l > peak_l {
                peak_l = mag_l;
            }
            if mag_r > peak_r {
                peak_r = mag_r;
            }
        }

        AudioMixMetrics {
            peak_l,
            peak_r,
            active_sessions: active_count,
            clipped_prevented,
        }
    }
}

impl Default for CoreAudioGraph {
    fn default() -> Self {
        Self::new()
    }
}

/// Pure-integer C1-smooth hyperbolic soft-knee peak limiter.
///
/// Passes samples with `|x| <= LIMITER_THRESHOLD` untouched. Above threshold,
/// asymptotically compresses excess into `[LIMITER_THRESHOLD, LIMITER_CEILING]`
/// via `H * excess / (H + excess)` and returns `(sample, true)`.
#[allow(dead_code)]
#[inline]
pub fn soft_peak_limit(sample: i32) -> (i16, bool) {
    let abs_x = (sample as i64).abs();
    let thresh = LIMITER_THRESHOLD as i64;
    if abs_x <= thresh {
        return (sample as i16, false);
    }
    let excess = abs_x - thresh;
    let headroom = (LIMITER_CEILING - LIMITER_THRESHOLD) as i64;
    let compressed = thresh + (headroom * excess) / (headroom + excess);
    let clamped = compressed.min(LIMITER_CEILING as i64);
    let signed = if sample < 0 { -clamped } else { clamped };
    (signed as i16, true)
}

/// Converts a decibel value (`-12..=+12`) into an exact Q14 amplitude multiplier.
#[allow(dead_code)]
#[inline]
pub const fn db_to_q14(db: i8) -> i32 {
    let clamped = clamp_i8(db, EQ_MIN_DB, EQ_MAX_DB);
    let idx = (clamped - EQ_MIN_DB) as usize;
    DB_TO_Q14[idx]
}

#[inline]
const fn clamp_i8(val: i8, min: i8, max: i8) -> i8 {
    if val < min {
        min
    } else if val > max {
        max
    } else {
        val
    }
}

/// Comprehensive self-test verifying multi-app mixing, 8-session cap, automatic
/// voice-call/alarm ducking, stereo panning, soft peak limiter anti-clipping,
/// Q14 3-band EQ impulse and frequency response, spatial crossfeed, and hot
/// output endpoint switching.
#[allow(dead_code)]
pub fn coreaudio_selftest() -> bool {
    let mut graph = CoreAudioGraph::new();

    // 1. Multi-app mixing & 8-session capacity limit.
    let music_id = match graph.create_session("Music", AudioRole::Media) {
        Some(id) => id,
        None => return false,
    };
    let ui_id = match graph.create_session("SystemUI", AudioRole::System) {
        Some(id) => id,
        None => return false,
    };
    if graph.session_count() != 2 {
        return false;
    }

    let tone_a = [6_000i16; 32];
    let tone_b = [4_000i16; 32];
    let mut out = [0i16; 64];
    let m = graph.mix_frame_stereo(&[(music_id, &tone_a), (ui_id, &tone_b)], &mut out);
    if m.active_sessions != 2 || m.clipped_prevented != 0 {
        return false;
    }
    if out[0] != 10_000 || out[1] != 10_000 || m.peak_l != 10_000 || m.peak_r != 10_000 {
        return false;
    }

    // Fill remaining 6 slots (total 8) and ensure 9th session is rejected cleanly.
    let mut extra_ids = [0u32; 6];
    for slot in &mut extra_ids {
        match graph.create_session("WorkerApp", AudioRole::Media) {
            Some(id) => *slot = id,
            None => return false,
        }
    }
    if graph.session_count() != MAX_AUDIO_SESSIONS {
        return false;
    }
    if graph.create_session("OverflowApp", AudioRole::Media).is_some() {
        return false;
    }
    for id in extra_ids {
        if !graph.close_session(id) {
            return false;
        }
    }
    if !graph.close_session(ui_id) || graph.session_count() != 1 {
        return false;
    }

    // 2. Automatic Audio Focus / Ducking for VoiceCall and Alarm.
    let media_wave = [8_000i16; 32];
    let _ = graph.mix_frame_stereo(&[(music_id, &media_wave)], &mut out);
    if graph.is_ducking_active() || out[0] != 8_000 {
        return false;
    }

    let call_id = match graph.create_session("PhoneCall", AudioRole::VoiceCall) {
        Some(id) => id,
        None => return false,
    };
    if !graph.is_ducking_active() {
        return false;
    }
    if !graph.session(music_id).is_some_and(|s| s.ducking_active) {
        return false;
    }
    let call_voice = [2_000i16; 32];
    let _ = graph.mix_frame_stereo(&[(music_id, &media_wave), (call_id, &call_voice)], &mut out);
    // Media (8000) ducks by 50% -> 4000, plus VoiceCall (2000) -> 6000.
    if out[0] != 6_000 || out[1] != 6_000 {
        return false;
    }

    // Muting the VoiceCall restores Media back to full 100% gain.
    if !graph.set_session_muted(call_id, true) || graph.is_ducking_active() {
        return false;
    }
    let _ = graph.mix_frame_stereo(&[(music_id, &media_wave), (call_id, &call_voice)], &mut out);
    if out[0] != 8_000 || out[1] != 8_000 {
        return false;
    }
    if !graph.close_session(call_id) {
        return false;
    }

    // Alarm also triggers 50% ducking on Media.
    let alarm_id = match graph.create_session("AlarmClock", AudioRole::Alarm) {
        Some(id) => id,
        None => return false,
    };
    let _ = graph.mix_frame_stereo(&[(music_id, &media_wave)], &mut out);
    if !graph.is_ducking_active() || out[0] != 4_000 {
        return false;
    }
    if !graph.close_session(alarm_id) || graph.is_ducking_active() {
        return false;
    }

    // 3. Stereo panning (-100 hard left, +100 hard right, 0 center).
    if !graph.set_session_pan(music_id, -100) {
        return false;
    }
    let pan_m_l = graph.mix_frame_stereo(&[(music_id, &media_wave)], &mut out);
    if pan_m_l.peak_l != 8_000 || pan_m_l.peak_r != 0 {
        return false;
    }
    if !graph.set_session_pan(music_id, 100) {
        return false;
    }
    let pan_m_r = graph.mix_frame_stereo(&[(music_id, &media_wave)], &mut out);
    if pan_m_r.peak_l != 0 || pan_m_r.peak_r != 8_000 {
        return false;
    }
    if !graph.set_session_pan(music_id, 0) {
        return false;
    }
    let pan_m_c = graph.mix_frame_stereo(&[(music_id, &media_wave)], &mut out);
    if pan_m_c.peak_l != 8_000 || pan_m_c.peak_r != 8_000 {
        return false;
    }

    // 4. Soft peak limiter anti-clipping on full-scale summed tones.
    let s2 = match graph.create_session("Synth2", AudioRole::System) {
        Some(id) => id,
        None => return false,
    };
    let s3 = match graph.create_session("Synth3", AudioRole::System) {
        Some(id) => id,
        None => return false,
    };
    let s4 = match graph.create_session("Synth4", AudioRole::System) {
        Some(id) => id,
        None => return false,
    };
    let hot_pos = [26_000i16; 32];
    let hot_neg = [-26_000i16; 32];
    let lim_pos = graph.mix_frame_stereo(
        &[
            (music_id, &hot_pos),
            (s2, &hot_pos),
            (s3, &hot_pos),
            (s4, &hot_pos),
        ],
        &mut out,
    );
    if lim_pos.clipped_prevented != 64 {
        return false;
    }
    if lim_pos.peak_l <= LIMITER_THRESHOLD as u16 || lim_pos.peak_l > LIMITER_CEILING as u16 {
        return false;
    }
    let (lvl_40k, c1) = soft_peak_limit(40_000);
    let (lvl_90k, c2) = soft_peak_limit(90_000);
    if !c1 || !c2 || lvl_90k <= lvl_40k || lvl_90k > LIMITER_CEILING as i16 {
        return false;
    }
    let lim_neg = graph.mix_frame_stereo(
        &[
            (music_id, &hot_neg),
            (s2, &hot_neg),
            (s3, &hot_neg),
            (s4, &hot_neg),
        ],
        &mut out,
    );
    if lim_neg.clipped_prevented != 64 || out[0] >= -(LIMITER_THRESHOLD as i16) {
        return false;
    }
    let _ = graph.close_session(s2);
    let _ = graph.close_session(s3);
    let _ = graph.close_session(s4);

    // 5. Pure-integer Q14 3-band EQ impulse response and frequency selectivity.
    let mut impulse = [0i16; 32];
    impulse[0] = 8_000;

    graph.set_eq(EqSettings::FLAT);
    graph.reset_dsp_state();
    let _ = graph.mix_frame_stereo(&[(music_id, &impulse)], &mut out);
    if out[0] != 8_000 || out[2] != 0 || out[4] != 0 {
        return false;
    }

    // Bass boost (+12 dB): impulse creates a positive decaying low-frequency tail.
    graph.set_eq(EqSettings::new(12, 0, 0));
    graph.reset_dsp_state();
    let mut out_bass = [0i16; 64];
    let _ = graph.mix_frame_stereo(&[(music_id, &impulse)], &mut out_bass);
    if out_bass[0] <= 8_000 || out_bass[2] <= 0 || out_bass[4] <= 0 {
        return false;
    }

    // Treble boost (+12 dB): strong sample-0 transient boost; boosts Nyquist > DC.
    graph.set_eq(EqSettings::new(0, 0, 12));
    graph.reset_dsp_state();
    let mut out_treble = [0i16; 64];
    let _ = graph.mix_frame_stereo(&[(music_id, &impulse)], &mut out_treble);
    if out_treble[0] <= 18_000 {
        return false;
    }
    let mut nyquist = [0i16; 32];
    for (i, s) in nyquist.iter_mut().enumerate() {
        *s = if (i & 1) == 0 { 4_000 } else { -4_000 };
    }
    graph.reset_dsp_state();
    let nyq_metrics = graph.mix_frame_stereo(&[(music_id, &nyquist)], &mut out_treble);
    if nyq_metrics.peak_l <= 10_000 {
        return false;
    }

    // Mid peak boost (+12 dB): alters impulse response beyond flat unity.
    graph.set_eq(EqSettings::new(0, 12, 0));
    graph.reset_dsp_state();
    let mut out_mid = [0i16; 64];
    let _ = graph.mix_frame_stereo(&[(music_id, &impulse)], &mut out_mid);
    if out_mid[0] <= 12_000 {
        return false;
    }

    graph.set_eq(EqSettings::FLAT);
    graph.reset_dsp_state();

    // 6. Hot endpoint switching + automatic headphone spatial crossfeed.
    if graph.active_endpoint() != AudioEndpoint::BuiltInSpeaker || graph.is_crossfeed_active() {
        return false;
    }
    graph.set_active_endpoint(AudioEndpoint::HeadphoneJack);
    if graph.active_endpoint() != AudioEndpoint::HeadphoneJack || !graph.is_crossfeed_active() {
        return false;
    }

    // Feed a hard-left tone on HeadphoneJack; verify delayed right-ear spatial crossfeed bleed.
    let _ = graph.set_session_pan(music_id, -100);
    let left_burst = [12_000i16; 48];
    let mut cf_out = [0i16; 96];
    let cf_metrics = graph.mix_frame_stereo(&[(music_id, &left_burst)], &mut cf_out);
    // Before 16-sample ITD delay, right ear is silent; after delay, subtle crossfeed arrives.
    if cf_out[1] != 0 {
        return false;
    }
    if cf_metrics.peak_r == 0 || cf_metrics.peak_r >= cf_metrics.peak_l / 3 {
        return false;
    }

    graph.set_active_endpoint(AudioEndpoint::HdmiDisplayPort);
    if graph.active_endpoint() != AudioEndpoint::HdmiDisplayPort || graph.is_crossfeed_active() {
        return false;
    }
    graph.set_active_endpoint(AudioEndpoint::BluetoothA2dp);
    if graph.active_endpoint() != AudioEndpoint::BluetoothA2dp || !graph.is_crossfeed_active() {
        return false;
    }
    if graph.endpoint_switch_count() != 3 {
        return false;
    }

    true
}

#[inline]
fn isqrt_u128(n: u128) -> u64 {
    if n < 2 {
        return n as u64;
    }
    let shift = (128 - n.leading_zeros()).div_ceil(2);
    let mut x0 = 1u128 << shift;
    loop {
        let x1 = (x0 + n / x0) >> 1;
        if x1 >= x0 {
            return x0 as u64;
        }
        x0 = x1;
    }
}

/// Sub-octave `20 * log10(1 + i/8) * 100` lookup table in hundredths of a decibel (`0..=602`).
const SUB_OCTAVE_CDB: [i32; 9] = [0, 102, 194, 277, 352, 422, 486, 546, 602];

/// Lock-free-friendly pure-integer 16-bit PCM microphone capture FIFO ring buffer
/// supporting 16 kHz voice dictation and 48 kHz HD capture with RMS/dBFS metering and WAV export.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct MicCaptureRing {
    pub sample_rate: u32,
    buf: Vec<i16>,
    head: usize,
    tail: usize,
    count: usize,
    total_pushed: u64,
    total_popped: u64,
    dropped_overruns: u64,
}

#[allow(dead_code)]
impl MicCaptureRing {
    /// Creates a new mono 16-bit PCM microphone ring buffer at `sample_rate` (typically `16_000`
    /// or `48_000` Hz) with capacity for `capacity_samples` samples.
    pub fn new(sample_rate: u32, capacity_samples: usize) -> Self {
        let rate = if sample_rate == 0 {
            16_000
        } else {
            sample_rate.clamp(8_000, 192_000)
        };
        let cap = capacity_samples.max(1);
        Self {
            sample_rate: rate,
            buf: vec![0i16; cap],
            head: 0,
            tail: 0,
            count: 0,
            total_pushed: 0,
            total_popped: 0,
            dropped_overruns: 0,
        }
    }

    /// Returns the configured sample rate in Hz (`16_000` or `48_000`).
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Returns the number of unread samples currently buffered in the ring.
    pub const fn len(&self) -> usize {
        self.count
    }

    /// Returns `true` when no unread samples are buffered.
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Returns the maximum sample capacity of the ring buffer.
    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// Returns cumulative overwritten oldest samples caused by ring overruns.
    pub const fn dropped_overruns(&self) -> u64 {
        self.dropped_overruns
    }

    /// Resets read/write cursors and clears buffered samples.
    pub fn clear(&mut self) {
        self.buf.fill(0);
        self.head = 0;
        self.tail = 0;
        self.count = 0;
    }

    /// Pushes `src` PCM samples into the ring, overwriting the oldest samples on overrun.
    pub fn push_samples(&mut self, src: &[i16]) {
        let cap = self.buf.len();
        for &s in src {
            self.buf[self.tail] = s;
            self.tail += 1;
            if self.tail >= cap {
                self.tail = 0;
            }
            if self.count == cap {
                self.head += 1;
                if self.head >= cap {
                    self.head = 0;
                }
                self.dropped_overruns = self.dropped_overruns.saturating_add(1);
            } else {
                self.count += 1;
            }
            self.total_pushed = self.total_pushed.saturating_add(1);
        }
    }

    /// Pops up to `dst.len()` unread samples in strict FIFO order and returns the count copied.
    pub fn pop_samples(&mut self, dst: &mut [i16]) -> usize {
        let cap = self.buf.len();
        let take = dst.len().min(self.count);
        for slot in &mut dst[..take] {
            *slot = self.buf[self.head];
            self.head += 1;
            if self.head >= cap {
                self.head = 0;
            }
        }
        self.count -= take;
        self.total_popped = self.total_popped.saturating_add(take as u64);
        take
    }

    /// Computes pure-integer RMS amplitude (`0..=32768`) over currently buffered unread samples.
    pub fn rms_level_u16(&self) -> u16 {
        if self.count == 0 {
            return 0;
        }
        let cap = self.buf.len();
        let mut idx = self.head;
        let mut sum_sq: u128 = 0;
        for _ in 0..self.count {
            let mag = (self.buf[idx] as i32).unsigned_abs() as u128;
            sum_sq = sum_sq.saturating_add(mag * mag);
            idx += 1;
            if idx >= cap {
                idx = 0;
            }
        }
        let mean_sq = sum_sq / (self.count as u128);
        isqrt_u128(mean_sq).min(u16::MAX as u64) as u16
    }

    /// Estimates peak signal level in whole dBFS (`-96..=0 dB`) using pure-integer octave math.
    pub fn peak_level_db_approx(&self) -> i16 {
        if self.count == 0 {
            return -96;
        }
        let cap = self.buf.len();
        let mut idx = self.head;
        let mut peak: u32 = 0;
        for _ in 0..self.count {
            let mag = (self.buf[idx] as i32).unsigned_abs();
            if mag > peak {
                peak = mag;
            }
            idx += 1;
            if idx >= cap {
                idx = 0;
            }
        }
        if peak == 0 {
            return -96;
        }
        if peak >= 32_767 {
            return 0;
        }
        let msb = 31 - peak.leading_zeros();
        let base = 1u32 << msb;
        let rem = peak - base;
        let frac_q8 = if msb >= 8 {
            rem >> (msb - 8)
        } else {
            rem << (8 - msb)
        };
        let oct_idx = ((frac_q8 >> 5) as usize).min(7);
        let sub_rem = (frac_q8 & 31) as i32;
        let cdb_lo = SUB_OCTAVE_CDB[oct_idx];
        let cdb_hi = SUB_OCTAVE_CDB[oct_idx + 1];
        let frac_cdb = cdb_lo + ((cdb_hi - cdb_lo) * sub_rem) / 32;
        let below_fs_cdb = (15 - msb as i32) * 602 - frac_cdb;
        let db = -((below_fs_cdb + 50) / 100);
        db.clamp(-96, 0) as i16
    }

    /// Encodes all currently buffered unread samples into a canonical 44-byte header
    /// mono 16-bit PCM `RIFF/WAVE` byte buffer for Voice Memos and Dictation.
    pub fn encode_capture_wav(&self) -> Vec<u8> {
        let data_bytes = (self.count.saturating_mul(2)) as u32;
        let chunk_size = 36u32.saturating_add(data_bytes);
        let channels: u16 = 1;
        let block_align: u16 = channels * 2;
        let byte_rate: u32 = self.sample_rate.saturating_mul(block_align as u32);

        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&chunk_size.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&self.sample_rate.to_le_bytes());
        wav.extend_from_slice(&byte_rate.to_le_bytes());
        wav.extend_from_slice(&block_align.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());

        let cap = self.buf.len();
        let mut idx = self.head;
        for _ in 0..self.count {
            wav.extend_from_slice(&self.buf[idx].to_le_bytes());
            idx += 1;
            if idx >= cap {
                idx = 0;
            }
        }
        wav
    }
}

/// WMOS v76.0.0 CoreAudio multi-sink dynamic routing, crossfade ramp, and MicCaptureRing self-test.
#[allow(dead_code)]
pub fn audio_route_v76_selftest() -> bool {
    // 1. Endpoint catalogue must include all 5 sinks including UsbAudio and BluetoothA2dp.
    let endpoints = CoreAudioGraph::list_available_endpoints();
    if endpoints.len() != 5
        || !endpoints.contains(&AudioEndpoint::BuiltInSpeaker)
        || !endpoints.contains(&AudioEndpoint::HeadphoneJack)
        || !endpoints.contains(&AudioEndpoint::HdmiDisplayPort)
        || !endpoints.contains(&AudioEndpoint::UsbAudio)
        || !endpoints.contains(&AudioEndpoint::BluetoothA2dp)
    {
        return false;
    }

    // 2. Dynamic hot_switch_endpoint preserves sessions, configures crossfeed, and applies smooth ramp.
    let mut graph = CoreAudioGraph::new();
    let Some(media_id) = graph.create_session("Music", AudioRole::Media) else {
        return false;
    };
    let Some(sys_id) = graph.create_session("VoiceMemos", AudioRole::System) else {
        return false;
    };

    let ramp_hp = graph.hot_switch_endpoint(AudioEndpoint::HeadphoneJack);
    if ramp_hp != CROSSFADE_RAMP_WIRED_SAMPLES
        || graph.session_count() != 2
        || graph.session(media_id).is_none()
        || graph.session(sys_id).is_none()
        || !graph.is_crossfeed_active()
        || graph.endpoint_switch_count() != 1
        || graph.crossfade_remaining_samples() != ramp_hp
    {
        return false;
    }

    // Mix 64 frames across the crossfade ramp and verify smooth fade-in from near-zero to steady amplitude.
    let steady = [10_000i16; 64];
    let mut mixed = [0i16; 128];
    let metrics = graph.mix_frame_stereo(&[(media_id, &steady)], &mut mixed);
    if graph.crossfade_remaining_samples() != 0 || metrics.clipped_prevented != 0 {
        return false;
    }
    let first_sample = mixed[0].abs();
    let mid_sample = mixed[64].abs();
    let last_sample = mixed[126].abs();
    if !(first_sample > 0 && first_sample < 400 && mid_sample > first_sample && last_sample > mid_sample)
    {
        return false;
    }

    // Hot-switch to USB Audio DAC (crossfeed off) and Bluetooth A2DP (crossfeed on).
    let ramp_usb = graph.hot_switch_endpoint(AudioEndpoint::UsbAudio);
    if ramp_usb != CROSSFADE_RAMP_DIGITAL_SAMPLES
        || graph.is_crossfeed_active()
        || graph.endpoint_switch_count() != 2
    {
        return false;
    }
    let ramp_bt = graph.hot_switch_endpoint(AudioEndpoint::BluetoothA2dp);
    if ramp_bt != CROSSFADE_RAMP_DIGITAL_SAMPLES
        || !graph.is_crossfeed_active()
        || graph.endpoint_switch_count() != 3
        || graph.previous_endpoint() != AudioEndpoint::UsbAudio
    {
        return false;
    }
    // Redundant switch to the already-active endpoint is a clean no-op.
    if graph.hot_switch_endpoint(AudioEndpoint::BluetoothA2dp) != 0
        || graph.endpoint_switch_count() != 3
    {
        return false;
    }

    // 3. MicCaptureRing 16 kHz / 48 kHz push/pop, RMS, dBFS, overrun, and RIFF/WAVE round-trip.
    let mut mic16 = MicCaptureRing::new(16_000, 256);
    let mic48 = MicCaptureRing::new(48_000, 256);
    if mic16.sample_rate() != 16_000
        || mic48.sample_rate() != 48_000
        || mic16.rms_level_u16() != 0
        || mic16.peak_level_db_approx() != -96
    {
        return false;
    }

    let mut half_scale_wave = [0i16; 128];
    for (i, s) in half_scale_wave.iter_mut().enumerate() {
        *s = if (i & 1) == 0 { 16_384 } else { -16_384 };
    }
    mic16.push_samples(&half_scale_wave);
    if mic16.len() != 128
        || mic16.rms_level_u16() != 16_384
        || mic16.peak_level_db_approx() != -6
    {
        return false;
    }

    let wav = mic16.encode_capture_wav();
    let expected_data_bytes = 128u32 * 2;
    if wav.len() != 44 + expected_data_bytes as usize
        || &wav[0..4] != b"RIFF"
        || &wav[8..12] != b"WAVE"
        || &wav[12..16] != b"fmt "
        || &wav[36..40] != b"data"
    {
        return false;
    }
    let wav_rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
    let wav_data = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
    let first_wav_sample = i16::from_le_bytes([wav[44], wav[45]]);
    let second_wav_sample = i16::from_le_bytes([wav[46], wav[47]]);
    if wav_rate != 16_000
        || wav_data != expected_data_bytes
        || first_wav_sample != 16_384
        || second_wav_sample != -16_384
    {
        return false;
    }

    let mut popped = [0i16; 64];
    if mic16.pop_samples(&mut popped) != 64 || mic16.len() != 64 {
        return false;
    }
    if popped[0] != 16_384 || popped[1] != -16_384 {
        return false;
    }

    // Verify FIFO ring wrap-around and overrun accounting.
    let mut ramp_in = [0i16; 300];
    for (i, s) in ramp_in.iter_mut().enumerate() {
        *s = (i as i16) + 1;
    }
    mic16.push_samples(&ramp_in);
    if mic16.len() != 256 || mic16.dropped_overruns() != 108 {
        return false;
    }
    let mut head_check = [0i16; 4];
    if mic16.pop_samples(&mut head_check) != 4 || head_check != [45, 46, 47, 48] {
        return false;
    }

    true
}
