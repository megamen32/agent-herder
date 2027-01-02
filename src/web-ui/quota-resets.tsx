import React from "react";

export type ResetGrant = {
  window: string;
  left: number;
  expiresAt: number | null;
  spendAt: number | null;
  whenExhausted?: boolean;
  renewals: number[];
  token?: string | null;
};
export type ResetCard = { account?: string | null; unread?: boolean; grants: ResetGrant[] };
export type ResetConfirmation = { account: string; token: string };
export type ResetNotice = { account: string; message: string; failed?: boolean };

const dates = new Intl.DateTimeFormat("ru-RU", {
  day: "numeric", month: "long", hour: "2-digit", minute: "2-digit",
});

export function resetGrantWords(grant: ResetGrant, now: number) {
  const name = ({
    weekly: "Недельный лимит", session: "Короткий лимит",
    full: "Все лимиты", model: "Лимит модели",
  } as Record<string, string>)[grant.window] ?? "Лимит подписки";
  const expiry = grant.expiresAt == null ? "Срок не указан" : `До ${dates.format(grant.expiresAt)}`;
  const automatic = grant.spendAt == null ? "Пастух не применит автоматически"
    : `Пастух применит ${grant.spendAt <= now ? "при ближайшей проверке" : dates.format(grant.spendAt)}${grant.whenExhausted ? " или раньше, если лимит исчерпан и нескоро обновится сам" : ""}`;
  const renewals = [...new Set(grant.renewals)].map(seconds => dates.format(seconds * 1000)).join(" / ");
  const renewal = renewals ? `Без сброса лимит обновится: ${renewals}.` : "Когда лимит обновится сам, неизвестно.";
  return { name, expiry, automatic, renewal };
}

export function ResetMessage({ notice }: { notice: ResetNotice }) {
  return <div className={notice.failed ? "notice bad" : "notice"} role={notice.failed ? "alert" : "status"}>{notice.message}</div>;
}

export function QuotaResets({ card, busy, onReset, notice, now = Date.now() }: {
  card?: ResetCard; busy: boolean; onReset: (confirmation: ResetConfirmation) => void; notice?: ResetNotice; now?: number;
}) {
  const [confirming, setConfirming] = React.useState<string>();
  if (!card || (!card.unread && !card.grants.length && !notice)) return null;
  return <div className="quota-resets">
    <strong>Бесплатные сбросы</strong>
    {card.unread && <p className="row-sub">Не удалось прочитать доступные сбросы.</p>}
    {card.grants.length > 0 && <ul className="rows quota-reset-list">
      {card.grants.map((grant, index) => {
        const words = resetGrantWords(grant, now);
        const account = card.account;
        const token = grant.token;
        const confirm = confirming != null && confirming === token;
        return <li key={token ?? index}>
          <div className="row-top">
            <strong>{words.name} · осталось {grant.left}</strong>
            {!confirm && !card.unread && account && token && <button className="btn" type="button" disabled={busy}
              onClick={() => setConfirming(token)}>Сбросить сейчас</button>}
          </div>
          <div className="row-sub">{words.expiry}. {words.automatic}.</div>
          {confirm && account && token && !card.unread && <div className="notice wait quota-reset-confirm">
            <div>Потратится один сброс. Это нельзя отменить. {words.renewal}</div>
            <div className="quota-reset-actions">
              <button className="btn" type="button" disabled={busy} onClick={() => {
                setConfirming(undefined);
                onReset({ account, token });
              }}>Подтвердить сброс</button>
              <button className="btn" type="button" onClick={() => setConfirming(undefined)}>Отмена</button>
            </div>
          </div>}
        </li>;
      })}
    </ul>}
    {notice && <ResetMessage notice={notice} />}
  </div>;
}
