import {describe,expect,it} from 'vitest';
import {sessionKeyFromHash} from '../src/web-ui/session-list.js';
import {referenceRetryMs,sessionReference,sessionReferencePath} from '../src/web-ui/session-reference.js';
import {sessionDetailsErrorText} from '../src/web-ui/session-error-text.js';

describe('links of alarms that name a session by the reference of the herder',()=>{
  it('reads the reference of the link sent on 30.12.2026, with the word session twice, and of a repaired one',()=>{
    for(const link of ['#/session/session%3Asession%3A549bec576e55a1e5c12f584586a9e40c','#/session/session%3A549bec576e55a1e5c12f584586a9e40c']){
      expect(sessionReference(sessionKeyFromHash(link))).toBe('session:549bec576e55a1e5c12f584586a9e40c');
    }
    expect(sessionReferencePath('session:549bec')).toBe('/api/session-reference/session%3A549bec');
  });
  it('leaves ordinary keys alone',()=>{
    for(const key of [undefined,'codex:native','mesh:["a","codex","session:x"]','session:','chatgpt:session:x'])expect(sessionReference(key)).toBeUndefined();
  });
  it('asks again only while a machine has not answered, and then stops',()=>{
    expect(referenceRetryMs('session_reference_unread',0)).toBe(1000);
    expect(referenceRetryMs('session_reference_unread',3)).toBeUndefined();
    expect(referenceRetryMs('session_reference_unknown',0)).toBeUndefined();
  });
  it('tells the owner what happened in words',()=>{
    expect(sessionDetailsErrorText('session_reference_unknown')?.reason).toBe('Этой сессии в пастухе уже нет');
    expect(sessionDetailsErrorText('session_reference_unread')?.reason).toBe('Пастух ещё ищет эту сессию');
  });
});
