import assert from 'node:assert/strict';
import test from 'node:test';
import {DatabaseSync} from 'node:sqlite';
import {createScopedGroupRelay} from '../packages/connectors/src/whatsapp-scoped-group-relay.js';
import * as formatter from '../packages/connectors/src/whatsapp-formatting.js';

const HOUR = 3600000, T0 = Date.parse('2026-12-01T00:00:00Z');
const final = (id, parent, text = 'agent: answer') => ({id, role: 'assistant', source: 'codex-app-server', state: 'completed', phase: 'final_answer', parentMessageId: parent, text});

// Every posted input gets its own message id, like the real thread API.
function fixture(t, ids = ['wa-1', 'wa-2', 'wa-3'], opts = {}) {
  const inboxDb = opts.inboxDb || new DatabaseSync(':memory:'), relayDb = opts.relayDb || new DatabaseSync(':memory:');
  if (!opts.inboxDb) {
    inboxDb.exec('CREATE TABLE group_input(id TEXT,chat_id TEXT,body TEXT,created_at TEXT,media_path TEXT,media_filename TEXT,media_mimetype TEXT,media_size INTEGER); CREATE TABLE group_send(state TEXT);');
    ids.forEach((id, i) => inboxDb.prepare('INSERT INTO group_input(id,chat_id,body,created_at) VALUES(?,?,?,?)').run(id, 'group-1', `m${i}`, new Date(T0 + i * 1000).toISOString()));
  }
  const clock = opts.clock || {ms: T0 + 10000};
  const state = {messages: [], sent: [], logs: [], posts: 0};
  const config = {ownerUserId: 'admin', replyPrefix: 'agent:', groups: [{chatId: 'group-1', threadId: 'thread-1', name: 'First'}]};
  const api = async (url, options) => {
    if (url.endsWith('/input')) return {message: {id: `in-${++state.posts}-${options.body.idempotencyKey}`}};
    if (url.includes('/messages')) return {messages: state.messages};
    return {thread: {ownerUserId: 'admin', codexModel: 'm', binding: {chatId: 'group-1', enabled: true}}};
  };
  const relay = createScopedGroupRelay({config, inboxDb, relayDb, api, formatter, env: {}, now: () => clock.ms,
    log: e => state.logs.push(e), send: async p => { if (state.failNext) { state.failNext = false; throw new Error('transport_disconnected'); } state.sent.push(p); return {ok: true, ids: [`s${state.sent.length}`]}; }});
  t.after(() => { try { inboxDb.close(); relayDb.close(); } catch { /* already closed */ } });
  return {relay, state, inboxDb, relayDb, clock};
}
const open = relayDb => relayDb.prepare('SELECT id FROM routed WHERE completed=0 ORDER BY id').all().map(r => r.id);
const msgIds = relayDb => Object.fromEntries(relayDb.prepare('SELECT id,message_id FROM routed').all().map(r => [r.id, r.message_id]));
const errorLines = state => state.logs.filter(e => e.event === 'group_relay_error').length;

test('a burst answered once under the newest input closes the older open routes', async t => {
  const {relay, state, relayDb} = fixture(t);
  await relay.tick();
  assert.deepEqual(open(relayDb), ['wa-1', 'wa-2', 'wa-3']);
  state.messages = [final('f3', msgIds(relayDb)['wa-3'])];
  const result = await relay.tick();
  assert.deepEqual(open(relayDb), []);
  assert.equal(result.completed, 3);
  assert.equal(state.sent.length, 1);
  assert.deepEqual(relayDb.prepare('SELECT id,reason FROM route_closed ORDER BY id').all().map(r => [r.id, r.reason]), [['wa-1', 'superseded'], ['wa-2', 'superseded']]);
  assert.equal(errorLines(state), 0);
});

test('a silent NO_REPLY final does not supersede older routes', async t => {
  const {relay, state, relayDb} = fixture(t);
  await relay.tick();
  state.messages = [final('f3', msgIds(relayDb)['wa-3'], 'NO_REPLY')];
  await relay.tick();
  assert.deepEqual(open(relayDb), ['wa-1', 'wa-2']);
  assert.equal(state.sent.length, 0);
});

test('an input routed later but with an older WhatsApp time (offline phone) is not superseded', async t => {
  const {relay, state, relayDb, inboxDb} = fixture(t, ['wa-1', 'wa-2']);
  await relay.tick();
  inboxDb.prepare('INSERT INTO group_input(id,chat_id,body,created_at) VALUES(?,?,?,?)').run('wa-late', 'group-1', 'queued', new Date(T0 - 5000).toISOString());
  await relay.tick();
  const m = msgIds(relayDb);
  state.messages = [final('f2', m['wa-2'])];
  await relay.tick();
  assert.deepEqual(open(relayDb), ['wa-late']);
  state.messages = [final('f2', m['wa-2']), final('fl', m['wa-late'])];
  await relay.tick();
  assert.equal(state.sent.length, 2);
  assert.deepEqual(open(relayDb), []);
});

