use libloading::Library;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SampleRate, Stream, StreamConfig};
use crate::midi_timing::{self, PresentationClock, Scheduler};
use std::{
    cell::UnsafeCell,
    ffi::{c_char, c_double, c_float, c_int, c_void, CStr, CString},
    path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering}},
    time::{Duration, Instant},
};

// Windows Multimedia MIDI output API. LoopMIDI virtual ports are exposed by
// WinMM and therefore appear in the same device list as hardware MIDI outputs.
#[cfg(target_os = "windows")]
#[repr(C)]
struct MidiOutCapsW {
    manufacturer_id: u16,
    product_id: u16,
    driver_version: u32,
    product_name: [u16; 32],
    technology: u16,
    voices: u16,
    notes: u16,
    channel_mask: u16,
    support: u32,
}

#[cfg(target_os = "windows")]
#[link(name = "winmm")]
extern "system" {
    fn midiOutGetNumDevs() -> u32;
    fn midiOutGetDevCapsW(device_id: u32, caps: *mut MidiOutCapsW, size: u32) -> u32;
    fn midiOutOpen(handle: *mut *mut c_void, device_id: u32, callback: usize, instance: usize, flags: u32) -> u32;
    fn midiOutShortMsg(handle: *mut c_void, message: u32) -> u32;
    fn midiOutReset(handle: *mut c_void) -> u32;
    fn midiOutClose(handle: *mut c_void) -> u32;
}

pub fn list_midi_output_devices() -> Result<Vec<(String, String)>, String> {
    #[cfg(target_os = "windows")]
    unsafe {
        let count = midiOutGetNumDevs();
        let mut devices = Vec::with_capacity(count as usize);
        for id in 0..count {
            let mut caps: MidiOutCapsW = std::mem::zeroed();
            let result = midiOutGetDevCapsW(id, &mut caps, std::mem::size_of::<MidiOutCapsW>() as u32);
            if result != 0 { continue; }
            let end = caps.product_name.iter().position(|value| *value == 0).unwrap_or(caps.product_name.len());
            let name = String::from_utf16_lossy(&caps.product_name[..end]);
            devices.push((id.to_string(), name));
        }
        return Ok(devices);
    }
    #[cfg(target_os = "android")]
    {
        if !crate::android_midi::ENABLED.load(Ordering::Acquire) {
            return Ok(Vec::new());
        }
        Ok((1..=crate::android_midi::PORT_COUNT)
            .map(|port|
            (format!("{}{port}", crate::android_midi::ID_PREFIX), format!("GNSynth MIDI OUT {port}"))
        ).collect())
    }
    #[cfg(not(any(target_os = "windows", target_os = "android")))]
    { Ok(Vec::new()) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MidiOutputRoute { Local(u32), Wifi(usize) }

fn available_midi_output(value: &str) -> Option<MidiOutputRoute> {
    if let Some(output) = crate::wifi_midi::output_index(value) {
        return crate::wifi_midi::destination(output).map(|_| MidiOutputRoute::Wifi(output));
    }
    #[cfg(target_os = "android")]
    {
        use crate::android_midi::{ID_PREFIX, PORT_COUNT};
        if let Some(port) = value.strip_prefix(ID_PREFIX).and_then(|port| port.parse::<u32>().ok()) {
            if (1..=PORT_COUNT).contains(&port) && crate::android_midi::output_available(port - 1) {
                return Some(MidiOutputRoute::Local(port - 1));
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(id) = value.parse::<u32>() {
            let available = unsafe {
                let mut caps: MidiOutCapsW = std::mem::zeroed();
                midiOutGetDevCapsW(id, &mut caps, std::mem::size_of::<MidiOutCapsW>() as u32) == 0
            };
            return available.then_some(MidiOutputRoute::Local(id));
        }
    }
    None
}

fn open_midi_output_device(device_id: u32) -> Result<usize, String> {
    #[cfg(target_os = "windows")]
    unsafe {
        let mut handle: *mut c_void = std::ptr::null_mut();
        let result = midiOutOpen(&mut handle, device_id, 0, 0, 0);
        if result != 0 || handle.is_null() {
            return Err(format!("Windows could not open MIDI output device {} (WinMM error {}).", device_id, result));
        }
        return Ok(handle as usize);
    }
    #[cfg(target_os = "android")]
    { Ok(device_id as usize + 1) }
    #[cfg(not(any(target_os = "windows", target_os = "android")))]
    { let _ = device_id; Err("External MIDI output is unavailable on this platform.".into()) }
}

fn send_external_midi_short(handle: usize, message: u32) {
    if let Some(output) = crate::wifi_midi::output_for_handle(handle) {
        crate::wifi_midi::send_short(output, message);
        return;
    }
    #[cfg(target_os = "windows")]
    if handle != 0 { unsafe { let _ = midiOutShortMsg(handle as *mut c_void, message); } }
    #[cfg(target_os = "android")]
    if handle != 0 { crate::android_midi::send_short((handle - 1) as u32, message); }
    #[cfg(not(any(target_os = "windows", target_os = "android")))]
    { let _ = (handle, message); }
}

fn external_cc(handle: usize, channel: usize, controller: u8, value: u8) {
    let message = 0xB0u32 | (channel as u32 & 0x0f) | ((controller as u32) << 8) | ((value as u32) << 16);
    send_external_midi_short(handle, message);
}

type SettingsNew = unsafe extern "C" fn() -> *mut c_void;
type SettingsSetInt = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int;
type SettingsSetNum = unsafe extern "C" fn(*mut c_void, *const c_char, c_double) -> c_int;
type SynthNew = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type SynthSfload = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int;
type SynthSfunload = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int;
type SynthSfontSelect = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int;
type SynthProgramSelect = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int) -> c_int;
type SynthGetProgram = unsafe extern "C" fn(*mut c_void, c_int, *mut c_int, *mut c_int, *mut c_int) -> c_int;
type SynthGetSfontById = unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void;
type SfontIterationStart = unsafe extern "C" fn(*mut c_void);
type SfontIterationNext = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type PresetGetInt = unsafe extern "C" fn(*mut c_void) -> c_int;
type PresetGetName = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type SynthUnsetProgram = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type SynthCc = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int) -> c_int;
type SynthSetGain = unsafe extern "C" fn(*mut c_void, c_float);
type SynthSetGen = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_float);
type PlayerSetTempo = unsafe extern "C" fn(*mut c_void, c_int, c_double) -> c_int;
type PlayerSetPlaybackCallback = unsafe extern "C" fn(*mut c_void, MidiPlaybackCallback, *mut c_void) -> c_int;
type MidiPlaybackCallback = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
type SynthHandleMidiEvent = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
type MidiEventGetInt = unsafe extern "C" fn(*const c_void) -> c_int;
type MidiEventSetKey = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type MidiEventGetType = unsafe extern "C" fn(*const c_void) -> c_int;
type PlayerSeek = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type SynthProcess = unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut *mut c_float, c_int, *mut *mut c_float) -> c_int;
type PlayerNew = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type PlayerAdd = unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int;
type PlayerPlay = unsafe extern "C" fn(*mut c_void) -> c_int;
type PlayerStop = unsafe extern "C" fn(*mut c_void) -> c_int;
type PlayerJoin = unsafe extern "C" fn(*mut c_void) -> c_int;
type PlayerGetTick = unsafe extern "C" fn(*mut c_void) -> c_int;
type PlayerGetTotalTicks = unsafe extern "C" fn(*mut c_void) -> c_int;
type DeleteFn = unsafe extern "C" fn(*mut c_void);

struct Api {
    _library: Library,
    settings_new: SettingsNew,
    settings_setint: SettingsSetInt,
    settings_setnum: SettingsSetNum,
    synth_new: SynthNew,
    synth_sfload: SynthSfload,
    synth_sfunload: Option<SynthSfunload>,
    synth_sfont_select: Option<SynthSfontSelect>,
    synth_program_select: Option<SynthProgramSelect>,
    synth_get_program: Option<SynthGetProgram>,
    synth_get_sfont_by_id: Option<SynthGetSfontById>,
    sfont_iteration_start: Option<SfontIterationStart>,
    sfont_iteration_next: Option<SfontIterationNext>,
    preset_get_banknum: Option<PresetGetInt>,
    preset_get_num: Option<PresetGetInt>,
    preset_get_name: Option<PresetGetName>,
    synth_unset_program: Option<SynthUnsetProgram>,
    synth_cc: SynthCc,
    synth_set_gain: SynthSetGain,
    synth_set_gen: SynthSetGen,
    player_set_tempo: PlayerSetTempo,
    player_set_playback_callback: PlayerSetPlaybackCallback,
    synth_handle_midi_event: SynthHandleMidiEvent,
    midi_event_get_type: MidiEventGetType,
    midi_event_get_channel: MidiEventGetInt,
    midi_event_get_control: MidiEventGetInt,
    midi_event_get_value: MidiEventGetInt,
    midi_event_get_program: MidiEventGetInt,
    midi_event_get_key: MidiEventGetInt,
    midi_event_set_key: MidiEventSetKey,
    midi_event_get_velocity: MidiEventGetInt,
    midi_event_get_pitch: MidiEventGetInt,
    player_seek: PlayerSeek,
    synth_process: SynthProcess,
    player_new: PlayerNew,
    player_add: PlayerAdd,
    player_play: PlayerPlay,
    player_stop: PlayerStop,
    player_join: PlayerJoin,
    player_get_current_tick: PlayerGetTick,
    player_get_total_ticks: PlayerGetTotalTicks,
    delete_player: DeleteFn,
    delete_synth: DeleteFn,
    delete_settings: DeleteFn,
}
unsafe impl Send for Api {}

const MAX_ROUTING_SOUNDFONTS: usize = 64;

fn read_drum_kit_fallback(cache: &AtomicU64) -> Option<(i32, i32)> {
    let packed = cache.load(Ordering::Acquire);
    (packed != 0).then(|| (((packed >> 7) - 1) as i32, (packed & 0x7f) as i32))
}

/// Try the requested preset across loaded SoundFonts, then look for the same
/// instrument in the standard bank. For percussion, use the standard kit or
/// another available drum kit when the requested kit is missing.
unsafe fn select_preset_with_fallback(
    program_select: SynthProgramSelect,
    synth: *mut c_void,
    channel: c_int,
    soundfont_ids: &[i32],
    bank: c_int,
    program: c_int,
    allow_piano_fallback: bool,
    drum_kit: Option<(i32, i32)>,
) -> Option<(i32, c_int, c_int)> {
    let standard_bank = if allow_piano_fallback { 0 } else { 128 };
    let candidates = [
        Some((bank, program)),
        (bank != standard_bank).then_some((standard_bank, program)),
        (program != 0).then_some((standard_bank, 0)),
    ];
    for (candidate_bank, candidate_program) in candidates.into_iter().flatten() {
        for &soundfont_id in soundfont_ids {
            if soundfont_id >= 0 &&
                program_select(synth, channel, soundfont_id, candidate_bank, candidate_program) == 0
            {
                return Some((soundfont_id, candidate_bank, candidate_program));
            }
        }
    }
    if !allow_piano_fallback {
        if let Some((soundfont_id, kit)) = drum_kit.filter(|(id, kit)| *kit != 0 && soundfont_ids.contains(id)) {
            if (bank != 128 || kit != program) && program_select(synth, channel, soundfont_id, 128, kit) == 0 {
                return Some((soundfont_id, 128, kit));
            }
        }
    }
    None
}

#[test]
fn alternate_bank_fallback_keeps_the_automated_program() {
    unsafe extern "C" fn select(
        _synth: *mut c_void, _channel: c_int, soundfont: c_int, bank: c_int, program: c_int,
    ) -> c_int {
        match (soundfont, bank, program) {
            (1, 0, 0) | (1, 0, 40) | (2, 8, 40) | (2, 128, 16) | (3, 128, 0) => 0,
            _ => -1,
        }
    }
    let synth = std::ptr::null_mut();
    unsafe {
        assert_eq!(select_preset_with_fallback(select, synth, 0, &[1, 2], 8, 40, true, None), Some((2, 8, 40)));
        assert_eq!(select_preset_with_fallback(select, synth, 0, &[1, 2], 24, 40, true, None), Some((1, 0, 40)));
        assert_eq!(select_preset_with_fallback(select, synth, 0, &[1, 2], 24, 41, true, None), Some((1, 0, 0)));
        assert_eq!(select_preset_with_fallback(select, synth, 9, &[1, 2], 256, 16, false, None), Some((2, 128, 16)));
        assert_eq!(select_preset_with_fallback(select, synth, 9, &[1, 2], 256, 17, false, Some((2, 16))), Some((2, 128, 16)));
        assert_eq!(select_preset_with_fallback(select, synth, 9, &[1, 2, 3], 256, 17, false, Some((2, 16))), Some((3, 128, 0)));
        assert_eq!(select_preset_with_fallback(select, synth, 9, &[1], 256, 17, false, None), None);
    }
}

/// Shared state used by FluidSynth's MIDI-player callback. The built-in player
/// remains responsible for accurate MIDI timing, while this callback makes
/// per-channel SoundFont routing authoritative for every program-change event.
pub struct MidiOutputLevel {
    enabled: Arc<AtomicBool>,
    gain: f64,
}

impl MidiOutputLevel {
    pub fn new(enabled: Arc<AtomicBool>, velocities: impl Iterator<Item = u8>) -> Self {
        let (count, sum_squares, peak) = velocities.filter(|&velocity| velocity > 0).fold(
            (0_u64, 0_u64, 0_u8),
            |(count, sum, peak), velocity| {
                (count + 1, sum + u64::from(velocity).pow(2), peak.max(velocity))
            },
        );
        // Fit a single gain to the song's RMS velocity, limited by peak headroom.
        let gain = if count == 0 {
            1.0
        } else {
            let rms = (sum_squares as f64 / count as f64).sqrt();
            (80.0 / rms).min(127.0 / f64::from(peak))
        };
        Self { enabled, gain }
    }

    fn velocity(&self, event_type: i32, velocity: i32) -> i32 {
        if event_type != 0x90 || velocity == 0 || !self.enabled.load(Ordering::Relaxed) {
            return velocity;
        }
        (f64::from(velocity) * self.gain).round().clamp(1.0, 127.0) as i32
    }
}

#[cfg(test)]
#[test]
fn midi_output_level_uses_one_gain_and_preserves_note_offs() {
    let enabled = Arc::new(AtomicBool::new(true));
    let level = MidiOutputLevel::new(enabled.clone(), [0, 20, 40].into_iter());
    assert_eq!(level.velocity(0x90, 20), 51);
    assert_eq!(level.velocity(0x90, 40), 101);
    assert_eq!(level.velocity(0x90, 0), 0);
    assert_eq!(level.velocity(0x80, 40), 40);
    enabled.store(false, Ordering::Relaxed);
    assert_eq!(level.velocity(0x90, 40), 40);

    enabled.store(true, Ordering::Relaxed);
    let peak_limited = MidiOutputLevel::new(enabled.clone(), [10, 10, 100].into_iter());
    assert_eq!(peak_limited.velocity(0x90, 100), 127);
    assert_eq!(peak_limited.velocity(0x90, 10), 13);
    let loud = MidiOutputLevel::new(enabled, [20, 120, 120].into_iter());
    assert!(loud.velocity(0x90, 120) < 120);
}

struct PlaybackRoutingContext {
    midi_output_level: MidiOutputLevel,
    drum_kit_fallback: Arc<AtomicU64>,
    midi_timing: Arc<Scheduler>,
    synth: *mut c_void,
    synth_handle: SynthHandleMidiEvent,
    program_select: SynthProgramSelect,
    unset_program: Option<SynthUnsetProgram>,
    event_type: MidiEventGetType,
    event_channel: MidiEventGetInt,
    event_control: MidiEventGetInt,
    event_value: MidiEventGetInt,
    event_program: MidiEventGetInt,
    event_key: MidiEventGetInt,
    set_event_key: MidiEventSetKey,
    event_velocity: MidiEventGetInt,
    event_pitch: MidiEventGetInt,
    external_outputs: [AtomicUsize; 16],
    external_muted: [AtomicBool; 16],
    transpose_semitones: AtomicI32,
    sounding_keys: [[AtomicI32; 128]; 16],
    soundfont_ids: [AtomicI32; 16],
    default_soundfont_id: AtomicI32,
    percussion_soundfont_id: AtomicI32,
    fallback_soundfont_ids: [AtomicI32; MAX_ROUTING_SOUNDFONTS],
    fallback_soundfont_count: AtomicI32,
    bank_msb: [AtomicI32; 16],
    bank_lsb: [AtomicI32; 16],
    programs: [AtomicI32; 16],
    midi_programs: [AtomicI32; 16],
    initial_programs: [AtomicI32; 16],
    volume_override: [AtomicBool; 16],
    pan_override: [AtomicBool; 16],
    instrument_override_enabled: [AtomicBool; 16],
    instrument_override_program: [AtomicI32; 16],
    detected_percussion: [AtomicI32; 16],
    percussion_override: [AtomicI32; 16], // -1 = auto, 0 = melodic, 1 = percussion
}
unsafe impl Send for PlaybackRoutingContext {}
unsafe impl Sync for PlaybackRoutingContext {}

fn uses_percussion_soundfont(channel: usize, detected_percussion: bool, percussion: bool) -> bool {
    percussion && (channel == 9 || (channel == 10 && detected_percussion))
}

