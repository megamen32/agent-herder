/* Standard Web Push entry point. No fetch/cache handler: private chats and
 * question bodies must never be copied into an offline cache or lock screen. */
const questionId = value => typeof value === 'string' && /^[A-Za-z0-9._:-]{1,256}$/.test(value) ? value : null;

self.addEventListener('push', event => {
  let message = {};
  try { message = event.data?.json() ?? {}; } catch { /* generic notification */ }
  const id = questionId(message.id);
  let navigate = null;
  try {
    const candidate = new URL(message.notification?.navigate, self.location.origin);
    if (candidate.origin === self.location.origin) navigate = candidate.href;
  } catch { /* Keep the ordinary inbox fallback. */ }
  const standard = message.web_push === 8030 && message.notification;
  const actions = Array.isArray(message.notification?.actions) &&
    message.notification.actions.length <= (self.Notification?.maxActions ?? 0)
    ? message.notification.actions.filter(action => typeof action?.action === 'string' && typeof action?.title === 'string') : [];
  event.waitUntil(self.registration.showNotification(
    standard && typeof message.notification.title === 'string' ? message.notification.title : 'Пастух', {
    body: standard && typeof message.notification.body === 'string' ? message.notification.body : 'Агент ждёт вашего решения.',
    icon: '/assets/herder-icon-192.png',
    tag: id ? 'herder-question-' + id : 'herder-question',
    data: { id, url: navigate, answers: actions.length ? message.answers : undefined },
    ...(actions.length ? {actions} : {}),
    ...(message.kind === 'question' && !/Android|iPhone|iPad|iPod/.test(self.navigator?.userAgent ?? '') ? {requireInteraction: true} : {}),
  }));
});

self.addEventListener('notificationclick', event => {
  event.notification.close();
  const url = new URL(event.notification.data?.url || '/', self.location.origin);
  url.searchParams.set('page', 'questions');
  const id = questionId(event.notification.data?.id);
  if (id) url.searchParams.set('question', id);
  event.waitUntil((async () => {
    const answer = event.notification.data?.answers?.[event.action];
    const codex=id?.startsWith('codex:') && answer?.id===id && answer.session?.harness==='codex';
    if (event.action && answer && (codex || (id===`workflow:${answer.run_id}:${answer.question_id}` && typeof answer.run_id === 'string' &&
        typeof answer.question_id === 'string' && typeof answer.text === 'string'))) {
      try {
        const response = await fetch(codex?'/api/human-questions/codex-answer':'/api/human-questions/answer', {method:'POST',credentials:'same-origin',
          headers:{'content-type':'application/json'},body:JSON.stringify(answer)});
        const contentType = response.headers.get('content-type') || '';
        const receipt=contentType.includes('application/json') && response.ok ? await response.json() : null;
        if (receipt?.ok === true && (!codex || receipt.status==='resolved')) {
          await self.registration.showNotification('Пастух', {body:'Ответ принят.', tag:'herder-answer-'+id});
          return;
        }
        if (response.status === 409) {
          await self.registration.showNotification('Пастух', {body:'Уже отвечено.', tag:'herder-answer-'+id});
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
