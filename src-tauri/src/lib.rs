
mod fluidsynth;
mod channel_eq;
mod midi_timing;
mod song_suggestions;
mod wifi_midi;
mod web_access;
#[cfg(target_os = "android")]
mod android_midi;

use fluidsynth::{FluidSynthEngine, MidiOutputLevel};
use midly::{MetaMessage, MidiMessage, Smf, Timing, TrackEventKind};
use pbkdf2::pbkdf2_hmac;
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};
use serde_json::json;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    collections::HashMap,
    net::{UdpSocket},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, RwLock,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, State};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};
use tiny_http::{Header, Response, Server};

#[cfg(target_os = "android")]
static ANDROID_MIDI_CACHE_DIR: std::sync::OnceLock<std::path::PathBuf> =
    std::sync::OnceLock::new();

#[derive(Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LanControls {
    tempo: f64,
    transpose: i32,
    key_label: String,
    can_transpose: bool,
    can_tempo: bool,
}

#[derive(Default)]
struct LanUpcoming {
    titles: [String; 2],
    queue: Vec<String>,
    playlist_count: Option<usize>,
}

struct AppState {
    lan_controls: Arc<RwLock<LanControls>>,
    engine: Arc<Mutex<Option<FluidSynthEngine>>>,
    db: Arc<Mutex<Connection>>,
    web_sessions: Arc<Mutex<HashMap<String, Instant>>>,
    web_access: Arc<Mutex<web_access::Access>>,
    lan_upcoming: Arc<RwLock<LanUpcoming>>,
    lan_font_family: Arc<RwLock<String>>,
    lyrics: Arc<RwLock<LyricTimeline>>,
    live: Arc<RwLock<LiveSnapshot>>,
    playing: Arc<AtomicBool>,
    active_play: Arc<Mutex<Option<ActivePlay>>>,
    lan_server_port: Mutex<Option<u16>>,
    soundfonts: Mutex<Vec<SoundFontEntry>>,
    active_mixer: Arc<RwLock<Vec<MixerChannel>>>,
    force_midi_out: Arc<RwLock<ForceMidiOut>>,
    master_volume: Arc<Mutex<u16>>,
    output_gain_db: Arc<Mutex<f32>>,
    current_transpose: Arc<Mutex<i8>>,
    main_output_delay_ms: Mutex<u32>,
    monitor_output_delay_ms: Mutex<u32>,
    midi_timing_trim_ms: Mutex<i32>,
    midi_output_level_enabled: Arc<AtomicBool>,
    tempo_override: Arc<Mutex<Option<f64>>>,
}

struct ActivePlay {
    id: i64,
    started: Instant,
    saved_seconds: u64,
}

fn update_play_duration(db: &Mutex<Connection>, active_play: &Mutex<Option<ActivePlay>>, finished: bool) {
    let Ok(mut active) = active_play.lock() else { return };
    let Some(play) = active.as_mut() else { return };
    let seconds = play.started.elapsed().as_secs();
    if seconds > play.saved_seconds && (finished || seconds - play.saved_seconds >= 5) {
        let result = db.lock().unwrap_or_else(|err| err.into_inner()).execute(
            "UPDATE played_songs SET played_seconds=?1 WHERE id=?2",
            params![seconds, play.id],
        );
        match result {
            Ok(_) => play.saved_seconds = seconds,
            Err(error) => eprintln!("Could not save play duration: {error}"),
        }
    }
    if finished { *active = None; }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PlayedSong {
    id: i64,
    path: String,
    title: String,
    number: Option<String>,
    played_at: String,
    played_seconds: u64,
}

#[tauri::command]
fn list_played_songs(state: State<'_, AppState>) -> Result<Vec<PlayedSong>, String> {
    let active = state.active_play.lock().map_err(|err| err.to_string())?;
    let db = state.db.lock().map_err(|err| err.to_string())?;
    let mut query = db.prepare(
        "SELECT p.id, p.path, p.title, p.number, p.played_at, p.played_seconds
         FROM played_songs p ORDER BY p.id DESC LIMIT 100",
    ).map_err(|err| err.to_string())?;
    let rows = query.query_map([], |row| {
        let id = row.get(0)?;
        let played_seconds = match active.as_ref().filter(|play| play.id == id) {
            Some(play) => play.started.elapsed().as_secs(),
            None => row.get(5)?,
        };
        Ok(PlayedSong { id, path: row.get(1)?, title: row.get(2)?, number: row.get(3)?, played_at: row.get(4)?, played_seconds })
    }).map_err(|err| err.to_string())?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|err| err.to_string())
}

fn recent_songs(db: &Connection) -> rusqlite::Result<Vec<SongEntry>> {
    let mut query = db.prepare(
        "SELECT COALESCE(i.title, p.title), p.path, COALESCE(i.number, p.number)
         FROM played_songs p
         LEFT JOIN library_song_catalog i ON i.path = p.path
         WHERE p.id IN (SELECT MAX(id) FROM played_songs GROUP BY path)
           AND NOT EXISTS(SELECT 1 FROM library_song_edits e WHERE e.path=p.path AND e.hidden=1)
         ORDER BY p.id DESC
         LIMIT 15",
    )?;
    let rows = query.query_map([], |row| Ok(SongEntry {
        title: row.get(0)?,
        path: row.get(1)?,
        number: row.get(2)?,
    }))?;
    rows.collect()
}

#[tauri::command]
async fn list_recent_songs(state: State<'_, AppState>) -> Result<Vec<SongEntry>, String> {
    let db = state.db.lock().map_err(|error| error.to_string())?;
    recent_songs(&db).map_err(|error| error.to_string())
}

#[test]
fn recent_songs_uses_latest_play_per_path_and_limits_results() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE played_songs (id INTEGER PRIMARY KEY, path TEXT, title TEXT, number TEXT);
         CREATE TABLE indexed_songs (directory TEXT DEFAULT '', path TEXT PRIMARY KEY, title TEXT, number TEXT);"
    ).unwrap();
    for index in 1..=17 {
        let path = format!("{index}.mid");
        db.execute("INSERT INTO played_songs(path,title) VALUES (?1,?1)", [&path]).unwrap();
    }
    db.execute("INSERT INTO played_songs(path,title) VALUES ('2.mid','Older song replayed')", []).unwrap();
    db.execute_batch(LIBRARY_SONG_EDITS_SCHEMA).unwrap();
    db.execute("INSERT INTO indexed_songs(path,title,number) VALUES ('2.mid','Renamed song','2')", []).unwrap();

    let songs = recent_songs(&db).unwrap();
    let paths: Vec<_> = songs.iter().map(|song| song.path.as_str()).collect();
    let expected = ["2.mid", "17.mid", "16.mid", "15.mid", "14.mid", "13.mid", "12.mid", "11.mid",
        "10.mid", "9.mid", "8.mid", "7.mid", "6.mid", "5.mid", "4.mid"];
    assert_eq!(paths, expected);
    assert_eq!(songs[0].title, "Renamed song");
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AudioOutputDevice {
    id: String,
    #[cfg(target_os = "android")]
    legacy_id: String,
    name: String,
    is_default: bool,
    channels: Option<u16>,
    sample_rate: Option<u32>,
}

