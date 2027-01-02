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
    /// Ergonomic alias for `BuiltInSpeaker`.
    #[allow(non_upper_case_globals)]
    pub const BuiltinSpeaker: Self = Self::BuiltInSpeaker;

    /// Ergonomic alias for `HeadphoneJack`.
    #[allow(non_upper_case_globals)]
    pub const Headphones: Self = Self::HeadphoneJack;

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
    jack_plugged: bool,
    usb_bt_locked: bool,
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
            jack_plugged: false,
            usb_bt_locked: false,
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

    /// Locks or unlocks user USB/Bluetooth endpoint preference against 3.5mm jack transitions.
    pub fn set_usb_bt_locked(&mut self, locked: bool) {
        self.usb_bt_locked = locked;
    }

    /// Returns whether USB/Bluetooth endpoint routing is locked against automatic jack-sense reverts.
    pub const fn is_usb_bt_locked(&self) -> bool {
        self.usb_bt_locked
    }

    /// Returns the last 3.5mm jack presence state observed by [`Self::handle_jack_sense_transition`].
    pub const fn is_jack_plugged(&self) -> bool {
        self.jack_plugged
    }

    /// Handles a 3.5mm headphone jack presence transition (`Presence Detect = 1` when `plugged`):
    /// automatically hot-switches with a smooth pure-integer crossfade to `AudioEndpoint::Headphones`
    /// (`HeadphoneJack`) upon insertion, and reverts cleanly to `AudioEndpoint::BuiltinSpeaker`
    /// (`BuiltInSpeaker`) upon removal unless the user routed or locked USB Audio / Bluetooth A2DP.
    pub fn handle_jack_sense_transition(&mut self, plugged: bool) -> AudioEndpoint {
        self.jack_plugged = plugged;
        let on_usb_or_bt = matches!(
            self.endpoint,
            AudioEndpoint::UsbAudio | AudioEndpoint::BluetoothA2dp
        );
        if plugged {
            if !(self.usb_bt_locked && on_usb_or_bt) {
                let _ = self.hot_switch_endpoint(AudioEndpoint::Headphones);
            }
        } else if !self.usb_bt_locked && !on_usb_or_bt && self.endpoint == AudioEndpoint::Headphones
        {
            let _ = self.hot_switch_endpoint(AudioEndpoint::BuiltinSpeaker);
        }
        self.endpoint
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

/// WMOS v92.0.0 CoreAudio multi-sink dynamic routing, crossfade ramp, and MicCaptureRing self-test.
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

// ============================================================================
// USB Audio Class (UAC 1.0 / 2.0) 1ms Isochronous Packetizer &
// Pure-Integer Bluetooth A2DP SBC Encoder + AVDTP RTP Media Packetizer
// ============================================================================

/// Number of PCM frames per 1 ms USB Full-Speed / High-Speed isochronous audio packet at 48 kHz.
#[allow(dead_code)]
pub const UAC_48K_FRAMES_PER_MS: usize = 48;

/// Maximum bounded ring capacity in 1 ms packets for [`UsbAudioIsocPacketizer`].
#[allow(dead_code)]
pub const UAC_MAX_RING_PACKETS: usize = 256;

/// Bounded FIFO ring packetizer slicing 48 kHz 16-bit PCM into exact 1 ms USB Audio Class
/// (UAC 1.0 / 2.0) little-endian S16LE isochronous microframe payloads (`48 * ch * 2` bytes/ms).
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct UsbAudioIsocPacketizer {
    channels: usize,
    ring: Vec<i16>,
    head: usize,
    tail: usize,
    count: usize,
}

#[allow(dead_code)]
impl UsbAudioIsocPacketizer {
    /// Creates a bounded UAC 48 kHz S16LE isochronous packetizer for `channels` (`1..=8`).
    pub fn new(channels: u8, max_packets: usize) -> Self {
        let ch = (channels.clamp(1, 8)) as usize;
        let cap_pkts = max_packets.clamp(1, UAC_MAX_RING_PACKETS);
        let cap_samples = UAC_48K_FRAMES_PER_MS * ch * cap_pkts;
        Self {
            channels: ch,
            ring: vec![0i16; cap_samples],
            head: 0,
            tail: 0,
            count: 0,
        }
    }

    /// Pushes interleaved 48 kHz 16-bit PCM samples into the bounded FIFO ring,
    /// advancing the head by whole frames on overrun so channel alignment never shifts.
    pub fn push_pcm(&mut self, samples: &[i16]) {
        let cap = self.ring.len();
        let aligned_len = (samples.len() / self.channels) * self.channels;
        for &s in &samples[..aligned_len] {
            self.ring[self.tail] = s;
            self.tail += 1;
            if self.tail >= cap {
                self.tail = 0;
            }
            if self.count == cap {
                self.head += 1;
                if self.head >= cap {
                    self.head = 0;
                }
            } else {
                self.count += 1;
            }
        }
    }

    /// Drains all complete 1 ms (`48 * ch * 2` byte) little-endian S16LE packets currently buffered.
    pub fn drain_ready_packets(&mut self, out: &mut Vec<Vec<u8>>) {
        let samples_per_pkt = UAC_48K_FRAMES_PER_MS * self.channels;
        let bytes_per_pkt = samples_per_pkt * 2;
        let cap = self.ring.len();
        while self.count >= samples_per_pkt {
            let mut pkt = Vec::with_capacity(bytes_per_pkt);
            for _ in 0..samples_per_pkt {
                let s = self.ring[self.head];
                self.head += 1;
                if self.head >= cap {
                    self.head = 0;
                }
                pkt.extend_from_slice(&s.to_le_bytes());
            }
            self.count -= samples_per_pkt;
            out.push(pkt);
        }
    }

    /// Flushes any remaining sub-millisecond tail zero-padded to an exact 1 ms packet.
    pub fn flush_tail_padded(&mut self, out: &mut Vec<Vec<u8>>) {
        if self.count == 0 {
            return;
        }
        let samples_per_pkt = UAC_48K_FRAMES_PER_MS * self.channels;
        let bytes_per_pkt = samples_per_pkt * 2;
        let cap = self.ring.len();
        let valid = self.count.min(samples_per_pkt);
        let mut pkt = Vec::with_capacity(bytes_per_pkt);
        for _ in 0..valid {
            let s = self.ring[self.head];
            self.head += 1;
            if self.head >= cap {
                self.head = 0;
            }
            pkt.extend_from_slice(&s.to_le_bytes());
        }
        for _ in valid..samples_per_pkt {
            pkt.extend_from_slice(&0i16.to_le_bytes());
        }
        self.count = 0;
        self.head = 0;
        self.tail = 0;
        out.push(pkt);
    }
}

/// Slices 48 kHz 16-bit interleaved PCM into exact `1 ms` USB Audio Class (UAC 1.0 / 2.0)
/// isochronous packets (`48 frames * ch * 2` bytes, `192 bytes/ms` for stereo S16LE) using
/// bounded ring buffering.
#[allow(dead_code)]
pub fn pack_usb_audio_isoc_packets(
    pcm_interleaved_48k: &[i16],
    channels: u8,
) -> Vec<Vec<u8>> {
    if pcm_interleaved_48k.is_empty() || channels == 0 {
        return Vec::new();
    }
    let ch = (channels.clamp(1, 8)) as usize;
    let aligned_samples = (pcm_interleaved_48k.len() / ch) * ch;
    if aligned_samples == 0 {
        return Vec::new();
    }
    let samples_per_pkt = UAC_48K_FRAMES_PER_MS * ch;
    let est_pkts = aligned_samples.div_ceil(samples_per_pkt);
    let mut out = Vec::with_capacity(est_pkts);
    let mut ring = UsbAudioIsocPacketizer::new(channels, 64);
    let chunk_samples = samples_per_pkt * 32;
    let mut offset = 0usize;
    while offset < aligned_samples {
        let end = (offset + chunk_samples).min(aligned_samples);
        ring.push_pcm(&pcm_interleaved_48k[offset..end]);
        ring.drain_ready_packets(&mut out);
        offset = end;
    }
    ring.flush_tail_padded(&mut out);
    out
}

/// Bluetooth A2DP SBC frame syncword (`0x9C`).
#[allow(dead_code)]
pub const SBC_SYNCWORD: u8 = 0x9C;

/// Quarter-wave `cos(m * pi / 16)` lookup table in Q14 (`16384` = unity, zero floating-point).
const SBC_COS_PI16_Q14: [i32; 9] = [
    16_384, 16_069, 15_137, 13_623, 11_585, 9_102, 6_270, 3_196, 0,
];

/// Exact 80-tap symmetric 8-subband SBC analysis prototype low-pass filter in Q15.
const SBC_PROTO_8_Q15: [i32; 80] = [
    0, -5, -12, -21, -31, -39, -42, -36, -20, 8, 47, 95, 146, 193, 229, 245, 234, 189, 107, -10,
    -158, -325, -497, -656, -781, -853, -853, -768, -590, -315, 52, 501, 1_013, 1_564, 2_125,
    2_666, 3_157, 3_571, 3_884, 4_079, 4_145, 4_079, 3_884, 3_571, 3_157, 2_666, 2_125, 1_564,
    1_013, 501, 52, -315, -590, -768, -853, -853, -781, -656, -497, -325, -158, -10, 107, 189,
    234, 245, 229, 193, 146, 95, 47, 8, -20, -36, -42, -39, -31, -21, -12, -5,
];

/// Bluetooth A2DP SBC 48 kHz 8-subband Loudness allocation offset table (A2DP Spec Table 12.6).
const SBC_LOUDNESS_OFFSET_48K: [i32; 8] = [-2, 0, 0, 0, 0, 0, 0, 1];

#[inline]
const fn sbc_cos_q14(sb: usize, k: usize) -> i32 {
    let factor = ((2 * sb + 1) as isize) * ((k as isize) - 4);
    let m = (factor.rem_euclid(32)) as usize;
    if m <= 8 {
        SBC_COS_PI16_Q14[m]
    } else if m <= 16 {
        -SBC_COS_PI16_Q14[16 - m]
    } else if m <= 24 {
        -SBC_COS_PI16_Q14[m - 16]
    } else {
        SBC_COS_PI16_Q14[32 - m]
    }
}

/// Computes the exact Bluetooth A2DP SBC CRC-8 (`poly = 0x1D`, `init = 0x0F`, MSB-first)
/// over protected header + scale-factor bytes (`[header[1], header[2], scale_factors[0..8]]`).
#[allow(dead_code)]
pub fn sbc_crc8(data: &[u8]) -> u8 {
    let mut crc: u8 = 0x0F;
    for &byte in data {
        let mut x = crc ^ byte;
        for _ in 0..8 {
            if (x & 0x80) != 0 {
                x = (x << 1) ^ 0x1D;
            } else {
                x <<= 1;
            }
        }
        crc = x;
    }
    crc
}

/// Allocates exact `bitpool` (`2..=53`) bits across 8 subbands for one channel using
/// SBC Loudness bit-need priorities so every active subband receives `2..=16` bits and
/// `sum(bits) == bitpool`.
fn allocate_sbc_loudness_bits(scale_factors: &[u8; 8], bitpool: u8) -> [u8; 8] {
    let mut bitneed = [0i32; 8];
    let mut max_bn = -32i32;
    for sb in 0..8 {
        let sf = scale_factors[sb];
        let bn = if sf == 0 {
            -5
        } else {
            let v = (sf as i32) - SBC_LOUDNESS_OFFSET_48K[sb];
            if v > 0 { v / 2 } else { v }
        };
        bitneed[sb] = bn;
        if bn > max_bn {
            max_bn = bn;
        }
    }

    // Order subbands by descending bitneed (tie-breaking by lower subband index).
    let mut order = [0usize, 1, 2, 3, 4, 5, 6, 7];
    for i in 0..8 {
        for j in (i + 1)..8 {
            if bitneed[order[j]] > bitneed[order[i]]
                || (bitneed[order[j]] == bitneed[order[i]] && order[j] < order[i])
            {
                order.swap(i, j);
            }
        }
    }

    // Standard bitslice descent while total stays within bitpool and caps below 15
    // so remaining single-bit adjustments never get stranded across 0-bit subbands.
    let target = bitpool.clamp(2, 53) as i32;
    let mut bits = [0u8; 8];
    let mut best_slice = max_bn + 1;
    let mut slice = max_bn - 1;
    while slice >= -16 {
        let mut sum = 0i32;
        for sb in 0..8 {
            let d = bitneed[sb] - slice;
            if d >= 2 {
                sum += d.min(15);
            }
        }
        if sum <= target {
            best_slice = slice;
            slice -= 1;
        } else {
            break;
        }
    }

    let mut used = 0i32;
    for sb in 0..8 {
        let d = bitneed[sb] - best_slice;
        if d >= 2 {
            let b = d.min(15) as u8;
            bits[sb] = b;
            used += b as i32;
        }
    }

    let mut rem = target - used;
    // Wake inactive subbands (0 -> 2 bits) in descending bitneed order while >= 2 bits remain.
    for &sb in &order {
        if rem >= 2 && bits[sb] == 0 {
            bits[sb] = 2;
            rem -= 2;
        }
    }
    // Distribute any remaining bits round-robin across active subbands up to 16 bits.
    while rem > 0 {
        let mut progressed = false;
        for &sb in &order {
            if rem == 0 {
                break;
            }
            if bits[sb] >= 2 && bits[sb] < 16 {
                bits[sb] += 1;
                rem -= 1;
                progressed = true;
            } else if rem >= 2 && bits[sb] == 0 {
                bits[sb] = 2;
                rem -= 2;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    bits
}

/// Encodes 128 stereo 48 kHz 16-bit PCM frames (`256` interleaved `i16` samples) into a
/// pure-integer Bluetooth A2DP SBC frame (`0x9C` syncword, 48 kHz, 16 blocks, Stereo,
/// Loudness allocation, 8 subbands, `bitpool` clamped to `2..=53`, exact SBC CRC-8).
#[allow(dead_code)]
pub fn encode_a2dp_sbc_frame(pcm_stereo_128: &[i16], bitpool: u8) -> Vec<u8> {
    let bp = bitpool.clamp(2, 53);
    let audio_bytes = (16 * 2 * (bp as usize) + 7) / 8;
    let total_len = 4 + 8 + audio_bytes;

    // 1. Run pure-integer 80-tap PQMF 8-subband analysis filterbank across 16 blocks x 2 channels.
    let mut x_hist = [[0i32; 80]; 2];
    let mut sb_samples = [[[0i32; 8]; 2]; 16];

    for blk in 0..16 {
        for ch in 0..2 {
            // Shift history right by 8 samples and insert 8 new PCM samples in reverse order.
            for idx in (8..80).rev() {
                x_hist[ch][idx] = x_hist[ch][idx - 8];
            }
            for s in 0..8 {
                let frame_idx = blk * 8 + s;
                let pcm_idx = frame_idx * 2 + ch;
                let sample = if pcm_idx < pcm_stereo_128.len() {
                    pcm_stereo_128[pcm_idx] as i32
                } else {
                    0
                };
                x_hist[ch][7 - s] = sample;
            }

            let mut y = [0i64; 16];
            for k in 0..16 {
                let mut acc = 0i64;
                let mut tap = k;
                while tap < 80 {
                    acc += ((x_hist[ch][tap] as i64) * (SBC_PROTO_8_Q15[tap] as i64)) >> 15;
                    tap += 16;
                }
                y[k] = acc;
            }

            for sb in 0..8 {
                let mut sum_q14 = 0i64;
                for (k, &yk) in y.iter().enumerate() {
                    sum_q14 += yk * (sbc_cos_q14(sb, k) as i64);
                }
                sb_samples[blk][ch][sb] =
                    ((sum_q14 + 4_096) >> 13).clamp(-32_767, 32_767) as i32;
            }
        }
    }

    // 2. Compute 4-bit scale factors per (channel, subband) and pack into 8 bytes.
    let mut scale_factors = [[0u8; 8]; 2];
    for ch in 0..2 {
        for sb in 0..8 {
            let mut max_abs = 0u32;
            for blk_row in &sb_samples {
                let mag = blk_row[ch][sb].unsigned_abs();
                if mag > max_abs {
                    max_abs = mag;
                }
            }
            scale_factors[ch][sb] = if max_abs < 2 {
                0
            } else {
                (31 - max_abs.leading_zeros()).min(15) as u8
            };
        }
    }

    let mut sf_bytes = [0u8; 8];
    for ch in 0..2 {
        for pair in 0..4 {
            let hi = scale_factors[ch][pair * 2] & 0x0F;
            let lo = scale_factors[ch][pair * 2 + 1] & 0x0F;
            sf_bytes[ch * 4 + pair] = (hi << 4) | lo;
        }
    }

    // 3. Header byte 1: sampling_freq=0b11 (48kHz), blocks=0b11 (16), mode=0b10 (Stereo),
    //    allocation=0 (Loudness), subbands=1 (8) -> 0xF9.
    let hdr1: u8 = (0b11 << 6) | (0b11 << 4) | (0b10 << 2) | 0x01;
    let mut crc_input = [0u8; 10];
    crc_input[0] = hdr1;
    crc_input[1] = bp;
    crc_input[2..10].copy_from_slice(&sf_bytes);
    let crc = sbc_crc8(&crc_input);

    let mut frame = Vec::with_capacity(total_len);
    frame.push(SBC_SYNCWORD);
    frame.push(hdr1);
    frame.push(bp);
    frame.push(crc);
    frame.extend_from_slice(&sf_bytes);

    // 4. Loudness bit allocation and MSB-first quantized subband sample packing.
    let bits_ch0 = allocate_sbc_loudness_bits(&scale_factors[0], bp);
    let bits_ch1 = allocate_sbc_loudness_bits(&scale_factors[1], bp);
    let bits = [bits_ch0, bits_ch1];

    let mut bit_acc: u32 = 0;
    let mut bit_cnt: u8 = 0;
    for blk_row in &sb_samples {
        for ch in 0..2 {
            for sb in 0..8 {
                let nb = bits[ch][sb];
                if nb == 0 {
                    continue;
                }
                let sf = scale_factors[ch][sb] as u32;
                let full_scale = 1i64 << (sf + 1);
                let levels = ((1u32 << nb) - 1) as i64;
                let s = (blk_row[ch][sb] as i64).clamp(-full_scale, full_scale - 1);
                let q = (((s + full_scale) * levels) >> (sf + 2)).clamp(0, levels) as u32;

                bit_acc = (bit_acc << nb) | (q & ((1u32 << nb) - 1));
                bit_cnt += nb;
                while bit_cnt >= 8 {
                    bit_cnt -= 8;
                    frame.push(((bit_acc >> bit_cnt) & 0xFF) as u8);
                }
            }
        }
    }
    if bit_cnt > 0 {
        frame.push(((bit_acc << (8 - bit_cnt)) & 0xFF) as u8);
    }

    frame
}

/// Wraps up to 15 SBC audio frames into a Bluetooth AVDTP Media Packet consisting of a
/// 12-byte RFC 3550 RTP header (`V = 2`, `PT = 96`) + 1-byte A2DP SBC Media Payload Header
/// (`num_frames`) followed by the concatenated SBC frames.
#[allow(dead_code)]
pub fn wrap_avdtp_rtp_sbc_packet(
    seq: u16,
    timestamp: u32,
    sbc_frames: &[Vec<u8>],
) -> Vec<u8> {
    let count = sbc_frames.len().min(15);
    let payload_bytes: usize = sbc_frames[..count].iter().map(Vec::len).sum();
    let mut pkt = Vec::with_capacity(13 + payload_bytes);

    // 12-byte RTP Header: V=2 (0x80), M=0 | PT=96 (0x60), seq (BE), timestamp (BE), SSRC (BE).
    pkt.push(0x80);
    pkt.push(96);
    pkt.extend_from_slice(&seq.to_be_bytes());
    pkt.extend_from_slice(&timestamp.to_be_bytes());
    pkt.extend_from_slice(&0x574D_4F53u32.to_be_bytes());

    // 1-byte A2DP SBC Media Payload Header (F=0, S=0, L=0, num_frames in bits 3:0).
    pkt.push(count as u8);

    for f in &sbc_frames[..count] {
        pkt.extend_from_slice(f);
    }
    pkt
}

/// WMOS v92.0.0 deterministic self-test verifying the HDA Codec Quirk Matrix & EAPD CORB verbs,
/// 3.5mm Headphone Jack-Sense crossfade routing, UAC 48 kHz 192 B/ms isochronous packetizer,
/// and pure-integer Bluetooth A2DP SBC encoder + AVDTP RTP media packetizer.
#[allow(dead_code)]
pub fn hda_codec_a2dp_v78_selftest() -> bool {
    use crate::drivers::audio::{
        HDA_UNSOL_JACK_TAG, build_hda_unmute_verb_sequence, encode_hda_corb_verb,
        is_headphone_jack_plugged, lookup_hda_codec_profile, parse_hda_pin_sense,
        parse_hda_unsol_jack_event, simulate_or_poll_jack_sense,
    };

    // 1. Verify Realtek / Cirrus / Conexant / QEMU / Intel-AMD HDMI HDA Codec Quirk Matrix & EAPD verbs.
    let Some(alc256) = lookup_hda_codec_profile(0x10EC_0256) else {
        return false;
    };
    let Some(alc269) = lookup_hda_codec_profile(0x10EC_0269) else {
        return false;
    };
    let Some(alc295) = lookup_hda_codec_profile(0x10EC_0295) else {
        return false;
    };
    let Some(alc897) = lookup_hda_codec_profile(0x10EC_0897) else {
        return false;
    };
    let Some(alc1220) = lookup_hda_codec_profile(0x10EC_1220) else {
        return false;
    };
    if lookup_hda_codec_profile(0x1013_8409).is_none()
        || lookup_hda_codec_profile(0x14F1_510F).is_none()
        || lookup_hda_codec_profile(0x1AF4_0022).is_none()
        || lookup_hda_codec_profile(0x1AF4_0010).is_none()
        || lookup_hda_codec_profile(0x8086_280B).is_none()
        || lookup_hda_codec_profile(0x1002_AA01).is_none()
        || lookup_hda_codec_profile(0xFFFF_FFFF).is_some()
    {
        return false;
    }

    if alc256.pin_speaker_nid != 0x14
        || alc256.pin_hp_nid != 0x21
        || !alc256.needs_eapd
        || alc269.pin_speaker_nid != 0x14
        || alc269.pin_hp_nid != 0x15
        || !alc269.needs_eapd
        || alc295.pin_speaker_nid != 0x17
        || alc295.pin_hp_nid != 0x21
        || !alc295.needs_eapd
        || alc897.pin_speaker_nid != 0x14
        || alc897.pin_hp_nid != 0x1B
        || !alc897.needs_eapd
        || alc1220.pin_speaker_nid != 0x14
        || alc1220.pin_hp_nid != 0x1B
        || !alc1220.needs_eapd
    {
        return false;
    }

    let spk_verbs = build_hda_unmute_verb_sequence(0, &alc256, false);
    if !spk_verbs.contains(&encode_hda_corb_verb(0, 0x01, 0x70500))
        || !spk_verbs.contains(&encode_hda_corb_verb(0, 0x02, 0x70500))
        || !spk_verbs.contains(&encode_hda_corb_verb(0, 0x14, 0x70500))
        || !spk_verbs.contains(&encode_hda_corb_verb(0, 0x14, 0x70C02))
        || !spk_verbs.contains(&encode_hda_corb_verb(0, 0x14, 0x70740))
        || !spk_verbs.contains(&encode_hda_corb_verb(0, 0x14, 0x3B07F))
        || !spk_verbs.contains(&encode_hda_corb_verb(0, 0x21, 0x70881))
    {
        return false;
    }

    let hp_verbs = build_hda_unmute_verb_sequence(2, &alc256, true);
    if !hp_verbs.contains(&encode_hda_corb_verb(2, 0x01, 0x70500))
        || !hp_verbs.contains(&encode_hda_corb_verb(2, 0x14, 0x70700))
        || !hp_verbs.contains(&encode_hda_corb_verb(2, 0x03, 0x70500))
        || !hp_verbs.contains(&encode_hda_corb_verb(2, 0x21, 0x70C02))
        || !hp_verbs.contains(&encode_hda_corb_verb(2, 0x21, 0x707C0))
        || !hp_verbs.contains(&encode_hda_corb_verb(2, 0x21, 0x3B07F))
        || !hp_verbs.contains(&encode_hda_corb_verb(2, 0x21, 0x70881))
    {
        return false;
    }

    // 2. Verify Headphone Jack-Sense state machine & CoreAudio smooth crossfade routing.
    if !parse_hda_pin_sense(0x8000_0000)
        || parse_hda_pin_sense(0x7FFF_FFFF)
        || parse_hda_pin_sense(0x0000_0000)
    {
        return false;
    }
    if parse_hda_unsol_jack_event((0x01 << 26) | 1, 0x10, HDA_UNSOL_JACK_TAG) != Some(true)
        || parse_hda_unsol_jack_event(0x01 << 26, 0x10, HDA_UNSOL_JACK_TAG) != Some(false)
        || parse_hda_unsol_jack_event((0x01 << 26) | 1, 0x00, HDA_UNSOL_JACK_TAG).is_some()
    {
        return false;
    }

    let saved_jack = is_headphone_jack_plugged();
    let mut graph = CoreAudioGraph::new();
    let Some(sid) = graph.create_session("Player", AudioRole::Media) else {
        return false;
    };

    let plugged = simulate_or_poll_jack_sense(Some(0x8000_0000));
    if !plugged || !is_headphone_jack_plugged() {
        let _ = simulate_or_poll_jack_sense(Some(if saved_jack { 0x8000_0000 } else { 0 }));
        return false;
    }
    let routed_hp = graph.handle_jack_sense_transition(plugged);
    if routed_hp != AudioEndpoint::Headphones
        || graph.active_endpoint() != AudioEndpoint::Headphones
        || graph.crossfade_remaining_samples() != CROSSFADE_RAMP_WIRED_SAMPLES
        || !graph.is_crossfeed_active()
    {
        let _ = simulate_or_poll_jack_sense(Some(if saved_jack { 0x8000_0000 } else { 0 }));
        return false;
    }

    let tone = [9_000i16; 64];
    let mut mixed_out = [0i16; 128];
    let _ = graph.mix_frame_stereo(&[(sid, &tone)], &mut mixed_out);
    if graph.crossfade_remaining_samples() != 0 || mixed_out[126].abs() <= mixed_out[0].abs() {
        let _ = simulate_or_poll_jack_sense(Some(if saved_jack { 0x8000_0000 } else { 0 }));
        return false;
    }

    let unplugged = simulate_or_poll_jack_sense(Some(0x0000_0000));
    if unplugged || is_headphone_jack_plugged() {
        let _ = simulate_or_poll_jack_sense(Some(if saved_jack { 0x8000_0000 } else { 0 }));
        return false;
    }
    let routed_spk = graph.handle_jack_sense_transition(unplugged);
    if routed_spk != AudioEndpoint::BuiltinSpeaker
        || graph.active_endpoint() != AudioEndpoint::BuiltinSpeaker
        || graph.crossfade_remaining_samples() != CROSSFADE_RAMP_WIRED_SAMPLES
    {
        let _ = simulate_or_poll_jack_sense(Some(if saved_jack { 0x8000_0000 } else { 0 }));
        return false;
    }

    // Verify user-selected Bluetooth A2DP / USB Audio is preserved across 3.5mm unplug polls.
    let _ = graph.hot_switch_endpoint(AudioEndpoint::BluetoothA2dp);
    if graph.handle_jack_sense_transition(false) != AudioEndpoint::BluetoothA2dp {
        let _ = simulate_or_poll_jack_sense(Some(if saved_jack { 0x8000_0000 } else { 0 }));
        return false;
    }
    let _ = simulate_or_poll_jack_sense(Some(if saved_jack { 0x8000_0000 } else { 0 }));

    // 3. Verify UAC 48 kHz 192 B/ms isochronous packetization.
    let mut pcm_10ms = Vec::with_capacity(480 * 2);
    for i in 0..480 {
        let v = (((i as i32) * 137) % 16_000 - 8_000) as i16;
        pcm_10ms.push(v);
        pcm_10ms.push(-v);
    }
    let uac_pkts = pack_usb_audio_isoc_packets(&pcm_10ms, 2);
    if uac_pkts.len() != 10 || uac_pkts.iter().any(|p| p.len() != 192) {
        return false;
    }
    let s0_l = i16::from_le_bytes([uac_pkts[0][0], uac_pkts[0][1]]);
    let s0_r = i16::from_le_bytes([uac_pkts[0][2], uac_pkts[0][3]]);
    if s0_l != pcm_10ms[0] || s0_r != pcm_10ms[1] {
        return false;
    }

    // 4. Verify pure-integer Bluetooth A2DP SBC frame encoder & AVDTP RTP packetizer.
    let mut sbc_pcm = [0i16; 256];
    for f in 0..128 {
        let tri = if (f & 16) == 0 {
            ((f & 15) as i16) * 1_500 - 11_000
        } else {
            11_000 - ((f & 15) as i16) * 1_500
        };
        sbc_pcm[f * 2] = tri;
        sbc_pcm[f * 2 + 1] = -tri / 2;
    }

    let bp: u8 = 35;
    let sbc_frame = encode_a2dp_sbc_frame(&sbc_pcm, bp);
    let sbc_frame_dup = encode_a2dp_sbc_frame(&sbc_pcm, bp);
    let expected_sbc_len = 4 + (4 * 8 * 2) / 8 + ((16 * 2 * (bp as usize) + 7) / 8);
    if sbc_frame.len() != expected_sbc_len
        || sbc_frame != sbc_frame_dup
        || sbc_frame[0] != SBC_SYNCWORD
        || sbc_frame[1] != 0xF9
        || sbc_frame[2] != bp
    {
        return false;
    }

    let mut crc_check_buf = [0u8; 10];
    crc_check_buf[0] = sbc_frame[1];
    crc_check_buf[1] = sbc_frame[2];
    crc_check_buf[2..10].copy_from_slice(&sbc_frame[4..12]);
    if sbc_crc8(&crc_check_buf) != sbc_frame[3] {
        return false;
    }

    let bp_max: u8 = 53;
    let sbc_hi = encode_a2dp_sbc_frame(&sbc_pcm, bp_max);
    let expected_hi_len = 4 + (4 * 8 * 2) / 8 + ((16 * 2 * (bp_max as usize) + 7) / 8);
    if sbc_hi.len() != expected_hi_len || sbc_hi[0] != SBC_SYNCWORD || sbc_hi[2] != bp_max {
        return false;
    }

    let avdtp = wrap_avdtp_rtp_sbc_packet(
        0x2A4B,
        0x0003_C000,
        &[sbc_frame.clone(), sbc_hi.clone()],
    );
    if avdtp.len() != 13 + sbc_frame.len() + sbc_hi.len()
        || avdtp[0] != 0x80
        || (avdtp[1] & 0x7F) != 96
        || u16::from_be_bytes([avdtp[2], avdtp[3]]) != 0x2A4B
        || u32::from_be_bytes([avdtp[4], avdtp[5], avdtp[6], avdtp[7]]) != 0x0003_C000
        || avdtp[12] != 2
        || avdtp[13] != SBC_SYNCWORD
    {
        return false;
    }

    crate::serial_println!(
        "[wmos] hda_codec_a2dp_v78 selftest ok alc_eapd_matrix=ok jack_sense=ok uac_a2dp_sbc=ok"
    );
    true
}

// ============================================================================
// Pure-Integer Apple-Style System Sound Cue Synthesizer (v92.0.0)
// ============================================================================

/// Built-in synthesized desktop system sound cues (zero external audio asset dependency).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemSound {
    BootChime,
    ScreenshotShutter,
    EmptyTrashRustle,
    VolumeTick,
    AirDropPing,
    AlarmChime,
}

#[allow(dead_code)]
impl SystemSound {
    pub const ALL: [Self; 6] = [
        Self::BootChime,
        Self::ScreenshotShutter,
        Self::EmptyTrashRustle,
        Self::VolumeTick,
        Self::AirDropPing,
        Self::AlarmChime,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::BootChime => "BootChime",
            Self::ScreenshotShutter => "ScreenshotShutter",
            Self::EmptyTrashRustle => "EmptyTrashRustle",
            Self::VolumeTick => "VolumeTick",
            Self::AirDropPing => "AirDropPing",
            Self::AlarmChime => "AlarmChime",
        }
    }

    pub const fn default_duration_ms(self) -> u16 {
        match self {
            Self::BootChime => 620,
            Self::ScreenshotShutter => 110,
            Self::EmptyTrashRustle => 260,
            Self::VolumeTick => 38,
            Self::AirDropPing => 280,
            Self::AlarmChime => 420,
        }
    }
}

/// Global system sound mute flag (respects Focus / Silent Mode).
static SYSTEM_SOUNDS_MUTED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Enables or disables synthesized CoreAudio system UI cues.
#[allow(dead_code)]
pub fn set_system_sounds_muted(muted: bool) {
    SYSTEM_SOUNDS_MUTED.store(muted, core::sync::atomic::Ordering::Relaxed);
}

/// Returns `true` when synthesized CoreAudio system UI cues are muted.
#[allow(dead_code)]
pub fn are_system_sounds_muted() -> bool {
    SYSTEM_SOUNDS_MUTED.load(core::sync::atomic::Ordering::Relaxed)
}

/// Exact Q15 quarter-wave sine LUT (`round(32767 * sin(i * pi / 64))`, 33 entries).
const SIN_Q15_33: [i16; 33] = [
        0,  1608,  3212,  4808,  6393,  7962,  9512, 11039,
    12539, 14010, 15446, 16846, 18204, 19519, 20787, 22005,
    23170, 24279, 25329, 26319, 27245, 28105, 28898, 29621,
    30273, 30852, 31356, 31785, 32137, 32412, 32609, 32728,
    32767,
];

#[inline]
fn sin_quarter_q15(q: u16) -> i32 {
    let idx = (q >> 9) as usize;
    if idx >= 32 {
        return 32_767;
    }
    let frac = (q & 0x1FF) as i32;
    let v0 = SIN_Q15_33[idx] as i32;
    let v1 = SIN_Q15_33[idx + 1] as i32;
    v0 + (((v1 - v0) * frac) >> 9)
}

/// Pure-integer sine in Q15 where `phase_q16` covers `[0, 65536)` = `[0, 2*pi)`.
#[inline]
fn sin_q15(phase_q16: u16) -> i32 {
    if phase_q16 < 16_384 {
        sin_quarter_q15(phase_q16)
    } else if phase_q16 < 32_768 {
        sin_quarter_q15(32_768 - phase_q16)
    } else if phase_q16 < 49_152 {
        -sin_quarter_q15(phase_q16 - 32_768)
    } else {
        -sin_quarter_q15((65_536u32 - phase_q16 as u32) as u16)
    }
}

/// 32-bit Galois LFSR pseudo-random noise generator returning signed `i16`-range sample.
#[inline]
fn lfsr_noise(state: &mut u32) -> i32 {
    let lsb = *state & 1;
    *state >>= 1;
    if lsb != 0 {
        *state ^= 0xD000_0001;
    }
    ((*state & 0xFFFF) as i32) - 32_768
}

/// Linear attack + smooth release envelope in Q8 (`0..=256`).
#[inline]
fn env_attack_decay_q8(idx: usize, total: usize, attack_samples: usize) -> i32 {
    if total == 0 || idx >= total {
        return 0;
    }
    if idx < attack_samples && attack_samples > 0 {
        return ((idx as i32) * 256) / (attack_samples as i32);
    }
    let rem = total.saturating_sub(idx) as i64;
    let span = total.saturating_sub(attack_samples).max(1) as i64;
    let lin = (rem * 256) / span;
    ((lin * lin) >> 8).clamp(0, 256) as i32
}

/// Synthesizes pure-integer mono 16-bit PCM for an Apple-style system sound cue.
///
/// Output samples are strictly bounded to `[-32_767, 32_767]` via [`soft_peak_limit`] and are
/// guaranteed non-silent for any valid sample rate clamped to `8_000..=48_000` Hz.
#[allow(dead_code)]
pub fn synthesize_system_sound(cue: SystemSound, sample_rate_hz: u32) -> Vec<i16> {
    let sr = sample_rate_hz.clamp(8_000, 48_000);
    let dur_ms = cue.default_duration_ms() as u64;
    let total = ((sr as u64 * dur_ms) / 1_000).max(64) as usize;
    let mut pcm = Vec::with_capacity(total);

    match cue {
        SystemSound::BootChime => {
            // Warm F# major harmonic chord pad (F#3=185, A#3=233, C#4=277, F#4=370, C#5=554 Hz).
            const FREQS: [u32; 5] = [185, 233, 277, 370, 554];
            const GAINS: [i32; 5] = [72, 54, 58, 48, 30];
            let mut phases = [0u16; 5];
            let incs: [u16; 5] = [
                ((FREQS[0] as u64 * 65_536) / sr as u64) as u16,
                ((FREQS[1] as u64 * 65_536) / sr as u64) as u16,
                ((FREQS[2] as u64 * 65_536) / sr as u64) as u16,
                ((FREQS[3] as u64 * 65_536) / sr as u64) as u16,
                ((FREQS[4] as u64 * 65_536) / sr as u64) as u16,
            ];
            let attack = (total / 8).max(16);
            for i in 0..total {
                let mut acc: i64 = 0;
                for v in 0..5 {
                    acc += (sin_q15(phases[v]) as i64) * (GAINS[v] as i64);
                    phases[v] = phases[v].wrapping_add(incs[v]);
                }
                let env = env_attack_decay_q8(i, total, attack) as i64;
                let s = ((acc >> 8) * env) >> 8;
                pcm.push(soft_peak_limit(s as i32).0);
            }
        }
        SystemSound::ScreenshotShutter => {
            // Crisp mechanical dual-click burst separated by ~28 ms.
            let mut rng: u32 = 0x5A3C_9E17;
            let mut lp: i32 = 0;
            let click1_end = (sr as usize * 18) / 1_000;
            let click2_start = (sr as usize * 46) / 1_000;
            let click2_end = (sr as usize * 68) / 1_000;
            let mut tone_phase: u16 = 0;
            let tone_inc = ((1_900u64 * 65_536) / sr as u64) as u16;
            for i in 0..total {
                let n = lfsr_noise(&mut rng);
                lp += (n - lp) >> 2;
                let hp = n - lp;
                let env = if i < click1_end {
                    env_attack_decay_q8(i, click1_end, 4)
                } else if i >= click2_start && i < click2_end {
                    env_attack_decay_q8(i - click2_start, click2_end - click2_start, 4)
                } else {
                    0
                };
                let click_body = ((hp * 190 + sin_q15(tone_phase) * 70) >> 8) * env >> 8;
                tone_phase = tone_phase.wrapping_add(tone_inc);
                pcm.push(soft_peak_limit(click_body).0);
            }
        }
        SystemSound::EmptyTrashRustle => {
            // Soft sweeping crinkled-paper rustle via modulated LFSR noise bursts.
            let mut rng: u32 = 0xA51F_338D;
            let mut lp: i32 = 0;
            let mut prev: i32 = 0;
            let mut mod_phase: u16 = 0;
            let mod_inc = ((24u64 * 65_536) / sr as u64) as u16;
            let attack = (total / 10).max(8);
            for i in 0..total {
                let n = lfsr_noise(&mut rng);
                lp += (n - lp) >> 1;
                let bp = lp - prev;
                prev = lp;
                let mod_q8 = 110 + ((sin_q15(mod_phase).abs() * 146) >> 15);
                mod_phase = mod_phase.wrapping_add(mod_inc);
                let env = env_attack_decay_q8(i, total, attack);
                let s = ((((bp >> 1) * mod_q8) >> 8) * env) >> 8;
                pcm.push(soft_peak_limit(s).0);
            }
        }
        SystemSound::VolumeTick => {
            // Ultra-short rounded marimba/droplet pop (~38 ms at 880 Hz).
            let mut phase: u16 = 0;
            let mut phase2: u16 = 0;
            let inc = ((880u64 * 65_536) / sr as u64) as u16;
            let inc2 = ((1_760u64 * 65_536) / sr as u64) as u16;
            let attack = (total / 12).max(4);
            for i in 0..total {
                let body = (sin_q15(phase) * 185 + sin_q15(phase2) * 55) >> 8;
                phase = phase.wrapping_add(inc);
                phase2 = phase2.wrapping_add(inc2);
                let env = env_attack_decay_q8(i, total, attack);
                let s = (body * env) >> 8;
                pcm.push(soft_peak_limit(s).0);
            }
        }
        SystemSound::AirDropPing => {
            // Bright ascending crystalline duo: E5 (659 Hz) -> B5 (988 Hz).
            let split = total / 3;
            let mut p1: u16 = 0;
            let mut p2: u16 = 0;
            let inc_e5 = ((659u64 * 65_536) / sr as u64) as u16;
            let inc_b5 = ((988u64 * 65_536) / sr as u64) as u16;
            let inc_b6 = ((1_976u64 * 65_536) / sr as u64) as u16;
            for i in 0..total {
                let (s, env) = if i < split {
                    let v = (sin_q15(p1) * 180 + sin_q15(p2) * 40) >> 8;
                    p1 = p1.wrapping_add(inc_e5);
                    p2 = p2.wrapping_add(inc_b5);
                    (v, env_attack_decay_q8(i, split + 80, 16))
                } else {
                    let v = (sin_q15(p1) * 175 + sin_q15(p2) * 55) >> 8;
                    p1 = p1.wrapping_add(inc_b5);
                    p2 = p2.wrapping_add(inc_b6);
                    (v, env_attack_decay_q8(i - split, total - split, 16))
                };
                pcm.push(soft_peak_limit((s * env) >> 8).0);
            }
        }
        SystemSound::AlarmChime => {
            // Clear rhythmic triple chime: G5 - E5 - G5.
            let seg = (total / 3).max(16);
            let freqs: [u32; 3] = [784, 659, 784];
            let mut p1: u16 = 0;
            let mut p2: u16 = 0;
            for i in 0..total {
                let band = (i / seg).min(2);
                let local = i - band * seg;
                let f = freqs[band];
                let inc1 = ((f as u64 * 65_536) / sr as u64) as u16;
                let inc2 = (((f * 2) as u64 * 65_536) / sr as u64) as u16;
                let v = (sin_q15(p1) * 195 + sin_q15(p2) * 45) >> 8;
                p1 = p1.wrapping_add(inc1);
                p2 = p2.wrapping_add(inc2);
                let env = env_attack_decay_q8(local, seg, 12);
                pcm.push(soft_peak_limit((v * env) >> 8).0);
            }
        }
    }

    pcm
}

/// Synthesizes `cue` and submits it onto the hardware software mixer ring unless muted.
/// Returns the number of PCM samples submitted (`0` when muted).
#[allow(dead_code)]
pub fn submit_system_sound(cue: SystemSound, sample_rate_hz: u32, gain_pct: u8) -> usize {
    if are_system_sounds_muted() {
        return 0;
    }
    let sr = sample_rate_hz.clamp(8_000, 48_000);
    let pcm = synthesize_system_sound(cue, sr);
    let len = pcm.len();
    let _ = crate::drivers::audio::mix_channel_play(pcm, sr, 1, gain_pct.min(100));
    len
}