impl PlaybackRoutingContext {
    fn new(
        drum_kit_fallback: Arc<AtomicU64>,
        midi_timing: Arc<Scheduler>,
        synth: *mut c_void,
        synth_handle: SynthHandleMidiEvent,
        program_select: SynthProgramSelect,
        unset_program: Option<SynthUnsetProgram>,
        event_type: MidiEventGetType,
        event_channel: MidiEventGetInt,
        event_control: MidiEventGetInt,
        event_value: MidiEventGetInt,
        event_program: MidiEventGetInt,
        event_key: MidiEventGetInt,
        set_event_key: MidiEventSetKey,
        event_velocity: MidiEventGetInt,
        event_pitch: MidiEventGetInt,
        default_soundfont_id: Option<i32>,
        percussion_soundfont_id: Option<i32>,
        loaded_soundfont_ids: &[i32],
        detected_percussion: [bool; 16],
        midi_output_level: MidiOutputLevel,
    ) -> Self {
        let fallback_soundfont_ids = std::array::from_fn(|index| {
            AtomicI32::new(loaded_soundfont_ids.get(index).copied().unwrap_or(-1))
        });
        Self {
            midi_output_level,
            drum_kit_fallback,
            midi_timing,
            synth, synth_handle, program_select, unset_program,
            event_type, event_channel, event_control, event_value, event_program,
            event_key, set_event_key, event_velocity, event_pitch,
            external_outputs: std::array::from_fn(|_| AtomicUsize::new(0)),
            external_muted: std::array::from_fn(|_| AtomicBool::new(false)),
            transpose_semitones: AtomicI32::new(0),
            sounding_keys: std::array::from_fn(|_| std::array::from_fn(|_| AtomicI32::new(-1))),
            soundfont_ids: std::array::from_fn(|_| AtomicI32::new(-1)),
            default_soundfont_id: AtomicI32::new(default_soundfont_id.unwrap_or(-1)),
            percussion_soundfont_id: AtomicI32::new(percussion_soundfont_id.unwrap_or(-1)),
            fallback_soundfont_ids,
            fallback_soundfont_count: AtomicI32::new(loaded_soundfont_ids.len().min(MAX_ROUTING_SOUNDFONTS) as i32),
            bank_msb: std::array::from_fn(|channel| AtomicI32::new(if detected_percussion[channel] { 1 } else { 0 })),
            bank_lsb: std::array::from_fn(|_| AtomicI32::new(0)),
            programs: std::array::from_fn(|_| AtomicI32::new(0)),
            midi_programs: std::array::from_fn(|_| AtomicI32::new(0)),
            initial_programs: std::array::from_fn(|_| AtomicI32::new(0)),
            volume_override: std::array::from_fn(|_| AtomicBool::new(false)),
            pan_override: std::array::from_fn(|_| AtomicBool::new(false)),
            instrument_override_enabled: std::array::from_fn(|_| AtomicBool::new(false)),
            instrument_override_program: std::array::from_fn(|_| AtomicI32::new(0)),
            detected_percussion: std::array::from_fn(|index| AtomicI32::new(i32::from(detected_percussion[index]))),
            percussion_override: std::array::from_fn(|_| AtomicI32::new(-1)),
        }
    }

    fn set_soundfont_priority_order(&self, ids: &[i32]) {
        let count = ids.len().min(MAX_ROUTING_SOUNDFONTS);
        for index in 0..MAX_ROUTING_SOUNDFONTS {
            self.fallback_soundfont_ids[index].store(
                if index < count { ids[index] } else { -1 },
                Ordering::Release,
            );
        }
        self.fallback_soundfont_count.store(count as i32, Ordering::Release);
        self.default_soundfont_id.store(ids.first().copied().unwrap_or(-1), Ordering::Release);
    }

    fn ordered_soundfont_ids(&self, preferred_id: i32) -> ([i32; MAX_ROUTING_SOUNDFONTS], usize) {
        let mut ids = [-1; MAX_ROUTING_SOUNDFONTS];
        let mut count = 0usize;
        if preferred_id >= 0 {
            ids[count] = preferred_id;
            count += 1;
        }
        let available = self.fallback_soundfont_count.load(Ordering::Acquire)
            .clamp(0, MAX_ROUTING_SOUNDFONTS as i32) as usize;
        for index in 0..available {
            let id = self.fallback_soundfont_ids[index].load(Ordering::Acquire);
            if id >= 0 && !ids[..count].contains(&id) && count < MAX_ROUTING_SOUNDFONTS {
                ids[count] = id;
                count += 1;
            }
        }
        (ids, count)
    }

    fn is_percussion(&self, channel: usize) -> bool {
        let override_mode = self.percussion_override[channel].load(Ordering::Acquire);
        if override_mode >= 0 {
            override_mode == 1
        } else {
            self.detected_percussion[channel].load(Ordering::Acquire) == 1
        }
    }

    fn bank_for(&self, channel: usize) -> i32 {
        let msb = self.bank_msb[channel].load(Ordering::Relaxed).clamp(0, 127);
        let lsb = self.bank_lsb[channel].load(Ordering::Relaxed).clamp(0, 127);
        let bank = (msb << 7) | lsb;
        // XG kit selectors map to the default bank for the effective channel mode.
        let percussion = self.is_percussion(channel);
        if matches!(msb, 126 | 127) {
            if percussion { 128 } else { 0 }
        } else if percussion && bank == 0 {
            128
        } else {
            bank
        }
    }

    fn default_soundfont_for_channel(&self, channel: usize) -> i32 {
        let detected_percussion = self.detected_percussion[channel].load(Ordering::Acquire) == 1;
        if uses_percussion_soundfont(channel, detected_percussion, self.is_percussion(channel)) {
            let percussion_id = self.percussion_soundfont_id.load(Ordering::Acquire);
            if percussion_id >= 0 { return percussion_id; }
        }
        self.default_soundfont_id.load(Ordering::Acquire)
    }

    fn preferred_soundfont_for_channel(&self, channel: usize) -> i32 {
        let assigned = self.soundfont_ids[channel].load(Ordering::Acquire);
        if assigned >= 0 { assigned } else { self.default_soundfont_for_channel(channel) }
    }

    fn reset_for_playback_restart(&self) {
        self.clear_sounding_keys();
        for channel in 0..16 {
            let percussion = self.is_percussion(channel);
            let bank_msb = if percussion { 1 } else { 0 };
            self.bank_msb[channel].store(bank_msb, Ordering::Release);
            self.bank_lsb[channel].store(0, Ordering::Release);
            let midi_program = self.initial_programs[channel].load(Ordering::Acquire);
            self.midi_programs[channel].store(midi_program, Ordering::Release);
            let initial_program = if self.instrument_override_enabled[channel].load(Ordering::Acquire) {
                self.instrument_override_program[channel].load(Ordering::Acquire)
            } else { midi_program };
            self.programs[channel].store(initial_program, Ordering::Release);
        }
    }

    fn clear_sounding_keys(&self) {
        for channel in &self.sounding_keys {
            for key in channel { key.store(-1, Ordering::Relaxed); }
        }
    }

    fn translated_key(&self, channel: usize, event_type: c_int, key: c_int, velocity: c_int) -> c_int {
        let sounding_key = &self.sounding_keys[channel][key as usize];
        if event_type == 0x90 && velocity > 0 {
            let offset = if self.is_percussion(channel) { 0 } else { self.transpose_semitones.load(Ordering::Acquire) };
            let shifted = (key + offset).clamp(0, 127);
            sounding_key.store(shifted, Ordering::Relaxed);
            return shifted;
        }
        // Release and pressure events follow the note that actually started,
        // even if the offset or channel mode changed while it was held.
        let shifted = if event_type == 0xa0 {
            sounding_key.load(Ordering::Relaxed)
        } else {
            sounding_key.swap(-1, Ordering::Relaxed)
        };
        if shifted < 0 { key } else { shifted }
    }

    fn detected_percussion_channels(&self) -> Vec<bool> {
        (0..16).map(|channel| self.detected_percussion[channel].load(Ordering::Acquire) == 1).collect()
    }
}

unsafe extern "C" fn route_midi_playback_event(data: *mut c_void, event: *mut c_void) -> c_int {
    if data.is_null() || event.is_null() { return -1; }
    let context = &*(data as *const PlaybackRoutingContext);
    let event_type = (context.event_type)(event as *const c_void);
    let channel = (context.event_channel)(event as *const c_void);

    // System Reset is a system event, not a channel event; handle it before
    // validating the event's channel field.
    if event_type == 0xFF {
        context.clear_sounding_keys();
        for channel in 0..16 {
            let handle = context.external_outputs[channel].load(Ordering::Acquire);
            if handle != 0 {
                for controller in [64, 123] {
                    context.midi_timing.schedule(handle, 0xb0 | channel as u32 | (controller << 8));
                }
            }
        }
        let result = (context.synth_handle)(context.synth, event);
        for ch in 0..16 {
            context.bank_msb[ch].store(if context.is_percussion(ch) { 1 } else { 0 }, Ordering::Relaxed);
            context.bank_lsb[ch].store(0, Ordering::Relaxed);
            let midi_program = context.initial_programs[ch].load(Ordering::Acquire);
            context.midi_programs[ch].store(midi_program, Ordering::Release);
            let program = if context.instrument_override_enabled[ch].load(Ordering::Acquire) {
                context.instrument_override_program[ch].load(Ordering::Acquire)
            } else { midi_program };
            context.programs[ch].store(program, Ordering::Relaxed);
            let sfid = context.preferred_soundfont_for_channel(ch);
            if sfid >= 0 {
                let bank = context.bank_for(ch);
                let (ids, count) = context.ordered_soundfont_ids(sfid);
                let selected = select_preset_with_fallback(
                    context.program_select, context.synth, ch as c_int, &ids[..count], bank, program,
                    !context.is_percussion(ch), read_drum_kit_fallback(&context.drum_kit_fallback),
                );
                if selected.is_none() {
                    if let Some(unset) = context.unset_program { let _ = unset(context.synth, ch as c_int); }
                }
            }
        }
        return result;
    }

    if (0..16).contains(&channel) {
        let index = channel as usize;
        if event_type == 0xB0 {
            let controller = (context.event_control)(event as *const c_void);
            if (controller == 7 && context.volume_override[index].load(Ordering::Acquire))
                || (controller == 10 && context.pan_override[index].load(Ordering::Acquire))
            {
                return 0;
            }
        }
        let external_handle = context.external_outputs[index].load(Ordering::Acquire);
        if external_handle != 0 {
            // Track bank/program changes even while muted, so unmuting or
            // changing ports mid-song restores the current patch.
            if event_type == 0xB0 {
                let controller = (context.event_control)(event as *const c_void);
                let value = (context.event_value)(event as *const c_void).clamp(0, 127);
                if controller == 0 { context.bank_msb[index].store(value, Ordering::Release); }
                if controller == 32 { context.bank_lsb[index].store(value, Ordering::Release); }
            } else if event_type == 0xC0 {
                let midi_program = (context.event_program)(event as *const c_void).clamp(0, 127);
                context.midi_programs[index].store(midi_program, Ordering::Release);
                let program = if context.instrument_override_enabled[index].load(Ordering::Acquire) {
                    context.instrument_override_program[index].load(Ordering::Acquire).clamp(0, 127)
                } else { midi_program };
                context.programs[index].store(program, Ordering::Release);
            }
            if context.external_muted[index].load(Ordering::Acquire) { return 0; }
            // A selected external port replaces FluidSynth for this channel.
            // Forward channel-voice messages as packed WinMM short messages.
            let data1 = match event_type {
                0x80 | 0x90 | 0xA0 => context.translated_key(
                    index, event_type, (context.event_key)(event).clamp(0, 127), (context.event_velocity)(event),
                ),
                0xB0 => (context.event_control)(event as *const c_void).clamp(0, 127),
                0xC0 => context.programs[index].load(Ordering::Acquire).clamp(0, 127),
                0xD0 => (context.event_value)(event as *const c_void).clamp(0, 127),
                _ => 0,
            };
            let data2 = match event_type {
                0x80 | 0x90 | 0xA0 => context.midi_output_level.velocity(
                    event_type, (context.event_velocity)(event as *const c_void).clamp(0, 127),
                ),
                0xB0 => (context.event_value)(event as *const c_void).clamp(0, 127),
                0xD0 => 0,
                0xE0 => {
                    let pitch = (context.event_pitch)(event as *const c_void).clamp(0, 16383);
                    (pitch >> 7) & 0x7f
                }
                _ => 0,
            };
            if matches!(event_type, 0x80 | 0x90 | 0xA0 | 0xB0 | 0xC0 | 0xD0 | 0xE0) {
                let status = (event_type as u32 & 0xf0) | (channel as u32 & 0x0f);
                let low_data = if event_type == 0xE0 {
                    ((context.event_pitch)(event as *const c_void).clamp(0, 16383) & 0x7f) as u32
                } else { data1 as u32 };
                let packed = status | (low_data << 8) | ((data2 as u32) << 16);
                context.midi_timing.schedule(external_handle, packed);
            }
            return 0;
        }
        match event_type {
            0x80 | 0x90 | 0xA0 => {
                let key = (context.event_key)(event);
                if !(0..=127).contains(&key) { return (context.synth_handle)(context.synth, event); }
                let shifted = context.translated_key(index, event_type, key, (context.event_velocity)(event));
                if shifted == key { return (context.synth_handle)(context.synth, event); }
                (context.set_event_key)(event, shifted);
                let result = (context.synth_handle)(context.synth, event);
                // FluidSynth owns and may reuse this event when seeking or replaying.
                (context.set_event_key)(event, key);
                return result;
            }
            // Track Bank Select MSB/LSB while still forwarding the controllers
            // to FluidSynth so its normal controller state remains synchronized.
            0xB0 => {
                let controller = (context.event_control)(event as *const c_void);
                let value = (context.event_value)(event as *const c_void).clamp(0, 127);
                if controller == 0 {
                    context.bank_msb[index].store(value, Ordering::Relaxed);
                } else if controller == 32 {
                    context.bank_lsb[index].store(value, Ordering::Relaxed);
                }
                return (context.synth_handle)(context.synth, event);
            }
            // For explicitly assigned channels, consume Program Change here
            // and select the preset from that channel's exact SoundFont ID.
            // Do not let FluidSynth's global/default SoundFont priority choose it.
            0xC0 => {
                let midi_program = (context.event_program)(event as *const c_void).clamp(0, 127);
                context.midi_programs[index].store(midi_program, Ordering::Release);
                let program = if context.instrument_override_enabled[index].load(Ordering::Acquire) {
                    context.instrument_override_program[index].load(Ordering::Acquire).clamp(0, 127)
                } else { midi_program };
                context.programs[index].store(program, Ordering::Relaxed);
                let soundfont_id = context.preferred_soundfont_for_channel(index);
                if soundfont_id >= 0 {
                    let bank = context.bank_for(index);
                    let (ids, count) = context.ordered_soundfont_ids(soundfont_id);
                    let selected = select_preset_with_fallback(
                        context.program_select, context.synth, channel, &ids[..count], bank, program,
                        !context.is_percussion(index), read_drum_kit_fallback(&context.drum_kit_fallback),
                    );
                    if selected.is_none() {
                        if let Some(unset) = context.unset_program {
                            let _ = unset(context.synth, channel);
                        }
                        // Keep the MIDI timeline running even if no loaded SF
                        // contains this preset. Other channels must continue.
                    }
                    return 0;
                }
                return (context.synth_handle)(context.synth, event);
            }
            _ => {}
        }
    }

    (context.synth_handle)(context.synth, event)
}


// Per-channel audio metering is performed inside FluidSynth's own audio callback.
// All sample buffers are allocated before the callback thread starts. The callback
// performs no allocation, locking, logging, or Tauri calls.
const METER_CHANNELS: usize = 16;
const MAX_AUDIO_BLOCK: usize = 8192;
const DRY_BUFFER_COUNT: usize = METER_CHANNELS * 2;
const FX_BUFFER_COUNT: usize = METER_CHANNELS * 2 * 2; // 2 stereo FX buses per channel

struct PeakReadings {
    linear: [AtomicU32; METER_CHANNELS],
    eq_gains: [AtomicU32; METER_CHANNELS],
    // Main mute is independent from the pre-mute Monitor send. Solo exclusion
    // is tracked separately so Solo still isolates both output buses.
    output_muted: [AtomicBool; METER_CHANNELS],
    monitor_solo_excluded: [AtomicBool; METER_CHANNELS],
    monitor_send_percent: [AtomicU32; METER_CHANNELS],
    monitor_mode_enabled: AtomicBool,
    main_output_percent: AtomicU32,
    song_gain: AtomicU32,
    callback_errors: AtomicU64,
}

fn peak_db(peak: f32) -> f32 {
    if peak <= 0.000_001 { -60.0 } else { (20.0 * peak.log10()).clamp(-60.0, 6.0) }
}

impl PeakReadings {
    fn new() -> Self {
        Self {
            linear: std::array::from_fn(|_| AtomicU32::new(0.0f32.to_bits())),
            eq_gains: std::array::from_fn(|_| AtomicU32::new(0)),
            output_muted: std::array::from_fn(|_| AtomicBool::new(false)),
            monitor_solo_excluded: std::array::from_fn(|_| AtomicBool::new(false)),
            monitor_send_percent: std::array::from_fn(|_| AtomicU32::new(0)),
            monitor_mode_enabled: AtomicBool::new(true),
            main_output_percent: AtomicU32::new(100),
            song_gain: AtomicU32::new(1.0f32.to_bits()),
            callback_errors: AtomicU64::new(0),
        }
    }

    fn as_db(&self) -> Vec<f32> {
        self.linear.iter().map(|v| peak_db(f32::from_bits(v.load(Ordering::Relaxed)))).collect()
    }

    fn channel_bus_gains(&self, channel: usize, independent_monitor: bool) -> (f32, f32) {
        let main = if self.output_muted[channel].load(Ordering::Relaxed) { 0.0 } else { 1.0 };
        let monitor = if !independent_monitor {
            main
        } else if self.monitor_solo_excluded[channel].load(Ordering::Relaxed) {
            0.0
        } else {
            self.monitor_send_percent[channel].load(Ordering::Relaxed).min(100) as f32 * 0.01
        };
        (main, monitor)
    }

