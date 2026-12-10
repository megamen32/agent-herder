(() => {
  try {
    let activeConversation = null;
    let wasBusy = false;
    let pending = null;
    const emitted = new Set();
    const isBusy = () => [...document.querySelectorAll('button')].some(button =>
      button.getAttribute('data-testid') === 'stop-button' ||
      /^(Stop generating|Stop response|Остановить генерацию|Остановить ответ|Остановить)$/i.test(button.getAttribute('aria-label') || ''));
    const check = () => {
      try {
        const conversationId = /^\/c\/([a-z0-9-]+)$/i.exec(location.pathname)?.[1];
        if (conversationId !== activeConversation) {
          clearTimeout(pending);
          pending = null;
          activeConversation = conversationId;
          wasBusy = false;
        }
        if (!conversationId) return;
        const busy = isBusy();
        if (busy && pending) { clearTimeout(pending); pending = null; }
        if (wasBusy && !busy) {
          pending = setTimeout(() => {
            try {
              pending = null;
              if (activeConversation !== conversationId || isBusy() || !location.pathname.endsWith('/c/' + conversationId)) return;
              const messages = document.querySelectorAll('[data-message-author-role="assistant"][data-message-id]');
              const messageId = messages[messages.length - 1]?.getAttribute('data-message-id');
              const key = `${conversationId}:${messageId}`;
              if (messageId && !emitted.has(key)) {
                bezbrowser.emit('answer-ready', {conversationId, messageId, ts: Date.now()});
                emitted.add(key);
              }
            } catch (_) {}
          }, 500);
        }
        wasBusy = busy;
      } catch (_) {}
    };
    new MutationObserver(check).observe(document.documentElement, {subtree: true, childList: true, attributes: true});
    check();
  } catch (_) {}
})();
