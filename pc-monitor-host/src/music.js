/* Now-playing line at the bottom of the panel and the full player it opens.
 * The PC sends the state ({type:"media"}, see media.rs); touches go back as
 * {action:...}. main.js wires both ends. */

import { APP_ICONS } from "./app-icons.js";

const svg = (body, fill = false) =>
  `<svg viewBox="0 0 24 24" ${fill ? 'fill="currentColor"' : 'fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"'} aria-hidden="true">${body}</svg>`;

const ICON = {
  play: svg('<path d="M7 5.1v13.8c0 .8.9 1.3 1.5.9l11.2-6.9a1 1 0 0 0 0-1.8L8.5 4.2C7.9 3.8 7 4.3 7 5.1z"/>', true),
  pause: svg('<rect x="5.5" y="4.5" width="4.5" height="15" rx="1.3"/><rect x="14" y="4.5" width="4.5" height="15" rx="1.3"/>', true),
  next: svg('<path d="M2.5 6.7v10.6c0 .8.9 1.3 1.6.8l7.4-5.1v4.3c0 .8.9 1.3 1.6.8l7.9-5.3a1 1 0 0 0 0-1.6l-7.9-5.3c-.7-.5-1.6 0-1.6.8V11L4.1 5.9c-.7-.5-1.6 0-1.6.8z"/>', true),
  shuffle: svg('<path d="M16 3h5v5M4 20 21 3M21 16v5h-5M15 15l6 6M4 4l5 5"/>'),
  repeat: svg('<path d="M17 1l4 4-4 4M3 11V9a4 4 0 0 1 4-4h14M7 23l-4-4 4-4M21 13v2a4 4 0 0 1-4 4H3"/>'),
  volume: svg('<path d="M11 5 6 9H2v6h4l5 4zM15.5 8.5a5 5 0 0 1 0 7M19 5a10 10 0 0 1 0 14"/>'),
  muted: svg('<path d="M11 5 6 9H2v6h4l5 4zM22 9l-6 6M16 9l6 6"/>'),
  back: svg('<path d="M3 4.6v4h4M3.6 8.6A9 9 0 1 1 3 13"/><text x="12" y="15.6" class="skip-label">10</text>'),
  forward: svg('<path d="M21 4.6v4h-4M20.4 8.6A9 9 0 1 0 21 13"/><text x="12" y="15.6" class="skip-label">30</text>'),
  close: svg('<path d="M5 9l7 7 7-7"/>'),
  note: svg('<path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/>'),
};

/** Logo of the app in the color of the text; a note for the ones without. */
function appIcon(name) {
  return APP_ICONS[name] ? svg(`<path d="${APP_ICONS[name]}"/>`, true) : ICON.note;
}

const TEXT = {
  "pt-BR": {
    open: "Abrir o player", close: "Voltar ao painel", play: "Tocar", pause: "Pausar", next: "Próxima", previous: "Anterior",
    shuffle: "Ordem aleatória", repeat: "Repetir", back: "Voltar 10 segundos", forward: "Avançar 30 segundos", volume: "Volume do PC", mute: "Silenciar o PC", seek: "Posição na música",
  },
  en: {
    open: "Open the player", close: "Back to the panel", play: "Play", pause: "Pause", next: "Next", previous: "Previous",
    shuffle: "Shuffle", repeat: "Repeat", back: "Back 10 seconds", forward: "Forward 30 seconds", volume: "PC volume", mute: "Mute the PC", seek: "Position in the song",
  },
};

const FONTS = {
  inter: '"Inter", "Segoe UI", Roboto, sans-serif',
  figtree: '"Figtree", "Segoe UI", Roboto, sans-serif',
  panel: "var(--font-family)",
};

const DEFAULTS = {
  enabled: false, models: [], style: "card", scroll: "auto", font: "inter", scale: 1,
  on_screensaver: true, hide_paused: false, auto_close_s: 30,
};

const MARQUEE_PX_PER_S = 38;
/** Moving at 60 fps keeps a whole core of a weak phone busy, for as long as
 *  the music plays; at this speed half of it looks the same. */
const MARQUEE_FPS = 30;
/** Part of each lap spent resting at the start (mq-lap in music.css). */
const MARQUEE_REST = 0.2;
const HIDE_PAUSED_MS = 20000;
/** A touch on the panel brings a line hidden by the pause back for a while. */
const PEEK_MS = 10000;
/** After a touch the PC needs a moment to report the new state; until then
 *  what was asked for wins, so controls don't flicker back. */
