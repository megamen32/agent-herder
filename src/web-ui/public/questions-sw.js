/* Standard Web Push entry point. No fetch/cache handler: private chats and
 * question bodies must never be copied into an offline cache or lock screen. */
const questionId = value => typeof value === 'string' && /^[A-Za-z0-9._:-]{1,256}$/.test(value) ? value : null;
const two = n => String(n).padStart(2, '0');

/* Local wall time of an ISO instant: «07:01» today, «28.12 07:01» otherwise. */
const localTime = (iso, now = new Date()) => {
  const at = typeof iso === 'string' && iso.length <= 64 ? new Date(iso) : null;
  if (!at || Number.isNaN(at.getTime())) return null;
  const time = two(at.getHours()) + ':' + two(at.getMinutes());
  const today = at.getFullYear() === now.getFullYear() && at.getMonth() === now.getMonth() && at.getDate() === now.getDate();
  return {label: today ? time : `${two(at.getDate())}.${two(at.getMonth() + 1)} ${time}`, timestamp: at.getTime()};
};

/* The one-field reply a notification button sends: {id, answers:{field:[label]}}. */
const buttonReply = (id, reply, action) => {
  const label = Array.isArray(reply?.labels) && /^\d$/.test(action ?? '') ? reply.labels[Number(action)] : undefined;
  return id && typeof reply?.field === 'string' && reply.field && typeof label === 'string' && label
    ? {id, answers: {[reply.field]: [label]}} : null;
};
const receiptText = status => status === 'answered' ? 'Ответ принят' : status === 'already_closed' ? 'Уже отвечено' : null;

/* Notice Place incidents share the subscription and bring their own text:
 * {kind:'incident', id, title, body, severity, url, tag, state}. */
const text = (value, max) => typeof value === 'string' ? value.slice(0, max) : '';
const webUrl = value => {
  if (typeof value !== 'string' || value.length > 2048) return null;
  try {
    const url = new URL(value);
    return url.protocol === 'https:' || url.protocol === 'http:' ? url.href : null;
  } catch { return null; }
};
const incidentNotice = message => {
  const tag = text(message.tag, 128) || text(message.id, 128) || 'incident';
  return [text(message.title, 150) || 'Авария', {
    body: text(message.body, 300),
    icon: '/assets/herder-icon-192.png',
    tag: 'herder-incident-' + tag,
    renotify: true,
    data: {kind: 'incident', url: webUrl(message.url)},
    ...(['critical', 'emergency'].includes(message.severity) && message.state !== 'resolved' &&
      !/Android|iPhone|iPad|iPod/.test(self.navigator?.userAgent ?? '') ? {requireInteraction: true} : {}),
  }];
};

self.addEventListener('push', event => {
  let message = {};
  try { message = event.data?.json() ?? {}; } catch { /* generic notification */ }
  if (message?.kind === 'incident') {
    event.waitUntil(self.registration.showNotification(...incidentNotice(message)));
    return;
  }
  const id = questionId(message.id);
  /* Answered on another device: take it off this one as far as the browser
   * allows; a later tap opens the page, which says «Уже отвечено». */
  if (message?.kind === 'close') {
    event.waitUntil((async () => {
      if (!id || !self.registration.getNotifications) return;
      for (const shown of await self.registration.getNotifications({tag: 'herder-question-' + id})) shown.close();
    })());
    return;
  }
  const sameOrigin = value => {
    if (typeof value !== 'string') return null;
    try {
      const candidate = new URL(value, self.location.origin);
      return candidate.origin === self.location.origin ? candidate.href : null;
    } catch { return null; }
  };
  const navigate = sameOrigin(message.notification?.navigate);
  const fallback = sameOrigin(message.notification?.questionFallback);
  const standard = message.web_push === 8030 && message.notification;
  const actions = Array.isArray(message.notification?.actions) &&
    message.notification.actions.length <= (self.Notification?.maxActions ?? 0)
    ? message.notification.actions.filter(action => typeof action?.action === 'string' && typeof action?.title === 'string')
      .map(({action, title}) => ({action, title})) : [];
  const body = standard && typeof message.notification.body === 'string' ? message.notification.body : 'Агент ждёт вашего решения.';
  const when = standard ? localTime(message.asked_at) : null;
  event.waitUntil(self.registration.showNotification(
    standard && typeof message.notification.title === 'string' ? message.notification.title : 'Пастух', {
    body: when ? `${body} · ${when.label}` : body,
    icon: '/assets/herder-icon-192.png',
    tag: id ? 'herder-question-' + id : 'herder-question',
    data: { id, url: navigate, ...(fallback ? {fallback} : {}), reply: actions.length ? message.reply : undefined, ...(message.kind === 'finished' ? {kind: 'finished'} : {}) },
    ...(when ? {timestamp: when.timestamp} : {}),
    ...(actions.length ? {actions} : {}),
    ...(message.kind === 'question' && !/Android|iPhone|iPad|iPod/.test(self.navigator?.userAgent ?? '') ? {requireInteraction: true} : {}),
  }));
});

self.addEventListener('notificationclick', event => {
  event.notification.close();
  if (event.notification.data?.kind === 'incident') {
    const target = webUrl(event.notification.data.url) ?? new URL('/', self.location.origin).href;
    event.waitUntil(self.clients.openWindow(target));
    return;
  }
  const data = event.notification.data;
  const url = new URL((event.action ? data?.fallback || data?.url : data?.url) || '/questions', self.location.origin);
  const sessionTap = !event.action && url.hash.startsWith('#/session/');
  const finished = data?.kind === 'finished';
  if (!sessionTap) { url.pathname = '/questions'; url.searchParams.delete('page'); }
  const id = finished || sessionTap ? null : questionId(data?.id);
  if (id) url.searchParams.set('question', id);
  event.waitUntil((async () => {
    const answer = event.action ? buttonReply(id, event.notification.data?.reply, event.action) : null;
    if (answer) {
      try {
        const response = await fetch('/api/human-questions/reply', {method:'POST',credentials:'same-origin',
          headers:{'content-type':'application/json'},body:JSON.stringify(answer)});
        const contentType = response.headers.get('content-type') || '';
        const receipt = contentType.includes('application/json') && response.ok ? await response.json() : null;
        const text = receiptText(receipt?.status);
        if (text) {
          await self.registration.showNotification('Пастух', {body:text, tag:'herder-answer-'+id});
          return;
        }
      } catch { /* Sign-in or network failure opens the exact question. */ }
    }
    for (const client of await self.clients.matchAll({ type: 'window', includeUncontrolled: true })) {
      if (new URL(client.url).origin !== self.location.origin || !client.navigate) continue;
      try {
        if (!event.action && client.postMessage && id && new URL(client.url).pathname==='/') {
          client.postMessage({type: 'herder-open-question', id});
          await client.focus();
          return;
        }
        const opened = await client.navigate(url.href);
        if (opened) { await opened.focus(); return; }
      } catch { /* Fall back to an ordinary cabinet tab. */ }
    }
    await self.clients.openWindow(url.href);
  })());
});
