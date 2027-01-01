import React from "react";

type ClientToken = { id: string; name: string; createdAt: string; revokedAt?: string | null; inputId?: string };
type Connection = { url: string; tokens: ClientToken[]; enabled?: boolean };
const endpoint = "/api/mcp-connection";
const providerInfo = {
  managed: "Наш ретранслятор: при сквозном TLS ключ хранится у вас, ретранслятор не читает запросы. Настройку TLS на ретрансляторе пастух не проверяет.",
  frp: "Свой FRP: при сквозном TLS на вашем узле FRP видит только шифротекст. Проверьте, что на реле нет завершения TLS и запасного HTTP-маршрута.",
  cloudflare: "Cloudflare завершает HTTPS у себя и может читать запросы и ответы MCP.",
  ngrok: "ngrok завершает HTTPS у себя и может читать запросы и ответы MCP.",
  existing: "Кто может читать запросы, зависит от того, где завершается HTTPS для вашего адреса.",
} as const;
const publicationInfo = {
  starting: "BezHook проверяет сквозной TLS для этого адреса.",
  registered: "BezHook подтвердил сквозной TLS при регистрации. Это не проверка доступности сейчас; проверьте вход и запуск хода в своём MCP-клиенте.",
  retrying: "BezHook сейчас не подтвердил публикацию. Пастух повторит попытку с тем же адресом; кабинет остаётся доступен.",
  "config-error": "BezHook не запущен. Проверьте файл настройки публикации и журнал пастуха.",
  "bezhook-not-found": "BezHook не найден в PATH службы пастуха. Установите BezHook с подкомандой tls; пастух повторит попытку с тем же адресом.",
  "bezhook-command-rejected": "BezHook отклонил команду публикации. Проверьте, что bezhook tls --help показывает справку для tls, а не общую справку. Пастух повторит попытку с тем же адресом.",
} as const;
type PublicAddress = { url: string; provider: keyof typeof providerInfo; publication?: keyof typeof publicationInfo };
type Publication = NonNullable<PublicAddress["publication"]>;
const errorText = (code: unknown) => ({
  owner_required: "Для управления токенами войдите как владелец BezHarness.",
  managed_mcp_url_unavailable: "Публичный адрес MCP этого узла не настроен.",
  token_registry_unavailable: "Хранилище токенов недоступно. Повторите чтение позже.",
  same_origin_required: "Откройте настройки на обычном адресе BezHarness и повторите действие.",
  issue_already_attempted: "Токен этой попытки уже создан; повторно получить его значение нельзя. Проверьте список токенов.",
  token_registry_full: "Реестр токенов заполнен. Для новых подключений нужна очистка старых записей реестра.",
  invalid_issue_request: "Укажите название подключения длиной до 64 символов.",
  token_not_found: "Токен не найден. Обновите список.",
} as Record<string, string>)[String(code)] || "Не удалось выполнить запрос к BezHarness. Повторите чтение позже.";

export type ConnectionRead =
  | { kind: "connection"; connection: Connection }
  | { kind: "edge" }
  | { kind: "public"; address: PublicAddress; meshUrl?: string }
  | { kind: "mesh"; meshUrl: string }
  | { kind: "error"; message: string };

/** What a read of the endpoint means. OAuth handled by the edge proxy is the
 * normal setup on the public address, not a failure: tokens are not issued here. */
