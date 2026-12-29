const SUBSCRIPTIONS = "/api/human-questions/push/subscriptions";
const sameKey = (actual, wanted) => actual !== null &&
  new Uint8Array(actual).length === wanted.length &&
  new Uint8Array(actual).every((byte, i) => byte === wanted[i]);

function publicKey(value) {
  if (typeof value !== "string" || !/^[A-Za-z0-9_-]+$/.test(value)) throw Error("Ключ уведомлений недоступен.");
  const bytes = Uint8Array.from(atob(value.replace(/-/g, "+").replace(/_/g, "/")), char => char.charCodeAt(0));
  if (bytes.length !== 65 || bytes[0] !== 4) throw Error("Ключ уведомлений недоступен.");
  return bytes;
}
async function readyRegistration(registration, workers) {
  if (registration.active) return registration;
  let timeout;
  try {
    return await Promise.race([workers.ready,new Promise((_,reject) => {
      timeout=setTimeout(()=>reject(Error("Обработчик уведомлений не запущен.")),8000);
    })]);
  } finally {clearTimeout(timeout);}
}
async function save(request, method, value) {
  const result=await request(SUBSCRIPTIONS,{method,body:JSON.stringify(value)});
  if (result?.ok !== true) throw Error("Подписка не подтверждена сервером.");
}
export async function enableQuestionPush(keyValue, {permission,workers,request}) {
  const key=publicKey(keyValue);
  if (await permission() !== "granted") throw Error("Разрешение на уведомления не получено.");
  const registration=await workers.register("/questions-sw.js",{scope:"/"});
  const ready=await readyRegistration(registration,workers);
  if (!ready.active?.scriptURL.endsWith("/questions-sw.js")) throw Error("Не удалось запустить обработчик уведомлений.");
  let existing=await ready.pushManager.getSubscription();
  if (existing && !sameKey(existing.options.applicationServerKey,key)) {
    await save(request,"DELETE",{endpoint:existing.endpoint});
    await existing.unsubscribe();
    existing=null;
  }
  const subscription=existing??await ready.pushManager.subscribe({userVisibleOnly:true,applicationServerKey:key});
  try {await save(request,"POST",subscription.toJSON());}
  catch {
    if (!existing) await subscription.unsubscribe();
    throw Error("Сервер не сохранил подписку. Повторите позже.");
  }
}
export async function disableQuestionPush({workers,request}) {
  const registration=await workers.getRegistration("/");
  const subscription=await registration?.pushManager.getSubscription();
  if (subscription) {
    await save(request,"DELETE",{endpoint:subscription.endpoint});
    await subscription.unsubscribe();
  }
}

const SOURCE_NAMES={goal:'общие дела',workflow:'workflow'};
function sourceName(key){
  if(SOURCE_NAMES[key])return SOURCE_NAMES[key];
  const [kind,host,...instance]=String(key).split(':');
  const label=kind==='human_request'?'запросы агентов':kind;
  return host?`${label} на ${host}${instance.length?` (${instance.join(':')})`:''}`:label;
}
/** One plain line for sources that have not answered for 15 minutes. */
export function silentSourcesLine(failed){
  if(!Array.isArray(failed)||failed.length===0)return '';
  const since=Math.min(...failed.map(f=>Number(f.since)||0));
  const time=new Date(since*1000).toLocaleTimeString('ru-RU',{hour:'2-digit',minute:'2-digit'});
  const many=failed.length>1;
  return `${many?'Не отвечают':'Не отвечает'} с ${time}: ${failed.map(f=>sourceName(f.source)).join(', ')}. `+
    `Уведомления о новых вопросах оттуда не придут, пока ${many?'они не ответят':'он не ответит'}.`;
}
