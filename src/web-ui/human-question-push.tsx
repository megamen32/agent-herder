import * as React from "react";
import { disableQuestionPush, enableQuestionPush } from "./human-question-push-client.mjs";

type Request = <T>(path: string, init?: RequestInit) => Promise<T>;
type PushConfig = {available: boolean; applicationServerKey?: string};
const CONFIG = "/api/human-questions/push";

export function HumanQuestionPush({request}: {request: Request}) {
  const supported = window.isSecureContext && "serviceWorker" in navigator &&
    "PushManager" in window && "Notification" in window;
  const [config, setConfig] = React.useState<PushConfig>();
  const [notice, setNotice] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  const [confirmed, setConfirmed] = React.useState(false);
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
    return () => {active = false;};
  }, [request, supported]);
  const change = async (enable: boolean) => {
    if (!supported || !config?.available || !config.applicationServerKey || busy) return;
    setBusy(true);setNotice("");
    try {
      const dependencies={permission:()=>Notification.requestPermission(),workers:navigator.serviceWorker,request};
      if (enable) {
        await enableQuestionPush(config.applicationServerKey,dependencies);
        setConfirmed(true);setLocal(true);setNotice("Подписка сохранена на сервере.");
      } else {
        await disableQuestionPush(dependencies);
        setConfirmed(false);setLocal(false);
      }
    } catch (error) {
      setNotice(error instanceof Error ? error.message : "Уведомления недоступны.");
    } finally {setBusy(false);}
  };
  return <div className="question-push">
    {!supported ? <p>Пуш-уведомления недоступны в этом браузере. Вопросы можно читать здесь.</p>
      : config?.available ? <>
          {iosHomeScreenRequired && <p>На iPhone: 1. нажмите «Поделиться»; 2. выберите «На экран Домой»; 3. откройте Пастух с экрана Домой.</p>}
          {!confirmed && <button type="button" className="quiet-button" disabled={busy || iosHomeScreenRequired} onClick={() => void change(true)}>
            {local ? "Подтвердить подписку на этом устройстве" : "Включить уведомления на этом устройстве"}</button>}
          {local && <button type="button" className="quiet-button" disabled={busy} onClick={() => void change(false)}>
            Отключить уведомления на этом устройстве</button>}
        </>
      : config ? <p>Пуш-уведомления не настроены на сервере. Список вопросов работает без них.</p>
      : null}
    {notice && <p role="status">{notice}</p>}
  </div>;
}
