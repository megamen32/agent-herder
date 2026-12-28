const shots = {
  progress: {src: 'assets/screen-progress.png', width: 1800, height: 870, alt: "BezHarness: Ход розданных дел. Страница обновляется раз в минуту и не тратит модель.", caption: "Ход розданных дел. Страница обновляется раз в минуту и не тратит модель. Снято 28.12.2026.", label: "Увеличить: Раздача дел"},
  schedule: {src: 'assets/screen-schedule.png', width: 2225, height: 1255, alt: "BezHarness: Девять сценариев, которые работают по расписанию. Каждый можно выключить.", caption: "Девять сценариев, которые работают по расписанию. Каждый можно выключить. Снято 28.12.2026.", label: "Увеличить: Расписание"},
  statistics: {src: 'assets/screen-statistics.png', width: 2150, height: 535, alt: "BezHarness: Сессии за 30 дней: какие программы и модели работали. Claude и ChatGPT здесь пока не считаются.", caption: "Сессии за 30 дней: какие программы и модели работали. Claude и ChatGPT здесь пока не считаются. Снято 28.12.2026.", label: "Увеличить: Статистика"},
  session: {src: 'assets/screen-session.png', width: 1323, height: 1050, alt: "BezHarness: Переписка с агентом, автопродолжение, автопилот и модель выбранной сессии.", caption: "Переписка с агентом, автопродолжение, автопилот и модель выбранной сессии. Снято 12.10.2026.", label: "Увеличить: Сессия"},
  workflow: {src: 'assets/screen-workflow.png', width: 2250, height: 1490, alt: "BezHarness: Сценарий ci-repair: справа код на TypeScript, слева схема, построенная по этому коду.", caption: "Сценарий ci-repair: справа код на TypeScript, слева схема, построенная по этому коду. Снято 28.12.2026.", label: "Увеличить: Сценарии"}
};
const tabs = [...document.querySelectorAll('[data-shot]')];
const screenshot = document.getElementById('product-screenshot');
const panel = document.getElementById('screenshot-panel');
const expand = document.getElementById('expand-screenshot');
function selectShot(tab) {
  const shot = shots[tab.dataset.shot];
  for (const item of tabs) {item.setAttribute('aria-selected', String(item === tab)); item.tabIndex = item === tab ? 0 : -1;}
  screenshot.src = shot.src; screenshot.width = shot.width; screenshot.height = shot.height; screenshot.alt = shot.alt;
  document.getElementById('screenshot-caption').textContent = shot.caption;
  panel.setAttribute('aria-labelledby', tab.id);
  expand.setAttribute('aria-label', shot.label);
}
for (const tab of tabs) {
  tab.addEventListener('click', () => selectShot(tab));
  tab.addEventListener('keydown', event => {
    let next;
    const index = tabs.indexOf(tab);
    if (event.key === 'ArrowRight') next = tabs[(index + 1) % tabs.length];
    if (event.key === 'ArrowLeft') next = tabs[(index - 1 + tabs.length) % tabs.length];
    if (event.key === 'Home') next = tabs[0];
    if (event.key === 'End') next = tabs.at(-1);
    if (next) {event.preventDefault(); selectShot(next); next.focus();}
  });
}
const dialog = document.getElementById('image-dialog');
function openImage(source) {
  const image = document.getElementById('large-screenshot'); image.src = source.src; image.alt = source.alt;
  dialog.showModal();
}
expand.addEventListener('click', () => openImage(screenshot));
document.getElementById('expand-hero').addEventListener('click', () => openImage(document.querySelector('#expand-hero img')));
document.getElementById('close-image').addEventListener('click', () => dialog.close());
dialog.addEventListener('click', event => {if(event.target === dialog) {const box=dialog.getBoundingClientRect(); if(event.clientX<box.left||event.clientX>box.right||event.clientY<box.top||event.clientY>box.bottom) dialog.close();}});
document.getElementById('copy-install').addEventListener('click', async () => {
  const code = document.getElementById('install-code').textContent;
  const status = document.getElementById('copy-status');
  try {await navigator.clipboard.writeText(code); status.textContent = 'Команды скопированы.'; try {window.rybbit?.event('install_copy');} catch { /* Analytics must not change copy status. */ }}
  catch {status.textContent = 'Выделите и скопируйте команды вручную.'; const range=document.createRange(); range.selectNodeContents(document.getElementById('install-code')); const selection=getSelection(); selection.removeAllRanges(); selection.addRange(range);}
});