const SETTLE_MS = 1500;
const VOLUME_SEND_MS = 80;
/** Covers narrower than this look blocky in the player. */
const SMALL_ART = 250;

let config = { ...DEFAULTS };
let mode = "full";
let media = { active: false };
let receivedAt = 0;
let pausedAt = 0;
let peekUntil = 0;
let words = TEXT["pt-BR"];
let send = () => false;
let onLayout = () => {};

let bar;
let player;
let shownArt = null;
let openTimer = null;
let autoCloseTimer = null;
let volumeTimer = null;
let lastBarHeight = 0;
/** What the user just asked for: key -> { value, until }. */
const asked = {};

const $ = (selector, root = document) => root.querySelector(selector);

function setText(node, value) {
  if (node.textContent !== value) node.textContent = value;
}

function setHtml(node, key, html) {
  if (node.dataset.icon === key) return;
  node.dataset.icon = key;
  node.innerHTML = html;
}

function ask(key, value) {
  asked[key] = { value, until: performance.now() + SETTLE_MS };
}

/** The value to show: what was just asked for, or what the PC reported. */
function current(key) {
  const pending = asked[key];
  return pending && performance.now() < pending.until ? pending.value : media[key];
}

function position() {
  const pending = asked.position_ms;
  if (pending && performance.now() < pending.until) return pending.value;
  let now = media.position_ms || 0;
  if (media.playing && current("playing")) now += performance.now() - receivedAt;
  return media.duration_ms ? Math.min(now, media.duration_ms) : now;
}

function time(ms) {
  const total = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = String(total % 60).padStart(2, "0");
  return h ? `${h}:${String(m).padStart(2, "0")}:${s}` : `${m}:${s}`;
}

/* ---------- Running text ---------- */

/** Fills `box` with `text`, running it in a loop when it doesn't fit (or
 *  always). Only a transform is animated, so the phone's GPU does the work. */
function marquee(box, text, always = false) {
  const width = box.clientWidth;
  const key = `${text}|${width}|${always}|${getComputedStyle(box).font}`;
  if (box.dataset.key === key) return;
  box.dataset.key = key;

  const copy = () => {
    const span = document.createElement("span");
    span.className = "mq-copy";
    span.textContent = text;
    return span;
  };
  const track = document.createElement("span");
  track.className = "mq-track";
  track.append(copy());
  box.replaceChildren(track);
  box.classList.remove("running", "nonstop");
  if (!width || !text) return;

  const textWidth = track.firstChild.getBoundingClientRect().width;
  if (!always && textWidth <= width + 1) return;
  const gap = parseFloat(getComputedStyle(box).fontSize) * 3;
  const step = textWidth + gap;
  // Enough copies that the end never shows a hole.
  for (let i = 0; i < Math.ceil(width / step); i++) {
    const extra = copy();
    extra.setAttribute("aria-hidden", "true");
    track.append(extra);
  }
  track.style.setProperty("--mq-gap", `${gap}px`);
  track.style.setProperty("--mq-shift", `${-step}px`);
  const seconds = step / MARQUEE_PX_PER_S;
  const lap = always ? seconds : seconds / (1 - MARQUEE_REST);
  track.style.setProperty("--mq-time", `${lap.toFixed(1)}s`);
  track.style.setProperty("--mq-steps", String(Math.round(seconds * MARQUEE_FPS)));
  box.classList.add("running");
  box.classList.toggle("nonstop", always);
}

/* ---------- Cover ---------- */

/** The cover shrunk to a few pixels and stretched back is a blur that costs
 *  nothing while the player is open. Bright covers get a darker veil, so the
 *  white text is readable over any of them. */
function paintBackdrop(image) {
  const canvas = $(".mp-backdrop", player);
  const ctx = canvas.getContext("2d");
  canvas.width = 64;
  canvas.height = 36;
  let veil = 0.55;
  if (image) {
    const tiny = document.createElement("canvas");
    tiny.width = 6;
    tiny.height = 4;
    const small = tiny.getContext("2d", { willReadFrequently: true });
    small.imageSmoothingQuality = "high";
    small.drawImage(image, 0, 0, 6, 4);
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(tiny, 0, 0, 64, 36);
    const { data } = small.getImageData(0, 0, 6, 4);
    let light = 0;
    for (let i = 0; i < data.length; i += 4) light += 0.21 * data[i] + 0.72 * data[i + 1] + 0.07 * data[i + 2];
    veil = 0.38 + 0.34 * (light / (24 * 255));
  } else {
    ctx.fillStyle = "#26262e";
    ctx.fillRect(0, 0, 64, 36);
  }
  player.style.setProperty("--mp-veil", veil.toFixed(2));
}