    fn output_peaks_db(&self, main_level: f32, monitor_level: f32) -> ([f32; METER_CHANNELS], [f32; METER_CHANNELS]) {
        let independent_monitor = self.monitor_mode_enabled.load(Ordering::Relaxed);
        let song_gain = f32::from_bits(self.song_gain.load(Ordering::Relaxed));
        let mut main = [-60.0; METER_CHANNELS];
        let mut monitor = [-60.0; METER_CHANNELS];
        for channel in 0..METER_CHANNELS {
            let peak = f32::from_bits(self.linear[channel].load(Ordering::Relaxed)) * song_gain;
            let (main_gain, monitor_gain) = self.channel_bus_gains(channel, independent_monitor);
            // Show pre-mute activity on the Main meter while the channel is muted.
            main[channel] = peak_db(if main_gain == 0.0 { peak } else { peak * main_level });
            monitor[channel] = peak_db(peak * monitor_gain * monitor_level);
        }
        (main, monitor)
    }
}

#[test]
fn output_peak_meters_follow_independent_and_mirrored_monitor_routing() {
    let readings = PeakReadings::new();
    readings.linear[0].store(0.5f32.to_bits(), Ordering::Relaxed);
    readings.linear[1].store(0.5f32.to_bits(), Ordering::Relaxed);
    readings.output_muted[0].store(true, Ordering::Relaxed);
    readings.monitor_send_percent[0].store(50, Ordering::Relaxed);
    readings.monitor_send_percent[1].store(100, Ordering::Relaxed);
    readings.monitor_solo_excluded[1].store(true, Ordering::Relaxed);

    let (main, monitor) = readings.output_peaks_db(1.0, 0.5);
    assert_eq!(main[0], peak_db(0.5));
    assert_eq!(monitor[0], peak_db(0.125));
    assert_eq!(main[1], peak_db(0.5));
    assert_eq!(monitor[1], -60.0);

    readings.monitor_mode_enabled.store(false, Ordering::Relaxed);
    let (_, monitor) = readings.output_peaks_db(1.0, 1.0);
    assert_eq!(monitor[0], -60.0);
    assert_eq!(monitor[1], peak_db(0.5));
    assert_eq!(readings.output_peaks_db(1.0, 0.0).1, [-60.0; METER_CHANNELS]);
    let (main, _) = readings.output_peaks_db(0.0, 1.0);
    assert_eq!(main[0], peak_db(0.5));
    assert_eq!(main[1], -60.0);
}

// Single-producer/single-consumer stereo FIFO. The main CPAL callback is the
// only producer; the monitor device callback is the only consumer. Samples are
// published with release/acquire indices, so neither real-time callback takes
// a mutex or allocates memory.
const MONITOR_RING_CAPACITY: usize = 16_384;
const MONITOR_RING_TARGET: usize = 1_024;

struct MonitorAudioRing {
    frames: Box<[UnsafeCell<[f32; 2]>]>,
    head: AtomicU64,
    tail: AtomicU64,
    overflows: AtomicU64,
    underflows: AtomicU64,
    output_frames: AtomicU64,
}
unsafe impl Sync for MonitorAudioRing {}

impl MonitorAudioRing {
    fn new() -> Self {
        Self {
            frames: (0..MONITOR_RING_CAPACITY)
                .map(|_| UnsafeCell::new([0.0, 0.0]))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            overflows: AtomicU64::new(0),
            underflows: AtomicU64::new(0),
            output_frames: AtomicU64::new(0),
        }
    }

    fn push_block(&self, left: &[f32], right: &[f32], frames: usize) {
        let mut head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let available = MONITOR_RING_CAPACITY.saturating_sub((head - tail) as usize);
        let count = frames.min(available);
        for frame in 0..count {
            let slot = (head as usize) & (MONITOR_RING_CAPACITY - 1);
            unsafe { *self.frames[slot].get() = [left[frame], right[frame]]; }
            head = head.wrapping_add(1);
        }
        if count < frames {
            self.overflows.fetch_add((frames - count) as u64, Ordering::Relaxed);
        }
        self.head.store(head, Ordering::Release);
    }

    fn pop_frame(&self) -> Option<[f32; 2]> {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail >= head {
            self.underflows.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let slot = (tail as usize) & (MONITOR_RING_CAPACITY - 1);
        let frame = unsafe { *self.frames[slot].get() };
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        Some(frame)
    }

    fn len(&self) -> usize {
        self.head.load(Ordering::Acquire)
            .wrapping_sub(self.tail.load(Ordering::Acquire)) as usize
    }

    // Called only while the previous Monitor consumer is paused/dropped.
    // Discard queued audio so a newly selected endpoint starts near-live.
    fn clear(&self) {
        let head = self.head.load(Ordering::Acquire);
        self.tail.store(head, Ordering::Release);
    }
}

/// Preallocated stereo delay line used independently by Main and Monitor.
/// Delay changes are crossfaded over 20 ms to avoid discontinuities/clicks.
struct StereoDelayLine {
    samples: Vec<[f32; 2]>,
    write_index: usize,
    sample_rate: u32,
    from_delay_frames: f32,
    to_delay_frames: f32,
    transition_position: usize,
    transition_length: usize,
    last_requested_ms: u32,
}

impl StereoDelayLine {
    fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(1);
        let capacity = (rate as usize).saturating_add(2);
        Self {
            samples: vec![[0.0, 0.0]; capacity],
            write_index: 0,
            sample_rate: rate,
            from_delay_frames: 0.0,
            to_delay_frames: 0.0,
            transition_position: ((rate as usize) / 50).max(1),
            transition_length: ((rate as usize) / 50).max(1),
            last_requested_ms: 0,
        }
    }

    fn read_tap(&self, delay_frames: f32) -> [f32; 2] {
        let max_delay = (self.samples.len() - 2) as f32;
        let delay = delay_frames.clamp(0.0, max_delay);
        let whole = delay.floor() as usize;
        let fraction = delay - whole as f32;
        let a_index = (self.write_index + self.samples.len() - whole) % self.samples.len();
        let b_index = (a_index + self.samples.len() - 1) % self.samples.len();
        let a = self.samples[a_index];
        let b = self.samples[b_index];
        [
            a[0] + (b[0] - a[0]) * fraction,
            a[1] + (b[1] - a[1]) * fraction,
        ]
    }

    fn process(&mut self, input: [f32; 2], requested_ms: u32) -> [f32; 2] {
        self.samples[self.write_index] = input;
        let requested_ms = requested_ms.min(1000);
        if requested_ms != self.last_requested_ms {
            let alpha = (self.transition_position as f32 / self.transition_length as f32).clamp(0.0, 1.0);
            let current = self.from_delay_frames + (self.to_delay_frames - self.from_delay_frames) * alpha;
            self.from_delay_frames = current;
            self.to_delay_frames = requested_ms as f32 * self.sample_rate as f32 / 1000.0;
            self.transition_position = 0;
            self.last_requested_ms = requested_ms;
        }

        let alpha = (self.transition_position as f32 / self.transition_length as f32).clamp(0.0, 1.0);
        let old = self.read_tap(self.from_delay_frames);
        let new = self.read_tap(self.to_delay_frames);
        let output = [
            old[0] + (new[0] - old[0]) * alpha,
            old[1] + (new[1] - old[1]) * alpha,
        ];
        if self.transition_position < self.transition_length {
            self.transition_position += 1;
        } else {
            self.from_delay_frames = self.to_delay_frames;
        }
        self.write_index = (self.write_index + 1) % self.samples.len();
        output
    }
}

struct MonitorResampler {
    ring: Arc<MonitorAudioRing>,
    source_rate: f64,
    destination_rate: f64,
    phase: f64,
    previous: [f32; 2],
    next: [f32; 2],
    primed: bool,
    delay: StereoDelayLine,
    delay_ms: Arc<AtomicU32>,
}

impl MonitorResampler {
    fn new(ring: Arc<MonitorAudioRing>, source_rate: u32, destination_rate: u32, delay_ms: Arc<AtomicU32>) -> Self {
        Self {
            ring,
            source_rate: source_rate.max(1) as f64,
            destination_rate: destination_rate.max(1) as f64,
            phase: 0.0,
            previous: [0.0, 0.0],
            next: [0.0, 0.0],
            primed: false,
            delay: StereoDelayLine::new(destination_rate),
            delay_ms,
        }
    }

    fn next_frame(&mut self) -> [f32; 2] {
        if !self.primed {
            self.previous = self.ring.pop_frame().unwrap_or([0.0, 0.0]);
            self.next = self.ring.pop_frame().unwrap_or(self.previous);
            self.primed = true;
        }

        let fraction = self.phase as f32;
        let output = [
            self.previous[0] + (self.next[0] - self.previous[0]) * fraction,
            self.previous[1] + (self.next[1] - self.previous[1]) * fraction,
        ];

        // Small occupancy-based correction tracks independent Windows device
        // clocks and prevents the FIFO slowly filling or emptying over time.
        let fill_error = self.ring.len() as f64 - MONITOR_RING_TARGET as f64;
        let correction = (fill_error / MONITOR_RING_CAPACITY as f64).clamp(-0.001, 0.001);
        let step = (self.source_rate / self.destination_rate) * (1.0 + correction);
        self.phase += step;
        while self.phase >= 1.0 {
            self.previous = self.next;
            self.next = self.ring.pop_frame().unwrap_or([0.0, 0.0]);
            self.phase -= 1.0;
        }
        self.delay.process(output, self.delay_ms.load(Ordering::Relaxed))
    }
}

struct AudioCallbackContext {
    synth: *mut c_void,
    process: SynthProcess,
    midi_timing: Arc<Scheduler>,
    presentation_clock: PresentationClock,
    synth_frame_offset: usize,
    readings: Arc<PeakReadings>,
    eq_presets: crate::channel_eq::EqPresets,
    channel_eq: [crate::channel_eq::ChannelEq; METER_CHANNELS],
    song_gain: f32,
    monitor_ring: Arc<MonitorAudioRing>,
    main_delay: StereoDelayLine,
    main_delay_ms: Arc<AtomicU32>,
    monitor_delay_ms: Arc<AtomicU32>,
    main_output_enabled: Arc<AtomicBool>,
    sync_test_remaining: Arc<AtomicUsize>,
    sync_test_phase: f32,
    render_sample_rate: u32,
    dry: Vec<Vec<f32>>,
    fx: Vec<Vec<f32>>,
    mix_left: Vec<f32>,
    mix_right: Vec<f32>,
    monitor_mix_left: Vec<f32>,
    monitor_mix_right: Vec<f32>,
    metronome_rendered_frames: Arc<AtomicU64>,
    metronome_target_frame: Arc<AtomicU64>,
    metronome_interval_frames: Arc<AtomicU64>,
    metronome_beat_number: Arc<AtomicU32>,
    metronome_beats_per_bar: Arc<AtomicU32>,
    metronome_enabled: Arc<AtomicBool>,
    metronome_volume: Arc<AtomicU32>,
    metronome_click_remaining: usize,
    metronome_click_total: usize,
    metronome_phase: f32,
    metronome_frequency: f32,
}

unsafe fn render_metered_audio_block(context: &mut AudioCallbackContext, frames: usize, info: &cpal::OutputCallbackInfo) -> bool {
    if frames == 0 || frames > MAX_AUDIO_BLOCK {
        context.readings.callback_errors.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    for buffer in context.dry.iter_mut() { buffer[..frames].fill(0.0); }
    for buffer in context.fx.iter_mut() { buffer[..frames].fill(0.0); }
    context.mix_left[..frames].fill(0.0);
    context.mix_right[..frames].fill(0.0);
    context.monitor_mix_left[..frames].fill(0.0);
    context.monitor_mix_right[..frames].fill(0.0);

    let mut dry_ptrs: [*mut c_float; DRY_BUFFER_COUNT] = [std::ptr::null_mut(); DRY_BUFFER_COUNT];
    let mut fx_ptrs: [*mut c_float; FX_BUFFER_COUNT] = [std::ptr::null_mut(); FX_BUFFER_COUNT];
    for (index, buffer) in context.dry.iter_mut().enumerate() { dry_ptrs[index] = buffer.as_mut_ptr(); }
    for (index, buffer) in context.fx.iter_mut().enumerate() { fx_ptrs[index] = buffer.as_mut_ptr(); }

    let result = if context.midi_timing.routes.load(Ordering::Relaxed) == 0 {
        context.presentation_clock = PresentationClock::default();
        context.midi_timing.latency_ms.store(0, Ordering::Relaxed);
        (context.process)(context.synth, frames as c_int, FX_BUFFER_COUNT as c_int,
            fx_ptrs.as_mut_ptr(), DRY_BUFFER_COUNT as c_int, dry_ptrs.as_mut_ptr())
    } else {
        let sample_rate = f64::from(context.render_sample_rate.max(1));
        let duration = Duration::from_secs_f64(frames as f64 / sample_rate);
        let timestamp = info.timestamp();
        // CPAL's Oboe backend reports the hardware timestamp and the callback
        // in different clock domains. Use buffered frames where those values
        // cannot provide a presentation delay.
        let device_delay = if cfg!(target_os = "android") {
            None
        } else {
            timestamp.playback.duration_since(&timestamp.callback)
                .filter(|delay| !delay.is_zero() && *delay <= Duration::from_millis(500))
        }.unwrap_or_else(|| (duration * 2).clamp(Duration::from_millis(12), Duration::from_millis(100)));
        let audio_delay = if context.main_output_enabled.load(Ordering::Relaxed) {
            context.main_delay_ms.load(Ordering::Relaxed)
        } else {
            context.monitor_delay_ms.load(Ordering::Relaxed)
        };
        let latency_ms = device_delay.as_millis() as u64 + u64::from(audio_delay);
        context.midi_timing.latency_ms.store(latency_ms, Ordering::Relaxed);
        let trim = context.midi_timing.trim_ms.load(Ordering::Relaxed);
        let presentation_delay = device_delay + Duration::from_millis(u64::from(audio_delay));
        let presentation_delay = if trim < 0 {
            presentation_delay.saturating_sub(Duration::from_millis(u64::from(trim.unsigned_abs())))
        } else {
            presentation_delay + Duration::from_millis(trim as u64)
        };
        let first = context.presentation_clock.start(Instant::now(), presentation_delay, duration);
        let mut offset = 0;
        let mut result = 0;
        while offset < frames {
            // FluidSynth's sample timer advances at its 64-frame synth period.
            // Preserve the MIDI timing inside a larger device callback buffer.
            let period = 64 - ((context.synth_frame_offset + offset) % 64);
            let count = period.min(frames - offset);
            let deadline = first + Duration::from_secs_f64(offset as f64 / sample_rate);
            result = midi_timing::render_at(deadline, || (context.process)(
                context.synth, count as c_int, FX_BUFFER_COUNT as c_int, fx_ptrs.as_mut_ptr(),
                DRY_BUFFER_COUNT as c_int, dry_ptrs.as_mut_ptr(),
            ));
            if result != 0 { break; }
            for pointer in fx_ptrs.iter_mut().chain(dry_ptrs.iter_mut()) { *pointer = pointer.add(count); }
            offset += count;
        }
        result
    };
    context.synth_frame_offset = (context.synth_frame_offset + frames) % 64;
    if result != 0 {
        context.readings.callback_errors.fetch_add(1, Ordering::Relaxed);
        return false;
    }

    let independent_monitor = context.readings.monitor_mode_enabled.load(Ordering::Relaxed);
    for channel in 0..METER_CHANNELS {
        let dry_left = &context.dry[channel * 2];
        let dry_right = &context.dry[channel * 2 + 1];
        // Each effects group owns two stereo buses (reverb and chorus).
        let fx_base = channel * 4;
        let fx_left = &context.fx[fx_base];
        let fx_right = &context.fx[fx_base + 1];
        let chorus_left = &context.fx[fx_base + 2];
        let chorus_right = &context.fx[fx_base + 3];
        let (main_gain, monitor_gain) = context.readings.channel_bus_gains(channel, independent_monitor);
        let eq = &mut context.channel_eq[channel];
        let [bass, mid, treble, _] = context.readings.eq_gains[channel].load(Ordering::Relaxed).to_le_bytes();
        eq.set_gains([bass as i8, mid as i8, treble as i8], &context.eq_presets);
        let eq_active = eq.is_active();
        let mut peak = 0.0f32;
        for frame in 0..frames {
            let left = dry_left[frame] + fx_left[frame] + chorus_left[frame];
            let right = dry_right[frame] + fx_right[frame] + chorus_right[frame];
            let (left, right) = if eq_active { eq.process(left, right) } else { (left, right) };
            // Main mute affects speakers only. Monitor Send is intentionally
            // pre-mute, so a muted channel can still be heard in headphones.
            // Solo exclusion remains shared by both buses.
            if main_gain > 0.0 {
                context.mix_left[frame] += left;
                context.mix_right[frame] += right;
            }
            if independent_monitor && monitor_gain > 0.0 {
                context.monitor_mix_left[frame] += left * monitor_gain;
                context.monitor_mix_right[frame] += right * monitor_gain;
            }
            peak = peak.max(left.abs()).max(right.abs());
        }
        let previous = f32::from_bits(context.readings.linear[channel].load(Ordering::Relaxed));
        context.readings.linear[channel].store(peak.max(previous * 0.88).to_bits(), Ordering::Relaxed);
    }
    // When Monitor Mode is off, mirror the exact Main program mix (including
    // Main mute state) to the Monitor bus. The independent Monitor-only
    // metronome is intentionally disabled in this mode below.
    if !independent_monitor {
        context.monitor_mix_left[..frames].copy_from_slice(&context.mix_left[..frames]);
        context.monitor_mix_right[..frames].copy_from_slice(&context.mix_right[..frames]);
    }

    // Fade both song mixes after reverb and chorus, before adding utility tones.
    let target_gain = f32::from_bits(context.readings.song_gain.load(Ordering::Relaxed));
    if context.song_gain != 1.0 || target_gain != 1.0 {
        let gain_step = (target_gain - context.song_gain) / frames as f32;
        for frame in 0..frames {
            let gain = context.song_gain + gain_step * (frame + 1) as f32;
            context.mix_left[frame] *= gain;
            context.mix_right[frame] *= gain;
            context.monitor_mix_left[frame] *= gain;
            context.monitor_mix_right[frame] *= gain;
        }
        context.song_gain = target_gain;
    }

    // A short, low-level calibration tone is inserted at the same render frame
    // into both buses. Each endpoint's independent delay line then shifts it.
    let mut remaining = context.sync_test_remaining.load(Ordering::Relaxed);
    if remaining > 0 {
        let total = ((context.render_sample_rate as usize) * 120 / 1000).max(1);
        let fade = ((context.render_sample_rate as usize) * 8 / 1000).max(1) as f32;
        for frame in 0..frames {
            if remaining == 0 { break; }
            let elapsed = total.saturating_sub(remaining) as f32;
            let envelope = (elapsed / fade).min(1.0).min(remaining as f32 / fade).max(0.0);
            let tone = context.sync_test_phase.sin() * 0.16 * envelope;
            context.mix_left[frame] += tone;
            context.mix_right[frame] += tone;
            context.monitor_mix_left[frame] += tone;
            context.monitor_mix_right[frame] += tone;
            context.sync_test_phase += std::f32::consts::TAU * 880.0 / context.render_sample_rate.max(1) as f32;
            if context.sync_test_phase >= std::f32::consts::TAU { context.sync_test_phase -= std::f32::consts::TAU; }
            remaining -= 1;
        }
        context.sync_test_remaining.store(remaining, Ordering::Relaxed);
    }
    // Monitor-only metronome. The audio callback owns a repeating sample-clock
    // schedule, so UI polling and Tauri command latency cannot jitter individual beats.
    let block_start = context.metronome_rendered_frames.fetch_add(frames as u64, Ordering::Relaxed);
    let mut target = context.metronome_target_frame.load(Ordering::Acquire);
    let enabled = context.metronome_enabled.load(Ordering::Relaxed);
    if enabled {
        let click_total = ((context.render_sample_rate as usize) * 24 / 1000).max(1);
        let volume = f32::from_bits(context.metronome_volume.load(Ordering::Relaxed)).clamp(0.0, 1.0);
        for frame in 0..frames {
            let absolute_frame = block_start + frame as u64;
            if context.metronome_click_remaining == 0 && target != u64::MAX && absolute_frame >= target {
                // Claim this event before rendering it. If the UI has re-anchored
                // the clock concurrently, the stale event is discarded cleanly.
                let interval = context.metronome_interval_frames.load(Ordering::Acquire);
                let next_target = if interval > 0 { target.saturating_add(interval) } else { u64::MAX };
                if context.metronome_target_frame.compare_exchange(target, next_target, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                    let beat = context.metronome_beat_number.load(Ordering::Relaxed).max(1);
                    let beats_per_bar = context.metronome_beats_per_bar.load(Ordering::Relaxed).max(1);
                    let accent = beat == 1;
                    let next_beat = if beat >= beats_per_bar { 1 } else { beat + 1 };
                    context.metronome_beat_number.store(next_beat, Ordering::Relaxed);
                    target = next_target;
                    context.metronome_click_total = click_total;
                    context.metronome_click_remaining = click_total;
                    context.metronome_phase = 0.0;
                    context.metronome_frequency = if accent { 1750.0 } else { 1250.0 };
                } else {
                    target = context.metronome_target_frame.load(Ordering::Acquire);
                }
            }
            if context.metronome_click_remaining > 0 {
                let progress = 1.0 - (context.metronome_click_remaining as f32 / context.metronome_click_total.max(1) as f32);
                // Short, sharp, decaying click with a tiny attack to avoid a discontinuity.
                let envelope = (1.0 - progress).powi(2) * (progress * 24.0).min(1.0);
                let amplitude = if context.metronome_frequency > 1500.0 { 0.34 } else { 0.24 };
                let click = context.metronome_phase.sin() * envelope * amplitude * volume;
                if context.readings.monitor_mode_enabled.load(Ordering::Relaxed) {
                    context.monitor_mix_left[frame] += click;
                    context.monitor_mix_right[frame] += click;
                }
                context.metronome_phase += std::f32::consts::TAU * context.metronome_frequency / context.render_sample_rate.max(1) as f32;
                if context.metronome_phase >= std::f32::consts::TAU { context.metronome_phase -= std::f32::consts::TAU; }
                context.metronome_click_remaining -= 1;
            }
        }
    } else {
        context.metronome_click_remaining = 0;
    }
    context.monitor_ring.push_block(&context.monitor_mix_left[..frames], &context.monitor_mix_right[..frames], frames);
    true
}

fn build_float_output_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    context_ptr: usize,
) -> Result<Stream, String> {
    let channels = config.channels as usize;
    device.build_output_stream(
        config,
        move |output: &mut [f32], info| {
            let frames = output.len() / channels.max(1);
            let context = unsafe { &mut *(context_ptr as *mut AudioCallbackContext) };
            if !unsafe { render_metered_audio_block(context, frames, info) } {
                output.fill(0.0);
                return;
            }
            if !context.main_output_enabled.load(Ordering::Relaxed) {
                output.fill(0.0);
                return;
            }
            for frame in 0..frames {
                let delayed = context.main_delay.process(
                    [context.mix_left[frame], context.mix_right[frame]],
                    context.main_delay_ms.load(Ordering::Relaxed),
                );
                let level = context.readings.main_output_percent.load(Ordering::Relaxed).min(100) as f32 * 0.01;
                context.mix_left[frame] = delayed[0] * level;
                context.mix_right[frame] = delayed[1] * level;
            }
            for (frame, sample_frame) in output.chunks_exact_mut(channels).enumerate() {
                if channels == 1 {
                    sample_frame[0] = (context.mix_left[frame] + context.mix_right[frame]) * 0.5;
                } else {
                    sample_frame[0] = context.mix_left[frame].clamp(-1.0, 1.0);
                    sample_frame[1] = context.mix_right[frame].clamp(-1.0, 1.0);
                    for extra in sample_frame.iter_mut().skip(2) { *extra = 0.0; }
                }
            }
        },
        |_| {},
        None,
    ).map_err(|e| format!("Could not create the Windows audio output stream: {}", e))
}

