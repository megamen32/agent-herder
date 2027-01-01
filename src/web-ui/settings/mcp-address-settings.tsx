import React from "react";

type Kind = "own_frp" | "cloudflare" | "ngrok" | "existing" | "mesh";
type Choice = Kind | "ours";
type SavedAddress = { kind: Kind; address: string };
type AddressSettings = { editable: boolean; savedHttps: SavedAddress | null; savedMesh: SavedAddress | null; activeHttps: string | null };
const endpoint = "/api/settings/mcp-address";
const choices: Record<Choice, string> = {
  ours: "Наше реле (по умолчанию)",
  own_frp: "Свой FRP",
  cloudflare: "Cloudflare",
  ngrok: "ngrok",
  existing: "Готовый HTTPS-адрес",
  mesh: "Прямой адрес meshd",
};
const notes: Record<Choice, string> = {
  ours: "Автовыдача ещё не подключена. Для нашего реле нужны закреплённое имя и TLS на вашем узле, без расшифровки на реле.",
  own_frp: "Сначала настройте FRP в режиме сквозного TLS. Реле не читает данные MCP, только если сертификат и ключ остаются на вашем узле и реле не завершает TLS.",
  cloudflare: "Используйте именованный туннель с постоянным адресом. Cloudflare завершает TLS и может читать содержимое MCP.",
  ngrok: "Используйте закреплённый адрес ngrok. ngrok завершает TLS и может читать содержимое MCP.",
  existing: "Настройте прокси на этот узел. Любой, кто завершает TLS на прокси, может читать содержимое MCP.",
  mesh: "Адрес для узлов и контейнеров в доверенной сети meshd; ChatGPT и claude.ai нужен HTTPS. Сохранение не добавляет ключ в доверенную сеть и не поднимает службу.",
};

export function addressStatusForPanel(state: AddressSettings): string {
  if (state.savedHttps && state.savedHttps.address !== state.activeHttps) {
    return state.editable
      ? "HTTPS-адрес сохранён, но ещё не применяется. Перезапустите Herder после настройки маршрута и входа владельца."
      : "Сохранённый HTTPS-адрес не применяется: этот запуск управляется настройками службы.";
  }
  if (state.activeHttps) return "Этот адрес используется для входа MCP. Доступность из Интернета не проверена.";
  return "Публичный HTTPS-адрес для MCP не настроен.";
}

async function request(method: "GET" | "PUT", signal?: AbortSignal, input?: SavedAddress): Promise<AddressSettings> {
  const response = await fetch(endpoint, {
    method, signal, cache: "no-store", redirect: "error",
    ...(input && { headers: { "content-type": "application/json" }, body: JSON.stringify(input) }),
  });
  if (response.status === 401 || response.status === 403) throw Error("Войдите как владелец, чтобы открыть настройки адреса MCP.");
  if (response.status === 400) throw Error("Укажите постоянный HTTPS-адрес (не Quick Tunnel) или mesh://КЛЮЧ/herder.");
  if (!response.ok) throw Error("Не удалось прочитать настройки адреса MCP.");
  const state = await response.json() as AddressSettings;
  if (typeof state.editable !== "boolean") throw Error("Ответ с настройками адреса MCP неполный.");
  return state;
}

export function McpAddressSettings({ copy }: { copy: (value: string, notice: string) => Promise<void> }): React.ReactElement {
  const [state, setState] = React.useState<AddressSettings>();
  const [kind, setKind] = React.useState<Choice>("ours");
  const [address, setAddress] = React.useState("");
  const [error, setError] = React.useState("");
  const [busy, setBusy] = React.useState(false);
  const pending = React.useRef(false);

  React.useEffect(() => {
    const controller = new AbortController();
    void request("GET", controller.signal).then(result => {
      if (controller.signal.aborted) return;
      setState(result);
      if (result.savedHttps) {
        setKind(result.savedHttps.kind);
        setAddress(result.savedHttps.address);
      } else if (result.savedMesh) {
        setKind("mesh");
        setAddress(result.savedMesh.address);
      }
    }).catch(reason => { if (!controller.signal.aborted) setError(reason.message); });
    return () => controller.abort();
  }, []);

  const save = async (event: React.FormEvent) => {
    event.preventDefault();
    if (pending.current || !state?.editable || kind === "ours" || !address.trim()) return;
    pending.current = true;
    setBusy(true);
    setError("");
    try {
      const result = await request("PUT", undefined, { kind, address });
      setState(result);
      setAddress((kind === "mesh" ? result.savedMesh : result.savedHttps)?.address ?? address);
    } catch (reason) {
      // Read back; never automatically repeat a save that might have reached disk.
      try {
        setState(await request("GET"));
        setError(`${(reason as Error).message} Сохранённые адреса перечитаны.`);
      } catch {
        setState(undefined);
        setError("Не удалось подтвердить сохранение. Обновите страницу, чтобы прочитать адрес перед повтором.");
      }
    } finally {
      pending.current = false;
      setBusy(false);
    }
  };

  return <div className="herder-settings-block">
    {error && <p role="alert">{error}</p>}
    {state && <>
      <p role="status">{addressStatusForPanel(state)}</p>
      {state.activeHttps && <div className="row-top">
        <label className="field"><span>Адрес для ChatGPT, claude.ai и других MCP-клиентов</span><input readOnly value={state.activeHttps} /></label>
        <button className="btn" type="button" onClick={() => void copy(state.activeHttps!, "Адрес MCP скопирован.")}>Скопировать адрес</button>
      </div>}
      {state.savedHttps && state.savedHttps.address !== state.activeHttps && <p>Сохранённый HTTPS-адрес: <code>{state.savedHttps.address}</code></p>}
      {state.savedHttps && (state.savedHttps.kind === "cloudflare" || state.savedHttps.kind === "ngrok") && <p>{notes[state.savedHttps.kind]}</p>}
      {state.activeHttps && !state.savedHttps && <p>Если TLS завершается у Cloudflare или ngrok, этот провайдер может читать содержимое MCP.</p>}
      {state.savedMesh && <p>Сохранённый адрес meshd: <code>{state.savedMesh.address}</code>{" "}
        <button className="btn" type="button" onClick={() => void copy(state.savedMesh!.address, "Адрес meshd скопирован.")}>Скопировать адрес meshd</button></p>}
      {state.editable ? <form onSubmit={event => void save(event)}>
        <label className="herder-settings-field"><span>Способ подключения</span><select className="herder-settings-input" value={kind} disabled={busy} onChange={event => {
          const selected = event.target.value as Choice;
          const saved = selected === "mesh" ? state.savedMesh : state.savedHttps;
          setKind(selected);
          setAddress(saved?.kind === selected ? saved.address : "");
        }}>
          {Object.entries(choices).map(([id, label]) => <option key={id} value={id}>{label}</option>)}
        </select></label>
        <p>{notes[kind]}</p>
        {kind !== "ours" && <>
          <label className="herder-settings-field"><span>Адрес узла</span><input className="herder-settings-input" value={address} disabled={busy} onChange={event => setAddress(event.target.value)} placeholder={kind === "mesh" ? "mesh://КЛЮЧ/herder" : "https://example.net/mcp"} maxLength={512} spellCheck={false} autoComplete="off" /></label>
          <button className="primary-button" type="submit" disabled={busy || !address.trim()}>{busy ? "Сохраняю…" : "Сохранить адрес"}</button>
        </>}
      </form> : <p>Адрес управляется при запуске Herder. Редактирование из кабинета для этого запуска выключено.</p>}
    </>}
  </div>;
}