/** Browsers hand over a 120 px cover. When no better one was found, enlarge
 *  it here once: the canvas' resampling shows no blocks, unlike the fast one
 *  used to draw pages. */
function smoothArt(image, covers) {
  let source = image;
  for (const scale of [2, 4]) {
    const canvas = document.createElement("canvas");
    canvas.width = image.naturalWidth * scale;
    canvas.height = image.naturalHeight * scale;
    const ctx = canvas.getContext("2d");
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(source, 0, 0, canvas.width, canvas.height);
    source = canvas;
  }
  const url = source.toDataURL("image/jpeg", 0.92);
  covers.forEach((cover) => ($("img", cover).src = url));
}

function showArt(id) {
  if (id === shownArt) return;
  shownArt = id;
  const covers = document.querySelectorAll(".music-cover");
  const apply = (image) => {
    covers.forEach((cover) => {
      const img = $("img", cover);
      cover.classList.toggle("empty", !image);
      if (image) img.src = image.src;
      else img.removeAttribute("src");
    });
    paintBackdrop(image);
  };
  if (!id) {
    apply(null);
    return;
  }
  const image = new Image();
  image.onload = () => {
    if (id !== shownArt) return;
    apply(image);
    if (image.naturalWidth < SMALL_ART) smoothArt(image, covers);
  };
  image.onerror = () => id === shownArt && apply(null);
  image.src = `/api/media/art?v=${id}`;
}

/* ---------- Commands ---------- */

function togglePlay() {
  const play = !current("playing");
  if (!send({ action: play ? "play" : "pause" })) return;
  // Freeze or resume the clock from what is on screen right now.
  media.position_ms = position();
  receivedAt = performance.now();
  ask("playing", play);
  render();
}

function skip(action) {
  if (send({ action })) delete asked.position_ms;
}

/** Jumps from what is on screen, so quick taps add up. */
function jump(seconds) {
  const target = Math.max(0, Math.min(media.duration_ms - 1000, position() + seconds * 1000));
  if (send({ action: "seek", value: target })) ask("position_ms", target);
}

const REPEAT_NEXT = { none: "list", list: "track", track: "none" };

function onPlayerClick(event) {
  const button = event.target.closest("button");
  if (!button) return;
  const action = button.dataset.action;
  if (action === "toggle") togglePlay();
  else if (action === "next" || action === "previous") skip(action);
  else if (action === "jump") jump(Number(button.dataset.seconds));
  else if (action === "close") closePlayer();
  else if (action === "shuffle") {
    const value = !current("shuffle");
    if (send({ action, value })) ask("shuffle", value);
  } else if (action === "repeat") {
    const value = REPEAT_NEXT[current("repeat")] || "none";
    if (send({ action, value })) ask("repeat", value);
  } else if (action === "mute") {
    const value = !current("muted");
    if (send({ action, value })) ask("muted", value);
  } else if (action === "source") {
    send({ action, value: button.dataset.id });
  }
  render();
}

/** Drags send many values: at most one every VOLUME_SEND_MS, always the last. */
function sendVolume(value) {
  ask("volume", value);
  if (value > 0) ask("muted", false);
  if (volumeTimer) return;
  volumeTimer = setTimeout(() => {
    volumeTimer = null;
    send({ action: "volume", value: asked.volume.value });
  }, VOLUME_SEND_MS);
}

/* ---------- Player open/close ---------- */

function isOpen() {
  return player.classList.contains("open");
}

function restartAutoClose() {
  clearTimeout(autoCloseTimer);
  const seconds = Number(config.auto_close_s) || 0;
  if (isOpen() && seconds > 0) autoCloseTimer = setTimeout(closePlayer, seconds * 1000);
}

function openPlayer() {
  if (!media.active || isOpen()) return;
  clearTimeout(openTimer);
  player.hidden = false;
  player.getBoundingClientRect(); // start the slide from below
  player.classList.add("open");
  // Once it covers the screen the panel behind stops being drawn.
  openTimer = setTimeout(() => document.body.classList.add("player-covering"), 320);
  restartAutoClose();
  render();
}

function closePlayer() {
  if (!isOpen()) return;
  clearTimeout(openTimer);
  clearTimeout(autoCloseTimer);
  document.body.classList.remove("player-covering");
  player.classList.remove("open");
  openTimer = setTimeout(() => {
    player.hidden = true;
  }, 320);
  render();
}

