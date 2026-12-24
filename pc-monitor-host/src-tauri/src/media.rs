//! What's playing on the PC, and the remote control for it.
//!
//! Windows keeps one "media session" per app that plays something (Spotify,
//! a Chrome tab with YouTube Music, VLC...) — the same list behind the media
//! panel of the volume flyout. Reading it needs no login and no per-app API,
//! and the same session accepts play/pause/next/seek.
//!
//! One thread owns everything here: it polls the sessions while a panel is
//! connected, publishes a `Snapshot` when something changed, and runs the
//! commands the phone sends.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use windows::core::{Interface, RuntimeType, HRESULT};
use windows::Foundation::{AsyncStatus, IAsyncOperation};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as SessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Media::MediaPlaybackAutoRepeatMode as RepeatMode;
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

use crate::log::log;
use crate::settings::AppState;
use crate::song_info::{self, Answer};

const POLL: Duration = Duration::from_millis(500);
/// Right after a command the app takes a moment to react; look more often so
/// the phone shows the new song without a visible wait.
const POLL_FAST: Duration = Duration::from_millis(120);
const FAST_FOR: Duration = Duration::from_millis(2500);
/// Players drop the title (or the whole session) for an instant between two
/// songs; keep showing the last one meanwhile.
const GAP: Duration = Duration::from_millis(2500);
/// How long the shown app must stay paused before another one that is playing
/// takes its place by itself.
const HANDOVER: Duration = Duration::from_secs(10);
/// Apps publish the cover late, or leave the previous one for a while after
/// the song changes, so it's read again at these moments.
const ART_READS_MS: [u64; 5] = [0, 400, 1000, 2200, 5000];
const MAX_ART_BYTES: u64 = 8 * 1024 * 1024;
/// An app that stopped answering must not freeze the whole thread.
const CALL_TIMEOUT: Duration = Duration::from_millis(1500);
/// Live streams report absurd lengths; past this there's no progress bar.
const MAX_DURATION_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub playing: bool,
}

#[derive(Serialize, Clone, PartialEq, Default, Debug)]
pub struct MediaState {
    /// False: nothing to show (no player open, or the feature is off).
    pub active: bool,
    pub app: String,
    pub app_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub playing: bool,
    pub position_ms: i64,
    /// 0 when unknown (live streams, apps that don't report it).
    pub duration_ms: i64,
    pub can_toggle: bool,
    pub can_next: bool,
    pub can_previous: bool,
    pub can_seek: bool,
    pub can_shuffle: bool,
    pub can_repeat: bool,
    pub shuffle: bool,
    /// "none" | "track" | "list"
    pub repeat: &'static str,
    /// Id of the cover served at /api/media/art, if there is one.
    pub art: Option<String>,
    /// Windows master volume, 0-1; absent without a sound device.
    pub volume: Option<f32>,
    pub muted: bool,
    pub sources: Vec<Source>,
}

/// The state plus when it was read, so a panel that connects later gets the
/// position where the song is now, not where it was.
#[derive(Clone, Debug)]
pub struct Snapshot {
    state: MediaState,
    at: Instant,
}

impl Snapshot {
    fn position_now(&self) -> i64 {
        let s = &self.state;
        if !s.playing {
            return s.position_ms;
        }
        let now = s.position_ms + self.at.elapsed().as_millis() as i64;
        if s.duration_ms > 0 { now.min(s.duration_ms) } else { now }
    }

    pub fn to_json(&self) -> String {
        let mut state = self.state.clone();
        state.position_ms = self.position_now();
        serde_json::json!({ "type": "media", "media": state }).to_string()
    }
}

/// Sent by the panel over the WebSocket.
#[derive(Deserialize, Debug, PartialEq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Command {
    Play,
    Pause,
    Next,
    Previous,
    Seek { value: f64 },
    Shuffle { value: bool },
    Repeat { value: String },
    Volume { value: f32 },
    Mute { value: bool },
    /// Picks which app the panel shows and controls.
    Source { value: String },
}

struct Art {
    id: String,
    content_type: &'static str,
    bytes: Vec<u8>,
}

pub struct Media {
    pub updates: watch::Receiver<Option<Snapshot>>,
    commands: mpsc::Sender<Command>,
    art: Arc<Mutex<Option<Art>>>,
    panels: Arc<AtomicUsize>,
}

/// Held by each connected panel; nothing is polled while there are none.
pub struct PanelGuard(Arc<AtomicUsize>);