fn build_i16_output_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    context_ptr: usize,
) -> Result<Stream, String> {
    let channels = config.channels as usize;
    device.build_output_stream(
        config,
        move |output: &mut [i16], info| {
            let frames = output.len() / channels.max(1);
            let context = unsafe { &mut *(context_ptr as *mut AudioCallbackContext) };
            if !unsafe { render_metered_audio_block(context, frames, info) } {
                output.fill(0);
                return;
            }
            if !context.main_output_enabled.load(Ordering::Relaxed) {
                output.fill(0);
                return;
            }
            for frame in 0..frames {
                let delayed = context.main_delay.process(
                    [context.mix_left[frame], context.mix_right[frame]],
                    context.main_delay_ms.load(Ordering::Relaxed),
                );
                let level = context.readings.main_output_percent.load(Ordering::Relaxed).min(100) as f32 * 0.01;
                context.mix_left[frame] = delayed[0] * level;
                context.mix_right[frame] = delayed[1] * level;
            }
            for (frame, sample_frame) in output.chunks_exact_mut(channels).enumerate() {
                let left = context.mix_left[frame].clamp(-1.0, 1.0);
                let right = context.mix_right[frame].clamp(-1.0, 1.0);
                if channels == 1 {
                    sample_frame[0] = (((left + right) * 0.5) * i16::MAX as f32) as i16;
                } else {
                    sample_frame[0] = (left * i16::MAX as f32) as i16;
                    sample_frame[1] = (right * i16::MAX as f32) as i16;
                    for extra in sample_frame.iter_mut().skip(2) { *extra = 0; }
                }
            }
        },
        |_| {},
        None,
    ).map_err(|e| format!("Could not create the Windows audio output stream: {}", e))
}

fn build_u16_output_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    context_ptr: usize,
) -> Result<Stream, String> {
    let channels = config.channels as usize;
    device.build_output_stream(
        config,
        move |output: &mut [u16], info| {
            let frames = output.len() / channels.max(1);
            let context = unsafe { &mut *(context_ptr as *mut AudioCallbackContext) };
            if !unsafe { render_metered_audio_block(context, frames, info) } {
                output.fill(u16::MAX / 2);
                return;
            }
            if !context.main_output_enabled.load(Ordering::Relaxed) {
                output.fill(u16::MAX / 2);
                return;
            }
            for frame in 0..frames {
                let delayed = context.main_delay.process(
                    [context.mix_left[frame], context.mix_right[frame]],
                    context.main_delay_ms.load(Ordering::Relaxed),
                );
                let level = context.readings.main_output_percent.load(Ordering::Relaxed).min(100) as f32 * 0.01;
                context.mix_left[frame] = delayed[0] * level;
                context.mix_right[frame] = delayed[1] * level;
            }
            for (frame, sample_frame) in output.chunks_exact_mut(channels).enumerate() {
                let left = context.mix_left[frame].clamp(-1.0, 1.0);
                let right = context.mix_right[frame].clamp(-1.0, 1.0);
                let to_u16 = |sample: f32| (((sample + 1.0) * 0.5) * u16::MAX as f32) as u16;
                if channels == 1 {
                    sample_frame[0] = to_u16((left + right) * 0.5);
                } else {
                    sample_frame[0] = to_u16(left);
                    sample_frame[1] = to_u16(right);
                    for extra in sample_frame.iter_mut().skip(2) { *extra = u16::MAX / 2; }
                }
            }
        },
        |_| {},
        None,
    ).map_err(|e| format!("Could not create the Windows audio output stream: {}", e))
}

fn build_main_output_stream_for_device(
    device: &cpal::Device,
    source_rate: u32,
    context_ptr: usize,
) -> Result<Stream, String> {
    let default = device.default_output_config().map_err(|e| {
        let name = device.name().unwrap_or_else(|_| "selected device".into());
        format!("Could not query the selected Main output ({}): {}", name, e)
    })?;

    let (config, format) = if default.sample_rate().0 == source_rate {
        (default.config(), default.sample_format())
    } else {
        // FluidSynth's render clock stays fixed while the user changes devices.
        // Select a supported native endpoint format at that exact rate; Monitor
        // already has its own resampler and therefore may use any device rate.
        let ranges = device.supported_output_configs().map_err(|e| {
            format!("Could not inspect Main output formats: {}", e)
        })?;
        let mut best: Option<(i32, cpal::SupportedStreamConfigRange)> = None;
        for range in ranges {
            if range.min_sample_rate().0 > source_rate || range.max_sample_rate().0 < source_rate {
                continue;
            }
            let format_score = match range.sample_format() {
                SampleFormat::F32 => 3,
                SampleFormat::I16 => 2,
                SampleFormat::U16 => 1,
                _ => 0,
            };
            let score = (if range.channels() >= 2 { 100 } else { 0 }) + format_score;
            if best.as_ref().map_or(true, |(best_score, _)| score > *best_score) {
                best = Some((score, range));
            }
        }
        let Some((_, range)) = best else {
            let name = device.name().unwrap_or_else(|_| "selected device".into());
            return Err(format!(
                "The selected Main device ({}) does not support the current FluidSynth render rate of {} Hz. Choose a device that supports this rate or set its Windows format to match.",
                name, source_rate
            ));
        };
        let supported = range.with_sample_rate(SampleRate(source_rate));
        (supported.config(), supported.sample_format())
    };

    match format {
        SampleFormat::F32 => build_float_output_stream(device, &config, context_ptr),
        SampleFormat::I16 => build_i16_output_stream(device, &config, context_ptr),
        SampleFormat::U16 => build_u16_output_stream(device, &config, context_ptr),
        other => Err(format!("Unsupported Windows Main output sample format: {:?}", other)),
    }
}

fn build_monitor_output_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    sample_format: SampleFormat,
    ring: Arc<MonitorAudioRing>,
    source_rate: u32,
    delay_ms: Arc<AtomicU32>,
    ring_level: Arc<AtomicU32>,
) -> Result<Stream, String> {
    let channels = config.channels as usize;
    let destination_rate = config.sample_rate.0;
    match sample_format {
        SampleFormat::F32 => {
            let mut reader = MonitorResampler::new(ring, source_rate, destination_rate, delay_ms.clone());
            let ring_level = ring_level.clone();
            device.build_output_stream(
                config,
                move |output: &mut [f32], _| {
                    reader.ring.output_frames.fetch_add((output.len() / channels.max(1)) as u64, Ordering::Relaxed);
                    for sample_frame in output.chunks_exact_mut(channels.max(1)) {
                        let mut frame = reader.next_frame();
                        let level = ring_level.load(Ordering::Relaxed).min(100) as f32 * 0.01;
                        frame[0] *= level; frame[1] *= level;
                        if channels == 1 {
                            sample_frame[0] = ((frame[0] + frame[1]) * 0.5).clamp(-1.0, 1.0);
                        } else {
                            sample_frame[0] = frame[0].clamp(-1.0, 1.0);
                            sample_frame[1] = frame[1].clamp(-1.0, 1.0);
                            for extra in sample_frame.iter_mut().skip(2) { *extra = 0.0; }
                        }
                    }
                },
                |_| {},
                None,
            ).map_err(|e| format!("Could not create the monitor/headphone output stream: {}", e))
        }
        SampleFormat::I16 => {
            let mut reader = MonitorResampler::new(ring, source_rate, destination_rate, delay_ms.clone());
            let ring_level = ring_level.clone();
            device.build_output_stream(
                config,
                move |output: &mut [i16], _| {
                    reader.ring.output_frames.fetch_add((output.len() / channels.max(1)) as u64, Ordering::Relaxed);
                    for sample_frame in output.chunks_exact_mut(channels.max(1)) {
                        let mut frame = reader.next_frame();
                        let level = ring_level.load(Ordering::Relaxed).min(100) as f32 * 0.01;
                        frame[0] *= level; frame[1] *= level;
                        let left = frame[0].clamp(-1.0, 1.0);
                        let right = frame[1].clamp(-1.0, 1.0);
                        if channels == 1 {
                            sample_frame[0] = (((left + right) * 0.5) * i16::MAX as f32) as i16;
                        } else {
                            sample_frame[0] = (left * i16::MAX as f32) as i16;
                            sample_frame[1] = (right * i16::MAX as f32) as i16;
                            for extra in sample_frame.iter_mut().skip(2) { *extra = 0; }
                        }
                    }
                },
                |_| {},
                None,
            ).map_err(|e| format!("Could not create the monitor/headphone output stream: {}", e))
        }
        SampleFormat::U16 => {
            let mut reader = MonitorResampler::new(ring, source_rate, destination_rate, delay_ms.clone());
            let ring_level = ring_level.clone();
            device.build_output_stream(
                config,
                move |output: &mut [u16], _| {
                    reader.ring.output_frames.fetch_add((output.len() / channels.max(1)) as u64, Ordering::Relaxed);
                    let to_u16 = |sample: f32| (((sample.clamp(-1.0, 1.0) + 1.0) * 0.5) * u16::MAX as f32) as u16;
                    for sample_frame in output.chunks_exact_mut(channels.max(1)) {
                        let mut frame = reader.next_frame();
                        let level = ring_level.load(Ordering::Relaxed).min(100) as f32 * 0.01;
                        frame[0] *= level; frame[1] *= level;
                        if channels == 1 {
                            sample_frame[0] = to_u16((frame[0] + frame[1]) * 0.5);
                        } else {
                            sample_frame[0] = to_u16(frame[0]);
                            sample_frame[1] = to_u16(frame[1]);
                            for extra in sample_frame.iter_mut().skip(2) { *extra = u16::MAX / 2; }
                        }
                    }
                },
                |_| {},
                None,
            ).map_err(|e| format!("Could not create the monitor/headphone output stream: {}", e))
        }
        other => Err(format!("Unsupported monitor output sample format: {:?}", other)),
    }
}

#[cfg(target_os = "android")]
pub(crate) fn android_audio_outputs(host: &cpal::Host) -> Result<Vec<(oboe::AudioDeviceInfo, cpal::Device, usize)>, String> {
    use oboe::{AudioDeviceDirection, AudioDeviceInfo, AudioDeviceType};

    // CPAL's Oboe backend enumerates this same Android list, but its public
    // devices omit the Android port ID, direction, and device type.
    let read_ports = || AudioDeviceInfo::request(AudioDeviceDirection::InputOutput);
    let ports = read_ports()?;
    let devices: Vec<_> = host.devices().map_err(|error| error.to_string())?.collect();
    let current_ports = read_ports()?;
    if !ports.iter().map(|port| port.id).eq(current_ports.iter().map(|port| port.id))
        || ports.len() != devices.len()
        || ports.iter().zip(&devices).any(|(port, device)| device.name().ok().as_deref() != Some(port.product_name.as_str()))
    {
        return Err("Audio devices changed during discovery. Refresh the audio device list.".into());
    }

    let has_speaker = ports.iter().any(|port| matches!(port.device_type, AudioDeviceType::BuiltinSpeaker));
    Ok(ports.into_iter().zip(devices)
        .filter(|(_, device)| device.supported_output_configs().is_ok_and(|mut configs| configs.next().is_some()))
        .enumerate()
        .filter(|(_, (port, _))| port.direction.is_output() && match port.device_type {
            AudioDeviceType::BuiltinEarpiece | AudioDeviceType::Telephony | AudioDeviceType::RemoteSubmix => false,
            AudioDeviceType::BuiltinSpeakerSafe => !has_speaker,
            _ => true,
        })
        .map(|(legacy_index, (port, device))| (port, device, legacy_index))
        .collect())
}

fn output_device_by_id(host: &cpal::Host, id: Option<&str>, role: &str) -> Result<cpal::Device, String> {
    if let Some(raw_id) = id.filter(|value| !value.trim().is_empty()) {
        #[cfg(target_os = "android")]
        {
            let port_id = raw_id.strip_prefix("android:").and_then(|id| id.parse::<i32>().ok());
            return android_audio_outputs(host)?.into_iter()
                .find_map(|(port, device, _)| (Some(port.id) == port_id).then_some(device))
                .ok_or_else(|| format!("The selected {} output is unavailable. Select a connected output in Preferences.", role));
        }
        #[cfg(not(target_os = "android"))]
        {
            let index = raw_id.parse::<usize>().map_err(|_| format!("Invalid {} output device selection. Refresh the device list and select it again.", role))?;
            let devices = host.output_devices().map_err(|e| format!("Could not enumerate audio output devices: {}", e))?;
            return devices.enumerate().find_map(|(device_index, device)| (device_index == index).then_some(device))
                .ok_or_else(|| format!("The selected {} output device is no longer available. Refresh the audio device list and select an available endpoint.", role));
        }
    }
    if role == "Main" {
        host.default_output_device().ok_or_else(|| "No default audio output device is available.".to_string())
    } else {
        Err("No monitor output device was selected.".into())
    }
}

