"""Small offline regression tests for public-only product navigation."""
import hashlib
import json
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import urlsplit
import re
import subprocess
import unittest

ROOT = Path(__file__).resolve().parent

class Links(HTMLParser):
    def __init__(self, html):
        super().__init__()
        self.items = []
        self.feed(html)
    def handle_starttag(self, tag, attrs):
        if tag == 'a':
            self.items.append(dict(attrs))

class PublicNavigationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.html = (ROOT / 'index.html').read_text()
        cls.links = Links(cls.html).items
    def test_analytics_and_github_click(self):
        self.assertIn('<script data-site-id="9">', self.html)
        self.assertIn('Keep only the referring origin', self.html)
        self.assertTrue(any(link.get('data-rybbit-event') == 'gh_click' for link in self.links))
        self.assertTrue(any(link.get('data-rybbit-event') == 'docs_open' for link in self.links))
        self.assertIn("window.rybbit?.event('install_copy')", (ROOT / 'landing.js').read_text())
    def test_campaign_tracks_only_approved_values(self):
        code = """
const vm = require('node:vm'); const fs = require('node:fs');
const events = []; let load;
const window = {location:{search:'?utm_source=github&utm_medium=oss&utm_campaign=install&email=private@example.com'}, rybbit:{event:(...x)=>events.push(x)},addEventListener:(_,f)=>load=f};
vm.runInNewContext(fs.readFileSync(process.argv[1],'utf8'),{window,URLSearchParams});load();
if (JSON.stringify(events)!=='[["campaign",{"source":"github","medium":"oss","campaign":"install"}]]') process.exit(1);
window.location.search='?utm_source=private-person&utm_campaign=private';load();
if (events.length!==1) process.exit(2);
window.location.search='?utm_source=car-vs-taxi&utm_medium=oss&utm_campaign=docs';load();
if (events[1][1].source!=='car-vs-taxi') process.exit(3);
"""
        subprocess.run(['node', '-e', code, str(ROOT / 'analytics.js')], check=True)
    def test_only_public_external_destinations(self):
        allowed = {'github.com', 'bezrabotnyi.com', 'agentherder.bezrabotnyi.com',
                   'shtatno.bezrabotnyi.com', 'notify.bezrabotnyi.com',
                   'became.bezrabotnyi.com', 'msg.bezrabotnyi.com', 'airlockrun.ru'}
        for link in self.links:
            host = urlsplit(link.get('href', '')).hostname
            if host:
                self.assertIn(host, allowed)
    def test_no_link_leads_strangers_to_a_sign_in_page(self):
        hosts = {urlsplit(a.get('href', '')).hostname for a in self.links}
        self.assertFalse(hosts & {'notice.bezrabotnyi.com', 'agent.bezrabotnyi.com'})
        self.assertNotIn('header-console', self.html)
    def test_published_pictures_are_listed_unchanged_and_used(self):
        listed = {row['file']: row for row in json.loads((ROOT / 'assets/captures.json').read_text())}
        self.assertEqual(set(listed), {path.name for path in (ROOT / 'assets').glob('*.png')})
        script = (ROOT / 'landing.js').read_text()
        used = set(re.findall(r'assets/([\w-]+\.png)', self.html + script))
        self.assertEqual(used, set(listed))
        for name, row in listed.items():
            data = (ROOT / 'assets' / name).read_bytes()
            self.assertEqual(hashlib.sha256(data).hexdigest(), row['sha256'])
            self.assertIn('width="%d" height="%d"' % tuple(row['size']), self.html)
    def test_each_tab_has_its_screen(self):
        script = (ROOT / 'landing.js').read_text()
        for shot in re.findall(r'data-shot="(\w+)"', self.html):
            self.assertIn("  %s: {src: 'assets/screen-%s.png'" % (shot, shot), script)

    def test_hero_and_closing_start_self_hosted_install(self):
        primary = [a for a in self.links if 'primary' in a.get('class', '').split()]
        self.assertEqual(len(primary), 2)
        self.assertTrue(all(a['href'] == '#start' for a in primary))
    def test_source_and_documentation_preserved(self):
        urls = {a.get('href') for a in self.links}
        self.assertIn('https://github.com/megamen32/agent-herder', urls)
        self.assertIn('https://github.com/megamen32/agent-herder/blob/main/README.ru.md', urls)
    def test_ecosystem_destinations(self):
        urls = {a.get('href') for a in self.links}
        for host in ['shtatno', 'notify', 'became', 'msg']:
            self.assertIn('https://' + host + '.bezrabotnyi.com/', urls)
    def test_airlock_is_partner_at_official_site(self):
        partner = re.search(r'<span class="partner-project">(.*?)</span>', self.html)
        self.assertIsNotNone(partner)
        self.assertIn('Партнёрская интеграция:', partner.group(1))
        self.assertIn('href="https://airlockrun.ru/"', partner.group(1))
    def test_mobile_ecosystem_navigation_is_not_hidden(self):
        css = (ROOT / 'styles.css').read_text()
        self.assertIn('.related-projects{display:flex;', css)
        self.assertIn('class="related-projects wrap"', self.html)

if __name__ == '__main__':
    unittest.main()
