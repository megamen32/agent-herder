// Pure decisions only: no DOM, browser, timer, network or model.
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const source = await readFile(new URL('composer.js', import.meta.url), 'utf8');
const composer = runInNewContext('(() => {\n' + source + '\nreturn useChatGptComposer;\n})()', Object.create(null));

test('a fresh home editor can appear before its busy control settles', () => {
  for (const [home, editor, busy, wait] of [
    [true, true, true, true], [true, true, false, false],
    [false, true, true, false], [false, false, false, true],
  ]) assert.equal(composer.waitForComposer(home, {editor, busy}), wait);
});

test('baseline identifies the first blocker without exposing composer content', () => {
  for (const [facts, expected] of [
    [[false, false, false, false], 'editor_unavailable'],
    [[true, false, true, false], 'draft_present'],
    [[true, true, false, false], 'attachments_pending'],
    [[true, true, true, true], 'attempt_pending'],
    [[true, true, true, false], null],
  ]) assert.equal(composer.baselineBlocker(...facts), expected);
});

const ready = {sameAttempt: true, outsideSend: false, contextValid: true, ready: true, expired: false};
for (const [name, overrides, expected] of [
  ['ready', {}, 'ready'],
  ['waiting for picker', {ready: false}, 'wait'],
  ['picker deadline', {ready: false, expired: true}, 'refuse'],
  ['picker present at deadline', {expired: true}, 'ready'],
  ['changed context', {contextValid: false}, 'refuse'],
  ['another attempt', {sameAttempt: false}, 'refuse'],
  ['outside send while waiting', {outsideSend: true, ready: false}, 'unknown'],
  ['outside send at deadline', {outsideSend: true, ready: false, expired: true}, 'unknown'],
  ['outside send before ready', {outsideSend: true}, 'unknown'],
  ['outside send changed the context', {outsideSend: true, contextValid: false}, 'unknown'],
  ['another attempt owns outside send', {sameAttempt: false, outsideSend: true}, 'refuse'],
]) {
  test('attachment preflight: ' + name, () => {
    assert.equal(typeof composer.attachmentPreflightDecision, 'function');
    const facts = Object.freeze({...ready, ...overrides});
    assert.equal(composer.attachmentPreflightDecision(facts), expected);
  });
}

const releasable = {sameAttempt: true, outsideSend: false, definiteFailure: true,
  sameReservation: true, contextReady: true, captured: false, changed: false,
  hasFiles: false, hasPreview: false};
for (const [name, overrides, expected] of [
  ['definite refusal with untouched reservation', {}, 'release'],
  ['unknown upload outcome', {definiteFailure: false}, 'keep'],
  ['another attempt', {sameAttempt: false}, 'keep'],
  ['replaced input or marker', {sameReservation: false}, 'keep'],
  ['draft, route, editor, start or network changed', {contextReady: false}, 'keep'],
  ['captured files even after FileList was cleared', {captured: true}, 'keep'],
  ['changed selection', {changed: true}, 'keep'],
  ['uncertain capture observation', {captured: undefined}, 'keep'],
  ['files remain', {hasFiles: true}, 'keep'],
  ['preview remains', {hasPreview: true}, 'keep'],
  ['outside send', {outsideSend: true}, 'unknown'],
  ['outside send and changed context', {outsideSend: true, contextReady: false}, 'unknown'],
  ['outside send and unknown upload', {outsideSend: true, definiteFailure: false}, 'unknown'],
  ['another attempt owns outside send', {sameAttempt: false, outsideSend: true}, 'keep'],
]) {
  test('upload reservation: ' + name, () => {
    assert.equal(typeof composer.uploadReservationDecision, 'function');
    const facts = Object.freeze({...releasable, ...overrides});
    assert.equal(composer.uploadReservationDecision(facts), expected);
  });
}
