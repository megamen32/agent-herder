import test from 'node:test';
import assert from 'node:assert/strict';
import {PICKER_MODELS, initialPickerState, reducePickerState, pickerLabel, pickerSlug, pickerView, modelPickerHtml} from './fixture_model_picker.mjs';

test('the initial state is the second model at its second level, menu closed', () => {
  assert.deepEqual(initialPickerState(), {models: PICKER_MODELS, model: 1, level: 1, open: false});
  assert.equal(pickerLabel(initialPickerState()), 'GPT-6.3 Astra Thinking');
  assert.equal(pickerSlug(initialPickerState()), 'gpt-6-3-astra-thinking');
});

test('toggle and close change only the open flag', () => {
  const start = initialPickerState();
  const open = reducePickerState(start, {type: 'toggle'});
  assert.equal(open.open, true);
  assert.equal(reducePickerState(open, {type: 'toggle'}).open, false);
  assert.equal(reducePickerState(open, {type: 'close'}).open, false);
  assert.equal(reducePickerState(start, {type: 'close'}).open, false);
});

test('a radio picks its model and keeps the level inside the model range', () => {
  const start = initialPickerState();
  const sol = reducePickerState({...start, level: 2}, {type: 'radio', index: 0});
  assert.deepEqual([sol.model, sol.level], [0, 2]);
  const astra = reducePickerState(sol, {type: 'radio', index: 1});
  assert.deepEqual([astra.model, astra.level], [1, 1]);
  assert.deepEqual(reducePickerState(start, {type: 'radio', index: 7}), start);
  assert.deepEqual(reducePickerState(start, {type: 'radio', index: -1}), start);
  assert.deepEqual(reducePickerState(start, {type: 'radio', index: '0'}), start);
});

test('arrow keys move the level and stop at both ends', () => {
  const start = initialPickerState();
  assert.equal(reducePickerState(start, {type: 'key', key: 'ArrowLeft'}).level, 0);
  assert.equal(reducePickerState({...start, level: 0}, {type: 'key', key: 'ArrowLeft'}).level, 0);
  assert.equal(reducePickerState(start, {type: 'key', key: 'ArrowRight'}).level, 1);
  assert.equal(reducePickerState({...start, model: 0, level: 2}, {type: 'key', key: 'ArrowRight'}).level, 2);
  assert.equal(reducePickerState(start, {type: 'key', key: 'a'}), start);
});

test('unknown events leave the state unchanged', () => {
  const start = initialPickerState();
  assert.equal(reducePickerState(start, {type: 'nope'}), start);
});

test('labels and slugs follow the selected model and level', () => {
  const state = {models: PICKER_MODELS, model: 0, level: 0, open: false};
  assert.equal(pickerLabel(state), 'GPT-6.2 Sol Instant');
  assert.equal(pickerSlug(state), 'gpt-6-2-sol-instant');
});

test('a closed picker view has no menu markup', () => {
  const view = pickerView(initialPickerState());
  assert.equal(view.open, false);
  assert.equal(view.menu, '');
  assert.equal(view.text, 'GPT-6.3 Astra Thinking');
});

test('an open picker view shows heading, checked radio, slider and its description', () => {
  const view = pickerView({models: PICKER_MODELS, model: 0, level: 2, open: true});
  assert.equal(view.open, true);
  assert.match(view.menu, /^<div role="menu"><div data-model-picker-view><div>GPT-6\.2 Sol<\/div><div>Pro<\/div><\/div>/);
  assert.ok(view.menu.includes('<div role="menuitemradio" tabindex="0" aria-checked="true" data-action="radio" data-index="0">GPT-6.2 Sol</div>'));
  assert.ok(view.menu.includes('<div role="menuitemradio" tabindex="0" aria-checked="false" data-action="radio" data-index="1">GPT-6.3 Astra</div>'));
  assert.ok(view.menu.includes('data-reasoning-slider="true" aria-describedby="model-picker-level model-picker-hint">'));
  assert.ok(view.menu.includes('aria-valuenow="2"></div>'), 'the knob itself has no description');
  assert.ok(view.menu.includes('<div id="model-picker-level">Pro, 3 из 3.</div>'));
});

test('the page markup starts closed with the button herder reads and a script that binds the picker', () => {
  const html = modelPickerHtml(initialPickerState());
  assert.match(html, /^<div id="model-picker"><button type="button" data-action="toggle" data-selected-reasoning-effort="" data-model-slug="gpt-6-3-astra-thinking">GPT-6\.3 Astra Thinking<\/button><div data-menu-host><\/div><\/div>/);
  assert.match(html, /<script>\(function bindModelPicker\(initial, reduce, view\) \{/);
  assert.ok(html.includes('"models":[{"label":"GPT-6.2 Sol"'));
  assert.ok(!html.split('<script>')[0].includes('role="menu"'), 'the menu is absent while closed');
});
