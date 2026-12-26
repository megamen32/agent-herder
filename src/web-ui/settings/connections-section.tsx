import React from "react";

/**
 * The connection of the herder to the Notice Place.
 *
 * The integration is isolated: the herder keeps its own part of the
 * connection in its own store, and the panel only shows it. The token of the
 * service account is write-only: it goes to the file of the product once and
 * never comes back to the browser — the panel shows the fingerprint only.
 *
 * The check of the connection reads the state of the center: it starts no
 * executor of the herder and it creates no event in the center. The panel
 * shows the three answers apart — the center answered, the center took the
 * credential, the center and the herder speak one contract — and it never
 * promises a compatibility it did not see.
 *
 * The revocation is shown as it is: the record of the herder says that the
 * connection is revoked. That record is not proof that the launch authority
 * rejects the original key; no read-only verification of that key exists.
 */

export type ConnectionRecord = {
  centerUrl?: string;
  purpose?: string;
  permissions?: string[];
  state?: "connected" | "revoked";
  connectedAt?: string;
  revokedAt?: string | null;
  tokenFingerprint?: string;
};

export type ConnectionCheck = {
  reachable?: boolean;
  authorized?: boolean;
  compatible?: boolean;
  detail?: string;
  status?: number;
  checkedAt?: string;
  centerSchema?: string;
  centerStatus?: string;
  purposeAccepted?: boolean;
  project?: string;
};

export const CONNECTIONS_ENDPOINT = "/api/settings/connections";
export const CONNECTION_CHECK_ENDPOINT = "/api/settings/connections/check";
export const CONNECTION_REVOKE_ENDPOINT = "/api/settings/connections/revoke";
/** The purpose of the analysis of an incident: the route of the launch takes it and nothing else. */
export const CONNECTION_PURPOSE = "noticeplace.health-analysis";

/** The state of the connection, in one line. */
export function connectionStateText(connection: ConnectionRecord | null): string {
  if (!connection) return "Подключение к центру уведомлений не настроено.";
  if (connection.state === "revoked") {
    return `Сохранённое состояние: подключение отозвано${connection.revokedAt ? ` ${connection.revokedAt}` : ""}.`;
  }
  return `Сохранённая запись подключения к ${connection.centerUrl ?? "центру уведомлений"}, цель — ${connection.purpose ?? "не названа"}.`;
}

/** The color of the state line, by the meaning of the state in both themes. */
export function connectionStateClass(connection: ConnectionRecord | null): string {
  const base = "herder-settings-state";
  if (!connection) return `${base} ${base}-pending`;
  return connection.state === "revoked" ? `${base} ${base}-error` : `${base} ${base}-applied`;
}

/** What the check found, in words. */
export function checkText(check: ConnectionCheck | null): string {
  if (!check) return "";
  const parts = [
    check.reachable ? "центр ответил" : "центр не ответил",
    check.authorized ? "авторизация принята" : "авторизация не подтверждена",
    check.compatible ? "совместимость подтверждена" : "совместимость не подтверждена",
  ];
  return `${parts.join(" · ")}. ${check.detail ?? ""}`.trim();
}

/** What the answer of the check says about the connection, in one line. */
export function checkEvidenceText(check: ConnectionCheck | null): string {
  if (!check) return "";
  const parts: string[] = [];
  if (check.centerSchema) parts.push(`контракт центра: ${check.centerSchema}`);
  if (check.centerStatus) parts.push(`состояние центра: ${check.centerStatus}`);
  if (check.project) parts.push(`проект: ${check.project}`);
  if (check.checkedAt) parts.push(`проверено ${check.checkedAt}`);
  return parts.join(" · ");
}

/** The local saved record is distinct from proof of the launch key's authority. */
export type SavedConnectionRead = { kind: "record"; connection: ConnectionRecord | null } | { kind: "unknown"; status: number };

export function classifySavedConnectionRead(status: number, redirected: boolean, body: unknown): SavedConnectionRead {
  const unknown: SavedConnectionRead = { kind: "unknown", status };
  if (status !== 200 || redirected || !body || typeof body !== "object") return unknown;
  const envelope = body as { ok?: unknown; connection?: unknown };
  if (envelope.ok !== true) return unknown;
  if (envelope.connection === null) return { kind: "record", connection: null };
  if (!envelope.connection || typeof envelope.connection !== "object") return unknown;
  const c = envelope.connection as ConnectionRecord;
  if ((c.state !== "revoked" && c.state !== "connected") || typeof c.centerUrl !== "string" ||
    typeof c.purpose !== "string" || typeof c.connectedAt !== "string" || !Array.isArray(c.permissions) ||
    !c.permissions.every(value => typeof value === "string") ||
    (c.state === "revoked" ? typeof c.revokedAt !== "string" || !c.revokedAt : c.revokedAt !== null) ||
    (c.tokenFingerprint !== undefined && typeof c.tokenFingerprint !== "string")) return unknown;
  return { kind: "record", connection: { centerUrl: c.centerUrl, purpose: c.purpose, permissions: c.permissions,
    state: c.state, connectedAt: c.connectedAt, revokedAt: c.revokedAt, tokenFingerprint: c.tokenFingerprint } };
}

