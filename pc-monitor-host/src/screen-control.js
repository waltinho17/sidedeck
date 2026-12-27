/* Brightness, "screen off" and the buttons for them, in the strip opened by
 * holding a finger on the panel (model-picker.js).
 *
 * "Off" is a black page at the lowest brightness, not a sleeping phone: the
 * PC keeps a dedicated screen awake, and many phones can't be woken by a
 * touch. This way one tap always brings the panel back. */

const TEXT = {
  "pt-BR": { brightness: "Brilho", off: "Apagar tela", saver: "Descanso de tela" },
  en: { brightness: "Brightness", off: "Screen off", saver: "Screensaver" },
};

const icon = (body) =>
  `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${body}</svg>`;
const SUN = icon('<circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M2 12h2M20 12h2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M19.1 4.9l-1.4 1.4M6.3 17.7l-1.4 1.4"/>');
const MOON = icon('<path d="M20 14.5A8.5 8.5 0 0 1 9.5 4a8.5 8.5 0 1 0 10.5 10.5z"/>');
const PLAY = icon('<rect x="2.5" y="4.5" width="19" height="15" rx="2.5"/><path d="M10 9v6l5-3z"/>');

/** Kept on the phone: it depends on this screen and on where it stands. */
const STORAGE_KEY = "sidedeck.brightness";
const MIN = 0.05;
/** An alert has to be seen even on a dimmed screen. */
const ALERT_MIN = 0.7;

let brightness = 1;
let off = false;
let alerting = false;
let tools = null;

function applyBrightness() {
  let value = off ? 0 : brightness;
  if (alerting) value = Math.max(value, ALERT_MIN);
  const app = window.SideDeckApp;
  const native = typeof app?.setBrightness === "function";
  if (native) app.setBrightness(value);
  // Apps older than 1.3.0 (and browsers) get a dark veil instead.
  document.getElementById("dimmer").style.opacity = native ? 0 : Math.min(0.9, 1 - value);
}

function setBrightness(value) {
  brightness = Math.max(MIN, Math.min(1, value));
  try {
    localStorage.setItem(STORAGE_KEY, String(brightness));
  } catch (err) {
    // Not remembered, but still applied.
  }
  applyBrightness();
}

export function setScreenOff(value) {
  off = value;
  document.body.classList.toggle("screen-off", off);
  applyBrightness();
}

/** Lights the screen up while a temperature alert is showing. */
export function setAlerting(value) {
  if (value === alerting) return;
  alerting = value;
  applyBrightness();
}

/** `tools` is where the controls go (null in a page without the strip);
 *  `closeStrip()` closes it and `startScreensaver()` plays the video now. */
export function initScreenControl({ slot, closeStrip, startScreensaver }) {
  document.body.insertAdjacentHTML(
    "beforeend",
    '<div class="dimmer" id="dimmer" aria-hidden="true"></div><div class="blackout" id="blackout"></div>'
  );
  document.getElementById("blackout").addEventListener("click", () => setScreenOff(false));

  try {
    brightness = Math.max(MIN, Math.min(1, Number(localStorage.getItem(STORAGE_KEY)) || 1));
  } catch (err) {
    brightness = 1;
  }
  applyBrightness();

  tools = slot;
  if (!tools) return;
  tools.innerHTML = `
    <label class="tool-brightness">${SUN}<input type="range" class="mp-range" id="brightness" min="5" max="100" step="1" /></label>
    <button type="button" class="tool" data-tool="off">${MOON}<span></span></button>
    <button type="button" class="tool" data-tool="saver">${PLAY}<span></span></button>`;
  labelScreenControl();
  const slider = tools.querySelector("#brightness");
  const paint = () => slider.style.setProperty("--fill", `${((slider.value - 5) / 95) * 100}%`);
  slider.value = Math.round(brightness * 100);
  paint();
  slider.addEventListener("input", () => {
    paint();
    setBrightness(Number(slider.value) / 100);
  });
  tools.addEventListener("click", (event) => {
    const tool = event.target.closest(".tool")?.dataset.tool;
    if (!tool) return;
    closeStrip();
    if (tool === "off") setScreenOff(true);
    else startScreensaver();
  });
}

export function labelScreenControl(language) {
  if (!tools) return;
  const words = TEXT[language] || TEXT["pt-BR"];
  tools.querySelector("#brightness").setAttribute("aria-label", words.brightness);
  tools.querySelectorAll(".tool").forEach((tool) => {
    tool.querySelector("span").textContent = words[tool.dataset.tool];
  });
}