pub struct FluidSynthEngine {
    api: Api,
    settings: *mut c_void,
    synth: *mut c_void,
    audio_stream: Option<Stream>,
    monitor_stream: Option<Stream>,
    audio_context: Option<Box<AudioCallbackContext>>,
    audio_context_ptr: usize,
    monitor_ring: Arc<MonitorAudioRing>,
    main_delay_ms: Arc<AtomicU32>,
    main_output_enabled: Arc<AtomicBool>,
    monitor_delay_ms: Arc<AtomicU32>,
    monitor_output_percent: Arc<AtomicU32>,
    sync_test_remaining: Arc<AtomicUsize>,
    metronome_rendered_frames: Arc<AtomicU64>,
    metronome_target_frame: Arc<AtomicU64>,
    metronome_interval_frames: Arc<AtomicU64>,
    metronome_beat_number: Arc<AtomicU32>,
    metronome_beats_per_bar: Arc<AtomicU32>,
    metronome_enabled: Arc<AtomicBool>,
    metronome_volume: Arc<AtomicU32>,
    peak_readings: Arc<PeakReadings>,
    render_sample_rate: u32,
    automatic_output: bool,
    main_device_id: Option<String>,
    monitor_device_id: Option<String>,
    player: *mut c_void,
    soundfont_id: Option<i32>,
    loaded_soundfont_ids: Vec<i32>,
    drum_kit_fallback: Arc<AtomicU64>,
    midi_loaded: bool,
    master_volume_percent: u16,
    stop_fade: Option<(Instant, Duration)>,
    stopped_seek_tick: Option<u64>,
    output_gain_db: f32,
    // Runtime FluidSynth IDs for the exact per-song channel assignments.
    // None means this channel has no explicit SoundFont assignment.
    channel_soundfont_ids: [Option<i32>; 16],
    percussion_soundfont_id: Option<i32>,
    routing_context: Option<Box<PlaybackRoutingContext>>,
    midi_timing: Arc<Scheduler>,
    external_midi_handles: [usize; 16],
    external_midi_device_ids: [Option<MidiOutputRoute>; 16],
    pub(crate) momentary_solo: Option<u8>,
    #[cfg(target_os = "windows")]
    local_midi_handles: std::collections::HashMap<u32, usize>,
}
unsafe impl Send for FluidSynthEngine {}

fn cstring(value: &str) -> Result<CString, String> {
    CString::new(value).map_err(|_| "Path or setting contains an interior NUL byte".into())
}

// Windows desktop keeps using the existing bundled FluidSynth DLL.
#[cfg(target_os = "windows")]
fn find_library() -> Result<PathBuf, String> {
    let candidate = Path::new("resources/fluidsynth/bin/libfluidsynth-3.dll");
    if candidate.exists() { return Ok(candidate.to_path_buf()); }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if let Some(dir) = exe.parent() {
        let bundled = dir.join("libfluidsynth-3.dll");
        if bundled.exists() { return Ok(bundled); }
    }
    Ok(PathBuf::from("libfluidsynth-3.dll"))
}

// Android packages native libraries in the APK's jniLibs directory. The
// Android linker resolves this SONAME and its sibling DT_NEEDED libraries.
#[cfg(target_os = "android")]
fn find_library() -> Result<PathBuf, String> {
    Ok(PathBuf::from("libfluidsynth.so"))
}

// Keep other Unix development targets buildable with the conventional SONAME.
#[cfg(all(unix, not(target_os = "android")))]
fn find_library() -> Result<PathBuf, String> {
    Ok(PathBuf::from("libfluidsynth.so"))
}

impl Api {
    unsafe fn load() -> Result<Self, String> {
        let path = find_library()?;
        let library = Library::new(&path).map_err(|e| format!(
            "Could not load FluidSynth library {}: {}. On Android, verify that the ARM64 FluidSynth libraries and libc++_shared.so are packaged in the APK.",
            path.display(), e
        ))?;
        macro_rules! sym {
            ($name:literal, $ty:ty) => {
                *library.get::<$ty>(concat!($name, "\0").as_bytes())
                    .map_err(|e| format!("FluidSynth DLL is missing symbol {}: {}", $name, e))?
            };
        }
        Ok(Api {
            settings_new: sym!("new_fluid_settings", SettingsNew),
            settings_setint: sym!("fluid_settings_setint", SettingsSetInt),
            settings_setnum: sym!("fluid_settings_setnum", SettingsSetNum),
            synth_new: sym!("new_fluid_synth", SynthNew),
            synth_sfload: sym!("fluid_synth_sfload", SynthSfload),
            synth_sfunload: library.get::<SynthSfunload>(b"fluid_synth_sfunload\0").ok().map(|symbol| *symbol),
            synth_sfont_select: library.get::<SynthSfontSelect>(b"fluid_synth_sfont_select\0").ok().map(|symbol| *symbol),
            synth_program_select: library.get::<SynthProgramSelect>(b"fluid_synth_program_select\0").ok().map(|symbol| *symbol),
            synth_get_program: library.get::<SynthGetProgram>(b"fluid_synth_get_program\0").ok().map(|symbol| *symbol),
            synth_get_sfont_by_id: library.get::<SynthGetSfontById>(b"fluid_synth_get_sfont_by_id\0").ok().map(|symbol| *symbol),
            sfont_iteration_start: library.get::<SfontIterationStart>(b"fluid_sfont_iteration_start\0").ok().map(|symbol| *symbol),
            sfont_iteration_next: library.get::<SfontIterationNext>(b"fluid_sfont_iteration_next\0").ok().map(|symbol| *symbol),
            preset_get_banknum: library.get::<PresetGetInt>(b"fluid_preset_get_banknum\0").ok().map(|symbol| *symbol),
            preset_get_num: library.get::<PresetGetInt>(b"fluid_preset_get_num\0").ok().map(|symbol| *symbol),
            preset_get_name: library.get::<PresetGetName>(b"fluid_preset_get_name\0").ok().map(|symbol| *symbol),
            synth_unset_program: library.get::<SynthUnsetProgram>(b"fluid_synth_unset_program\0").ok().map(|symbol| *symbol),
            synth_cc: sym!("fluid_synth_cc", SynthCc),
            synth_set_gain: sym!("fluid_synth_set_gain", SynthSetGain),
            synth_set_gen: sym!("fluid_synth_set_gen", SynthSetGen),
            player_set_tempo: sym!("fluid_player_set_tempo", PlayerSetTempo),
            player_set_playback_callback: sym!("fluid_player_set_playback_callback", PlayerSetPlaybackCallback),
            synth_handle_midi_event: sym!("fluid_synth_handle_midi_event", SynthHandleMidiEvent),
            midi_event_get_type: sym!("fluid_midi_event_get_type", MidiEventGetType),
            midi_event_get_channel: sym!("fluid_midi_event_get_channel", MidiEventGetInt),
            midi_event_get_control: sym!("fluid_midi_event_get_control", MidiEventGetInt),
            midi_event_get_value: sym!("fluid_midi_event_get_value", MidiEventGetInt),
            midi_event_get_program: sym!("fluid_midi_event_get_program", MidiEventGetInt),
            midi_event_get_key: sym!("fluid_midi_event_get_key", MidiEventGetInt),
            midi_event_set_key: sym!("fluid_midi_event_set_key", MidiEventSetKey),
            midi_event_get_velocity: sym!("fluid_midi_event_get_velocity", MidiEventGetInt),
            midi_event_get_pitch: sym!("fluid_midi_event_get_pitch", MidiEventGetInt),
            player_seek: sym!("fluid_player_seek", PlayerSeek),
            synth_process: sym!("fluid_synth_process", SynthProcess),
            player_new: sym!("new_fluid_player", PlayerNew),
            player_add: sym!("fluid_player_add", PlayerAdd),
            player_play: sym!("fluid_player_play", PlayerPlay),
            player_stop: sym!("fluid_player_stop", PlayerStop),
            player_join: sym!("fluid_player_join", PlayerJoin),
            player_get_current_tick: sym!("fluid_player_get_current_tick", PlayerGetTick),
            player_get_total_ticks: sym!("fluid_player_get_total_ticks", PlayerGetTotalTicks),
            delete_player: sym!("delete_fluid_player", DeleteFn),
            delete_synth: sym!("delete_fluid_synth", DeleteFn),
            delete_settings: sym!("delete_fluid_settings", DeleteFn),
            _library: library,
        })
    }
}

impl FluidSynthEngine {
    pub fn new(main_device_id: Option<&str>, monitor_device_id: Option<&str>, automatic_output: bool) -> Result<Self, String> {
        let main_device_id = if automatic_output { None } else { main_device_id };
        let monitor_device_id = if automatic_output { None } else { monitor_device_id };
        // Android and desktop now use the same dual-stream engine topology:
        // Main renders FluidSynth once; Monitor consumes the synchronized FIFO.
        // Device discovery/availability remains platform-backend dependent.

        let midi_timing = Arc::new(Scheduler::new(send_external_midi_short).map_err(|error| error.to_string())?);
        unsafe {
            let api = Api::load()?;

            // The selected Main endpoint is the single render clock. FluidSynth
            // renders once on that stream; the Monitor endpoint consumes a
            // synchronized FIFO and never advances the MIDI player itself.
            let host = cpal::default_host();
            let device = output_device_by_id(&host, main_device_id, "Main")?;
            let main_name = device.name().unwrap_or_else(|_| "Selected Main output".into());
            let supported = device.default_output_config().map_err(|e| {
                format!("Could not query the selected Main output ({}): {}", main_name, e)
            })?;
            let sample_format = supported.sample_format();
            let mut stream_config: StreamConfig = supported.config();
            if stream_config.sample_rate.0 > 96_000 {
                let ranges = device.supported_output_configs().map_err(|e| {
                    format!("Could not inspect audio formats for {}: {}", main_name, e)
                })?;
                let fallback = ranges.into_iter().find(|range| {
                    range.channels() == stream_config.channels
                        && range.sample_format() == sample_format
                        && range.min_sample_rate().0 <= 48_000
                        && range.max_sample_rate().0 >= 48_000
                });
                let Some(fallback) = fallback else {
                    return Err(format!("The selected Main device ({}) is above 96 kHz and has no compatible 48 kHz mode.", main_name));
                };
                stream_config = fallback.with_sample_rate(SampleRate(48_000)).config();
            }
            // Main and Monitor may intentionally target the same physical endpoint.
            // Keep them as independent streams/mixes; let the audio backend decide
            // whether that endpoint supports multiple concurrent output streams.
            let monitor_selection = monitor_device_id.filter(|id| !id.trim().is_empty());
            let monitor_device = match monitor_selection {
                Some(id) => Some(output_device_by_id(&host, Some(id), "Monitor")?),
                None => None,
            };
            let monitor_config = if let Some(ref monitor) = monitor_device {
                let config = monitor.default_output_config().map_err(|e| {
                    let name = monitor.name().unwrap_or_else(|_| "selected device".into());
                    format!("Could not query the selected Monitor output ({}): {}", name, e)
                })?;
                Some((config.config(), config.sample_format()))
            } else { None };
            let output_sample_rate = stream_config.sample_rate.0;
            let settings = (api.settings_new)();
            if settings.is_null() { return Err("FluidSynth could not create settings.".into()); }
            // Keep FluidSynth's player from performing its automatic synth reset
            // when a song ends. Pixel Synth owns and reapplies channel routing.
            let reset_synth_key = cstring("player.reset-synth")?;
            if (api.settings_setint)(settings, reset_synth_key.as_ptr(), 0) != 0 {
                (api.delete_settings)(settings);
                return Err("FluidSynth rejected player.reset-synth=0; per-channel routing cannot be guaranteed.".into());
            }

            let rate = cstring("synth.sample-rate")?;
            let audio_groups_key = cstring("synth.audio-groups")?;
            let audio_channels_key = cstring("synth.audio-channels")?;
            let effects_groups_key = cstring("synth.effects-groups")?;
            let effects_channels_key = cstring("synth.effects-channels")?;
            if (api.settings_setnum)(settings, rate.as_ptr(), output_sample_rate as f64) != 0 {
                (api.delete_settings)(settings);
                return Err(format!("FluidSynth rejected the output sample rate {} Hz.", output_sample_rate));
            }
            // A separate dry and effects group for every MIDI channel.
            if (api.settings_setint)(settings, audio_groups_key.as_ptr(), 16) != 0
                || (api.settings_setint)(settings, audio_channels_key.as_ptr(), 16) != 0
                || (api.settings_setint)(settings, effects_groups_key.as_ptr(), 16) != 0
                || (api.settings_setint)(settings, effects_channels_key.as_ptr(), 2) != 0 {
                (api.delete_settings)(settings);
                return Err("FluidSynth rejected the 16-channel audio-rendering settings required for peak metering.".into());
            }

            let synth = (api.synth_new)(settings);
            if synth.is_null() {
                (api.delete_settings)(settings);
                return Err("FluidSynth could not create the synthesizer.".into());
            }
            let peak_readings = Arc::new(PeakReadings::new());
            let monitor_ring = Arc::new(MonitorAudioRing::new());
            let main_delay_ms = Arc::new(AtomicU32::new(0));
            let monitor_delay_ms = Arc::new(AtomicU32::new(0));
            let monitor_output_percent = Arc::new(AtomicU32::new(100));
            let sync_test_remaining = Arc::new(AtomicUsize::new(0));
            let metronome_rendered_frames = Arc::new(AtomicU64::new(0));
            let metronome_target_frame = Arc::new(AtomicU64::new(u64::MAX));
            let metronome_interval_frames = Arc::new(AtomicU64::new(0));
            let metronome_beat_number = Arc::new(AtomicU32::new(1));
            let metronome_beats_per_bar = Arc::new(AtomicU32::new(4));
            let metronome_enabled = Arc::new(AtomicBool::new(false));
            let metronome_volume = Arc::new(AtomicU32::new(0.65f32.to_bits()));
            // A missing Main selection keeps the internal render clock alive on
            // Windows' default endpoint but outputs silence to that endpoint.
            let main_output_enabled = Arc::new(AtomicBool::new(
                automatic_output || cfg!(target_os = "android")
                    || main_device_id.filter(|id| !id.trim().is_empty()).is_some()
            ));
            let mut audio_context = Box::new(AudioCallbackContext {
                midi_timing: midi_timing.clone(),
                presentation_clock: PresentationClock::default(),
                synth_frame_offset: 0,
                synth,
                process: api.synth_process,
                readings: peak_readings.clone(),
                eq_presets: crate::channel_eq::EqPresets::new(output_sample_rate),
                channel_eq: std::array::from_fn(|_| crate::channel_eq::ChannelEq::default()),
                song_gain: 1.0,
                monitor_ring: monitor_ring.clone(),
                main_delay: StereoDelayLine::new(output_sample_rate),
                main_delay_ms: main_delay_ms.clone(),
                monitor_delay_ms: monitor_delay_ms.clone(),
                main_output_enabled: main_output_enabled.clone(),
                sync_test_remaining: sync_test_remaining.clone(),
                sync_test_phase: 0.0,
                render_sample_rate: output_sample_rate,
                dry: (0..DRY_BUFFER_COUNT).map(|_| vec![0.0; MAX_AUDIO_BLOCK]).collect(),
                fx: (0..FX_BUFFER_COUNT).map(|_| vec![0.0; MAX_AUDIO_BLOCK]).collect(),
                mix_left: vec![0.0; MAX_AUDIO_BLOCK],
                mix_right: vec![0.0; MAX_AUDIO_BLOCK],
                monitor_mix_left: vec![0.0; MAX_AUDIO_BLOCK],
                monitor_mix_right: vec![0.0; MAX_AUDIO_BLOCK],
                metronome_rendered_frames: metronome_rendered_frames.clone(),
                metronome_target_frame: metronome_target_frame.clone(),
                metronome_interval_frames: metronome_interval_frames.clone(),
                metronome_beat_number: metronome_beat_number.clone(),
                metronome_beats_per_bar: metronome_beats_per_bar.clone(),
                metronome_enabled: metronome_enabled.clone(),
                metronome_volume: metronome_volume.clone(),
                metronome_click_remaining: 0,
                metronome_click_total: 1,
                metronome_phase: 0.0,
                metronome_frequency: 1050.0,
            });
            let callback_data = (&mut *audio_context) as *mut AudioCallbackContext as usize;
            let stream_result = match sample_format {
                SampleFormat::F32 => build_float_output_stream(&device, &stream_config, callback_data),
                SampleFormat::I16 => build_i16_output_stream(&device, &stream_config, callback_data),
                SampleFormat::U16 => build_u16_output_stream(&device, &stream_config, callback_data),
                other => Err(format!("Unsupported Windows Main output sample format: {:?}", other)),
            };
            let audio_stream = match stream_result {
                Ok(stream) => stream,
                Err(error) => {
                    drop(audio_context);
                    (api.delete_synth)(synth);
                    (api.delete_settings)(settings);
                    return Err(error);
                }
            };

            let monitor_stream = if let (Some(monitor), Some((config, format))) = (monitor_device.as_ref(), monitor_config) {
                match build_monitor_output_stream(monitor, &config, format, monitor_ring.clone(), output_sample_rate, monitor_delay_ms.clone(), monitor_output_percent.clone()) {
                    Ok(stream) => Some(stream),
                    Err(error) => {
                        drop(audio_stream);
                        drop(audio_context);
                        (api.delete_synth)(synth);
                        (api.delete_settings)(settings);
                        return Err(error);
                    }
                }
            } else { None };

            // Start the monitor consumer first. It emits silence until the Main
            // render callback publishes its first block into the FIFO.
            if let Some(stream) = monitor_stream.as_ref() {
                if let Err(error) = stream.play() {
                    drop(monitor_stream);
                    drop(audio_stream);
                    drop(audio_context);
                    (api.delete_synth)(synth);
                    (api.delete_settings)(settings);
                    return Err(format!("Could not start the selected Monitor output stream: {}", error));
                }
            }
            if let Err(error) = audio_stream.play() {
                drop(monitor_stream);
                drop(audio_stream);
                drop(audio_context);
                (api.delete_synth)(synth);
                (api.delete_settings)(settings);
                return Err(format!("Could not start the selected Main output stream: {}", error));
            }
            Ok(Self {
                api, settings, synth,
                audio_stream: Some(audio_stream),
                monitor_stream,
                audio_context: Some(audio_context),
                audio_context_ptr: callback_data,
                monitor_ring: monitor_ring.clone(),
                main_delay_ms,
                main_output_enabled,
                monitor_delay_ms,
                monitor_output_percent,
                sync_test_remaining,
                metronome_rendered_frames,
                metronome_target_frame,
                metronome_interval_frames,
                metronome_beat_number,
                metronome_beats_per_bar,
                metronome_enabled,
                metronome_volume,
                peak_readings,
                render_sample_rate: output_sample_rate,
                automatic_output,
                main_device_id: main_device_id.filter(|id| !id.trim().is_empty()).map(str::to_owned),
                monitor_device_id: monitor_selection.map(str::to_owned),
                player: std::ptr::null_mut(),
                soundfont_id: None,
                loaded_soundfont_ids: Vec::new(),
                drum_kit_fallback: Arc::new(AtomicU64::new(0)),
                midi_loaded: false,
                master_volume_percent: 200,
                stop_fade: None,
                stopped_seek_tick: None,
                output_gain_db: 0.0,
                channel_soundfont_ids: [None; 16],
                percussion_soundfont_id: None,
                routing_context: None,
                midi_timing,
                external_midi_handles: [0; 16],
                external_midi_device_ids: [None; 16],
                momentary_solo: None,
                #[cfg(target_os = "windows")]
                local_midi_handles: std::collections::HashMap::new(),
            })
        }
    }

