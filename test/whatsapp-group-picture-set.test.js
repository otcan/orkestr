import assert from 'node:assert/strict';
import test from 'node:test';
import {safePictureSetReason, setPictureInBrowser} from '../packages/connectors/src/whatsapp-group-picture-set.js';

const GROUP = '120000000001@g.us';

function fixture(t) {
  const calls = [];
  let allowed = true, admin = false;
  const chat = {
    id: {_serialized: GROUP, isGroup: () => true},
    groupMetadata: {participants: {iAmRestrictedMember: () => !admin, iAmAdmin: () => admin}},
  };
  const modules = {
    WAWebWidFactory: {createWid: id => id},
    WAWebCollections: {Chat: {get: () => chat}, ProfilePicThumb: {get: () => ({canSet: () => allowed})}},
    WAWebGroupQueryJob: {async queryAndUpdateGroupMetadataById(req) { calls.push(['refresh', req]); }},
    WAWebContactProfilePicThumbBridge: {async sendSetPicture(...args) {
      calls.push(['set', ...args]);
      return {status: 200};
    }},
  };
  const previous = globalThis.window;
  globalThis.window = {
    require: name => modules[name],
    WWebJS: {async cropAndResizeImage(media, {size}) { return `fixture-${media}-${size}`; }},
  };
  t.after(() => { globalThis.window = previous; });
  const client = {pupPage: {evaluate: (fn, ...args) => fn(...args)}};
  return {
    modules, calls, client,
    set: () => setPictureInBrowser(client, GROUP, 'media', {scoped: true}),
    permission(value, isAdmin = false) { allowed = value; admin = isAdmin; },
  };
}

test('refreshes denied group metadata once and sends once only after the permission changes', async t => {
  const fake = fixture(t);
  fake.permission(false);
  const job = fake.modules.WAWebGroupQueryJob;
  const original = job.queryAndUpdateGroupMetadataById;
  job.queryAndUpdateGroupMetadataById = async req => {
    await original(req);
    fake.permission(true, true);
  };
  assert.deepEqual(await fake.set(), {updated: true, dispatched: true});
  assert.deepEqual(fake.calls, [
    ['refresh', {id: GROUP, request: 'enter_group_info'}],
    ['set', GROUP, 'fixture-media-96', 'fixture-media-640'],
  ]);
});

test('a remaining permission failure never dispatches, including a model reporting an admin', async t => {
  const fake = fixture(t);
  fake.permission(false);
  assert.deepEqual(await fake.set(), {updated: false, dispatched: false, reason: 'not_admin_in_model'});
  fake.permission(false, true);
  assert.equal((await fake.set()).reason, 'can_set_false');
  fake.modules.WAWebGroupQueryJob = {};
  assert.equal((await fake.set()).reason, 'metadata_refresh_unavailable');
  fake.modules.WAWebGroupQueryJob.queryAndUpdateGroupMetadataById = () => { throw new RangeError('fixture details'); };
  assert.equal((await fake.set()).reason, 'metadata_refresh_failed:RangeError');
  fake.modules.WAWebCollections.Chat.get = () => undefined;
  assert.equal((await fake.set()).reason, 'chat_model_missing');
  assert.deepEqual(fake.calls.map(([action]) => action), ['refresh', 'refresh']);
});

test('provider and evaluate failures report only allowlisted details and never retry uploads', async t => {
  const fake = fixture(t);
  const bridge = fake.modules.WAWebContactProfilePicThumbBridge;
  const original = bridge.sendSetPicture;
  for (const [result, reason] of [[false, 'set_returned_false'], [{status: 403}, 'set_status:403'],
    [{status: '404\n'}, 'set_returned_false'], [{status: 'fixture details'}, 'set_returned_false']]) {
    bridge.sendSetPicture = async (...args) => { await original(...args); return result; };
    assert.deepEqual(await fake.set(), {updated: false, dispatched: true, reason});
  }
  bridge.sendSetPicture = async (...args) => {
    await original(...args);
    throw Object.assign(new Error('fixture details'), {name: 'ServerStatusCodeError', statusCode: 404});
  };
  assert.equal((await fake.set()).reason, 'set_status:404');
  fake.client.pupPage.evaluate = async () => { throw Object.assign(new Error('fixture details'), {name: 'fixture'}); };
  assert.equal((await fake.set()).reason, 'evaluate_failed:other');
  fake.client.pupPage.evaluate = async () => ({updated: false, dispatched: true, reason: 'set_status:403\n'});
  assert.equal((await fake.set()).reason, 'evaluate_invalid_result');
  assert.equal(safePictureSetReason('evaluate_failed:TypeError:fixture details'), null);
  assert.deepEqual(fake.calls.map(([action]) => action), Array(5).fill('set'));
});