/* ---------- Drawing ---------- */

function barVisible() {
  if (!config.enabled || !media.active || !config.models.includes(mode)) return false;
  if (!config.hide_paused || current("playing")) return true;
  const now = performance.now();
  return now - pausedAt < HIDE_PAUSED_MS || now < peekUntil;
}

function renderBar() {
  const visible = barVisible();
  if (bar.hidden === visible) bar.hidden = !visible;
  document.body.classList.toggle("music-on", visible);
  document.body.classList.toggle("music-over-video", config.on_screensaver);
  if (visible) {
    const always = config.scroll === "always";
    bar.dataset.style = config.style === "text" ? "text" : "card";
    bar.classList.toggle("paused", !current("playing"));
    if (config.style === "text") {
      marquee($(".mb-line", bar), [media.title, media.artist].filter(Boolean).join("  —  "), always);
    } else {
      marquee($(".mb-title", bar), media.title, always);
      setText($(".mb-artist-name", bar), media.artist || media.app_name);
      setHtml($(".mb-app", bar), media.app_name, appIcon(media.app_name));
    }
    const playing = current("playing");
    const toggle = $('[data-action="toggle"]', bar);
    setHtml(toggle, playing ? "pause" : "play", playing ? ICON.pause : ICON.play);
    toggle.setAttribute("aria-label", playing ? words.pause : words.play);
    toggle.disabled = !media.can_toggle;
    $('[data-action="next"]', bar).disabled = !media.can_next;
  }
  const height = visible ? bar.offsetHeight : 0;
  if (height !== lastBarHeight) {
    lastBarHeight = height;
    document.documentElement.style.setProperty("--music-bar-height", `${height}px`);
    onLayout(height);
  }
}

function renderSources() {
  const box = $(".mp-sources", player);
  const sources = media.sources || [];
  const key = JSON.stringify([media.app, sources]);
  if (box.dataset.key === key) return;
  box.dataset.key = key;
  box.replaceChildren(
    ...sources.map((source) => {
      // One app: just its name. Several: buttons to pick which to control.
      const node = document.createElement(sources.length > 1 ? "button" : "span");
      node.className = "mp-source";
      node.innerHTML = appIcon(source.name);
      node.append(source.name);
      if (sources.length > 1) {
        node.dataset.action = "source";
        node.dataset.id = source.id;
        node.setAttribute("aria-pressed", String(source.id === media.app));
      }
      return node;
    })
  );
}

function renderPlayer() {
  if (player.hidden) return;
  const playing = current("playing");
  marquee($(".mp-title", player), media.title || media.app_name || "");
  marquee($(".mp-artist", player), [media.artist, media.album !== media.title ? media.album : ""].filter(Boolean).join(" · "));
  player.classList.toggle("paused", !playing);
  renderSources();

  const button = (action) => $(`.mp-controls [data-action="${action}"]`, player);
  const toggle = button("toggle");
  setHtml(toggle, playing ? "pause" : "play", playing ? ICON.pause : ICON.play);
  toggle.setAttribute("aria-label", playing ? words.pause : words.play);
  toggle.disabled = !media.can_toggle;
  button("next").disabled = !media.can_next;
  button("previous").disabled = !media.can_previous;
  // Apps without them (browsers) keep the empty space, so play stays centered.
  const shuffle = button("shuffle");
  shuffle.style.visibility = media.can_shuffle ? "" : "hidden";
  shuffle.setAttribute("aria-pressed", String(current("shuffle") === true));
  const repeat = button("repeat");
  repeat.style.visibility = media.can_repeat ? "" : "hidden";
  repeat.setAttribute("aria-pressed", String(current("repeat") !== "none"));
  repeat.classList.toggle("one", current("repeat") === "track");

  // Long videos are watched in jumps; browsers have no shuffle or repeat, so
  // these take their places.
  const video = media.app_name === "YouTube" && media.can_seek;
  player.classList.toggle("video", video);

  const volume = current("volume");
  const hasVolume = typeof volume === "number";
  $(".mp-volume", player).hidden = !hasVolume;
  if (hasVolume) {
    const muted = current("muted") === true || volume === 0;
    const shown = muted ? 0 : volume;
    const slider = $("#mp-volume", player);
    slider.value = String(Math.round(shown * 100));
    slider.style.setProperty("--fill", `${Math.round(shown * 100)}%`);
    const mute = $('[data-action="mute"]', player);
    setHtml(mute, muted ? "muted" : "volume", muted ? ICON.muted : ICON.volume);
    mute.setAttribute("aria-pressed", String(muted));
    setText($(".mp-volume-value", player), `${Math.round(shown * 100)}%`);
  }
  renderProgress();
}

