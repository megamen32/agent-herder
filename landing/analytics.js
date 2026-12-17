// Only known campaign labels are sent; arbitrary query parameters stay in the browser.
window.addEventListener('load', () => {
  const query = new URLSearchParams(window.location.search);
  const allowed = {
    source: ['github', 'telegram', 'newsletter', 'search', 'google', 'bing', 'youtube', 'reddit', 'twitter', 'x', 'vk', 'habr',
      'AI_Battle', 'Codex-Chrome-Extension', 'LastHumanCommit', 'SmartNotesNotify', 'WhisperServer',
      'abyss-frontiers-octobox-prototype', 'agent-herder', 'ai-race', 'autopost_telegram_vk_max',
      'babel-ru-github-pages', 'bookstream', 'car-vs-taxi', 'chatgpt-multi', 'contribution-ledger',
      'docbench', 'fluentity', 'focus-group', 'fpg-grants-analytics', 'gender_simulation',
      'git-private2public', 'glm53', 'gptadmin_opensource', 'noticeplace', 'peewee-sqlite-jsonfield',
      'tg-convert', 'tg-format-bot-vercel', 'topology-of-the-space-of-all-texts', 'universal-userio'],
    medium: ['oss', 'social', 'referral', 'email', 'organic'],
    campaign: ['install', 'release', 'docs'],
  };
  const properties = Object.fromEntries(Object.entries(allowed).map(([key, values]) => {
    const value = query.get(`utm_${key}`);
    return [key, values.includes(value) ? value : null];
  }));
  // A campaign is only complete with all three labels; partial labels are noise.
  if (Object.values(properties).every(Boolean)) window.rybbit?.event('campaign', properties);
});
