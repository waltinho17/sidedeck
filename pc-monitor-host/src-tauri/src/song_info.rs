//! What Windows doesn't tell about a song playing in a browser: which site it
//! is (the media session only says "Chrome") and a sharp cover (browsers hand
//! over a 120 px thumbnail).
//!
//! - The site comes from the names of the open tabs, read on this PC only.
//! - The cover is looked up by title and artist in the public Deezer and
//!   iTunes catalogs, only if the user leaves that option on.
//! - A YouTube video's own picture comes from YouTube, by the video's id in
//!   the address bar. No other service is told what is being watched.
//!
//! Both can take a second, so they run on a thread of their own.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use serde_json::Value;
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Foundation::{AsyncStatus, IAsyncInfo, Uri};
use windows::Storage::Streams::DataReader;
use windows::Web::Http::HttpClient;
use windows::Win32::Foundation::HWND;
use windows::Win32::Globalization::{NormalizationD, NormalizeString};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationValuePattern, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_TabItemControlTypeId, UIA_ValuePatternId, UIA_CONTROLTYPE_ID,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowTextW, IsWindowVisible};

const HTTP_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_COVER_BYTES: u32 = 4 * 1024 * 1024;
/// The tab gets the new song's title a little after the media session does.
const SITE_READS_MS: [u64; 4] = [150, 1200, 3500, 8000];
/// Browsers hold back the title of background tabs, sometimes for a minute:
/// keep looking every so often before settling for "not a music site".
const SITE_RETRY: Duration = Duration::from_secs(10);
const SITE_RETRIES: u32 = 12;
const CACHED_COVERS: usize = 30;

const BROWSERS: [&str; 6] = ["Chrome", "Edge", "Brave", "Opera", "Firefox", "Vivaldi"];

pub const YOUTUBE: &str = "YouTube";
pub const YOUTUBE_MUSIC: &str = "YouTube Music";

/// The sites whose sound is shown on the panel. How each one signs its tab titles. "YouTube Music" comes before "YouTube".
const SITES: [(&str, &str); 8] = [
    ("youtube music", YOUTUBE_MUSIC),
    ("youtube", YOUTUBE),
    ("soundcloud", "SoundCloud"),
    ("deezer", "Deezer"),
    ("apple music", "Apple Music"),
    ("tidal", "TIDAL"),
    ("amazon music", "Amazon Music"),
    ("spotify", "Spotify"),
];

pub fn is_browser(app_name: &str) -> bool {
    BROWSERS.contains(&app_name)
}

/// A song in one browser. A new one replaces the previous of the same source.
#[derive(Clone)]
pub struct Job {
    pub source: String,
    pub title: String,
    pub artist: String,
    /// Already recognized before: only the cover is missing.
    pub site: Option<&'static str>,
    /// Look the cover up online, once the site is known.
    pub cover: bool,
}

pub enum Answer {
    Site(&'static str),
    Cover(Vec<u8>),
}

pub fn start() -> (Sender<Job>, Receiver<(Job, Answer)>) {
    let (jobs, job_rx) = mpsc::channel::<Job>();
    let (answer_tx, answers) = mpsc::channel();
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        run(job_rx, answer_tx);
    });
    (jobs, answers)
}

/// When to look at the tabs for the `n`th time, counted from the job.
fn read_at(n: usize) -> Option<Duration> {
    if let Some(ms) = SITE_READS_MS.get(n) {
        return Some(Duration::from_millis(*ms));
    }
    let retry = (n - SITE_READS_MS.len()) as u32 + 1;
    (retry <= SITE_RETRIES).then(|| SITE_RETRY * retry + Duration::from_secs(8))
}

struct Pending {
    job: Job,
    since: Instant,
    reads: usize,
}

impl Pending {
    fn due(&self) -> Option<Instant> {
        match self.job.site {
            // The address bar is read while the tab shows the video's title.
            Some(YOUTUBE) => return SITE_READS_MS.get(self.reads).map(|ms| self.since + Duration::from_millis(*ms)),
            Some(_) => return Some(self.since),
            None => {}
        }
        read_at(self.reads).map(|after| self.since + after)
    }
}