function renderProgress() {
  if (!media.active) return;
  const duration = media.duration_ms || 0;
  const now = position();
  const ratio = duration ? now / duration : 0;
  if (!bar.hidden) $(".mb-progress i", bar).style.transform = `scaleX(${ratio.toFixed(4)})`;
  if (player.hidden) return;
  $(".mp-progress", player).hidden = !duration;
  if (!duration) return;
  const slider = $("#mp-seek", player);
  slider.max = String(duration);
  slider.value = String(now);
  slider.disabled = !media.can_seek;
  slider.style.setProperty("--fill", `${(ratio * 100).toFixed(2)}%`);
  slider.setAttribute("aria-valuetext", time(now));
  setText($(".mp-now", player), time(now));
  setText($(".mp-total", player), time(duration));
}

function render() {
  renderBar();
  renderPlayer();
  renderProgress();
}

/* ---------- Setup ---------- */

function labelControls() {
  const label = (selector, text) =>
    document.querySelectorAll(selector).forEach((node) => node.setAttribute("aria-label", text));
  label(".mb-open", words.open);
  label('[data-action="next"]', words.next);
  label('[data-action="previous"]', words.previous);
  label('[data-action="close"]', words.close);
  label('[data-action="shuffle"]', words.shuffle);
  label('[data-action="repeat"]', words.repeat);
  label('[data-seconds="-10"]', words.back);
  label('[data-seconds="30"]', words.forward);
  label('[data-action="mute"]', words.mute);
  label("#mp-seek", words.seek);
  label("#mp-volume", words.volume);
}

function build() {
  const cover = (name) => `<span class="music-cover empty ${name}">${ICON.note}<img alt="" draggable="false" /></span>`;
  document.body.insertAdjacentHTML(
    "beforeend",
    `<footer class="music-bar" id="music-bar" hidden>
      <div class="mb-progress"><i></i></div>
      <button type="button" class="mb-open">
        ${cover("mb-cover")}
        <span class="mb-texts"><span class="mb-title marquee"></span><span class="mb-artist"><i class="mb-app"></i><span class="mb-artist-name"></span></span></span>
        <span class="mb-line marquee"></span>
      </button>
      <button type="button" class="mb-btn" data-action="toggle"></button>
      <button type="button" class="mb-btn" data-action="next">${ICON.next}</button>
    </footer>
    <section class="mp" id="music-player" hidden>
      <canvas class="mp-backdrop" aria-hidden="true"></canvas>
      <header class="mp-top">
        <div class="mp-sources"></div>
        <div class="mp-sensors">
          <span class="mp-sensor" id="mp-cpu" hidden>CPU <b></b></span>
          <span class="mp-sensor" id="mp-gpu" hidden>GPU <b></b></span>
          <span class="mp-clock" id="mp-clock"></span>
        </div>
        <button type="button" class="mp-btn mp-close" data-action="close">${ICON.close}</button>
      </header>
      <div class="mp-body">
        <div class="mp-art">${cover("mp-cover")}</div>
        <div class="mp-main">
          <div class="mp-title marquee"></div>
          <div class="mp-artist marquee"></div>
          <div class="mp-progress">
            <input type="range" id="mp-seek" class="mp-range" min="0" max="1" step="1" value="0" />
            <div class="mp-times"><span class="mp-now">0:00</span><span class="mp-total">0:00</span></div>
          </div>
          <div class="mp-controls">
            <button type="button" class="mp-btn mp-side" data-action="shuffle">${ICON.shuffle}</button>
            <button type="button" class="mp-btn mp-jump" data-action="jump" data-seconds="-10">${ICON.back}</button>
            <button type="button" class="mp-btn mp-skip mp-previous" data-action="previous">${ICON.next}</button>
            <button type="button" class="mp-btn mp-toggle" data-action="toggle"></button>
            <button type="button" class="mp-btn mp-skip" data-action="next">${ICON.next}</button>
            <button type="button" class="mp-btn mp-jump" data-action="jump" data-seconds="30">${ICON.forward}</button>
            <button type="button" class="mp-btn mp-side" data-action="repeat">${ICON.repeat}</button>
          </div>
          <div class="mp-volume">
            <button type="button" class="mp-btn mp-mute" data-action="mute"></button>
            <input type="range" id="mp-volume" class="mp-range" min="0" max="100" step="1" value="0" />
            <span class="mp-volume-value"></span>
          </div>
        </div>
      </div>
    </section>`
  );
  bar = $("#music-bar");
  player = $("#music-player");
}

