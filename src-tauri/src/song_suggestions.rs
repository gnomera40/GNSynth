use super::{detect_midi_tempo, get_indexed_library, resolve_midi_path, AppState, SongEntry};
use midly::{MidiMessage, Smf, TrackEventKind};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::Read,
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};
use tauri::State;
use zip::ZipArchive;

pub(crate) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS song_suggestion_features (
        path TEXT PRIMARY KEY,
        stamp TEXT NOT NULL,
        bpm REAL NOT NULL,
        instruments INTEGER NOT NULL,
        artist TEXT NOT NULL
    );
";

struct Features {
    bpm: f64,
    instruments: u32,
}

fn filename_artist(path: &str, indexed_title: &str) -> Option<String> {
    let filename = path.rsplit(['/', '\\']).next()?;
    let stem = filename.rsplit_once('.').map_or(filename, |(stem, _)| stem);
    // Content-addressed imports retain the original filename in the index.
    let name = if stem.len() == 64 && stem.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        indexed_title
    } else {
        stem
    };
    let (title, artist) = name.rsplit_once(" - ")?;
    let title = title.trim();
    if title.is_empty() || (title.len() == 6 && title.bytes().all(|byte| byte.is_ascii_digit())) {
        return None;
    }
    let artist = artist.trim();
    let artist = artist
        .strip_suffix(')')
        .and_then(|suffix| suffix.rsplit_once(" ("))
        .filter(|(_, copy)| !copy.is_empty() && copy.bytes().all(|byte| byte.is_ascii_digit()))
        .map_or(artist, |(artist, _)| artist);
    let normalized = artist
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    (!normalized.is_empty()).then_some(normalized)
}

fn archive_entry(path: &str) -> Option<(&str, &str)> {
    path.strip_prefix("zip://")?.split_once("!/")
}

fn source_stamp(source: &str) -> Option<String> {
    let metadata = fs::metadata(source).ok()?;
    let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(format!("{}:{}", metadata.len(), modified.as_nanos()))
}

fn read_features(path: &str) -> Option<Features> {
    let data = fs::read(resolve_midi_path(path).ok()?).ok()?;
    parse_features(&data)
}

fn parse_features(data: &[u8]) -> Option<Features> {
    let midi = Smf::parse(data).ok()?;
    let mut instruments = 0;
    let mut events = Vec::new();
    for track in &midi.tracks {
        let mut tick = 0u64;
        for event in track {
            tick += u64::from(event.delta.as_int());
            if let TrackEventKind::Midi { channel, message } = event.kind {
                match message {
                    MidiMessage::ProgramChange { .. } | MidiMessage::NoteOn { .. } => {
                        events.push((tick, channel.as_int() as usize, message))
                    }
                    _ => {}
                }
            }
        }
    }
    events.sort_by_key(|&(tick, _, _)| tick);
    let mut programs = [0; 16];
    for (_, channel, message) in events {
        match message {
            MidiMessage::ProgramChange { program } => programs[channel] = program.as_int(),
            MidiMessage::NoteOn { vel, .. } if vel.as_int() > 0 => {
                let family = if channel == 9 {
                    16
                } else {
                    programs[channel] / 8
                };
                instruments |= 1 << family;
            }
            _ => {}
        }
    }
    Some(Features {
        bpm: detect_midi_tempo(&midi),
        instruments,
    })
}