fn run(jobs: Receiver<Job>, answers: Sender<(Job, Answer)>) {
    let mut covers: VecDeque<(String, Option<Vec<u8>>)> = VecDeque::new();
    let mut pending: Vec<Pending> = Vec::new();
    loop {
        pending.retain(|p| p.due().is_some());
        let next = pending.iter().filter_map(Pending::due).min();
        let pause = next.map_or(Duration::from_secs(3600), |at| at.saturating_duration_since(Instant::now()));
        match jobs.recv_timeout(pause) {
            Ok(first) => {
                for job in std::iter::once(first).chain(jobs.try_iter()) {
                    pending.retain(|p| p.job.source != job.source);
                    pending.push(Pending { job, since: Instant::now(), reads: 0 });
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        let Some(index) = pending.iter().position(|p| p.due().is_some_and(|at| at <= now)) else { continue };
        if pending[index].job.site.is_none() {
            let Some(site) = find_site(&pending[index].job.title, &pending[index].job.artist) else {
                pending[index].reads += 1;
                continue;
            };
            pending[index].job.site = Some(site);
            let _ = answers.send((pending[index].job.clone(), Answer::Site(site)));
        }
        let job = pending[index].job.clone();
        let key = format!("{}\n{}", job.title, job.artist);
        let mut video = None;
        if job.cover && job.site == Some(YOUTUBE) && !covers.iter().any(|(k, _)| *k == key) {
            video = find_video(&job.title, &job.artist);
            if video.is_none() {
                // The tab may not show the new video yet, or is in the background.
                pending[index].reads += 1;
                continue;
            }
        }
        pending.swap_remove(index);
        if !job.cover {
            continue;
        }
        if !covers.iter().any(|(k, _)| *k == key) {
            if covers.len() == CACHED_COVERS {
                covers.pop_front();
            }
            // A failed request (offline) isn't remembered as "no cover".
            let found = match &video {
                Some(id) => video_cover(id),
                None => find_cover(&job.title, &job.artist),
            };
            if let Ok(found) = found {
                covers.push_back((key.clone(), found));
            }
        }
        if let Some((_, Some(bytes))) = covers.iter().find(|(k, _)| *k == key) {
            let _ = answers.send((job, Answer::Cover(bytes.clone())));
        }
    }
}

/* ---------- Site ---------- */

fn site_of_tab(tab: &str, title: &str, artist: &str) -> Option<&'static str> {
    let tab = tab.to_lowercase();
    let title = title.trim().to_lowercase();
    let artist = artist.trim().to_lowercase();
    // Pages that don't describe what they play (a chat, a story) come with
    // the page's name as the title and no artist.
    if title.is_empty() || artist.is_empty() || !tab.contains(&title) {
        return None;
    }
    // Without the song's own name, which may well mention some site.
    let rest = tab.replacen(&title, "", 1);
    if let Some((_, name)) = SITES.iter().find(|(mark, _)| rest.contains(mark)) {
        return Some(name);
    }
    // Spotify's web player: "Song • Artist", with no name of its own.
    let by = rest.trim_start().strip_prefix('•')?;
    by.trim_start().starts_with(&artist).then_some("Spotify")
}

/// The visible windows of browsers (and of other programs built like them).
fn browser_windows() -> Vec<HWND> {
    let mut windows: Vec<HWND> = Vec::new();
    for class in [w!("Chrome_WidgetWin_1"), w!("MozillaWindowClass")] {
        let mut previous = HWND::default();
        while let Ok(window) = unsafe { FindWindowExW(None, previous, class, PCWSTR::null()) } {
            if window.is_invalid() {
                break;
            }
            if unsafe { IsWindowVisible(window) }.as_bool() {
                windows.push(window);
            }
            previous = window;
        }
    }
    windows
}

/// The site playing the song, if it's in the active tab of `window`, which
/// the window is named after.
fn site_of_window(window: HWND, title: &str, artist: &str) -> Option<&'static str> {
    let mut text = [0u16; 512];
    let length = unsafe { GetWindowTextW(window, &mut text) } as usize;
    // Other Chromium-based programs use the same window class.
    let name = String::from_utf16_lossy(&text[..length]);
    let browser = BROWSERS.iter().any(|b| name.contains(b));
    browser.then(|| site_of_tab(&name, title, artist)).flatten()
}

fn find_site(title: &str, artist: &str) -> Option<&'static str> {
    let windows = browser_windows();
    // The active tabs are free to read. The others need UI Automation.
    let named = windows.iter().find_map(|window| site_of_window(*window, title, artist));
    named.or_else(|| {
        let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL) }.ok()?;
        windows.iter().find_map(|window| {
            let tabs = tab_names(&automation, *window).unwrap_or_default();
            tabs.iter().find_map(|tab| site_of_tab(tab, title, artist))
        })
    })
}

