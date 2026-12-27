/* Switching models from the phone itself.
 *  - Two fingers dragged sideways: moves the choice along the strip, and
 *    lifting them applies it. A quick flick is just "next" or "previous".
 *  - Holding one finger still: opens the same strip. Drag without lifting to
 *    choose, or lift and tap a model.
 *  - Two fingers dragged down: the screensaver, right now.
 * The strip also holds the screen controls (screen-control.js).
 * The PC owns the choice (see `switch_model` in settings.rs), so the settings
 * window follows and it survives a restart. */

/** Same order as `MODELS` in settings.rs. */
// Images are cached for an hour: raise this when the previews change.
const PREVIEW_VERSION = 2;

const MODELS = ["full", "minimal", "amoled", "temps", "glass", "osd"];

const TEXT = {
  "pt-BR": {
    title: "Escolha o modelo",
    full: "Completo", minimal: "Minimalista", amoled: "AMOLED", temps: "Temperaturas", glass: "Vidro", osd: "Afterburner",
  },
  en: {
    title: "Choose a model",
    full: "Full", minimal: "Minimal", amoled: "AMOLED", temps: "Temperatures", glass: "Glass", osd: "Afterburner",
  },
};

const HOLD_MS = 450;
/** A held finger is never perfectly still. */
const HOLD_SLACK_PX = 12;
const DRAG_START_PX = 28;
const SWIPE_DOWN_PX = 60;
const AUTO_CLOSE_MS = 8000;

let picker;
let options = { current: () => "full", choose: () => {}, swipeDown: () => {} };
let selected = 0;
let base = 0;
let closeTimer = null;
let holdTimer = null;
/** The touch in progress: { x, y, fingers, dragging, done }. */
let touch = null;

const isOpen = () => picker.classList.contains("open");

function select(index) {
  selected = (index + MODELS.length) % MODELS.length;
  picker.querySelectorAll(".pick").forEach((card, i) => {
    card.classList.toggle("selected", i === selected);
    card.setAttribute("aria-pressed", String(i === base));
  });
}

function open() {
  if (!isOpen()) {
    base = Math.max(0, MODELS.indexOf(options.current()));
    select(base);
    picker.classList.add("open");
  }
  clearTimeout(closeTimer);
  closeTimer = setTimeout(closeModelPicker, AUTO_CLOSE_MS);
}

export function closeModelPicker() {
  clearTimeout(closeTimer);
  picker.classList.remove("open");
}

function apply(index) {
  if (index !== base) options.choose(MODELS[index]);
  closeModelPicker();
}

/** Models to move by for a drag of `dx`: one right away, then one more for
 *  each further eighth of the screen. */
function stepsFor(dx) {
  const beyond = Math.abs(dx) - DRAG_START_PX;
  return beyond < 0 ? 0 : Math.sign(dx) * (1 + Math.floor(beyond / (innerWidth / 8)));
}

/** Middle of the first `fingers` touches. */
function center(event, fingers) {
  const points = [...event.touches].slice(0, fingers);
  return {
    x: points.reduce((sum, p) => sum + p.clientX, 0) / points.length,
    y: points.reduce((sum, p) => sum + p.clientY, 0) / points.length,
  };
}

function blocked() {
  const { classList } = document.body;
  // The full player has gestures and sliders of its own.
  return classList.contains("host-away") || classList.contains("screen-off") || document.querySelector(".mp.open, .peaks.open");
}

function onStart(event) {
  clearTimeout(holdTimer);
  const fingers = event.touches.length;
  if (fingers > 2 || blocked()) {
    if (touch?.dragging) closeModelPicker();
    touch = null;
    return;
  }
  // A finger added after holding opened the strip doesn't restart the drag.
  if (touch?.dragging) return;
  touch = { ...center(event, fingers), fingers, dragging: false, done: false };
  if (fingers === 1 && !isOpen() && !event.target.closest(".music-bar")) {
    holdTimer = setTimeout(() => {
      touch.dragging = true;
      open();
    }, HOLD_MS);
  }
}

function onMove(event) {
  if (!touch || touch.done) return;
  if (event.touches.length < touch.fingers) return;
  const now = center(event, touch.fingers);
  const dx = now.x - touch.x;
  const dy = now.y - touch.y;
  if (!touch.dragging) {
    if (touch.fingers === 1) {
      if (Math.hypot(dx, dy) > HOLD_SLACK_PX) clearTimeout(holdTimer);
      return;
    }
    if (dy > SWIPE_DOWN_PX && dy > Math.abs(dx) * 1.5) {
      touch.done = true;
      closeModelPicker();
      options.swipeDown();
      return;
    }
    if (Math.abs(dx) < DRAG_START_PX || Math.abs(dx) < Math.abs(dy) * 1.5) return;
    touch.dragging = true;
  }
  if (event.cancelable) event.preventDefault();
  open();
  touch.steps = stepsFor(dx);
  select(base + touch.steps);
}

function onEnd(event) {
  clearTimeout(holdTimer);
  if (touch?.dragging && !touch.done) {
    // Without this, lifting the finger would count as a tap on the strip.
    if (event.cancelable) event.preventDefault();
    touch.done = true;
    // Held and lifted in place: the strip stays, waiting for a tap. Dragged
    // back to the start with two fingers: gave up.
    if (touch.steps) apply(selected);
    else if (touch.fingers === 2) closeModelPicker();
  }
  if (event.touches.length === 0) touch = null;
}

function onCancel() {
  clearTimeout(holdTimer);
  if (touch?.dragging) closeModelPicker();
  touch = null;
}

/** `current()` returns the model on screen; `choose(model)` switches to it;
 *  `swipeDown()` runs on that gesture. */
export function initModelPicker(next) {
  options = next;
  document.body.insertAdjacentHTML(
    "beforeend",
    `<section class="picker" id="model-picker">
      <h2 class="picker-title"></h2>
      <div class="picker-row">
        ${MODELS.map(
          (model) => `<button type="button" class="pick" data-model="${model}">
            <img src="/assets/previews/${model}.png?v=${PREVIEW_VERSION}" alt="" draggable="false" decoding="async" />
            <span></span>
          </button>`
        ).join("")}
      </div>
      <div class="picker-tools" id="picker-tools"></div>
    </section>`
  );
  picker = document.getElementById("model-picker");
  labelModelPicker();
  picker.addEventListener("click", (event) => {
    const card = event.target.closest(".pick");
    if (card) apply(MODELS.indexOf(card.dataset.model));
    else if (!event.target.closest(".picker-tools")) closeModelPicker();
  });
  // Using the controls keeps the strip open.
  ["pointerdown", "input"].forEach((type) => picker.addEventListener(type, () => isOpen() && open()));
  document.addEventListener("touchstart", onStart, { passive: true });
  document.addEventListener("touchmove", onMove, { passive: false });
  document.addEventListener("touchend", onEnd, { passive: false });
  document.addEventListener("touchcancel", onCancel);
  // Android's own long press menu.
  document.addEventListener("contextmenu", (event) => event.preventDefault());
}

export function labelModelPicker(language) {
  if (!picker) return;
  const words = TEXT[language] || TEXT["pt-BR"];
  picker.querySelector(".picker-title").textContent = words.title;
  picker.querySelectorAll(".pick").forEach((card) => {
    card.querySelector("span").textContent = words[card.dataset.model];
  });
}