#[tauri::command]
pub(crate) async fn prepare_song_suggestions(state: State<'_, AppState>) -> Result<(), String> {
    let songs = get_indexed_library(state.clone())?.songs;
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        let cached: HashMap<String, String> = {
            let db = db.lock().map_err(|err| err.to_string())?;
            let mut query = db.prepare("SELECT path, stamp FROM song_suggestion_features")
                .map_err(|err| err.to_string())?;
            let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|err| err.to_string())?;
            rows.collect::<rusqlite::Result<_>>().map_err(|err| err.to_string())?
        };
        let mut archive_stamps = HashMap::new();
        let mut archives = HashMap::new();
        for batch in songs.chunks(16) {
            let started = Instant::now();
            let changes: Vec<_> = batch.iter().filter_map(|song| {
                let entry = archive_entry(&song.path);
                let stamp = if let Some((archive, _)) = entry {
                    archive_stamps.entry(archive).or_insert_with(|| source_stamp(archive)).clone()?
                } else {
                    source_stamp(&song.path)?
                };
                if cached.get(&song.path) == Some(&stamp) { return None; }
                let data = if let Some((archive, name)) = entry {
                    let zip = archives.entry(archive)
                        .or_insert_with(|| ZipArchive::new(File::open(archive).ok()?).ok())
                        .as_mut()?;
                    let mut data = Vec::new();
                    zip.by_name(name).ok()?.read_to_end(&mut data).ok()?;
                    data
                } else {
                    fs::read(&song.path).ok()?
                };
                let features = parse_features(&data)
                    .unwrap_or(Features { bpm: 0.0, instruments: 0 });
                Some((&song.path, stamp, features))
            }).collect();
            if changes.is_empty() { continue; }
            {
                let mut db = db.lock().map_err(|err| err.to_string())?;
                let tx = db.transaction().map_err(|err| err.to_string())?;
                for (path, stamp, features) in changes {
                    tx.execute(
                        "INSERT OR REPLACE INTO song_suggestion_features(path,stamp,bpm,instruments,artist) VALUES(?1,?2,?3,?4,'')",
                        params![path, stamp, features.bpm, features.instruments],
                    ).map_err(|err| err.to_string())?;
                }
                tx.commit().map_err(|err| err.to_string())?;
            }
            // Release the database and give playback time between batches.
            thread::sleep((started.elapsed() * 2).clamp(Duration::from_millis(8), Duration::from_millis(250)));
        }
        Ok(())
    }).await.map_err(|err| err.to_string())?
}

#[derive(Serialize)]
pub(crate) struct Suggestion {
    song: SongEntry,
    reason: &'static str,
}

fn match_score(
    reference: &Features,
    candidate: &Features,
    same_artist: bool,
) -> Option<(f64, &'static str)> {
    let tempo = (1.0 - (reference.bpm / candidate.bpm).ln().abs() / 0.25).max(0.0);
    let shared = (reference.instruments & candidate.instruments).count_ones();
    let total = (reference.instruments | candidate.instruments).count_ones();
    let mix = if total > 0 {
        f64::from(shared) / f64::from(total)
    } else {
        0.0
    };
    let reason = if same_artist {
        "Same artist"
    } else if tempo >= 0.4 && mix >= 0.5 {
        "Similar tempo and instruments"
    } else if tempo >= 0.65 {
        "Similar tempo"
    } else if mix >= 0.5 {
        "Similar instruments"
    } else {
        return None;
    };
    Some((f64::from(u8::from(same_artist)) * 3.0 + tempo + mix, reason))
}

#[test]
fn reads_artists_from_zip_filenames_and_original_import_names() {
    assert_eq!(
        filename_artist(
            "zip:///library.zip!/pop/1 2 3 4 - Plain White Ts (2).mid",
            ""
        ),
        Some("plain white ts".into())
    );
    assert_eq!(
        filename_artist(
            &format!("{}.mid", "a".repeat(64)),
            "000051 - Tus Mentiras - Los Bukis"
        ),
        Some("los bukis".into())
    );
    assert_eq!(
        filename_artist("1999 - Prince.midi", ""),
        Some("prince".into())
    );
    assert_eq!(filename_artist("000051 - Tus Mentiras.mid", ""), None);
    assert_eq!(filename_artist("Song Without Artist.mid", ""), None);
}

#[test]
fn ranks_filename_artist_matches_ahead_of_similar_arrangements() {
    let reference = Features {
        bpm: 120.0,
        instruments: 0b11,
    };
    let same_artist = Features {
        bpm: 75.0,
        instruments: 0b100,
    };
    let similar = Features {
        bpm: 123.0,
        instruments: 0b11,
    };
    let unrelated = Features {
        bpm: 75.0,
        instruments: 0b100,
    };

    let (artist_score, artist_reason) = match_score(&reference, &same_artist, true).unwrap();
    let (similar_score, similar_reason) = match_score(&reference, &similar, false).unwrap();
    assert_eq!(artist_reason, "Same artist");
    assert_eq!(similar_reason, "Similar tempo and instruments");
    assert!(artist_score > similar_score);
    assert!(match_score(&reference, &unrelated, false).is_none());
}

