import * as React from "react";

export function DeepSeekPace() {
  const [limits, setLimits] = React.useState<{minute:number; hour:number}>();
  const [status, report] = React.useState("");
  async function update(body?: string) {
    try {
      const response = await fetch("/api/settings/deepseek-pace", body ? {method:"PUT", headers:{"Content-Type":"application/json"}, body} : undefined);
      if (!response.ok) throw Error();
      setLimits(await response.json());
      report(body ? "Сохранено" : "");
    } catch { report("Настройки DeepSeek недоступны"); }
  }
  React.useEffect(() => { void update(); }, []);
  return <section aria-label="DeepSeek"><h2>DeepSeek</h2>
    <p>Общий лимит всех чатов аккаунта, включая результаты команд и повторы.</p>
    {limits && <form onChange={() => report("")} onSubmit={event => {
      event.preventDefault();
      const data = new FormData(event.currentTarget);
      void update(JSON.stringify({minute:Number(data.get("minute")), hour:Number(data.get("hour"))}));
    }}>
      <label>Сообщений в минуту <input type="number" name="minute" min="1" required defaultValue={limits.minute}/></label>
      <label>Сообщений в час <input type="number" name="hour" min="1" required defaultValue={limits.hour}/></label>
      <button type="submit">Сохранить лимиты</button>
    </form>}<p role="status">{status}</p>
  </section>;
}
