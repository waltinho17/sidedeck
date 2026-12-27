/* Lowest and highest temperatures of the session (a tap on the CPU or GPU),
 * and the alert when one goes over the limit set on the PC. Both use the
 * `session` part of the samples, see session.rs. */

const TEXT = {
  "pt-BR": {
    title: "Temperaturas da sessão", since: "Desde {time}", now: "Agora", min: "Mínima", max: "Máxima", at: "às {time}",
    reset: "Zerar", none: "Sem leitura de temperatura.", over: "{kind} a {temp}°C", limit: "Acima do limite de {limit}°C · toque para silenciar",
  },
  en: {
    title: "Session temperatures", since: "Since {time}", now: "Now", min: "Lowest", max: "Highest", at: "at {time}",
    reset: "Reset", none: "No temperature reading.", over: "{kind} at {temp}°C", limit: "Over the {limit}°C limit · tap to silence",
  },
};

/** What opens the box: anything about the CPU or GPU, not just the number,
 *  which is a small target in some models. */
const TARGETS =
  ".card-cpu, .card-gpu, .temps-item, .glass-big, .am-big, .dashboard-osd, .mini-ring[data-sensor^='cpu_'], .mini-ring[data-sensor^='gpu_']";
const AUTO_CLOSE_MS = 15000;
/** A spike of a second or two is normal and not worth an alert. */
const ALERT_AFTER_MS = 3000;
/** How far below the limit it has to fall, so it doesn't blink around it. */
const ALERT_MARGIN = 3;
const KINDS = ["cpu", "gpu"];

let words = TEXT["pt-BR"];
let session = null;
let limits = { enabled: false };
let options = { reset: () => {}, onAlert: () => {}, clock: String };
let box;
let alertBox;
let closeTimer = null;
/** kind -> { since, active, silenced } while over the limit. */
const over = {};

const fill = (text, values) => text.replace(/\{(\w+)\}/g, (_, key) => values[key]);
const degrees = (value) => (typeof value === "number" ? `${Math.round(value)}°` : "--");

function renderBox() {
  if (!box.classList.contains("open")) return;
  const rows = KINDS.filter((kind) => session?.[kind]).map((kind) => {
    const range = session[kind];
    return `<b>${kind.toUpperCase()}</b><span>${degrees(range.now)}</span><span>${degrees(range.min)}</span>
      <span class="peak">${degrees(range.max)}<small>${fill(words.at, { time: options.clock(range.max_at) })}</small></span>`;
  });
  box.querySelector(".peaks-title").textContent = words.title;
  box.querySelector(".peaks-since").textContent = session ? fill(words.since, { time: options.clock(session.since) }) : "";
  box.querySelector(".peaks-reset").textContent = words.reset;
  box.querySelector(".peaks-grid").innerHTML = rows.length
    ? `<i></i><i>${words.now}</i><i>${words.min}</i><i>${words.max}</i>${rows.join("")}`
    : `<p>${words.none}</p>`;
}

function openBox() {
  box.classList.add("open");
  renderBox();
  clearTimeout(closeTimer);
  closeTimer = setTimeout(closeBox, AUTO_CLOSE_MS);
}

function closeBox() {
  clearTimeout(closeTimer);
  box.classList.remove("open");
}

function checkLimits() {
  const now = performance.now();
  for (const kind of KINDS) {
    const temp = session?.[kind]?.now;
    const limit = limits[`${kind}_max`];
    const state = over[kind];
    if (!limits.enabled || typeof temp !== "number" || temp < limit - (state?.active ? ALERT_MARGIN : 0)) {
      delete over[kind];
    } else if (!state) {
      over[kind] = { since: now, active: false, silenced: false };
    } else if (now - state.since >= ALERT_AFTER_MS) {
      state.active = true;
    }
  }
  renderAlert();
}

function renderAlert() {
  const shown = KINDS.filter((kind) => over[kind]?.active && !over[kind].silenced);
  alertBox.hidden = shown.length === 0;
  options.onAlert(shown.length > 0);
  if (!shown.length) return;
  const list = shown.map((kind) => fill(words.over, { kind: kind.toUpperCase(), temp: Math.round(session[kind].now) }));
  alertBox.querySelector("b").textContent = list.join(" · ");
  const limit = [...new Set(shown.map((kind) => limits[`${kind}_max`]))].join(" / ");
  alertBox.querySelector("small").textContent = fill(words.limit, { limit });
}

/** `reset()` starts a new session on the PC, `onAlert(showing)` follows the
 *  alert, `clock(ms)` writes a time the way the panel's clock does. */
export function initHeat(next) {
  options = next;
  document.body.insertAdjacentHTML(
    "beforeend",
    `<section class="peaks" id="peaks">
      <div class="peaks-card">
        <header><h2 class="peaks-title"></h2><span class="peaks-since"></span><button type="button" class="peaks-reset"></button></header>
        <div class="peaks-grid"></div>
      </div>
    </section>
    <button type="button" class="heat-alert" id="heat-alert" hidden><span><b></b><small></small></span></button>`
  );
  box = document.getElementById("peaks");
  alertBox = document.getElementById("heat-alert");
  document.addEventListener("click", (event) => {
    if (event.target.closest(TARGETS)) openBox();
  });
  box.addEventListener("click", (event) => {
    if (!event.target.closest(".peaks-reset")) {
      closeBox();
      return;
    }
    options.reset();
    openBox();
  });
  alertBox.addEventListener("click", () => {
    KINDS.forEach((kind) => over[kind]?.active && (over[kind].silenced = true));
    renderAlert();
  });
}

export function applyHeatConfig(alerts, language) {
  limits = alerts || { enabled: false };
  words = TEXT[language] || TEXT["pt-BR"];
  checkLimits();
  renderBox();
}

export function applySession(next) {
  session = next || null;
  checkLimits();
  renderBox();
}
