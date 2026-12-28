// Fake ChatGPT model picker for the browser fixture. The page shows the DOM that
// crates/herder/src/adapters/chatgpt/model-picker.js reads: a visible
// button[data-selected-reasoning-effort], a [role="menu"] holding
// [data-model-picker-view] and [data-reasoning-slider], [role="menuitemradio"]
// radios with aria-checked, and a [role="slider"]. Since 26.12.2026 the site keeps
// aria-describedby on the [data-reasoning-slider] around that knob, not on the knob
// itself; it names two elements, such as "Instant, 1 из 3." and the key hint.
// Pure functions decide (reducePickerState, pickerView); modelPickerHtml is the
// markup plus the script that applies them in the page. The page script receives
// the pure functions as arguments, so the same code runs in node and in Chrome.

export const PICKER_MODELS = [
  {label: "GPT-6.2 Sol", slug: "gpt-6-2-sol", levels: ["Instant", "Thinking", "Pro"]},
  {label: "GPT-6.3 Astra", slug: "gpt-6-3-astra", levels: ["Instant", "Thinking"]},
];

/** The page's default choice: the second model at its second level. */
export function initialPickerState(models = PICKER_MODELS) {
  return {models, model: 1, level: 1, open: false};
}

/**
 * Pure transition for one UI event: {type: "toggle"} | {type: "radio", index}
 * | {type: "key", key} | {type: "close"}. Unknown events leave the state as it is.
 */
export function reducePickerState(state, event) {
  const levels = state.models[state.model].levels.length;
  switch (event.type) {
    case "toggle":
      return {...state, open: !state.open};
    case "close":
      return {...state, open: false};
    case "radio": {
      if (!Number.isInteger(event.index) || event.index < 0 || event.index >= state.models.length) return state;
      const count = state.models[event.index].levels.length;
      return {...state, model: event.index, level: Math.min(state.level, count - 1)};
    }
    case "key": {
      if (event.key === "ArrowLeft") return {...state, level: Math.max(0, state.level - 1)};
      if (event.key === "ArrowRight") return {...state, level: Math.min(levels - 1, state.level + 1)};
      return state;
    }
    default:
      return state;
  }
}

/** The label the picker button and menu heading show, e.g. "GPT-6.3 Astra Thinking". */
export function pickerLabel(state) {
  const model = state.models[state.model];
  return `${model.label} ${model.levels[state.level]}`;
}

/** The model id a send records, e.g. "gpt-6-2-sol-instant". */
export function pickerSlug(state) {
  const model = state.models[state.model];
  return `${model.slug}-${model.levels[state.level].toLowerCase()}`;
}

/**
 * What the page shows for a state (self-contained: it is also stringified into the page): the button text and slug, whether the menu
 * is open, and the menu markup (empty while closed, so the menu is absent from
 * the DOM as it is on the real page).
 */
export function pickerView(state) {
  const model = state.models[state.model];
  const count = model.levels.length;
  const level = model.levels[state.level];
  const radios = state.models.map((m, i) =>
    `<div role="menuitemradio" tabindex="0" aria-checked="${i === state.model}" data-action="radio" data-index="${i}">${m.label}</div>`).join("");
  const menu = `<div role="menu"><div data-model-picker-view><div>${model.label}</div><div>${level}</div></div>${radios}`
    + `<div role="menuitem" tabindex="0" data-reasoning-slider="true" aria-describedby="model-picker-level model-picker-hint">`
    + `<div role="slider" tabindex="-1" aria-hidden="true" aria-valuemin="0" aria-valuemax="${count - 1}" aria-valuenow="${state.level}"></div></div>`
    + `<div id="model-picker-level">${level}, ${state.level + 1} из ${count}.</div>`
    + `<div id="model-picker-hint">Use Left and Right arrow keys to adjust power</div></div>`;
  return {text: `${model.label} ${level}`, slug: `${model.slug}-${level.toLowerCase()}`, open: state.open, menu: state.open ? menu : ""};
}

/**
 * Browser side: keep the rendered picker in step with the state. Event handling
 * is delegated from the wrapper, so re-rendering the menu keeps the listeners.
 * Arguments are the initial state, the pure reducer and the pure view.
 */
export function bindModelPicker(initial, reduce, view) {
  const host = document.getElementById("model-picker");
  const button = host.querySelector("button");
  const menuHost = host.querySelector("[data-menu-host]");
  let state = initial;
  const dispatch = event => {
    state = reduce(state, event);
    const shown = view(state);
    button.textContent = shown.text;
    button.dataset.modelSlug = shown.slug;
    menuHost.innerHTML = shown.menu;
  };
  host.addEventListener("click", event => {
    const action = event.target.closest("[data-action]");
    if (!action) return;
    dispatch(action.dataset.action === "radio" ? {type: "radio", index: Number(action.dataset.index)} : {type: "toggle"});
  });
  host.addEventListener("keydown", event => {
    if (event.target.closest("[data-reasoning-slider]")) dispatch({type: "key", key: event.key});
    else if (event.target.closest('[role="menu"]') && event.key === "Escape") dispatch({type: "close"});
  });
}

/** Markup and script for the picker, placed outside the chat form. */
export function modelPickerHtml(state) {
  const view = pickerView(state);
  const script = `(${bindModelPicker})(${JSON.stringify(state).replaceAll("<", "\\u003c")}, ${reducePickerState}, ${pickerView});`;
  return `<div id="model-picker"><button type="button" data-action="toggle" data-selected-reasoning-effort="" `
    + `data-model-slug="${view.slug}">${view.text}</button><div data-menu-host>${view.menu}</div></div>`
    + `<script>${script}</script>`;
}
