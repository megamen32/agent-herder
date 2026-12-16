// Only known campaign labels are sent; arbitrary query parameters stay in the browser.
window.addEventListener('load', () => {
  const query = new URLSearchParams(window.location.search);
  const allowed = {
    source: ['github', 'telegram', 'newsletter', 'search', 'agent-herder', 'LastHumanCommit'],
    medium: ['oss', 'social', 'referral', 'email', 'organic'],
    campaign: ['install', 'release', 'docs'],
  };
  const properties = Object.fromEntries(Object.entries(allowed).flatMap(([key, values]) => {
    const value = query.get(`utm_${key}`);
    return values.includes(value) ? [[key, value]] : [];
  }));
  if (Object.keys(properties).length) window.rybbit?.event('campaign', properties);
});