fn cached_features(db: &Connection, path: &str) -> rusqlite::Result<Option<Features>> {
    db.query_row(
        "SELECT bpm,instruments FROM song_suggestion_features WHERE path=?1 AND bpm>0",
        [path],
        |row| {
            Ok(Features {
                bpm: row.get(0)?,
                instruments: row.get(1)?,
            })
        },
    )
    .optional()
}

#[tauri::command]
pub(crate) async fn suggest_songs(
    song_path: String,
    excluded: Vec<String>,
    state: State<'_, AppState>,
) -> Result<Vec<Suggestion>, String> {
    let database_path = state
        .db
        .lock()
        .map_err(|err| err.to_string())?
        .path()
        .ok_or("The song library database is unavailable")?
        .to_owned();
    tauri::async_runtime::spawn_blocking(move || -> Result<Vec<Suggestion>, String> {
        let db = Connection::open_with_flags(database_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|err| err.to_string())?;
        let (reference, reference_artist) = {
            let title = db.query_row("SELECT title FROM indexed_songs WHERE path=?1", [&song_path],
                |row| row.get::<_, String>(0)).optional().map_err(|err| err.to_string())?;
            (cached_features(&db, &song_path).map_err(|err| err.to_string())?,
             filename_artist(&song_path, title.as_deref().unwrap_or_default()))
        };
        let Some(reference) = reference.or_else(|| read_features(&song_path)) else { return Ok(Vec::new()); };
        let excluded: HashSet<_> = excluded.into_iter().collect();
        let candidates = {
            let mut query = db.prepare(
                "WITH history AS (SELECT path, COUNT(*) plays, MAX(id) last_play FROM played_songs GROUP BY path),
                      recent AS (SELECT path FROM history ORDER BY last_play DESC LIMIT 20)
                 SELECT c.title,c.path,c.number,f.bpm,f.instruments,i.title,
                        COALESCE(h.plays,0)
                 FROM library_song_catalog c JOIN song_suggestion_features f ON f.path=c.path
                 JOIN indexed_songs i ON i.path=c.path
                 LEFT JOIN history h ON h.path=c.path
                 WHERE c.hidden=0 AND f.bpm>0 AND c.path<>?1
                   AND NOT EXISTS (SELECT 1 FROM recent WHERE recent.path=c.path)
                   AND c.directory IN
                   (SELECT value FROM app_text_settings WHERE key IN
                     ('last_library_directory','starter_library_directory','shared_midi_directory','imported_midi_directory'))",
            ).map_err(|err| err.to_string())?;
            let rows = query.query_map([&song_path], |row| Ok((
                SongEntry { title: row.get(0)?, path: row.get(1)?, number: row.get(2)? },
                Features { bpm: row.get(3)?, instruments: row.get(4)? },
                row.get::<_, String>(5)?,
                row.get::<_, u32>(6)?,
            ))).map_err(|err| err.to_string())?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|err| err.to_string())?
        };
        drop(db);
        let mut ranked = Vec::new();
        for (index, (song, features, indexed_title, plays)) in candidates.into_iter().enumerate() {
            if index > 0 && index % 256 == 0 {
                thread::sleep(Duration::from_millis(4));
            }
            if excluded.contains(&song.path) { continue; }
            let artist = filename_artist(&song.path, &indexed_title);
            let same_artist = reference_artist.is_some() && reference_artist == artist;
            if let Some((score, reason)) = match_score(&reference, &features, same_artist) {
                let score = score + f64::from(plays.min(5)) * 0.02;
                ranked.push((score, Suggestion { song, reason }, artist));
            }
        }
        ranked.sort_by(|(a, first, _), (b, second, _)| b.total_cmp(a).then_with(|| first.song.path.cmp(&second.song.path)));
        let mut artist_counts = HashMap::new();
        Ok(ranked.into_iter().filter_map(|(_, suggestion, artist)| {
            if let Some(artist) = artist {
                let count = artist_counts.entry(artist).or_insert(0);
                if *count >= 3 { return None; }
                *count += 1;
            }
            Some(suggestion)
        }).take(5).collect())
    }).await.map_err(|err| err.to_string())?
}