export function connectionRead(ok: boolean, body: unknown): ConnectionRead {
  if (ok) {
    const result = body as ({ mode?: unknown; meshUrl?: unknown } & Partial<PublicAddress>) | null;
    const meshUrl = typeof result?.meshUrl === "string" && /^mesh:\/\/[0-9a-f]{64}\/herder$/.test(result.meshUrl) ? result.meshUrl : undefined;
    if (result?.mode === "mesh") return meshUrl ? { kind: "mesh", meshUrl } :
      { kind: "error", message: errorText("managed_mcp_url_unavailable") };
    if (result?.mode === "public_oauth") {
      const { url, provider, publication } = result;
      if (typeof url === "string" && url.startsWith("https://") &&
          provider && Object.prototype.hasOwnProperty.call(providerInfo, provider)) {
        const state = publication && Object.prototype.hasOwnProperty.call(publicationInfo, publication)
          ? { publication } : {};
        return { kind: "public", address: { url, provider, ...state }, ...(meshUrl ? { meshUrl } : {}) };
      }
      return { kind: "error", message: errorText("managed_mcp_url_unavailable") };
    }
    const connection = body as Connection | null;
    if (typeof connection?.url === "string" && Array.isArray(connection.tokens)) {
      return { kind: "connection", connection };
    }
    return { kind: "error", message: "Ответ о подключении MCP неполный. Повторите чтение позже." };
  }
  const code = (body as { error?: unknown } | null)?.error;
  if (code === "mcp_oauth_managed_at_edge") return { kind: "edge" };
  return { kind: "error", message: errorText(code) };
}

export function McpPublicationStatus({ publication, stale, busy, onRefresh }: {
  publication: Publication;
  stale: boolean;
  busy: boolean;
  onRefresh: () => void;
}): React.ReactElement {
  return <div>
    <p role="status">{stale
      ? "Состояние публикации не обновилось. Ниже указан настроенный адрес, а не подтверждение его работы."
      : publicationInfo[publication]}</p>
    <button className="herder-settings-button" type="button" disabled={busy} onClick={onRefresh}>Обновить статус публикации</button>
  </div>;
}