impl Drop for PanelGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Media {
    pub fn start(state: Arc<AppState>) -> Arc<Self> {
        let (tx, updates) = watch::channel(None);
        let (commands, command_rx) = mpsc::channel();
        let art = Arc::new(Mutex::new(None));
        let panels = Arc::new(AtomicUsize::new(0));
        let media = Arc::new(Self { updates, commands, art: art.clone(), panels: panels.clone() });
        std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            Worker::new(state, tx, art, panels).run(command_rx);
        });
        media
    }

    pub fn panel_connected(&self) -> PanelGuard {
        self.panels.fetch_add(1, Ordering::Relaxed);
        PanelGuard(self.panels.clone())
    }

    /// A text message from the panel; anything that isn't a command is ignored.
    pub fn handle_message(&self, text: &str) {
        if let Ok(command) = serde_json::from_str::<Command>(text) {
            let _ = self.commands.send(command);
        }
    }

    pub fn art(&self, id: &str) -> Option<(&'static str, Vec<u8>)> {
        let art = self.art.lock().unwrap();
        art.as_ref().filter(|a| a.id == id).map(|a| (a.content_type, a.bytes.clone()))
    }
}

/// Waits for a WinRT call, giving up on apps that never answer.
fn wait<T: RuntimeType + 'static>(op: IAsyncOperation<T>) -> windows::core::Result<T> {
    let start = Instant::now();
    while op.Status()? == AsyncStatus::Started {
        if start.elapsed() > CALL_TIMEOUT {
            let _ = op.Cancel();
            return Err(windows::core::Error::from_hresult(HRESULT(0x800705B4u32 as i32))); // ERROR_TIMEOUT
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    op.GetResults()
}

/// Friendly name of the app behind a session. Desktop apps report their exe
/// ("Spotify.exe"), store apps a package id ("SpotifyAB.SpotifyMusic_x!Spotify").
fn app_name(id: &str) -> String {
    const KNOWN: [(&str, &str); 21] = [
        ("cinhimbnkkaeohfgghhklpknlkffjgod", "YouTube Music"),
        ("youtubemusic", "YouTube Music"),
        ("youtube-music", "YouTube Music"),
        ("youtube music", "YouTube Music"),
        ("spotify", "Spotify"),
        ("applemusic", "Apple Music"),
        ("itunes", "iTunes"),
        ("deezer", "Deezer"),
        ("tidal", "TIDAL"),
        ("amazonmusic", "Amazon Music"),
        ("amazon music", "Amazon Music"),
        ("zunemusic", "Media Player"),
        ("vlc", "VLC"),
        ("foobar2000", "foobar2000"),
        ("msedge", "Edge"),
        ("microsoftedge", "Edge"),
        ("chrome", "Chrome"),
        ("brave", "Brave"),
        ("opera", "Opera"),
        ("firefox", "Firefox"),
        ("308046b0af4a39cb", "Firefox"),
    ];
    let lower = id.to_lowercase();
    if let Some((_, name)) = KNOWN.iter().find(|(key, _)| lower.contains(key)) {
        return (*name).into();
    }
    let base = id.rsplit(['\\', '/', '!']).next().unwrap_or(id);
    let base = if base.to_lowercase().ends_with(".exe") { &base[..base.len() - 4] } else { base };
    base.split('_').next().unwrap_or(base).to_string()
}

/// YouTube's auto-generated channels are called "Artist - Topic".
fn clean_artist(artist: String) -> String {
    artist.strip_suffix(" - Topic").unwrap_or(&artist).to_string()
}

fn read_title(session: &Session) -> Option<(String, String)> {
    let properties = wait(session.TryGetMediaPropertiesAsync().ok()?).ok()?;
    let title = properties.Title().ok()?.to_string();
    let artist = clean_artist(properties.Artist().unwrap_or_default().to_string());
    (!title.trim().is_empty()).then_some((title, artist))
}

fn image_type(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'B', b'M', ..] => Some("image/bmp"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

fn read_art(reference: &IRandomAccessStreamReference) -> Option<Art> {
    let stream = wait(reference.OpenReadAsync().ok()?).ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > MAX_ART_BYTES {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
    let load = reader.LoadAsync(size as u32).ok()?;
    let loaded = wait(load.cast::<IAsyncOperation<u32>>().ok()?).ok()?;
    let mut bytes = vec![0u8; loaded as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    make_art(bytes)
}

fn make_art(bytes: Vec<u8>) -> Option<Art> {
    let content_type = image_type(&bytes)?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    Some(Art { id: format!("{:016x}", hasher.finish()), content_type, bytes })
}

/// 100 ns ticks since 1601, the clock WinRT timestamps use.
fn now_ticks() -> i64 {
    let since_unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    (since_unix.as_micros() as i64) * 10 + 116_444_736_000_000_000
}

/// Apps report the position only now and then, with the time it was taken;
/// while playing, the real position has moved on since.
fn current_position(position: i64, duration: i64, playing: bool, age_ms: i64) -> i64 {
    // A missing timestamp shows up as an age of centuries.
    let age = if playing && (0..MAX_DURATION_MS).contains(&age_ms) { age_ms } else { 0 };
    let now = (position + age).max(0);
    if duration > 0 { now.min(duration) } else { now }
}

fn endpoint_volume() -> windows::core::Result<IAudioEndpointVolume> {
    unsafe {
        // Looked up every time: the default device changes when headphones
        // are plugged in.
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?.Activate(CLSCTX_ALL, None)
    }
}

fn read_volume() -> Option<(f32, bool)> {
    unsafe {
        let volume = endpoint_volume().ok()?;
        // Rounded so tiny float noise doesn't count as a change.
        let level = (volume.GetMasterVolumeLevelScalar().ok()? * 100.0).round() / 100.0;
        Some((level, volume.GetMute().ok()?.as_bool()))
    }
}

struct Found {
    source: Source,
    session: Session,
}

/// Which session to show. Separate from Windows so the rules can be tested.
///
/// A song that is playing never loses its place to a video ad in some tab,
/// and pausing from the phone never makes the play button jump to another
/// app: the shown app only changes when it's gone, when another one *starts*
/// playing while it is paused, or after it has been paused for a while with
/// something else playing. A source picked by hand skips that last rule.
#[derive(Default)]
struct Chooser {
    selected: String,
    pinned: bool,
    was_playing: Vec<String>,
    paused_since: Option<Instant>,
}

impl Chooser {
    fn pin(&mut self, id: String) {
        self.selected = id;
        self.pinned = true;
        self.paused_since = None;
    }

    fn choose(&mut self, sources: &[Source], windows_current: &str, now: Instant) -> Option<usize> {
        let started: Vec<&Source> = sources
            .iter()
            .filter(|s| s.playing && !self.was_playing.contains(&s.id))
            .collect();
        let playing = |list: &[&Source]| {
            list.iter()
                .find(|s| s.id == windows_current)
                .or_else(|| list.first())
                .map(|s| s.id.clone())
        };
        let all_playing: Vec<&Source> = sources.iter().filter(|s| s.playing).collect();

        let next = match sources.iter().find(|s| s.id == self.selected) {
            Some(s) if s.playing => {
                self.paused_since = None;
                None
            }
            Some(_) => {
                let since = *self.paused_since.get_or_insert(now);
                playing(&started).or_else(|| {
                    let waited = !self.pinned && now.duration_since(since) >= HANDOVER;
                    waited.then(|| playing(&all_playing)).flatten()
                })
            }
            None => playing(&all_playing)
                .or_else(|| sources.iter().find(|s| s.id == windows_current).map(|s| s.id.clone()))
                .or_else(|| sources.first().map(|s| s.id.clone())),
        };
        self.was_playing = all_playing.iter().map(|s| s.id.clone()).collect();
        if let Some(id) = next {
            self.selected = id;
            self.pinned = false;
            self.paused_since = None;
        }
        sources.iter().position(|s| s.id == self.selected)
    }
}

/// Longer than `song_info` keeps trying on its own.
const ASK_AGAIN: Duration = Duration::from_secs(150);

/// Songs playing in browsers, and which site each one is from. Any page with
/// sound has a media session (a chat, a story), so a browser stays off the
/// panel until its song is recognized as coming from a known site.
#[derive(Default)]
struct Browsers {
    /// Source id -> the song it plays now (title, artist) and since when.
    playing: HashMap<String, ((String, String), Instant)>,
    /// Source id -> when its tab was last looked for.
    asked: HashMap<String, Instant>,
    /// Songs recognized so far, so going back to one is instant.
    known: HashMap<(String, String, String), &'static str>,
}

impl Browsers {
    /// Notes what `id` has loaded; true when its tab must be looked for: a new
    /// song not recognized before, or one still unknown after a long while.
    fn update(&mut self, id: &str, title: &str, artist: &str, playing: bool, now: Instant) -> bool {
        let song = (title.to_string(), artist.to_string());
        let changed = self.playing.get(id).is_none_or(|(current, _)| *current != song);
        if changed {
            self.playing.insert(id.into(), (song, now));
        }
        // Pages that don't describe what they play are never recognized.
        if artist.is_empty() || self.site(id).is_some() {
            return false;
        }
        let again = playing && self.asked.get(id).is_none_or(|at| now.duration_since(*at) >= ASK_AGAIN);
        if changed || again {
            self.asked.insert(id.into(), now);
        }
        changed || again
    }

    fn learn(&mut self, id: &str, title: &str, artist: &str, site: &'static str) {
        if self.known.len() >= 300 {
            self.known.clear();
        }
        self.known.insert((id.into(), title.into(), artist.into()), site);
    }

    fn site(&self, id: &str) -> Option<&'static str> {
        let ((title, artist), _) = self.playing.get(id)?;
        self.known.get(&(id.to_string(), title.clone(), artist.clone())).copied()
    }

    /// The song changed just now and is still being recognized.
    fn undecided(&self, id: &str, now: Instant) -> bool {
        self.site(id).is_none() && self.playing.get(id).is_some_and(|(_, since)| now.duration_since(*since) < GAP)
    }
}

struct Worker {
    state: Arc<AppState>,
    tx: watch::Sender<Option<Snapshot>>,
    art: Arc<Mutex<Option<Art>>>,
    panels: Arc<AtomicUsize>,
    manager: Option<SessionManager>,
    chooser: Chooser,
    session: Option<Session>,
    /// Song the cover belongs to, when it started and how many times the
    /// cover was read since.
    song: (String, String, String, String),
    song_since: Instant,
    art_reads: usize,
    /// Id of the cover the app itself gave, to notice when it changes.
    thumbnail: String,
    /// The cover shown is the sharp one found online.
    has_hd: bool,
    lookups: mpsc::Sender<song_info::Job>,
    answers: mpsc::Receiver<(song_info::Job, Answer)>,
    browsers: Browsers,
    /// Cover that arrived before its song was shown (title, artist, cover).
    waiting_cover: Option<(String, String, Art)>,
    last_good: Instant,
    volume_read: Option<(Instant, Option<(f32, bool)>)>,
}

impl Worker {
    fn new(
        state: Arc<AppState>,
        tx: watch::Sender<Option<Snapshot>>,
        art: Arc<Mutex<Option<Art>>>,
        panels: Arc<AtomicUsize>,
    ) -> Self {
        let (lookups, answers) = song_info::start();
        Self {
            state,
            tx,
            art,
            panels,
            manager: None,
            chooser: Chooser::default(),
            session: None,
            song: Default::default(),
            song_since: Instant::now(),
            art_reads: 0,
            thumbnail: String::new(),
            has_hd: false,
            lookups,
            answers,
            browsers: Browsers::default(),
            waiting_cover: None,
            last_good: Instant::now(),
            volume_read: None,
        }
    }

    fn run(mut self, commands: mpsc::Receiver<Command>) {
        let mut fast_until = Instant::now();
        loop {
            let interval = if Instant::now() < fast_until { POLL_FAST } else { POLL };
            match commands.recv_timeout(interval) {
                Ok(first) => {
                    let mut queue = vec![first];
                    queue.extend(commands.try_iter());
                    let enabled = self.state.get_settings().music.enabled;
                    for (i, command) in queue.iter().enumerate() {
                        // Dragging the volume queues many values: only the
                        // last one of a run matters.
                        let superseded = matches!(command, Command::Volume { .. })
                            && matches!(queue.get(i + 1), Some(Command::Volume { .. }));
                        if enabled && !superseded {
                            if let Err(e) = self.execute(command) {
                                log!("música: comando {command:?} falhou: {e}");
                            }
                        }
                    }
                    fast_until = Instant::now() + FAST_FOR;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }

            if self.panels.load(Ordering::Relaxed) == 0 {
                // Nobody watching: forget the last state, so the next panel
                // doesn't start with an old song.
                self.tx.send_if_modified(|s| s.take().is_some());
                continue;
            }
            let state = if self.state.get_settings().music.enabled {
                match self.read() {
                    Some(state) => state,
                    None => continue,
                }
            } else {
                MediaState::default()
            };
            self.publish(state);
        }
    }

    /// Sends the state only when something changed: the panel advances the
    /// position on its own, so a new one matters only when it jumped.
    fn publish(&self, state: MediaState) {
        self.tx.send_if_modified(|current| {
            if let Some(old) = current {
                let drift = (old.position_now() - state.position_ms).abs();
                let same = MediaState { position_ms: state.position_ms, ..old.state.clone() } == state;
                if same && drift < 1500 {
                    return false;
                }
            }
            *current = Some(Snapshot { state, at: Instant::now() });
            true
        });
    }

    fn sessions(&mut self) -> windows::core::Result<(Vec<Found>, String)> {
        if self.manager.is_none() {
            self.manager = Some(wait(SessionManager::RequestAsync()?)?);
        }
        let manager = self.manager.as_ref().unwrap();
        let current = manager
            .GetCurrentSession()
            .and_then(|s| s.SourceAppUserModelId())
            .map(|id| id.to_string())
            .unwrap_or_default();
        let mut found: Vec<Found> = Vec::new();
        for session in manager.GetSessions()? {
            let Ok(id) = session.SourceAppUserModelId() else { continue };
            let id = id.to_string();
            let status = session.GetPlaybackInfo().and_then(|info| info.PlaybackStatus());
            let Ok(status) = status else { continue };
            if status == PlaybackStatus::Closed {
                continue;
            }
            let playing = status == PlaybackStatus::Playing;
            // The same app twice: keep the one that is playing.
            if let Some(same) = found.iter_mut().find(|f| f.source.id == id) {
                if playing && !same.source.playing {
                    same.source.playing = true;
                    same.session = session;
                }
                continue;
            }
            found.push(Found { source: Source { name: app_name(&id), id, playing }, session });
        }
        Ok((found, current))
    }

    /// Current state, or None to keep showing the previous one for now.
    fn read(&mut self) -> Option<MediaState> {
        let (found, current) = match self.sessions() {
            Ok(result) => result,
            Err(_) => {
                // The media service restarts sometimes: ask for a new manager.
                self.manager = None;
                (Vec::new(), String::new())
            }
        };
        self.take_answers();
        let found = self.known_sources(found);
        // Between two songs of the browser being shown: wait for the new one
        // to be recognized instead of jumping to another app meanwhile.
        let shown = self.chooser.selected.clone();
        if self.browsers.undecided(&shown, Instant::now()) {
            return None;
        }
        let sources: Vec<Source> = found.iter().map(|f| f.source.clone()).collect();
        let chosen = self.chooser.choose(&sources, &current, Instant::now());
        let state = chosen.and_then(|i| {
            self.session = Some(found[i].session.clone());
            self.read_session(&found[i], &sources).ok()
        });

        match state {
            Some(state) => {
                self.last_good = Instant::now();
                Some(state)
            }
            None if self.last_good.elapsed() < GAP && self.tx.borrow().is_some() => None,
            None => {
                self.session = None;
                self.song = Default::default();
                *self.art.lock().unwrap() = None;
                Some(MediaState::default())
            }
        }
    }

    /// The sources that may be shown: every desktop app, and the browsers
    /// playing something from a known site, named after it.
    fn known_sources(&mut self, found: Vec<Found>) -> Vec<Found> {
        self.browsers.playing.retain(|id, _| found.iter().any(|f| f.source.id == *id));
        let mut shown = Vec::new();
        for mut item in found {
            if song_info::is_browser(&item.source.name) {
                let id = item.source.id.clone();
                if let Some((title, artist)) = read_title(&item.session) {
                    if self.browsers.update(&id, &title, &artist, item.source.playing, Instant::now()) {
                        self.look_up(id.clone(), title, artist, None);
                    }
                }
                let Some(site) = self.browsers.site(&id) else { continue };
                item.source.name = site.into();
            }
            shown.push(item);
        }
        shown
    }

    fn look_up(&self, source: String, title: String, artist: String, site: Option<&'static str>) {
        let cover = self.state.get_settings().music.hd_covers;
        if cover || site.is_none() {
            let _ = self.lookups.send(song_info::Job { source, title, artist, site, cover });
        }
    }

    /// Fails when the app hasn't published a title (yet).
    fn read_session(&mut self, found: &Found, sources: &[Source]) -> windows::core::Result<MediaState> {
        let session = &found.session;
        let properties = wait(session.TryGetMediaPropertiesAsync()?)?;
        let title = properties.Title()?.to_string();
        if title.trim().is_empty() {
            return Err(windows::core::Error::empty());
        }
        let artist = clean_artist(properties.Artist().unwrap_or_default().to_string());
        let album = properties.AlbumTitle().unwrap_or_default().to_string();

        let info = session.GetPlaybackInfo()?;
        let controls = info.Controls()?;
        let playing = found.source.playing;

        let (mut position, mut duration) = (0, 0);
        if let Ok(timeline) = session.GetTimelineProperties() {
            let ms = |t: windows::core::Result<windows::Foundation::TimeSpan>| t.map(|t| t.Duration / 10_000).unwrap_or(0);
            let start = ms(timeline.StartTime());
            duration = ms(timeline.EndTime()) - start;
            if !(0..=MAX_DURATION_MS).contains(&duration) {
                duration = 0;
            }
            let updated = timeline.LastUpdatedTime().map(|t| t.UniversalTime).unwrap_or(0);
            let age = (now_ticks() - updated) / 10_000;
            position = current_position(ms(timeline.Position()) - start, duration, playing, age);
        }

        let song = (found.source.id.clone(), title.clone(), artist.clone(), album.clone());
        if song != self.song {
            self.song = song;
            self.song_since = Instant::now();
            self.art_reads = 0;
            self.has_hd = false;
            // Browsers only offer a tiny cover, and so does YouTube Music
            // installed as an app.
            let site = self.browsers.site(&found.source.id);
            let site = site.or((found.source.name == song_info::YOUTUBE_MUSIC).then_some(song_info::YOUTUBE_MUSIC));
            if site.is_some() {
                self.has_hd = self.early_cover(&title, &artist);
                if !self.has_hd {
                    self.look_up(found.source.id.clone(), title.clone(), artist.clone(), site);
                }
            }
        }
        self.refresh_art(properties.Thumbnail().ok());

        let (volume, muted) = match self.volume() {
            Some((level, muted)) => (Some(level), muted),
            None => (None, false),
        };
        let flag = |r: windows::core::Result<bool>| r.unwrap_or(false);
        Ok(MediaState {
            active: true,
            app: found.source.id.clone(),
            app_name: found.source.name.clone(),
            title,
            artist,
            album,
            playing,
            position_ms: position,
            duration_ms: duration,
            can_toggle: flag(controls.IsPlayPauseToggleEnabled())
                || flag(if playing { controls.IsPauseEnabled() } else { controls.IsPlayEnabled() }),
            can_next: flag(controls.IsNextEnabled()),
            can_previous: flag(controls.IsPreviousEnabled()),
            can_seek: duration > 0 && flag(controls.IsPlaybackPositionEnabled()),
            can_shuffle: flag(controls.IsShuffleEnabled()),
            can_repeat: flag(controls.IsRepeatEnabled()),
            shuffle: info.IsShuffleActive().and_then(|v| v.Value()).unwrap_or(false),
            repeat: match info.AutoRepeatMode().and_then(|v| v.Value()) {
                Ok(RepeatMode::Track) => "track",
                Ok(RepeatMode::List) => "list",
                _ => "none",
            },
            art: self.art.lock().unwrap().as_ref().map(|a| a.id.clone()),
            volume,
            muted,
            sources: sources.to_vec(),
        })
    }

    fn take_answers(&mut self) {
        while let Ok((job, answer)) = self.answers.try_recv() {
            match answer {
                Answer::Site(site) => self.browsers.learn(&job.source, &job.title, &job.artist, site),
                Answer::Cover(bytes) => {
                    let Some(art) = make_art(bytes) else { continue };
                    if self.song.0 == job.source && self.song.1 == job.title && self.song.2 == job.artist {
                        self.has_hd = true;
                        *self.art.lock().unwrap() = Some(art);
                    } else {
                        // The song isn't on screen yet: it takes it then.
                        self.waiting_cover = Some((job.title, job.artist, art));
                    }
                }
            }
        }
    }

    fn early_cover(&mut self, title: &str, artist: &str) -> bool {
        match self.waiting_cover.take() {
            Some((t, a, art)) if t == title && a == artist => {
                *self.art.lock().unwrap() = Some(art);
                true
            }
            _ => false,
        }
    }

    fn refresh_art(&mut self, thumbnail: Option<IRandomAccessStreamReference>) {
        let since = self.song_since.elapsed();
        let due = ART_READS_MS.get(self.art_reads).is_some_and(|ms| since >= Duration::from_millis(*ms));
        if !due {
            return;
        }
        self.art_reads += 1;
        if self.has_hd {
            return;
        }
        match thumbnail.as_ref().and_then(read_art) {
            Some(new) => {
                let mut art = self.art.lock().unwrap();
                // The same thumbnail again right after a change is likely the
                // previous song's: the sharp cover already there stays.
                let leftover = new.id == self.thumbnail && since < Duration::from_millis(900);
                if !leftover || art.is_none() {
                    self.thumbnail.clone_from(&new.id);
                    *art = Some(new);
                }
            }
            // Still no cover after a while: this song has none. Until then
            // the previous one stays, instead of flashing a placeholder.
            None if since > Duration::from_millis(900) => *self.art.lock().unwrap() = None,
            None => {}
        }
    }

    fn volume(&mut self) -> Option<(f32, bool)> {
        match &self.volume_read {
            Some((at, value)) if at.elapsed() < Duration::from_millis(900) => *value,
            _ => {
                let value = read_volume();
                self.volume_read = Some((Instant::now(), value));
                value
            }
        }
    }

    fn execute(&mut self, command: &Command) -> windows::core::Result<()> {
        match command {
            Command::Source { value } => {
                self.chooser.pin(value.clone());
                return Ok(());
            }
            Command::Volume { value } if value.is_finite() => unsafe {
                self.volume_read = None;
                let volume = endpoint_volume()?;
                volume.SetMasterVolumeLevelScalar(value.clamp(0.0, 1.0), std::ptr::null())?;
                if *value > 0.0 && volume.GetMute()?.as_bool() {
                    volume.SetMute(false, std::ptr::null())?;
                }
                return Ok(());
            },
            Command::Mute { value } => unsafe {
                self.volume_read = None;
                return endpoint_volume()?.SetMute(*value, std::ptr::null());
            },
            _ => {}
        }

        let Some(session) = &self.session else { return Ok(()) };
        let accepted = match command {
            // Explicit play/pause instead of a toggle: a double tap or a late
            // message can't end up undoing itself.
            Command::Play | Command::Pause => {
                let play = *command == Command::Play;
                let info = session.GetPlaybackInfo()?;
                if (info.PlaybackStatus()? == PlaybackStatus::Playing) == play {
                    return Ok(());
                }
                let controls = info.Controls()?;
                let direct = if play { controls.IsPlayEnabled() } else { controls.IsPauseEnabled() };
                wait(match (direct.unwrap_or(false), play) {
                    (true, true) => session.TryPlayAsync()?,
                    (true, false) => session.TryPauseAsync()?,
                    _ => session.TryTogglePlayPauseAsync()?,
                })?
            }
            Command::Next => wait(session.TrySkipNextAsync()?)?,
            Command::Previous => wait(session.TrySkipPreviousAsync()?)?,
            Command::Seek { value } if value.is_finite() => {
                let start = session.GetTimelineProperties()?.StartTime()?.Duration;
                let ms = value.clamp(0.0, MAX_DURATION_MS as f64) as i64;
                wait(session.TryChangePlaybackPositionAsync(start + ms * 10_000)?)?
            }
            Command::Shuffle { value } => wait(session.TryChangeShuffleActiveAsync(*value)?)?,
            Command::Repeat { value } => {
                let mode = match value.as_str() {
                    "track" => RepeatMode::Track,
                    "list" => RepeatMode::List,
                    _ => RepeatMode::None,
                };
                wait(session.TryChangeAutoRepeatModeAsync(mode)?)?
            }
            _ => true,
        };
        if !accepted {
            log!("música: o app recusou o comando {command:?}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(id: &str, playing: bool) -> Source {
        Source { id: id.into(), name: id.into(), playing }
    }

    fn pick(c: &mut Chooser, sources: &[Source], now: Instant) -> String {
        c.choose(sources, "", now).map(|i| sources[i].id.clone()).unwrap_or_default()
    }

    #[test]
    fn playing_app_keeps_its_place() {
        let mut c = Chooser::default();
        let t = Instant::now();
        assert_eq!(pick(&mut c, &[src("a", false), src("b", true)], t), "b");
        assert_eq!(pick(&mut c, &[src("a", true), src("b", true)], t), "b");
    }

    #[test]
    fn pausing_does_not_jump_to_an_app_already_playing() {
        let mut c = Chooser::default();
        let t = Instant::now();
        pick(&mut c, &[src("a", true)], t);
        pick(&mut c, &[src("a", true), src("b", true)], t);
        let paused = [src("a", false), src("b", true)];
        assert_eq!(pick(&mut c, &paused, t), "a");
        assert_eq!(pick(&mut c, &paused, t + Duration::from_secs(5)), "a");
        assert_eq!(pick(&mut c, &paused, t + Duration::from_secs(11)), "b");
    }

    #[test]
    fn another_app_starting_takes_over_a_paused_one() {
        let mut c = Chooser::default();
        let t = Instant::now();
        pick(&mut c, &[src("a", false), src("b", false)], t);
        assert_eq!(pick(&mut c, &[src("a", false), src("b", true)], t), "b");
    }

    #[test]
    fn a_source_picked_by_hand_stays_until_it_closes() {
        let mut c = Chooser::default();
        let t = Instant::now();
        let both = [src("a", false), src("b", true)];
        pick(&mut c, &both, t);
        c.pin("a".into());
        assert_eq!(pick(&mut c, &both, t), "a");
        assert_eq!(pick(&mut c, &both, t + Duration::from_secs(60)), "a");
        assert_eq!(pick(&mut c, &[src("b", true)], t), "b");
        assert_eq!(pick(&mut c, &[], t), "");
    }

    #[test]
    fn browsers_stay_hidden_until_recognized() {
        let mut b = Browsers::default();
        let t = Instant::now();
        assert!(b.update("Chrome", "Musica", "Fulana", true, t));
        assert!(!b.update("Chrome", "Musica", "Fulana", true, t));
        assert!(b.site("Chrome").is_none() && b.undecided("Chrome", t));
        // Still unknown much later: looks again, but only while it plays.
        assert!(!b.update("Chrome", "Musica", "Fulana", false, t + ASK_AGAIN));
        assert!(b.update("Chrome", "Musica", "Fulana", true, t + ASK_AGAIN));
        b.learn("Chrome", "Musica", "Fulana", "YouTube Music");
        assert_eq!(b.site("Chrome"), Some("YouTube Music"));
        // A story in the same browser never inherits the name of the music site.
        assert!(!b.update("Chrome", "Story de alguem", "", true, t));
        assert_eq!(b.site("Chrome"), None);
        assert!(!b.undecided("Chrome", t + GAP));
        assert!(!b.update("Chrome", "Musica", "Fulana", true, t));
        assert_eq!(b.site("Chrome"), Some("YouTube Music"));
    }

    #[test]
    fn position_moves_on_since_the_last_report() {
        assert_eq!(current_position(10_000, 60_000, true, 2_000), 12_000);
        assert_eq!(current_position(10_000, 60_000, false, 2_000), 10_000);
        assert_eq!(current_position(59_000, 60_000, true, 9_000), 60_000);
        assert_eq!(current_position(10_000, 60_000, true, i64::MAX / 10_000), 10_000);
    }

    #[test]
    fn names_and_commands() {
        assert_eq!(app_name("Spotify.exe"), "Spotify");
        assert_eq!(app_name("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "Spotify");
        assert_eq!(app_name("Chrome._crx_cinhimbnkkaeohfgghhklpknlkffjgod"), "YouTube Music");
        assert_eq!(app_name(r"C:\Apps\MeuPlayer.exe"), "MeuPlayer");
        let parse = |s| serde_json::from_str::<Command>(s).ok();
        assert_eq!(parse(r#"{"action":"next"}"#), Some(Command::Next));
        assert_eq!(parse(r#"{"action":"seek","value":1500}"#), Some(Command::Seek { value: 1500.0 }));
        assert_eq!(parse(r#"{"action":"format_disk"}"#), None);
    }

    /// Reads whatever is playing on this PC: `cargo test live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live() {
        let (tx, rx) = watch::channel(None);
        let art = Arc::new(Mutex::new(None));
        let panels = Arc::new(AtomicUsize::new(1));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut worker = Worker::new(Arc::new(AppState::new()), tx, art.clone(), panels);
        for _ in 0..4 {
            let start = Instant::now();
            if let Some(state) = worker.read() {
                worker.publish(state);
            }
            println!("read em {:?}", start.elapsed());
            std::thread::sleep(POLL);
        }
        println!("{}", rx.borrow().as_ref().map(|s| s.to_json()).unwrap_or_default());
        let art = art.lock().unwrap();
        if let Some(art) = art.as_ref() {
            println!("capa: {} {} bytes", art.content_type, art.bytes.len());
        }
    }
}
