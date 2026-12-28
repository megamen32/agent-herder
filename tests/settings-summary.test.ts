import { expect, it } from 'vitest';
import { eventText } from '../src/web-ui/hooks-section.js';
import { environmentName, environmentText } from '../src/web-ui/settings/harness-runtime-section.js';

it('describes events without protocol names', () => {
  expect(eventText('PreToolUse')).toBe('Перед действием агент проверяет разрешение.');
  expect(eventText('Stop')).toContain('останов');
});

it('distinguishes a site check from machine availability', () => {
  expect(environmentName({id: 'zai', name: 'zai'})).toBe('Z.ai');
  expect(environmentText(false)).toBe('События выключены');
  expect(environmentText(true, 1000)).toContain('Последняя проверка');
});
