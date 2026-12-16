// Selects a ChatGPT model by its picker label before a send. Loaded before composer.js.
const useChatGptModelPicker = (() => {
// Model labels as the picker shows them, e.g. "6.2 Sol Instant": a model (radio) and a power level (slider).
const modelTokens = label => String(label || '').toLowerCase().replace(/\bgpt-/g, ' ').split(/[\s,]+/).filter(Boolean);
const modelLabelMatches = (current, wanted) => {
  const have = new Set(modelTokens(current)), want = modelTokens(wanted);
  return want.length > 0 && want.every(token => have.has(token));
};
const modelRadioFor = (radios, wanted) => {
  const want = new Set(modelTokens(wanted));
  const fits = radios.filter(r => r.visible && modelTokens(r.text).length && modelTokens(r.text).every(t => want.has(t)));
  return fits.sort((a, b) => modelTokens(b.text).length - modelTokens(a.text).length)[0] ?? null;
};
const modelEffort = (wanted, radioText) => {
  const used = new Set(modelTokens(radioText));
  return modelTokens(wanted).filter(t => !used.has(t)).join(' ') || null;
};
return Object.assign(async function useChatGptModelPicker(wanted, {visible, pause}) {
  const modelPicker = () => [...document.querySelectorAll('button[data-selected-reasoning-effort]')].find(visible) ?? null;
  const modelMenu = () => [...document.querySelectorAll('[role="menu"]')].find(menu => menu.querySelector('[data-model-picker-view],[data-reasoning-slider]')) ?? null;
  const menuHeading = menu => (menu?.querySelector('[data-model-picker-view]')?.innerText || '').split('\n').slice(0, 2).join(' ');
  const sliderLevel = slider => (slider.getAttribute('aria-describedby') || '').split(' ')
    .map(id => document.getElementById(id)?.innerText || '').join(' ').split(',')[0].trim();
  const press = (element, key) => { element.focus?.(); element.dispatchEvent(new KeyboardEvent('keydown', {key, bubbles: true, cancelable: true})); };
  // Best effort, fail open: an unknown picker, model or level never blocks the send.
  const ensureModel = async (wanted, {visible, pause}) => {
    if (!wanted) return true;
    const picker = modelPicker();
    if (!picker) { globalThis.console?.warn?.('agent-herder: ChatGPT model picker not found; sending with the current model'); return false; }
    if (modelLabelMatches(picker.innerText, wanted)) return true;
    let ok = false;
    try {
      if (!modelMenu()) { picker.click(); await pause(300); }
      const menu = modelMenu();
      if (menu && !modelLabelMatches(menuHeading(menu), wanted)) {
        const radios = [...menu.querySelectorAll('[role="menuitemradio"]')].map(element => ({element, visible: visible(element), text: (element.innerText || '').trim()}));
        const radio = modelRadioFor(radios, wanted);
        // Several words with no matching model means an unknown model: leave the page as it is.
        if (radio || modelTokens(wanted).length < 2) {
          const before = radios.find(r => r.element.getAttribute('aria-checked') === 'true');
          const knob = () => modelMenu()?.querySelector('[data-reasoning-slider] [role="slider"]');
          const startAttr = knob()?.getAttribute('aria-valuenow'), startValue = startAttr == null ? NaN : Number(startAttr);
          const slide = async (slider, done) => {
            for (let i = 0; i < 8; i++) { press(slider, 'ArrowLeft'); await pause(120); }
            for (let i = 0; i < 8 && !done(); i++) { press(slider, 'ArrowRight'); await pause(120); }
          };
          if (radio && radio.element.getAttribute('aria-checked') !== 'true') { radio.element.click(); await pause(300); }
          const level = modelEffort(wanted, radio?.text ?? '');
          const slider = modelMenu()?.querySelector('[data-reasoning-slider]');
          if (level && slider && !modelLabelMatches(sliderLevel(slider), level)) await slide(slider, () => modelLabelMatches(sliderLevel(slider), level));
          // An unknown level: put the original model and level back rather than send on a half-changed choice.
          if (level && !modelLabelMatches(menuHeading(modelMenu()), wanted)) {
            if (before && radio && before.element !== radio.element) { before.element.click(); await pause(300); }
            const again = modelMenu()?.querySelector('[data-reasoning-slider]');
            if (again && Number.isFinite(startValue)) await slide(again, () => Number(knob()?.getAttribute('aria-valuenow')) >= startValue);
          }
        }
      }
      ok = Boolean(modelMenu() && modelLabelMatches(menuHeading(modelMenu()), wanted));
    } catch {}
    const open = modelMenu();
    if (open) { press(open, 'Escape'); await pause(200); }
    ok = ok || modelLabelMatches(modelPicker()?.innerText, wanted);
    if (!ok) globalThis.console?.warn?.(`agent-herder: ChatGPT model "${wanted}" not selected; sending with the current model`);
    return ok;
  };
  return ensureModel(wanted, {visible, pause});
}, {modelLabelMatches, modelRadioFor, modelEffort});
})();
