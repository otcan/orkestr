import assert from 'node:assert/strict';
import test from 'node:test';
import {DatabaseSync} from 'node:sqlite';
import {createV2ProbePartition} from '../packages/connectors/src/whatsapp-v2-probe-partition.js';
import {createV2ProbeRoute} from '../packages/connectors/src/whatsapp-v2-probe-route.js';
import {createTimerNotificationProofStore, notificationKey} from '../packages/connectors/src/whatsapp-timer-notification-proof.js';

const group = {chatId:'120000000001@g.us', threadId:'probe-thread', name:'Synthetic probe'};
const activeSince = '2026-01-01T10:00:00.000Z';
const occurred = '2026-01-01T10:01:00.000Z';
const plan = {...group, activeSince, accountId:'fixture-account', ownerPrincipal:'fixture-owner',
  timerNamespace:'fixture-calendar', inputText:'[Orkestr health probe] automated WhatsApp check, please reply: pong #aabbccdd'};

function fixture(t) {
  const inbox = new DatabaseSync(':memory:');
  const proofs = createTimerNotificationProofStore({path:':memory:'});
  t.after(() => {proofs.close(); inbox.close();});
  inbox.exec(`CREATE TABLE group_input(id TEXT, chat_id TEXT, body TEXT, created_at TEXT);
    CREATE TABLE group_input_author(id TEXT);
    CREATE TABLE group_input_media(id TEXT);
    CREATE TABLE group_send(id TEXT PRIMARY KEY, hash TEXT, chat_id TEXT, parent_id TEXT, state TEXT, provider_id TEXT)`);
  const drive = {
    export: [], sent: [], acks: [],
    now: Date.parse(occurred),
    losesAck: false,
  };
  const makeRoute = () => createV2ProbeRoute({partition:createV2ProbePartition([group], group, plan), plan, inbox, proofs,
    now:() => drive.now,
    adapter:async (method, action, body) => {
      if (action === 'messages') return {messages:drive.export};
      assert.equal(action, 'mirror-acks');
      if (drive.losesAck) throw new Error('test-lost-mirror-ack');
      drive.acks.push(body);
      return {ok:true};
    },
    send:async request => {
      assert.equal(request.notificationId, request.requestId);
      drive.sent.push(request);
      const hash = notificationKey([request.chatId, request.text, request.parentId]);
      inbox.prepare('INSERT INTO group_send VALUES(?,?,?,?,?,?)')
        .run(request.requestId, hash, group.chatId, request.parentId, 'sent', 'fixture-provider');
      return {ok:true,ids:['fixture-provider']};
    },
  });
  const reply = (label, text = 'fixture answer') => [
    {id:`parent-${label}`, publicMessageId:`v2timer-parent-${label}`, publicThreadId:group.threadId,
      chatId:group.chatId, accountId:plan.accountId, role:'user', source:'orkestr-v2-timer',
      origin:'timer', timerNamespace:plan.timerNamespace, timerSourceId:plan.timerNamespace, createdAt:occurred},
    {id:`final-${label}`, parentMessageId:`parent-${label}`, role:'assistant', state:'completed',
      phase:'final_answer', source:'rust-v2-pilot', text},
  ];
  return {drive, inbox, makeRoute, reply};
}

test('expired timer proof still allows acknowledgement of an exact known send after restart', async t => {
  const {drive, makeRoute, reply} = fixture(t);
  drive.export = reply('first');
  drive.losesAck = true;
  await assert.rejects(makeRoute().tick(), /test-lost-mirror-ack/);
  assert.equal(drive.sent.length, 1);
  drive.now += 16 * 60 * 1000;
  drive.losesAck = false;
  const {receipts} = await makeRoute().tick();
  assert.deepEqual(receipts[0].ids, ['fixture-provider']);
  assert.equal(drive.sent.length, 1);
  assert.equal(drive.acks.length, 1);
});

test('one timer occurrence owns the namespace even after the relay restarts', async t => {
  const {drive, makeRoute, reply} = fixture(t);
  drive.export = reply('first');
  await makeRoute().tick();
  drive.export = reply('second');
  await assert.rejects(makeRoute().tick(), /v2_probe_timer_occurrence_conflict/);
  assert.equal(drive.sent.length, 1);
  assert.equal(drive.acks.length, 1);
});

test('an expired unsent timer and a receipt with changed text never send', async t => {
  const {drive, makeRoute, reply} = fixture(t);
  drive.export = reply('first');
  drive.now += 16 * 60 * 1000;
  await assert.rejects(makeRoute().tick(), /v2_probe_timer_timestamp_refused/);
  assert.equal(drive.sent.length, 0);
  drive.now = Date.parse(occurred);
  await makeRoute().tick();
  drive.export = reply('first', 'unexpected different answer');
  await assert.rejects(makeRoute().tick(), /v2_probe_sender_receipt_conflict/);
  assert.equal(drive.sent.length, 1);
  assert.equal(drive.acks.length, 1);
});