#[tauri::command]
fn list_audio_output_devices() -> Result<Vec<AudioOutputDevice>, String> {
    use cpal::traits::DeviceTrait;
    let host = cpal::default_host();
    #[cfg(target_os = "android")]
    {
        use oboe::AudioDeviceType;
        return Ok(fluidsynth::android_audio_outputs(&host)?.into_iter().map(|(port, device, legacy_index)| {
            let config = device.default_output_config().ok();
            let is_speaker = matches!(port.device_type, AudioDeviceType::BuiltinSpeaker | AudioDeviceType::BuiltinSpeakerSafe);
            AudioOutputDevice {
                id: format!("android:{}", port.id),
                legacy_id: legacy_index.to_string(),
                name: if is_speaker { "Phone speaker".into() } else { port.product_name },
                is_default: is_speaker,
                channels: config.as_ref().map(|config| config.channels()),
                sample_rate: config.as_ref().map(|config| config.sample_rate().0),
            }
        }).collect());
    }
    #[cfg(not(target_os = "android"))]
    {
        use cpal::traits::HostTrait;
        let default_name = host.default_output_device().and_then(|d| d.name().ok());
        let devices = host.output_devices().map_err(|e| format!("Could not enumerate audio output devices: {}", e))?;
        let mut result = Vec::new();
        for (index, device) in devices.enumerate() {
            let name = device.name().unwrap_or_else(|_| format!("Audio output {}", index + 1));
            let config = device.default_output_config().ok();
            result.push(AudioOutputDevice {
                id: index.to_string(),
                is_default: default_name.as_deref() == Some(name.as_str()),
                name,
                channels: config.as_ref().map(|c| c.channels()),
                sample_rate: config.as_ref().map(|c| c.sample_rate().0),
            });
        }
        Ok(result)
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MidiOutputDevice {
    id: String,
    name: String,
}

#[tauri::command]
fn list_midi_output_devices(state: State<'_, AppState>) -> Result<Vec<MidiOutputDevice>, String> {
    let mut devices: Vec<_> = fluidsynth::list_midi_output_devices()?.into_iter()
        .map(|(id, name)| MidiOutputDevice { id, name }).collect();
    let db = state.db.lock().map_err(|error| error.to_string())?;
    for (output, id) in wifi_midi::IDS.iter().enumerate() {
        if wifi_midi::destination(output).is_some() {
            let settings = read_wifi_midi_settings(&db, output).map_err(|error| error.to_string())?;
            devices.push(MidiOutputDevice { id: (*id).into(), name: settings.name });
        }
    }
    Ok(devices)
}

#[derive(Serialize)]
struct WifiMidiSettings {
    id: &'static str,
    name: String,
    address: String,
    enabled: bool,
}

fn wifi_midi_setting_keys(output: usize) -> [String; 3] {
    let suffix = if output == 0 { String::new() } else { format!("_{}", output + 1) };
    ["name", "destination", "enabled"].map(|key| format!("wifi_midi_{key}{suffix}"))
}

fn read_wifi_midi_settings(db: &Connection, output: usize) -> rusqlite::Result<WifiMidiSettings> {
    let [name_key, address_key, enabled_key] = wifi_midi_setting_keys(output);
    let read = |key: String| -> rusqlite::Result<Option<String>> {
        db.query_row("SELECT value FROM app_text_settings WHERE key=?1", [key], |row| row.get(0)).optional()
    };
    let name = read(name_key)?.unwrap_or_else(|| format!("Wi-Fi MIDI {}", output + 1));
    let address = read(address_key)?.unwrap_or_default();
    let enabled = read(enabled_key)?.map_or(!address.is_empty(), |value| value == "1");
    Ok(WifiMidiSettings { id: wifi_midi::IDS[output], name, address, enabled })
}

#[tauri::command]
fn get_wifi_midi_settings(state: State<'_, AppState>) -> Result<Vec<WifiMidiSettings>, String> {
    let db = state.db.lock().map_err(|error| error.to_string())?;
    (0..wifi_midi::IDS.len()).map(|output| {
        read_wifi_midi_settings(&db, output).map_err(|error| error.to_string())
    }).collect()
}

#[tauri::command]
fn set_wifi_midi_settings(id: String, name: String, address: String, enabled: bool, state: State<'_, AppState>) -> Result<WifiMidiSettings, String> {
    let output = wifi_midi::output_index(&id).ok_or("Unknown Wi-Fi MIDI output.")?;
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 48 {
        return Err("Enter an output name between 1 and 48 characters.".into());
    }
    let receiver = if enabled || !address.trim().is_empty() { Some(wifi_midi::parse_address(&address)?) } else { None };
    let address = receiver.map(|address| address.to_string()).unwrap_or_default();
    let mut engine = state.engine.lock().map_err(|error| error.to_string())?;
    let db = state.db.lock().map_err(|error| error.to_string())?;
    let current = wifi_midi::destination(output);
    let next = receiver.filter(|_| enabled);
    let changed = current.as_ref().map(|destination| destination.socket_address()) != next;
    let replacement = if changed { next.map(wifi_midi::Destination::open).transpose()? } else { None };
    let [name_key, address_key, enabled_key] = wifi_midi_setting_keys(output);
    db.execute(
        "INSERT INTO app_text_settings(key, value) VALUES(?1, ?2), (?3, ?4), (?5, ?6)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![name_key, name, address_key, address, enabled_key, if enabled { "1" } else { "0" }],
    ).map_err(|error| error.to_string())?;
    if changed {
        if let Some(engine) = engine.as_mut() { engine.detach_wifi_midi_output(output); }
        wifi_midi::set_destination(output, replacement);
    }
    Ok(WifiMidiSettings { id: wifi_midi::IDS[output], name: name.into(), address, enabled })
}

#[tauri::command]
fn parse_wifi_midi_qr(payload: String) -> Result<String, String> {
    let payload = payload.trim();
    let address = payload.strip_prefix("udp://").unwrap_or(payload);
    wifi_midi::parse_address(address).map(|address| address.to_string())
}

#[tauri::command]
fn get_virtual_midi_enabled() -> bool {
    #[cfg(target_os = "android")]
    { return android_midi::ENABLED.load(Ordering::Acquire); }
    #[cfg(not(target_os = "android"))]
    { false }
}

#[tauri::command]
fn set_virtual_midi_enabled(enabled: bool, state: State<'_, AppState>) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let mut engine = state.engine.lock().map_err(|error| error.to_string())?;
        let db = state.db.lock().map_err(|error| error.to_string())?;
        db.execute(
            "INSERT INTO app_settings(key, value) VALUES('virtual_midi_enabled', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![i64::from(enabled)],
        ).map_err(|error| error.to_string())?;
        if !enabled {
            if let Some(engine) = engine.as_mut() {
                engine.detach_virtual_midi_outputs();
            }
        }
        android_midi::ENABLED.store(enabled, Ordering::Release);
        Ok(())
    }
    #[cfg(not(target_os = "android"))]
    { let _ = (enabled, state); Err("Virtual MIDI Out is available on Android.".into()) }
}

#[tauri::command]
async fn send_virtual_midi_test() -> Result<String, String> {
    #[cfg(target_os = "android")]
    {
        tauri::async_runtime::spawn_blocking(|| {
            if !android_midi::output_available(0) {
                return Err("Enable Virtual MIDI Out and select GNSynth MIDI OUT 1 in the receiving app.".into());
            }
            android_midi::send_short(0, 0x603c90);
            thread::sleep(Duration::from_millis(350));
            android_midi::send_short(0, 0x003c80);
            Ok("Test note sent to GNSynth MIDI OUT 1.".into())
        }).await.map_err(|error| error.to_string())?
    }
    #[cfg(not(target_os = "android"))]
    { Err("Virtual MIDI Out is available on Android.".into()) }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MidiOutputTiming {
    trim_ms: i32,
    audio_latency_ms: u64,
}

#[tauri::command]
fn get_midi_output_timing(state: State<'_, AppState>) -> Result<MidiOutputTiming, String> {
    let engine = state.engine.lock().map_err(|error| error.to_string())?;
    let trim_ms = *state.midi_timing_trim_ms.lock().map_err(|error| error.to_string())?;
    Ok(MidiOutputTiming {
        trim_ms,
        audio_latency_ms: engine.as_ref().map_or(0, |engine| engine.midi_timing_latency_ms()),
    })
}

#[tauri::command]
fn set_midi_output_timing_trim(trim_ms: i32, state: State<'_, AppState>) -> Result<(), String> {
    let engine = state.engine.lock().map_err(|error| error.to_string())?;
    let trim_ms = trim_ms.clamp(-250, 500);
    state.db.lock().map_err(|error| error.to_string())?.execute(
        "INSERT INTO app_settings(key,value) VALUES('midi_timing_trim_ms',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![trim_ms],
    ).map_err(|error| error.to_string())?;
    *state.midi_timing_trim_ms.lock().map_err(|error| error.to_string())? = trim_ms;
    if let Some(engine) = engine.as_ref() { engine.set_midi_timing_trim(trim_ms); }
    Ok(())
}

#[tauri::command]
fn get_midi_output_level(state: State<'_, AppState>) -> bool {
    state.midi_output_level_enabled.load(Ordering::Relaxed)
}

#[tauri::command]
fn set_midi_output_level(enabled: bool, state: State<'_, AppState>) -> Result<(), String> {
    let db = state.db.lock().map_err(|error| error.to_string())?;
    db.execute(
        "INSERT INTO app_settings(key,value) VALUES('midi_output_level_enabled',?1)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![enabled],
    ).map_err(|error| error.to_string())?;
    state.midi_output_level_enabled.store(enabled, Ordering::Relaxed);
    Ok(())
}

#[tauri::command]
async fn send_wifi_midi_test(id: String) -> Result<String, String> {
    let output = wifi_midi::output_index(&id).ok_or("Unknown Wi-Fi MIDI output.")?;
    let destination = wifi_midi::destination(output).ok_or("Save a Wi-Fi MIDI destination first.")?;
    tauri::async_runtime::spawn_blocking(move || {
        destination.send(0x643c90).map_err(|error| error.to_string())?;
        thread::sleep(Duration::from_millis(200));
        destination.send(0x003c80).map_err(|error| error.to_string())?;
        Ok(format!("Wi-Fi MIDI test note sent to {}.", destination.socket_address()))
    }).await.map_err(|error| error.to_string())?
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SoundFontEntry {
    id: Option<i32>,
    path: String,
    priority: usize,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SoundFontProgramChoice {
    program: u8,
    name: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SongEntry {
    title: String,
    path: String,
    number: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct IndexedLibrary { directory: String, songs: Vec<SongEntry>, removed_songs: Vec<SongEntry> }

#[derive(Clone, Serialize)]
struct PlaylistEntry {
    id: i64,
    name: String,
    song_count: i64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlaylistBackupEntry {
    name: String,
    songs: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlaylistsBackup {
    format: String,
    version: u32,
    playlists: Vec<PlaylistBackupEntry>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SongPlaybackProfile {
    tempo: f64,
    tempo_override: bool,
    transpose: i8,
    master_volume: u16,
    main_output_delay_ms: Option<u32>,
    monitor_output_delay_ms: Option<u32>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SongStateBackup {
    format: String,
    version: u32,
    source_song_key: String,
    mixer_profile: Option<Vec<MixerChannel>>,
    channel_soundfonts: Option<Vec<Option<String>>>,
    channel_modes: Option<Vec<Option<bool>>>,
    playback_profile: Option<SongPlaybackProfile>,
}

#[derive(Clone, Serialize, Deserialize)]
struct AllSongsStateBackup {
    format: String,
    version: u32,
    songs: Vec<SongStateBackup>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProfileSoundFont {
    path: String,
    priority: i64,
    archive_path: String,
    #[serde(default)]
    disabled: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProfileData {
    format: String,
    version: u32,
    name: String,
    songs: Vec<SongStateBackup>,
    soundfonts: Vec<ProfileSoundFont>,
    playlists: Vec<PlaylistBackupEntry>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProfileEntry {
    id: i64,
    name: String,
    active: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OutputDelaySettings {
    main_output_delay_ms: u32,
    monitor_output_delay_ms: u32,
}

#[derive(Serialize)]
struct EngineStatus {
    initialized: bool,
    soundfont_id: Option<i32>,
    midi_loaded: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MixerChannel {
    channel: u8,
    volume: u8,
    pan: u8,
    #[serde(default = "legacy_mixer_override")]
    volume_override: bool,
    #[serde(default = "legacy_mixer_override")]
    pan_override: bool,
    #[serde(default)]
    reverb_depth: u8,
    #[serde(default)]
    monitor_send: u8,
    #[serde(default)]
    external_midi_output: Option<String>,
    #[serde(default)]
    eq: [i8; 3],
    muted: bool,
    solo: bool,
}

fn legacy_mixer_override() -> bool { true }

fn default_channels(voice_melody_channel: Option<u8>) -> Vec<MixerChannel> {
    let muted_channel = voice_melody_channel.unwrap_or(0);
    (0..16).map(|channel| MixerChannel {
        channel, volume: 100, pan: 64, volume_override: false, pan_override: false, reverb_depth: 0,
        monitor_send: if voice_melody_channel == Some(channel) { 10 } else { 40 },
        external_midi_output: None, eq: [0; 3], muted: channel == muted_channel, solo: false,
    }).collect()
}

#[test]
fn channel_eq_defaults_to_flat_in_older_mixer_profiles() {
    let mut channel = serde_json::to_value(&default_channels(None)[0]).unwrap();
    channel.as_object_mut().unwrap().remove("eq");
    let mut restored: MixerChannel = serde_json::from_value(channel).unwrap();
    assert_eq!(restored.eq, [0; 3]);
    restored.eq = [6, -3, 9];
    let saved = serde_json::to_string(&restored).unwrap();
    assert_eq!(serde_json::from_str::<MixerChannel>(&saved).unwrap().eq, [6, -3, 9]);
}

#[derive(Clone, Copy, Default)]
struct OpeningMidiMix {
    volume: Option<u8>,
    pan: Option<u8>,
    reverb_depth: u8,
}

#[derive(Clone, Default)]
struct MidiMixAutomation {
    opening: [OpeningMidiMix; 16],
    volume: [Vec<(u64, u8)>; 16],
    pan: [Vec<(u64, u8)>; 16],
}

impl MidiMixAutomation {
    fn midi_values(&self, index: usize, tick: u64) -> [u8; 2] {
        let opening = self.opening[index];
        let current = |events: &[(u64, u8)], initial| {
            events[..events.partition_point(|&(event_tick, _)| event_tick <= tick)]
                .last().map_or(initial, |&(_, value)| value)
        };
        [
            current(&self.volume[index], opening.volume.unwrap_or(100)),
            current(&self.pan[index], opening.pan.unwrap_or(64)),
        ]
    }

    fn channel_values(&self, channel: &MixerChannel, tick: u64) -> [u8; 2] {
        let index = channel.channel as usize;
        if index >= 16 { return [channel.volume, channel.pan]; }
        let [volume, pan] = self.midi_values(index, tick);
        [
            if channel.volume_override { channel.volume } else { volume },
            if channel.pan_override { channel.pan } else { pan },
        ]
    }
}

fn read_midi_mix(smf: &Smf<'_>) -> MidiMixAutomation {
    const CONTROLLERS: [u8; 3] = [7, 10, 91];
    let mut first_note: [Option<u64>; 16] = [None; 16];
    let mut controls = Vec::new();
    for track in &smf.tracks {
        let mut tick = 0u64;
        for event in track {
            tick += u64::from(event.delta.as_int());
            if let TrackEventKind::Midi { channel, message } = event.kind {
                let channel = channel.as_int() as usize;
                match message {
                    MidiMessage::NoteOn { vel, .. } if vel.as_int() > 0 => {
                        first_note[channel] = Some(first_note[channel].map_or(tick, |first| first.min(tick)));
                    }
                    MidiMessage::Controller { controller, value } => {
                        if let Some(index) = CONTROLLERS.iter().position(|&cc| cc == controller.as_int()) {
                            controls.push((tick, channel, index, value.as_int()));
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    let mut opening = [[None; 3]; 16];
    let mut last_tick = [[0; 3]; 16];
    let mut automation = MidiMixAutomation::default();
    for (tick, channel, index, value) in controls {
        match index {
            0 => automation.volume[channel].push((tick, value)),
            1 => automation.pan[channel].push((tick, value)),
            _ => {}
        }
        if tick >= last_tick[channel][index] && tick <= first_note[channel].unwrap_or(0) {
            last_tick[channel][index] = tick;
            opening[channel][index] = Some(value);
        }
    }
    for events in automation.volume.iter_mut().chain(automation.pan.iter_mut()) {
        events.sort_by_key(|&(tick, _)| tick);
    }
    automation.opening = opening.map(|[volume, pan, reverb]| OpeningMidiMix {
        volume,
        pan,
        reverb_depth: ((u16::from(reverb.unwrap_or(0)) * 100 + 63) / 127) as u8,
    });
    automation
}

#[test]
fn opening_midi_mix_uses_controller_setup_before_each_channels_first_note() {
    use midly::{Format, Header, TrackEvent};

    let midi = |delta: u32, channel: u8, message| TrackEvent {
        delta: delta.into(),
        kind: TrackEventKind::Midi { channel: channel.into(), message },
    };
    let cc = |controller: u8, value: u8| MidiMessage::Controller {
        controller: controller.into(),
        value: value.into(),
    };
    let note = MidiMessage::NoteOn { key: 60.into(), vel: 100.into() };
    let mut smf = Smf::new(Header::new(Format::Parallel, Timing::Metrical(480.into())));
    smf.tracks.push(vec![
        midi(0, 0, cc(7, 80)),
        midi(10, 0, cc(91, 64)),
        midi(10, 0, note),
        midi(1, 0, cc(10, 127)),
        midi(1, 0, cc(7, 120)),
        midi(0, 1, note),
    ]);
    smf.tracks.push(vec![midi(5, 0, cc(7, 0)), midi(10, 0, cc(10, 32))]);

    let automation = read_midi_mix(&smf);
    let mix = automation.opening;
    assert_eq!(mix[0].volume, Some(0));
    assert_eq!(mix[0].pan, Some(32));
    assert_eq!(mix[0].reverb_depth, 50);
    assert_eq!((mix[1].volume, mix[1].pan), (None, None));
    let mut channel = default_channels(None).remove(0);
    assert_eq!(automation.channel_values(&channel, 20), [0, 32]);
    assert_eq!(automation.channel_values(&channel, 22), [120, 127]);
    channel.volume = 72;
    channel.volume_override = true;
    assert_eq!(automation.channel_values(&channel, 22), [72, 127]);
    channel.volume_override = false;
    channel.pan = 48;
    channel.pan_override = true;
    assert_eq!(automation.channel_values(&channel, 22), [120, 48]);
    assert_eq!(automation.channel_values(&channel, 20), [0, 48]);
    let saved = serde_json::to_string(&channel).unwrap();
    let restored: MixerChannel = serde_json::from_str(&saved).unwrap();
    assert_eq!(automation.channel_values(&restored, 22), [120, 48]);

    let mut legacy = serde_json::to_value(&channel).unwrap();
    let fields = legacy.as_object_mut().unwrap();
    fields.remove("volumeOverride");
    fields.remove("panOverride");
    let legacy: MixerChannel = serde_json::from_value(legacy).unwrap();
    assert_eq!(automation.channel_values(&legacy, 22), [72, 48]);
}

fn detect_percussion_channels(smf: &Smf<'_>) -> [bool; 16] {
    const GM_DRUM_CHANNEL: usize = 9;
    const SECOND_DRUM_CHANNEL: usize = 10;
    let mut detected = [false; 16];
    let mut drum_notes = std::collections::HashSet::new();
    let mut second_channel_notes = std::collections::HashSet::new();

    for track in &smf.tracks {
        let mut tick = 0u64;
        for event in track {
            tick += u64::from(event.delta.as_int());
            match &event.kind {
                TrackEventKind::SysEx(bytes) => {
                    if let Some(channel) = percussion_sysex_channel(bytes) {
                        detected[channel] = true;
                    }
                }
                // XG kit banks are a stronger signal than the GM name of a
                // program number, which means something else in a drum bank.
                TrackEventKind::Midi { channel, message: MidiMessage::Controller { controller, value } }
                    if controller.as_int() == 0 && matches!(value.as_int(), 126 | 127) =>
                {
                    detected[usize::from(channel.as_int())] = true;
                }
                TrackEventKind::Midi { channel, message: MidiMessage::NoteOn { key, vel } }
                    if vel.as_int() > 0 =>
                {
                    let note = (tick, key.as_int());
                    match usize::from(channel.as_int()) {
                        GM_DRUM_CHANNEL if (35..=81).contains(&key.as_int()) => { drum_notes.insert(note); }
                        SECOND_DRUM_CHANNEL => { second_channel_notes.insert(note); }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    // Some exports duplicate the GM drum part on channel 11 without emitting
    // bank or part-mode events. Look for repeated exact matches of tick and key.
    if !detected[SECOND_DRUM_CHANNEL] {
        let matching_hits: std::collections::HashSet<_> = second_channel_notes.iter()
            .filter(|note| drum_notes.contains(note)).map(|&(tick, _)| tick).collect();
        let matched_notes = second_channel_notes.intersection(&drum_notes).count();
        detected[SECOND_DRUM_CHANNEL] = matching_hits.len() >= 4
            && matched_notes * 4 >= second_channel_notes.len() * 3;
    }
    detected[GM_DRUM_CHANNEL] = true;
    detected
}

#[test]
fn percussion_detection_uses_midi_signals_instead_of_track_names() {
    use midly::{Format, Header, TrackEvent};

    let event = |kind| TrackEvent { delta: 0.into(), kind };
    let mut smf = Smf::new(Header::new(Format::SingleTrack, Timing::Metrical(480.into())));
    smf.tracks.push(vec![
        event(TrackEventKind::Meta(MetaMessage::TrackName(b"Rhythm Guitar and Drums"))),
        event(TrackEventKind::Midi {
            channel: 0.into(),
            message: MidiMessage::NoteOn { key: 60.into(), vel: 100.into() },
        }),
        event(TrackEventKind::Midi {
            channel: 10.into(),
            message: MidiMessage::Controller { controller: 0.into(), value: 127.into() },
        }),
        event(TrackEventKind::SysEx(&[0x43, 0x10, 0x4c, 0x08, 11, 0x07, 1, 0xf7])),
    ]);

    let mut expected = [false; 16];
    expected[9..12].fill(true);
    assert_eq!(detect_percussion_channels(&smf), expected);
}

#[test]
fn guitar_names_do_not_override_percussion_bank_select() {
    use midly::{Format, Header, TrackEvent};

    let event = |kind| TrackEvent { delta: 0.into(), kind };
    let mut smf = Smf::new(Header::new(Format::Parallel, Timing::Metrical(480.into())));
    smf.tracks.push(vec![
        event(TrackEventKind::Meta(MetaMessage::TrackName(b"Rhythm Guitar"))),
        event(TrackEventKind::Midi {
            channel: 9.into(),
            message: MidiMessage::NoteOn { key: 60.into(), vel: 100.into() },
        }),
    ]);
    smf.tracks.push(vec![
        event(TrackEventKind::Meta(MetaMessage::MidiChannel(10.into()))),
        event(TrackEventKind::Meta(MetaMessage::InstrumentName(b"LEAD GUITAR"))),
        event(TrackEventKind::Midi {
            channel: 10.into(),
            message: MidiMessage::Controller { controller: 0.into(), value: 127.into() },
        }),
        event(TrackEventKind::SysEx(&[0x43, 0x10, 0x4c, 0x08, 11, 0x07, 1, 0xf7])),
    ]);
    let mut expected = [false; 16];
    expected[9..12].fill(true);
    assert_eq!(detect_percussion_channels(&smf), expected);
}

#[test]
fn guitar_program_numbers_do_not_override_percussion_bank_select() {
    use midly::{Format, Header, TrackEvent};

    let mut smf = Smf::new(Header::new(Format::Parallel, Timing::Metrical(480.into())));
    smf.tracks.push([9, 10].into_iter().map(|channel| TrackEvent {
        delta: 120.into(),
        kind: TrackEventKind::Midi { channel: channel.into(), message: MidiMessage::NoteOn { key: 60.into(), vel: 100.into() } },
    }).collect());
    smf.tracks.push([9, 10].into_iter().map(|channel| TrackEvent {
        delta: 0.into(),
        kind: TrackEventKind::Midi { channel: channel.into(), message: MidiMessage::ProgramChange { program: 27.into() } },
    }).collect());
    smf.tracks[1].insert(0, TrackEvent {
        delta: 0.into(),
        kind: TrackEventKind::Midi {
            channel: 10.into(),
            message: MidiMessage::Controller { controller: 0.into(), value: 127.into() },
        },
    });
    let detected = detect_percussion_channels(&smf);
    assert!(detected[9]);
    assert!(detected[10]);
    smf.tracks[1].remove(0);
    assert!(!detect_percussion_channels(&smf)[10]);
}

#[test]
fn channel_eleven_can_follow_duplicated_drum_hits_without_kit_metadata() {
    use midly::{Format, Header, TrackEvent};

    let mut smf = Smf::new(Header::new(Format::Parallel, Timing::Metrical(480.into())));
    for channel in [9, 10] {
        smf.tracks.push([36, 42, 38, 42].into_iter().map(|key| TrackEvent {
            delta: 120.into(),
            kind: TrackEventKind::Midi {
                channel: channel.into(),
                message: MidiMessage::NoteOn { key: key.into(), vel: 100.into() },
            },
        }).collect());
    }
    assert!(detect_percussion_channels(&smf)[10]);
    smf.tracks[1][0].delta = 121.into();
    assert!(!detect_percussion_channels(&smf)[10]);
}

fn detect_bass_channels(smf: &Smf<'_>) -> [bool; 16] {
    let mut detected = [false; 16];
    let mut events = Vec::new();

    for track in &smf.tracks {
        let mut tick = 0u64;
        let mut named_bass = false;
        let mut note_channels = [false; 16];
        for event in track {
            tick += u64::from(event.delta.as_int());
            match &event.kind {
                TrackEventKind::Meta(MetaMessage::TrackName(bytes) | MetaMessage::InstrumentName(bytes)) => {
                    let name = String::from_utf8_lossy(bytes).to_ascii_lowercase();
                    named_bass |= name.split(|c: char| !c.is_ascii_alphabetic())
                        .any(|word| matches!(word, "bass" | "contrabass"));
                }
                TrackEventKind::Midi { channel, message } => {
                    let index = channel.as_int() as usize;
                    match message {
                        MidiMessage::ProgramChange { program } => events.push((tick, index, Some(program.as_int()))),
                        MidiMessage::NoteOn { vel, .. } if vel.as_int() > 0 => {
                            note_channels[index] = true;
                            events.push((tick, index, None));
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if named_bass && note_channels.iter().filter(|&&active| active).count() == 1 {
            for (channel, active) in note_channels.into_iter().enumerate() {
                detected[channel] |= active;
            }
        }
    }

    events.sort_by_key(|&(tick, _, _)| tick);
    let mut programs = [0; 16];
    for (_, channel, program) in events {
        if let Some(program) = program {
            programs[channel] = program;
        } else if matches!(programs[channel], 32..=39 | 43 | 87) {
            detected[channel] = true;
        }
    }
    detected
}

fn detect_voice_melody_channel(smf: &Smf<'_>, percussion: &[bool; 16], bass: &[bool; 16]) -> Option<u8> {
    use std::collections::HashSet;

    let mut onsets: [HashSet<u64>; 16] = std::array::from_fn(|_| HashSet::new());
    let mut named = [false; 16];
    let mut linked_lyrics = [false; 16];
    let mut lyric_ticks = HashSet::new();

    for track in &smf.tracks {
        let mut tick = 0;
        let mut note_channels = HashSet::new();
        let mut prefixes = HashSet::new();
        let mut named_melody = false;
        let mut has_lyrics = false;
        for event in track {
            tick += u64::from(event.delta.as_int());
            match event.kind {
                TrackEventKind::Meta(MetaMessage::TrackName(bytes) | MetaMessage::InstrumentName(bytes)) => {
                    let name = String::from_utf8_lossy(bytes).to_ascii_lowercase();
                    let words: Vec<_> = name.split(|c: char| !c.is_ascii_alphabetic()).collect();
                    named_melody |= words.iter().any(|&word| matches!(word, "melody" | "vocal" | "vocals" | "voice" | "singer"))
                        && !words.iter().any(|&word| matches!(word, "backing" | "harmony" | "choir" | "chorus" | "background"));
                }
                TrackEventKind::Meta(MetaMessage::MidiChannel(channel)) => {
                    prefixes.insert(usize::from(channel.as_int()));
                }
                TrackEventKind::Meta(MetaMessage::Lyric(bytes)) if bytes.iter().any(|&byte| byte.is_ascii_alphanumeric() || !byte.is_ascii()) => {
                    has_lyrics = true;
                    lyric_ticks.insert(tick);
                }
                TrackEventKind::Midi { channel, message: MidiMessage::NoteOn { vel, .. } } if vel.as_int() > 0 => {
                    let channel = usize::from(channel.as_int());
                    if !percussion[channel] {
                        note_channels.insert(channel);
                        onsets[channel].insert(tick);
                    }
                }
                _ => {}
            }
        }
        let channel = if prefixes.len() == 1 {
            prefixes.into_iter().next()
        } else if note_channels.len() == 1 {
            note_channels.into_iter().next()
        } else {
            None
        };
        if let Some(channel) = channel {
            named[channel] |= named_melody;
            linked_lyrics[channel] |= has_lyrics && !bass[channel];
        }
    }

    for candidates in [named, linked_lyrics] {
        let mut active = (0..16).filter(|&channel| candidates[channel] && !onsets[channel].is_empty());
        if let (Some(channel), None) = (active.next(), active.next()) {
            return Some(channel as u8);
        }
    }
    if lyric_ticks.len() < 4 {
        return None;
    }
    // Separate karaoke lyric tracks can identify the melody by its note onsets.
    let mut scores: Vec<_> = (0..16).filter(|&channel| !bass[channel])
        .map(|channel| (onsets[channel].intersection(&lyric_ticks).count(), channel))
        .collect();
    scores.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let &(matches, channel) = scores.first()?;
    let runner_up = scores.get(1).map_or(0, |score| score.0);
    (matches >= 4 && matches * 2 >= lyric_ticks.len() && matches >= runner_up + 2).then_some(channel as u8)
}

#[test]
fn voice_melody_detection_uses_track_cues_and_requires_clear_lyric_alignment() {
    fn note(channel: u8, delta: u32) -> midly::TrackEvent<'static> {
        midly::TrackEvent {
            delta: delta.into(),
            kind: TrackEventKind::Midi {
                channel: channel.into(),
                message: MidiMessage::NoteOn { key: 60.into(), vel: 80.into() },
            },
        }
    }

    fn meta(message: MetaMessage<'static>, delta: u32) -> midly::TrackEvent<'static> {
        midly::TrackEvent { delta: delta.into(), kind: TrackEventKind::Meta(message) }
    }

    let mut smf = Smf::new(midly::Header::new(midly::Format::Parallel, Timing::Metrical(96.into())));
    let flags = [false; 16];
    smf.tracks = vec![
        vec![meta(MetaMessage::TrackName(b"Backing Vocals"), 0), note(0, 0)],
        vec![meta(MetaMessage::TrackName(b"Lead Vocals"), 0), note(3, 0)],
    ];
    let detected = detect_voice_melody_channel(&smf, &flags, &flags);
    assert_eq!(detected, Some(3));
    let muted: Vec<_> = default_channels(detected).into_iter().filter(|channel| channel.muted).map(|channel| channel.channel).collect();
    assert_eq!(muted, [3]);

    smf.tracks = vec![
        vec![meta(MetaMessage::MidiChannel(5.into()), 0), meta(MetaMessage::Lyric(b"Sing"), 0)],
        vec![note(5, 0), note(0, 0)],
    ];
    assert_eq!(detect_voice_melody_channel(&smf, &flags, &flags), Some(5));

    smf.tracks = vec![
        (0..5).map(|_| meta(MetaMessage::Lyric(b"word"), 96)).collect(),
        (0..5).map(|_| note(6, 96)).collect(),
        (0..5).map(|_| note(0, 192)).collect(),
    ];
    assert_eq!(detect_voice_melody_channel(&smf, &flags, &flags), Some(6));
    smf.tracks[2] = (0..5).map(|_| note(0, 96)).collect();
    let detected = detect_voice_melody_channel(&smf, &flags, &flags);
    assert_eq!(detected, None);
    let muted: Vec<_> = default_channels(detected).into_iter().filter(|channel| channel.muted).map(|channel| channel.channel).collect();
    assert_eq!(muted, [0]);
}

fn percussion_sysex_channel(bytes: &[u8]) -> Option<usize> {
    match bytes.strip_suffix(&[0xf7]).unwrap_or(bytes) {
        [0x41, device, 0x42, 0x12, 0x40, block @ 0x10..=0x1f, 0x15, map @ 1..=2, checksum]
            if *device < 0x20 && (0x40u16 + u16::from(*block) + 0x15 + u16::from(*map) + u16::from(*checksum)) % 128 == 0 =>
        {
            // Roland GS block zero is channel 10. Blocks 1–9 are channels
            // 1–9 and blocks A–F are channels 11–16.
            let block = usize::from(*block & 0x0f);
            Some(match block { 0 => 9, 1..=9 => block - 1, _ => block })
        }
        [0x43, 0x10..=0x1f, 0x4c, 0x08, part @ 0..=15, 0x07, 1..=3] => Some(usize::from(*part)),
        _ => None,
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct LyricCue {
    tick: u64,
    text: String,
}

#[derive(Clone, Default)]
struct LyricTimeline {
    song_path: String,
    song_title: String,
    cues: Vec<LyricCue>,
    word_cues: Vec<LyricCue>,
    total_ticks: u64,
    detected_tempo: f64,
    ppq: u64,
    tempo_map: Vec<(u64, u32)>,
    time_signature_map: Vec<(u64, u8, u8)>,
    program_cues: Vec<ProgramCue>,
    percussion_channels: [bool; 16],
    bass_channels: [bool; 16],
    voice_melody_channel: Option<u8>,
    midi_mix: Arc<MidiMixAutomation>,
}

#[derive(Clone)]
struct ProgramCue { tick: u64, channel: u8, program: u8 }

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct LiveSnapshot {
    song_title: String,
    lyrics_available: bool,
    playing: bool,
    current_tick: u64,
    total_ticks: u64,
    current_seconds: f64,
    total_seconds: f64,
    current_line: String,
    next_line: String,
    current_word: String,
    current_line_number: usize,
    total_lines: usize,
    detected_tempo: f64,
    current_beat: u8,
    beats_per_bar: u8,
    beat_elapsed_seconds: f64,
    beat_duration_seconds: f64,
    current_word_index: Option<usize>,
    next_highlight_seconds: Option<f64>,
    next_highlight_kind: Option<String>,
    channel_instruments: Vec<String>,
}

#[cfg(target_os = "android")]
static ANDROID_PIP_LYRICS: std::sync::OnceLock<(Arc<RwLock<LiveSnapshot>>, Arc<AtomicBool>)> =
    std::sync::OnceLock::new();

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_pixelprints_gnsynth_MainActivity_readFloatingLyrics(
    env: jni::JNIEnv<'_>,
    _activity: jni::objects::JObject<'_>,
) -> jni::sys::jstring {
    let Some((snapshot, playing)) = ANDROID_PIP_LYRICS.get() else {
        return std::ptr::null_mut();
    };
    let Ok(snapshot) = snapshot.read() else {
        return std::ptr::null_mut();
    };
    let lyrics = json!({
        "playing": snapshot.lyrics_available && snapshot.playing && playing.load(Ordering::Relaxed),
        "current": snapshot.current_line,
        "upcoming": snapshot.next_line,
        "highlightedWord": snapshot.current_word_index,
    }).to_string();
    drop(snapshot);
    env.new_string(lyrics).map_or(std::ptr::null_mut(), |text| text.into_raw())
}

const GM_PROGRAMS: [&str; 128] = [
    "ACOUSTIC GRAND PIANO", "BRIGHT ACOUSTIC PIANO", "ELECTRIC GRAND PIANO", "HONKY-TONK PIANO",
    "ELECTRIC PIANO 1", "ELECTRIC PIANO 2", "HARPSICHORD", "CLAVINET",
    "CELESTA", "GLOCKENSPIEL", "MUSIC BOX", "VIBRAPHONE", "MARIMBA", "XYLOPHONE", "TUBULAR BELLS", "DULCIMER",
    "DRAWBAR ORGAN", "PERCUSSIVE ORGAN", "ROCK ORGAN", "CHURCH ORGAN", "REED ORGAN", "ACCORDION", "HARMONICA", "TANGO ACCORDION",
    "ACOUSTIC GUITAR NYLON", "ACOUSTIC GUITAR STEEL", "ELECTRIC GUITAR JAZZ", "ELECTRIC GUITAR CLEAN", "ELECTRIC GUITAR MUTED", "OVERDRIVEN GUITAR", "DISTORTION GUITAR", "GUITAR HARMONICS",
    "ACOUSTIC BASS", "FINGERED BASS", "PICKED BASS", "FRETLESS BASS", "SLAP BASS 1", "SLAP BASS 2", "SYNTH BASS 1", "SYNTH BASS 2",
    "VIOLIN", "VIOLA", "CELLO", "CONTRABASS", "TREMOLO STRINGS", "PIZZICATO STRINGS", "ORCHESTRAL HARP", "TIMPANI",
    "STRING ENSEMBLE 1", "STRING ENSEMBLE 2", "SYNTH STRINGS 1", "SYNTH STRINGS 2", "CHOIR Aahs", "VOICE Oohs", "SYNTH VOICE", "ORCHESTRA HIT",
    "TRUMPET", "TROMBONE", "TUBA", "MUTED TRUMPET", "FRENCH HORN", "BRASS SECTION", "SYNTH BRASS 1", "SYNTH BRASS 2",
    "SOPRANO SAX", "ALTO SAX", "TENOR SAX", "BARITONE SAX", "OBOE", "ENGLISH HORN", "BASSOON", "CLARINET",
    "PICCOLO", "FLUTE", "RECORDER", "PAN FLUTE", "BLOWN BOTTLE", "SHAKUHACHI", "WHISTLE", "OCARINA",
    "SQUARE LEAD", "SAWTOOTH LEAD", "CALLIOPE LEAD", "CHIFF LEAD", "CHARANG LEAD", "VOICE LEAD", "FIFTHS LEAD", "BASS + LEAD",
    "NEW AGE PAD", "WARM PAD", "POLYSYNTH PAD", "CHOIR PAD", "BOWED PAD", "METALLIC PAD", "HALO PAD", "SWEEP PAD",
    "RAIN FX", "SOUNDTRACK FX", "CRYSTAL FX", "ATMOSPHERE FX", "BRIGHTNESS FX", "GOBLINS FX", "ECHOES FX", "SCI-FI FX",
    "SITAR", "BANJO", "SHAMISEN", "KOTO", "KALIMBA", "BAG PIPE", "FIDDLE", "SHANAI",
    "TINKLE BELL", "AGOGO", "STEEL DRUMS", "WOODBLOCK", "TAIKO DRUM", "MELODIC TOM", "SYNTH DRUM", "REVERSE CYMBAL",
    "GUITAR FRET NOISE", "BREATH NOISE", "SEASHORE", "BIRD TWEET", "TELEPHONE RING", "HELICOPTER", "APPLAUSE", "GUNSHOT",
];

fn instrument_names_at(timeline: &LyricTimeline, tick: u64) -> Vec<String> {
    let mut programs = [0u8; 16];
    for cue in timeline.program_cues.iter().filter(|cue| cue.tick <= tick) {
        programs[cue.channel as usize] = cue.program.min(127);
    }
    (0..16).map(|channel| {
        let program = programs[channel];
        if timeline.percussion_channels[channel] {
            if program == 0 { "STANDARD KIT".to_string() } else { format!("DRUM KIT {}", u16::from(program) + 1) }
        } else {
            GM_PROGRAMS[program as usize].to_string()
        }
    }).collect()
}

fn ticks_to_seconds(from_tick: u64, to_tick: u64, ppq: u64, tempo_map: &[(u64, u32)]) -> f64 {
    if to_tick <= from_tick || ppq == 0 { return 0.0; }
    let mut cursor = from_tick;
    let mut micros = tempo_map.iter().rev().find(|(tick, _)| *tick <= from_tick)
        .map(|(_, value)| *value).unwrap_or(500_000) as f64;
    let mut seconds = 0.0;
    for (event_tick, event_micros) in tempo_map.iter().filter(|(tick, _)| *tick > from_tick && *tick < to_tick) {
        seconds += ((*event_tick - cursor) as f64 * micros) / (ppq as f64 * 1_000_000.0);
        cursor = *event_tick;
        micros = *event_micros as f64;
    }
    seconds + ((to_tick - cursor) as f64 * micros) / (ppq as f64 * 1_000_000.0)
}

fn detect_midi_tempo(smf: &Smf<'_>) -> f64 {
    let mut tempo_events: Vec<(u64, u32)> = Vec::new();
    for track in &smf.tracks {
        let mut tick = 0u64;
        for event in track {
            tick = tick.saturating_add(event.delta.as_int() as u64);
            if let TrackEventKind::Meta(MetaMessage::Tempo(value)) = &event.kind {
                let micros = value.as_int();
                if micros > 0 {
                    tempo_events.push((tick, micros));
                }
            }
        }
    }
    tempo_events.sort_by_key(|(tick, _)| *tick);
    tempo_events.first()
        .map(|(_, micros)| (60_000_000.0 / *micros as f64).clamp(30.0, 300.0))
        .unwrap_or(120.0)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DetectedMidiKey { tick: u64, tonic: u8, mode: String, label: String }

fn midi_key(tick: u64, tonic: u8, minor: bool) -> DetectedMidiKey {
    const NAMES: [&str; 12] = ["C","C#","D","D#","E","F","F#","G","G#","A","A#","B"];
    let mode = if minor { "Minor" } else { "Major" };
    DetectedMidiKey { tick, tonic, mode: mode.to_string(), label: format!("{} {}", NAMES[tonic as usize], mode) }
}

fn estimate_opening_key(smf: &Smf<'_>, percussion_channels: &[bool; 16], end_tick: u64) -> Option<DetectedMidiKey> {
    let ppq = match &smf.header.timing { Timing::Metrical(value) => value.as_int() as u64, _ => 480 };
    let mut chroma = [0.0f64; 12];
    for track in &smf.tracks {
        let mut tick = 0u64;
        let mut active: HashMap<(u8, u8), Vec<(u64, u8)>> = HashMap::new();
        let mut track_end = 0u64;
        for event in track {
            tick = tick.saturating_add(event.delta.as_int() as u64);
            if tick >= end_tick {
                track_end = end_tick;
                break;
            }
            track_end = tick;
            if let TrackEventKind::Midi { channel, message } = &event.kind {
                if percussion_channels[channel.as_int() as usize] { continue; }
                match message {
                    MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                        active.entry((channel.as_int(), key.as_int())).or_default().push((tick, vel.as_int()));
                    }
                    MidiMessage::NoteOff { key, .. } | MidiMessage::NoteOn { key, vel: _ } => {
                        if let Some(starts) = active.get_mut(&(channel.as_int(), key.as_int())) {
                            if let Some((start, velocity)) = starts.pop() {
                                let duration = tick.saturating_sub(start).max(1).min(ppq.saturating_mul(8).max(1));
                                chroma[(key.as_int() % 12) as usize] += duration as f64 * (0.5 + velocity as f64 / 254.0);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        for ((_, key), starts) in active {
            for (start, velocity) in starts {
                let duration = track_end.saturating_sub(start).max(ppq / 4).min(ppq.saturating_mul(4).max(1));
                chroma[(key % 12) as usize] += duration as f64 * (0.5 + velocity as f64 / 254.0);
            }
        }
    }
    if chroma.iter().sum::<f64>() <= 0.0 { return None; }
    const MAJOR: [f64; 12] = [6.35,2.23,3.48,2.33,4.38,4.09,2.52,5.19,2.39,3.66,2.29,2.88];
    const MINOR: [f64; 12] = [6.33,2.68,3.52,5.38,2.60,3.53,2.54,4.75,3.98,2.69,3.34,3.17];
    let mean = chroma.iter().sum::<f64>() / 12.0;
    let centered: [f64; 12] = std::array::from_fn(|i| chroma[i] - mean);
    let mut best = (f64::NEG_INFINITY, 0usize, false);
    for tonic in 0..12 {
        for (minor, profile) in [(false, &MAJOR), (true, &MINOR)] {
            let score = (0..12).map(|i| centered[(i + tonic) % 12] * profile[i]).sum::<f64>();
            if score > best.0 { best = (score, tonic, minor); }
        }
    }
    Some(midi_key(0, best.1 as u8, best.2))
}

fn detect_midi_key_timeline(smf: &Smf<'_>) -> Vec<DetectedMidiKey> {
    let percussion = detect_percussion_channels(smf);
    let mut first_note = None;
    let mut signatures = Vec::new();
    for track in &smf.tracks {
        let mut tick = 0u64;
        for event in track {
            tick += u64::from(event.delta.as_int());
            match event.kind {
                TrackEventKind::Meta(MetaMessage::KeySignature(sharps, minor)) if (-7..=7).contains(&sharps) => {
                    let tonic = (i16::from(sharps) * 7 + if minor { 9 } else { 0 }).rem_euclid(12) as u8;
                    signatures.push(midi_key(tick, tonic, minor));
                }
                TrackEventKind::Midi { channel, message: MidiMessage::NoteOn { vel, .. } }
                    if vel.as_int() > 0 && !percussion[channel.as_int() as usize] =>
                {
                    first_note = Some(first_note.map_or(tick, |first: u64| first.min(tick)));
                }
                _ => {}
            }
        }
    }
    signatures.sort_by_key(|key| key.tick);
    if let Some(index) = signatures.iter().rposition(|key| key.tick <= first_note.unwrap_or(0)) {
        signatures.drain(..index);
        signatures[0].tick = 0;
    } else if let Some(first) = first_note {
        let ppq = match smf.header.timing { Timing::Metrical(value) => u64::from(value.as_int()), _ => 480 };
        let end = first.saturating_add(ppq.max(1) * 32);
        let end = signatures.first().map_or(end, |key| end.min(key.tick));
        if let Some(opening) = estimate_opening_key(smf, &percussion, end) {
            signatures.insert(0, opening);
        }
    }
    signatures
}

#[tauri::command]
fn detect_midi_key(path: String) -> Result<Vec<DetectedMidiKey>, String> {
    let resolved_path = resolve_midi_path(&path)?;
    let bytes = fs::read(&resolved_path).map_err(|e| format!("Could not read MIDI for key detection: {}", e))?;
    let smf = Smf::parse(&bytes).map_err(|e| format!("Could not parse MIDI for key detection: {:?}", e))?;
    Ok(detect_midi_key_timeline(&smf))
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MidiChordCue { tick: u64, root: u8, suffix: String, bass: u8, clear: bool }

fn identify_chord(active: &[u16; 128]) -> Option<(u8, String, u8)> {
    // Conservative triad-only recognition: only Major and Minor are supported.
    // Requiring all three chord tones and limiting unrelated pitch classes helps
    // prevent passing melody notes from producing unstable chord labels.
    let mut pcs = [false; 12];
    let mut bass_note: Option<usize> = None;
    for note in 0..128 {
        if active[note] > 0 {
            pcs[note % 12] = true;
            bass_note = Some(bass_note.map_or(note, |old| old.min(note)));
        }
    }
    let distinct = pcs.iter().filter(|v| **v).count();
    if distinct < 3 || distinct > 4 { return None; }
    let bass = (bass_note? % 12) as u8;
    let templates: [(&str, &[u8]); 2] = [
        ("", &[0, 4, 7]),
        ("m", &[0, 3, 7]),
    ];
    let mut candidates: Vec<(f64, u8, String)> = Vec::new();
    for root in 0..12u8 {
        for (suffix, intervals) in templates.iter() {
            let matched = intervals.iter()
                .filter(|interval| pcs[(root as usize + **interval as usize) % 12])
                .count();
            if matched != 3 { continue; }
            let extras = (0..12).filter(|pc| pcs[*pc]
                && !intervals.iter().any(|i| *pc == (root as usize + *i as usize) % 12))
                .count();
            if extras > 1 { continue; }
            let root_bonus = if bass == root { 0.25 }
                else if intervals.iter().any(|i| (root + *i) % 12 == bass) { 0.05 }
                else { -0.10 };
            let score = 3.0 - (extras as f64 * 2.0) + root_bonus;
            candidates.push((score, root, suffix.to_string()));
        }
    }
    candidates.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let best = candidates.first()?;
    // If two roots are equally plausible, prefer silence over a guessed chord.
    if candidates.get(1).map_or(false, |second| (best.0 - second.0).abs() < 0.20) {
        return None;
    }
    // Keep the display simple: root + Major/Minor only, without slash-bass labels.
    Some((best.1, best.2.clone(), best.1))
}

fn analyze_chords_from_smf(smf: &Smf<'_>) -> Vec<MidiChordCue> {
    let percussion_channels = detect_percussion_channels(smf);
    let mut events: Vec<(u64, u8, u8, bool)> = Vec::new();
    for track in &smf.tracks {
        let mut tick = 0u64;
        for event in track {
            tick = tick.saturating_add(event.delta.as_int() as u64);
            if let TrackEventKind::Midi { channel, message } = &event.kind {
                let ch = channel.as_int();
                if percussion_channels[ch as usize] { continue; } // Exclude detected percussion channels from harmony recognition.
                match message {
                    MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => events.push((tick, ch, key.as_int(), true)),
                    MidiMessage::NoteOff { key, .. } | MidiMessage::NoteOn { key, vel: _ } => events.push((tick, ch, key.as_int(), false)),
                    _ => {}
                }
            }
        }
    }
    events.sort_by_key(|event| event.0);
    let mut active = [0u16; 128];
    let mut result: Vec<MidiChordCue> = Vec::new();
    let mut index = 0usize;
    let mut previous: Option<(u8, String, u8)> = None;
    while index < events.len() {
        let tick = events[index].0;
        while index < events.len() && events[index].0 == tick {
            let (_, _, note, on) = events[index];
            if on { active[note as usize] = active[note as usize].saturating_add(1); }
            else { active[note as usize] = active[note as usize].saturating_sub(1); }
            index += 1;
        }
        let chord = identify_chord(&active);
        if chord != previous {
            if let Some((root, suffix, bass)) = chord.clone() {
                result.push(MidiChordCue { tick, root, suffix, bass, clear: false });
            } else if previous.is_some() {
                result.push(MidiChordCue { tick, root: 0, suffix: String::new(), bass: 0, clear: true });
            }
            previous = chord;
        }
    }
    result
}

#[tauri::command]
fn analyze_midi_chords(path: String) -> Result<Vec<MidiChordCue>, String> {
    let resolved_path = resolve_midi_path(&path)?;
    let bytes = fs::read(&resolved_path).map_err(|e| format!("Could not read MIDI for chord analysis: {}", e))?;
    let smf = Smf::parse(&bytes).map_err(|e| format!("Could not parse MIDI for chord analysis: {:?}", e))?;
    Ok(analyze_chords_from_smf(&smf))
}

fn detect_midi_time_signatures(smf: &Smf<'_>) -> Vec<(u64, u8, u8)> {
    let mut events = Vec::new();
    for track in &smf.tracks {
        let mut tick = 0u64;
        for event in track {
            tick = tick.saturating_add(event.delta.as_int() as u64);
            if let TrackEventKind::Meta(MetaMessage::TimeSignature(numerator, denominator, _, _)) = &event.kind {
                let denominator_value = 1u8.checked_shl(*denominator as u32).unwrap_or(4);
                if *numerator > 0 && denominator_value > 0 {
                    events.push((tick, *numerator, denominator_value));
                }
            }
        }
    }
    events.sort_by_key(|(tick, _, _)| *tick);
    if !events.iter().any(|(tick, _, _)| *tick == 0) { events.insert(0, (0, 4, 4)); }
    events
}

fn parse_embedded_lyrics(path: &str) -> Result<LyricTimeline, String> {
    let resolved_path = resolve_midi_path(path)?;
    let bytes = std::fs::read(&resolved_path)
        .map_err(|e| format!("Could not read MIDI file for lyrics: {}", e))?;
    let smf = Smf::parse(&bytes)
        .map_err(|e| format!("Could not parse MIDI lyric events: {:?}", e))?;

    let ppq = match &smf.header.timing {
        Timing::Metrical(value) => value.as_int() as u64,
        _ => return Err("This MIDI uses SMPTE timing; embedded lyric synchronization currently requires PPQ timing.".into()),
    };

    let mut lyric_events: Vec<(u64, String)> = Vec::new();
    let mut text_fallback: Vec<(u64, String)> = Vec::new();
    let mut tempo_events: Vec<(u64, u32)> = Vec::new();
    let mut time_signature_events: Vec<(u64, u8, u8)> = Vec::new();
    let mut program_cues: Vec<ProgramCue> = Vec::new();
    let mut total_ticks = 0u64;

    for track in &smf.tracks {
        let mut tick = 0u64;
        for event in track {
            tick = tick.saturating_add(event.delta.as_int() as u64);
            total_ticks = total_ticks.max(tick);
            match &event.kind {
                TrackEventKind::Midi { channel, message: MidiMessage::ProgramChange { program } } => {
                    program_cues.push(ProgramCue { tick, channel: channel.as_int(), program: program.as_int() });
                }
                TrackEventKind::Meta(message) => match message {
                    MetaMessage::Lyric(data) => {
                        let value = String::from_utf8_lossy(data).trim_matches('\u{feff}').to_string();
                        // Preserve standalone CR/LF lyric meta events: they are
                        // intentional karaoke line separators, not empty content.
                        if !value.trim().is_empty() || value.contains('\r') || value.contains('\n') {
                            lyric_events.push((tick, value));
                        }
                    }
                    MetaMessage::Text(data) => {
                        let value = String::from_utf8_lossy(data).trim_matches('\u{feff}').to_string();
                        // Text-track fallback can use the same standalone line-break markers.
                        if (!value.trim().is_empty() || value.contains('\r') || value.contains('\n'))
                            && !value.starts_with('@') {
                            text_fallback.push((tick, value));
                        }
                    }
                    MetaMessage::Tempo(value) => tempo_events.push((tick, value.as_int())),
                    MetaMessage::TimeSignature(numerator, denominator, _, _) => {
                        let beats = *numerator;
                        let denominator_value = 1u8.checked_shl(*denominator as u32).unwrap_or(4);
                        if beats > 0 && denominator_value > 0 { time_signature_events.push((tick, beats, denominator_value)); }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    // Use the first actual Set Tempo event anywhere in the SMF. Some karaoke
    // files put tempo metadata on a separate track or after a short pickup.
    // Keep the MIDI-standard 120 BPM default only when no tempo event exists.
    tempo_events.sort_by_key(|(tick, _)| *tick);
    let detected_tempo = tempo_events.first()
        .filter(|(_, micros)| *micros > 0)
        .map(|(_, micros)| (60_000_000.0 / *micros as f64).clamp(30.0, 300.0))
        .unwrap_or(120.0);
    if !tempo_events.iter().any(|(tick, _)| *tick == 0) { tempo_events.insert(0, (0, 500_000)); }
    time_signature_events.sort_by_key(|(tick, _, _)| *tick);
    if !time_signature_events.iter().any(|(tick, _, _)| *tick == 0) { time_signature_events.insert(0, (0, 4, 4)); }
    program_cues.sort_by_key(|cue| cue.tick);

    let mut events = if lyric_events.is_empty() { text_fallback } else { lyric_events };
    events.sort_by_key(|(tick, _)| *tick);

    // Reconstruct readable lyric words from MIDI lyric fragments.
    // Karaoke files commonly split a word across multiple meta events
    // (for example "spend" + "ing ") and use trailing whitespace to mark
    // the actual word boundary. Do not guess boundaries from fragment length
    // or event timing: those heuristics split valid syllable fragments.
    let mut cues: Vec<LyricCue> = Vec::new();
    let mut word_cues: Vec<LyricCue> = Vec::new();
    let mut line_buffer = String::new();
    let mut word_buffer = String::new();
    let mut line_start = 0u64;
    let mut word_start = 0u64;

    for (tick, fragment) in &events {
        let flush_word = |word_buffer: &mut String,
                          word_cues: &mut Vec<LyricCue>,
                          line_buffer: &mut String,
                          word_start: u64| {
            if !word_buffer.is_empty() {
                let word = std::mem::take(word_buffer);
                if !line_buffer.is_empty() {
                    line_buffer.push(' ');
                }
                line_buffer.push_str(&word);
                word_cues.push(LyricCue { tick: word_start, text: word });
            }
        };
        let flush_line = |line_buffer: &mut String,
                          cues: &mut Vec<LyricCue>,
                          line_start: u64| {
            let text = line_buffer.trim().to_string();
            if !text.is_empty() {
                cues.push(LyricCue { tick: line_start, text });
                line_buffer.clear();
            }
        };

        // Treat CR/LF as explicit line boundaries. A slash or backslash is
        // ordinary lyric punctuation unless it is the entire marker event.
        let marker = fragment.trim();
        if (marker.is_empty() && (fragment.contains('\r') || fragment.contains('\n'))) || marker == "/" || marker == "\\" {
            flush_word(&mut word_buffer, &mut word_cues, &mut line_buffer, word_start);
            flush_line(&mut line_buffer, &mut cues, line_start);
            continue;
        }

        for ch in fragment.chars() {
            if ch == '\r' || ch == '\n' {
                flush_word(&mut word_buffer, &mut word_cues, &mut line_buffer, word_start);
                flush_line(&mut line_buffer, &mut cues, line_start);
                continue;
            }
            if ch.is_whitespace() {
                flush_word(&mut word_buffer, &mut word_cues, &mut line_buffer, word_start);
                continue;
            }
            if word_buffer.is_empty() {
                if line_buffer.is_empty() {
                    line_start = *tick;
                }
                word_start = *tick;
            }
            word_buffer.push(ch);
        }
    }

    if !word_buffer.is_empty() {
        let word = std::mem::take(&mut word_buffer);
        if !line_buffer.is_empty() {
            line_buffer.push(' ');
        }
        line_buffer.push_str(&word);
        word_cues.push(LyricCue { tick: word_start, text: word });
    }
    if !line_buffer.trim().is_empty() {
        cues.push(LyricCue { tick: line_start, text: line_buffer.trim().to_string() });
    }

    cues.sort_by_key(|cue| cue.tick);
    word_cues.sort_by_key(|cue| cue.tick);
    cues.dedup_by(|a, b| a.tick == b.tick && a.text == b.text);
    word_cues.dedup_by(|a, b| a.tick == b.tick && a.text == b.text);

    let song_title = Path::new(path).file_stem().and_then(|s| s.to_str()).unwrap_or("Untitled MIDI").to_string();
    Ok(LyricTimeline { song_title, cues, word_cues, total_ticks, detected_tempo, ppq, tempo_map: tempo_events, time_signature_map: time_signature_events, program_cues, ..LyricTimeline::default() })
}

fn timeline_tick_seconds(from_tick: u64, to_tick: u64, timeline: &LyricTimeline, override_bpm: Option<f64>) -> f64 {
    if let Some(bpm) = override_bpm.filter(|v| *v > 0.0) {
        if timeline.ppq == 0 || to_tick <= from_tick { return 0.0; }
        return (to_tick - from_tick) as f64 * 60.0 / (timeline.ppq as f64 * bpm);
    }
    ticks_to_seconds(from_tick, to_tick, timeline.ppq, &timeline.tempo_map)
}

fn timeline_seconds_ticks(seconds: f64, timeline: &LyricTimeline, override_bpm: Option<f64>) -> u64 {
    if let Some(bpm) = override_bpm.filter(|v| *v > 0.0) {
        return (seconds.max(0.0) * timeline.ppq as f64 * bpm / 60.0).round() as u64;
    }
    seconds_to_ticks(seconds, timeline.ppq, &timeline.tempo_map)
}

fn seconds_to_ticks(seconds: f64, ppq: u64, tempo_map: &[(u64, u32)]) -> u64 {
    if seconds <= 0.0 || ppq == 0 { return 0; }
    let mut remaining = seconds;
    let mut tick = 0u64;
    let mut micros = tempo_map.iter().find(|(t, _)| *t == 0).map(|(_, v)| *v).unwrap_or(500_000) as f64;
    let events: Vec<(u64, u32)> = tempo_map.iter().copied().filter(|(t, _)| *t > 0).collect();
    for (next_tick, next_micros) in events {
        let segment_seconds = (next_tick.saturating_sub(tick) as f64 * micros) / (ppq as f64 * 1_000_000.0);
        if remaining <= segment_seconds {
            return tick.saturating_add((remaining * ppq as f64 * 1_000_000.0 / micros).round() as u64);
        }
        remaining -= segment_seconds;
        tick = next_tick;
        micros = next_micros as f64;
    }
    tick.saturating_add((remaining * ppq as f64 * 1_000_000.0 / micros).round() as u64)
}

fn snapshot_at(timeline: &LyricTimeline, tick: u64, playing: bool, tempo_override: Option<f64>) -> LiveSnapshot {
    let channel_instruments = instrument_names_at(timeline, tick);
    // Keep the opening lyric visible from the instant a song is loaded or started,
    // even when its first MIDI lyric event is scheduled a little later than tick 0.
    let current_index = timeline.cues.iter().rposition(|cue| cue.tick <= tick)
        .or_else(|| if timeline.cues.is_empty() { None } else { Some(0) });
    let current_line = current_index.map(|i| timeline.cues[i].text.clone()).unwrap_or_default();
    let next_line = current_index.and_then(|i| timeline.cues.get(i + 1).map(|cue| cue.text.clone())).unwrap_or_default();
    let line_start_tick = current_index.map(|i| timeline.cues[i].tick).unwrap_or(0);
    let next_line_tick = current_index.and_then(|i| timeline.cues.get(i + 1).map(|cue| cue.tick))
        .unwrap_or(u64::MAX);

    let words_in_line: Vec<&LyricCue> = timeline.word_cues.iter()
        .filter(|cue| cue.tick >= line_start_tick && cue.tick < next_line_tick)
        .collect();
    let active_word_position = words_in_line.iter().rposition(|cue| cue.tick <= tick);
    let current_word = active_word_position.map(|i| words_in_line[i].text.clone()).unwrap_or_default();
    let current_word_index = active_word_position;

    let next_word_tick = timeline.word_cues.iter().find(|cue| cue.tick > tick).map(|cue| cue.tick);
    let next_line_tick_candidate = timeline.cues.iter().find(|cue| cue.tick > tick).map(|cue| cue.tick);
    let (next_tick, next_kind) = match (next_word_tick, next_line_tick_candidate) {
        (Some(word_tick), Some(line_tick)) if line_tick < word_tick => (Some(line_tick), Some("LINE".to_string())),
        (Some(word_tick), _) => (Some(word_tick), Some("WORD".to_string())),
        (None, Some(line_tick)) => (Some(line_tick), Some("LINE".to_string())),
        (None, None) => (None, None),
    };
    let next_highlight_seconds = next_tick.map(|next| timeline_tick_seconds(tick, next, timeline, tempo_override));
    // Derive the beat directly from FluidSynth's current MIDI tick, not a
    // wall-clock timer. A time-signature change starts a fresh measure.
    let (signature_tick, numerator, denominator) = timeline.time_signature_map.iter()
        .rev().find(|(at, _, _)| *at <= tick).copied().unwrap_or((0, 4, 4));
    let ticks_per_beat = if timeline.ppq > 0 {
        (timeline.ppq.saturating_mul(4) / denominator.max(1) as u64).max(1)
    } else { 1 };
    let beat_index = tick.saturating_sub(signature_tick) / ticks_per_beat;
    let current_beat = ((beat_index % numerator.max(1) as u64) + 1) as u8;
    let beat_start_tick = signature_tick.saturating_add(beat_index.saturating_mul(ticks_per_beat));
    let beat_end_tick = beat_start_tick.saturating_add(ticks_per_beat);
    let beat_elapsed_seconds = timeline_tick_seconds(beat_start_tick, tick, timeline, tempo_override).max(0.0);
    let beat_duration_seconds = timeline_tick_seconds(beat_start_tick, beat_end_tick, timeline, tempo_override).max(0.001);

    LiveSnapshot {
        song_title: timeline.song_title.clone(),
        lyrics_available: !timeline.cues.is_empty(),
        playing,
        current_tick: tick,
        total_ticks: timeline.total_ticks,
        current_seconds: timeline_tick_seconds(0, tick, timeline, tempo_override),
        total_seconds: timeline_tick_seconds(0, timeline.total_ticks, timeline, tempo_override),
        current_line,
        next_line,
        current_word,
        current_line_number: current_index.map(|i| i + 1).unwrap_or(0),
        total_lines: timeline.cues.len(),
        detected_tempo: timeline.detected_tempo,
        current_beat,
        beats_per_bar: numerator.max(1),
        beat_elapsed_seconds,
        beat_duration_seconds,
        current_word_index,
        next_highlight_seconds,
        next_highlight_kind: next_kind,
        channel_instruments,
    }
}

#[tauri::command]
fn get_master_volume(state: State<'_, AppState>) -> Result<u16, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    db.query_row("SELECT value FROM app_settings WHERE key='master_volume'", [], |row| row.get::<_, i64>(0))
        .map(|value| value.clamp(0, 300) as u16).map_err(|e| e.to_string())
}

#[tauri::command]
fn set_master_volume(percent: u16, persist_global: Option<bool>, state: State<'_, AppState>) -> Result<String, String> {
    let percent = percent.min(300);
    {
        let mut saved = state.master_volume.lock().map_err(|_| "Master volume lock poisoned".to_string())?;
        *saved = percent;
    }
    if persist_global.unwrap_or(true) {
        let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
        db.execute("INSERT INTO app_settings(key, value) VALUES('master_volume', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![percent as i64]).map_err(|e| e.to_string())?;
    }
    let gain_db = *state.output_gain_db.lock().map_err(|_| "Output gain lock poisoned".to_string())?;
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    if let Some(engine) = slot.as_mut() { engine.set_master_volume(percent, gain_db)?; }
    Ok(format!("Master volume set to {}%.", percent))
}

#[tauri::command]
fn get_output_gain_db(state: State<'_, AppState>) -> Result<f32, String> {
    state.output_gain_db.lock().map(|value| *value).map_err(|_| "Output gain lock poisoned".to_string())
}

#[tauri::command]
fn set_output_gain_db(db_value: f32, state: State<'_, AppState>) -> Result<String, String> {
    let value = db_value.clamp(-12.0, 12.0);
    *state.output_gain_db.lock().map_err(|_| "Output gain lock poisoned".to_string())? = value;
    state.db.lock().map_err(|_| "Database lock poisoned".to_string())?.execute(
        "INSERT INTO app_settings(key,value) VALUES('output_gain_db',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![value as f64]).map_err(|e| e.to_string())?;
    let master = *state.master_volume.lock().map_err(|_| "Master volume lock poisoned".to_string())?;
    if let Some(engine) = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?.as_mut() {
        engine.set_master_volume(master, value)?;
    }
    Ok(format!("Audio output gain set to {:+.1} dB.", value))
}

#[tauri::command]
fn get_output_delays(state: State<'_, AppState>) -> Result<OutputDelaySettings, String> {
    Ok(OutputDelaySettings {
        main_output_delay_ms: *state.main_output_delay_ms.lock().map_err(|_| "Main delay setting lock poisoned".to_string())?,
        monitor_output_delay_ms: *state.monitor_output_delay_ms.lock().map_err(|_| "Monitor delay setting lock poisoned".to_string())?,
    })
}

#[tauri::command]
fn set_output_delays(
    main_output_delay_ms: u32,
    monitor_output_delay_ms: u32,
    _persist_global: Option<bool>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let main_ms = main_output_delay_ms.min(1000);
    let monitor_ms = monitor_output_delay_ms.min(1000);
    *state.main_output_delay_ms.lock().map_err(|_| "Main delay setting lock poisoned".to_string())? = main_ms;
    *state.monitor_output_delay_ms.lock().map_err(|_| "Monitor delay setting lock poisoned".to_string())? = monitor_ms;
    // Output synchronization is always an app-wide preference. Ignore the legacy
    // persist_global flag so song loading can never leave a changed delay unsaved.
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    db.execute("INSERT INTO app_settings(key,value) VALUES('main_output_delay_ms',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![main_ms as i64]).map_err(|e| e.to_string())?;
    db.execute("INSERT INTO app_settings(key,value) VALUES('monitor_output_delay_ms',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![monitor_ms as i64]).map_err(|e| e.to_string())?;
    drop(db);
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    if let Some(engine) = slot.as_mut() { engine.set_output_delays(main_ms, monitor_ms)?; }
    Ok(format!("Output synchronization delays set: Main {} ms, Monitor {} ms.", main_ms, monitor_ms))
}

#[tauri::command]
fn play_output_sync_test(state: State<'_, AppState>) -> Result<String, String> {
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_mut().ok_or("Initialize the audio engine before running the output sync test.")?;
    engine.play_output_sync_test()?;
    Ok("Output synchronization test tone started on Main and Monitor.".into())
}

#[tauri::command]
fn set_audio_output_devices(
    main_device_id: Option<String>,
    monitor_device_id: Option<String>,
    automatic_output: Option<bool>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_mut().ok_or("Initialize the audio engine before changing output devices.")?;
    let main_delay = *state.main_output_delay_ms.lock().map_err(|_| "Main delay setting lock poisoned".to_string())?;
    let monitor_delay = *state.monitor_output_delay_ms.lock().map_err(|_| "Monitor delay setting lock poisoned".to_string())?;
    let message = engine.set_output_devices(main_device_id.as_deref(), monitor_device_id.as_deref(), automatic_output.unwrap_or(false))?;
    engine.set_output_delays(main_delay, monitor_delay)?;
    Ok(message)
}

#[tauri::command]
async fn reset_audio_engine(main_device_id: Option<String>, monitor_device_id: Option<String>, automatic_output: Option<bool>, fade_ms: Option<u64>, app: AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let (mut slot, canceled) = fade_playback(&state.engine, &state.playing, fade_ms)?;
        if canceled && state.playing.load(Ordering::Relaxed) {
            return Err("Audio engine reset canceled by a playback change.".into());
        }
        state.playing.store(false, Ordering::Release);
        update_play_duration(&state.db, &state.active_play, true);
        if let Some(engine) = slot.as_mut() {
            let _ = engine.stop();
            engine.cancel_monitor_metronome();
        }
        // Dropping the old engine stops both audio streams before its FluidSynth
        // synth/settings and callback context are released.
        *slot = None;

        let mut engine = FluidSynthEngine::new(main_device_id.as_deref(), monitor_device_id.as_deref(), automatic_output.unwrap_or(false))?;
        let master_volume = *state.master_volume.lock().map_err(|_| "Master volume lock poisoned".to_string())?;
        let output_gain_db = *state.output_gain_db.lock().map_err(|_| "Output gain lock poisoned".to_string())?;
        let main_delay = *state.main_output_delay_ms.lock().map_err(|_| "Main delay setting lock poisoned".to_string())?;
        let monitor_delay = *state.monitor_output_delay_ms.lock().map_err(|_| "Monitor delay setting lock poisoned".to_string())?;
        engine.set_master_volume(master_volume, output_gain_db)?;
        engine.set_output_delays(main_delay, monitor_delay)?;
        engine.set_midi_timing_trim(*state.midi_timing_trim_ms.lock().map_err(|error| error.to_string())?);

        let restored = restore_soundfont_library(&state, &mut engine)?;
        *state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())? = restored.clone();
        *slot = Some(engine);
        Ok(format!("FluidSynth engine reset successfully. Restored {} SoundFont(s).", restored.len()))
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
fn engine_initialize(main_device_id: Option<String>, monitor_device_id: Option<String>, automatic_output: Option<bool>, state: State<'_, AppState>) -> Result<String, String> {
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    if slot.is_some() { return Ok("Audio engine is already initialized.".into()); }
    let mut engine = FluidSynthEngine::new(main_device_id.as_deref(), monitor_device_id.as_deref(), automatic_output.unwrap_or(false))?;
    let master_volume = *state.master_volume.lock().map_err(|_| "Master volume lock poisoned".to_string())?;
    let output_gain_db = *state.output_gain_db.lock().map_err(|_| "Output gain lock poisoned".to_string())?;
    let main_delay = *state.main_output_delay_ms.lock().map_err(|_| "Main delay setting lock poisoned".to_string())?;
    let monitor_delay = *state.monitor_output_delay_ms.lock().map_err(|_| "Monitor delay setting lock poisoned".to_string())?;
    engine.set_master_volume(master_volume, output_gain_db)?;
    engine.set_output_delays(main_delay, monitor_delay)?;
    engine.set_midi_timing_trim(*state.midi_timing_trim_ms.lock().map_err(|error| error.to_string())?);
    let restored = restore_soundfont_library(&state, &mut engine)?;
    *state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())? = restored.clone();
    *slot = Some(engine);
    Ok(format!("FluidSynth audio engine initialized. Restored {} SoundFont(s).", restored.len()))
}

fn restore_soundfont_library(state: &AppState, engine: &mut FluidSynthEngine) -> Result<Vec<SoundFontEntry>, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let mut stmt = db.prepare("SELECT path, priority, enabled FROM soundfont_library ORDER BY priority, id")
        .map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, usize>(1)?, row.get::<_, bool>(2)?)))
        .map_err(|e| e.to_string())?;
    let mut restored = Vec::new();
    for row in rows {
        let (path, priority, enabled) = row.map_err(|e| e.to_string())?;
        let id = if enabled {
            match engine.load_soundfont(&path) {
                Ok(id) => Some(id),
                Err(error) => { eprintln!("Could not load SoundFont {path}: {error}"); continue; }
            }
        } else {
            None
        };
        restored.push(SoundFontEntry { id, path, priority });
    }
    let preferred = read_percussion_soundfont(&db)?;
    apply_percussion_soundfont(engine, &restored, preferred.as_deref());
    Ok(restored)
}

fn read_percussion_soundfont(db: &Connection) -> Result<Option<String>, String> {
    db.query_row("SELECT value FROM app_text_settings WHERE key='percussion_soundfont'", [], |row| row.get(0))
        .optional().map_err(|e| e.to_string())
}

fn apply_percussion_soundfont(engine: &mut FluidSynthEngine, library: &[SoundFontEntry], path: Option<&str>) {
    let id = path.and_then(|path| library.iter().find(|item| item.path == path)).and_then(|item| item.id);
    engine.set_percussion_soundfont_id(id);
}

#[tauri::command]
fn get_percussion_soundfont(state: State<'_, AppState>) -> Result<Option<String>, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    read_percussion_soundfont(&db)
}

#[tauri::command]
fn set_percussion_soundfont(path: Option<String>, state: State<'_, AppState>) -> Result<Option<[String; 2]>, String> {
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let library = state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())?;
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    if let Some(path) = path.as_deref() {
        if !library.iter().any(|item| item.path == path && item.id.is_some()) {
            return Err("Choose an enabled SoundFont from the library.".into());
        }
        db.execute(
            "INSERT INTO app_text_settings(key,value) VALUES('percussion_soundfont',?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![path],
        ).map_err(|e| e.to_string())?;
    } else {
        db.execute("DELETE FROM app_text_settings WHERE key='percussion_soundfont'", []).map_err(|e| e.to_string())?;
    }
    if let Some(engine) = slot.as_mut() {
        apply_percussion_soundfont(engine, &library, path.as_deref());
        return Ok(Some([9, 10].map(|channel| automatic_soundfont_status(engine, channel, &library, false))));
    }
    Ok(None)
}

#[tauri::command]
async fn load_soundfont(path: String, app: AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
        let engine = slot.as_mut().ok_or("Initialize the audio engine first")?;
        let mut loaded = state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())?;
        if loaded.iter().any(|item| item.path == path) { return Err("This SoundFont is already in the library.".into()); }
        let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
        let priority: usize = db.query_row("SELECT COALESCE(MAX(priority), 0) + 1 FROM soundfont_library", [], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        let preferred = read_percussion_soundfont(&db)?;
        let id = engine.load_soundfont(&path)?;
        if let Err(error) = db.execute("INSERT INTO soundfont_library(path, priority) VALUES(?1, ?2)", params![path, priority]) {
            let _ = engine.unload_soundfont(id, None);
            return Err(format!("Could not save the SoundFont library entry: {error}"));
        }
        loaded.push(SoundFontEntry { id: Some(id), path, priority });
        apply_percussion_soundfont(engine, &loaded, preferred.as_deref());
        Ok(format!("SoundFont loaded successfully (ID {}, priority {}).", id, priority))
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
fn set_soundfont_enabled(path: String, enabled: bool, state: State<'_, AppState>) -> Result<Vec<SoundFontEntry>, String> {
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_mut().ok_or("Initialize the audio engine first.")?;
    let mut library = state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())?;
    let index = library.iter().position(|item| item.path == path).ok_or("SoundFont is not in the library.")?;
    let previous_id = library[index].id;
    if previous_id.is_some() == enabled { return Ok(library.clone()); }

    let mut db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let preferred = read_percussion_soundfont(&db)?;
    let tx = db.transaction().map_err(|e| e.to_string())?;
    tx.execute("UPDATE soundfont_library SET enabled=?1 WHERE path=?2", params![enabled, path])
        .map_err(|e| e.to_string())?;
    let fallback = library.iter().enumerate()
        .find_map(|(i, item)| if i == index { None } else { item.id });
    library[index].id = if let Some(id) = previous_id {
        engine.unload_soundfont(id, fallback)?;
        None
    } else {
        Some(engine.load_soundfont(&path)?)
    };
    if let Err(error) = tx.commit() {
        if let Some(id) = library[index].id {
            engine.unload_soundfont(id, fallback)?;
            library[index].id = None;
        } else {
            library[index].id = Some(engine.load_soundfont(&path)?);
        }
        apply_percussion_soundfont(engine, &library, preferred.as_deref());
        engine.set_soundfont_priority_order(&library.iter().filter_map(|item| item.id).collect::<Vec<_>>())?;
        return Err(format!("Could not save SoundFont state: {error}"));
    }
    apply_percussion_soundfont(engine, &library, preferred.as_deref());
    engine.set_soundfont_priority_order(&library.iter().filter_map(|item| item.id).collect::<Vec<_>>())?;
    Ok(library.clone())
}


#[tauri::command]
async fn get_midi_durations(song_paths: Vec<String>) -> Result<HashMap<String, f64>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut durations = HashMap::new();
        for path in song_paths {
            let duration = parse_embedded_lyrics(&path)
                .map(|timeline| timeline_tick_seconds(0, timeline.total_ticks, &timeline, None))
                .unwrap_or(0.0);
            durations.insert(path, duration);
        }
        durations
    }).await.map_err(|e| format!("Could not calculate MIDI durations: {e}"))
}

#[tauri::command]
async fn load_midi(path: String, fade_ms: Option<u64>, reset_song: Option<bool>, state: State<'_, AppState>) -> Result<String, String> {
    // MIDI parsing and FluidSynth's native player_add can take noticeable time.
    // Run the complete load operation on a blocking worker so WebView rendering
    // and the React loading state remain responsive instead of turning gray.
    let engine = Arc::clone(&state.engine);
    let playing = Arc::clone(&state.playing);
    let tempo_override = Arc::clone(&state.tempo_override);
    let lyrics = Arc::clone(&state.lyrics);
    let live = Arc::clone(&state.live);
    let db = Arc::clone(&state.db);
    let active_play = Arc::clone(&state.active_play);
    let midi_output_level_enabled = Arc::clone(&state.midi_output_level_enabled);

    tauri::async_runtime::spawn_blocking(move || {
        // Preflight the file with the safe Rust MIDI parser before giving it to
        // the native FluidSynth MIDI player.
        let resolved_path = resolve_midi_path(&path)?;
        let midi_bytes = fs::read(&resolved_path).map_err(|e| format!("Could not read MIDI file: {}", e))?;
        let smf = Smf::parse(&midi_bytes).map_err(|e| format!("Invalid or unsupported MIDI file: {:?}", e))?;
        let detected_percussion = detect_percussion_channels(&smf);
        let velocities = smf.tracks.iter().flatten().filter_map(|event| match event.kind {
            TrackEventKind::Midi { message: MidiMessage::NoteOn { vel, .. }, .. } => Some(vel.as_int()),
            _ => None,
        });
        let midi_output_level = MidiOutputLevel::new(midi_output_level_enabled, velocities);
        let mut timeline = parse_embedded_lyrics(&path).unwrap_or_else(|_| {
            let title = Path::new(&path).file_stem().and_then(|s| s.to_str()).unwrap_or("Untitled MIDI").to_string();
            LyricTimeline { song_title: title, detected_tempo: detect_midi_tempo(&smf), time_signature_map: detect_midi_time_signatures(&smf), ..LyricTimeline::default() }
        });
        // Imported MIDI files have content-derived filenames. Use the title
        // saved in the library so the app and LAN displays show the song name.
        let library_title: Option<String> = db.lock().map_err(|_| "Database lock poisoned".to_string())?
            .query_row("SELECT title FROM library_song_catalog WHERE path=?1", [&path], |row| row.get(0))
            .optional().map_err(|e| e.to_string())?;
        if let Some(title) = library_title.filter(|title| !title.trim().is_empty()) {
            timeline.song_title = title;
        }
        timeline.bass_channels = detect_bass_channels(&smf);
        timeline.voice_melody_channel = detect_voice_melody_channel(&smf, &detected_percussion, &timeline.bass_channels);
        timeline.percussion_channels = detected_percussion;
        timeline.midi_mix = Arc::new(read_midi_mix(&smf));
        timeline.song_path = path;
        // Loading a different song is an explicit playback replacement. Mark
        // the old timeline stopped before waiting for FluidSynth to stop/join
        // its player, so the UI/auto-advance loop cannot continue treating the
        // previous song as active during the load.
        let (mut slot, canceled) = fade_playback(&engine, &playing, fade_ms)?;
        if canceled && playing.load(Ordering::Relaxed) {
            return Err("Song load canceled by a playback change.".into());
        }
        let reset_song = reset_song.unwrap_or(false);
        if reset_song && lyrics.read().map_err(|_| "Lyrics lock poisoned".to_string())?.song_path != timeline.song_path {
            return Err("The current song changed before it could be reset.".into());
        }
        playing.store(false, Ordering::Release);
        update_play_duration(&db, &active_play, true);
        if let Ok(mut snapshot) = live.write() { snapshot.playing = false; }
        let load_result = {
            let engine = slot.as_mut().ok_or("Initialize the audio engine first")?;
            engine.finish_stop_fade().and_then(|()| {
                engine.load_midi(&resolved_path, detected_percussion, midi_output_level)
            })
        };
        if let Err(error) = load_result {
            let empty = LyricTimeline::default();
            *lyrics.write().map_err(|_| "Lyrics lock poisoned".to_string())? = empty.clone();
            *live.write().map_err(|_| "Live state lock poisoned".to_string())? =
                snapshot_at(&empty, 0, false, None);
            return Err(error);
        }

        let reset_result = if reset_song {
            clear_song_settings(&db, &timeline.song_path)
        } else {
            Ok(())
        };
        *tempo_override.lock().map_err(|_| "Tempo state lock poisoned".to_string())? = None;
        let count = timeline.cues.len();
        let title = timeline.song_title.clone();
        let total_ticks = timeline.total_ticks;
        *lyrics.write().map_err(|_| "Lyrics lock poisoned".to_string())? = timeline.clone();
        *live.write().map_err(|_| "Live state lock poisoned".to_string())? =
            snapshot_at(&timeline, 0, false, None);

        reset_result?;
        if count == 0 {
            Ok(format!("MIDI loaded: {}. No embedded MIDI lyrics were found (or timing is unsupported).", title))
        } else {
            Ok(format!("MIDI loaded: {}. Found {} synchronized lyric lines across {} ticks.", title, count, total_ticks))
        }
    }).await.map_err(|e| format!("MIDI loading worker failed: {}", e))?
}

#[tauri::command]
fn get_peak_meters(state: State<'_, AppState>) -> Result<Vec<f32>, String> {
    let slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_ref().ok_or("Initialize the audio engine first")?;
    Ok(engine.peak_meters_db())
}

#[tauri::command]
fn get_mixer_indicators(
    channel: Option<u8>,
    all_channels: Option<bool>,
    state: State<'_, AppState>,
) -> Result<([f32; 16], [bool; 16], [bool; 16], [f32; 16], Option<[u8; 2]>, Option<[[u8; 2]; 16]>), String> {
    let slot = state.engine.lock().map_err(|err| err.to_string())?;
    let engine = slot.as_ref().ok_or("Initialize the audio engine first")?;
    let (routed, active) = engine.midi_output_indicators();
    let (main, monitor) = engine.output_peak_meters_db();
    let channel = channel.filter(|&channel| channel < 16);
    let read_all = all_channels.unwrap_or(false);
    let (mix, bank) = if read_all || channel.is_some() {
        let timeline = state.lyrics.read().map_err(|err| err.to_string())?;
        let tick = engine.current_tick();
        let mix = channel.map(|channel| timeline.midi_mix.midi_values(channel as usize, tick));
        let bank = read_all.then(|| std::array::from_fn(|channel| timeline.midi_mix.midi_values(channel, tick)));
        (mix, bank)
    } else { (None, None) };
    Ok((main, routed, active, monitor, mix, bank))
}

#[tauri::command]
fn play_midi(app: AppHandle, state: State<'_, AppState>) -> Result<String, String> {
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_mut().ok_or("Initialize the audio engine first")?;
    {
        let channels = state.active_mixer.read().map_err(|err| err.to_string())?;
        apply_current_mixer(engine, &channels, &state)?;
    }
    engine.play()?;
    if !state.playing.swap(true, Ordering::Relaxed) {
        let started = Instant::now();
        let timeline = state.lyrics.read().map_err(|err| err.to_string())?;
        let mut active = state.active_play.lock().map_err(|err| err.to_string())?;
        let record = (|| -> Result<i64, rusqlite::Error> {
            let mut db = state.db.lock().unwrap_or_else(|err| err.into_inner());
            let transaction = db.transaction()?;
            transaction.execute(
                "INSERT INTO played_songs(path, title, number)
                 SELECT ?1, COALESCE(i.title, ?2), i.number
                 FROM (SELECT 1) LEFT JOIN library_song_catalog i ON i.path=?1",
                params![timeline.song_path, timeline.song_title],
            )?;
            let id = transaction.last_insert_rowid();
            transaction.execute(
                "DELETE FROM played_songs WHERE id IN (SELECT id FROM played_songs ORDER BY id DESC LIMIT -1 OFFSET 100)",
                [],
            )?;
            transaction.commit()?;
            Ok(id)
        })();
        match record {
            Ok(id) => {
                *active = Some(ActivePlay { id, started, saved_seconds: 0 });
                let _ = app.emit("recent-songs-changed", ());
            }
            Err(error) => eprintln!("Could not record played song: {error}"),
        }
    }
    Ok("Playback started.".into())
}

#[tauri::command]
fn set_output_bus_volumes(main_percent: u16, monitor_percent: u16, state: State<'_, AppState>) -> Result<(), String> {
    let main = main_percent.min(100);
    let monitor = monitor_percent.min(100);
    let engine = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    if let Some(engine) = engine.as_ref() { engine.set_output_bus_volumes(main, monitor); }
    Ok(())
}

#[tauri::command]
fn set_monitor_mode_enabled(enabled: bool, state: State<'_, AppState>) -> Result<(), String> {
    let slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_ref().ok_or("Initialize the audio engine first")?;
    engine.set_monitor_mode_enabled(enabled);
    Ok(())
}

#[tauri::command]
fn set_monitor_metronome(enabled: bool, volume: f32, state: State<'_, AppState>) -> Result<(), String> {
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_mut().ok_or("Initialize the audio engine first")?;
    engine.set_monitor_metronome(enabled, volume);
    Ok(())
}

#[tauri::command]
fn schedule_monitor_metronome(delay_micros: u32, interval_micros: u32, beat_number: u8, beats_per_bar: u8, state: State<'_, AppState>) -> Result<(), String> {
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_mut().ok_or("Initialize the audio engine first")?;
    engine.schedule_monitor_metronome(delay_micros, interval_micros, beat_number, beats_per_bar);
    Ok(())
}

#[tauri::command]
fn cancel_monitor_metronome(state: State<'_, AppState>) -> Result<(), String> {
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_mut().ok_or("Initialize the audio engine first")?;
    engine.cancel_monitor_metronome();
    Ok(())
}

#[tauri::command]
fn panic_midi(state: State<'_, AppState>) -> Result<String, String> {
    let (loaded, current_tick) = {
        let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
        let engine = slot.as_mut().ok_or("Initialize the audio engine first")?;
        engine.panic_midi()?;
        (engine.midi_loaded(), engine.current_tick())
    };
    let is_playing = state.playing.load(Ordering::Relaxed);
    let timeline = state.lyrics.read().map_err(|_| "Lyrics lock poisoned".to_string())?.clone();
    let tempo = *state.tempo_override.lock().map_err(|_| "Tempo state lock poisoned".to_string())?;
    *state.live.write().map_err(|_| "Live state lock poisoned".to_string())? =
        snapshot_at(&timeline, current_tick, is_playing, tempo);
    if loaded {
        Ok("MIDI PANIC: all sounding notes and sustain released. Playback timeline continues; subsequent MIDI notes will play normally.".into())
    } else {
        Ok("MIDI PANIC: all notes and sustain released on all 16 channels. No MIDI was loaded.".into())
    }
}

// Hold the engine lock on return so the caller can replace or stop the player
// without another transport command starting playback between those operations.
fn fade_playback<'a>(
    engine: &'a Mutex<Option<FluidSynthEngine>>,
    playing: &AtomicBool,
    fade_ms: Option<u64>,
) -> Result<(MutexGuard<'a, Option<FluidSynthEngine>>, bool), String> {
    let mut slot = engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    if playing.load(Ordering::Relaxed) {
        let requested = Duration::from_millis(fade_ms.unwrap_or(0).min(4000));
        if let Some((started, fade)) = slot.as_mut().and_then(|engine| engine.stop_fade(requested)) {
            loop {
                drop(slot);
                thread::sleep(Duration::from_millis(10).min(fade.saturating_sub(started.elapsed())));
                slot = engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
                let elapsed = started.elapsed();
                let level = 1.0 - (elapsed.as_secs_f32() / fade.as_secs_f32()).min(1.0);
                if !slot.as_mut().is_some_and(|engine| engine.update_stop_fade(started, level)) {
                    return Ok((slot, true));
                }
                if elapsed >= fade || !playing.load(Ordering::Relaxed) {
                    break;
                }
            }
        }
    }
    Ok((slot, false))
}

#[tauri::command]
async fn stop_midi(fade_ms: Option<u64>, app: AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let (mut slot, canceled) = fade_playback(&state.engine, &state.playing, fade_ms)?;
        if canceled {
            return Ok(if state.playing.load(Ordering::Relaxed) {
                "Stop fade canceled by a playback change."
            } else {
                "Playback stopped."
            }.into());
        }
        let engine = slot.as_mut().ok_or("Initialize the audio engine first")?;
        engine.stop()?;
        engine.cancel_monitor_metronome();
        state.playing.store(false, Ordering::Relaxed);
        update_play_duration(&state.db, &state.active_play, true);
        Ok("Playback stopped.".into())
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
fn list_soundfonts(state: State<'_, AppState>) -> Result<Vec<SoundFontEntry>, String> {
    state.soundfonts.lock().map(|items| items.clone()).map_err(|_| "SoundFont list lock poisoned".into())
}

#[tauri::command]
fn list_common_soundfont_programs(state: State<'_, AppState>) -> Result<Vec<SoundFontProgramChoice>, String> {
    let slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_ref().ok_or("Initialize the audio engine first")?;
    Ok(engine.list_common_soundfont_programs()?.into_iter()
        .map(|(program, name)| SoundFontProgramChoice { program, name }).collect())
}

#[tauri::command]
fn set_midi_tempo(bpm: f64, state: State<'_, AppState>) -> Result<String, String> {
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    slot.as_mut().ok_or("Initialize the audio engine first")?.set_tempo(bpm)?;
    drop(slot);
    *state.tempo_override.lock().map_err(|_| "Tempo state lock poisoned".to_string())? = Some(bpm.clamp(30.0, 300.0));
    Ok(format!("Playback tempo set to {:.1} BPM.", bpm.clamp(30.0, 300.0)))
}

#[tauri::command]
fn seek_midi(seconds: f64, state: State<'_, AppState>) -> Result<String, String> {
    let timeline = state.lyrics.read().map_err(|_| "Lyrics lock poisoned".to_string())?.clone();
    let tempo_override = *state.tempo_override.lock().map_err(|_| "Tempo state lock poisoned".to_string())?;
    let duration = timeline_tick_seconds(0, timeline.total_ticks, &timeline, tempo_override);
    let seconds = seconds.max(0.0).min(duration);
    let tick = timeline_seconds_ticks(seconds, &timeline, tempo_override).min(timeline.total_ticks);
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    slot.as_mut().ok_or("Initialize the audio engine first")?.seek(tick)?;
    Ok(format!("Moved playback position to {}:{:02}.", (seconds / 60.0).floor() as u64, seconds.floor() as u64 % 60))
}

#[tauri::command]
fn set_midi_transpose(semitones: i8, state: State<'_, AppState>) -> Result<String, String> {
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let applied = semitones.clamp(-12, 12);
    slot.as_mut().ok_or("Initialize the audio engine first")?.set_transpose(applied)?;
    *state.current_transpose.lock().map_err(|_| "Transpose state lock poisoned".to_string())? = applied;
    Ok(format!("Transpose set to {:+} semitones (drum channel excluded).", applied))
}



fn is_zip_midi_path(path: &str) -> bool {
    path.starts_with("zip://") && path.contains("!/")
}

fn make_zip_song_path(archive_path: &str, entry_name: &str) -> String {
    format!("zip://{}!/{}", archive_path, entry_name)
}

// Resolve an indexed ZIP entry to a cached local file only when a song is used.
// The cache filename is hashed from archive identity + entry name, avoiding
// path traversal and preserving nested ZIP folder names.
fn resolve_midi_path(path: &str) -> Result<String, String> {
    if !is_zip_midi_path(path) {
        return Ok(path.to_string());
    }
    let encoded = path.strip_prefix("zip://").ok_or("Invalid ZIP MIDI path.")?;
    let (archive_path, entry_name) = encoded.split_once("!/").ok_or("Invalid ZIP MIDI entry path.")?;
    let archive_file = std::fs::File::open(archive_path)
        .map_err(|e| format!("Could not open MIDI archive: {}", e))?;
    let metadata = archive_file.metadata().map_err(|e| e.to_string())?;
    let modified = metadata.modified().ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0);

    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    archive_path.hash(&mut hasher);
    entry_name.hash(&mut hasher);
    metadata.len().hash(&mut hasher);
    modified.hash(&mut hasher);
    let cache_key = hasher.finish();

    let extension = entry_name.rsplit('.').next()
        .map(|ext| ext.to_ascii_lowercase())
        .filter(|ext| ext == "mid" || ext == "midi")
        .unwrap_or_else(|| "mid".to_string());
    #[cfg(target_os = "android")]
    let cache_dir = ANDROID_MIDI_CACHE_DIR.get().ok_or("Android MIDI cache is not initialized.")?;
    #[cfg(not(target_os = "android"))]
    let cache_dir = std::env::temp_dir().join("GNSynth").join("MIDI Cache");
    std::fs::create_dir_all(cache_dir.as_path())
        .map_err(|e| format!("Could not create temporary MIDI cache: {}", e))?;
    let cached = cache_dir.join(format!("{:016x}.{}", cache_key, extension));
    if cached.is_file() {
        return Ok(cached.to_string_lossy().to_string());
    }

    let mut archive = ZipArchive::new(archive_file)
        .map_err(|e| format!("Invalid MIDI ZIP archive: {}", e))?;
    let mut entry = archive.by_name(entry_name)
        .map_err(|e| format!("Could not find MIDI entry in ZIP: {}", e))?;
    let pending = cached.with_extension(format!("{:016x}.part", rand::random::<u64>()));
    let mut output = fs::OpenOptions::new().write(true).create_new(true).open(&pending)
        .map_err(|e| format!("Could not create cached MIDI file: {}", e))?;
    let result = std::io::copy(&mut entry, &mut output)
        .and_then(|_| output.flush());
    drop(output);
    if let Err(error) = result {
        let _ = fs::remove_file(&pending);
        return Err(format!("Could not extract selected MIDI: {}", error));
    }
    if let Err(error) = fs::rename(&pending, &cached) {
        let _ = fs::remove_file(&pending);
        if !cached.is_file() {
            return Err(format!("Could not finish cached MIDI: {}", error));
        }
    }
    Ok(cached.to_string_lossy().to_string())
}

#[tauri::command]
async fn scan_midi_zip(archive_path: String, state: State<'_, AppState>) -> Result<Vec<SongEntry>, String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || index_midi_zip(&archive_path, &db, false, false))
        .await.map_err(|error| format!("MIDI indexing worker failed: {error}"))?
}

#[tauri::command]
fn is_backend_ready(app: AppHandle) -> bool {
    app.try_state::<AppState>().is_some()
}

#[tauri::command]
async fn index_starter_library(archive_path: String, restore: Option<bool>, state: State<'_, AppState>) -> Result<(), String> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let indexed = {
            let db = db.lock().map_err(|_| "Database lock poisoned".to_string())?;
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM app_text_settings s
                 WHERE s.key='starter_library_directory' AND s.value=?1
                 AND EXISTS(SELECT 1 FROM indexed_songs WHERE directory=s.value))",
                [&archive_path],
                |row| row.get::<_, bool>(0),
            ).map_err(|e| e.to_string())?
        };
        let restore = restore.unwrap_or(false);
        if restore || !indexed {
            index_midi_zip(&archive_path, &db, true, restore)?;
        }
        Ok(())
    }).await.map_err(|e| format!("MIDI indexing worker failed: {}", e))?
}

fn index_midi_zip(archive_path: &str, db: &Mutex<Connection>, bundled: bool, restore: bool) -> Result<Vec<SongEntry>, String> {
    let file = std::fs::File::open(archive_path)
        .map_err(|e| format!("Could not open MIDI ZIP: {}", e))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| format!("This is not a valid or supported ZIP archive: {}", e))?;
    let mut songs = Vec::new();

    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|e| format!("Could not read ZIP directory entry {}: {}", index, e))?;
        if entry.is_dir() { continue; }
        let entry_name = entry.name().to_string();
        // Be tolerant of ZIPs created by older Windows tools that store\n        // backslashes instead of standard forward-slash separators.
        let normalized_name = entry_name.replace('\\', "/");
        let leaf = normalized_name.rsplit('/').next().unwrap_or(&normalized_name).trim_end();
        let lower = leaf.to_ascii_lowercase();
        if !(lower.ends_with(".mid") || lower.ends_with(".midi")) { continue; }
        let title = leaf.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(leaf).to_string();
        let number = title.split_once(" - ")
            .map(|(n, _)| n.to_string())
            .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        songs.push(SongEntry {
            title,
            path: make_zip_song_path(archive_path, &entry_name),
            number,
        });
    }

    songs.sort_by(|a, b| match (&a.number, &b.number) {
        (Some(x), Some(y)) => x.cmp(y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
    });

    if songs.is_empty() {
        return Err(format!("ZIP archive opened successfully ({} entries), but no .mid or .midi files were found. If the MIDI files are inside another ZIP, extract that inner archive first.", archive.len()));
    }

    let db = db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM indexed_songs WHERE directory=?1", params![archive_path]).map_err(|e| e.to_string())?;
    {
        let mut insert_song = tx.prepare(
            "INSERT OR REPLACE INTO indexed_songs(directory,path,title,number) VALUES(?1,?2,?3,?4)",
        ).map_err(|e| e.to_string())?;
        for song in &songs {
            insert_song.execute(params![archive_path, song.path, song.title, song.number])
                .map_err(|e| e.to_string())?;
        }
    }
    tx.execute(
        "INSERT INTO app_text_settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![if bundled { "starter_library_directory" } else { "last_library_directory" }, archive_path]
    ).map_err(|e| e.to_string())?;
    if restore {
        tx.execute(
            "UPDATE library_song_edits SET hidden=0 WHERE hidden=1
             AND path IN (SELECT path FROM indexed_songs WHERE directory=?1)",
            [archive_path],
        ).map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(songs)
}

#[tauri::command]
async fn scan_midi_library(directory: String, state: State<'_, AppState>) -> Result<Vec<SongEntry>, String> {
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || index_midi_folder(&directory, &db, false))
        .await.map_err(|error| format!("MIDI indexing worker failed: {error}"))?
}

#[tauri::command]
async fn scan_shared_midi_library(directory: Option<String>, state: State<'_, AppState>) -> Result<(), String> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(directory) = directory {
            index_midi_folder(&directory, &db, true)?;
        } else {
            let db = db.lock().map_err(|_| "Database lock poisoned".to_string())?;
            let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM indexed_songs WHERE directory=(SELECT value FROM app_text_settings WHERE key='shared_midi_directory')", [])
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM app_text_settings WHERE key='shared_midi_directory'", [])
                .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
        }
        Ok(())
    }).await.map_err(|e| format!("MIDI indexing worker failed: {e}"))?
}

fn index_midi_folder(directory: &str, db: &Mutex<Connection>, shared: bool) -> Result<Vec<SongEntry>, String> {
    let root = Path::new(&directory);
    if !root.is_dir() { return Err(format!("MIDI folder does not exist: {}", directory)); }
    let mut songs = Vec::new();
    let entries = fs::read_dir(root).map_err(|e| format!("Could not read MIDI folder: {}", e))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if !path.is_file() { continue; }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !ext.eq_ignore_ascii_case("mid") && !ext.eq_ignore_ascii_case("midi") { continue; }
        let file_name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Untitled").to_string();
        let number = file_name.split_once(" - ").map(|(n, _)| n.to_string()).filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        songs.push(SongEntry { title: file_name, path: path.to_string_lossy().to_string(), number });
    }
    songs.sort_by(|a, b| match (&a.number, &b.number) {
        (Some(x), Some(y)) => x.cmp(y), (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater, (None, None) => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
    });
    let db = db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM indexed_songs WHERE directory=?1", params![directory]).map_err(|e| e.to_string())?;
    for song in &songs {
        tx.execute("INSERT OR REPLACE INTO indexed_songs(directory,path,title,number) VALUES(?1,?2,?3,?4)",
            params![directory, song.path, song.title, song.number]).map_err(|e| e.to_string())?;
    }
    let setting = if shared { "shared_midi_directory" } else { "last_library_directory" };
    tx.execute("INSERT INTO app_text_settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![setting, directory]).map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(songs)
}

#[tauri::command]
fn get_indexed_library(state: State<'_, AppState>) -> Result<IndexedLibrary, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let directory: String = db.query_row("SELECT value FROM app_text_settings WHERE key='last_library_directory'", [], |row| row.get(0)).optional().map_err(|e| e.to_string())?.unwrap_or_default();
    let mut stmt = db.prepare("SELECT path,title,number FROM library_song_catalog WHERE hidden=0 AND (directory=?1 OR directory IN (SELECT value FROM app_text_settings WHERE key IN ('starter_library_directory','shared_midi_directory','imported_midi_directory'))) ORDER BY CASE WHEN number IS NULL THEN 1 ELSE 0 END, number, title COLLATE NOCASE").map_err(|e| e.to_string())?;
    let rows = stmt.query_map(params![directory], |row| Ok(SongEntry { path: row.get(0)?, title: row.get(1)?, number: row.get(2)? })).map_err(|e| e.to_string())?;
    let mut songs = Vec::new(); for row in rows { songs.push(row.map_err(|e| e.to_string())?); }
    let mut removed = db.prepare("SELECT path,title,number FROM library_song_catalog WHERE hidden=1").map_err(|e| e.to_string())?;
    let removed_songs = removed.query_map([], |row| Ok(SongEntry { path: row.get(0)?, title: row.get(1)?, number: row.get(2)? }))
        .map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    Ok(IndexedLibrary { directory, songs, removed_songs })
}

const LIBRARY_SONG_EDITS_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS library_song_edits (
        path TEXT PRIMARY KEY, title TEXT, hidden INTEGER NOT NULL DEFAULT 0
    );
    CREATE VIEW IF NOT EXISTS library_song_catalog AS
        SELECT s.directory, s.path, COALESCE(e.title, s.title) AS title, s.number,
            COALESCE(e.hidden, 0) AS hidden
        FROM indexed_songs s LEFT JOIN library_song_edits e ON e.path=s.path;
";

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum LibrarySongAction {
    Clone,
    Rename { title: String },
    Delete,
}

#[tauri::command]
async fn manage_library_song(path: String, action: LibrarySongAction, app: AppHandle, state: State<'_, AppState>) -> Result<String, String> {
    let directory = app.path().app_data_dir().map_err(|e| e.to_string())?.join("imported-midi");
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let mut db = db.lock().map_err(|e| e.to_string())?;
        edit_library_song(&mut db, &path, action, &directory)
    }).await.map_err(|e| format!("Library worker failed: {e}"))?
}

fn edit_library_song(db: &mut Connection, path: &str, action: LibrarySongAction, directory: &Path) -> Result<String, String> {
    let title: String = db.query_row(
        "SELECT title FROM library_song_catalog WHERE path=?1 AND hidden=0",
        [path], |row| row.get(0),
    ).optional().map_err(|e| e.to_string())?.ok_or("The song is no longer in the library.")?;

    match action {
        LibrarySongAction::Rename { title } => {
            let title = title.trim();
            if title.is_empty() || title.chars().count() > 200 || title.chars().any(char::is_control) {
                return Err("Enter a song title between 1 and 200 characters.".into());
            }
            db.execute(
                "INSERT INTO library_song_edits(path,title) VALUES(?1,?2)
                 ON CONFLICT(path) DO UPDATE SET title=excluded.title",
                params![path, title],
            ).map_err(|e| e.to_string())?;
            Ok(format!("Renamed to {title}."))
        }
        LibrarySongAction::Delete => {
            db.execute(
                "INSERT INTO library_song_edits(path,hidden) VALUES(?1,1)
                 ON CONFLICT(path) DO UPDATE SET hidden=1",
                [path],
            ).map_err(|e| e.to_string())?;
            Ok(format!("Removed {title} from the library."))
        }
        LibrarySongAction::Clone => {
            let source = resolve_midi_path(path)?;
            fs::create_dir_all(directory).map_err(|e| e.to_string())?;
            let destination = directory.join(format!("clone-{:032x}.mid", rand::random::<u128>()));
            let tx = db.transaction().map_err(|e| e.to_string())?;
            let new_title = format!("{title} (copy)");
            tx.execute(
                "INSERT INTO indexed_songs(directory,path,title) VALUES(?1,?2,?3)",
                params![directory.to_string_lossy(), destination.to_string_lossy(), new_title],
            ).map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO app_text_settings(key,value) VALUES('imported_midi_directory',?1)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [directory.to_string_lossy()],
            ).map_err(|e| e.to_string())?;
            if let Err(error) = fs::copy(source, &destination).map_err(|e| e.to_string())
                .and_then(|_| tx.commit().map_err(|e| e.to_string())) {
                let _ = fs::remove_file(&destination);
                return Err(error);
            }
            Ok(format!("Created {new_title}."))
        }
    }
}

#[test]
fn library_edits_survive_rescans_and_starter_recovery_restores_only_starter_songs() {
    let root = std::env::temp_dir().join(format!("gnsynth-library-edits-{:016x}", rand::random::<u64>()));
    fs::create_dir(&root).unwrap();
    let midi = b"MThd\0\0\0\x06\0\0\0\x01\0\x60MTrk\0\0\0\x04\0\xff\x2f\0";
    let source = root.join("original.mid");
    fs::write(&source, midi).unwrap();
    let archive_path = root.join("starter.zip");
    let mut archive = ZipWriter::new(fs::File::create(&archive_path).unwrap());
    archive.start_file("01 - Starter.mid", SimpleFileOptions::default()).unwrap();
    archive.write_all(midi).unwrap();
    archive.finish().unwrap();
    let archive_path = archive_path.to_str().unwrap();
    let starter_path = make_zip_song_path(archive_path, "01 - Starter.mid");
    let database = Mutex::new(Connection::open_in_memory().unwrap());
    {
        let db = database.lock().unwrap();
        db.execute_batch(
            "CREATE TABLE indexed_songs (directory TEXT NOT NULL, path TEXT PRIMARY KEY, title TEXT NOT NULL, number TEXT);
             CREATE TABLE app_text_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);"
        ).unwrap();
        db.execute_batch(LIBRARY_SONG_EDITS_SCHEMA).unwrap();
    }
    let folder = root.to_str().unwrap();
    index_midi_folder(folder, &database, false).unwrap();
    index_midi_zip(archive_path, &database, true, false).unwrap();
    let copies = root.join("imported");
    let source_path = source.to_str().unwrap();
    {
        let mut db = database.lock().unwrap();
        edit_library_song(&mut db, source_path, LibrarySongAction::Rename { title: "New title".into() }, &copies).unwrap();
        edit_library_song(&mut db, source_path, LibrarySongAction::Clone, &copies).unwrap();
        let cloned_path: String = db.query_row(
            "SELECT path FROM library_song_catalog WHERE title='New title (copy)'", [], |row| row.get(0),
        ).unwrap();
        assert_ne!(cloned_path, source_path);
        assert_eq!(fs::read(cloned_path).unwrap(), midi);
        edit_library_song(&mut db, source_path, LibrarySongAction::Delete, &copies).unwrap();
        edit_library_song(&mut db, &starter_path, LibrarySongAction::Delete, &copies).unwrap();
    }
    index_midi_folder(folder, &database, false).unwrap();
    index_midi_zip(archive_path, &database, true, false).unwrap();
    let read_song = |path: &str| -> (String, bool) {
        database.lock().unwrap().query_row(
            "SELECT title,hidden FROM library_song_catalog WHERE path=?1", [path],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap()
    };
    assert_eq!(read_song(source_path), ("New title".into(), true));
    assert_eq!(read_song(&starter_path), ("01 - Starter".into(), true));
    index_midi_zip(archive_path, &database, true, true).unwrap();
    assert_eq!(read_song(&starter_path), ("01 - Starter".into(), false));
    assert_eq!(read_song(source_path), ("New title".into(), true));
    assert!(source.is_file());
    fs::remove_dir_all(root).unwrap();
}

#[derive(Default, Serialize)]
struct PlaylistMidiImport {
    added: usize,
    duplicates: usize,
    skipped: usize,
}

#[tauri::command]
async fn import_playlist_midi(
    playlist_id: i64,
    paths: Vec<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<PlaylistMidiImport, String> {
    let directory = app.path().app_data_dir().map_err(|e| e.to_string())?.join("imported-midi");
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        import_playlist_midi_files(playlist_id, paths, &directory, &db)
    }).await.map_err(|e| format!("MIDI import worker failed: {e}"))?
}

fn import_playlist_midi_files(
    playlist_id: i64,
    paths: Vec<String>,
    directory: &Path,
    db: &Mutex<Connection>,
) -> Result<PlaylistMidiImport, String> {
    let mut result = PlaylistMidiImport::default();
    let mut db = db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let exists = tx.query_row("SELECT EXISTS(SELECT 1 FROM playlists WHERE id=?1)", [playlist_id], |row| row.get::<_, bool>(0))
        .map_err(|e| e.to_string())?;
    if !exists {
        return Err("Playlist was not found.".into());
    }
    let mut created_files = Vec::new();
    let import = (|| -> Result<(), String> {
        for path in &paths {
            let path = Path::new(path);
            let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or_default();
            if !extension.eq_ignore_ascii_case("mid") && !extension.eq_ignore_ascii_case("midi") {
                result.skipped += 1;
                continue;
            }
            let Ok(bytes) = fs::read(path) else {
                result.skipped += 1;
                continue;
            };
            if !matches!(Smf::parse(&bytes), Ok(midi) if !midi.tracks.is_empty()) {
                result.skipped += 1;
                continue;
            }
            let destination = directory.join(format!("{:x}.mid", Sha256::digest(&bytes)));
            if !destination.is_file() {
                fs::create_dir_all(directory).map_err(|e| e.to_string())?;
                let pending = destination.with_extension("part");
                created_files.push(pending.clone());
                fs::write(&pending, bytes).map_err(|e| e.to_string())?;
                fs::rename(&pending, &destination).map_err(|e| e.to_string())?;
                created_files.pop();
                created_files.push(destination.clone());
            }

            let title = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or("Untitled");
            let number = title.split_once(" - ").map(|(number, _)| number)
                .filter(|number| !number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit()));
            let song_path = destination.to_string_lossy();
            tx.execute(
                "INSERT INTO indexed_songs(directory,path,title,number) VALUES(?1,?2,?3,?4) ON CONFLICT(path) DO NOTHING",
                params![directory.to_string_lossy(), song_path, title, number],
            ).map_err(|e| e.to_string())?;
            tx.execute("UPDATE library_song_edits SET hidden=0 WHERE path=?1 AND hidden=1", [&song_path])
                .map_err(|e| e.to_string())?;
            let added = tx.execute(
                "INSERT OR IGNORE INTO playlist_songs(playlist_id, song_path) VALUES(?1,?2)",
                params![playlist_id, song_path],
            ).map_err(|e| e.to_string())?;
            result.added += added;
            result.duplicates += 1 - added;
        }
        if result.added + result.duplicates > 0 {
            tx.execute(
                "INSERT INTO app_text_settings(key,value) VALUES('imported_midi_directory',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![directory.to_string_lossy()],
            ).map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())
    })();
    if let Err(error) = import {
        for path in created_files {
            let _ = fs::remove_file(path);
        }
        return Err(error);
    }
    Ok(result)
}

#[test]
fn playlist_midi_import_keeps_valid_files_and_reuses_library_copies() {
    let root = std::env::temp_dir().join(format!("gnsynth-midi-import-{}", OsRng.next_u64()));
    fs::create_dir(&root).unwrap();
    let source = root.join("12 - Example.MIDI");
    let invalid = root.join("broken.mid");
    let midi = b"MThd\0\0\0\x06\0\0\0\x01\0\x60MTrk\0\0\0\x04\0\xff\x2f\0";
    fs::write(&source, midi).unwrap();
    fs::write(&invalid, b"not a MIDI file").unwrap();
    let directory = root.join("library");
    let db = Mutex::new(Connection::open_in_memory().unwrap());
    db.lock().unwrap().execute_batch(
        "CREATE TABLE playlists (id INTEGER PRIMARY KEY);
         CREATE TABLE playlist_songs (playlist_id INTEGER, song_path TEXT, UNIQUE(playlist_id, song_path));
         CREATE TABLE indexed_songs (directory TEXT, path TEXT PRIMARY KEY, title TEXT, number TEXT);
         CREATE TABLE app_text_settings (key TEXT PRIMARY KEY, value TEXT);
         INSERT INTO playlists VALUES (1), (2);"
    ).unwrap();
    db.lock().unwrap().execute_batch(LIBRARY_SONG_EDITS_SCHEMA).unwrap();
    let selected = || source.to_string_lossy().into_owned();
    let result = import_playlist_midi_files(1, vec![selected(), invalid.to_string_lossy().into_owned()], &directory, &db).unwrap();
    assert_eq!((result.added, result.duplicates, result.skipped), (1, 0, 1));
    let retry = import_playlist_midi_files(1, vec![selected()], &directory, &db).unwrap();
    assert_eq!((retry.added, retry.duplicates), (0, 1));
    assert_eq!(import_playlist_midi_files(2, vec![selected()], &directory, &db).unwrap().added, 1);
    let db = db.into_inner().unwrap();
    let (path, title, number): (String, String, String) = db.query_row(
        "SELECT path,title,number FROM indexed_songs WHERE directory=(SELECT value FROM app_text_settings WHERE key='imported_midi_directory')",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).unwrap();
    assert_eq!((title.as_str(), number.as_str()), ("12 - Example", "12"));
    fs::remove_file(source).unwrap();
    assert_eq!(fs::read(path).unwrap(), midi);
    assert_eq!(fs::read_dir(directory).unwrap().count(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[tauri::command]
fn create_playlist(name: String, state: State<'_, AppState>) -> Result<i64, String> {
    let name = name.trim();
    if name.is_empty() { return Err("Playlist name cannot be empty.".into()); }
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    db.execute("INSERT INTO playlists(name) VALUES(?1) ON CONFLICT(name) DO NOTHING", params![name]).map_err(|e| e.to_string())?;
    db.query_row("SELECT id FROM playlists WHERE name=?1", params![name], |row| row.get(0)).map_err(|e| e.to_string())
}

#[tauri::command]
fn rename_playlist(playlist_id: i64, name: String, state: State<'_, AppState>) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() { return Err("Playlist name cannot be empty.".into()); }
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let changed = db.execute("UPDATE playlists SET name=?1 WHERE id=?2", params![name, playlist_id]).map_err(|e| {
        if e.to_string().to_lowercase().contains("unique") { "A playlist with that name already exists.".to_string() } else { e.to_string() }
    })?;
    if changed == 0 { return Err("Playlist was not found.".into()); }
    Ok(format!("Playlist renamed to {}.", name))
}

#[tauri::command]
fn delete_playlist(playlist_id: i64, state: State<'_, AppState>) -> Result<String, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    db.execute("DELETE FROM playlist_songs WHERE playlist_id=?1", params![playlist_id]).map_err(|e| e.to_string())?;
    let changed = db.execute("DELETE FROM playlists WHERE id=?1", params![playlist_id]).map_err(|e| e.to_string())?;
    if changed == 0 { return Err("Playlist was not found.".into()); }
    Ok("Playlist deleted.".into())
}

#[tauri::command]
fn add_song_to_playlist(playlist_id: i64, song_path: String, state: State<'_, AppState>) -> Result<bool, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let added = db.execute("INSERT OR IGNORE INTO playlist_songs(playlist_id, song_path) VALUES(?1, ?2)", params![playlist_id, song_path]).map_err(|e| e.to_string())?;
    Ok(added > 0)
}

#[tauri::command]
fn list_playlists(state: State<'_, AppState>) -> Result<Vec<PlaylistEntry>, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let mut stmt = db.prepare("SELECT p.id, p.name, COUNT(ps.song_path) FROM playlists p LEFT JOIN playlist_songs ps ON ps.playlist_id=p.id GROUP BY p.id, p.name ORDER BY p.name").map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], |row| Ok(PlaylistEntry { id: row.get(0)?, name: row.get(1)?, song_count: row.get(2)? })).map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

#[tauri::command]
fn get_playlist_songs(playlist_id: i64, state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let mut stmt = db.prepare("SELECT song_path FROM playlist_songs WHERE playlist_id=?1 ORDER BY id").map_err(|e| e.to_string())?;
    let rows = stmt.query_map(params![playlist_id], |row| row.get(0)).map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

#[tauri::command]
fn remove_song_from_playlist(playlist_id: i64, song_path: String, state: State<'_, AppState>) -> Result<String, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    db.execute("DELETE FROM playlist_songs WHERE playlist_id=?1 AND song_path=?2", params![playlist_id, song_path]).map_err(|e| e.to_string())?;
    Ok("Song removed from playlist.".into())
}

#[tauri::command]
fn move_song_between_playlists(source_playlist_id: i64, target_playlist_id: i64, song_path: String, state: State<'_, AppState>) -> Result<String, String> {
    if source_playlist_id == target_playlist_id {
        return Err("Choose a different destination playlist.".into());
    }
    let mut db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let tx = db.transaction().map_err(|e| e.to_string())?;
    let target_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM playlists WHERE id=?1)",
        params![target_playlist_id], |row| row.get(0)
    ).map_err(|e| e.to_string())?;
    if !target_exists { return Err("Destination playlist no longer exists.".into()); }
    let source_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM playlist_songs WHERE playlist_id=?1 AND song_path=?2)",
        params![source_playlist_id, song_path], |row| row.get(0)
    ).map_err(|e| e.to_string())?;
    if !source_exists { return Err("Song is no longer in the current playlist.".into()); }
    tx.execute(
        "INSERT OR IGNORE INTO playlist_songs(playlist_id, song_path) VALUES(?1, ?2)",
        params![target_playlist_id, song_path]
    ).map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM playlist_songs WHERE playlist_id=?1 AND song_path=?2",
        params![source_playlist_id, song_path]
    ).map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok("Song moved successfully.".into())
}

#[tauri::command]
fn reorder_playlist_songs(playlist_id: i64, song_paths: Vec<String>, state: State<'_, AppState>) -> Result<String, String> {
    let mut db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let tx = db.transaction().map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM playlist_songs WHERE playlist_id=?1", params![playlist_id]).map_err(|e| e.to_string())?;
    for path in song_paths {
        tx.execute("INSERT INTO playlist_songs(playlist_id, song_path) VALUES(?1, ?2)", params![playlist_id, path]).map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok("Playlist order saved.".into())
}

#[tauri::command]
fn export_playlists_file(path: String, state: State<'_, AppState>) -> Result<String, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let mut stmt = db.prepare("SELECT id, name FROM playlists ORDER BY name COLLATE NOCASE").map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))).map_err(|e| e.to_string())?;
    let mut playlists = Vec::new();
    for row in rows {
        let (id, name) = row.map_err(|e| e.to_string())?;
        let mut songs_stmt = db.prepare("SELECT song_path FROM playlist_songs WHERE playlist_id=?1 ORDER BY id").map_err(|e| e.to_string())?;
        let songs = songs_stmt.query_map(params![id], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        playlists.push(PlaylistBackupEntry { name, songs });
    }
    let count = playlists.len();
    let backup = PlaylistsBackup { format: "PixelSynthPlaylists".into(), version: 1, playlists };
    let contents = serde_json::to_string_pretty(&backup).map_err(|e| e.to_string())?;
    fs::write(&path, contents).map_err(|e| format!("Could not write playlist backup: {e}"))?;
    Ok(format!("Backed up {count} playlists to {path}"))
}

#[tauri::command]
fn import_playlists_file(path: String, state: State<'_, AppState>) -> Result<String, String> {
    let contents = fs::read_to_string(&path).map_err(|e| format!("Could not read playlist backup: {e}"))?;
    let backup: PlaylistsBackup = serde_json::from_str(&contents).map_err(|e| format!("Invalid playlist backup file: {e}"))?;
    if backup.format != "PixelSynthPlaylists" || backup.version != 1 {
        return Err("Unsupported playlist backup format or version.".into());
    }
    for playlist in &backup.playlists {
        if playlist.name.trim().is_empty() { return Err("Backup contains a playlist with an empty name.".into()); }
        if playlist.songs.iter().any(|song| song.trim().is_empty()) { return Err(format!("Playlist '{}' contains an empty song path.", playlist.name)); }
    }
    let mut db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let tx = db.transaction().map_err(|e| e.to_string())?;
    let mut added = 0usize;
    for playlist in &backup.playlists {
        let name = playlist.name.trim();
        tx.execute("INSERT INTO playlists(name) VALUES(?1) ON CONFLICT(name) DO NOTHING", params![name]).map_err(|e| e.to_string())?;
        let id: i64 = tx.query_row("SELECT id FROM playlists WHERE name=?1", params![name], |r| r.get(0)).map_err(|e| e.to_string())?;
        for song in &playlist.songs {
            added += tx.execute("INSERT OR IGNORE INTO playlist_songs(playlist_id,song_path) VALUES(?1,?2)", params![id, song]).map_err(|e| e.to_string())?;
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(format!("Imported {} playlists and added {added} song entries. Existing playlists were merged by name; existing songs were kept and duplicates skipped.", backup.playlists.len()))
}

#[tauri::command]
fn get_song_playback_profile(song_key: String, state: State<'_, AppState>) -> Result<Option<SongPlaybackProfile>, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    db.query_row(
        "SELECT tempo, tempo_override, transpose, master_volume, main_output_delay_ms, monitor_output_delay_ms FROM song_playback_profiles WHERE song_key=?1",
        params![song_key],
        |row| Ok(SongPlaybackProfile { tempo: row.get(0)?, tempo_override: row.get::<_, i64>(1)? != 0, transpose: row.get(2)?, master_volume: row.get::<_, i64>(3)?.clamp(0, 300) as u16, main_output_delay_ms: row.get::<_, Option<i64>>(4)?.map(|value| value.clamp(0, 1000) as u32), monitor_output_delay_ms: row.get::<_, Option<i64>>(5)?.map(|value| value.clamp(0, 1000) as u32) }),
    ).optional().map_err(|e| e.to_string())
}

#[tauri::command]
fn save_song_playback_profile(song_key: String, tempo: f64, tempo_override: bool, transpose: i8, master_volume: u16, main_output_delay_ms: u32, monitor_output_delay_ms: u32, state: State<'_, AppState>) -> Result<String, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    db.execute(
        "INSERT INTO song_playback_profiles(song_key,tempo,tempo_override,transpose,master_volume,main_output_delay_ms,monitor_output_delay_ms) VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(song_key) DO UPDATE SET tempo=excluded.tempo,tempo_override=excluded.tempo_override,transpose=excluded.transpose,master_volume=excluded.master_volume,main_output_delay_ms=excluded.main_output_delay_ms,monitor_output_delay_ms=excluded.monitor_output_delay_ms,updated_at=CURRENT_TIMESTAMP",
        params![song_key, tempo.clamp(30.0, 300.0), if tempo_override { 1i64 } else { 0i64 }, transpose.clamp(-12, 12), master_volume.min(300) as i64, main_output_delay_ms.min(1000) as i64, monitor_output_delay_ms.min(1000) as i64],
    ).map_err(|e| e.to_string())?;
    Ok("Per-song playback and output synchronization settings saved.".into())
}

#[tauri::command]
fn engine_status(state: State<'_, AppState>) -> Result<EngineStatus, String> {
    let slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_ref();
    Ok(EngineStatus {
        initialized: engine.is_some(),
        soundfont_id: engine.and_then(|e| e.soundfont_id()),
        midi_loaded: engine.map(|e| e.midi_loaded()).unwrap_or(false),
    })
}

#[tauri::command]
fn audio_render_progress(state: State<'_, AppState>) -> Result<Option<(u64, Option<u64>)>, String> {
    let slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    Ok(slot.as_ref().map(FluidSynthEngine::audio_render_progress))
}

#[tauri::command]
fn get_live_lyrics(state: State<'_, AppState>) -> Result<LiveSnapshot, String> {
    state.live.read()
        .map(|live| live.clone())
        .map_err(|_| "Live lyrics lock poisoned".to_string())
}

#[tauri::command]
fn export_all_song_states_file(path: String, state: State<'_, AppState>) -> Result<String, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let mut stmt = db.prepare(
        "SELECT song_key FROM (
            SELECT song_key FROM mixer_profiles
            UNION SELECT song_key FROM song_soundfont_profiles
            UNION SELECT song_key FROM song_percussion_profiles
            UNION SELECT song_key FROM song_playback_profiles
        ) ORDER BY song_key"
    ).map_err(|e| e.to_string())?;
    let keys = stmt.query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    drop(stmt);
    let mut songs = Vec::with_capacity(keys.len());
    for song_key in keys {
        let mixer_json: Option<String> = db.query_row("SELECT channels_json FROM mixer_profiles WHERE song_key=?1", params![song_key], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
        let soundfont_json: Option<String> = db.query_row("SELECT channel_soundfonts_json FROM song_soundfont_profiles WHERE song_key=?1", params![song_key], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
        let modes_json: Option<String> = db.query_row("SELECT channel_modes_json FROM song_percussion_profiles WHERE song_key=?1", params![song_key], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
        let playback = db.query_row(
            "SELECT tempo, tempo_override, transpose, master_volume, main_output_delay_ms, monitor_output_delay_ms FROM song_playback_profiles WHERE song_key=?1",
            params![song_key],
            |row| Ok(SongPlaybackProfile { tempo: row.get(0)?, tempo_override: row.get::<_, i64>(1)? != 0, transpose: row.get(2)?, master_volume: row.get::<_, i64>(3)?.clamp(0, 300) as u16, main_output_delay_ms: row.get::<_, Option<i64>>(4)?.map(|v| v.clamp(0, 1000) as u32), monitor_output_delay_ms: row.get::<_, Option<i64>>(5)?.map(|v| v.clamp(0, 1000) as u32) })
        ).optional().map_err(|e| e.to_string())?;
        songs.push(SongStateBackup {
            format: "PixelSynthSongState".into(), version: 1, source_song_key: song_key,
            mixer_profile: mixer_json.map(|v| serde_json::from_str(&v)).transpose().map_err(|e| format!("Invalid mixer backup data: {e}"))?,
            channel_soundfonts: soundfont_json.map(|v| serde_json::from_str(&v)).transpose().map_err(|e| format!("Invalid SoundFont backup data: {e}"))?,
            channel_modes: modes_json.map(|v| serde_json::from_str(&v)).transpose().map_err(|e| format!("Invalid channel-mode backup data: {e}"))?,
            playback_profile: playback,
        });
    }
    let count = songs.len();
    let backup = AllSongsStateBackup { format: "PixelSynthAllSongsState".into(), version: 1, songs };
    let json = serde_json::to_string_pretty(&backup).map_err(|e| e.to_string())?;
    fs::write(&path, json).map_err(|e| format!("Could not write all-songs backup: {e}"))?;
    Ok(format!("Backed up settings for {count} songs to {path}"))
}

#[tauri::command]
fn import_all_song_states_file(path: String, state: State<'_, AppState>) -> Result<String, String> {
    let contents = fs::read_to_string(&path).map_err(|e| format!("Could not read backup file: {e}"))?;
    let backup: AllSongsStateBackup = serde_json::from_str(&contents).map_err(|e| format!("Invalid all-songs .gn backup: {e}"))?;
    if backup.format != "PixelSynthAllSongsState" || backup.version != 1 {
        return Err("Unsupported all-songs .gn format or version.".into());
    }
    for song in &backup.songs {
        if song.source_song_key.trim().is_empty() { return Err("Backup contains an empty song key.".into()); }
        if song.mixer_profile.as_ref().is_some_and(|v| v.len() != 16)
            || song.channel_soundfonts.as_ref().is_some_and(|v| v.len() != 16)
            || song.channel_modes.as_ref().is_some_and(|v| v.len() != 16) {
            return Err(format!("Backup is invalid for '{}': channel profiles must contain exactly 16 channels.", song.source_song_key));
        }
    }
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
    for song in &backup.songs {
        let key = &song.source_song_key;
        if let Some(profile) = &song.mixer_profile {
            let json = serde_json::to_string(profile).map_err(|e| e.to_string())?;
            tx.execute("INSERT INTO mixer_profiles(song_key,channels_json,updated_at) VALUES(?1,?2,CURRENT_TIMESTAMP) ON CONFLICT(song_key) DO UPDATE SET channels_json=excluded.channels_json,updated_at=CURRENT_TIMESTAMP", params![key, json]).map_err(|e| e.to_string())?;
        }
        if let Some(profile) = &song.channel_soundfonts {
            let json = serde_json::to_string(profile).map_err(|e| e.to_string())?;
            tx.execute("INSERT INTO song_soundfont_profiles(song_key,channel_soundfonts_json,updated_at) VALUES(?1,?2,CURRENT_TIMESTAMP) ON CONFLICT(song_key) DO UPDATE SET channel_soundfonts_json=excluded.channel_soundfonts_json,updated_at=CURRENT_TIMESTAMP", params![key, json]).map_err(|e| e.to_string())?;
        }
        if let Some(profile) = &song.channel_modes {
            let json = serde_json::to_string(profile).map_err(|e| e.to_string())?;
            tx.execute("INSERT INTO song_percussion_profiles(song_key,channel_modes_json,updated_at) VALUES(?1,?2,CURRENT_TIMESTAMP) ON CONFLICT(song_key) DO UPDATE SET channel_modes_json=excluded.channel_modes_json,updated_at=CURRENT_TIMESTAMP", params![key, json]).map_err(|e| e.to_string())?;
        }
        if let Some(profile) = &song.playback_profile {
            tx.execute("INSERT INTO song_playback_profiles(song_key,tempo,tempo_override,transpose,master_volume,main_output_delay_ms,monitor_output_delay_ms) VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(song_key) DO UPDATE SET tempo=excluded.tempo,tempo_override=excluded.tempo_override,transpose=excluded.transpose,master_volume=excluded.master_volume,main_output_delay_ms=excluded.main_output_delay_ms,monitor_output_delay_ms=excluded.monitor_output_delay_ms,updated_at=CURRENT_TIMESTAMP", params![key, profile.tempo.clamp(30.0,300.0), if profile.tempo_override {1i64} else {0i64}, profile.transpose.clamp(-12,12), profile.master_volume.min(300) as i64, profile.main_output_delay_ms.map(|v|v.min(1000) as i64), profile.monitor_output_delay_ms.map(|v|v.min(1000) as i64)]).map_err(|e| e.to_string())?;
        }
    }
    let count = backup.songs.len();
    tx.commit().map_err(|e| e.to_string())?;
    Ok(format!("Imported settings for {count} songs from {}. Load a song to apply its restored settings.", path))
}

fn clear_song_settings(db: &Mutex<Connection>, song_key: &str) -> Result<(), String> {
    let mut db = db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let tx = db.transaction().map_err(|error| error.to_string())?;
    for statement in [
        "DELETE FROM mixer_profiles WHERE song_key=?1",
        "DELETE FROM song_soundfont_profiles WHERE song_key=?1",
        "DELETE FROM song_percussion_profiles WHERE song_key=?1",
        "DELETE FROM song_playback_profiles WHERE song_key=?1",
    ] {
        tx.execute(statement, [song_key]).map_err(|error| error.to_string())?;
    }
    tx.commit().map_err(|error| error.to_string())
}

#[tauri::command]
fn list_saved_song_paths(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let db = state.db.lock().map_err(|error| error.to_string())?;
    saved_song_paths(&db)
}

fn saved_song_paths(db: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = db.prepare(
        "SELECT song_key FROM mixer_profiles UNION SELECT song_key FROM song_soundfont_profiles
         UNION SELECT song_key FROM song_percussion_profiles UNION SELECT song_key FROM song_playback_profiles
         ORDER BY song_key"
    ).map_err(|error| error.to_string())?;
    let paths = stmt.query_map([], |row| row.get(0)).map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>().map_err(|error| error.to_string())?;
    Ok(paths)
}

#[tauri::command]
fn reset_saved_song(song_key: String, state: State<'_, AppState>) -> Result<(), String> {
    clear_song_settings(&state.db, &song_key)
}

#[test]
fn clearing_song_settings_leaves_other_songs_intact() {
    let db = Mutex::new(Connection::open_in_memory().unwrap());
    let tables = ["mixer_profiles", "song_soundfont_profiles", "song_percussion_profiles", "song_playback_profiles"];
    for table in tables {
        db.lock().unwrap().execute_batch(&format!(
            "CREATE TABLE {table} (song_key TEXT PRIMARY KEY);
             INSERT INTO {table} VALUES ('current.mid'), ('other.mid');"
        )).unwrap();
    }

    assert_eq!(saved_song_paths(&db.lock().unwrap()).unwrap(), ["current.mid", "other.mid"]);
    clear_song_settings(&db, "current.mid").unwrap();
    assert_eq!(saved_song_paths(&db.lock().unwrap()).unwrap(), ["other.mid"]);

    for table in tables {
        let remaining: String = db.lock().unwrap().query_row(
            &format!("SELECT group_concat(song_key) FROM {table}"), [], |row| row.get(0),
        ).unwrap();
        assert_eq!(remaining, "other.mid", "{table}");
    }
}

#[tauri::command]
fn get_mixer_profile(song_key: String, state: State<'_, AppState>) -> Result<Vec<MixerChannel>, String> {
    let saved_profile = {
        let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
        db.query_row::<String, _, _>(
            "SELECT channels_json FROM mixer_profiles WHERE song_key = ?1",
            params![song_key], |row| row.get(0)
        ).optional().map_err(|e| e.to_string())?
    };
    let profile = match saved_profile {
        Some(value) => serde_json::from_str(&value).map_err(|e| format!("Could not read saved mixer profile: {}", e))?,
        None => {
            let timeline = state.lyrics.read().map_err(|_| "Lyrics lock poisoned".to_string())?;
            let current_song = timeline.song_path == song_key;
            let mut channels = default_channels(if current_song { timeline.voice_melody_channel } else { None });
            if current_song {
                for channel in &mut channels {
                    let index = channel.channel as usize;
                    let opening = timeline.midi_mix.opening[index];
                    channel.volume = opening.volume.unwrap_or(channel.volume);
                    channel.pan = opening.pan.unwrap_or(channel.pan);
                    channel.reverb_depth = opening.reverb_depth;
                    if timeline.bass_channels[index] || timeline.percussion_channels[index] {
                        channel.monitor_send = 100;
                    }
                    if timeline.bass_channels[index] {
                        channel.eq[0] = 4;
                    }
                }
            }
            channels
        }
    };
    if profile.len() != 16 { return Err("Saved mixer profile is invalid: expected 16 channels.".into()); }
    // Loading a profile now updates the engine immediately, not just React state.
    {
        let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
        if let Some(engine) = slot.as_mut() {
            apply_current_mixer(engine, &profile, &state)?;
        }
        *state.active_mixer.write().map_err(|err| err.to_string())? = profile.clone();
    }
    Ok(profile)
}

#[tauri::command]
fn save_mixer_profile(song_key: String, channels: Vec<MixerChannel>, state: State<'_, AppState>) -> Result<String, String> {
    if song_key.trim().is_empty() { return Err("A song path is required to save its mixer profile.".into()); }
    if channels.len() != 16 { return Err("A mixer profile must contain exactly 16 channels.".into()); }
    let json = serde_json::to_string(&channels).map_err(|e| e.to_string())?;
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    db.execute(
        "INSERT INTO mixer_profiles(song_key, channels_json, updated_at) VALUES(?1, ?2, CURRENT_TIMESTAMP) \
         ON CONFLICT(song_key) DO UPDATE SET channels_json=excluded.channels_json, updated_at=CURRENT_TIMESTAMP",
        params![song_key, json]
    ).map_err(|e| format!("Could not save mixer profile: {}", e))?;
    Ok("Mixer profile saved for this song.".into())
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForceMidiOut {
    enabled: bool,
    bass_output: String,
    percussion_output: String,
}

impl ForceMidiOut {
    fn output_for(&self, percussion: bool, bass: bool) -> Option<&str> {
        if !self.enabled { return None; }
        let output = if percussion {
            &self.percussion_output
        } else if bass {
            &self.bass_output
        } else {
            return None;
        };
        (!output.is_empty()).then_some(output.as_str())
    }
}

#[cfg(test)]
#[test]
fn force_midi_out_allows_each_group_to_follow_the_mixer() {
    let mut settings = ForceMidiOut {
        enabled: true,
        bass_output: "bass-port".into(),
        percussion_output: String::new(),
    };
    assert_eq!(settings.output_for(false, true), Some("bass-port"));
    assert_eq!(settings.output_for(true, true), None);

    settings.bass_output.clear();
    settings.percussion_output = "drum-port".into();
    assert_eq!(settings.output_for(false, true), None);
    assert_eq!(settings.output_for(true, false), Some("drum-port"));
    settings.enabled = false;
    assert_eq!(settings.output_for(true, false), None);
}

#[tauri::command]
fn get_force_midi_out(state: State<'_, AppState>) -> Result<ForceMidiOut, String> {
    Ok(state.force_midi_out.read().map_err(|err| err.to_string())?.clone())
}

#[tauri::command]
fn set_force_midi_out(settings: ForceMidiOut, state: State<'_, AppState>) -> Result<(), String> {
    let json = serde_json::to_string(&settings).map_err(|err| err.to_string())?;
    let mut slot = state.engine.lock().map_err(|err| err.to_string())?;
    state.db.lock().map_err(|err| err.to_string())?.execute(
        "INSERT INTO app_text_settings(key,value) VALUES('force_midi_out',?1)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![json],
    ).map_err(|err| err.to_string())?;
    *state.force_midi_out.write().map_err(|err| err.to_string())? = settings;
    if let Some(engine) = slot.as_mut() {
        let channels = state.active_mixer.read().map_err(|err| err.to_string())?;
        apply_current_mixer(engine, &channels, &state)?;
    }
    Ok(())
}

fn apply_current_mixer(engine: &mut FluidSynthEngine, channels: &[MixerChannel], state: &AppState) -> Result<(), String> {
    let force = state.force_midi_out.read().map_err(|err| err.to_string())?;
    let timeline = state.lyrics.read().map_err(|err| err.to_string())?;
    apply_channel_values(engine, channels, &force, &timeline)
}

fn apply_channel_values(engine: &mut FluidSynthEngine, channels: &[MixerChannel], force: &ForceMidiOut, timeline: &LyricTimeline) -> Result<(), String> {
    let momentary_solo = engine.momentary_solo;
    let tick = engine.current_tick();
    let any_solo = momentary_solo.is_some() || channels.iter().any(|c| c.solo);
    for channel in channels {
        let solo = momentary_solo.map_or(channel.solo, |held| held == channel.channel);
        let monitor_solo_excluded = any_solo && !solo;
        let effectively_muted = monitor_solo_excluded
            || (channel.muted && momentary_solo != Some(channel.channel));
        // Main mute affects speakers only. Monitor Send is pre-mute, while Solo
        // continues to exclude non-soloed channels from both output buses.
        let index = channel.channel as usize;
        let output = force.output_for(engine.is_detected_percussion(index), timeline.bass_channels.get(index).copied().unwrap_or(false))
            .or(channel.external_midi_output.as_deref());
        engine.set_channel_external_midi_output(channel.channel, output)?;
        let [volume, pan] = timeline.midi_mix.channel_values(channel, tick);
        engine.set_channel_mix(channel.channel, volume, pan, [channel.volume_override, channel.pan_override])?;
        engine.set_channel_eq(channel.channel, channel.eq)?;
        engine.set_channel_reverb_send(channel.channel, channel.reverb_depth.min(127))?;
        engine.set_channel_output_muted(channel.channel, effectively_muted)?;
        engine.set_channel_monitor_solo_excluded(channel.channel, monitor_solo_excluded)?;
        engine.set_channel_monitor_send(channel.channel, channel.monitor_send.min(100))?;
    }
    Ok(())
}

#[tauri::command]
fn set_channel_instrument_override(channel: u8, enabled: bool, program: u8, state: State<'_, AppState>) -> Result<String, String> {
    if channel > 15 { return Err("MIDI channel must be between 1 and 16.".into()); }
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_mut().ok_or("Initialize the audio engine first")?;
    engine.set_channel_instrument_override(channel, enabled, program)?;
    Ok(if enabled { format!("Channel {} instrument override enabled.", channel + 1) } else { format!("Channel {} restored to MIDI automation.", channel + 1) })
}

#[tauri::command]
fn apply_mixer(channels: Vec<MixerChannel>, state: State<'_, AppState>) -> Result<String, String> {
    if channels.len() != 16 { return Err("Expected exactly 16 mixer channels.".into()); }
    // Keep the authoritative profile in shared state. The playback clock reasserts
    // it periodically because MIDI files can contain CC7/CC10 events of their own.
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_mut().ok_or("Initialize the audio engine first")?;
    apply_current_mixer(engine, &channels, &state)?;
    *state.active_mixer.write().map_err(|err| err.to_string())? = channels;
    Ok("Mixer controls applied and locked as the active song profile.".into())
}

#[tauri::command]
fn set_momentary_solo(channel: Option<u8>, state: State<'_, AppState>) -> Result<(), String> {
    if channel.is_some_and(|channel| channel > 15) {
        return Err("MIDI channel must be between 1 and 16.".into());
    }
    let mut slot = state.engine.lock().map_err(|err| err.to_string())?;
    if let Some(engine) = slot.as_mut() {
        let channels = state.active_mixer.read().map_err(|err| err.to_string())?;
        engine.momentary_solo = channel;
        apply_current_mixer(engine, &channels, &state)?;
    }
    Ok(())
}



#[tauri::command]
fn delete_soundfont(path: String, state: State<'_, AppState>) -> Result<Vec<SoundFontEntry>, String> {
    if state.playing.load(Ordering::Relaxed) {
        return Err("Stop MIDI playback before removing a SoundFont from the library.".into());
    }
    // Resolve the target and fallback without holding the library lock while taking the engine lock.
    let (target, fallback_id) = {
        let loaded = state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())?;
        let index = loaded.iter().position(|sf| sf.path == path)
            .ok_or_else(|| format!("SoundFont is not in the library: {}", path))?;
        (loaded[index].clone(), loaded.iter().filter(|sf| sf.path != path).find_map(|sf| sf.id))
    };
    if let Some(id) = target.id {
        let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
        let engine = slot.as_mut().ok_or("Initialize the audio engine before deleting a loaded SoundFont.")?;
        engine.unload_soundfont(id, fallback_id)?;
    }

    let mut loaded = state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())?;
    loaded.retain(|sf| sf.path != path);
    for (i, item) in loaded.iter_mut().enumerate() { item.priority = i + 1; }

    let mut db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let tx = db.transaction().map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM soundfont_library WHERE path=?1", params![path]).map_err(|e| e.to_string())?;
    for item in loaded.iter() {
        tx.execute("UPDATE soundfont_library SET priority=?1 WHERE path=?2", params![item.priority as i64, &item.path])
            .map_err(|e| e.to_string())?;
    }
    let mut stmt = tx.prepare("SELECT song_key, channel_soundfonts_json FROM song_soundfont_profiles")
        .map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    let mut profiles = Vec::new();
    for row in rows {
        let (song_key, json) = row.map_err(|e| e.to_string())?;
        if let Ok(mut channels) = serde_json::from_str::<Vec<Option<String>>>(&json) {
            let mut changed = false;
            for assignment in channels.iter_mut() {
                if assignment.as_deref() == Some(path.as_str()) { *assignment = None; changed = true; }
            }
            if changed { profiles.push((song_key, serde_json::to_string(&channels).map_err(|e| e.to_string())?)); }
        }
    }
    drop(stmt);
    for (song_key, json) in profiles {
        tx.execute("UPDATE song_soundfont_profiles SET channel_soundfonts_json=?1, updated_at=CURRENT_TIMESTAMP WHERE song_key=?2", params![json, song_key])
            .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(loaded.clone())
}

#[tauri::command]
fn set_soundfont_priority(ordered_paths: Vec<String>, state: State<'_, AppState>) -> Result<Vec<SoundFontEntry>, String> {
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let mut loaded = state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())?;
    if ordered_paths.len() != loaded.len() { return Err("Priority update must include every SoundFont in the library exactly once.".into()); }
    let mut reordered = Vec::with_capacity(loaded.len());
    for (index, path) in ordered_paths.iter().enumerate() {
        let mut item = loaded.iter().find(|sf| sf.path == *path).cloned()
            .ok_or_else(|| format!("SoundFont is not in the library: {}", path))?;
        if reordered.iter().any(|sf: &SoundFontEntry| sf.path == item.path) {
            return Err("Duplicate SoundFont path in priority order.".into());
        }
        item.priority = index + 1;
        reordered.push(item);
    }
    let mut db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let tx = db.transaction().map_err(|e| e.to_string())?;
    for item in &reordered {
        tx.execute("UPDATE soundfont_library SET priority=?1 WHERE path=?2", params![item.priority as i64, &item.path])
            .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    *loaded = reordered.clone();
    if let Some(engine) = slot.as_mut() {
        let ordered_ids: Vec<i32> = reordered.iter().filter_map(|item| item.id).collect();
        engine.set_soundfont_priority_order(&ordered_ids)?;
    }
    Ok(reordered)
}

#[tauri::command]
fn get_detected_percussion_channels(state: State<'_, AppState>) -> Result<Vec<bool>, String> {
    let slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_ref().ok_or("Initialize the audio engine first")?;
    Ok(engine.detected_percussion_channels())
}

#[tauri::command]
fn get_detected_bass_channels(state: State<'_, AppState>) -> Result<[bool; 16], String> {
    let timeline = state.lyrics.read().map_err(|_| "Lyrics lock poisoned".to_string())?;
    Ok(timeline.bass_channels)
}

#[tauri::command]
fn get_detected_voice_melody_channel(state: State<'_, AppState>) -> Result<Option<u8>, String> {
    let timeline = state.lyrics.read().map_err(|_| "Lyrics lock poisoned".to_string())?;
    Ok(timeline.voice_melody_channel)
}

#[tauri::command]
fn get_song_percussion_modes(song_key: String, state: State<'_, AppState>) -> Result<Vec<Option<bool>>, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let json: Option<String> = db.query_row(
        "SELECT channel_modes_json FROM song_percussion_profiles WHERE song_key=?1",
        params![song_key], |row| row.get(0)
    ).optional().map_err(|e| e.to_string())?;
    let modes: Vec<Option<bool>> = match json {
        Some(value) => serde_json::from_str(&value).map_err(|e| format!("Could not read percussion mode profile: {}", e))?,
        None => vec![None; 16],
    };
    if modes.len() != 16 { return Err("Percussion mode profile must contain exactly 16 channel settings.".into()); }
    Ok(modes)
}

#[tauri::command]
fn save_song_percussion_modes(song_key: String, channel_modes: Vec<Option<bool>>, state: State<'_, AppState>) -> Result<String, String> {
    if song_key.trim().is_empty() || channel_modes.len() != 16 {
        return Err("A song path and exactly 16 channel modes are required.".into());
    }
    let json = serde_json::to_string(&channel_modes).map_err(|e| e.to_string())?;
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    db.execute(
        "INSERT INTO song_percussion_profiles(song_key, channel_modes_json, updated_at) VALUES(?1, ?2, CURRENT_TIMESTAMP) ON CONFLICT(song_key) DO UPDATE SET channel_modes_json=excluded.channel_modes_json, updated_at=CURRENT_TIMESTAMP",
        params![song_key, json]
    ).map_err(|e| e.to_string())?;
    Ok("Per-song channel modes saved.".into())
}

#[tauri::command]
fn apply_song_percussion_modes(channel_modes: Vec<Option<bool>>, state: State<'_, AppState>) -> Result<String, String> {
    if channel_modes.len() != 16 { return Err("Expected 16 channel percussion modes.".into()); }
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_mut().ok_or("Initialize the audio engine first")?;
    let warnings = engine.set_channel_percussion_modes(&channel_modes)?;
    if warnings.is_empty() {
        Ok("Automatic and manual percussion routing applied to all 16 channels.".into())
    } else {
        Ok(format!("Channel modes applied. SoundFont preset warnings: {}", warnings.join(" ")))
    }
}

#[tauri::command]
fn get_song_soundfont_profile(song_key: String, state: State<'_, AppState>) -> Result<Vec<Option<String>>, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let json: Option<String> = db.query_row(
        "SELECT channel_soundfonts_json FROM song_soundfont_profiles WHERE song_key=?1",
        params![song_key], |row| row.get(0)
    ).optional().map_err(|e| e.to_string())?;
    let profile: Vec<Option<String>> = match json {
        Some(value) => serde_json::from_str(&value).map_err(|e| format!("Could not read SoundFont profile: {}", e))?,
        None => vec![None; 16],
    };
    if profile.len() != 16 { return Err("SoundFont profile must contain exactly 16 channel assignments.".into()); }
    Ok(profile)
}

#[tauri::command]
fn save_song_soundfont_profile(song_key: String, channel_soundfonts: Vec<Option<String>>, state: State<'_, AppState>) -> Result<String, String> {
    if song_key.trim().is_empty() || channel_soundfonts.len() != 16 {
        return Err("A song path and exactly 16 channel SoundFont assignments are required.".into());
    }
    let available = state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())?;
    for path in channel_soundfonts.iter().flatten() {
        if !available.iter().any(|sf| sf.path == *path) { return Err(format!("SoundFont path is not loaded: {}", path)); }
    }
    drop(available);
    let json = serde_json::to_string(&channel_soundfonts).map_err(|e| e.to_string())?;
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    db.execute(
        "INSERT INTO song_soundfont_profiles(song_key, channel_soundfonts_json, updated_at) VALUES(?1, ?2, CURRENT_TIMESTAMP)          ON CONFLICT(song_key) DO UPDATE SET channel_soundfonts_json=excluded.channel_soundfonts_json, updated_at=CURRENT_TIMESTAMP",
        params![song_key, json]
    ).map_err(|e| e.to_string())?;
    Ok("Per-song SoundFont assignments saved.".into())
}


fn automatic_soundfont_status(engine: &crate::fluidsynth::FluidSynthEngine, channel: u8, loaded: &[SoundFontEntry], unavailable_requested: bool) -> String {
    let active_name = engine.active_channel_soundfont_id(channel).ok().flatten()
        .and_then(|id| loaded.iter().find(|sf| sf.id == Some(id)))
        .map(|sf| Path::new(&sf.path).file_name().and_then(|name| name.to_str()).unwrap_or(&sf.path).to_string())
        .unwrap_or_else(|| "UNKNOWN SOUNDFONT".to_string());
    if unavailable_requested {
        format!("UNAVAILABLE · AUTOMATIC · {}", active_name)
    } else {
        format!("AUTOMATIC · {}", active_name)
    }
}

#[tauri::command]
fn assign_missing_song_soundfonts(song_key: String, state: State<'_, AppState>) -> Result<(Vec<Option<String>>, Vec<String>), String> {
    if song_key.trim().is_empty() { return Err("A song path is required to restore SoundFont routing.".into()); }
    let mut available = state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())?.clone();
    available.sort_by_key(|sf| sf.priority);
    let profile = {
        let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
        let json: Option<String> = db.query_row(
            "SELECT channel_soundfonts_json FROM song_soundfont_profiles WHERE song_key=?1",
            params![song_key], |row| row.get(0)
        ).optional().map_err(|e| e.to_string())?;
        match json {
            Some(value) => serde_json::from_str::<Vec<Option<String>>>(&value).map_err(|e| format!("Could not read SoundFont profile: {}", e))?,
            None => vec![None; 16],
        }
    };
    if profile.len() != 16 { return Err("SoundFont profile must contain exactly 16 channel assignments.".into()); }
    // A song must remain playable even when a previously assigned SoundFont is
    // no longer loaded. Replace stale assignments with None (priority default).
    let mut profile = profile;
    let mut missing = Vec::new();
    let mut statuses = vec!["DEFAULT · ACTIVE".to_string(); 16];
    for (channel, assignment) in profile.iter_mut().enumerate() {
        if let Some(path) = assignment.as_ref() {
            if !available.iter().any(|sf| sf.path == *path) {
                missing.push(format!("CH {}: {}", channel + 1, Path::new(path).file_name().and_then(|v| v.to_str()).unwrap_or(path)));
                statuses[channel] = "UNAVAILABLE · AUTOMATIC".to_string();
                *assignment = None;
            }
        }
    }
    if !missing.is_empty() {
        let json = serde_json::to_string(&profile).map_err(|e| e.to_string())?;
        let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
        db.execute("INSERT INTO song_soundfont_profiles(song_key, channel_soundfonts_json, updated_at) VALUES(?1, ?2, CURRENT_TIMESTAMP) ON CONFLICT(song_key) DO UPDATE SET channel_soundfonts_json=excluded.channel_soundfonts_json, updated_at=CURRENT_TIMESTAMP", params![song_key, json]).map_err(|e| e.to_string())?;
        eprintln!("Pixel Synth: unavailable saved SoundFonts replaced by priority default: {}", missing.join(", "));
    }

    // Preserve the MIDI channel's initial program, but leave unassigned channels
    // as None in the saved profile. They inherit the live library priority winner.
    let mut initial_programs = [0u8; 16];
    if let Ok(timeline) = state.lyrics.read() {
        let mut seen = [false; 16];
        for cue in &timeline.program_cues {
            let channel = cue.channel as usize;
            if channel < 16 && !seen[channel] {
                initial_programs[channel] = cue.program.min(127);
                seen[channel] = true;
            }
        }
    }
    {
        let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
        let engine = slot.as_mut().ok_or("Initialize the audio engine before restoring channel SoundFonts.")?;
        let ordered_ids: Vec<i32> = available.iter().filter_map(|sf| sf.id).collect();
        engine.set_soundfont_priority_order(&ordered_ids)?;
        for channel in 0..16usize {
            engine.set_channel_initial_program(channel as u8, initial_programs[channel])?;
            let selected_id = profile[channel].as_ref().and_then(|path| available.iter().find(|sf| sf.path == *path)).and_then(|sf| sf.id);
            if let Some(id) = selected_id {
                match engine.select_channel_soundfont(channel as u8, id) {
                    Ok(true) => statuses[channel] = "AVAILABLE · ACTIVE".to_string(),
                    Ok(false) => statuses[channel] = "UNAVAILABLE · AUTOMATIC".to_string(),
                    Err(error) if error.contains("does not contain") => {
                        statuses[channel] = "UNAVAILABLE · NO PRESET".to_string();
                        eprintln!("Pixel Synth preset warning: {}", error);
                    }
                    Err(error) => return Err(error),
                }
            } else {
                match engine.clear_channel_soundfont(channel as u8) {
                    Ok(()) => {
                        let was_unavailable = profile[channel].is_some() || statuses[channel].starts_with("UNAVAILABLE · AUTOMATIC");
                        statuses[channel] = automatic_soundfont_status(engine, channel as u8, &available, was_unavailable);
                    },
                    Err(error) if error.contains("does not contain") => {
                        statuses[channel] = "UNAVAILABLE · NO PRESET".to_string();
                        eprintln!("Pixel Synth priority-default preset warning: {}", error);
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }
    Ok((profile, statuses))
}

#[tauri::command]
fn reset_all_song_soundfont_profiles(state: State<'_, AppState>) -> Result<String, String> {
    if state.playing.load(Ordering::Relaxed) {
        return Err("Stop MIDI playback before resetting SoundFont assignments for all songs.".into());
    }
    let mut available = state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())?.clone();
    available.sort_by_key(|sf| sf.priority);
    {
        let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
        if let Some(engine) = slot.as_mut() {
            let ordered_ids: Vec<i32> = available.iter().filter_map(|sf| sf.id).collect();
            engine.set_soundfont_priority_order(&ordered_ids)?;
            for channel in 0..16u8 {
                if let Err(error) = engine.clear_channel_soundfont(channel) {
                    if !error.contains("does not contain") { return Err(error); }
                }
            }
        }
    }
    let profile = vec![None::<String>; 16];
    let json = serde_json::to_string(&profile).map_err(|e| e.to_string())?;
    let mut db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let tx = db.transaction().map_err(|e| e.to_string())?;
    let affected = tx.execute(
        "UPDATE song_soundfont_profiles SET channel_soundfonts_json=?1, updated_at=CURRENT_TIMESTAMP",
        params![json],
    ).map_err(|e| format!("Could not reset saved SoundFont assignments: {}", e))?;
    tx.commit().map_err(|e| e.to_string())?;
    let default_name = available.iter().find(|sf| sf.id.is_some()).map(|sf| sf.path.as_str()).unwrap_or("no SoundFont loaded");
    Ok(format!("Cleared explicit SoundFont overrides for {} song profile(s). All channels now inherit the current priority default ({}); other song settings were preserved.", affected, default_name))
}

#[tauri::command]
fn apply_song_soundfont_profile(channel_soundfonts: Vec<Option<String>>, state: State<'_, AppState>) -> Result<(String, Vec<String>), String> {
    if channel_soundfonts.len() != 16 { return Err("Expected 16 channel SoundFont assignments.".into()); }
    let mut loaded = state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())?.clone();
    loaded.sort_by_key(|sf| sf.priority);
    let mut channel_soundfonts = channel_soundfonts;
    let mut missing = Vec::new();
    let mut statuses = vec!["DEFAULT · ACTIVE".to_string(); 16];
    for (channel, assignment) in channel_soundfonts.iter_mut().enumerate() {
        if let Some(path) = assignment.as_ref() {
            if !loaded.iter().any(|sf| sf.path == *path && sf.id.is_some()) {
                missing.push(format!("CH {}: {}", channel + 1, Path::new(path).file_name().and_then(|v| v.to_str()).unwrap_or(path)));
                statuses[channel] = "UNAVAILABLE · AUTOMATIC".to_string();
                *assignment = None;
            }
        }
    }
    let mut slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let engine = slot.as_mut().ok_or("Initialize the audio engine first")?;
    let ordered_ids: Vec<i32> = loaded.iter().filter_map(|sf| sf.id).collect();
    engine.set_soundfont_priority_order(&ordered_ids)?;
    let mut explicit_applied = 0usize;
    let mut warnings = Vec::new();
    for (channel, selected) in channel_soundfonts.iter().enumerate() {
        if let Some(path) = selected.as_ref() {
            let id = loaded.iter().find(|sf| sf.path == *path).and_then(|sf| sf.id).ok_or_else(|| format!("SoundFont path is not loaded: {}", path))?;
            match engine.select_channel_soundfont(channel as u8, id) {
                Ok(true) => { explicit_applied += 1; statuses[channel] = "AVAILABLE · ACTIVE".to_string(); },
                Ok(false) => { explicit_applied += 1; statuses[channel] = "UNAVAILABLE · AUTOMATIC".to_string(); },
                Err(error) if error.contains("does not contain") => {
                    explicit_applied += 1;
                    statuses[channel] = "UNAVAILABLE · NO PRESET".to_string();
                    warnings.push(error);
                }
                Err(error) => return Err(error),
            }
        } else {
            match engine.clear_channel_soundfont(channel as u8) {
                Ok(()) => {
                    let was_unavailable = statuses[channel].starts_with("UNAVAILABLE · AUTOMATIC");
                    statuses[channel] = automatic_soundfont_status(engine, channel as u8, &loaded, was_unavailable);
                }
                Err(error) if error.contains("does not contain") => { statuses[channel] = "UNAVAILABLE · NO PRESET".to_string(); warnings.push(error); }
                Err(error) => return Err(error),
            }
        }
    }
    let inherited = 16 - explicit_applied;
    let default_name = loaded.iter().find(|sf| sf.id.is_some()).map(|sf| Path::new(&sf.path).file_name().and_then(|name| name.to_str()).unwrap_or(&sf.path)).unwrap_or("NO SOUNDFONT ENABLED");
    let base = format!("Applied {} explicit channel overrides; {} channel(s) inherit priority default ({}).", explicit_applied, inherited, default_name);
    let missing_note = if missing.is_empty() { String::new() } else { format!(" Unavailable saved assignment(s) switched to default: {}.", missing.join(", ")) };
    let warning_note = if warnings.is_empty() { String::new() } else { format!(" Preset fallback: {}", warnings.join(" | ")) };
    Ok((format!("{}{}{}", base, missing_note, warning_note), statuses))
}


fn local_ipv4() -> String {
    UdpSocket::bind("0.0.0.0:0")
        .and_then(|socket| {
            socket.connect("8.8.8.8:80")?;
            socket.local_addr()
        })
        .map(|addr| addr.ip().to_string())
        .unwrap_or_else(|_| "127.0.0.1".to_string())
}

const LIVE_PAGE: &str = r##"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no"><meta name="theme-color" content="#1f1f1f"><title>GNSynth Live</title><link rel="icon" type="image/png" href="/logo.png"><link rel="stylesheet" href="/fonts/gnsynth.css"><style>
.remote-logo{position:fixed;top:max(10px,env(safe-area-inset-top));left:max(10px,env(safe-area-inset-left));width:clamp(36px,8vw,56px);height:auto;border-radius:9px}
*{box-sizing:border-box}html,body{width:100%;height:100%;margin:0;overflow:hidden;background:#1f1f1f;color:#eef4fb;font-family:var(--app-font,Inter,"Segoe UI",sans-serif);overscroll-behavior:none}body{display:grid;place-items:center}main{width:min(1000px,100%);height:100dvh;max-height:100dvh;padding:clamp(12px,3vw,26px);display:flex;flex-direction:column;justify-content:center;align-items:center;text-align:center;overflow:hidden}.song{color:#aaa;margin:0 0 clamp(12px,3vh,26px);font-size:clamp(12px,2vw,15px);max-width:94vw;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}.previous,.next,.current{color:#fff;font-size:clamp(30px,6vw,68px);font-weight:800;line-height:1.2;min-height:1.2em;margin:clamp(8px,1.8vh,16px) 0;max-width:96vw;overflow-wrap:anywhere}.next{opacity:1}.word-highlight{color:#ed8627}.beat-rail{display:flex;justify-content:center;gap:7px;height:12px;margin:0 auto 14px}.beat-rail span{width:22px;height:3px;border-radius:2px;background:#48515b}.beat-rail span.beat-active{background:#ed8627}.player-dock{position:fixed;inset:auto 0 0;z-index:5;display:grid;grid-template-columns:100%;justify-items:center;align-items:center;background:#292929;padding:12px 10px max(10px,env(safe-area-inset-bottom))}:root[data-theme="light"] .player-dock{background:#fff}.progress{position:absolute;inset:0 0 auto;height:2px;background:#555;overflow:hidden;pointer-events:none}.bar{height:100%;background:#ed8627;width:0}.status{color:#aaa;font-size:11px;margin:10px 0 0;flex:none}.toolbar{display:none;align-items:center;justify-content:center;gap:8px;width:100%}.toolbar button{width:42px;height:38px;padding:0;font-size:18px}.btn,button{background:#ed8627;color:#171717;border:0;border-radius:8px;padding:9px 12px;font-weight:700;cursor:pointer;touch-action:manipulation}.secondary{background:#414141;color:#fff}.icon-btn{background:#353535;color:#fff;border:1px solid #555;border-radius:9px}.login-trigger{display:block;min-height:38px;min-width:112px;padding:9px 16px;font-size:12px;letter-spacing:.04em}.modal-backdrop{display:flex;opacity:0;visibility:hidden;pointer-events:none;position:fixed;inset:0;z-index:20;background:#000b;padding:14px;align-items:center;justify-content:center}.modal-backdrop.open{opacity:1;visibility:visible;pointer-events:auto}.modal{width:min(480px,100%);max-height:min(86dvh,760px);overflow:auto;overscroll-behavior:contain;background:#292929;border:1px solid #555;border-radius:15px;padding:16px;text-align:left;box-shadow:0 20px 70px #0009}.modal h3{margin:0;color:#ed8627;font-size:14px;letter-spacing:.04em}.modal-head{display:flex;align-items:center;justify-content:space-between;gap:10px;margin-bottom:12px}.close-btn{width:32px;height:30px;padding:0;background:#414141;color:#fff;font-size:18px}.field{width:100%;background:#181818;color:#fff;border:1px solid #555;border-radius:8px;padding:11px;font-size:16px}.modal-actions{display:flex;gap:8px;margin-top:10px}.modal-actions button{flex:1;min-height:38px}.err{color:#ff8b8b;font-size:12px;min-height:16px;margin-top:8px}.songitem{display:flex;align-items:center;gap:10px;width:100%;background:#383838;color:#fff;margin:5px 0;padding:7px 8px;min-height:42px;font-size:13px}.song-actions{display:flex;gap:5px}.songitem-title{flex:1;min-width:0;text-align:left;overflow-wrap:anywhere}.song-load{flex:none;min-width:44px;min-height:34px;padding:7px}.queue-heading{color:#ed8627;font-weight:bold;margin:12px 0 6px;font-size:12px}.control{margin:14px 0}.control label{display:flex;justify-content:space-between;color:#ddd;font-size:12px;margin-bottom:7px}.control input{width:100%;min-height:28px;accent-color:#ed8627}.empty{color:#aaa;font-size:13px;padding:12px 2px}.modal .row{display:flex;gap:8px;align-items:center}.login-modal .row{flex-direction:column;align-items:stretch}@media(max-width:600px){main{padding:10px 12px}.song{margin-bottom:12px;font-size:12px}.previous,.next,.current{font-size:clamp(28px,8vw,44px);margin:8px 0;line-height:1.22}.beat-rail{margin-bottom:10px}.status{font-size:10px;margin-top:8px}.toolbar{gap:7px}.toolbar button{width:40px;height:36px}.modal{padding:14px;border-radius:13px}.songitem{flex-wrap:wrap;gap:6px}.songitem-title{flex-basis:100%}.control{margin:12px 0}.control input{min-height:32px}}
button,input,select,textarea{font-family:inherit}
.theme-toggle{position:fixed;top:max(10px,env(safe-area-inset-top));right:max(10px,env(safe-area-inset-right));z-index:6}
:root[data-theme="light"]{color-scheme:light}
:root[data-theme="light"],:root[data-theme="light"] body{background:#f2f4f7;color:#202832}
:root[data-theme="light"] :is(.current,.next,.previous,.control label){color:#202832}
:root[data-theme="light"] :is(.song,.status,.empty){color:#49596a}
:root[data-theme="light"] :is(.modal,.field,.songitem,.close-btn,.icon-btn,.secondary){background:#fff;color:#202832;border-color:#bcc8d4}
:root[data-theme="light"] :is(.modal h3,.queue-heading,.word-highlight){color:#a84b0b}
:root[data-theme="light"] :is(.progress,.beat-rail span:not(.beat-active)){background:#b4bec9}
:root[data-theme="light"] .err{color:#9b2424}
.steppers{display:grid;grid-template-columns:repeat(auto-fit,minmax(155px,1fr));gap:12px;text-align:center}
.steppers small{font-size:11px;font-weight:bold;letter-spacing:.05em}
.stepper{display:grid;grid-template-columns:38px 1fr 38px;align-items:center;gap:4px;margin-top:6px}
.stepper button{width:38px;height:38px;padding:0;font-size:21px;border-radius:50%;touch-action:manipulation}
.stepper :disabled{opacity:.35}
.stepper input,.stepper strong{width:100%;min-width:0;text-align:center;color:inherit;font:700 16px var(--app-font,sans-serif)}
.stepper input{background:transparent;border:0;padding:8px 0}
#webNotice{position:fixed;z-index:25;bottom:calc(78px + env(safe-area-inset-bottom));left:50%;transform:translate(-50%,6px);max-width:min(90vw,480px);width:max-content;border-radius:10px;padding:11px 16px;background:#303238;color:white;box-shadow:0 5px 20px #0004;font-size:14px;overflow-wrap:anywhere;pointer-events:none;opacity:0}
#webNotice.visible{opacity:1;transform:translate(-50%,0)}
#webNotice.success{background:#155438;color:#ecfff5;border:1px solid #36b878}
@media(prefers-reduced-motion:no-preference){#webNotice{transition:opacity 170ms ease,transform 170ms ease}}
#loginModal .login-modal{width:min(344px,100%);padding:12px}
#loginModal .modal-head{margin-bottom:8px}
#loginModal .modal-actions{margin-top:8px}
#loginModal .field{padding:8px 10px}
#loginError:empty,.login-modal:has(#approvalStatus:not([hidden])) :is(.row,#loginBtn){display:none}
#approvalStatus{text-align:center;font-size:13px;line-height:1.35}
#approvalStatus strong{display:block;font-size:22px;letter-spacing:.16em;margin:2px 0}
#loginModal button:disabled{opacity:.55;cursor:wait}
#queue .songitem{overflow-wrap:anywhere}
#libraryResults .songitem{display:block;padding:0;border-radius:8px}
#libraryResults .songitem:has([aria-expanded="true"]){box-shadow:inset 0 0 0 1px #ed8627}
#libraryResults .songitem-title{background:none;color:inherit;width:100%;border:none;font:inherit;text-align:left;display:flex;align-items:center;justify-content:space-between;gap:10px;min-height:44px;padding:9px 12px;cursor:pointer}

#libraryResults .songitem-title::after{content:"";flex:none;width:6px;height:6px;border:solid currentColor;border-width:0 2px 2px 0;transform:rotate(45deg)}
#libraryResults .songitem-title[aria-expanded="true"]::after{transform:rotate(225deg)}
#libraryResults .song-actions{padding:0 12px 10px}
#libraryResults .song-expand{display:grid;grid-template-rows:0fr;opacity:0}
#libraryResults .song-expand>div{min-height:0;overflow:hidden}
#libraryResults [aria-expanded="true"]+.song-expand{grid-template-rows:1fr;opacity:1}
#queueModal .modal,#libraryModal .modal{box-sizing:border-box;width:min(480px,100%);height:min(760px,86dvh,100%);display:flex;flex-direction:column;overflow:hidden}
#libraryModal .modal-head,#librarySearch{flex:none}
#queue,#libraryResults{flex:1;min-height:0;overflow:auto;overscroll-behavior:contain;scrollbar-gutter:stable}
#libraryError{max-height:25%;overflow:auto}
.upcoming-songs{position:fixed;top:max(10px,env(safe-area-inset-top));left:calc(max(10px,env(safe-area-inset-left)) + clamp(36px,8vw,56px) + 10px);right:calc(max(10px,env(safe-area-inset-right)) + 60px);min-height:clamp(36px,8vw,56px);display:flex;align-items:center;gap:10px;text-align:left;font-size:clamp(12px,1.6vw,16px);line-height:1.4}
.upcoming-songs div{overflow:hidden;white-space:nowrap;text-overflow:ellipsis}
.upcoming-songs b{color:#ed8627;margin-right:.5em}
:root[data-theme="light"] .upcoming-songs b{color:#a84b0b}
#openQueue{flex:none;display:inline-flex;align-items:center;justify-content:center;gap:5px;min-height:40px;padding:0 10px;font:inherit;font-weight:700; border-color:#ed8627}
#songCount{font-variant-numeric:tabular-nums}
:root[data-theme="light"] #openQueue{border-color:#a84b0b}

.player-dock[data-state="playing"]{--dock-start:#0d4b30;--dock-end:#113025;--glow:#0b6b3c44}
.player-dock[data-state="stopped"]{--dock-start:#5b1c21;--dock-end:#30181d;--glow:#8e202b44}
:root[data-theme="light"] .player-dock[data-state="playing"]{--dock-start:#e4f0e9;--dock-end:#e4f0e9;--glow:transparent}
:root[data-theme="light"] .player-dock[data-state="stopped"]{--dock-start:#f4e8e8;--dock-end:#f4e8e8;--glow:transparent}
:root .player-dock[data-state]{background:linear-gradient(105deg,var(--dock-start),var(--dock-end));box-shadow:0 -8px 28px var(--glow)}
.player-dock .toolbar{display:flex}
.player-dock :is(.toolbar,.login-trigger){grid-area:1/1}
.player-dock:not(.unlocked) .toolbar,.player-dock.unlocked .login-trigger{visibility:hidden;opacity:0;pointer-events:none}
@media(prefers-reduced-motion:no-preference){
  .modal-backdrop{transition:opacity 160ms ease,visibility 0s linear 160ms}
  .modal-backdrop.open{transition-delay:0s}
  .modal-backdrop .modal{transform:translateY(12px) scale(.975);transition:transform 160ms ease-in}
  .modal-backdrop.open .modal{transform:none;transition:transform 210ms cubic-bezier(.2,.8,.2,1)}
  .player-dock{transition:box-shadow 240ms ease}
  .player-dock :is(.toolbar,.login-trigger){transition:opacity 160ms,transform 180ms,visibility 160ms}
  .player-dock:not(.unlocked) .toolbar,.player-dock.unlocked .login-trigger{transform:translateY(6px)}
  .player-dock button{transition:background-color 220ms,border-color 220ms,color 220ms,transform 120ms}
  button:active:not(:disabled){scale:.96}
  #libraryResults .songitem-title::after{transition:transform 180ms ease}
  #libraryResults .songitem{transition:box-shadow 180ms ease}
  #libraryResults .song-expand{transition:grid-template-rows 200ms ease-in-out,opacity 180ms ease}
  #approvalStatus,.login-modal .row,#loginBtn,#loginError{transition:opacity 150ms}
  #approvalStatus[hidden],.login-modal:has(#approvalStatus:not([hidden])) :is(.row,#loginBtn),#loginError:empty{opacity:0}
  @starting-style{#approvalStatus,.login-modal .row,#loginBtn,#loginError{opacity:0}}
}
</style></head><body><header class="upcoming-songs"><button id="openQueue" type="button" class="icon-btn" aria-haspopup="dialog" aria-controls="queueModal" title="Queue" aria-label="Queue"><svg aria-hidden="true" width="22" height="22" viewBox="0 0 24 24" fill="currentColor" style="vertical-align:middle"><path d="M3 5h13v2H3zm0 5h13v2H3zm0 5h7v2H3zm15-6h5v3h-3v6a3.5 3.5 0 1 1-2-3.16z"/></svg><span id="songCount">0</span></button><div id="upcomingTitle" hidden><b id="nextLabel">Next</b><span id="nextTitle"></span></div></header><img class="remote-logo" src="/logo.png" width="56" height="56" alt="GNSynth"><main><div id="song" class="song">Waiting for a song…</div><div id="beatRail" class="beat-rail"></div><div id="current" class="current">Waiting for lyrics</div><div id="upcoming" class="next"></div><div id="status" class="status">Connecting…</div>
<button id="themeToggle" class="icon-btn theme-toggle" type="button" aria-label="Switch to light theme" title="Switch to light theme">&#9728;</button><div id="webNotice" role="status" aria-live="polite"></div><footer class="player-dock" id="playerDock"><div class="progress"><div id="bar" class="bar"></div></div><button id="openLogin" class="login-trigger">(CONTROL)</button><div class="toolbar" id="toolbar"><button id="play" class="icon-btn" title="Play" aria-label="Play">▶</button><button id="stop" class="icon-btn" title="Stop" aria-label="Stop">■</button><button id="openLibrary" class="icon-btn" title="Song library" aria-label="Song library">♫</button><button id="openSettings" class="icon-btn" title="Playback settings" aria-label="Playback settings">⚙</button></div></footer>
<div class="modal-backdrop" id="loginModal" role="dialog" aria-modal="true" aria-labelledby="loginTitle"><section class="modal login-modal"><div class="modal-head"><h3 id="loginTitle">REMOTE CONTROL LOGIN</h3><button id="closeLogin" class="close-btn" type="button" aria-label="Close">×</button></div><div class="row"><input id="password" class="field" type="password" aria-label="Web control password" placeholder="Password" autocomplete="current-password"></div>
<div id="approvalStatus" role="status" hidden></div>
<div class="modal-actions"><button id="loginBtn">UNLOCK</button><button id="requestBtn" class="secondary">REQUEST</button></div>
<div id="loginError" role="alert" class="err"></div></section></div>
<div class="modal-backdrop" id="queueModal" role="dialog" aria-modal="true" aria-labelledby="queueTitle"><section class="modal"><div class="modal-head"><h3 id="queueTitle">QUEUE</h3><button class="close-btn" data-close="queueModal" aria-label="Close">×</button></div><div id="queue"><div class="empty">Loading queue…</div></div><div id="queueError" class="err"></div></section></div>
<div class="modal-backdrop" id="libraryModal" role="dialog" aria-modal="true" aria-labelledby="libraryTitle"><section class="modal"><div class="modal-head"><h3 id="libraryTitle">SONG LIBRARY</h3><button class="close-btn" data-close="libraryModal" aria-label="Close">×</button></div><input id="librarySearch" class="field" type="search" placeholder="Search song number or title" autocomplete="off"><div id="libraryResults"><div class="empty">Loading song library…</div></div><div id="libraryError" class="err"></div></section></div>
<div class="modal-backdrop" id="settingsModal" role="dialog" aria-modal="true" aria-labelledby="settingsTitle"><section class="modal"><div class="modal-head"><h3 id="settingsTitle">PLAYBACK CONTROLS</h3><button class="close-btn" data-close="settingsModal" aria-label="Close">×</button></div>
<div class="control"><label><span>SEEK</span><b id="seekVal">0:00 / 0:00</b></label><input id="seek" type="range" min="0" max="1" step="0.1" value="0"></div>
<div class="steppers">
<div><small>TEMPO (BPM)</small><div class="stepper">
<button id="tempoDown" class="icon-btn" aria-label="Decrease tempo">?</button>
<input id="tempo" aria-label="Tempo in BPM" type="text" inputmode="numeric" maxlength="3" value="120">
<button id="tempoUp" class="icon-btn" aria-label="Increase tempo">+</button>
</div></div>
<div><small>KEY</small><div class="stepper">
<button id="transposeDown" class="icon-btn" aria-label="Transpose down">?</button>
<strong id="keyLabel">?</strong>
<button id="transposeUp" class="icon-btn" aria-label="Transpose up">+</button>
</div></div>
</div>
<div class="control"><label><span>MASTER VOLUME</span><b id="volumeVal">200%</b></label><input id="volume" type="range" min="0" max="300" step="1" value="200"></div>
<div class="control"><label><span>OUTPUT GAIN</span><b id="gainVal">0.0 dB</b></label><input id="gain" type="range" min="-12" max="12" step="0.5" value="0"></div><div id="controlError" class="err"></div></section></div></main>
<script>
function readTab(key) {
  try { return sessionStorage.getItem(key) || ''; } catch { return ''; }
}
function saveTab(key, value) {
  try {
    if (value) sessionStorage.setItem(key, value);
    else sessionStorage.removeItem(key);
  } catch {}
}
let noticeTimer;
function notice(message, success = false) {
  const banner = $('webNotice');
  clearTimeout(noticeTimer);
  banner.textContent = message;
  banner.classList.toggle('success', success);
  banner.classList.add('visible');
  noticeTimer = setTimeout(() => banner.classList.remove('visible'), 2800);
}
let token=readTab('gnsynth.webSession');let lineCache='';let wordNodes=[];let beatCount=0;let lyricOrder='';const $=id=>document.getElementById(id);const modals=['loginModal','queueModal','libraryModal','settingsModal'];function showModal(id){$(id).classList.add('open');}function hideModal(id){if(id==='loginModal') cancelAccess();$(id).classList.remove('open');}function closeModals(){modals.forEach(hideModal);}async function control(action,value){if(!token)return false;try{const payload=(action==='load'||action==='queue'||action==='play_song')?{action,path:value}:typeof value==='undefined'?{action}:{action,value};const r=await fetch('/api/control',{method:'POST',headers:{'Content-Type':'application/json','Authorization':'Bearer '+token},body:JSON.stringify(payload)});if(!r.ok){const message=await r.text();const error=message||'Control request failed.';$('controlError').textContent=error;$('queueError').textContent=error;$('libraryError').textContent=error;if(r.status===401)logout();return false;}return true;}catch(e){const message=String(e.message||e);$('controlError').textContent=message;$('queueError').textContent=message;$('libraryError').textContent=message;return false;}}
function setTheme(light) {
  document.documentElement.dataset.theme = light ? 'light' : 'dark';
  const button = $('themeToggle');
  button.textContent = String.fromCodePoint(light ? 0x263e : 0x2600);
  button.title = light ? 'Switch to dark theme' : 'Switch to light theme';
  button.setAttribute('aria-label', button.title);
  try { localStorage.setItem('gnsynth-remote-theme', light ? 'light' : 'dark'); } catch {}
}
try { setTheme(localStorage.getItem('gnsynth-remote-theme') === 'light'); } catch { setTheme(false); }
$('themeToggle').onclick = () => setTheme(document.documentElement.dataset.theme !== 'light');
let queueAfterLogin = false;
function openLogin(forQueue = false){queueAfterLogin = forQueue;$('loginError').textContent='';$('loginModal').classList.add('open');$('password').focus();}
function logout() {
  token = '';
  saveTab('gnsynth.webSession', '');
  saveTab('gnsynth.librarySearch', '');
  clearTimeout(librarySearchTimer);
  librarySongs = [];
  recentLibrarySongs = [];
  libraryQuery = $('librarySearch').value = '';
  $('libraryResults').replaceChildren();
  $('queue').replaceChildren();
  delete $('queue').dataset.contents;
  $('playerDock').classList.remove('unlocked');
  closeModals();
  notice('Web controls signed out');
}
$('openLogin').onclick=()=>openLogin();$('closeLogin').onclick=()=>hideModal('loginModal');document.querySelectorAll('[data-close]').forEach(b=>b.onclick=()=>hideModal(b.dataset.close));modals.forEach(id=>$(id).onclick=e=>{if(e.target===$(id))hideModal(id);});document.addEventListener('keydown',e=>{if(e.key==='Escape')closeModals();});
function finishLogin(session) {
    const requestedQueue = queueAfterLogin && $('loginModal').classList.contains('open');
    token = session;
    saveTab('gnsynth.webSession', session);
    hideModal('loginModal');
    $('playerDock').classList.add('unlocked');
    $('password').value = '';
    if (requestedQueue) showQueue();
}
let approval = null;
async function accessCall(action, id) {
  const response = await fetch('/api/access/' + action, {
    method: 'POST', headers: {'X-GNSynth-Request': id}, cache: 'no-store',
    keepalive: action === 'cancel', signal: AbortSignal.timeout(10000)
  });
  const data = await response.json();
  if (!response.ok || data.error) throw Error(data.error || 'Request failed');
  return data;
}
function resetAccess() {
  approval = null;
  $('approvalStatus').hidden = true;
  $('requestBtn').textContent = 'REQUEST';
  $('password').disabled = $('loginBtn').disabled = false;
}
function cancelAccess() {
  if (!approval) return;
  const id = approval.id;
  resetAccess();
  if (id) void accessCall('cancel', id).catch(() => {});
}
window.addEventListener('pagehide', cancelAccess);
$('requestBtn').onclick = async () => {
  if (approval) return cancelAccess();
  const current = {};
  approval = current;
  $('loginError').textContent = '';
  $('password').disabled = $('loginBtn').disabled = true;
  $('requestBtn').textContent = 'CANCEL';
  const status = $('approvalStatus');
  status.hidden = false;
  status.textContent = 'Sending request?';
  try {
    const request = await accessCall('request', 'new');
    if (!request.id || !request.code) throw Error('Approval unavailable');
    current.id = request.id;
    if (approval !== current) {
      void accessCall('cancel', current.id).catch(() => {});
      return;
    }
    const code = document.createElement('strong');
    code.textContent = request.code;
    status.replaceChildren('Waiting for approval in GNSynth', code, 'Match this code in the app.');
    while (approval === current) {
      await new Promise(resolve => setTimeout(resolve, 1000));
      if (approval !== current) return;
      const result = await accessCall('status', current.id);
      if (approval !== current) return;
      if (result.token) {
        resetAccess();
        finishLogin(result.token);
        return;
      }
      if (!result.pending) throw Error('Approval unavailable');
    }
  } catch (error) {
    if (approval !== current) return;
    cancelAccess();
    $('loginError').textContent = String(error.message || error);
  }
};
$('loginBtn').onclick = async () => {
  const button = $('loginBtn');
  if (button.disabled) return;
  button.disabled = true;
  $('requestBtn').disabled = true;
  button.textContent = 'Checking?';
  $('loginError').textContent = '';
  try {
    const response = await fetch('/api/login', {
      method: 'POST', headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({password: $('password').value})
    });
    const data = await response.json();
    if (!response.ok || !data.token) throw Error(data.error || 'Login failed');
    finishLogin(data.token);
  } catch (error) {
    $('loginError').textContent = String(error.message || error);
  } finally {
    button.disabled = false;
    $('requestBtn').disabled = false;
    button.textContent = 'UNLOCK';
  }
};
$('password').onkeydown = event => { if (event.key === 'Enter') $('loginBtn').click(); };
function songRow(song, modal, label) {
  const row = document.createElement('div');
  row.className = 'songitem';
  const title = document.createElement('button');
  title.type = 'button';
  const panel = document.createElement('div');
  panel.className = 'song-expand';
  const clip = document.createElement('div');
  panel.append(clip);
  function expand(open) {
    title.setAttribute('aria-expanded', String(open));
    panel.inert = !open;
  }
  expand(false);
  title.onclick = () => {
    const previous = $('libraryResults').querySelector('[aria-expanded="true"]');
    if (previous && previous !== title) {
      previous.setAttribute('aria-expanded', 'false');
      previous.nextElementSibling.inert = true;
    }
    expand(previous !== title);
  };
  title.className = 'songitem-title';
  title.textContent = label;
  const actions = document.createElement('div');
  actions.className = 'song-actions';
  const buttons = [['play_song', 'Play'], ['queue', 'Add to Queue']];
  for (const [action, text] of buttons) {
    const button = document.createElement('button');
    button.className = action === 'play_song' ? 'song-load' : 'song-load secondary';
    button.type = 'button';
    button.textContent = text;
    button.setAttribute('aria-label', text + ' ' + song.title);
    button.onclick = async () => {
      for (const item of actions.children) item.disabled = true;
      $('queueError').textContent = '';
      $('libraryError').textContent = '';
      try {
        const session = token;
        if (!await control(action, song.path) || session !== token) return;
        hideModal(modal);
        if (action === 'queue') notice('? Added to Queue ? ' + song.title, true);
      } finally {
        for (const item of actions.children) item.disabled = false;
      }
    };
    actions.append(button);
  }
  clip.append(actions);
  row.append(title, panel);
  return row;
}
let queueLoading = false;
async function loadQueue() {
  if (!token || queueLoading || !$('queueModal').classList.contains('open')) return;
  const session = token;
  queueLoading = true;
  try {
    const response = await fetch('/api/queue', {headers: {Authorization: 'Bearer ' + session}});
    if (session !== token) return;
    if (response.status === 401) return logout();
    if (!response.ok) throw Error('Could not load queue');
    const titles = await response.json();
    if (session !== token) return;
    const root = $('queue');
    $('queueError').textContent = '';
    if (root.dataset.contents === JSON.stringify(titles)) return;
    root.dataset.contents = JSON.stringify(titles);
    root.replaceChildren();
    if (!titles.length) root.innerHTML = '<div class="empty">Queue is empty</div>';
    titles.forEach((title, index) => {
      const row = document.createElement('div');
      row.className = 'songitem';
      row.textContent = (index + 1) + '. ' + title;
      root.append(row);
    });
  } catch (error) {
    if (session === token) $('queueError').textContent = 'Could not load queue';
  } finally {
    queueLoading = false;
  }
}
setInterval(loadQueue, 1500);
let librarySongs = [];
let recentLibrarySongs = [];
$('librarySearch').value = token ? readTab('gnsynth.librarySearch') : '';
let libraryQuery = $('librarySearch').value.trim();
let librarySearchTimer;
function renderLibrary() {
  const root = $('libraryResults');
  root.replaceChildren();
  const query = libraryQuery.toLowerCase();
  const matches = query ? librarySongs.filter(song =>
    (String(song.number || '') + ' ' + song.title).toLowerCase().includes(query)
  ).slice(0, 300) : recentLibrarySongs;
  if (!matches.length) {
    const message = document.createElement('div');
    message.className = 'empty';
    message.textContent = query ? 'No matching songs.' : 'No recently played songs.';
    root.append(message);
    return;
  }
  if (!query) {
    const heading = document.createElement('div');
    heading.className = 'empty';
    heading.textContent = 'Recently played';
    root.append(heading);
  }
  for (const song of matches) {
    const label = (song.number ? song.number + ' - ' : '') + song.title;
    root.append(songRow(song, 'libraryModal', label));
  }
}
async function loadLibrary() {
  const session = token;
  if (!session) return;
  $('libraryError').textContent = '';
  try {
    const headers = {'Authorization': 'Bearer ' + session};
    const [library, recent] = await Promise.all([
      fetch('/api/library', {headers}),
      fetch('/api/recent-songs', {headers})
    ]);
    if (session !== token) return;
    if (library.status === 401 || recent.status === 401) return logout();
    if (!library.ok || !recent.ok) throw Error('Could not load song library');
    const [songs, recentSongs] = await Promise.all([library.json(), recent.json()]);
    if (session !== token) return;
    librarySongs = songs;
    recentLibrarySongs = recentSongs;
    if ($('librarySearch').value.trim() === libraryQuery) renderLibrary();
  } catch (error) {
    if (session === token) $('libraryError').textContent = String(error.message || error);
  }
}
$('librarySearch').addEventListener('input', () => {
  clearTimeout(librarySearchTimer);
  saveTab('gnsynth.librarySearch', $('librarySearch').value);
  const query = $('librarySearch').value.trim();
  if (!query) {
    libraryQuery = '';
    renderLibrary();
    return;
  }
  $('libraryResults').innerHTML = '<div class="empty">Searching...</div>';
  librarySearchTimer = setTimeout(() => {
    libraryQuery = query;
    renderLibrary();
  }, 500);
});
$('openLibrary').onclick = () => {
  clearTimeout(librarySearchTimer);
  libraryQuery = $('librarySearch').value.trim();
  $('libraryResults').innerHTML = '<div class="empty">Loading songs...</div>';
  showModal('libraryModal');
  loadLibrary();
};
function showQueue() {
  if (!token) return openLogin(true);
  showModal('queueModal');
  loadQueue();
}
$('openQueue').onclick = showQueue;
$('openSettings').onclick=()=>showModal('settingsModal');$('play').onclick=()=>control('play');$('stop').onclick=()=>control('stop');
const sliderDefs = [['volume','volumeVal','%','volume',0], ['gain','gainVal',' dB','gain',1]];
const dragging = new Set();
const pendingSliders = new Map();
function showSliderValue(id, label, suffix, decimals) {
  $(label).textContent = Number($(id).value).toFixed(decimals) + suffix;
}
function bindSlider(id, showValue, commit) {
  const slider = $(id);
  const submit = queueControl(id, commit);
  slider.style.touchAction = 'none';
  slider.onpointerdown = () => dragging.add(id);
  slider.onpointerup = slider.onpointercancel = slider.onlostpointercapture = () => dragging.delete(id);
  slider.oninput = showValue;
  slider.onchange = () => submit(slider.valueAsNumber);
}
function queueControl(id, commit) {
  let queued = Promise.resolve();
  return value => {
    const request = {value, expires: Infinity};
    pendingSliders.set(id, request);
    queued = queued.then(async () => {
      if (pendingSliders.get(id) !== request) return;
      if (await commit(request.value)) request.expires = performance.now() + 1500;
      else if (pendingSliders.get(id) === request) pendingSliders.delete(id);
    });
  };
}
const tempoInput = $('tempo');
let bpm = 120, semitones = 0;
const sendTempo = queueControl('tempo', value => control('tempo', value));
const sendKey = queueControl('transpose', value => control('transpose', value));
function changeTempo(value) {
  const next = Math.max(30, Math.min(300, value));
  tempoInput.value = String(next);
  if (next === bpm) return;
  bpm = next;
  sendTempo(next);
}
tempoInput.oninput = () => { tempoInput.value = tempoInput.value.replace(/[^0-9]/g, ''); };
tempoInput.onkeydown = event => { if (event.key === 'Enter') tempoInput.blur(); };
tempoInput.onblur = () => {
  if (!tempoInput.value || Number(tempoInput.value) === bpm) tempoInput.value = String(bpm);
  else changeTempo(Number(tempoInput.value));
};
function showKey(label, enabled) {
  $('keyLabel').textContent = label || (semitones ? (semitones > 0 ? '+' : '') + semitones + ' st' : '?');
  $('transposeDown').disabled = !enabled || semitones <= -12;
  $('transposeUp').disabled = !enabled || semitones >= 12;
}
for (const [suffix, delta] of [['Down', -1], ['Up', 1]]) {
  $('tempo' + suffix).onclick = () => changeTempo(bpm + delta);
  $('transpose' + suffix).onclick = () => {
    semitones += delta;
    showKey('', true);
    sendKey(semitones);
  };
}
function syncSteppers(c) {
  tempoInput.disabled = $('tempoDown').disabled = $('tempoUp').disabled = !c.canTempo;
  if (document.activeElement !== tempoInput && canRefreshSlider('tempo', Math.round(c.tempo), 0)) {
    bpm = Math.round(c.tempo);
    tempoInput.value = String(bpm);
  }
  if (canRefreshSlider('transpose', c.transpose, 0)) {
    semitones = c.transpose;
    showKey(c.keyLabel, c.canTranspose);
  }
}
function canRefreshSlider(id, actual, tolerance) {
  if (dragging.has(id)) return false;
  const request = pendingSliders.get(id);
  if (!request) return true;
  if (request.expires === Infinity) return false;
  if (Math.abs(actual - request.value) > tolerance && performance.now() < request.expires) return false;
  pendingSliders.delete(id);
  return true;
}
for (const [id, label, suffix, action, decimals] of sliderDefs) {
  bindSlider(id, () => showSliderValue(id, label, suffix, decimals), value => control(action, value));
}
function fmt(v){v=Math.max(0,Math.floor(v||0));return Math.floor(v/60)+':'+String(v%60).padStart(2,'0');}
bindSlider('seek', () => {
  $('seekVal').textContent = fmt($('seek').valueAsNumber) + ' / ' + fmt(Number($('seek').max));
}, value => control('seek', value));
function renderLine(line,index){if(line!==lineCache){$('current').replaceChildren();wordNodes=[];line.split(/(\s+)/).forEach(t=>{if(!t.trim()){$('current').append(document.createTextNode(t));return;}const n=document.createElement('span');n.textContent=t;$('current').append(n);wordNodes.push(n);});lineCache=line;}wordNodes.forEach((n,i)=>n.classList.toggle('word-highlight',index!=null&&i===index));}
function beat(s){const rail=$('beatRail'),count=Math.max(1,Math.min(12,s.beatsPerBar||4));if(count!==beatCount){rail.replaceChildren();beatCount=count;for(let i=0;i<count;i++)rail.append(document.createElement('span'));}const active=s.playing?((Math.max(1,s.currentBeat||1)-1)%count):-1;[...rail.children].forEach((n,i)=>n.classList.toggle('beat-active',i===active));}
let upcomingTimer, previousNext, previousLater;
function showUpcoming([next = '', later = ''] = [], count = 0, playlist = false) {
  if (!next) count = 0;
  const badge = $('openQueue');
  const description = (playlist ? 'Open queue, playlist' : 'Open queue') + ': ' + count + (count === 1 ? ' song' : ' songs');
  if (badge.title !== description) {
    $('songCount').textContent = String(count);
    badge.title = description;
    badge.setAttribute('aria-label', description);
  }
  if (next === previousNext && later === previousLater) return;
  previousNext = next;
  previousLater = later;
  clearInterval(upcomingTimer);
  let showingLater = false;
  function render() {
    $('upcomingTitle').hidden = !next;
    $('nextLabel').textContent = showingLater ? 'Later' : 'Next';
    $('nextTitle').textContent = showingLater ? later : next;
  }
  render();
  if (next && later) {
    upcomingTimer = setInterval(() => {
      showingLater = !showingLater;
      render();
    }, 5000);
  }
}
async function refresh(){try{
  const session = token;
  const headers = session ? {Authorization: 'Bearer ' + session} : {};
  const r = await fetch('/api/state', {cache:'no-store', headers});
  const s = await r.json();
  if (session && session === token) {
    if (s.authorized === false) logout();
    else if (s.authorized === true && !$('playerDock').classList.contains('unlocked')) finishLogin(session);
  }
  const playback=s.playing?'playing':'stopped';if($('playerDock').dataset.state!==playback)$('playerDock').dataset.state=playback;showUpcoming(s.upcomingSongs, s.songCount, s.playlistMode);if(s.fontFamily)document.documentElement.style.setProperty('--app-font',s.fontFamily);$('song').textContent=s.songTitle||'No song loaded';beat(s);$('upcoming').textContent=(s.nextLine||'').toUpperCase();renderLine((s.currentLine||'Get ready…').toUpperCase(),s.currentWordIndex);const order=(Math.max(1,s.currentLineNumber||1)%2===1)?'current-first':'upcoming-first';if(order!==lyricOrder){const anchor=$('status');if(order==='current-first'){anchor.before($('current'));anchor.before($('upcoming'));}else{anchor.before($('upcoming'));anchor.before($('current'));}lyricOrder=order;}$('status').textContent=s.playing?'● PLAYING':'○ STOPPED';$('bar').style.width=(s.totalTicks?Math.min(100,s.currentTick/s.totalTicks*100):0)+'%';const duration=Number(s.totalSeconds||0),position=Number(s.currentSeconds||0);if(canRefreshSlider('seek',position,0.25)){$('seek').max=String(Math.max(1,duration));$('seek').value=String(Math.min(position,duration||1));$('seekVal').textContent=fmt(position)+' / '+fmt(duration);}if(s.controls){const c=s.controls;syncSteppers(c);const values={volume:Number(c.volume),gain:Number(c.gain)};sliderDefs.forEach(([id,label,suffix,action,decimals])=>{if(canRefreshSlider(id,values[id],0.01)){if(Number.isFinite(values[id]))$(id).value=String(values[id]);showSliderValue(id,label,suffix,decimals);}});}}catch(e){delete $('playerDock').dataset.state;$('status').textContent='Connection lost · retrying…';}finally{setTimeout(refresh,150);}}refresh();
</script></body></html>"##;

fn derive_web_password(password: &str, salt: &[u8; 16]) -> String {
    let mut output = [0u8; 32];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, 180_000, &mut output);
    output.iter().map(|b| format!("{:02x}", b)).collect()
}
fn verify_web_login(
    password: &str,
    db: &Mutex<Connection>,
    sessions: &Arc<Mutex<HashMap<String, Instant>>>,
) -> Result<String, u16> {
    let credentials = |conn: &Connection| -> rusqlite::Result<(String, String)> {
        conn.query_row(
            "SELECT s.value, h.value FROM app_text_settings s, app_text_settings h
             WHERE s.key='web_password_salt' AND h.key='web_password_hash'",
            [], |row| Ok((row.get(0)?, row.get(1)?)),
        )
    };
    let stored = {
        let conn = db.lock().map_err(|_| 500u16)?;
        credentials(&conn).map_err(|_| 500u16)?
    };
    let salt = decode_hex_16(&stored.0).ok_or(500u16)?;
    if derive_web_password(password, &salt) != stored.1 {
        return Err(401);
    }
    // A password change during verification must invalidate this attempt too.
    let conn = db.lock().map_err(|_| 500u16)?;
    if credentials(&conn).map_err(|_| 500u16)? != stored {
        return Err(401);
    }
    create_web_session(sessions).map_err(|_| 500)
}

fn respond_login(request: tiny_http::Request, result: Result<String, u16>) {
    let (status, body) = match result {
        Ok(token) => (200, json!({"ok":true,"token":token})),
        Err(401) => (401, json!({"error":"Incorrect password"})),
        Err(429) => (429, json!({"error":"Login busy. Try again shortly."})),
        Err(_) => (500, json!({"error":"Login unavailable"})),
    };
    let response = Response::from_string(body.to_string()).with_status_code(status as u16)
        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
        .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
        .with_header(Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap());
    let _ = request.respond(response);
}

fn decode_hex_16(value: &str) -> Option<[u8; 16]> {
    if value.len()!=32 { return None; } let mut out=[0u8;16];
    for i in 0..16 { out[i]=u8::from_str_radix(&value[i*2..i*2+2],16).ok()?; } Some(out)
}
fn create_web_session(sessions: &Arc<Mutex<HashMap<String, Instant>>>) -> Result<String,String> {
    let mut bytes=[0u8;32]; OsRng.fill_bytes(&mut bytes);
    let token:String=bytes.iter().map(|b|format!("{:02x}",b)).collect();
    let mut all=sessions.lock().map_err(|_|"Web session lock poisoned")?;
    all.retain(|_,t|t.elapsed()<Duration::from_secs(12*60*60)); all.insert(token.clone(),Instant::now()); Ok(token)
}
fn web_session_valid(sessions:&Arc<Mutex<HashMap<String,Instant>>>,token:&str)->bool {
    sessions.lock().map(|mut all|{all.retain(|_,t|t.elapsed()<Duration::from_secs(12*60*60));all.contains_key(token)}).unwrap_or(false)
}
#[tauri::command]
fn decide_web_access(id: String, approved: bool, state: State<'_, AppState>) -> Result<(), String> {
    state.web_access.lock().map_err(|_| "Web approval unavailable")?
        .decide(&id, approved).map_err(str::to_owned)
}

#[tauri::command]
fn deauthorize_all_web(state: State<'_, AppState>) -> Result<(), String> {
    let mut access = state.web_access.lock().map_err(|_| "Web approval unavailable")?;
    access.clear();
    state.web_sessions.lock().map_err(|_| "Web session lock poisoned")?.clear();
    Ok(())
}

#[tauri::command]
fn change_web_password(new_password:String,state:State<'_,AppState>)->Result<String,String>{
    if new_password.len()<4 || new_password.len()>128{return Err("Password must be between 4 and 128 characters.".into());}
    let mut salt=[0u8;16];OsRng.fill_bytes(&mut salt);let salt_hex:String=salt.iter().map(|b|format!("{:02x}",b)).collect();
    let hash=derive_web_password(&new_password,&salt);let db=state.db.lock().map_err(|_|"Database lock poisoned".to_string())?;
    db.execute("INSERT INTO app_text_settings(key,value) VALUES('web_password_salt',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![salt_hex]).map_err(|e|e.to_string())?;
    db.execute("INSERT INTO app_text_settings(key,value) VALUES('web_password_hash',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![hash]).map_err(|e|e.to_string())?;
    deauthorize_all_web(state.clone())?;
    Ok("Web password changed. All web sessions were signed out.".into())
}

const MIDI_BRIDGE_APK_PATH: &str = "/downloads/gn-midi-bridge.apk";
const MIDI_BRIDGE_WINDOWS_PATH: &str = "/downloads/gn-midi-bridge.exe";

#[tauri::command]
fn generate_lan_qr(url: String, midi_bridge_download: Option<bool>) -> Result<String, String> {
    let url = if midi_bridge_download.unwrap_or(false) {
        format!("{}{}", url.trim_end_matches('/'), MIDI_BRIDGE_APK_PATH)
    } else {
        url
    };
    let code = qrcode::QrCode::new(url.as_bytes()).map_err(|e| format!("Could not create LAN QR code: {}", e))?;
    Ok(code.render::<qrcode::render::svg::Color>().min_dimensions(220, 220).build())
}

const DEFAULT_WEB_FONT: &str = "Inter, \"Segoe UI\", sans-serif";

#[tauri::command]
fn set_lan_controls(controls: LanControls, state: State<'_, AppState>) -> Result<(), String> {
    *state.lan_controls.write().map_err(|_| "LAN controls lock poisoned".to_string())? = controls;
    Ok(())
}

#[tauri::command]
fn set_lan_upcoming(queue: Vec<String>, titles: [String; 2], playlist_count: Option<usize>, state: State<'_, AppState>) -> Result<(), String> {
    *state.lan_upcoming.write().map_err(|_| "LAN queue lock poisoned".to_string())? =
        LanUpcoming { queue, titles, playlist_count };
    Ok(())
}

#[tauri::command]
fn set_lan_font(font: String, state: State<'_, AppState>) -> Result<(), String> {
    let families: HashMap<String, String> =
        serde_json::from_str(include_str!("../../src/appFonts.json")).map_err(|error| error.to_string())?;
    let family = families.get(&font).ok_or("Unknown app font")?;
    *state.lan_font_family.write().map_err(|_| "LAN font lock poisoned".to_string())? = family.clone();
    Ok(())
}

#[tauri::command]
fn start_lan_server(port:u16,state:State<'_,AppState>,app:tauri::AppHandle)->Result<String,String>{
 if !(1024..=65535).contains(&port){return Err("Choose a port between 1024 and 65535.".into());}
 let mut current=state.lan_server_port.lock().map_err(|_|"LAN server state lock poisoned".to_string())?;
 if let Some(existing)=*current{return Ok(format!("LAN server already running: http://{}:{}/",local_ipv4(),existing));}
 let server=Server::http(("0.0.0.0",port)).map_err(|e|format!("Could not start LAN server: {}",e))?;
 let playing = Arc::clone(&state.playing);
 let access = Arc::clone(&state.web_access);
 let upcoming = Arc::clone(&state.lan_upcoming);
 let live=Arc::clone(&state.live);let db=Arc::clone(&state.db);let sessions=Arc::clone(&state.web_sessions);let master_volume=Arc::clone(&state.master_volume);let output_gain_db=Arc::clone(&state.output_gain_db);let controls=Arc::clone(&state.lan_controls);let font_family=Arc::clone(&state.lan_font_family);
 // Keep password hashing off the request loop, with bounded work on mobile.
 let (login_tx, login_rx) = std::sync::mpsc::sync_channel::<tiny_http::Request>(2);
 let login_db = Arc::clone(&db);
 let login_sessions = Arc::clone(&sessions);
 thread::Builder::new().name("lan-login".into()).spawn(move || {
     for mut request in login_rx {
         let mut body = String::new();
         let _ = request.as_reader().take(4096).read_to_string(&mut body);
         let input: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
         let result = input.get("password").and_then(|v| v.as_str()).ok_or(401u16)
             .and_then(|password| verify_web_login(password, &login_db, &login_sessions));
         respond_login(request, result);
     }
 }).map_err(|error| error.to_string())?;
 thread::Builder::new().name("pixel-synth-lan-web".into()).spawn(move||{for mut request in server.incoming_requests(){
  let method=request.method().as_str().to_string();let url=request.url().to_string();
  let mut response=match(method.as_str(),url.as_str()){
   ("GET","/")|("GET","/index.html")=>Response::from_string(LIVE_PAGE).with_header(Header::from_bytes(&b"Content-Type"[..],&b"text/html; charset=utf-8"[..]).unwrap()).with_header(Header::from_bytes(&b"Cache-Control"[..],&b"no-store"[..]).unwrap()),
   ("GET","/fonts/gnsynth.css")=>Response::from_string(include_str!("../../public/fonts/gnsynth.css")).with_header(Header::from_bytes("Content-Type", "text/css; charset=utf-8").unwrap()),
   ("GET", path @ ("/fonts/roboto-condensed.ttf" | "/fonts/nunito.ttf" | "/fonts/lora.ttf" | "/fonts/ibmplexmono.ttf"))=>{
       let font: &[u8] = match path {
           "/fonts/nunito.ttf" => include_bytes!("../../public/fonts/nunito.ttf"),
           "/fonts/lora.ttf" => include_bytes!("../../public/fonts/lora.ttf"),
           "/fonts/ibmplexmono.ttf" => include_bytes!("../../public/fonts/ibmplexmono.ttf"),
           _ => include_bytes!("../../public/fonts/roboto-condensed.ttf"),
       };
       Response::from_data(font.to_vec()).with_header(Header::from_bytes("Content-Type", "font/ttf").unwrap())
   },
   ("GET","/logo.png")=>Response::from_data(include_bytes!("../icons/128x128.png").to_vec()).with_header(Header::from_bytes(&b"Content-Type"[..], &b"image/png"[..]).unwrap()),
   ("GET" | "HEAD", MIDI_BRIDGE_APK_PATH) => {
       Response::from_data(include_bytes!("../resources/gn-midi-bridge.apk").to_vec())
           .with_header(Header::from_bytes("Content-Type", "application/vnd.android.package-archive").unwrap())
           .with_header(Header::from_bytes("Content-Disposition", "attachment; filename=\"gn-midi-bridge.apk\"").unwrap())
           .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
   },
   ("GET" | "HEAD", MIDI_BRIDGE_WINDOWS_PATH) => {
       Response::from_data(include_bytes!("../resources/gn-midi-bridge.exe").to_vec())
           .with_header(Header::from_bytes("Content-Type", "application/octet-stream").unwrap())
           .with_header(Header::from_bytes("Content-Disposition", "attachment; filename=\"GN Midi Bridge.exe\"").unwrap())
           .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
   },
   ("GET","/api/state")=>{
       let authorized = request.headers().iter().find(|h| h.field.equiv("Authorization"))
           .and_then(|h| h.value.as_str().strip_prefix("Bearer "))
           .is_some_and(|token| web_session_valid(&sessions, token));
       let (titles, count, playlist) = upcoming.read().map(|data| (
           data.titles.clone(), data.playlist_count.unwrap_or(data.queue.len()), data.playlist_count.is_some()
       )).unwrap_or_default();
       let snapshot=live.read().ok().map(|v|v.clone()).unwrap_or_default();let panel=controls.read().map(|c|c.clone()).unwrap_or_default();let volume=master_volume.lock().map(|v|*v).unwrap_or(200);let gain=output_gain_db.lock().map(|v|*v).unwrap_or(0.0);let body=serde_json::to_string(&json!({"fontFamily":font_family.read().map(|value|value.clone()).unwrap_or_else(|_|DEFAULT_WEB_FONT.into()),"authorized":authorized,"upcomingSongs":titles,"songCount":count,"playlistMode":playlist,"songTitle":snapshot.song_title,"lyricsAvailable":snapshot.lyrics_available,"playing":snapshot.playing,"currentTick":snapshot.current_tick,"totalTicks":snapshot.total_ticks,"currentSeconds":snapshot.current_seconds,"totalSeconds":snapshot.total_seconds,"currentLine":snapshot.current_line,"nextLine":snapshot.next_line,"currentWord":snapshot.current_word,"currentLineNumber":snapshot.current_line_number,"totalLines":snapshot.total_lines,"detectedTempo":snapshot.detected_tempo,"currentBeat":snapshot.current_beat,"beatsPerBar":snapshot.beats_per_bar,"beatElapsedSeconds":snapshot.beat_elapsed_seconds,"beatDurationSeconds":snapshot.beat_duration_seconds,"currentWordIndex":snapshot.current_word_index,"nextHighlightSeconds":snapshot.next_highlight_seconds,"nextHighlightKind":snapshot.next_highlight_kind,"channelInstruments":snapshot.channel_instruments,"controls":{"tempo":panel.tempo,"transpose":panel.transpose,"keyLabel":panel.key_label,"canTempo":panel.can_tempo,"canTranspose":panel.can_transpose,"volume":volume,"gain":gain}})).unwrap_or_else(|_|"{}".into());Response::from_string(body).with_header(Header::from_bytes("Cache-Control","private, no-store").unwrap()).with_header(Header::from_bytes(&b"Content-Type"[..],&b"application/json; charset=utf-8"[..]).unwrap())},
   ("POST", route @ ("/api/access/request" | "/api/access/status" | "/api/access/cancel")) => {
       let key = request.headers().iter().find(|h| h.field.equiv("X-GNSynth-Request"))
           .map(|h| h.value.as_str()).unwrap_or_default();
       let result = match access.lock() {
           Err(_) => json!({"error":"Web approval unavailable."}),
           Ok(mut access) if route == "/api/access/request" && key == "new" => {
               match access.start() {
                   Err(message) => json!({"error":message}),
                   Ok((id, code)) => {
                       let address = request.remote_addr().map(|addr| addr.ip().to_string()).unwrap_or_default();
                       let event = json!({"action":"request_access","id":id,"code":code,"address":address});
                       if app.emit("lan-control", event).is_err() {
                           access.clear();
                           json!({"error":"Could not reach the app."})
                       } else {
                           json!({"id":id,"code":code})
                       }
                   }
               }
           }
           Ok(mut access) if key.len() == 64 && route != "/api/access/request" => {
               let cancel = route == "/api/access/cancel";
               let result = access.poll(key, cancel, || create_web_session(&sessions));
               if cancel {
                   let _ = app.emit("lan-control", json!({"action":"cancel_access","id":key}));
               }
               result
           }
           _ => json!({"error":"Invalid request."}),
       };
       Response::from_string(result.to_string())
           .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
           .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
   },
   ("POST","/api/login") => {
       use std::sync::mpsc::TrySendError;
       match login_tx.try_send(request) {
           Ok(()) => (),
           Err(TrySendError::Full(req)) => respond_login(req, Err(429)),
           Err(TrySendError::Disconnected(req)) => respond_login(req, Err(500)),
       }
       continue;
   },
   ("GET","/api/library")=>{let token=request.headers().iter().find(|h|h.field.equiv("Authorization")).map(|h|h.value.as_str().trim_start_matches("Bearer ").to_string()).unwrap_or_default();
    if !web_session_valid(&sessions,&token){Response::from_string("Unauthorized").with_status_code(401)}else{let data=db.lock().ok().and_then(|c|{let mut q=c.prepare("SELECT title,path,number FROM library_song_catalog WHERE hidden=0 ORDER BY CASE WHEN number IS NULL THEN 1 ELSE 0 END, number, title COLLATE NOCASE").ok()?;let rows=q.query_map([],|r|Ok(json!({"title":r.get::<_,String>(0)?,"path":r.get::<_,String>(1)?,"number":r.get::<_,Option<String>>(2)?}))).ok()?;rows.collect::<Result<Vec<_>,_>>().ok()}).unwrap_or_default();Response::from_string(serde_json::to_string(&data).unwrap_or_else(|_|"[]".into())).with_header(Header::from_bytes(&b"Content-Type"[..],&b"application/json; charset=utf-8"[..]).unwrap())}},
   ("GET","/api/recent-songs") => {
       let token = request.headers().iter().find(|header| header.field.equiv("Authorization"))
           .map(|header| header.value.as_str().trim_start_matches("Bearer ")).unwrap_or_default();
       if !web_session_valid(&sessions, token) {
           Response::from_string("Unauthorized").with_status_code(401)
       } else {
           match db.lock().ok().and_then(|db| recent_songs(&db).ok()) {
               Some(songs) => Response::from_string(json!(songs).to_string())
                   .with_header(Header::from_bytes("Content-Type", "application/json; charset=utf-8").unwrap())
                   .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()),
               None => Response::from_string("Could not load recently played songs").with_status_code(500),
           }
       }
   },
   ("GET","/api/queue") => {
       let token = request.headers().iter().find(|header| header.field.equiv("Authorization"))
           .map(|header| header.value.as_str().trim_start_matches("Bearer ")).unwrap_or_default();
       if !web_session_valid(&sessions, token) {
           Response::from_string("Unauthorized").with_status_code(401)
       } else {
           match upcoming.read() {
               Ok(data) => Response::from_string(json!(&data.queue).to_string())
                   .with_header(Header::from_bytes("Content-Type", "application/json; charset=utf-8").unwrap())
                   .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap()),
               Err(_) => Response::from_string("Queue unavailable").with_status_code(500),
           }
       }
   },
   ("POST","/api/control")=>{
    let token=request.headers().iter().find(|h|h.field.equiv("Authorization")).map(|h|h.value.as_str().trim_start_matches("Bearer ").to_string()).unwrap_or_default();
    if !web_session_valid(&sessions,&token){Response::from_string("Unauthorized").with_status_code(401)}else{
      let mut body=String::new();
      let _=request.as_reader().read_to_string(&mut body);
      match serde_json::from_str::<serde_json::Value>(&body) {
        Err(_) => Response::from_string("Invalid JSON control payload").with_status_code(400),
        Ok(mut v) => {
          let action=v.get("action").and_then(|x|x.as_str()).unwrap_or("").to_string();
          let number=v.get("value").and_then(|x|x.as_f64());
          let path_value=v.get("path").and_then(|x|x.as_str()).or_else(||v.get("value").and_then(|x|x.as_str())).filter(|p|!p.trim().is_empty()).map(str::to_owned);
          let song_action = matches!(action.as_str(), "load" | "queue" | "play_song");
          let validation_error = if song_action {
            path_value.as_deref().ok_or_else(|| "Missing song path".to_string())
              .and_then(resolve_midi_path)
              .and_then(|resolved| {
                let file = fs::File::open(&resolved)
                  .map_err(|error| format!("Could not open song on the host: {}", error))?;
                if file.metadata().map_err(|error| error.to_string())?.is_file() {
                  Ok(())
                } else {
                  Err("Song path is not a file on the host".to_string())
                }
              }).err()
          } else {
            match action.as_str(){
              "play"|"stop" => None,
            "tempo" => if number.map(|x|x.is_finite() && x.fract()==0.0 && (30.0..=300.0).contains(&x)).unwrap_or(false) {None} else {Some("Tempo must be a whole number from 30 to 300 BPM")},
            "transpose" => if number.map(|x|x.is_finite() && x.fract()==0.0 && (-12.0..=12.0).contains(&x)).unwrap_or(false) {None} else {Some("Transpose must be a whole number from -12 to +12 semitones")},
            "volume" => if number.map(|x|x.is_finite() && x.fract()==0.0 && (0.0..=300.0).contains(&x)).unwrap_or(false) {None} else {Some("Master volume must be a whole number from 0 to 300 percent")},
            "gain" => if number.map(|x|x.is_finite() && (-12.0..=12.0).contains(&x)).unwrap_or(false) {None} else {Some("Output gain must be between -12 and +12 dB")},
            "seek" => if number.map(|x|x.is_finite() && x>=0.0).unwrap_or(false) {None} else {Some("Seek position must be a non-negative number of seconds")},
            "" => Some("Missing control action"),
            _ => Some("Unsupported control action"),
            }.map(str::to_owned)
          };
          if let Some(reason)=validation_error { Response::from_string(reason).with_status_code(400) }
          else {
            // Normalize legacy clients that sent a song path in `value` instead of `path`.
            if song_action {
              if let Some(song_path)=path_value { v["path"]=json!(song_path); v.as_object_mut().map(|o|o.remove("value")); }
            }
            if matches!(action.as_str(), "play" | "play_song" | "load") {
                v["wasPlaying"] = json!(playing.load(Ordering::Acquire));
            }
            match app.emit("lan-control",v) {
              Ok(_) => Response::from_string("{\"ok\":true}"),
              Err(error) => Response::from_string(format!("Could not deliver control event to GNSynth: {}",error)).with_status_code(500),
            }
          }
        }
      }
    }
   },
   ("GET","/health")=>Response::from_string("Pixel Synth LAN server is running."),_=>Response::from_string("Not found").with_status_code(404)};
  response.add_header(Header::from_bytes(&b"X-Content-Type-Options"[..],&b"nosniff"[..]).unwrap());let _=request.respond(response);
 }}).map_err(|e|format!("Could not create LAN server thread: {}",e))?;*current=Some(port);Ok(format!("LAN remote control server started: http://{}:{}/",local_ipv4(),port))
}

fn capture_profile_data(db: &Connection, name: String) -> Result<ProfileData, String> {
    let keys = saved_song_paths(db)?;
    let mut songs = Vec::with_capacity(keys.len());
    for key in keys {
        let mixer: Option<String> = db.query_row("SELECT channels_json FROM mixer_profiles WHERE song_key=?1", params![key], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
        let sf: Option<String> = db.query_row("SELECT channel_soundfonts_json FROM song_soundfont_profiles WHERE song_key=?1", params![key], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
        let modes: Option<String> = db.query_row("SELECT channel_modes_json FROM song_percussion_profiles WHERE song_key=?1", params![key], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
        let playback = db.query_row(
            "SELECT tempo,tempo_override,transpose,master_volume,main_output_delay_ms,monitor_output_delay_ms FROM song_playback_profiles WHERE song_key=?1",
            params![key], |r| Ok(SongPlaybackProfile { tempo:r.get(0)?, tempo_override:r.get::<_,i64>(1)? != 0, transpose:r.get(2)?, master_volume:r.get::<_,i64>(3)?.clamp(0,300) as u16, main_output_delay_ms:r.get::<_,Option<i64>>(4)?.map(|v|v.clamp(0,1000) as u32), monitor_output_delay_ms:r.get::<_,Option<i64>>(5)?.map(|v|v.clamp(0,1000) as u32) })
        ).optional().map_err(|e| e.to_string())?;
        songs.push(SongStateBackup {
            format: "PixelSynthSongState".into(), version: 1, source_song_key: key,
            mixer_profile: mixer.map(|v| serde_json::from_str(&v)).transpose().map_err(|e| e.to_string())?,
            channel_soundfonts: sf.map(|v| serde_json::from_str(&v)).transpose().map_err(|e| e.to_string())?,
            channel_modes: modes.map(|v| serde_json::from_str(&v)).transpose().map_err(|e| e.to_string())?,
            playback_profile: playback,
        });
    }
    let mut soundfonts = Vec::new();
    {
        let mut stmt = db.prepare("SELECT path,priority,enabled FROM soundfont_library ORDER BY priority,id").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_,String>(0)?, r.get::<_,i64>(1)?, r.get::<_,bool>(2)?))).map_err(|e| e.to_string())?;
        for (index, row) in rows.enumerate() {
            let (path, priority, enabled) = row.map_err(|e| e.to_string())?;
            let filename = Path::new(&path).file_name().and_then(|v| v.to_str()).unwrap_or("soundfont.sf2");
            let safe_filename: String = filename.chars().map(|c| if c == '/' || c == '\\' { '_' } else { c }).collect();
            soundfonts.push(ProfileSoundFont { path, priority, archive_path: format!("soundfonts/{:03}-{}", index + 1, safe_filename), disabled: !enabled });
        }
    }
    let mut playlists = Vec::new();
    {
        let mut stmt = db.prepare("SELECT id,name FROM playlists ORDER BY id").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_,i64>(0)?, r.get::<_,String>(1)?))).map_err(|e| e.to_string())?;
        for row in rows {
            let (id, name) = row.map_err(|e| e.to_string())?;
            let mut songs_stmt = db.prepare("SELECT song_path FROM playlist_songs WHERE playlist_id=?1 ORDER BY id").map_err(|e| e.to_string())?;
            let songs = songs_stmt.query_map(params![id], |r| r.get::<_,String>(0)).map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>,_>>().map_err(|e| e.to_string())?;
            playlists.push(PlaylistBackupEntry { name, songs });
        }
    }
    Ok(ProfileData { format: "PixelSynthProfile".into(), version: 1, name, songs, soundfonts, playlists })
}

fn validate_profile_data(data: &ProfileData) -> Result<(), String> {
    if data.format != "PixelSynthProfile" || data.version != 1 { return Err("Unsupported .pxprofile format or version.".into()); }
    if data.name.trim().is_empty() { return Err("Profile name cannot be empty.".into()); }
    for song in &data.songs {
        if song.source_song_key.trim().is_empty() { return Err("Profile contains an empty song key.".into()); }
        if song.mixer_profile.as_ref().is_some_and(|v| v.len()!=16) || song.channel_soundfonts.as_ref().is_some_and(|v| v.len()!=16) || song.channel_modes.as_ref().is_some_and(|v| v.len()!=16) {
            return Err(format!("Invalid 16-channel data for song {}.", song.source_song_key));
        }
    }
    Ok(())
}

fn restore_profile_data(db: &Connection, data: &ProfileData) -> Result<(), String> {
    let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
    replace_profile_data(&tx, data)?;
    tx.commit().map_err(|e| e.to_string())
}

fn replace_profile_data(tx: &Connection, data: &ProfileData) -> Result<(), String> {
    validate_profile_data(data)?;
    tx.execute_batch("DELETE FROM mixer_profiles; DELETE FROM song_soundfont_profiles; DELETE FROM song_percussion_profiles; DELETE FROM song_playback_profiles; DELETE FROM soundfont_library; DELETE FROM playlist_songs; DELETE FROM playlists;").map_err(|e| e.to_string())?;
    for song in &data.songs {
        let key = &song.source_song_key;
        if let Some(v) = &song.mixer_profile { tx.execute("INSERT INTO mixer_profiles(song_key,channels_json) VALUES(?1,?2)", params![key,serde_json::to_string(v).map_err(|e|e.to_string())?]).map_err(|e|e.to_string())?; }
        if let Some(v) = &song.channel_soundfonts { tx.execute("INSERT INTO song_soundfont_profiles(song_key,channel_soundfonts_json) VALUES(?1,?2)", params![key,serde_json::to_string(v).map_err(|e|e.to_string())?]).map_err(|e|e.to_string())?; }
        if let Some(v) = &song.channel_modes { tx.execute("INSERT INTO song_percussion_profiles(song_key,channel_modes_json) VALUES(?1,?2)", params![key,serde_json::to_string(v).map_err(|e|e.to_string())?]).map_err(|e|e.to_string())?; }
        if let Some(v) = &song.playback_profile { tx.execute("INSERT INTO song_playback_profiles(song_key,tempo,tempo_override,transpose,master_volume,main_output_delay_ms,monitor_output_delay_ms) VALUES(?1,?2,?3,?4,?5,?6,?7)", params![key,v.tempo,if v.tempo_override {1i64}else{0i64},v.transpose,v.master_volume as i64,v.main_output_delay_ms.map(|x|x as i64),v.monitor_output_delay_ms.map(|x|x as i64)]).map_err(|e|e.to_string())?; }
    }
    for sf in &data.soundfonts {
        // Missing library files are skipped without discarding their per-song assignments.
        // The song loader will report those unavailable overrides and use the active priority default.
        if Path::new(&sf.path).is_file() {
            tx.execute("INSERT INTO soundfont_library(path,priority,enabled) VALUES(?1,?2,?3)", params![sf.path,sf.priority,!sf.disabled]).map_err(|e|e.to_string())?;
        }
    }
    for playlist in &data.playlists {
        tx.execute("INSERT INTO playlists(name) VALUES(?1)", params![playlist.name]).map_err(|e|e.to_string())?;
        let id = tx.last_insert_rowid();
        for song_path in &playlist.songs { tx.execute("INSERT OR IGNORE INTO playlist_songs(playlist_id,song_path) VALUES(?1,?2)", params![id,song_path]).map_err(|e|e.to_string())?; }
    }
    Ok(())
}

#[tauri::command]
fn list_profiles(state: State<'_, AppState>) -> Result<Vec<ProfileEntry>, String> {
    let db = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let active: i64 = db.query_row("SELECT CAST(value AS INTEGER) FROM app_text_settings WHERE key='active_profile_id'", [], |r| r.get(0)).optional().map_err(|e|e.to_string())?.unwrap_or(1);
    let mut stmt = db.prepare("SELECT id,name FROM profiles ORDER BY id").map_err(|e|e.to_string())?;
    let rows = stmt.query_map([], |r| Ok(ProfileEntry{id:r.get(0)?,name:r.get(1)?,active:r.get::<_,i64>(0)?==active})).map_err(|e|e.to_string())?;
    rows.collect::<Result<Vec<_>,_>>().map_err(|e|e.to_string())
}

#[tauri::command]
fn create_profile(name: String, app: AppHandle, state: State<'_, AppState>) -> Result<Vec<ProfileEntry>, String> {
    let clean = name.trim();
    if clean.is_empty() { return Err("Enter a profile name.".into()); }
    if state.playing.load(Ordering::Relaxed) {
        return Err("Stop playback before creating a new profile.".into());
    }

    let mut engine_slot = state.engine.lock().map_err(|_| "Engine lock poisoned".to_string())?;
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let stock_path = stock_soundfont_path(&data_dir);
    if !stock_path.is_file() {
        write_stock_soundfont(&stock_path).map_err(|e| format!("Could not install bundled SoundFont: {e}"))?;
    }
    let stock_path = stock_path.to_string_lossy().into_owned();

    let mut soundfonts = state.soundfonts.lock().map_err(|_| "SoundFont list lock poisoned".to_string())?;
    let mut db_guard = state.db.lock().map_err(|_| "Database lock poisoned".to_string())?;
    let preferred = read_percussion_soundfont(&db_guard)?;
    let db = db_guard.transaction().map_err(|e| e.to_string())?;
    let active_id: i64 = db.query_row(
        "SELECT CAST(value AS INTEGER) FROM app_text_settings WHERE key='active_profile_id'",
        [], |r| r.get(0)
    ).optional().map_err(|e| e.to_string())?.unwrap_or(1);
    let active_name: String = db.query_row(
        "SELECT name FROM profiles WHERE id=?1", params![active_id], |r| r.get(0)
    ).optional().map_err(|e| e.to_string())?.unwrap_or_else(|| "Default".into());

    // Persist the profile being left before activating the new profile.
    let current_data = capture_profile_data(&db, active_name)?;
    let current_json = serde_json::to_string(&current_data).map_err(|e| e.to_string())?;
    db.execute(
        "UPDATE profiles SET snapshot_json=?1,updated_at=CURRENT_TIMESTAMP WHERE id=?2",
        params![current_json, active_id]
    ).map_err(|e| e.to_string())?;

    let new_data = ProfileData {
        format: "PixelSynthProfile".into(),
        version: 1,
        name: clean.to_string(),
        songs: Vec::new(),
        soundfonts: vec![ProfileSoundFont {
            path: stock_path.clone(),
            priority: 1,
            archive_path: "soundfonts/001-soundfont.sf2".into(),
            disabled: false,
        }],
        playlists: Vec::new(),
    };
    let json = serde_json::to_string(&new_data).map_err(|e| e.to_string())?;
    db.execute("INSERT INTO profiles(name,snapshot_json) VALUES(?1,?2)", params![clean,json])
        .map_err(|e| format!("Could not create profile: {e}"))?;
    let id = db.last_insert_rowid();

    replace_profile_data(&db, &new_data)?;
    db.execute(
        "INSERT INTO app_text_settings(key,value) VALUES('active_profile_id',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![id.to_string()]
    ).map_err(|e| e.to_string())?;

    let mut stmt = db.prepare("SELECT id,name FROM profiles ORDER BY id").map_err(|e| e.to_string())?;
    let rows = stmt.query_map([], |r| Ok(ProfileEntry {
        id: r.get(0)?, name: r.get(1)?, active: r.get::<_,i64>(0)? == id
    })).map_err(|e| e.to_string())?;
    let profiles = rows.collect::<Result<Vec<_>,_>>().map_err(|e| e.to_string())?;
    drop(stmt);
    let stock_id = engine_slot.as_mut()
        .map(|engine| engine.load_soundfont(&stock_path))
        .transpose()?;
    if let Err(error) = db.commit() {
        if let (Some(engine), Some(stock_id)) = (engine_slot.as_mut(), stock_id) {
            let _ = engine.unload_soundfont(stock_id, None);
        }
        return Err(error.to_string());
    }
    if let (Some(engine), Some(stock_id)) = (engine_slot.as_mut(), stock_id) {
        for id in soundfonts.iter().rev().filter_map(|item| item.id) {
            let _ = engine.unload_soundfont(id, Some(stock_id));
        }
        engine.set_soundfont_priority_order(&[stock_id])?;
        *soundfonts = vec![SoundFontEntry { id: Some(stock_id), path: stock_path, priority: 1 }];
        apply_percussion_soundfont(engine, &soundfonts, preferred.as_deref());
    } else {
        soundfonts.clear();
    }

    Ok(profiles)
}

#[tauri::command]
fn rename_profile(profile_id: i64, name: String, state: State<'_, AppState>) -> Result<Vec<ProfileEntry>, String> {
    let clean=name.trim(); if clean.is_empty(){return Err("Enter a profile name.".into());}
    let db=state.db.lock().map_err(|_|"Database lock poisoned".to_string())?;
    let snapshot_json: String = db.query_row("SELECT snapshot_json FROM profiles WHERE id=?1", params![profile_id], |r| r.get(0)).optional().map_err(|e| e.to_string())?.ok_or("Profile not found")?;
    let mut snapshot: ProfileData = serde_json::from_str(&snapshot_json).map_err(|e| e.to_string())?;
    snapshot.name = clean.to_string();
    db.execute("UPDATE profiles SET name=?1,snapshot_json=?2,updated_at=CURRENT_TIMESTAMP WHERE id=?3",params![clean,serde_json::to_string(&snapshot).map_err(|e|e.to_string())?,profile_id]).map_err(|e|format!("Could not rename profile: {e}"))?;
    let active:i64=db.query_row("SELECT CAST(value AS INTEGER) FROM app_text_settings WHERE key='active_profile_id'",[],|r|r.get(0)).optional().map_err(|e|e.to_string())?.unwrap_or(1);
    let mut stmt=db.prepare("SELECT id,name FROM profiles ORDER BY id").map_err(|e|e.to_string())?;
    let rows=stmt.query_map([],|r|Ok(ProfileEntry{id:r.get(0)?,name:r.get(1)?,active:r.get::<_,i64>(0)?==active})).map_err(|e|e.to_string())?;
    rows.collect::<Result<Vec<_>,_>>().map_err(|e|e.to_string())
}

#[tauri::command]
fn delete_profile(profile_id: i64, state: State<'_, AppState>) -> Result<Vec<ProfileEntry>, String> {
    let db=state.db.lock().map_err(|_|"Database lock poisoned".to_string())?;
    let active:i64=db.query_row("SELECT CAST(value AS INTEGER) FROM app_text_settings WHERE key='active_profile_id'",[],|r|r.get(0)).optional().map_err(|e|e.to_string())?.unwrap_or(1);
    if profile_id==active{return Err("Switch to another profile before deleting the active profile.".into());}
    let count:i64=db.query_row("SELECT COUNT(*) FROM profiles",[],|r|r.get(0)).map_err(|e|e.to_string())?;
    if count<=1{return Err("At least one profile must remain.".into());}
    db.execute("DELETE FROM profiles WHERE id=?1",params![profile_id]).map_err(|e|e.to_string())?;
    let mut stmt=db.prepare("SELECT id,name FROM profiles ORDER BY id").map_err(|e|e.to_string())?;
    let rows=stmt.query_map([],|r|Ok(ProfileEntry{id:r.get(0)?,name:r.get(1)?,active:r.get::<_,i64>(0)?==active})).map_err(|e|e.to_string())?;
    rows.collect::<Result<Vec<_>,_>>().map_err(|e|e.to_string())
}

#[tauri::command]
fn switch_profile(profile_id: i64, state: State<'_, AppState>) -> Result<String, String> {
    if state.playing.load(Ordering::Relaxed) { return Err("Stop playback before switching profiles.".into()); }
    let mut slot=state.engine.lock().map_err(|_|"Engine lock poisoned".to_string())?;
    let db=state.db.lock().map_err(|_|"Database lock poisoned".to_string())?;
    let preferred = read_percussion_soundfont(&db)?;
    let active:i64=db.query_row("SELECT CAST(value AS INTEGER) FROM app_text_settings WHERE key='active_profile_id'",[],|r|r.get(0)).optional().map_err(|e|e.to_string())?.unwrap_or(1);
    if active==profile_id{return Ok("This profile is already active.".into());}
    let current_name:String=db.query_row("SELECT name FROM profiles WHERE id=?1",params![active],|r|r.get(0)).optional().map_err(|e|e.to_string())?.unwrap_or_else(||"Default".into());
    let current=capture_profile_data(&db,current_name)?;
    let current_json=serde_json::to_string(&current).map_err(|e|e.to_string())?;
    let target_json:String=db.query_row("SELECT snapshot_json FROM profiles WHERE id=?1",params![profile_id],|r|r.get(0)).optional().map_err(|e|e.to_string())?.ok_or("Profile not found")?;
    let target:ProfileData=serde_json::from_str(&target_json).map_err(|e|format!("Stored profile is invalid: {e}"))?;
    validate_profile_data(&target)?;
    // Load the target SoundFonts before mutating the active database. If a file is invalid,
    // leave the current profile and audio engine untouched.
    let mut new_loaded: Vec<SoundFontEntry>=Vec::new();
    let missing_soundfonts = target.soundfonts.iter().filter(|sf| !Path::new(&sf.path).is_file()).count();
    {
        if let Some(engine)=slot.as_mut(){
            for sf in &target.soundfonts {
                if !Path::new(&sf.path).is_file() { continue; }
                let id = if sf.disabled { None } else {
                    match engine.load_soundfont(&sf.path) {
                        Ok(id) => Some(id),
                        Err(error) => {
                            for id in new_loaded.iter().rev().filter_map(|item| item.id) { let _ = engine.unload_soundfont(id, None); }
                            return Err(format!("Could not load profile SoundFont {}: {error}", sf.path));
                        }
                    }
                };
                new_loaded.push(SoundFontEntry { id, path: sf.path.clone(), priority: new_loaded.len() + 1 });
            }
        }
    }
    restore_profile_data(&db,&target)?;
    db.execute("UPDATE profiles SET snapshot_json=?1,updated_at=CURRENT_TIMESTAMP WHERE id=?2",params![current_json,active]).map_err(|e|e.to_string())?;
    db.execute("INSERT INTO app_text_settings(key,value) VALUES('active_profile_id',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![profile_id.to_string()]).map_err(|e|e.to_string())?;
    drop(db);
    {
        if let Some(engine)=slot.as_mut(){
            let old=state.soundfonts.lock().map_err(|_|"SoundFont list lock poisoned".to_string())?.clone();
            for id in old.iter().rev().filter_map(|item| item.id) { let _ = engine.unload_soundfont(id, None); }
            let ids:Vec<i32>=new_loaded.iter().filter_map(|v|v.id).collect();
            engine.set_soundfont_priority_order(&ids)?;
            apply_percussion_soundfont(engine, &new_loaded, preferred.as_deref());
        }
    }
    *state.soundfonts.lock().map_err(|_|"SoundFont list lock poisoned".to_string())?=new_loaded;
    let missing_note = if missing_soundfonts > 0 { format!(" {missing_soundfonts} missing SoundFont file(s) were skipped; affected song assignments will fall back to the available priority library.") } else { String::new() };
    Ok(format!("Switched to profile '{}'.{}",target.name,missing_note))
}

#[tauri::command]
fn export_profile_file(profile_id: i64, path: String, state: State<'_, AppState>) -> Result<String, String> {
    let db=state.db.lock().map_err(|_|"Database lock poisoned".to_string())?;
    let name:String=db.query_row("SELECT name FROM profiles WHERE id=?1",params![profile_id],|r|r.get(0)).optional().map_err(|e|e.to_string())?.ok_or("Profile not found")?;
    let data=if db.query_row("SELECT CAST(value AS INTEGER) FROM app_text_settings WHERE key='active_profile_id'",[],|r|r.get::<_,i64>(0)).optional().map_err(|e|e.to_string())?.unwrap_or(1)==profile_id { capture_profile_data(&db,name)? } else {
        let json:String=db.query_row("SELECT snapshot_json FROM profiles WHERE id=?1",params![profile_id],|r|r.get(0)).map_err(|e|e.to_string())?;
        serde_json::from_str(&json).map_err(|e|e.to_string())?
    };
    validate_profile_data(&data)?;
    let file=fs::File::create(&path).map_err(|e|format!("Could not create profile backup: {e}"))?;
    let mut zip=ZipWriter::new(file);
    let options=SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("manifest.json",options.clone()).map_err(|e|e.to_string())?;
    zip.write_all(serde_json::to_string_pretty(&data).map_err(|e|e.to_string())?.as_bytes()).map_err(|e|e.to_string())?;
    let mut count=0;
    for sf in &data.soundfonts {
        let bytes=fs::read(&sf.path).map_err(|e|format!("Could not read SoundFont {}: {e}",sf.path))?;
        zip.start_file(sf.archive_path.clone(),options.clone()).map_err(|e|e.to_string())?;
        zip.write_all(&bytes).map_err(|e|e.to_string())?; count+=1;
    }
    zip.finish().map_err(|e|e.to_string())?;
    Ok(format!("Exported '{}' with {} song states, {} playlists and {} embedded SoundFont file(s).",data.name,data.songs.len(),data.playlists.len(),count))
}

#[tauri::command]
fn import_profile_file(path: String, app: AppHandle, state: State<'_, AppState>) -> Result<Vec<ProfileEntry>, String> {
    let file=fs::File::open(&path).map_err(|e|format!("Could not open .pxprofile: {e}"))?;
    let mut archive=ZipArchive::new(file).map_err(|e|format!("Invalid .pxprofile archive: {e}"))?;
    let mut manifest=String::new(); archive.by_name("manifest.json").map_err(|_|"Profile archive is missing manifest.json")?.read_to_string(&mut manifest).map_err(|e|e.to_string())?;
    let mut data:ProfileData=serde_json::from_str(&manifest).map_err(|e|format!("Invalid profile manifest: {e}"))?;
    if data.format!="PixelSynthProfile" || data.version!=1 || data.name.trim().is_empty(){return Err("Unsupported or invalid .pxprofile manifest.".into());}
    let data_dir=app.path().app_data_dir().map_err(|e|e.to_string())?;
    let import_dir=data_dir.join("profile_soundfonts").join(format!("import-{}",std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
    fs::create_dir_all(&import_dir).map_err(|e|e.to_string())?;
    for (index,sf) in data.soundfonts.iter_mut().enumerate(){
        if sf.archive_path.is_empty(){return Err("SoundFont archive entry is missing from the profile manifest.".into());}
        let mut entry=archive.by_name(&sf.archive_path).map_err(|_|format!("Profile archive is missing {}",sf.archive_path))?;
        let filename=Path::new(&sf.path).file_name().and_then(|v|v.to_str()).unwrap_or("soundfont.sf2");
        let safe_filename: String = filename.chars().map(|c| if c == '/' || c == '\\' { '_' } else { c }).collect();
        let destination=import_dir.join(format!("{:03}-{}",index+1,safe_filename));
        let mut output=fs::File::create(&destination).map_err(|e|e.to_string())?;
        std::io::copy(&mut entry,&mut output).map_err(|e|e.to_string())?;
        sf.path=destination.to_string_lossy().to_string();
    }
    validate_profile_data(&data)?;
    let db=state.db.lock().map_err(|_|"Database lock poisoned".to_string())?;
    let original_name = data.name.clone();
    let mut candidate = original_name.clone();
    let mut suffix = 1;
    loop {
        let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM profiles WHERE name=?1)", params![candidate], |r| r.get(0)).map_err(|e|e.to_string())?;
        if !exists { break; }
        suffix += 1;
        candidate = if suffix == 2 { format!("{} (Imported)", original_name) } else { format!("{} (Imported {})", original_name, suffix - 1) };
    }
    data.name = candidate;
    let json=serde_json::to_string(&data).map_err(|e|e.to_string())?;
    db.execute("INSERT INTO profiles(name,snapshot_json) VALUES(?1,?2)",params![data.name,json]).map_err(|e|e.to_string())?;
    let active:i64=db.query_row("SELECT CAST(value AS INTEGER) FROM app_text_settings WHERE key='active_profile_id'",[],|r|r.get(0)).optional().map_err(|e|e.to_string())?.unwrap_or(1);
    let mut stmt=db.prepare("SELECT id,name FROM profiles ORDER BY id").map_err(|e|e.to_string())?;
    let rows=stmt.query_map([],|r|Ok(ProfileEntry{id:r.get(0)?,name:r.get(1)?,active:r.get::<_,i64>(0)?==active})).map_err(|e|e.to_string())?;
    rows.collect::<Result<Vec<_>,_>>().map_err(|e|e.to_string())
}

fn stock_soundfont_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("stock-soundfont").join("soundfont.sf2")
}

fn write_stock_soundfont(path: &Path) -> std::io::Result<()> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    #[cfg(target_os = "android")]
    {
        let staged = path.with_extension("sf2.tmp");
        let result = (|| {
            let compressed: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/stock-soundfont.sf2.gz"));
            let mut source = flate2::read::GzDecoder::new(compressed);
            let mut output = fs::File::create(&staged)?;
            std::io::copy(&mut source, &mut output)?;
            drop(output);
            fs::rename(&staged, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(staged);
        }
        result
    }
    #[cfg(not(target_os = "android"))]
    fs::write(path, include_bytes!("../soundfonts/soundfont.sf2"))
}

fn install_stock_soundfont(
    db: &mut Connection,
    data_dir: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let initialized: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM app_settings WHERE key='stock_soundfont_initialized')",
        [],
        |row| row.get(0),
    )?;
    let has_soundfonts: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM soundfont_library)",
        [],
        |row| row.get(0),
    )?;
    let directory = data_dir.join("stock-soundfont");
    let old_path = directory.join("FluidR3Mono_GM.sf3");
    let path = stock_soundfont_path(data_dir);
    let old_path = old_path.to_string_lossy();
    let path_string = path.to_string_lossy();
    let old_json_path = serde_json::to_string(old_path.as_ref())?;
    let new_json_path = serde_json::to_string(path_string.as_ref())?;
    let replace_stock: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM soundfont_library WHERE path=?1)
             OR EXISTS(SELECT 1 FROM profiles WHERE instr(snapshot_json, ?2)>0)",
        params![old_path.as_ref(), old_json_path],
        |row| row.get(0),
    )?;
    let seed_stock = !initialized && !has_soundfonts;
    if replace_stock || seed_stock {
        write_stock_soundfont(&path)?;
    }
    if replace_stock {
        tx.execute(
            "UPDATE OR IGNORE soundfont_library SET path=?1 WHERE path=?2",
            params![path_string.as_ref(), old_path.as_ref()],
        )?;
        tx.execute("DELETE FROM soundfont_library WHERE path=?1", params![old_path.as_ref()])?;
        tx.execute(
            "UPDATE song_soundfont_profiles
             SET channel_soundfonts_json=replace(channel_soundfonts_json, ?1, ?2)
             WHERE instr(channel_soundfonts_json, ?1)>0",
            params![old_json_path, new_json_path],
        )?;
        tx.execute(
            "UPDATE profiles SET snapshot_json=replace(snapshot_json, ?1, ?2)
             WHERE instr(snapshot_json, ?1)>0",
            params![old_json_path, new_json_path],
        )?;
    }
    if seed_stock {
        tx.execute(
            "INSERT INTO soundfont_library(path,priority) VALUES(?1,1)",
            params![path_string.as_ref()],
        )?;
    }

    // Deleting the library entry through Settings leaves this marker intact.
    tx.execute(
        "INSERT OR IGNORE INTO app_settings(key,value) VALUES('stock_soundfont_initialized',1)",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            #[cfg(target_os = "android")]
            ANDROID_MIDI_CACHE_DIR
                .set(app.path().app_cache_dir()?.join("midi"))
                .map_err(|_| std::io::Error::other("Android MIDI cache is already initialized."))?;
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let db_path = data_dir.join("pixel-synth.sqlite3");
            let mut db = Connection::open(db_path)?;
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS app_settings (key TEXT PRIMARY KEY NOT NULL, value INTEGER NOT NULL);\n                INSERT OR IGNORE INTO app_settings(key, value) VALUES('master_volume', 200);
                INSERT OR IGNORE INTO app_settings(key, value) VALUES('output_gain_db', 0);
                INSERT OR IGNORE INTO app_settings(key, value) VALUES('main_output_delay_ms', 0);
                INSERT OR IGNORE INTO app_settings(key, value) VALUES('monitor_output_delay_ms', 0);
                CREATE TABLE IF NOT EXISTS app_text_settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS played_songs (
                    id INTEGER PRIMARY KEY,
                    path TEXT NOT NULL,
                    title TEXT NOT NULL,
                    number TEXT,
                    played_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                    played_seconds INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE IF NOT EXISTS profiles (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE, snapshot_json TEXT NOT NULL, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
                CREATE TABLE IF NOT EXISTS indexed_songs (directory TEXT NOT NULL, path TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL, number TEXT);\n                CREATE TABLE IF NOT EXISTS mixer_profiles (\
                    song_key TEXT PRIMARY KEY NOT NULL,\
                    channels_json TEXT NOT NULL,\
                    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP\
                );
                CREATE TABLE IF NOT EXISTS soundfont_library (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    priority INTEGER NOT NULL,
                    enabled INTEGER NOT NULL DEFAULT 1
                );
                CREATE TABLE IF NOT EXISTS song_soundfont_profiles (
                    song_key TEXT PRIMARY KEY NOT NULL,
                    channel_soundfonts_json TEXT NOT NULL,
                    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
                );
                CREATE TABLE IF NOT EXISTS song_percussion_profiles (
                    song_key TEXT PRIMARY KEY NOT NULL,
                    channel_modes_json TEXT NOT NULL,
                    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
                );
                CREATE TABLE IF NOT EXISTS playlists (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL UNIQUE
                );
                CREATE TABLE IF NOT EXISTS playlist_songs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
                    song_path TEXT NOT NULL,
                    UNIQUE(playlist_id, song_path)
                );
                CREATE TABLE IF NOT EXISTS song_playback_profiles (
                    song_key TEXT PRIMARY KEY NOT NULL,
                    tempo REAL NOT NULL DEFAULT 120,
                    transpose INTEGER NOT NULL DEFAULT 0,
                    master_volume INTEGER NOT NULL DEFAULT 200,
                    main_output_delay_ms INTEGER,
                    monitor_output_delay_ms INTEGER,
                    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
                );"
            )?;

            {
                let existing:Option<String>=db.query_row("SELECT value FROM app_text_settings WHERE key='web_password_hash'",[],|r|r.get(0)).optional()?;
                if existing.is_none(){let mut salt=[0u8;16];OsRng.fill_bytes(&mut salt);let salt_hex:String=salt.iter().map(|b|format!("{:02x}",b)).collect();db.execute("INSERT INTO app_text_settings(key,value) VALUES('web_password_salt',?1)",params![salt_hex])?;db.execute("INSERT INTO app_text_settings(key,value) VALUES('web_password_hash',?1)",params![derive_web_password("admin",&salt)])?;}
            }
            // Existing installs predate the explicit tempo-override flag.
            // Default old rows to native MIDI tempo so legacy auto-saved 120 BPM
            // values do not flatten a song's embedded tempo map.
            let has_tempo_override: i64 = db.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('song_playback_profiles') WHERE name='tempo_override'",
                [],
                |row| row.get(0),
            )?;
            if has_tempo_override == 0 {
                db.execute("ALTER TABLE song_playback_profiles ADD COLUMN tempo_override INTEGER NOT NULL DEFAULT 0", [])?;
            }
            for (column, definition) in [
                ("main_output_delay_ms", "INTEGER"),
                ("monitor_output_delay_ms", "INTEGER"),
            ] {
                let exists: i64 = db.query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('song_playback_profiles') WHERE name=?1",
                    params![column], |row| row.get(0),
                )?;
                if exists == 0 {
                    db.execute(&format!("ALTER TABLE song_playback_profiles ADD COLUMN {} {}", column, definition), [])?;
                }
            }

            let has_soundfont_enabled: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('soundfont_library') WHERE name='enabled')",
                [], |row| row.get(0),
            )?;
            if !has_soundfont_enabled {
                db.execute("ALTER TABLE soundfont_library ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1", [])?;
            }
            install_stock_soundfont(&mut db, &data_dir)?;
            let profile_count: i64 = db.query_row("SELECT COUNT(*) FROM profiles", [], |r| r.get(0))?;
            if profile_count == 0 {
                let initial = capture_profile_data(&db, "Default".into()).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
                let initial_json = serde_json::to_string(&initial)?;
                db.execute("INSERT INTO profiles(name,snapshot_json) VALUES('Default',?1)", params![initial_json])?;
                let id = db.last_insert_rowid();
                db.execute("INSERT INTO app_text_settings(key,value) VALUES('active_profile_id',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![id.to_string()])?;
            } else {
                let has_active: Option<String> = db.query_row("SELECT value FROM app_text_settings WHERE key='active_profile_id'", [], |r| r.get(0)).optional()?;
                if has_active.is_none() {
                    let id: i64 = db.query_row("SELECT id FROM profiles ORDER BY id LIMIT 1", [], |r| r.get(0))?;
                    db.execute("INSERT INTO app_text_settings(key,value) VALUES('active_profile_id',?1)", params![id.to_string()])?;
                }
            }

            let saved_master_volume: u16 = db.query_row("SELECT value FROM app_settings WHERE key='master_volume'", [], |row| row.get::<_, i64>(0)).unwrap_or(200).clamp(0, 300) as u16;
            let saved_output_gain_db: f32 = db.query_row("SELECT value FROM app_settings WHERE key='output_gain_db'", [], |row| row.get::<_, f64>(0)).unwrap_or(0.0).clamp(-12.0, 12.0) as f32;
            let saved_main_delay: u32 = db.query_row("SELECT value FROM app_settings WHERE key='main_output_delay_ms'", [], |row| row.get::<_, i64>(0)).unwrap_or(0).clamp(0, 1000) as u32;
            let saved_monitor_delay: u32 = db.query_row("SELECT value FROM app_settings WHERE key='monitor_output_delay_ms'", [], |row| row.get::<_, i64>(0)).unwrap_or(0).clamp(0, 1000) as u32;
            let saved_midi_timing_trim = db.query_row(
                "SELECT value FROM app_settings WHERE key='midi_timing_trim_ms'",
                [], |row| row.get::<_, i32>(0),
            ).optional()?.unwrap_or(0).clamp(-250, 500);
            let midi_output_level_enabled = db.query_row(
                "SELECT value != 0 FROM app_settings WHERE key='midi_output_level_enabled'",
                [], |row| row.get::<_, bool>(0),
            ).optional()?.unwrap_or(false);
            for output in 0..wifi_midi::IDS.len() {
                let settings = read_wifi_midi_settings(&db, output)?;
                if settings.enabled {
                    match wifi_midi::parse_address(&settings.address).and_then(wifi_midi::Destination::open) {
                        Ok(destination) => wifi_midi::set_destination(output, Some(destination)),
                        Err(error) => eprintln!("Could not restore Wi-Fi MIDI output {}: {error}", output + 1),
                    }
                }
            }
            #[cfg(target_os = "android")]
            {
                let enabled = db.query_row(
                    "SELECT value != 0 FROM app_settings WHERE key='virtual_midi_enabled'", [], |row| row.get(0),
                ).optional()?.unwrap_or(true);
                android_midi::ENABLED.store(enabled, Ordering::Release);
            }
            let saved_force_midi_out: Option<String> = db.query_row(
                "SELECT value FROM app_text_settings WHERE key='force_midi_out'", [], |row| row.get(0),
            ).optional()?;
            let force_midi_out = Arc::new(RwLock::new(saved_force_midi_out
                .and_then(|json| serde_json::from_str::<ForceMidiOut>(&json).ok())
                .unwrap_or_default()));
            let engine: Arc<Mutex<Option<FluidSynthEngine>>> = Arc::new(Mutex::new(None));
            let lyrics = Arc::new(RwLock::new(LyricTimeline::default()));
            let live = Arc::new(RwLock::new(LiveSnapshot::default()));
            let playing = Arc::new(AtomicBool::new(false));
            #[cfg(target_os = "android")]
            let _ = ANDROID_PIP_LYRICS.set((Arc::clone(&live), Arc::clone(&playing)));
            let active_play = Arc::new(Mutex::new(None));
            db.execute_batch(LIBRARY_SONG_EDITS_SCHEMA)?;
            db.execute_batch(song_suggestions::SCHEMA)?;
            let db = Arc::new(Mutex::new(db));
            let active_mixer = Arc::new(RwLock::new(default_channels(None)));
            let tempo_override: Arc<Mutex<Option<f64>>> = Arc::new(Mutex::new(None));

            // Keep live lyric state updated independently of the LAN clients.
            // Browsers only read this snapshot; they never control MIDI playback.
            {
                let engine_ref = Arc::clone(&engine);
                let lyrics_ref = Arc::clone(&lyrics);
                let live_ref = Arc::clone(&live);
                let playing_ref = Arc::clone(&playing);
                let active_play_ref = Arc::clone(&active_play);
                let db_ref = Arc::clone(&db);
                let mixer_ref = Arc::clone(&active_mixer);
                let force_midi_ref = Arc::clone(&force_midi_out);
                let tempo_ref = Arc::clone(&tempo_override);
                thread::Builder::new()
                    .name("pixel-synth-lyrics-clock".into())
                    .spawn(move || loop {
                        // Lock tempo before engine to keep a consistent lock order with seeking.
                        let tempo_snapshot = tempo_ref.lock().ok().and_then(|value| *value);
                        let (tick, is_playing) = engine_ref.lock().ok()
                            .and_then(|mut slot| slot.as_mut().map(|engine| {
                                // Reapply authoritative mixer state so MIDI controller events
                                // cannot silently undo saved mute/solo/volume/pan settings.
                                if let (Ok(channels), Ok(force), Ok(timeline)) =
                                    (mixer_ref.read(), force_midi_ref.read(), lyrics_ref.read())
                                {
                                    let _ = apply_channel_values(engine, &channels, &force, &timeline);
                                }
                                let tick = engine.current_tick();
                                let total = engine.total_ticks();
                                let finished = total > 0 && tick >= total;
                                let is_playing = if finished {
                                    if playing_ref.swap(false, Ordering::Relaxed) {
                                        update_play_duration(&db_ref, &active_play_ref, true);
                                    }
                                    false
                                } else {
                                    let playing = playing_ref.load(Ordering::Relaxed);
                                    if playing { update_play_duration(&db_ref, &active_play_ref, false); }
                                    playing
                                };
                                (tick, is_playing)
                            }))
                            .unwrap_or((0, false));
                        if let (Ok(timeline), Ok(mut snapshot)) = (lyrics_ref.read(), live_ref.write()) {
                            // The user tempo override changes the wall-clock mapping of MIDI ticks.
                            *snapshot = snapshot_at(&timeline, tick, is_playing, tempo_snapshot);
                        }
                        thread::sleep(Duration::from_millis(50));
                    })?;
            }

            app.manage(AppState {
                engine,
                db,
                web_sessions: Arc::new(Mutex::new(HashMap::new())),
                web_access: Default::default(),
                lan_controls: Default::default(),
                lan_upcoming: Default::default(),
                lan_font_family: Arc::new(RwLock::new(DEFAULT_WEB_FONT.into())),
                lyrics,
                live,
                playing,
                active_play,
                lan_server_port: Mutex::new(None),
                soundfonts: Mutex::new(Vec::new()),
                active_mixer,
                force_midi_out,
                master_volume: Arc::new(Mutex::new(saved_master_volume)),
                output_gain_db: Arc::new(Mutex::new(saved_output_gain_db)),
                current_transpose: Arc::new(Mutex::new(0)),
                main_output_delay_ms: Mutex::new(saved_main_delay),
                monitor_output_delay_ms: Mutex::new(saved_monitor_delay),
                midi_timing_trim_ms: Mutex::new(saved_midi_timing_trim),
                midi_output_level_enabled: Arc::new(AtomicBool::new(midi_output_level_enabled)),
                tempo_override,
            });
            Ok(())
        })
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            song_suggestions::prepare_song_suggestions, song_suggestions::suggest_songs,
            list_audio_output_devices, audio_render_progress, list_midi_output_devices, get_force_midi_out, set_force_midi_out, get_wifi_midi_settings, set_wifi_midi_settings, parse_wifi_midi_qr,
            get_virtual_midi_enabled, set_virtual_midi_enabled, send_virtual_midi_test, send_wifi_midi_test, get_midi_output_timing, set_midi_output_timing_trim, get_midi_output_level, set_midi_output_level, set_momentary_solo,
            engine_initialize, reset_audio_engine, analyze_midi_chords, set_audio_output_devices, get_master_volume, set_master_volume, get_output_gain_db, set_output_gain_db, get_output_delays, set_output_delays, play_output_sync_test, get_peak_meters, get_mixer_indicators,
            set_monitor_mode_enabled, set_output_bus_volumes, set_monitor_metronome, schedule_monitor_metronome, cancel_monitor_metronome,
            load_soundfont, load_midi, detect_midi_key, play_midi, stop_midi, panic_midi, list_played_songs, list_recent_songs,
            engine_status, get_mixer_profile, save_mixer_profile, apply_mixer, export_all_song_states_file, import_all_song_states_file, export_playlists_file, import_playlists_file,
            get_live_lyrics, get_midi_durations, start_lan_server, set_lan_controls, set_lan_upcoming, set_lan_font, generate_lan_qr, decide_web_access, deauthorize_all_web, change_web_password, list_soundfonts, list_common_soundfont_programs, set_midi_tempo, set_channel_instrument_override,
            list_profiles, create_profile, rename_profile, delete_profile, switch_profile, export_profile_file, import_profile_file,
            seek_midi, set_midi_transpose, scan_midi_library, scan_shared_midi_library, scan_midi_zip, is_backend_ready, index_starter_library, get_indexed_library, manage_library_song,
            get_song_soundfont_profile, save_song_soundfont_profile, apply_song_soundfont_profile, get_percussion_soundfont, set_percussion_soundfont,
            get_detected_percussion_channels, get_detected_bass_channels, get_detected_voice_melody_channel, get_song_percussion_modes, save_song_percussion_modes, apply_song_percussion_modes,
            assign_missing_song_soundfonts, reset_all_song_soundfont_profiles, set_soundfont_priority, set_soundfont_enabled, delete_soundfont, create_playlist, rename_playlist, delete_playlist, add_song_to_playlist, import_playlist_midi, list_playlists, get_playlist_songs,
            remove_song_from_playlist, reorder_playlist_songs, move_song_between_playlists, get_song_playback_profile, save_song_playback_profile,
            list_saved_song_paths, reset_saved_song
        ])
        .build(tauri::generate_context!())
        .expect("error while building Pixel Synth")
        .run(|app_handle, event| {
            if let tauri::RunEvent::WindowEvent {
                label: _,
                event: tauri::WindowEvent::CloseRequested { api, .. },
                ..
            } = event
            {
                let state = app_handle.state::<AppState>();
                if state.playing.load(Ordering::Relaxed) {
                    api.prevent_close();
                    let _ = app_handle.emit("close-confirmation-required", ());
                }
            }
        });
}