    fn soundfont_order_with_preferred(&self, preferred_id: Option<i32>) -> Vec<i32> {
        let mut ids = Vec::with_capacity(self.loaded_soundfont_ids.len() + 1);
        if let Some(id) = preferred_id.filter(|id| *id >= 0) { ids.push(id); }
        for &id in &self.loaded_soundfont_ids {
            if id >= 0 && !ids.contains(&id) { ids.push(id); }
        }
        ids.truncate(MAX_ROUTING_SOUNDFONTS);
        ids
    }

    fn select_preset_with_fallback_for_engine(
        &self,
        channel: u8,
        preferred_id: Option<i32>,
        bank: i32,
        program: i32,
        allow_piano_fallback: bool,
    ) -> Option<(i32, i32, i32)> {
        let ids = self.soundfont_order_with_preferred(preferred_id);
        if ids.is_empty() { return None; }
        unsafe {
            select_preset_with_fallback(
                self.api.synth_program_select?, self.synth, channel as c_int, &ids,
                bank, program, allow_piano_fallback, read_drum_kit_fallback(&self.drum_kit_fallback),
            )
        }
    }

    fn find_drum_kit_fallback(&self) -> Option<(i32, i32)> {
        let get_sfont = self.api.synth_get_sfont_by_id?;
        let iter_start = self.api.sfont_iteration_start?;
        let iter_next = self.api.sfont_iteration_next?;
        let get_bank = self.api.preset_get_banknum?;
        let get_program = self.api.preset_get_num?;
        unsafe {
            for &id in &self.loaded_soundfont_ids {
                let soundfont = get_sfont(self.synth, id);
                if soundfont.is_null() { continue; }
                iter_start(soundfont);
                loop {
                    let preset = iter_next(soundfont);
                    if preset.is_null() { break; }
                    if get_bank(preset) == 128 {
                        let program = get_program(preset);
                        if (1..=127).contains(&program) {
                            return Some((id, program));
                        }
                    }
                }
            }
        }
        None
    }

    fn publish_soundfont_priority_order(&self) {
        // Keep preset enumeration off the audio callback. Publish the ID
        // and program together so a priority change cannot mix their values.
        let kit = self.find_drum_kit_fallback().map_or(0, |(id, program)| {
            ((id as u64 + 1) << 7) | program as u64
        });
        self.drum_kit_fallback.store(kit, Ordering::Release);
        if let Some(context) = self.routing_context.as_ref() {
            context.set_soundfont_priority_order(&self.loaded_soundfont_ids);
        }
    }

    /// Return bank-0 melodic programs present in every currently loaded SoundFont.
    /// The selector intentionally uses the intersection so choosing a program is
    /// valid regardless of which loaded SoundFont has priority for a channel.
    pub fn list_common_soundfont_programs(&self) -> Result<Vec<(u8, String)>, String> {
        let get_sfont = self.api.synth_get_sfont_by_id.ok_or("FluidSynth preset enumeration is unavailable in this build.")?;
        let iter_start = self.api.sfont_iteration_start.ok_or("FluidSynth preset enumeration is unavailable in this build.")?;
        let iter_next = self.api.sfont_iteration_next.ok_or("FluidSynth preset enumeration is unavailable in this build.")?;
        let get_bank = self.api.preset_get_banknum.ok_or("FluidSynth preset enumeration is unavailable in this build.")?;
        let get_num = self.api.preset_get_num.ok_or("FluidSynth preset enumeration is unavailable in this build.")?;
        let get_name = self.api.preset_get_name.ok_or("FluidSynth preset enumeration is unavailable in this build.")?;
        if self.loaded_soundfont_ids.is_empty() { return Ok(Vec::new()); }
        let mut common: Option<std::collections::BTreeMap<u8, String>> = None;
        unsafe {
            for &sfid in &self.loaded_soundfont_ids {
                let sfont = get_sfont(self.synth, sfid);
                if sfont.is_null() { return Err(format!("Could not inspect loaded SoundFont ID {}.", sfid)); }
                iter_start(sfont);
                let mut found = std::collections::BTreeMap::new();
                loop {
                    let preset = iter_next(sfont);
                    if preset.is_null() { break; }
                    if get_bank(preset) != 0 { continue; }
                    let program = get_num(preset);
                    if !(0..=127).contains(&program) { continue; }
                    let name_ptr = get_name(preset);
                    let name = if name_ptr.is_null() { format!("Program {}", program + 1) } else { CStr::from_ptr(name_ptr).to_string_lossy().into_owned() };
                    found.entry(program as u8).or_insert(name);
                }
                common = Some(match common {
                    None => found,
                    Some(previous) => previous.into_iter().filter(|(program, _)| found.contains_key(program)).collect(),
                });
            }
        }
        Ok(common.unwrap_or_default().into_iter().map(|(program, name)| (program, name)).collect())
    }

    pub fn set_soundfont_priority_order(&mut self, ordered_ids: &[i32]) -> Result<(), String> {
        let mut unique = Vec::with_capacity(ordered_ids.len());
        for &id in ordered_ids {
            if id >= 0 && !unique.contains(&id) { unique.push(id); }
        }
        self.loaded_soundfont_ids = unique;
        self.loaded_soundfont_ids.truncate(MAX_ROUTING_SOUNDFONTS);
        self.soundfont_id = self.loaded_soundfont_ids.first().copied();
        self.publish_soundfont_priority_order();
        for channel in 0..16u8 {
            if self.channel_soundfont_ids[channel as usize].is_none() {
                let _ = self.clear_channel_soundfont(channel);
            }
        }
        Ok(())
    }

    pub fn set_percussion_soundfont_id(&mut self, id: Option<i32>) {
        if self.percussion_soundfont_id == id { return; }
        self.percussion_soundfont_id = id;
        if let Some(context) = self.routing_context.as_ref() {
            context.percussion_soundfont_id.store(id.unwrap_or(-1), Ordering::Release);
        }
        for channel in [9, 10] {
            if self.channel_soundfont_ids[channel].is_none() {
                let _ = self.clear_channel_soundfont(channel as u8);
            }
        }
    }

    pub fn load_soundfont(&mut self, path: &str) -> Result<i32, String> {
        if !Path::new(path).is_file() { return Err(format!("SoundFont file not found: {}", path)); }
        let path_c = cstring(path)?;
        // Loading a library SoundFont must NOT silently assign it to every
        // MIDI channel. Channel assignments are explicit and are restored from
        // each song's saved profile. Keep reset_presets=0 for every load.
        let id = unsafe { (self.api.synth_sfload)(self.synth, path_c.as_ptr(), 0) };
        if id < 0 { return Err("FluidSynth failed to load this SoundFont. Check its format.".into()); }
        // The first loaded SoundFont starts as the library priority default. Later
        // imports do not silently replace it; explicit priority changes do.
        if !self.loaded_soundfont_ids.contains(&id) {
            self.loaded_soundfont_ids.push(id);
        }
        if self.soundfont_id.is_none() {
            self.soundfont_id = Some(id);
        }
        self.publish_soundfont_priority_order();
        // sfload can refresh preset state even with reset_presets=0. Reassert
        // every explicit channel route after the library changes.
        self.reapply_channel_soundfonts()?;
        Ok(id)
    }

    pub fn set_priority_default_soundfont_id(&mut self, soundfont_id: Option<i32>) -> Result<(), String> {
        self.soundfont_id = soundfont_id;
        if let Some(id) = soundfont_id {
            self.loaded_soundfont_ids.retain(|existing| *existing != id);
            self.loaded_soundfont_ids.insert(0, id);
        }
        self.publish_soundfont_priority_order();
        // Only inherited channels follow priority changes. Explicit channel
        // overrides remain attached to their selected SoundFont IDs.
        for channel in 0..16u8 {
            if self.channel_soundfont_ids[channel as usize].is_none() {
                if let Err(error) = self.clear_channel_soundfont(channel) {
                    if !error.contains("does not contain") { return Err(error); }
                }
            }
        }
        Ok(())
    }

    pub fn unload_soundfont(&mut self, soundfont_id: i32, fallback_id: Option<i32>) -> Result<(), String> {
        let unload = self.api.synth_sfunload.ok_or_else(|| "This FluidSynth DLL does not export fluid_synth_sfunload; SoundFont removal is unavailable in this build.".to_string())?;
        // Do not replace a deleted per-channel assignment with the fallback
        // SoundFont. Clear only channels that explicitly referenced this ID.
        for channel in 0..16u8 {
            if self.channel_soundfont_ids[channel as usize] == Some(soundfont_id) {
                self.clear_channel_soundfont(channel)?;
            }
        }
        let result = unsafe { unload(self.synth, soundfont_id, 0) };
        if result != 0 { return Err(format!("FluidSynth could not unload SoundFont ID {}.", soundfont_id)); }
        self.loaded_soundfont_ids.retain(|id| *id != soundfont_id);
        if self.soundfont_id == Some(soundfont_id) {
            self.soundfont_id = fallback_id;
        }
        if let Some(id) = self.soundfont_id {
            self.loaded_soundfont_ids.retain(|existing| *existing != id);
            self.loaded_soundfont_ids.insert(0, id);
        }
        self.publish_soundfont_priority_order();
        if self.percussion_soundfont_id == Some(soundfont_id) {
            self.set_percussion_soundfont_id(None);
        }
        self.reapply_channel_soundfonts()?;
        Ok(())
    }

    pub fn load_midi(&mut self, path: &str, detected_percussion: [bool; 16], midi_output_level: MidiOutputLevel) -> Result<(), String> {
        if !Path::new(path).is_file() { return Err(format!("MIDI file not found: {}", path)); }
        self.clear_player();
        // A newly loaded song must not inherit explicit routes, bank selects,
        // or program numbers from the previous song. In particular, never
        // attempt to select the old song's bank 2/program 0 from the new song's
        // priority-default SoundFont: that stale state used to abort loading.
        self.channel_soundfont_ids = [None; 16];
        for channel in 0..16u8 {
            let percussion = detected_percussion[channel as usize];
            let bank_msb = if percussion { 1 } else { 0 };
            unsafe {
                (self.api.synth_cc)(self.synth, channel as c_int, 64, 0);
                (self.api.synth_cc)(self.synth, channel as c_int, 120, 0);
                (self.api.synth_cc)(self.synth, channel as c_int, 123, 0);
                (self.api.synth_cc)(self.synth, channel as c_int, 0, bank_msb);
                (self.api.synth_cc)(self.synth, channel as c_int, 32, 0);
            }
            let bank = if percussion { 128 } else { 0 };
            let preferred = if uses_percussion_soundfont(channel as usize, detected_percussion[channel as usize], percussion) {
                self.percussion_soundfont_id.or(self.soundfont_id)
            } else { self.soundfont_id };
            let selected = self.select_preset_with_fallback_for_engine(
                channel, preferred, bank, 0, !percussion,
            );
            if selected.is_none() {
                if let Some(unset) = self.api.synth_unset_program {
                    unsafe { let _ = unset(self.synth, channel as c_int); }
                }
            }
        }
        for channel in 0..16 {
            unsafe { (self.api.synth_set_gen)(self.synth, channel, 51, 0.0); }
        }
        let path_c = cstring(path)?;
        let player = unsafe { (self.api.player_new)(self.synth) };
        if player.is_null() { return Err("FluidSynth could not create a MIDI player.".into()); }

        // Install a playback callback BEFORE adding/playing the MIDI. The
        // callback intercepts Program Change events and resolves them against
        // the exact per-channel SoundFont ID, rather than the global main SF.
        let program_select = self.api.synth_program_select.ok_or_else(|| {
            "This FluidSynth DLL does not export fluid_synth_program_select; exact per-channel routing is unavailable.".to_string()
        })?;
        let mut routing = Box::new(PlaybackRoutingContext::new(
            self.drum_kit_fallback.clone(),
            self.midi_timing.clone(),
            self.synth,
            self.api.synth_handle_midi_event,
            program_select,
            self.api.synth_unset_program,
            self.api.midi_event_get_type,
            self.api.midi_event_get_channel,
            self.api.midi_event_get_control,
            self.api.midi_event_get_value,
            self.api.midi_event_get_program,
            self.api.midi_event_get_key,
            self.api.midi_event_set_key,
            self.api.midi_event_get_velocity,
            self.api.midi_event_get_pitch,
            self.soundfont_id,
            self.percussion_soundfont_id,
            &self.loaded_soundfont_ids,
            detected_percussion,
            midi_output_level,
        ));
        for channel in 0..16 {
            routing.external_outputs[channel].store(self.external_midi_handles[channel], Ordering::Release);
        }
        let callback_data = (&mut *routing) as *mut PlaybackRoutingContext as *mut c_void;
        let callback_result = unsafe {
            (self.api.player_set_playback_callback)(player, route_midi_playback_event, callback_data)
        };
        if callback_result != 0 {
            unsafe { (self.api.delete_player)(player); }
            return Err("FluidSynth could not install the per-channel MIDI routing callback.".into());
        }

        let result = unsafe { (self.api.player_add)(player, path_c.as_ptr()) };
        if result != 0 {
            unsafe { (self.api.delete_player)(player); }
            return Err("FluidSynth could not parse/add this MIDI file.".into());
        }
        self.routing_context = Some(routing);
        self.player = player;
        self.midi_loaded = true;
        Ok(())
    }

    pub fn is_detected_percussion(&self, channel: usize) -> bool {
        self.routing_context.as_ref()
            .and_then(|context| context.detected_percussion.get(channel))
            .is_some_and(|detected| detected.load(Ordering::Acquire) == 1)
    }

    pub fn detected_percussion_channels(&self) -> Vec<bool> {
        self.routing_context.as_ref()
            .map(|context| context.detected_percussion_channels())
            .unwrap_or_else(|| (0..16).map(|channel| channel == 9).collect())
    }

    pub fn set_channel_percussion_modes(&mut self, modes: &[Option<bool>]) -> Result<Vec<String>, String> {
        if modes.len() != 16 { return Err("Expected 16 channel percussion modes.".into()); }
        let context = self.routing_context.as_ref().ok_or("Load a MIDI song before changing channel modes.")?;
        let mut warnings = Vec::new();
        for (channel, mode) in modes.iter().enumerate() {
            let override_value = match mode { None => -1, Some(false) => 0, Some(true) => 1 };
            context.percussion_override[channel].store(override_value, Ordering::Release);
            let preferred = context.preferred_soundfont_for_channel(channel);
            if preferred < 0 { continue; }
            let bank = context.bank_for(channel);
            let program = context.programs[channel].load(Ordering::Acquire).clamp(0, 127);
            let (ids, count) = context.ordered_soundfont_ids(preferred);
            let selected = unsafe {
                select_preset_with_fallback(
                    context.program_select, context.synth, channel as c_int, &ids[..count], bank, program,
                    !context.is_percussion(channel), read_drum_kit_fallback(&context.drum_kit_fallback),
                )
            };
            if selected.is_none() {
                if let Some(unset) = context.unset_program {
                    unsafe { let _ = unset(self.synth, channel as c_int); }
                }
                warnings.push(format!(
                    "Channel {}: no loaded SoundFont contains bank {} / program {} or a suitable fallback.",
                    channel + 1, bank, program
                ));
            }
        }
        Ok(warnings)
    }