/// Names of the tabs of a browser window. Never goes into the page itself:
/// that's slow, and would make the browser turn on accessibility for it.
fn tab_names(automation: &IUIAutomation, window: HWND) -> windows::core::Result<Vec<String>> {
    let mut names = Vec::new();
    walk_browser(automation, window, |kind, element| {
        if kind == UIA_TabItemControlTypeId {
            names.push(unsafe { element.CurrentName() }?.to_string());
        }
        Ok(false)
    })?;
    Ok(names)
}

/// Visits the browser's own controls, outside the page, until `visit` returns
/// true.
fn walk_browser(
    automation: &IUIAutomation,
    window: HWND,
    mut visit: impl FnMut(UIA_CONTROLTYPE_ID, &IUIAutomationElement) -> windows::core::Result<bool>,
) -> windows::core::Result<()> {
    unsafe {
        let walker = automation.ControlViewWalker()?;
        let mut queue = VecDeque::from([automation.ElementFromHandle(window)?]);
        let mut visited = 0;
        while let Some(parent) = queue.pop_front() {
            let mut child = walker.GetFirstChildElement(&parent);
            while let Ok(element) = child {
                visited += 1;
                if visited > 600 {
                    return Ok(());
                }
                let kind = element.CurrentControlType()?;
                if visit(kind, &element)? {
                    return Ok(());
                }
                if kind != UIA_TabItemControlTypeId && kind != UIA_DocumentControlTypeId {
                    queue.push_back(element.clone());
                }
                child = walker.GetNextSiblingElement(&element);
            }
        }
    }
    Ok(())
}

/* ---------- YouTube video ---------- */

/// Id of the video in a YouTube address, as the address bar shows it (often
/// without "https://www.").
fn video_id(address: &str) -> Option<String> {
    let address = address.trim();
    let address = address.strip_prefix("https://").unwrap_or(address);
    let path = address.strip_prefix("www.").unwrap_or(address).strip_prefix("youtube.com/")?;
    let id = match path.strip_prefix("shorts/") {
        Some(rest) => rest.split(['?', '&', '/', '#']).next()?,
        None => path.strip_prefix("watch?")?.split(['&', '#']).find_map(|pair| pair.strip_prefix("v="))?,
    };
    let valid = id.len() == 11 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    valid.then(|| id.to_string())
}

/// The video playing, when it's in the active tab of some window: the only
/// address a browser shows.
fn find_video(title: &str, artist: &str) -> Option<String> {
    let window = browser_windows().into_iter().find(|w| site_of_window(*w, title, artist) == Some(YOUTUBE))?;
    let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL) }.ok()?;
    let mut id = None;
    let _ = walk_browser(&automation, window, |kind, element| {
        if kind == UIA_EditControlTypeId {
            let value: windows::core::Result<IUIAutomationValuePattern> =
                unsafe { element.GetCurrentPatternAs(UIA_ValuePatternId) };
            id = value.and_then(|v| unsafe { v.CurrentValue() }).ok().and_then(|text| video_id(&text.to_string()));
        }
        Ok(id.is_some())
    });
    id
}

/// The sharpest picture YouTube has of the video; not all have every size.
fn video_cover(id: &str) -> windows::core::Result<Option<Vec<u8>>> {
    let client = HttpClient::new()?;
    let mut result = Ok(None);
    for size in ["maxresdefault", "hq720", "mqdefault"] {
        result = get(&client, &format!("https://i.ytimg.com/vi/{id}/{size}.jpg")).map(Some);
        if result.is_ok() {
            break;
        }
    }
    result
}

/* ---------- Cover ---------- */

