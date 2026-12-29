/* Standard Web Push entry point. No fetch/cache handler: private chats and
 * question bodies must never be copied into an offline cache or lock screen. */
const questionId = value => typeof value === 'string' && /^[A-Za-z0-9._:-]{1,256}$/.test(value) ? value : null;

self.addEventListener('push', event => {
  let id = null;
  try { id = questionId(event.data?.json()?.id); } catch { /* generic notification */ }
  event.waitUntil(self.registration.showNotification('Agent Herder', {
    body: 'Агент ждёт вашего решения.',
    icon: '/assets/herder-icon.svg',
    tag: id ? 'herder-question-' + id : 'herder-question',
    data: { id },
  }));
});

self.addEventListener('notificationclick', event => {
  event.notification.close();
  const url = new URL('/', self.location.origin);
  url.searchParams.set('page', 'questions');
  const id = questionId(event.notification.data?.id);
  if (id) url.searchParams.set('question', id);
  event.waitUntil((async () => {
    for (const client of await self.clients.matchAll({ type: 'window', includeUncontrolled: true })) {
      if (new URL(client.url).origin !== self.location.origin || !client.navigate) continue;
      try {
        const opened = await client.navigate(url.href);
        if (opened) { await opened.focus(); return; }
      } catch { /* Fall back to an ordinary cabinet tab. */ }
    }
    await self.clients.openWindow(url.href);
  })());
});