    pub fn play(&mut self) -> Result<(), String> {
        if self.player.is_null() { return Err("Load a MIDI file first.".into()); }
        self.clear_stop_fade();
        // A previous playback pass may have changed bank/program state (for
        // example, a late-song bank select to bank 2). Restore each channel's
        // MIDI-load defaults before rebuilding its SoundFont preset. The MIDI
        // player will replay its own bank/program events from the start.
        if let Some(context) = self.routing_context.as_ref() {
            context.reset_for_playback_restart();
            for channel in 0..16 {
                let bank_msb = if context.is_percussion(channel) { 1 } else { 0 };
                unsafe {
                    (self.api.synth_cc)(self.synth, channel as c_int, 0, bank_msb);
                    (self.api.synth_cc)(self.synth, channel as c_int, 32, 0);
                }
            }
        }
        // Reassert the exact saved channel-to-SoundFont routing immediately
        // before the MIDI player starts, using the reset state rather than
        // stale bank/program values from the previous pass.
        self.reapply_channel_soundfonts()?;
        self.midi_timing.playing.store(true, Ordering::Release);
        let result = unsafe { (self.api.player_play)(self.player) };
        if result != 0 {
            self.midi_timing.playing.store(false, Ordering::Release);
            return Err("FluidSynth could not start MIDI playback.".into());
        }
        self.stopped_seek_tick = None;
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(), String> {
        if self.player.is_null() { return Err("No MIDI is loaded.".into()); }
        self.midi_timing.playing.store(false, Ordering::Release);
        let result = unsafe { (self.api.player_stop)(self.player) };
        let silence = if self.stop_fade.take().is_some() {
            self.peak_readings.song_gain.store(0.0f32.to_bits(), Ordering::Relaxed);
            self.panic_midi()
        } else {
            self.panic_external_midi();
            Ok(())
        };
        if result != 0 { return Err("FluidSynth reported an error while stopping playback.".into()); }
        silence
    }

    /// Applies mixer values using MIDI CC7 (volume) and CC10 (pan).
    /// The stock FluidSynth MIDI player can later send its own CC messages;
    /// the custom scheduler phase will make user mixer values authoritative.
    pub fn set_output_delays(&mut self, main_ms: u32, monitor_ms: u32) -> Result<(), String> {
        let (main_ms, monitor_ms) = if self.automatic_output { (0, 0) } else { (main_ms, monitor_ms) };
        self.main_delay_ms.store(main_ms.min(1000), Ordering::Relaxed);
        self.monitor_delay_ms.store(monitor_ms.min(1000), Ordering::Relaxed);
        Ok(())
    }

    pub fn set_midi_timing_trim(&self, trim_ms: i32) {
        self.midi_timing.trim_ms.store(trim_ms.clamp(-250, 500), Ordering::Relaxed);
    }

    pub fn midi_timing_latency_ms(&self) -> u64 {
        self.midi_timing.latency_ms.load(Ordering::Relaxed)
    }

    pub fn set_monitor_metronome(&mut self, enabled: bool, volume: f32) {
        self.metronome_enabled.store(enabled, Ordering::Release);
        self.metronome_volume.store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Release);
        if !enabled { self.metronome_target_frame.store(u64::MAX, Ordering::Release); }
    }

    pub fn schedule_monitor_metronome(&mut self, delay_micros: u32, interval_micros: u32, beat_number: u8, beats_per_bar: u8) {
        if !self.metronome_enabled.load(Ordering::Acquire) { return; }
        // Keep sub-millisecond precision when converting the MIDI beat clock to
        // the audio device's sample clock.
        let delay_frames = (delay_micros.min(2_000_000) as u64 * self.render_sample_rate as u64) / 1_000_000;
        let interval_frames = (interval_micros.max(50_000) as u64 * self.render_sample_rate as u64) / 1_000_000;
        let target = self.metronome_rendered_frames.load(Ordering::Acquire).saturating_add(delay_frames);
        self.metronome_interval_frames.store(interval_frames.max(1), Ordering::Release);
        self.metronome_beats_per_bar.store(beats_per_bar.max(1) as u32, Ordering::Release);
        self.metronome_beat_number.store(beat_number.max(1) as u32, Ordering::Release);
        self.metronome_target_frame.store(target, Ordering::Release);
    }

    pub fn cancel_monitor_metronome(&mut self) {
        self.metronome_target_frame.store(u64::MAX, Ordering::Release);
        self.metronome_interval_frames.store(0, Ordering::Release);
    }

    pub fn play_output_sync_test(&mut self) -> Result<(), String> {
        let frames = (self.render_sample_rate as usize * 120 / 1000).max(1);
        self.sync_test_remaining.store(frames, Ordering::Release);
        Ok(())
    }

    pub fn audio_render_progress(&self) -> (u64, Option<u64>) {
        let main = self.metronome_rendered_frames.load(Ordering::Relaxed);
        let monitor = self.monitor_device_id.as_ref()
            .map(|_| self.monitor_ring.output_frames.load(Ordering::Relaxed));
        (main, monitor)
    }

    /// Master level plus independent output gain in dB. The final gain is clamped
    /// to a safe FluidSynth range to avoid invalid values; clipping is still possible.
    pub fn set_master_volume(&mut self, percent: u16, output_gain_db: f32) -> Result<(), String> {
        self.master_volume_percent = percent.min(300);
        self.output_gain_db = output_gain_db.clamp(-12.0, 12.0);
        let gain_db = if self.automatic_output { 0.0 } else { self.output_gain_db };
        let linear = 0.2f32 * (self.master_volume_percent as f32 / 100.0)
            * 10.0f32.powf(gain_db / 20.0);
        unsafe { (self.api.synth_set_gain)(self.synth, linear.clamp(0.0, 2.0)); }
        Ok(())
    }

    pub fn finish_stop_fade(&mut self) -> Result<(), String> {
        if self.stop_fade.is_some() {
            self.stop()?;
            self.cancel_monitor_metronome();
        }
        Ok(())
    }

    pub fn stop_fade(&mut self, duration: Duration) -> Option<(Instant, Duration)> {
        if self.stop_fade.is_none() && !duration.is_zero() {
            self.stop_fade = Some((Instant::now(), duration));
        }
        self.stop_fade
    }

    pub fn update_stop_fade(&mut self, started: Instant, level: f32) -> bool {
        if !self.stop_fade.is_some_and(|(active, _)| active == started) {
            return false;
        }
        self.peak_readings.song_gain.store(level.to_bits(), Ordering::Relaxed);
        true
    }

    fn clear_stop_fade(&mut self) {
        self.stop_fade = None;
        self.peak_readings.song_gain.store(1.0f32.to_bits(), Ordering::Relaxed);
    }

    /// Emergency MIDI panic: release sounding notes and sustain on every
    /// channel without stopping or resetting the MIDI player timeline.
    /// Subsequent MIDI events continue to play normally.
    pub fn panic_midi(&mut self) -> Result<(), String> {
        self.panic_external_midi();
        for channel in 0..16 {
            unsafe {
                let sustain = (self.api.synth_cc)(self.synth, channel, 64, 0);
                let all_sounds_off = (self.api.synth_cc)(self.synth, channel, 120, 0);
                let all_notes_off = (self.api.synth_cc)(self.synth, channel, 123, 0);
                if sustain != 0 || all_sounds_off != 0 || all_notes_off != 0 {
                    return Err(format!("FluidSynth could not fully panic MIDI channel {}.", channel + 1));
                }
            }
        }
        Ok(())
    }

    pub fn set_output_devices(
        &mut self,
        main_device_id: Option<&str>,
        monitor_device_id: Option<&str>,
        automatic_output: bool,
    ) -> Result<String, String> {
        // Reuse the existing transactional endpoint switch on Android too.
        // Replacement streams are opened before the current streams are paused,
        // so a failed device change leaves the active outputs intact.

        let normalize = |id: Option<&str>| {
            id.filter(|value| !value.trim().is_empty()).map(|value| value.trim().to_owned())
        };
        let next_main_id = if automatic_output { None } else { normalize(main_device_id) };
        let next_monitor_id = if automatic_output { None } else { normalize(monitor_device_id) };
        let main_changed = next_main_id != self.main_device_id;
        let monitor_changed = next_monitor_id != self.monitor_device_id;
        if !main_changed && !monitor_changed && automatic_output == self.automatic_output {
            return Ok("Selected audio devices are already active.".into());
        }

        let host = cpal::default_host();
        let context_ptr = self.audio_context_ptr;
        // Keep a separate Arc so a Monitor-only switch never borrows the
        // callback context while the Main audio thread is mutating it.
        let monitor_ring = self.monitor_ring.clone();

        // Build replacement streams first. If a device cannot be opened, the
        // currently playing streams remain untouched.
        let replacement_main = if main_changed {
            let device = output_device_by_id(&host, next_main_id.as_deref(), "Main")?;
            Some(build_main_output_stream_for_device(&device, self.render_sample_rate, context_ptr)?)
        } else { None };

        let replacement_monitor = if monitor_changed {
            match next_monitor_id.as_deref() {
                Some(id) => {
                    let device = output_device_by_id(&host, Some(id), "Monitor")?;
                    let supported = device.default_output_config().map_err(|e| {
                        let name = device.name().unwrap_or_else(|_| "selected device".into());
                        format!("Could not query the selected Monitor output ({}): {}", name, e)
                    })?;
                    Some(build_monitor_output_stream(
                        &device,
                        &supported.config(),
                        supported.sample_format(),
                        monitor_ring.clone(),
                        self.render_sample_rate,
                        self.monitor_delay_ms.clone(),
                        self.monitor_output_percent.clone(),
                    )?)
                }
                None => None,
            }
        } else { None };

        // Android can invalidate a CPAL stream when Bluetooth, USB, or wired
        // routing changes. Calling pause() on that stale stream returns
        // "device associated with the stream is no longer available".
        // It is not a failure of the newly selected endpoint. Release the
        // invalid stream and continue with the already-created replacement.
        let mut old_main_paused = false;
        let mut old_monitor_paused = false;
        if main_changed {
            if let Some(stream) = self.audio_stream.as_ref() {
                match stream.pause() {
                    Ok(()) => old_main_paused = true,
                    Err(error) => {
                        #[cfg(target_os = "android")]
                        {
                            // Stop owning the stale callback before the new
                            // Main callback is allowed to render FluidSynth.
                            self.audio_stream.take();
                        }
                        #[cfg(not(target_os = "android"))]
                        return Err(format!("Could not pause the current Main output before switching devices: {}", error));
                        #[cfg(target_os = "android")]
                        eprintln!("GNSynth: discarding disconnected Main output during switch: {}", error);
                    }
                }
            }
        }
        if monitor_changed {
            if let Some(stream) = self.monitor_stream.as_ref() {
                match stream.pause() {
                    Ok(()) => old_monitor_paused = true,
                    Err(error) => {
                        #[cfg(target_os = "android")]
                        {
                            self.monitor_stream.take();
                            eprintln!("GNSynth: discarding disconnected Monitor output during switch: {}", error);
                        }
                        #[cfg(not(target_os = "android"))]
                        {
                            if old_main_paused { if let Some(old) = self.audio_stream.as_ref() { let _ = old.play(); } }
                            return Err(format!("Could not pause the current Monitor output before switching devices: {}", error));
                        }
                    }
                }
            }
        }

        // A new Monitor reader must not begin with stale queued audio from a
        // previously disconnected/unused endpoint.
        if monitor_changed { monitor_ring.clear(); }

        let mut replacement_monitor_started = false;
        if let Some(stream) = replacement_monitor.as_ref() {
            if let Err(error) = stream.play() {
                if old_monitor_paused { if let Some(old) = self.monitor_stream.as_ref() { let _ = old.play(); } }
                if old_main_paused { if let Some(old) = self.audio_stream.as_ref() { let _ = old.play(); } }
                return Err(format!("Could not start the newly selected Monitor output: {}", error));
            }
            replacement_monitor_started = true;
        }

        if let Some(stream) = replacement_main.as_ref() {
            if let Err(error) = stream.play() {
                if replacement_monitor_started {
                    if let Some(new_monitor) = replacement_monitor.as_ref() { let _ = new_monitor.pause(); }
                }
                if old_monitor_paused { if let Some(old) = self.monitor_stream.as_ref() { let _ = old.play(); } }
                if old_main_paused { if let Some(old) = self.audio_stream.as_ref() { let _ = old.play(); } }
                return Err(format!("Could not start the newly selected Main output: {}", error));
            }
        }

        if main_changed {
            self.audio_stream = replacement_main;
            self.main_device_id = next_main_id;
        }
        if monitor_changed {
            self.monitor_stream = replacement_monitor;
            self.monitor_device_id = next_monitor_id;
        }

        let mode_changed = self.automatic_output != automatic_output;
        self.automatic_output = automatic_output;
        if main_changed || mode_changed {
            self.main_output_enabled.store(
                automatic_output || self.main_device_id.is_some() || (mode_changed && cfg!(target_os = "android")),
                Ordering::Relaxed,
            );
        }
        if mode_changed {
            self.set_master_volume(self.master_volume_percent, self.output_gain_db)?;
        }
        if automatic_output {
            return Ok("Audio output follows the system media device.".into());
        }
        let default_main_label = if self.main_output_enabled.load(Ordering::Relaxed) {
            "System default"
        } else {
            "Not selected (silent render clock)"
        };
        let main_label = self.main_device_id.as_deref().unwrap_or(default_main_label);
        let monitor_label = self.monitor_device_id.as_deref().unwrap_or("disabled");
        Ok(format!("Audio devices switched live. Main: {}; Monitor: {}.", main_label, monitor_label))
    }