function listen() {
  $(".mb-open", bar).addEventListener("click", openPlayer);
  $('[data-action="toggle"]', bar).addEventListener("click", togglePlay);
  $('[data-action="next"]', bar).addEventListener("click", () => skip("next"));
  player.addEventListener("click", onPlayerClick);

  const seek = $("#mp-seek", player);
  // The song only jumps when the finger lifts; meanwhile the times follow it.
  seek.addEventListener("input", () => {
    ask("position_ms", Number(seek.value));
    asked.position_ms.until = Infinity;
    renderProgress();
  });
  seek.addEventListener("change", () => {
    const value = Number(seek.value);
    if (send({ action: "seek", value })) ask("position_ms", value);
    else delete asked.position_ms;
  });
  // Android took the touch away (a system gesture): go back to the real time.
  seek.addEventListener("touchcancel", () => delete asked.position_ms);
  const volume = $("#mp-volume", player);
  volume.addEventListener("input", () => {
    sendVolume(Number(volume.value) / 100);
    renderPlayer();
  });

  ["pointerdown", "input"].forEach((type) => player.addEventListener(type, restartAutoClose));
  window.addEventListener("keydown", (event) => event.key === "Escape" && closePlayer());

  // Swiping down closes the player, except when it started on a slider.
  let start = null;
  player.addEventListener("touchstart", (event) => {
    const touch = event.touches[0];
    start = event.touches.length === 1 && !event.target.closest(".mp-range") ? { x: touch.clientX, y: touch.clientY } : null;
  }, { passive: true });
  player.addEventListener("touchend", (event) => {
    if (!start) return;
    const touch = event.changedTouches[0];
    const dy = touch.clientY - start.y;
    if (dy > innerHeight * 0.2 && dy > Math.abs(touch.clientX - start.x) * 1.5) closePlayer();
    start = null;
  });

  document.addEventListener("pointerdown", () => {
    if (!config.hide_paused || !media.active) return;
    // The line shows up after this touch, not under it.
    peekUntil = performance.now() + PEEK_MS;
    setTimeout(renderBar, 250);
  });
  window.addEventListener("resize", render);
  document.fonts?.addEventListener?.("loadingdone", render);
  setInterval(() => {
    if (!media.active || document.hidden) return;
    renderBar();
    renderProgress();
  }, 500);
}

/** `sendCommand(object)` returns false when the PC isn't reachable;
 *  `layoutChanged(height)` runs when the line appears, goes or resizes. */
export function initMusic(sendCommand, layoutChanged) {
  send = sendCommand;
  onLayout = layoutChanged;
  build();
  labelControls();
  paintBackdrop(null);
  listen();
}

export function applyMusicConfig(next, dashboardMode, language) {
  config = { ...DEFAULTS, ...(next || {}) };
  mode = dashboardMode || "full";
  words = TEXT[language] || TEXT["pt-BR"];
  const root = document.documentElement.style;
  root.setProperty("--music-font", FONTS[config.font] || FONTS.inter);
  root.setProperty("--music-scale", config.scale);
  labelControls();
  render();
}

export function applyMedia(next) {
  const before = media;
  media = next && next.active ? next : { active: false };
  receivedAt = performance.now();
  if (!media.active) {
    closePlayer();
    showArt(null);
    render();
    return;
  }
  const newSong = before.title !== media.title || before.app !== media.app;
  if (newSong && asked.position_ms?.until !== Infinity) delete asked.position_ms;
  if (before.app !== media.app) delete asked.playing;
  if (!media.playing && (before.playing || !before.active)) pausedAt = performance.now();
  showArt(media.art);
  render();
}

/** CPU and GPU stay in sight while the player covers the panel. */
export function applyMusicSensors(data) {
  if (!player) return;
  for (const kind of ["cpu", "gpu"]) {
    const node = $(`#mp-${kind}`, player);
    const temp = data[`${kind}_temp`];
    const load = data[`${kind}_load`];
    const value = typeof temp === "number" ? `${Math.round(temp)}°` : typeof load === "number" ? `${Math.round(load)}%` : "";
    node.hidden = !value;
    setText($("b", node), value);
  }
}
