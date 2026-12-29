import * as React from "react";
import { disableQuestionPush, enableQuestionPush, silentSourcesLine } from "./human-question-push-client.mjs";

type Request = <T>(path: string, init?: RequestInit) => Promise<T>;
type PushConfig = {available: boolean; applicationServerKey?: string; devices?:{id:string;name:string}[]; failed_sources?:{source:string;since:number}[]};
const CONFIG = "/api/human-questions/push";

export function HumanQuestionPush({request}: {request: Request}) {
  const supported = window.isSecureContext && "serviceWorker" in navigator &&
    "PushManager" in window && "Notification" in window;
  const [config, setConfig] = React.useState<PushConfig>();
  const [notice, setNotice] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  const [device,setDevice]=React.useState(()=>localStorage.getItem('question-push-id'));
  const confirmed=!!config?.devices?.some(d=>d.id===device);
  const [local, setLocal] = React.useState(false);
  const iosHomeScreenRequired = /iPhone|iPad|iPod/i.test(navigator.userAgent) &&
    !window.matchMedia("(display-mode: standalone)").matches && (navigator as Navigator & {standalone?: boolean}).standalone !== true;
  React.useEffect(() => {
    let active = true;
    if (supported) {
      void request<PushConfig>(CONFIG, {cache: "no-store"}).then(async value => {
        if (!active) return;
        setConfig(value);
        const registration = await navigator.serviceWorker.getRegistration("/");
        if (active && registration && await registration.pushManager.getSubscription()) setLocal(true);
      }).catch(() => { if (active) setConfig({available:false}); });
    }
    // Refresh so the "not answering" line appears and goes away by itself.
    const timer = supported ? window.setInterval(() => {
      void request<PushConfig>(CONFIG, {cache: "no-store"}).then(value => { if (active) setConfig(value); }).catch(() => undefined);
    }, 60_000) : undefined;
    return () => {active = false; window.clearInterval(timer);};
  }, [request, supported]);
  const change = async (enable: boolean,remote?:string) => {
    if (!supported || !config?.available || !config.applicationServerKey || busy) return;
    setBusy(true);setNotice("");
    try {
      const dependencies={permission:()=>Notification.requestPermission(),workers:navigator.serviceWorker,request};
      if (enable) {
        const browser=navigator.userAgent.match(/Edg|Firefox|Chrome|Safari/)?.[0]??'Браузер';
        const name=`${navigator.userAgent.includes('Edg/')?'Edge':browser} · ${navigator.platform}`;
        await enableQuestionPush(config.applicationServerKey,{...dependencies,request:async <T,>(path:string,init?:RequestInit)=>{
          if(init?.method!=='POST')return request<T>(path,init);
          const result=await request<T & {id:string;ok:boolean}>(path,{...init,body:JSON.stringify({...JSON.parse(String(init.body)),name})});
          if(result.ok && result.id){localStorage.setItem('question-push-id',result.id);setDevice(result.id);}
          return result;
        }});
        setLocal(true);setNotice("Подписка сохранена на сервере.");
      } else if(remote && remote!==device){
        await request(CONFIG+'/subscriptions',{method:'DELETE',body:JSON.stringify({endpoint:remote})});
      } else {
        await disableQuestionPush(dependencies);
        localStorage.removeItem('question-push-id');setDevice(null);setLocal(false);
      }
      setConfig(await request<PushConfig>(CONFIG,{cache:'no-store'}));
    } catch (error) {
      setNotice(error instanceof Error ? error.message : "Уведомления недоступны.");
    } finally {setBusy(false);}
  };
  const trial=async()=>{
    setBusy(true);
    try{
      const sub=await (await navigator.serviceWorker.getRegistration('/'))?.pushManager.getSubscription();
      if(!sub)throw Error();
      await request(CONFIG+'/trial',{method:'POST',body:JSON.stringify({endpoint:sub.endpoint})});
      setNotice('Пробное уведомление отправлено.');
    }catch{setNotice('Пробное уведомление не отправлено. Повторите через 10 секунд.');}
    finally{setBusy(false);}
  };
  const silent = silentSourcesLine(config?.failed_sources);
  if(iosHomeScreenRequired)return <p>1. Нажмите «Поделиться». 2. Выберите «На экран Домой». 3. Откройте «Пастух» с экрана Домой.</p>;
  return <div className="question-push">
    {!supported ? <p>Пуш-уведомления недоступны в этом браузере. Вопросы можно читать здесь.</p>
      : config?.available ? <>
          {(!confirmed||!local) && <button type="button" className="quiet-button" disabled={busy} onClick={() => void change(true)}>
            {local ? "Подтвердить подписку на этом устройстве" : "Включить уведомления на этом устройстве"}</button>}
          {local && confirmed && <button type="button" className="quiet-button" disabled={busy} onClick={()=>void trial()}>Прислать пробное уведомление</button>}
          {config.devices?.map(d=><div key={d.id}>{d.name} · {d.id.slice(0,4)} {d.id===device && local?'· Это устройство · Включено ':''}
            <button type="button" className="quiet-button" disabled={busy} onClick={()=>void change(false,d.id)}>Отключить</button></div>)}
        </>
      : config ? <p>Пуш-уведомления не настроены на сервере. Список вопросов работает без них.</p>
      : null}
    {silent && <p role="status">{silent}</p>}
    {notice && <p role="status">{notice}</p>}
  </div>;
}