    pub fn set_channel_external_midi_output(&mut self, channel: u8, device_id: Option<&str>) -> Result<(), String> {
        if channel > 15 { return Err("MIDI channel must be between 1 and 16.".into()); }
        let index = channel as usize;
        // The caller keeps the saved assignment and periodically retries it.
        let next_id = device_id.and_then(available_midi_output);
        if self.external_midi_device_ids[index] == next_id { return Ok(()); }

        // Keep Windows handles open until shutdown so channels can share a
        // port and the playback callback cannot race a close.
        let next_handle = match next_id {
            #[cfg(target_os = "windows")]
            Some(MidiOutputRoute::Local(id)) => match self.local_midi_handles.entry(id) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) => match open_midi_output_device(id) {
                    Ok(handle) => *entry.insert(handle),
                    Err(_) => 0,
                },
            },
            #[cfg(not(target_os = "windows"))]
            Some(MidiOutputRoute::Local(id)) => open_midi_output_device(id).unwrap_or(0),
            Some(MidiOutputRoute::Wifi(output)) => crate::wifi_midi::handle(output),
            None => 0,
        };
        let old_handle = self.external_midi_handles[index];
        if next_handle == 0 && old_handle == 0 { return Ok(()); }
        if old_handle != 0 {
            self.midi_timing.set_handle(index, 0);
            if let Some(context) = self.routing_context.as_ref() {
                context.external_outputs[index].store(0, Ordering::Release);
            }
            self.midi_timing.cancel(index);
            external_cc(old_handle, index, 64, 0);
            external_cc(old_handle, index, 120, 0);
            external_cc(old_handle, index, 123, 0);
        }

        // Release any internal notes before switching this channel away from
        // FluidSynth. When returning to Internal, the MIDI player resumes using
        // the current internal preset and the next incoming MIDI events.
        unsafe {
            let _ = (self.api.synth_cc)(self.synth, channel as c_int, 64, 0);
            let _ = (self.api.synth_cc)(self.synth, channel as c_int, 120, 0);
            let _ = (self.api.synth_cc)(self.synth, channel as c_int, 123, 0);
        }

        self.external_midi_handles[index] = next_handle;
        self.midi_timing.routes.store(self.external_midi_handles.iter().filter(|&&handle| handle != 0).count(), Ordering::Relaxed);
        self.external_midi_device_ids[index] = next_id.filter(|_| next_handle != 0);
        self.midi_timing.set_handle(index, next_handle);
        if let Some(context) = self.routing_context.as_ref() {
            context.external_outputs[index].store(next_handle, Ordering::Release);
            if next_handle != 0 {
                let bank_msb = context.bank_msb[index].load(Ordering::Acquire).clamp(0, 127) as u8;
                let bank_lsb = context.bank_lsb[index].load(Ordering::Acquire).clamp(0, 127) as u8;
                let program = context.programs[index].load(Ordering::Acquire).clamp(0, 127) as u8;
                external_cc(next_handle, index, 0, bank_msb);
                external_cc(next_handle, index, 32, bank_lsb);
                let packed = 0xC0u32 | channel as u32 | ((program as u32) << 8);
                send_external_midi_short(next_handle, packed);
            } else {
                let sfid = context.preferred_soundfont_for_channel(index);
                let (ids, count) = context.ordered_soundfont_ids(sfid);
                let bank = context.bank_for(index);
                let program = context.programs[index].load(Ordering::Acquire).clamp(0, 127);
                unsafe {
                    let selected = select_preset_with_fallback(
                        context.program_select, self.synth, channel as c_int,
                        &ids[..count], bank, program, !context.is_percussion(index), read_drum_kit_fallback(&context.drum_kit_fallback),
                    );
                    if selected.is_none() && count > 0 {
                        if let Some(unset) = context.unset_program { let _ = unset(self.synth, channel as c_int); }
                    }
                }
            }
        }
        Ok(())
    }

    fn panic_external_midi(&self) {
        for channel in 0..16 {
            let handle = self.external_midi_handles[channel];
            if handle != 0 {
                self.midi_timing.cancel(channel);
                external_cc(handle, channel, 64, 0);
                external_cc(handle, channel, 120, 0);
                external_cc(handle, channel, 123, 0);
            }
        }
    }

    pub fn detach_wifi_midi_output(&mut self, output: usize) {
        for channel in 0..16 {
            if self.external_midi_device_ids[channel] == Some(MidiOutputRoute::Wifi(output)) {
                let _ = self.set_channel_external_midi_output(channel as u8, None);
            }
        }
    }

    #[cfg(target_os = "android")]
    pub fn detach_virtual_midi_outputs(&mut self) {
        for channel in 0..16 {
            if matches!(self.external_midi_device_ids[channel], Some(MidiOutputRoute::Local(_))) {
                let _ = self.set_channel_external_midi_output(channel as u8, None);
            }
        }
    }

    pub fn set_channel_output_muted(&self, channel: u8, muted: bool) -> Result<(), String> {
        if channel > 15 { return Err("MIDI channel must be between 1 and 16.".into()); }
        let index = channel as usize;
        self.peak_readings.output_muted[index].store(muted, Ordering::Relaxed);
        if let Some(context) = self.routing_context.as_ref() {
            let previous_muted = context.external_muted[index].swap(muted, Ordering::AcqRel);
            let handle = self.external_midi_handles[index];
            if handle != 0 && previous_muted != muted {
                if muted {
                    self.midi_timing.cancel(index);
                    external_cc(handle, index, 64, 0);
                    external_cc(handle, index, 120, 0);
                    external_cc(handle, index, 123, 0);
                } else {
                    let bank_msb = context.bank_msb[index].load(Ordering::Acquire).clamp(0, 127) as u8;
                    let bank_lsb = context.bank_lsb[index].load(Ordering::Acquire).clamp(0, 127) as u8;
                    let program = context.programs[index].load(Ordering::Acquire).clamp(0, 127) as u8;
                    external_cc(handle, index, 0, bank_msb);
                    external_cc(handle, index, 32, bank_lsb);
                    send_external_midi_short(handle, 0xC0u32 | channel as u32 | ((program as u32) << 8));
                }
            }
        }
        Ok(())
    }

    pub fn set_channel_monitor_solo_excluded(&self, channel: u8, excluded: bool) -> Result<(), String> {
        if channel >= 16 { return Err("MIDI channel must be between 0 and 15.".into()); }
        self.peak_readings.monitor_solo_excluded[channel as usize].store(excluded, Ordering::Relaxed);
        Ok(())
    }

    pub fn set_channel_eq(&self, channel: u8, gains: [i8; 3]) -> Result<(), String> {
        let target = self.peak_readings.eq_gains.get(usize::from(channel))
            .ok_or("MIDI channel must be between 1 and 16.")?;
        let [bass, mid, treble] = gains.map(|gain| gain.clamp(
            -crate::channel_eq::MAX_EQ_GAIN_DB, crate::channel_eq::MAX_EQ_GAIN_DB,
        ) as u8);
        target.store(u32::from_le_bytes([bass, mid, treble, 0]), Ordering::Relaxed);
        Ok(())
    }

    pub fn set_channel_reverb_send(&mut self, channel: u8, depth: u8) -> Result<(), String> {
        if channel > 15 { return Err("MIDI channel must be between 1 and 16.".into()); }
        // MIDI CC91 is the standard reverb-send controller (0-127).
        let result = unsafe { (self.api.synth_cc)(self.synth, channel as c_int, 91, ((depth.min(100) as u16 * 127) / 100) as c_int) };
        if result != 0 { return Err(format!("FluidSynth could not apply reverb depth to MIDI channel {}.", channel + 1)); }
        Ok(())
    }

    pub fn set_monitor_mode_enabled(&self, enabled: bool) {
        self.peak_readings.monitor_mode_enabled.store(enabled, Ordering::Release);
    }

    pub fn set_output_bus_volumes(&self, main_percent: u16, monitor_percent: u16) {
        self.peak_readings.main_output_percent.store(main_percent.min(100) as u32, Ordering::Release);
        self.monitor_output_percent.store(monitor_percent.min(100) as u32, Ordering::Release);
    }

    pub fn set_channel_monitor_send(&self, channel: u8, percent: u8) -> Result<(), String> {
        if channel > 15 { return Err("MIDI channel must be between 1 and 16.".into()); }
        self.peak_readings.monitor_send_percent[channel as usize].store(percent.min(100) as u32, Ordering::Release);
        Ok(())
    }

    pub fn set_channel_mix(&mut self, channel: u8, volume: u8, pan: u8, overrides: [bool; 2]) -> Result<(), String> {
        if channel > 15 { return Err("MIDI channel must be between 1 and 16.".into()); }
        if let Some(context) = &self.routing_context {
            let index = channel as usize;
            context.volume_override[index].store(overrides[0], Ordering::Release);
            context.pan_override[index].store(overrides[1], Ordering::Release);
        }
        let volume_result = unsafe { (self.api.synth_cc)(self.synth, channel as c_int, 7, volume.min(127) as c_int) };
        let pan_result = unsafe { (self.api.synth_cc)(self.synth, channel as c_int, 10, pan.min(127) as c_int) };
        if volume_result != 0 || pan_result != 0 {
            return Err(format!("FluidSynth could not apply controls to MIDI channel {}.", channel + 1));
        }
        let external = self.external_midi_handles[channel as usize];
        if external != 0 {
            external_cc(external, channel as usize, 7, volume.min(127));
            external_cc(external, channel as usize, 10, pan.min(127));
        }
        Ok(())
    }

    pub fn set_channel_initial_program(&mut self, channel: u8, program: u8) -> Result<(), String> {
        if channel > 15 { return Err("MIDI channel must be between 1 and 16.".into()); }
        if let Some(context) = self.routing_context.as_ref() {
            let index = channel as usize;
            let program = i32::from(program.min(127));
            context.initial_programs[index].store(program, Ordering::Release);
            if !self.midi_timing.playing.load(Ordering::Acquire) {
                context.midi_programs[index].store(program, Ordering::Release);
                if !context.instrument_override_enabled[index].load(Ordering::Acquire) {
                    context.programs[index].store(program, Ordering::Release);
                }
            }
        }
        Ok(())
    }

    pub fn set_channel_instrument_override(&mut self, channel: u8, enabled: bool, program: u8) -> Result<(), String> {
        if channel > 15 { return Err("MIDI channel must be between 1 and 16.".into()); }
        let index = channel as usize;
        let context = self.routing_context.as_ref().ok_or("MIDI playback routing is not initialized.")?;
        let selected_program = if enabled { program.min(127) } else {
            context.midi_programs[index].load(Ordering::Acquire).clamp(0, 127) as u8
        };
        let bank = context.bank_for(index);
        let sfid = context.preferred_soundfont_for_channel(index);
        if sfid >= 0 {
            let (ids, count) = context.ordered_soundfont_ids(sfid);
            let program_select = self.api.synth_program_select.ok_or("FluidSynth program selection is unavailable.")?;
            let selected = unsafe { select_preset_with_fallback(program_select, self.synth, channel as c_int, &ids[..count], bank, selected_program as i32, !context.is_percussion(index), read_drum_kit_fallback(&context.drum_kit_fallback)) };
            if selected.is_none() { return Err(format!("No loaded SoundFont contains bank {} / program {} for channel {}.", bank, selected_program, channel + 1)); }
        }
        context.instrument_override_program[index].store(program.min(127) as i32, Ordering::Release);
        context.instrument_override_enabled[index].store(enabled, Ordering::Release);
        context.programs[index].store(selected_program as i32, Ordering::Release);
        if self.external_midi_handles[index] != 0 {
            send_external_midi_short(self.external_midi_handles[index], 0xC0u32 | channel as u32 | ((selected_program as u32) << 8));
        }
        Ok(())
    }

    pub fn select_channel_soundfont(&mut self, channel: u8, soundfont_id: i32) -> Result<bool, String> {
        if channel > 15 { return Err("MIDI channel must be between 1 and 16.".into()); }
        let select = self.api.synth_sfont_select.ok_or_else(|| {
            "This FluidSynth DLL does not export fluid_synth_sfont_select; per-channel SoundFont profiles are unavailable in this build.".to_string()
        })?;
        if self.api.synth_program_select.is_none() {
            return Err("This FluidSynth DLL does not export fluid_synth_program_select; it cannot switch a channel's active instrument preset.".into());
        }

        // A channel assignment is a preferred SoundFont, not a reason to leave
        // the channel silent when that file lacks a requested preset. Try the
        // assigned file, then other loaded files in priority order, then GM
        // Piano for melodic parts. Percussion channels never fall back to Piano.
        let index = channel as usize;
        let percussion = self.routing_context.as_ref()
            .map(|context| context.is_percussion(index))
            .unwrap_or(channel == 9);
        let bank = self.routing_context.as_ref()
            .map(|context| context.bank_for(index).max(0))
            .unwrap_or(if percussion { 128 } else { 0 });
        let program = self.routing_context.as_ref()
            .map(|context| context.programs[index].load(Ordering::Acquire).clamp(0, 127))
            .unwrap_or(0);

        let selected = unsafe { select(self.synth, channel as c_int, soundfont_id as c_int) };
        if selected != 0 {
            return Err(format!("Could not select SoundFont {} for channel {}.", soundfont_id, channel + 1));
        }
        unsafe {
            (self.api.synth_cc)(self.synth, channel as c_int, 120, 0);
            (self.api.synth_cc)(self.synth, channel as c_int, 123, 0);
        }

        let active_preset = self.select_preset_with_fallback_for_engine(
            channel, Some(soundfont_id), bank, program, !percussion,
        );
        self.channel_soundfont_ids[index] = Some(soundfont_id);
        if let Some(context) = self.routing_context.as_ref() {
            context.soundfont_ids[index].store(soundfont_id, Ordering::Release);
        }
        if active_preset.is_none() {
            if let Some(unset) = self.api.synth_unset_program {
                unsafe { let _ = unset(self.synth, channel as c_int); }
            }
            return Err(format!(
                "Channel {}: the assigned SoundFont does not contain bank {} / program {}. Alternate SoundFonts and the available fallback presets were checked but none matched (assigned ID {}).",
                channel + 1, bank, program, soundfont_id
            ));
        }

        let mut exact_requested_preset = active_preset == Some((soundfont_id, bank, program));
        if let Some(get_program) = self.api.synth_get_program {
            let mut actual_sfont_id = -1;
            let mut actual_bank = -1;
            let mut actual_program = -1;
            let status = unsafe {
                get_program(self.synth, channel as c_int, &mut actual_sfont_id, &mut actual_bank, &mut actual_program)
            };
            if status != 0 || actual_sfont_id < 0 {
                return Err(format!("FluidSynth could not verify the active fallback preset for channel {}.", channel + 1));
            }
            exact_requested_preset = actual_sfont_id == soundfont_id && actual_bank == bank && actual_program == program;
        }
        // true means the requested SoundFont supplied the exact requested preset;
        // false means FluidSynth had to use another SoundFont or a fallback preset.
        Ok(exact_requested_preset)
    }

    /// Returns the SoundFont ID FluidSynth is actually using for this channel's preset.
    /// This is intentionally queried after preset fallback, rather than inferred from
    /// the channel's preferred/assigned SoundFont.
    pub fn active_channel_soundfont_id(&self, channel: u8) -> Result<Option<i32>, String> {
        if channel > 15 { return Err("MIDI channel must be between 1 and 16.".into()); }
        let get_program = self.api.synth_get_program.ok_or_else(|| {
            "This FluidSynth DLL does not export fluid_synth_get_program; the active channel SoundFont cannot be verified.".to_string()
        })?;
        let mut soundfont_id = -1;
        let mut bank = -1;
        let mut program = -1;
        let status = unsafe {
            get_program(self.synth, channel as c_int, &mut soundfont_id, &mut bank, &mut program)
        };
        if status != 0 || soundfont_id < 0 { return Ok(None); }
        Ok(Some(soundfont_id))
    }

    pub fn clear_channel_soundfont(&mut self, channel: u8) -> Result<(), String> {
        if channel > 15 { return Err("MIDI channel must be between 1 and 16.".into()); }
        let unset = self.api.synth_unset_program.ok_or_else(|| {
            "This FluidSynth DLL does not export fluid_synth_unset_program; it cannot clear an unassigned channel.".to_string()
        })?;

        // Only consult the current MIDI bank/program while a routing context
        // for the current song exists. Without one, use a clean GM default;
        // reading the synth here can return stale state from the previous song.
        let index = channel as usize;
        let percussion = if let Some(context) = self.routing_context.as_ref() {
            context.is_percussion(index)
        } else {
            channel == 9
        };
        let bank = if let Some(context) = self.routing_context.as_ref() {
            context.bank_for(index).max(0)
        } else if percussion { 128 } else { 0 };
        let program = if let Some(context) = self.routing_context.as_ref() {
            context.programs[index].load(Ordering::Acquire).clamp(0, 127)
        } else { 0 };

        unsafe {
            (self.api.synth_cc)(self.synth, channel as c_int, 64, 0);
            (self.api.synth_cc)(self.synth, channel as c_int, 120, 0);
            (self.api.synth_cc)(self.synth, channel as c_int, 123, 0);
            (self.api.synth_cc)(self.synth, channel as c_int, 0, (bank >> 7) & 0x7f);
            (self.api.synth_cc)(self.synth, channel as c_int, 32, bank & 0x7f);
        }

        let preferred_id = match self.routing_context.as_ref() {
            Some(context) => Some(context.default_soundfont_for_channel(index)).filter(|id| *id >= 0),
            None if channel == 9 => self.percussion_soundfont_id.or(self.soundfont_id),
            None => self.soundfont_id,
        };
        let selected = self.select_preset_with_fallback_for_engine(channel, preferred_id, bank, program, !percussion);

        self.channel_soundfont_ids[index] = None;
        if let Some(context) = self.routing_context.as_ref() {
            context.soundfont_ids[index].store(-1, Ordering::Release);
        }

        if selected.is_none() {
            unsafe { let _ = unset(self.synth, channel as c_int); }
            let bank_label = if percussion && bank == 128 { "percussion bank 128".to_string() } else { format!("bank {}", bank) };
            return Err(format!(
                "The priority-default SoundFont does not contain {} / program {} for channel {}. No {} was found in the loaded SoundFonts.",
                bank_label, program, channel + 1,
                if percussion { "fallback drum kit" } else { "fallback instrument" },
            ));
        }
        Ok(())
    }

    fn reapply_channel_soundfonts(&mut self) -> Result<(), String> {
        for channel in 0..16u8 {
            match self.channel_soundfont_ids[channel as usize] {
                Some(soundfont_id) => {
                    if let Err(error) = self.select_channel_soundfont(channel, soundfont_id) {
                        // An absent preset is a channel-specific warning, not a
                        // reason to prevent the rest of the MIDI from playing.
                        if !error.contains("does not contain") { return Err(error); }
                    }
                }
                None => {
                    if let Err(error) = self.clear_channel_soundfont(channel) {
                        if !error.contains("does not contain") { return Err(error); }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn set_transpose(&mut self, semitones: i8) -> Result<(), String> {
        let semitones = semitones.clamp(-12, 12);
        if let Some(context) = self.routing_context.as_ref() {
            context.transpose_semitones.store(semitones as i32, Ordering::Release);
        }
        Ok(())
    }

    pub fn set_tempo(&mut self, bpm: f64) -> Result<(), String> {
        if self.player.is_null() { return Err("Load a MIDI file first.".into()); }
        let bpm = bpm.clamp(30.0, 300.0);
        // FluidSynth tempo type 1 is beats per minute.
        let result = unsafe { (self.api.player_set_tempo)(self.player, 1, bpm) };
        if result != 0 { return Err("FluidSynth could not change the MIDI tempo.".into()); }
        Ok(())
    }

    pub fn seek(&mut self, tick: u64) -> Result<(), String> {
        if self.player.is_null() { return Err("Load a MIDI file first.".into()); }
        let tick = tick.min(i32::MAX as u64);
        self.panic_external_midi();
        let result = unsafe { (self.api.player_seek)(self.player, tick as c_int) };
        if result != 0 { return Err("FluidSynth could not seek to that MIDI position.".into()); }
        // The native player applies a queued seek on its next playback callback.
        // Report that position while stopped, when no such callback runs.
        let total = self.total_ticks();
        if self.stopped_seek_tick.is_some() || !self.midi_timing.playing.load(Ordering::Acquire)
            || (total > 0 && self.current_tick() >= total)
        {
            self.stopped_seek_tick = Some(tick);
        }
        Ok(())
    }

    fn clear_player(&mut self) {
        self.midi_timing.playing.store(false, Ordering::Release);
        if !self.player.is_null() {
            unsafe {
                (self.api.player_stop)(self.player);
                (self.api.player_join)(self.player);
                (self.api.delete_player)(self.player);
            }
            self.player = std::ptr::null_mut();
        }
        self.panic_external_midi();
        self.midi_loaded = false;
        self.stopped_seek_tick = None;
        self.clear_stop_fade();
        // The player has been stopped and joined, so no callback can still be
        // using this userdata pointer.
        self.routing_context = None;
    }
    /// Current MIDI playback position in FluidSynth ticks.
    pub fn current_tick(&self) -> u64 {
        if self.player.is_null() { return 0; }
        self.stopped_seek_tick.unwrap_or_else(|| unsafe { (self.api.player_get_current_tick)(self.player).max(0) as u64 })
    }

    /// Total MIDI duration in FluidSynth ticks.
    pub fn total_ticks(&self) -> u64 {
        if self.player.is_null() { return 0; }
        unsafe { (self.api.player_get_total_ticks)(self.player).max(0) as u64 }
    }

    pub fn midi_output_indicators(&self) -> ([bool; 16], [bool; 16]) {
        (self.external_midi_handles.map(|handle| handle != 0), self.midi_timing.recent_activity())
    }

    /// Returns true audio peak levels (dBFS) from each isolated MIDI channel bus.
    pub fn peak_meters_db(&self) -> Vec<f32> { self.peak_readings.as_db() }

    pub fn output_peak_meters_db(&self) -> ([f32; METER_CHANNELS], [f32; METER_CHANNELS]) {
        let main_level = if self.main_output_enabled.load(Ordering::Relaxed) {
            self.peak_readings.main_output_percent.load(Ordering::Relaxed) as f32 * 0.01
        } else { 0.0 };
        let monitor_level = if self.monitor_stream.is_some() {
            self.monitor_output_percent.load(Ordering::Relaxed) as f32 * 0.01
        } else { 0.0 };
        self.peak_readings.output_peaks_db(main_level, monitor_level)
    }

    pub fn soundfont_id(&self) -> Option<i32> { self.soundfont_id }
    pub fn midi_loaded(&self) -> bool { self.midi_loaded }
}

impl Drop for FluidSynthEngine {
    fn drop(&mut self) {
        self.clear_player();
        unsafe {
            // Stop the CPAL callback before freeing its stable userdata pointer.
            self.monitor_stream = None;
            self.audio_stream = None;
            self.audio_context = None;
            #[cfg(target_os = "windows")]
            for (_, handle) in self.local_midi_handles.drain() {
                let _ = midiOutReset(handle as *mut c_void);
                let _ = midiOutClose(handle as *mut c_void);
            }
            if !self.synth.is_null() { (self.api.delete_synth)(self.synth); }
            if !self.settings.is_null() { (self.api.delete_settings)(self.settings); }
        }
    }
}