test('a superseded route still delivers its own final when it arrives later', async t => {
  const {relay, state, relayDb, clock} = fixture(t);
  await relay.tick();
  const m = msgIds(relayDb);
  state.messages = [final('f3', m['wa-3'])];
  await relay.tick();
  assert.deepEqual(open(relayDb), []);
  clock.ms += 60 * 60 * 1000;
  state.messages = [final('f3', m['wa-3']), {...final('f1', m['wa-1']), text: 'agent: first answer', createdAt: new Date(clock.ms).toISOString()}];
  await relay.tick();
  assert.deepEqual(state.sent.map(p => p.text), ['agent: answer', 'agent: first answer']);
  await relay.tick();
  assert.equal(state.sent.length, 2, 'no replay');
});

test('a route with unsent reply chunks is not superseded', async t => {
  const {relay, state, relayDb} = fixture(t);
  await relay.tick();
  const m = msgIds(relayDb);
  state.messages = [final('f1', m['wa-1']), final('f3', m['wa-3'])];
  state.failNext = true;
  await relay.tick();
  assert.equal(state.sent.length, 1);
  assert.ok(open(relayDb).includes('wa-1'), 'the failed route stays open and is retried');
  await relay.tick();
  assert.equal(state.sent.length, 2);
  assert.deepEqual(open(relayDb), []);
});

test('a final under an unrelated parent closes nothing', async t => {
  const {relay, state, relayDb} = fixture(t);
  await relay.tick();
  state.messages = [final('other', 'some-deep-parent')];
  await relay.tick();
  assert.deepEqual(open(relayDb), ['wa-1', 'wa-2', 'wa-3']);
  assert.equal(state.sent.length, 0);
});

test('a final for an older input does not close the newer routes', async t => {
  const {relay, state, relayDb} = fixture(t);
  await relay.tick();
  state.messages = [final('f1', msgIds(relayDb)['wa-1'])];
  await relay.tick();
  assert.deepEqual(open(relayDb), ['wa-2', 'wa-3']);
});

test('an in-window route without a later final stays open; past the window it is closed quietly', async t => {
  const {relay, state, relayDb, clock} = fixture(t, ['wa-1']);
  await relay.tick();
  clock.ms += 5 * HOUR;
  await relay.tick();
  assert.deepEqual(open(relayDb), ['wa-1']);
  clock.ms += 2 * HOUR;
  const result = await relay.tick();
  assert.deepEqual(open(relayDb), []);
  assert.equal(relayDb.prepare('SELECT reason FROM route_closed WHERE id=?').get('wa-1').reason, 'expired');
  assert.equal(result.errors.length, 0);
  assert.equal(errorLines(state), 0);
});

test('closed routes persist across a relay restart and are not reopened', async t => {
  const first = fixture(t);
  await first.relay.tick();
  first.state.messages = [final('f3', msgIds(first.relayDb)['wa-3'])];
  await first.relay.tick();
  first.relay.close();
  const second = fixture(t, [], {inboxDb: first.inboxDb, relayDb: first.relayDb, clock: first.clock});
  const result = await second.relay.tick();
  assert.deepEqual(open(first.relayDb), []);
  assert.equal(result.completed, 3);
  assert.equal(second.state.posts, 0);
  assert.equal(second.state.sent.length, 0);
});

test('a question on an older route does not make a later-routed route look older', async t => {
  const {relay, state, relayDb, inboxDb, clock} = fixture(t, ['wa-1']);
  await relay.tick();
  clock.ms += 60000;
  inboxDb.prepare('INSERT INTO group_input(id,chat_id,body,created_at) VALUES(?,?,?,?)').run('wa-2', 'group-1', 'next', new Date(clock.ms).toISOString());
  await relay.tick();
  const m = msgIds(relayDb);
  clock.ms += 60000;
  state.messages = [{...final('q1', m['wa-1']), phase: 'need_input', text: 'agent: which one?', createdAt: new Date(clock.ms).toISOString()}];
  await relay.tick();
  assert.equal(state.sent.length, 1);
  clock.ms += 1000;
  state.messages = [final('f1', m['wa-1'])];
  await relay.tick();
  assert.deepEqual(open(relayDb), ['wa-2']);
});

test('older is the immutable routing time, not the row order', async t => {
  const {relay, state, relayDb} = fixture(t);
  await relay.tick();
  relayDb.prepare("UPDATE route_order SET routed_ms=routed_ms+1000 WHERE id='wa-1'").run();
  state.messages = [final('f3', msgIds(relayDb)['wa-3'])];
  await relay.tick();
  assert.deepEqual(open(relayDb), ['wa-1']);
});

test('legacy routes without a routing record order by row order', async t => {
  const {relay, state, relayDb} = fixture(t);
  await relay.tick();
  relayDb.exec('DELETE FROM route_order');
  state.messages = [final('f2', msgIds(relayDb)['wa-2'])];
  await relay.tick();
  assert.deepEqual(open(relayDb), ['wa-3']);
});
