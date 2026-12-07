import assert from 'node:assert/strict';
import test from 'node:test';
import {RECOVERY, recover, savedOrigin} from '../www/recovery.mjs';

function plugin({origin = 'https://old.example.com', fail = false} = {}) {
  const calls = [];
  return {
    calls,
    get: async () => { calls.push('get'); if (fail) throw new Error('x'); return {origin}; },
    retry: async () => { calls.push('retry'); if (fail) throw new Error('x'); },
    clear: async () => { calls.push('clear'); if (fail) throw new Error('x'); },
  };
}

test('the error page names the saved server and recovers with native calls only', async () => {
  const server = plugin();
  assert.equal(RECOVERY.intro(await savedOrigin(server)), 'Orkestr could not open https://old.example.com.');
  assert.equal(await recover(server, 'retry'), 'done');
  assert.equal(await recover(server, 'change'), 'done');
  assert.deepEqual(server.calls, ['get', 'retry', 'clear']);
  assert.equal(await recover(server, 'navigate'), 'invalid');
});

test('without the native plugin or when it fails, the page says so', async () => {
  assert.equal(await savedOrigin(undefined), '');
  assert.equal(RECOVERY.intro(''), 'Orkestr could not open your server.');
  assert.equal(await recover(undefined, 'change'), 'unavailable');
  const broken = plugin({fail: true});
  assert.equal(await savedOrigin(broken), '');
  assert.equal(await recover(broken, 'retry'), 'failed');
});