export function McpConnectionSection(): React.ReactElement {
  const [connection, setConnection] = React.useState<Connection>();
  const [name, setName] = React.useState("Мой MCP-клиент");
  const [issued, setIssued] = React.useState<{ token: string; record: ClientToken }>();
  const [visible, setVisible] = React.useState(false);
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState("");
  const [notice, setNotice] = React.useState("");
  const [unknownIssue, setUnknownIssue] = React.useState(false);
  const [edge, setEdge] = React.useState(false);
  const [publicAddress, setPublicAddress] = React.useState<PublicAddress>();
  const [publicationStale, setPublicationStale] = React.useState(false);
  const [meshUrl, setMeshUrl] = React.useState<string>();
  const [transport, setTransport] = React.useState<"https" | "mesh">("https");
  const pending = React.useRef(false);

  const read = React.useCallback(async (signal?: AbortSignal) => {
    const response = await fetch(endpoint, { signal, cache: "no-store", redirect: "error" }).catch(() => { throw new Error("Не удалось связаться с BezHarness. Повторите чтение позже."); });
    const body = await response.json().catch(() => { throw new Error("Не удалось прочитать подключение MCP. Проверьте вход в кабинет и повторите чтение."); });
    const outcome = connectionRead(response.ok, body);
    if (outcome.kind === "error") throw new Error(outcome.message);
    setEdge(outcome.kind === "edge");
    setConnection(outcome.kind === "connection" ? outcome.connection : undefined);
    setPublicAddress(outcome.kind === "public" ? outcome.address : undefined);
    setPublicationStale(false);
    setMeshUrl(outcome.kind === "mesh" || outcome.kind === "public" ? outcome.meshUrl : undefined);
  }, []);
  React.useEffect(() => {
    const controller = new AbortController();
    void read(controller.signal).catch(reason => { if (!controller.signal.aborted) setError(reason.message); });
    return () => controller.abort();
  }, [read]);

  const refresh = async (target: "publication" | "tokens") => {
    if (pending.current) return;
    pending.current = true; setBusy(true); setError("");
    try { await read(); }
    catch (reason) {
      if (target === "publication") setPublicationStale(true);
      setError((reason as Error).message);
    } finally { pending.current = false; setBusy(false); }
  };
  const copy = async (value: string, label: string) => {
    try { await navigator.clipboard.writeText(value); setError(""); setNotice(label); }
    catch { setError("Браузер не разрешил копирование. Выделите поле вручную и скопируйте его."); }
  };
  const issue = async (event: React.FormEvent) => {
    event.preventDefault();
    if (pending.current || unknownIssue || !name.trim()) return;
    pending.current = true; setBusy(true); setError(""); setNotice(""); setIssued(undefined); setVisible(false);
    let responseKnown = false;
    try {
      const response = await fetch(endpoint, {
        method: "POST", headers: { "content-type": "application/json" },
        body: JSON.stringify({ action: "issue", name: name.trim(), inputId: crypto.randomUUID() }),
      });
      const body = await response.json();
      responseKnown = true;
      if (!response.ok) throw new Error(errorText(body.error));
      if (typeof body.token !== "string" || !body.record?.id) { responseKnown = false; throw new Error("Ответ о выдаче токена неполный."); }
      setIssued({ token: body.token, record: body.record });
      setConnection(current => current ? { ...current, tokens: [...current.tokens, body.record] } : current);
      setNotice("Токен создан. Скопируйте его сейчас: после закрытия страницы значение повторно не показывается.");
    } catch (reason) {
      if (!responseKnown) {
        setUnknownIssue(true);
        setError("Ответ о выдаче токена не получен. Проверьте список: токен мог быть создан. Повторная выдача автоматически не отправляется.");
      } else setError((reason as Error).message);
    } finally { pending.current = false; setBusy(false); }
  };
  const revoke = async (record: ClientToken) => {
    if (pending.current) return;
    pending.current = true; setBusy(true); setError(""); setNotice("");
    try {
      const response = await fetch(endpoint, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ action: "revoke", id: record.id }) });
      const body = await response.json();
      if (!response.ok) throw new Error(errorText(body.error));
      if (body.record?.id !== record.id || !body.record?.revokedAt) throw new Error("Отзыв не подтверждён.");
      if (issued?.record.id === record.id) { setIssued(undefined); setVisible(false); }
      setConnection(current => current ? { ...current, tokens: current.tokens.map(row => row.id === record.id ? body.record : row) } : current);
      setNotice("Токен отозван. Новые MCP-запросы с ним не принимаются.");
    } catch { setError("Не удалось подтвердить отзыв. Обновите список токенов, прежде чем повторять действие."); }
    finally { pending.current = false; setBusy(false); }
  };
  const config = issued && connection ? JSON.stringify({ mcpServers: { "agent-herder": { url: connection.url, headers: { Authorization: `Bearer ${issued.token}` } } } }, null, 2) : "";

  const legacyHttps = (edge || !!meshUrl) && window.location.protocol === "https:"
    ? `${window.location.origin}/mcp` : undefined;
  const httpsAddress = publicAddress?.url ?? legacyHttps;
  const showingMesh = !!meshUrl && (!httpsAddress || transport === "mesh");
  const address = showingMesh ? meshUrl : httpsAddress ?? (edge ? `${window.location.origin}/mcp` : connection?.url);
  const usesOAuth = edge || !!httpsAddress;
  return <section className="card" aria-label="Подключение MCP">
    {meshUrl && httpsAddress && <label className="field"><span>Куда подключить</span>
      <select value={transport} onChange={event => {
        setTransport(event.target.value === "mesh" ? "mesh" : "https");
        setNotice("");
      }}>
        <option value="https">ChatGPT, claude.ai или другой MCP-клиент (HTTPS)</option>
        <option value="mesh">Другой пастух через meshd</option>
      </select>
    </label>}
    {showingMesh
      ? <p>Для другого пастуха в той же сети meshd, не для ChatGPT или claude.ai. Доступ определяется ключами сети. {httpsAddress ? "" : "Публичный HTTPS-адрес не настроен."}</p>
      : <p>Вставьте адрес в настройки MCP вашего агента. {usesOAuth ? 'Агент откроет страницу входа владельца.' : 'Токен даёт права владельца на просмотр чатов и управление ими.'}</p>}
    {!showingMesh && publicAddress && <>
      <p>{providerInfo[publicAddress.provider]}</p>
      {publicAddress.publication
        ? <McpPublicationStatus publication={publicAddress.publication} stale={publicationStale} busy={busy} onRefresh={() => void refresh("publication")} />
        : <p>Адрес задан при запуске. Чтобы проверить, что он доступен извне, подключите его в MCP-клиенте.</p>}
    </>}
    {!showingMesh && meshUrl && legacyHttps && !publicAddress && <p>Это адрес кабинета. Доступность MCP по этому адресу зависит от настроек его прокси.</p>}
    {address && <div className="row-top">
      <label className="field"><span>Адрес MCP</span><input aria-label="Адрес MCP" readOnly value={address} /></label>
      <button className="btn" type="button" onClick={() => void copy(address, "Адрес MCP скопирован.")}>Скопировать адрес</button>
    </div>}
    {connection && <>
      {connection.enabled === false && <p role="status">HTTP MCP на этом узле не включён. Выдача токенов недоступна.</p>}
      <details><summary>Подробности</summary>
      <form onSubmit={event => void issue(event)}>
        <label className="herder-settings-field"><span>Название подключения</span><input className="herder-settings-input" aria-label="Название MCP-подключения" value={name} maxLength={64} onChange={event => setName(event.target.value)} /></label>
        <button className="primary-button" type="submit" disabled={busy || unknownIssue || !name.trim() || connection.enabled === false}>{busy ? "Обрабатываю…" : "Создать токен"}</button>
      </form>
      {issued && <div className="herder-settings-block" aria-label="Новый токен MCP" data-token-id={issued.record.id}>
        <label className="herder-settings-field"><span>Bearer-токен</span><input className="herder-settings-input" aria-label="Новый bearer-токен MCP" type={visible ? "text" : "password"} value={issued.token} readOnly autoComplete="off" spellCheck={false} /></label>
        <div className="herder-settings-actions">
          <button type="button" className="herder-settings-button" onClick={() => setVisible(current => !current)}>{visible ? "Скрыть токен" : "Показать токен"}</button>
          <button type="button" className="herder-settings-button" onClick={() => void copy(issued.token, "Токен скопирован.")}>Скопировать токен</button>
          <button type="button" className="herder-settings-button" onClick={() => void copy(config, "Конфигурация MCP скопирована.")}>Скопировать конфигурацию</button>
        </div>
        <p>В клиенте выберите HTTP / Streamable HTTP и передайте заголовок <code>Authorization: Bearer &lt;токен&gt;</code>. Скопированная JSON-конфигурация уже содержит адрес и заголовок.</p>
      </div>}
      <h3>Выданные токены</h3>
      {connection.tokens.length === 0 ? <p>Токенов ещё нет.</p> : <ul id="mcp-client-token-list" aria-label="Выданные токены MCP">{connection.tokens.map(record => <li key={record.id}>
        <strong>{record.name}</strong>{" · "}{Number.isFinite(Date.parse(record.createdAt)) ? new Date(record.createdAt).toLocaleString("ru-RU") : "дата неизвестна"}{" · "}
        {record.revokedAt ? "Отозван" : <button type="button" className="quiet-button" disabled={busy} aria-label={`Отозвать токен ${record.name}`} onClick={() => void revoke(record)}>Отозвать</button>}
      </li>)}</ul>}
      <small>Отзыв запрещает новые запросы; уже отправленные команды сессиям не отменяются.</small>
      </details>
    </>}
    {notice && <p role="status">{notice}</p>}
    {error && <p className="autopilot-error" role="alert">{error}</p>}
    {!usesOAuth && !showingMesh && <div className="herder-settings-actions"><button type="button" className="herder-settings-button" disabled={busy} onClick={() => void refresh("tokens")}>Обновить список токенов</button>
      {unknownIssue && <button type="button" className="quiet-button" onClick={() => { setUnknownIssue(false); setNotice("Для нового подключения будет создан другой токен. Неиспользуемый токен из предыдущей попытки можно отозвать в списке."); }}>Создать другой токен</button>}
    </div>}
  </section>;
}
