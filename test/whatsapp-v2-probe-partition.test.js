import assert from 'node:assert/strict';
import test from 'node:test';
import {DatabaseSync} from 'node:sqlite';
import {createScopedGroupRelay} from '../packages/connectors/src/whatsapp-scoped-group-relay.js';
import {createScopedTimerNotifications} from '../packages/connectors/src/whatsapp-scoped-timer-notifications.js';
import {createTimerNotificationProofStore} from '../packages/connectors/src/whatsapp-timer-notification-proof.js';
import {v2ProbeDrained} from '../packages/connectors/src/whatsapp-v2-probe-route.js';
import {createV2ProbePartition} from '../packages/connectors/src/whatsapp-v2-probe-partition.js';

const groups = Array.from({length: 71}, (_, i) => ({threadId: `thread-${i}`, chatId: `${120000000000 + i}@g.us`, name: `Synthetic ${i}`}));
const [probe, next] = groups;
const since = '2026-01-01T10:00:00.000Z';
const activeSince = '2026-01-01T10:00:01.000Z';
const resumeAfter = '2026-01-01T10:00:03.000Z';
const later = '2026-01-01T10:00:04.000Z';
const plan = {...probe, activeSince};

test('probe ownership requires the protected registration and one unique static group/thread pair', () => {
  assert.equal(createV2ProbePartition(groups, probe, undefined), null);
  for (const [actual, approved, intended] of [[groups, probe, {...plan, threadId: next.threadId}],
    [groups, undefined, plan], [[...groups, {...probe, chatId: '123@g.us'}], probe, plan],
    [groups, probe, {...plan, resumeAfter: since}]]) {
    assert.throws(() => createV2ProbePartition(actual, approved, intended), /v2_probe_partition_invalid/);
  }
  for (const group of groups.slice(1)) {
    assert.equal(createV2ProbePartition(groups, probe, plan).legacyAllowed(group.threadId, since), true);
    assert.equal(createV2ProbePartition(groups, probe, {...plan, resumeAfter}).legacyAllowed(group.threadId, since), true);
  }
});

test('legacy ingress keeps all 70 other bindings and resumes only fresh probe input after rollback', async t => {
  const inboxDb = new DatabaseSync(':memory:'), relayDb = new DatabaseSync(':memory:');
  inboxDb.exec('CREATE TABLE group_input(id TEXT, chat_id TEXT, body TEXT, created_at TEXT); CREATE TABLE group_send(state TEXT)');
  const insert = inboxDb.prepare('INSERT INTO group_input VALUES (?,?,?,?)');
  for (const group of groups) insert.run(group.threadId, group.chatId, group.threadId, activeSince);
  t.after(() => {inboxDb.close(); relayDb.close();});

  const admitted = [];
  const api = async (url, options) => {
    const id = url.split('/')[3];
    if (url.endsWith('/input')) {
      admitted.push({id, text: options.body.text});
      return {messageId: options.body.text};
    }
    if (url.includes('/messages')) return {messages: []};
    return {thread: {ownerUserId:'owner', binding: {chatId: groups.find(g => g.threadId === id).chatId, enabled: true}}};
  };
  const create = mode => createScopedGroupRelay({config: {groups, ownerUserId: 'owner'}, inboxDb, relayDb, api,
    legacyAllowed: createV2ProbePartition(groups, probe, mode).legacyAllowed,
    send: () => assert.fail('no fixture answer should be sent')});
  const native = create(plan);
  assert.equal((await native.admitNewInputs()).admitted, 8);
  assert.equal((await native.tick()).ok, true);
  native.close();
  assert.deepEqual(admitted.map(row => row.id), groups.slice(1).map(group => group.threadId));
  assert.equal(relayDb.prepare('SELECT count(*) n FROM routed WHERE thread_id=?').get(probe.threadId).n, 0);

  insert.run('fresh-probe', probe.chatId, 'after rollback', later);
  const legacy = create({...plan, resumeAfter});
  assert.equal((await legacy.tick()).ok, true);
  legacy.close();
  assert.deepEqual(admitted.slice(70), [{id: probe.threadId, text: '[WhatsApp: Synthetic 0]\n\nafter rollback'}]);
});

test('rollback preserves the selector for both newly scanned and remembered timer events', async t => {
  const config = {groups, ownerUserId:'owner',
    timerNotifications: {enabled:true, allGroups:true, since, proofDbPath: ':memory:'},
    routeControl: {threadIds: groups.map(group=>group.threadId), routeId:'primary', dbPath:':memory:'}};
  const proofs = createTimerNotificationProofStore({path:':memory:'});
  t.after(() => proofs.close());
  const event = (id, group, ts) => ({type:'whatsapp_remote_timer_parent_materialized', threadId:group.threadId,
    target:group.threadId, targetType:'thread', ownerUserId:'owner', messageId:id, remoteMessageId:id,
    remoteThreadId:'synthetic-remote', ts});
  const old = event('old-probe-timer', probe, activeSince);
  const fresh = event('new-probe-timer', probe, later);
  const control = event('other-timer', next, activeSince);
  proofs.remember(old);
  const seen = [];
  const api = async url => {
    if (url === '/api/timers') return {timers:[]};
    if (url.startsWith('/api/events')) return {events:[old, control, fresh]};
    if (url.includes('/messages')) return {messages:[]};
    const threadId = url.split('/').at(-1);
    seen.push(threadId);
    return {thread:{ownerUserId:'owner', binding:{chatId:groups.find(g=>g.threadId===threadId).chatId,
      enabled:true, mirrorToWhatsApp:false, remoteThreadId:'synthetic-remote'}}};
  };
  const make = mode => createScopedTimerNotifications({config, api, proofStore:proofs, now:() => Date.parse(later),
    routeFence:{current:()=>({route:'primary'}), assertActive:()=>({since}), blocked:()=>false},
    legacyAllowed:createV2ProbePartition(groups, probe, mode).legacyAllowed,
    send:()=>assert.fail('unproven timer'), routedInput:()=>null});
  const native = make(plan);
  await native.tick();
  native.close();
  assert.deepEqual(seen, [next.threadId]);
  assert.deepEqual(proofs.runs().map(row => row.messageId), [old.messageId, control.messageId]);
  const legacy = make({...plan, resumeAfter});
  await legacy.tick();
  legacy.close();
  assert.deepEqual(seen, [next.threadId, probe.threadId]);
  assert.equal(proofs.finished(old.messageId), null);
  assert.equal(proofs.finished(fresh.messageId), 'unverified');
});


test('rollback requires the probe adapter and its own provider attempts to settle', async t => {
  const inbox = new DatabaseSync(':memory:');
  t.after(() => inbox.close());
  inbox.exec('CREATE TABLE group_send(chat_id TEXT, state TEXT)');
  const add = inbox.prepare('INSERT INTO group_send VALUES (?,?)');
  add.run(next.chatId, 'uncertain');
  const health = {enabled:true, outstandingInputs:0, pendingExports:0, uncertainDeliveries:0, stalledInputs:0};
  const adapter = async () => health;
  const drained = () => v2ProbeDrained({adapter, inbox, chatId: probe.chatId});
  assert.equal(await drained(), true);
  health.pendingExports = 1;
  assert.equal(await drained(), false);
  health.pendingExports = 0;
  add.run(probe.chatId, 'uncertain');
  assert.equal(await drained(), false);
  inbox.prepare("UPDATE group_send SET state='sent' WHERE chat_id=?").run(probe.chatId);
  assert.equal(await drained(), true);
});