/// Lowercase letters and digits only, without accents, words separated by
/// one space: "Só Fé (Ao Vivo)" -> "so fe ao vivo".
fn normalize(text: &str) -> String {
    let source: Vec<u16> = text.encode_utf16().collect();
    let mut buffer = vec![0u16; source.len() * 4 + 16];
    let length = unsafe { NormalizeString(NormalizationD, &source, Some(&mut buffer)) };
    let split = if length > 0 { String::from_utf16_lossy(&buffer[..length as usize]) } else { text.into() };
    let letters: String = split
        .to_lowercase()
        .chars()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    letters.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The title without "(Official Video)" and the like. Brackets that say which
/// recording it is, such as "(Ao Vivo)", stay.
fn clean_title(title: &str) -> String {
    const NOISE: [&str; 12] = [
        "official", "oficial", "remaster", "video", "clipe", "lyric", "audio", "visualizer", "feat", "ft", "prod", "hd",
    ];
    let mut out = String::new();
    let mut rest = title;
    while let Some(start) = rest.find(['(', '[']) {
        let Some(length) = rest[start..].find([')', ']']) else { break };
        let end = start + length + 1;
        out.push_str(&rest[..start]);
        let inside = normalize(&rest[start..end]);
        if !inside.split(' ').any(|word| NOISE.iter().any(|n| word == *n || (n.len() > 4 && word.starts_with(n)))) {
            out.push_str(&rest[start..end]);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    // "Song - Remastered 2011", as the catalogs write it.
    if let Some((song, version)) = out.rsplit_once(" - ") {
        if normalize(version).contains("remaster") {
            out.truncate(song.len());
        }
    }
    out.trim().to_string()
}

/// One of the artists of the song is one of the candidate's.
fn same_artist(wanted: &str, candidate: &str) -> bool {
    let people = |text: &str| -> Vec<String> {
        text.to_lowercase()
            .replace(" feat. ", ",")
            .replace(" ft. ", ",")
            .replace(" e ", ",")
            .replace(" and ", ",")
            .replace(" x ", ",")
            .split([',', '&', ';', '/'])
            .map(normalize)
            .filter(|name| !name.is_empty())
            .collect()
    };
    let whole = normalize(wanted) == normalize(candidate);
    whole || people(wanted).iter().any(|a| people(candidate).contains(a))
}

/// Ways to read the song: as reported and, for videos called "Artist -
/// Song", split that way (the reported artist is then just the channel).
fn readings(title: &str, artist: &str) -> Vec<(String, String)> {
    let title = clean_title(title);
    let mut all = Vec::new();
    if let Some((left, right)) = title.split_once(" - ") {
        all.push((right.trim().to_string(), left.trim().to_string()));
    }
    if !artist.trim().is_empty() {
        all.insert(0, (title, artist.to_string()));
    }
    all
}

/// Image address of the first result that is surely the same song; a wrong
/// cover is worse than a small one.
fn matching_cover(results: &Value, deezer: bool, title: &str, artist: &str) -> Option<String> {
    let wanted = normalize(title);
    let list = results.get(if deezer { "data" } else { "results" })?.as_array()?;
    list.iter().find_map(|item| {
        let text = |path: &str| item.pointer(path).and_then(Value::as_str).unwrap_or_default();
        let (name, by, image) = if deezer {
            (text("/title"), text("/artist/name"), text("/album/cover_big").to_string())
        } else {
            (text("/trackName"), text("/artistName"), text("/artworkUrl100").replace("100x100bb", "600x600bb"))
        };
        let same = !wanted.is_empty() && normalize(&clean_title(name)) == wanted && same_artist(artist, by);
        (same && trusted_image(&image)).then_some(image)
    })
}

fn trusted_image(url: &str) -> bool {
    let host = url.strip_prefix("https://").and_then(|rest| rest.split('/').next()).unwrap_or_default();
    host.ends_with(".dzcdn.net") || host.ends_with(".mzstatic.com")
}

fn find_cover(title: &str, artist: &str) -> windows::core::Result<Option<Vec<u8>>> {
    let client = HttpClient::new()?;
    for (title, artist) in readings(title, artist) {
        let query = Uri::EscapeComponent(&HSTRING::from(format!("{title} {artist}")))?;
        for (deezer, address) in [
            (true, format!("https://api.deezer.com/search?limit=8&q={query}")),
            (false, format!("https://itunes.apple.com/search?media=music&entity=song&limit=8&country=BR&term={query}")),
        ] {
            let body = get(&client, &address)?;
            let results = serde_json::from_slice(&body).unwrap_or_default();
            if let Some(image) = matching_cover(&results, deezer, &title, &artist) {
                return get(&client, &image).map(Some);
            }
        }
    }
    Ok(None)
}

fn settle(operation: &impl Interface) -> windows::core::Result<()> {
    let info: IAsyncInfo = operation.cast()?;
    let start = Instant::now();
    while info.Status()? == AsyncStatus::Started {
        if start.elapsed() > HTTP_TIMEOUT {
            let _ = info.Cancel();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn get(client: &HttpClient, address: &str) -> windows::core::Result<Vec<u8>> {
    let request = client.GetBufferAsync(&Uri::CreateUri(&HSTRING::from(address))?)?;
    settle(&request)?;
    let buffer = request.GetResults()?;
    let mut bytes = vec![0u8; buffer.Length()?.min(MAX_COVER_BYTES) as usize];
    DataReader::FromBuffer(&buffer)?.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_the_site_in_the_tab() {
        let site = |tab, title| site_of_tab(tab, title, "Fulana");
        assert_eq!(site("Te Amo | YouTube Music - Reprodução de áudio", "Te Amo"), Some("YouTube Music"));
        assert_eq!(site("(83) Te Amo - YouTube - Google Chrome", "Te Amo"), Some("YouTube"));
        assert_eq!(site("Te Amo • Fulana", "Te Amo"), Some("Spotify"));
        assert_eq!(site("(83) YouTube", "Te Amo"), None);
        assert_eq!(site("YouTube Killed Me - notas", "YouTube Killed Me"), None);
    }

    #[test]
    fn ordinary_pages_are_not_music() {
        assert_eq!(site_of_tab("(2) Instagram • Mensagens", "Instagram", ""), None);
        assert_eq!(site_of_tab("Instagram • Mensagens", "Instagram", "Fulana"), None);
        assert_eq!(site_of_tab("Como usar o Instagram - YouTube", "Instagram", ""), None);
        assert_eq!(site_of_tab("Fulana - WhatsApp - Google Chrome", "Fulana", "WhatsApp"), None);
        assert_eq!(site_of_tab("Live - Twitch", "Live", "Fulana"), None);
    }

    #[test]
    fn finds_the_video_in_the_address() {
        let id = Some("2aZN2DvMeHE".to_string());
        assert_eq!(video_id("youtube.com/watch?v=2aZN2DvMeHE"), id);
        assert_eq!(video_id("https://www.youtube.com/watch?list=RD1&v=2aZN2DvMeHE&t=10s"), id);
        assert_eq!(video_id("youtube.com/shorts/2aZN2DvMeHE?feature=share"), id);
        assert_eq!(video_id("youtube.com/watch?v=../../x"), None);
        assert_eq!(video_id("evil.com/youtube.com/watch?v=2aZN2DvMeHE"), None);
        assert_eq!(video_id("pesquisa qualquer"), None);
    }

    #[test]
    fn stops_looking_at_the_tabs() {
        assert_eq!(read_at(0), Some(Duration::from_millis(150)));
        assert_eq!(read_at(4), Some(Duration::from_secs(18)));
        assert_eq!(read_at(100), None);
    }

    #[test]
    fn compares_songs() {
        assert_eq!(normalize("SÓ FÉ, Coração!"), "so fe coracao");
        assert_eq!(clean_title("Hello (Official Music Video)"), "Hello");
        assert_eq!(clean_title("Hello (Ao Vivo) [Clipe Oficial]"), "Hello (Ao Vivo)");
        assert_eq!(clean_title("Hello (Remastered 2011)"), clean_title("Hello - 2011 Remaster"));
        assert!(same_artist("Ticia Rebecca", "TÍCIA REBECCA"));
        assert!(same_artist("Hungria Hip Hop, MC Paulin da Capital e MC Lipi", "Hungria Hip Hop"));
        assert!(!same_artist("Queen", "Queen Tribute Band"));
        let live = serde_json::json!({"data":[{"title":"Hello","artist":{"name":"Adele"},"album":{"cover_big":"https://cdn-images.dzcdn.net/a.jpg"}}]});
        assert!(matching_cover(&live, true, "Hello", "Adele").is_some());
        assert!(matching_cover(&live, true, "Hello (Ao Vivo)", "Adele").is_none());
        assert!(!trusted_image("https://evil.com/.dzcdn.net/a.jpg"));
    }

    /// Real lookups: `cargo test live_song -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_song_info() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        for (title, artist) in [
            ("Te Amo Ao Quadrado", "Ticia Rebecca"),
            ("You're The Only Place I Need", "November Kid"),
            ("Eu Sou Brasileiro (Ao Vivo)", "Hungria Hip Hop, MC Paulin da Capital e MC Lipi"),
            ("Bohemian Rhapsody (Remastered 2011)", "Queen"),
            ("Adele - Hello (Official Music Video)", "Adele"),
            ("SÓ FÉ, DEUS ME GUIA - MC Paulin da Capital e MC Lipi - Vista da Laje (Love Funk) DJ GM e Oldilla", "Love Funk"),
        ] {
            let start = Instant::now();
            let cover = find_cover(title, artist).map(|c| c.map(|b| b.len()));
            println!("{title}: {cover:?} em {:?}", start.elapsed());
        }
    }
}
