import assert from 'node:assert/strict';
import {mkdtempSync, rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {Readable} from 'node:stream';
import {DatabaseSync} from 'node:sqlite';
import test from 'node:test';
import {createScopedNativeWorkerPolicy} from '../packages/connectors/src/whatsapp-scoped-native-worker.js';
import {createDynamicGroupRegistry} from '../packages/connectors/src/whatsapp-scoped-dynamic-groups.js';
import {createScopedGroupCreator} from '../packages/connectors/src/whatsapp-scoped-group-create.js';
import {createOrkestrWaService} from '../scripts/orkestr-wa-service.mjs';

const STATIC = '120000000001@g.us';
const CREATED = '120000000002@g.us';
const UNSETTLED = '120000000003@g.us';
const DYNAMIC = '120000000004@g.us';
const OWNER = '15550000000@c.us';
const seenPath = (chat, account = 'sender') => `/accounts/${account}/chats/${encodeURIComponent(chat)}/seen`;
const url = value => new URL(value, 'http://worker.test');
const event = (chat, name) => `false_${chat}_${name}_15550000001@lid`;

function fixture(t) {
  const dir = mkdtempSync(path.join(tmpdir(), 'scoped-group-seen-'));
  t.after(() => rmSync(dir, {recursive: true, force: true}));
  const journalPath = path.join(dir, 'journal.db');
  const config = {
    journalPath, workerAccountId: 'sender', ownChatId: OWNER,
    groups: [{chatId: STATIC, threadId: 'thread-1'}], routeControl: {threadId: 'thread-1'},
    activatedAt: '2026-12-01', dynamicGroups: {enabled: true, since: '2026-12-01'},
    groupCreate: {enabled: true, authorizedAt: '2026-12-01', ownerParticipantIds: ['15550000001@c.us']},
  };
  let at = Date.parse('2026-12-09');
  const registry = createDynamicGroupRegistry(journalPath, {now: () => at});
  registry.register({chatId: DYNAMIC, threadId: 'runtime-thread'});
  t.after(() => registry.close());
  createScopedGroupCreator({config}).close();
  const db = new DatabaseSync(journalPath);
  const add = db.prepare('INSERT INTO group_create (id,hash,name,state,group_id,started_at) VALUES (?,?,?,?,?,?)');
  add.run('one', 'hash', 'Test', 'created', CREATED, 'now');
  add.run('two', 'hash', 'Test', 'unsettled', UNSETTLED, 'now');
  t.after(() => db.close());
  const open = () => createScopedNativeWorkerPolicy(config, {
    now: () => at,
    createTransport: ({now}) => {
      const reader = new DatabaseSync(journalPath, {readOnly: true});
      return {
        hasGroup(chat) {
          return !!reader.prepare('SELECT 1 FROM group_registered WHERE chat_id=? AND removed_at IS NULL').get(chat);
        },
        close: () => reader.close(),
      };
    },
  });
  const policy = open();
  t.after(() => policy.close());
  return {policy, open, db, registry, advance: ms => { at += ms; }};
}

function browser(t) {
  const chats = new Map(), calls = [];
  let beforeEvaluation = () => {};
  let rowsFor = id => chats.get(id).msgs.getModelsArray().map(model => ({id: model.id._serialized}));
  const pending = {async queryPendingReadReceiptMsgRows(id) { return rowsFor(id); }};
  const originalQuery = pending.queryPendingReadReceiptMsgRows;
  const actions = {
    async sendSeen({chat, afterAvailable}) {
      assert.equal(afterAvailable, false);
      await pending.queryPendingReadReceiptMsgRows(chat.id._serialized);
      calls.push(['guarded', chat.id._serialized]);
      chat.unreadCount = 0;
    },
  };
  const require = module => ({
    WAWebWidFactory: {createWid: id => id},
    WAWebCollections: {Chat: {get: id => chats.get(id)}},
    WAWebUpdateUnreadChatAction: actions,
    WAWebBackendRuntime: {isWebDiBackendEnabled: () => false},
    WAWebBackendErrors: {ServerStatusCodeError: class extends Error {}},
    WAWebDBPendingReadReceiptQueries: pending,
    WAWebSendReadReceiptJob: {markChatRead() {}},
  })[module];
  const oldWindow = globalThis.window;
  globalThis.window = {require};
  t.after(() => { globalThis.window = oldWindow; });
  const client = {
    info: {wid: {_serialized: OWNER}}, pupPage: {async evaluate(fn, ...args) {
      await beforeEvaluation(...args);
      return fn(...args);
    }},
    async sendSeen(id) {
      calls.push(['operator', id]);
      chats.get(id).unreadCount = 0;
      return true;
    },
    sendMessage() { assert.fail('seen must never send a message'); },
  };
  function add(chatId, ...ids) {
    const models = ids.map(_serialized => ({id: {_serialized, fromMe: false}}));
    const chat = {
      id: {_serialized: chatId, isGroup: () => true}, unreadCount: ids.length, pendingSeenCount: 0,
      lastReceivedKey: models.at(-1)?.id, getLastMsgKeyForAction() { return this.lastReceivedKey; },
      msgs: {getModelsArray: () => models},
    };
    chats.set(chatId, chat);
    return chat;
  }
  return {client, actions, calls, add, pending, originalQuery,
    before: fn => { beforeEvaluation = fn; }, rows: fn => { rowsFor = fn; }};
}

const mark = (p, client, chat, ids) =>
  p.seenGroup('sender', client, url(seenPath(chat)), {}, ids?.join(','), ids ? undefined : 'root-cli');
const statuses = db => db.prepare('SELECT status FROM group_seen ORDER BY id').all().map(row => row.status);

test('sender scope includes static, actively registered and settled groups only', t => {
  const {policy, registry, db} = fixture(t);
  const manual = (path, body) => policy.checkRequest('POST', url(path), body, undefined, 'root-cli');
  for (const chat of [STATIC, CREATED, DYNAMIC]) {
    assert.equal(manual(seenPath(chat), {}).chatId, chat);
  }
  registry.remove(DYNAMIC, 'removed');
  for (const invalid of [seenPath(DYNAMIC), seenPath(UNSETTLED), seenPath('15550000000@c.us'),
    seenPath(STATIC, 'responder'), `${seenPath(STATIC)}?`, `${seenPath(STATIC)}?mark_seen=true`,
    '/accounts/sender/chats/%ZZ/seen']) {
    assert.throws(() => manual(invalid, {}), /denied/);
  }
  for (const body of [null, [], false, {markSeen: true}, {chatId: STATIC}]) {
    assert.throws(() => manual(seenPath(STATIC), body), /denied/);
  }
  for (const header of ['', 'a,b', event(DYNAMIC, 'other'), `${event(STATIC, 'a')},${event(STATIC, 'a')}`]) {
    assert.throws(() => policy.checkRequest('POST', url(seenPath(STATIC)), {}, header), /denied/);
  }
  assert.throws(() => policy.checkRequest('GET', url(seenPath(STATIC))), /denied/);
  assert.throws(() => policy.checkRequest('GET', url(`/accounts/sender/chats/${encodeURIComponent(STATIC)}/history?mark_seen=true`)), /denied/);
  policy.checkRequest('GET', url(`/accounts/sender/chats/${encodeURIComponent(STATIC)}/history?mark_seen=false`));
  assert.ok(statuses(db).every(status => status === 'denied'));
});

test('a stalled probe or operator call releases the route slot at the deadline', async t => {
  t.mock.timers.enable({apis: ['Date', 'setTimeout'], now: Date.parse('2026-12-09')});
  const {policy, db} = fixture(t);
  const fake = browser(t);
  fake.add(STATIC, event(STATIC, 'one'));
  fake.add(CREATED);
  fake.before(chat => chat === STATIC && new Promise(() => {}));
  const probing = mark(policy, fake.client, STATIC);
  assert.equal((await mark(policy, fake.client, CREATED)).status, 'rate_limited');
  t.mock.timers.tick(4000);
  assert.equal((await probing).status, 'unavailable');
  assert.equal((await mark(policy, fake.client, CREATED)).status, 'unread:0');

  fake.before(() => {});
  let dispatch;
  const started = new Promise(resolve => { dispatch = resolve; });
  fake.client.sendSeen = () => { dispatch(); return new Promise(() => {}); };
  const writing = mark(policy, fake.client, STATIC);
  await started;
  t.mock.timers.tick(4000);
  assert.equal((await writing).status, 'uncertain');
  assert.equal((await mark(policy, fake.client, CREATED)).status, 'unread:0');
  assert.deepEqual(statuses(db), ['rate_limited', 'unavailable', 'unread:0', 'dispatching', 'uncertain', 'unread:0']);
});

test('a late guarded dispatch keeps its boundary while another chat proceeds', async t => {
  t.mock.timers.enable({apis: ['Date', 'setTimeout'], now: Date.parse('2026-12-09')});
  const {policy, advance} = fixture(t);
  const fake = browser(t);
  const first = event(STATIC, 'one'), other = event(CREATED, 'two');
  fake.add(STATIC, first);
  fake.add(CREATED, other);
  let release, enter, settle;
  const stalled = new Promise(resolve => { release = resolve; });
  const entered = new Promise(resolve => { enter = resolve; });
  const settled = new Promise(resolve => { settle = resolve; });
  fake.rows(async chat => {
    if (chat !== STATIC) return [{id: other}];
    enter();
    await stalled;
    return [{id: first}];
  });
  const originalEvaluate = fake.client.pupPage.evaluate;
  fake.client.pupPage.evaluate = async (fn, ...args) => {
    const result = await originalEvaluate(fn, ...args);
    if (args[0] === STATIC && args[2]) settle(result);
    return result;
  };
  const writing = mark(policy, fake.client, STATIC, [first]);
  await entered;
  t.mock.timers.tick(4000);
  assert.equal((await writing).status, 'uncertain');
  advance(4000);
  assert.equal((await mark(policy, fake.client, CREATED, [other])).status, 'seen');
  assert.notEqual(fake.pending.queryPendingReadReceiptMsgRows, fake.originalQuery);
  release();
  assert.equal(await settled, 'unconsumed');
  assert.equal(fake.pending.queryPendingReadReceiptMsgRows, fake.originalQuery);
  assert.deepEqual(fake.calls, [['guarded', CREATED]]);
});

test('opening a seen journal prunes by age and count', async t => {
  const {policy, open, advance, db} = fixture(t);
  const fake = browser(t);
  fake.add(STATIC);
  await mark(policy, fake.client, STATIC);
  advance(31 * 86400_000);
  db.exec(`WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<5002)
    INSERT INTO group_seen (chat_id,account_id,status,at_ms)
    SELECT NULL,'sender','fixture',${Date.parse('2027-01-09')} FROM seq`);
  const reopened = open();
  t.after(() => reopened.close());
  await mark(reopened, fake.client, STATIC);
  const retained = db.prepare('SELECT count(*) AS count,min(id) AS oldest FROM group_seen').get();
  assert.equal(retained.count, 5001); // The first new request adds its own row after pruning.
  assert.equal(retained.oldest, 4);
  advance(31 * 86400_000);
  const later = open();
  t.after(() => later.close());
  await mark(later, fake.client, STATIC);
  assert.deepEqual(statuses(db), ['unread:0']);
});

test('a live seen journal prunes at the write threshold and on low traffic after an hour', async t => {
  const {policy, advance, db} = fixture(t);
  const fake = browser(t);
  fake.add(STATIC);
  await mark(policy, fake.client, STATIC);
  const count = () => db.prepare('SELECT count(*) AS count FROM group_seen').get().count;
  const insert = db.prepare('INSERT INTO group_seen (chat_id,account_id,status,at_ms) VALUES (?,?,?,?)');
  for (let i = 0; i < 5000; i++) insert.run(STATIC, 'sender', 'fixture', Date.parse('2026-12-09'));
  for (let i = 0; i < 126; i++) await mark(policy, fake.client, STATIC);
  assert.equal(count(), 5127);
  await mark(policy, fake.client, STATIC);
  assert.equal(count(), 5000);
  insert.run(STATIC, 'sender', 'expired', Date.parse('2026-11-08'));
  advance(3600_000);
  await mark(policy, fake.client, STATIC);
  assert.equal(count(), 5000);
  assert.equal(db.prepare("SELECT count(*) AS count FROM group_seen WHERE status='expired'").get().count, 0);
});

test('unconsumed is recorded only on a per-chat status transition, including across reopen', async t => {
  const {policy, open, db} = fixture(t);
  const fake = browser(t);
  const partial = [event(STATIC, 'one')];
  fake.add(STATIC, ...partial, event(STATIC, 'two'));
  fake.add(CREATED, event(CREATED, 'unconsumed'));
  assert.equal((await mark(policy, fake.client, STATIC, partial)).status, 'unconsumed');
  assert.equal((await mark(policy, fake.client, CREATED, [event(CREATED, 'other')])).status, 'unconsumed');
  const reopened = open();
  t.after(() => reopened.close());
  assert.equal((await mark(reopened, fake.client, STATIC, partial)).status, 'unconsumed');
  assert.deepEqual(statuses(db), ['unconsumed', 'unconsumed']);
  fake.add(STATIC);
  assert.equal((await mark(reopened, fake.client, STATIC, partial)).status, 'unread:0');
  fake.add(STATIC, ...partial, event(STATIC, 'two'));
  assert.equal((await mark(reopened, fake.client, STATIC, partial)).status, 'unconsumed');
  assert.equal((await mark(reopened, fake.client, STATIC, partial)).status, 'unconsumed');
  assert.deepEqual(statuses(db), ['unconsumed', 'unconsumed', 'unread:0', 'unconsumed']);
  assert.deepEqual(fake.calls, []);
});

test('verified sender and exact cached group required; zero unread never dispatches', async t => {
  const {policy, db} = fixture(t);
  const fake = browser(t);
  const chat = fake.add(STATIC);
  fake.client.info.wid._serialized = '15550000009@c.us';
  await assert.rejects(mark(policy, fake.client, STATIC), /denied/);
  fake.client.info.wid._serialized = OWNER;
  assert.equal((await mark(policy, fake.client, STATIC)).status, 'unread:0');
  assert.equal((await mark(policy, fake.client, STATIC)).status, 'unread:0');
  chat.id.isGroup = () => false;
  assert.equal((await mark(policy, fake.client, STATIC)).status, 'unavailable');
  assert.deepEqual(fake.calls, []);
  assert.deepEqual(statuses(db), ['denied', 'unread:0', 'unread:0', 'unavailable']);
});

test('proof must cover the whole unread tail and a new arrival during the probe', async t => {
  const {policy, advance} = fixture(t);
  const fake = browser(t);
  const one = event(STATIC, 'one'), two = event(STATIC, 'two');
  fake.add(STATIC, one, two);
  fake.add(CREATED, event(CREATED, 'unrelated'));
  assert.equal((await mark(policy, fake.client, STATIC, [one])).status, 'unconsumed');
  assert.equal((await mark(policy, fake.client, STATIC, [two])).status, 'unconsumed');
  fake.add(STATIC, one);
  fake.before((_chat, _ids, dispatch) => { if (dispatch) fake.add(STATIC, one, two); });
  assert.equal((await mark(policy, fake.client, STATIC, [one])).status, 'unconsumed');
  assert.deepEqual(fake.calls, []);
  fake.before(() => {});
  advance(5000);
  assert.equal((await mark(policy, fake.client, STATIC, [one, two])).status, 'seen');
  assert.equal((await mark(policy, fake.client, STATIC, [one, two])).status, 'unread:0');
  assert.deepEqual(fake.calls, [['guarded', STATIC]]);
});

test('a late IndexedDB arrival or lost boundary cannot fall back to all pending rows', async t => {
  const {policy, advance} = fixture(t);
  const fake = browser(t);
  const one = event(STATIC, 'one'), two = event(STATIC, 'two');
  fake.add(STATIC, one);
  fake.rows(() => [one, two].map(id => ({id})));
  assert.equal((await mark(policy, fake.client, STATIC, [one])).status, 'unconsumed');
  assert.equal(fake.pending.queryPendingReadReceiptMsgRows, fake.originalQuery);
  advance(5000);
  fake.rows(() => [{id: two}]);
  assert.equal((await mark(policy, fake.client, STATIC, [one])).status, 'unconsumed');
  assert.equal(fake.pending.queryPendingReadReceiptMsgRows, fake.originalQuery);
  assert.deepEqual(fake.calls, []);
});

test('journal limits a repeated chat and other chats; a failed action remains uncertain', async t => {
  const {policy, open, advance, db} = fixture(t);
  const fake = browser(t);
  fake.add(STATIC, event(STATIC, 'first'));
  fake.add(CREATED, event(CREATED, 'second'));
  assert.equal((await mark(policy, fake.client, STATIC)).status, 'seen');
  const restarted = open();
  t.after(() => restarted.close());
  assert.equal((await mark(restarted, fake.client, CREATED)).status, 'rate_limited');
  advance(300);
  assert.equal((await mark(restarted, fake.client, CREATED)).status, 'seen');
  fake.add(STATIC, event(STATIC, 'new'));
  assert.equal((await mark(restarted, fake.client, STATIC)).status, 'rate_limited');
  advance(4700);
  fake.client.sendSeen = async () => { throw new Error('private provider details'); };
  assert.equal((await mark(restarted, fake.client, STATIC)).status, 'uncertain');
  assert.deepEqual(statuses(db), ['dispatching', 'seen', 'rate_limited', 'dispatching',
    'seen', 'rate_limited', 'dispatching', 'uncertain']);
});

function httpRequest(server, opts = {}) {
  const {method = 'POST', target = seenPath(STATIC), body = '{}', headers = {}, tcp = false} = opts;
  return new Promise(resolve => {
    const request = Object.assign(Readable.from(body ? [Buffer.from(body)] : []), {
      method, url: target, socket: {localAddress: tcp ? '127.0.0.1' : undefined},
      headers: {authorization: 'Bearer fixture-only', ...headers},
    });
    let status;
    server.emit('request', request, {
      writeHead(value) { status = value; },
      end(value) { resolve([status, JSON.parse(value)]); },
    });
  });
}

test('HTTP handler requires private Unix transport, bearer, scoped route and an empty body', async t => {
  const {policy} = fixture(t);
  const env = {ORKESTR_WA_WORKER_SOCKET: '/unused/test.sock', ORKESTR_WA_WORKER_TOKEN: 'fixture-only'};
  const fake = browser(t);
  const id = event(STATIC, 'one');
  fake.add(STATIC, id);
  const bridge = {
    markLocalWhatsAppScopedGroupSeen: ({accountId, url, request, consumed, operator}) =>
      policy.seenGroup(accountId, fake.client, url, request, consumed, operator),
  };
  const server = createOrkestrWaService({env, bridge, scoped: policy});
  for (const [options, expected] of [
    [{tcp: true}, 403], [{headers: {authorization: ''}}, 401], [{method: 'GET'}, 403],
    [{target: seenPath(CREATED, 'responder')}, 403], [{body: '{"force":true}'}, 403],
    [{body: '{'}, 400], [{body: ' '.repeat(1025)}, 413], [{}, 403],
    [{headers: {'x-orkestr-operator': 'root-cli, root-cli'}}, 403],
    [{headers: {'x-orkestr-operator': 'root-cli', 'x-orkestr-consumed-wa': id}}, 403],
  ]) {
    assert.equal((await httpRequest(server, options))[0], expected);
  }
  const unscoped = createOrkestrWaService({env, bridge, scoped: null});
  assert.equal((await httpRequest(unscoped))[0], 403);
  const noAuth = createOrkestrWaService({env: {...env, ORKESTR_WA_SERVICE_AUTH_DISABLED: '1'}, bridge, scoped: policy});
  assert.equal((await httpRequest(noAuth))[0], 403);
  const [status, payload] = await httpRequest(server, {body: '', headers: {'x-orkestr-consumed-wa': id}});
  assert.equal(status, 200);
  assert.deepEqual(payload, {ok: true, accountId: 'sender', chatId: STATIC, status: 'seen'});
  const [manualStatus, manual] = await httpRequest(server, {headers: {'x-orkestr-operator': 'root-cli'}});
  assert.equal(manualStatus, 200);
  assert.equal(manual.status, 'unread:0');
  assert.deepEqual(fake.calls, [['guarded', STATIC]]);
});
