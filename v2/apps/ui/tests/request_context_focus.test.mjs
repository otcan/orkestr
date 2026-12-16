import test from 'node:test';
import assert from 'node:assert/strict';
import {focusRequestContext} from '../src/request_context_focus.mjs';

function fixture() {
  const calls = [], frames = [];
  const target = {closest: () => null, focus: options => calls.push(['focus', options]),
    scrollIntoView: options => calls.push(['scroll', options])};
  const env = {document: {activeElement: {}, getElementById: () => target},
    requestAnimationFrame: callback => frames.push(callback)};
  return {env, calls, frames};
}

test('opening context focuses its visible section when no edit is active', () => {
  const {env, calls, frames} = fixture();
  focusRequestContext('synthetic-request', env);
  assert.deepEqual(calls, [], 'focus is deferred to the scheduled frame');
  frames.shift()();
  assert.deepEqual(calls, [['focus', {preventScroll: true}], ['scroll', {block: 'start'}]]);
});

for (const kind of ['input', 'textarea', 'select', 'contenteditable', 'composer-button']) {
  test(`typing or interacting with ${kind} after scheduling keeps focus`, () => {
    const {env, calls, frames} = fixture();
    focusRequestContext('synthetic-request', env);
    env.document.activeElement = {
      isContentEditable: kind === 'contenteditable',
      matches: selectors => selectors.split(', ').includes(kind),
      closest: selector => selector === '.message-composer' && kind === 'composer-button',
    };
    frames.shift()();
    assert.deepEqual(calls, [], 'late request context must not interrupt owner input');
  });
}

test('navigation away before the scheduled frame performs no focus or scroll', () => {
  const {env, calls, frames} = fixture();
  focusRequestContext('synthetic-request', env);
  env.document.getElementById = () => null;
  frames.shift()();
  assert.deepEqual(calls, []);
});

test('opening the request strip retains nearest scrolling', () => {
  const {env, calls, frames} = fixture();
  focusRequestContext('needs-you-here', env, 'nearest');
  frames.shift()();
  assert.deepEqual(calls, [['focus', {preventScroll: true}], ['scroll', {block: 'nearest'}]]);
});

test('returning to the composer supersedes an already scheduled strip jump', () => {
  const {env, calls, frames} = fixture();
  env.document.activeElement = {matches: () => false, closest: () => null};
  focusRequestContext('needs-you-here', env, 'nearest');
  env.document.activeElement = {matches: selector => selector.includes('textarea')};
  frames.shift()();
  assert.deepEqual(calls, [], 'a pending header jump must not steal a resumed draft');
});
