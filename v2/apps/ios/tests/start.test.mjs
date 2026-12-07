import assert from 'node:assert/strict';
import test from 'node:test';
import {canonicalOrigin, connect, MESSAGES} from '../www/start.mjs';

test('only an https origin without path, user, query or fragment is accepted', () => {
  for (const [typed, origin] of [
    ['https://orkestr.example.com', 'https://orkestr.example.com'],
    ['  HTTPS://Orkestr.Example.com/  ', 'https://orkestr.example.com'],
    ['https://orkestr.example.com:443', 'https://orkestr.example.com'],
    ['https://orkestr.example.com:8443', 'https://orkestr.example.com:8443'],
    ['https://home', 'https://home'],
  ]) assert.equal(canonicalOrigin(typed), origin, typed);
  for (const typed of [
    '', 'orkestr.example.com', 'http://orkestr.example.com', 'http://127.0.0.1:19822',
    'https://orkestr.example.com/app', 'https://user@orkestr.example.com', 'https://orkestr.example.com?x=1',
    'https://orkestr.example.com#x', 'https://orkestr.example.com:0', 'https://orkestr.example.com:70000',
    'https://0.0.0.0', 'https://-bad.example.com', 'https://exa mple.com', 'https://örkestr.example.com',
    'javascript:alert(1)', 'capacitor://localhost', null, 42,
  ]) assert.equal(canonicalOrigin(typed), null, String(typed));
});

test('an address is saved only after it answers as an Orkestr server', async () => {
  const calls = [];
  const env = (answer) => ({
    check: async (origin) => { calls.push(['check', origin]); if (answer === 'throw') throw new Error('x'); return answer; },
    save: async (origin) => { calls.push(['save', origin]); },
  });
  assert.equal(await connect(env('ok'), 'https://Orkestr.example.com/'), 'saved');
  assert.deepEqual(calls.splice(0), [['check', 'https://orkestr.example.com'], ['save', 'https://orkestr.example.com']]);
  for (const [answer, expected] of [['not_orkestr', 'not_orkestr'], ['unreachable', 'unreachable'], ['weird', 'unreachable'], ['throw', 'unreachable']]) {
    assert.equal(await connect(env(answer), 'https://orkestr.example.com'), expected, answer);
    assert.ok(!calls.splice(0).some(([kind]) => kind === 'save'), `${answer}: nothing saved`);
  }
  assert.equal(await connect(env('ok'), 'http://orkestr.example.com'), 'invalid');
  assert.deepEqual(calls.splice(0), [], 'an invalid address is never contacted');
  const failing = {check: async () => 'ok', save: async () => { throw new Error('x'); }};
  assert.equal(await connect(failing, 'https://orkestr.example.com'), 'error');
  for (const state of ['invalid', 'unreachable', 'not_orkestr', 'saved', 'error']) assert.ok(MESSAGES[state], state);
});
