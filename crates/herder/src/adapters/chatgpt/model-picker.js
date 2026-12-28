// DOM I/O for the ChatGPT model picker: perform the step herder chose
// (native/model_step.rs decides) and return what the picker shows now.
async function useChatGptModelPicker(request, {visible, exact}) {
  // Never touch a picker on a conversation other than the target one.
  if (request.id && !exact(request.id)) return {picker: null, open: false, heading: null, radios: [], level: null, value: null};
  const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
  const picker = () => [...document.querySelectorAll('button[data-selected-reasoning-effort]')].find(visible) ?? null;
  const menu = () => [...document.querySelectorAll('[role="menu"]')].find(m => m.querySelector('[data-model-picker-view],[data-reasoning-slider]')) ?? null;
  const radios = () => [...(menu()?.querySelectorAll('[role="menuitemradio"]') ?? [])];
  const slider = () => menu()?.querySelector('[data-reasoning-slider]') ?? null;
  const knob = () => slider()?.querySelector('[role="slider"]') ?? null;
  const press = (element, key) => { element.focus?.(); element.dispatchEvent(new KeyboardEvent('keydown', {key, bubbles: true, cancelable: true})); };
  const step = request.step ?? {};
  if (step.kind === 'open' && picker() && !menu()) { picker().click(); await pause(300); }
  if (step.kind === 'radio' && radios()[step.index]) { radios()[step.index].click(); await pause(300); }
  const route = location.pathname;
  for (let i = 0; step.kind === 'key' && slider() && location.pathname === route && i < Math.min(step.times ?? 1, 10); i++) { press(slider(), step.key); await pause(120); }
  if (step.kind === 'close' && menu()) { press(menu(), 'Escape'); await pause(200); }
  // The site moved the description from the knob to the slider around it (seen 26.12.2026).
  const described = knob()?.closest('[aria-describedby]')?.getAttribute('aria-describedby');
  return {
    picker: picker()?.innerText ?? null,
    open: Boolean(menu()),
    heading: menu()?.querySelector('[data-model-picker-view]')?.innerText ?? null,
    radios: radios().map(r => ({text: (r.innerText || '').trim(), visible: visible(r), checked: r.getAttribute('aria-checked') === 'true'})),
    level: described == null ? null : described.split(' ').map(id => document.getElementById(id)?.innerText || '').join(' '),
    value: knob()?.getAttribute('aria-valuenow') ?? null,
  };
}