/** Read the saved record only. Never submit a launch, even with a dummy key. */
export async function readSavedConnection(fetchImpl: typeof fetch = fetch): Promise<SavedConnectionRead> {
  try {
    const response = await fetchImpl(CONNECTIONS_ENDPOINT, { method: "GET", cache: "no-store", redirect: "manual" });
    return classifySavedConnectionRead(response.status, response.redirected, await response.json().catch(() => undefined));
  } catch {
    return { kind: "unknown", status: 0 };
  }
}

export function revokeEffectText(read: SavedConnectionRead | null): string {
  if (!read) return "";
  const local = read.kind === "unknown"
    ? `Не удалось подтвердить сохранённую запись${read.status ? ` (HTTP ${read.status})` : ""}.`
    : read.connection?.state === "revoked" ? "В herder сохранена запись об отзыве."
      : read.connection?.state === "connected" ? "В herder подключение записано как действующее."
        : "В herder нет сохранённой записи о подключении.";
  return `${local} Разрешение ключа для запуска не проверено: нет доступной проверки этого ключа без запуска.`;
}

export function ConnectionsSection(): React.ReactElement {
  const [connection, setConnection] = React.useState<ConnectionRecord | null>(null);
  const [centerUrl, setCenterUrl] = React.useState("");
  const [purpose, setPurpose] = React.useState("");
  const [permissions, setPermissions] = React.useState("");
  const [token, setToken] = React.useState("");
  const [check, setCheck] = React.useState<ConnectionCheck | null>(null);
  const [savedRead, setSavedRead] = React.useState<SavedConnectionRead | null>(null);
  const [connectionKnown, setConnectionKnown] = React.useState(false);
  const [confirming, setConfirming] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [busy, setBusy] = React.useState(false);

  const connected = connection?.state === "connected";
  const revoked = connection?.state === "revoked";

  const read = React.useCallback(async (): Promise<void> => {
    try {
      const result = await readSavedConnection();
      if (result.kind === "unknown") { setSavedRead(result); return; }
      const current = result.connection;
      setConnection(current);
      setConnectionKnown(true);
      if (current?.state === "revoked") setSavedRead(result);
      // The form shows the connection that is in effect, and the owner edits
      // the fields of that connection instead of writing them again.
      setCenterUrl(current?.centerUrl ?? "");
      setPurpose(current?.purpose ?? CONNECTION_PURPOSE);
      setPermissions((current?.permissions ?? []).join(", "));
    } catch (cause) {
      setError((cause as Error).message);
    }
  }, []);

  React.useEffect(() => { void read(); }, [read]);

  const connect = async (): Promise<void> => {
    setBusy(true);
    setError(null);
    try {
      const response = await fetch(CONNECTIONS_ENDPOINT, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          centerUrl: centerUrl.trim(),
          purpose: purpose.trim(),
          permissions: permissions.split(",").map((item) => item.trim()).filter(Boolean),
          ...(token.trim() ? { token: token.trim() } : {}),
        }),
      });
      const body = await response.json() as { ok?: boolean; connection?: ConnectionRecord; error?: string };
      if (!response.ok) {
        setError(body.error ?? `сервер ответил ${response.status}`);
        return;
      }
      setConnection(body.connection ?? null);
      // The token is write-only: it is gone from the browser right away.
      setToken("");
      setCheck(null);
      setSavedRead(null);
      setConnectionKnown(true);
      setConfirming(false);
    } catch (cause) {
      setError((cause as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const runCheck = async (): Promise<void> => {
    setBusy(true);
    setError(null);
    try {
      const response = await fetch(CONNECTION_CHECK_ENDPOINT, { method: "POST" });
      const body = await response.json() as { ok?: boolean; check?: ConnectionCheck; error?: string };
      if (!response.ok) {
        setError(body.error ?? `сервер ответил ${response.status}`);
        return;
      }
      setCheck(body.check ?? null);
    } catch (cause) {
      setError((cause as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const runSavedRead = async (): Promise<void> => {
    setBusy(true);
    setError(null);
    try {
      const result = await readSavedConnection();
      setSavedRead(result);
      if (result.kind === "record") {
        setConnection(result.connection);
        setConnectionKnown(true);
        setCheck(null);
      }
    } finally {
      setBusy(false);
    }
  };

  const revoke = async (): Promise<void> => {
    setBusy(true);
    setError(null);
    try {
      const response = await fetch(CONNECTION_REVOKE_ENDPOINT, { method: "POST", redirect: "manual" });
      const result = classifySavedConnectionRead(response.status, response.redirected, await response.json().catch(() => undefined));
      setSavedRead(result);
      if (result.kind !== "record" || result.connection?.state !== "revoked") {
        setError("Не удалось подтвердить запись об отзыве. Проверьте сохранённую запись.");
        return;
      }
      setConnection(result.connection);
      setConnectionKnown(true);
      setCheck(null);
      setConfirming(false);
    } catch {
      setSavedRead({ kind: "unknown", status: 0 });
      setError("Не удалось подтвердить запись об отзыве. Проверьте сохранённую запись.");
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="herder-settings-block" aria-label="Подключение к центру уведомлений">
      <h2>Подключение к центру уведомлений</h2>
      <p className={connectionStateClass(connection)} role="status">{connectionKnown ? `${savedRead?.kind === "unknown" ? "Последняя прочитанная запись: " : ""}${connectionStateText(connection)}` : "Сохранённое состояние подключения не подтверждено."}</p>
      <p className="herder-settings-hint">
        Подключение изолировано: herder хранит свою часть подключения в своём хранилище, общего env-файла нет.
        Проверка соединения подтверждает авторизацию и совместимость и не запускает исполнителя.
      </p>
      <p className="herder-settings-hint">
        Запуск с центра доходит до herder запросом POST /api/automation/project-launch: токен
        service-учётной записи идёт в заголовке Authorization и не в теле, запрос несёт purpose,
        operation_id и модель запуска. Проверка соединения этот запрос не делает.
      </p>

      {connection?.permissions?.length ? (
        <p className="herder-settings-hint">Разрешения, выданные владельцем: {connection.permissions.join(", ")}.</p>
      ) : null}
      {connection?.connectedAt ? (
        <p className="herder-settings-hint">Запись подключения создана {connection.connectedAt}.</p>
      ) : null}

      <div className="herder-settings-row">
        <label className="herder-settings-field">
          <span>Адрес центра</span>
          <input
            value={centerUrl}
            onChange={(event) => setCenterUrl(event.target.value)}
            placeholder="https://center.example"
            aria-label="Адрес центра уведомлений"
          />
        </label>
        <label className="herder-settings-field">
          <span>Цель подключения</span>
          <input
            value={purpose}
            onChange={(event) => setPurpose(event.target.value)}
            placeholder={CONNECTION_PURPOSE}
            aria-label="Цель подключения"
          />
        </label>
      </div>
      <div className="herder-settings-row">
        <label className="herder-settings-field">
          <span>Разрешения</span>
          <input
            value={permissions}
            onChange={(event) => setPermissions(event.target.value)}
            placeholder="через запятую"
            aria-label="Разрешения подключения"
          />
        </label>
        <label className="herder-settings-field">
          <span>Ключ сервисной учётной записи</span>
          <input
            type="password"
            autoComplete="off"
            value={token}
            onChange={(event) => setToken(event.target.value)}
            aria-label="Ключ сервисной учётной записи"
          />
        </label>
      </div>
      <div className="herder-settings-actions">
        <button type="button" className="herder-settings-button" onClick={() => { void connect(); }} disabled={busy}>
          {busy ? "Подключаю…" : "Подключить"}
        </button>
        <button type="button" className="herder-settings-button" onClick={() => { void runCheck(); }} disabled={busy || !connected}>
          Проверить соединение
        </button>
        {confirming ? (
          <>
            <button type="button" className="herder-settings-button herder-settings-button-danger" onClick={() => { void revoke(); }} disabled={busy}>
              Точно отозвать
            </button>
            <button type="button" className="herder-settings-button" onClick={() => setConfirming(false)} disabled={busy}>
              Отмена
            </button>
          </>
        ) : (
          <button type="button" className="herder-settings-button herder-settings-button-danger" onClick={() => setConfirming(true)} disabled={busy || !connected}>
            Отозвать
          </button>
        )}
        {revoked || savedRead ? (
          <button type="button" className="herder-settings-button" onClick={() => { void runSavedRead(); }} disabled={busy}>
            Проверить сохранённую запись
          </button>
        ) : null}
      </div>

      {connection?.tokenFingerprint ? (
        <p className="herder-settings-hint">Ключ сервисной учётной записи: {connection.tokenFingerprint}. Значение ключа не показывается и не выгружается.</p>
      ) : null}
      {error ? <p className="herder-settings-error" role="alert">{error}</p> : null}
      {check ? (
        <>
          <p className="herder-settings-notice" role="status">{checkText(check)}</p>
          {checkEvidenceText(check) ? <p className="herder-settings-hint">{checkEvidenceText(check)}</p> : null}
        </>
      ) : null}
      {savedRead ? (
        <p className="herder-settings-notice" role="status">{revokeEffectText(savedRead)}</p>
      ) : null}
    </section>
  );
}
