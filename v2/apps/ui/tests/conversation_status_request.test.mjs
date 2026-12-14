import test from 'node:test';
import assert from 'node:assert/strict';
import {conversationStatusRequest, sidebarStatusRequest} from '../src/conversation_status_request.mjs';
const a = '00000000-0000-4000-8000-000000000001', b = '00000000-0000-4000-8000-000000000002';
test('reads execution then queue per conversation with cookie-only GETs', async () => {
 const seen = [];
 const result = await conversationStatusRequest({conversations:[a, b]}, async (path, o) => {
  seen.push(path); assert.equal(o.method, 'GET'); assert.equal(o.credentials, 'same-origin'); assert.deepEqual(o.headers, {}); assert.equal(o.redirect, 'error');
  return path.endsWith('/execution') && path.includes(a) ? new Response('{"phase":"running"}') : new Response(null, {status:204});
 });
 assert.deepEqual(seen, [`/api/v2/conversation-status?ids=${a},${b}`, `/api/v2/conversations/${a}/execution`, `/api/v2/conversations/${a}/window/queue`, `/api/v2/conversations/${b}/execution`, `/api/v2/conversations/${b}/window/queue`]);
 assert.deepEqual(result[0], {id:a, execution:{status:200, text:'{"phase":"running"}'}, queue:{status:204, text:''}});
});
test('one failing read degrades to unknown instead of failing the list', async () => {
 const result = await conversationStatusRequest({conversations:[a]}, async path => { if (path.endsWith('/execution')) throw Error('offline'); return new Response('x'.repeat(70000)); });
 assert.deepEqual(result, [{id:a, execution:{status:0, text:''}, queue:{status:0, text:''}}]);
});
test('invalid lists refuse before network', async () => {
 for (const conversations of [null, [a, a], ['../x'], ['AAAAAAAA-0000-4000-8000-000000000001'], Array.from({length:51}, (_, i) => `00000000-0000-4000-8000-${String(i).padStart(12, '0')}`)])
  await assert.rejects(conversationStatusRequest({conversations}, () => assert.fail('network')));
});
test('owner cancellation aborts the round', async () => {
 const controller = new AbortController();
 await assert.rejects(conversationStatusRequest({conversations:[a], signal:controller.signal}, async (_, o) => new Promise((_, reject) => {
  o.signal.addEventListener('abort', () => reject(Error('cancelled')), {once:true}); queueMicrotask(() => controller.abort());
 })), /cancelled/);
});
test('one batch request answers the whole list when the server has it', async () => {
 const seen = [];
 const result = await conversationStatusRequest({conversations:[a, b]}, async (path, o) => {
  seen.push(path); assert.equal(o.method, 'GET'); assert.deepEqual(o.headers, {});
  return new Response(JSON.stringify({rows:[
   {id:a, execution:{status:200, body:{phase:'running'}}, queue:{status:404, body:{code:'beta_unconfigured'}}},
   {id:b, execution:{status:204, body:null}, queue:{status:200, body:{active:1}}},
  ]}));
 });
 assert.deepEqual(seen, [`/api/v2/conversation-status?ids=${a},${b}`]);
 assert.deepEqual(result, [
  {id:a, execution:{status:200, text:'{"phase":"running"}'}, queue:{status:404, text:''}},
  {id:b, execution:{status:204, text:''}, queue:{status:200, text:'{"active":1}'}},
 ]);
});
test('a batch for other conversations is ignored; expiry ends the round at once', async () => {
 let reads = 0;
 const mismatched = await conversationStatusRequest({conversations:[a]}, async path => {
  reads++;
  return path.startsWith('/api/v2/conversation-status') ? new Response(JSON.stringify({rows:[{id:b, execution:{status:200, body:{}}, queue:{status:200, body:{}}}]})) : new Response(null, {status:204});
 });
 assert.equal(reads, 3);
 assert.deepEqual(mismatched, [{id:a, execution:{status:204, text:''}, queue:{status:204, text:''}}]);
 const expired = await conversationStatusRequest({conversations:[a]}, async () => new Response('{}', {status:401}));
 assert.deepEqual(expired, [{id:a, execution:{status:401, text:''}, queue:{status:401, text:''}}]);
});
test('a failed batch is retried once and never fans out to per-conversation reads', async () => {
 const seen = [];
 const result = await conversationStatusRequest({conversations:[a, b]}, async path => { seen.push(path); return new Response('{}', {status:503}); });
 assert.deepEqual(seen, [`/api/v2/conversation-status?ids=${a},${b}`, `/api/v2/conversation-status?ids=${a},${b}`]);
 assert.deepEqual(result, [a, b].map(id => ({id, execution:{status:0, text:''}, queue:{status:0, text:''}})));
});
test('a network failure uses the single retry before giving up', async () => {
 let reads = 0;
 const result = await conversationStatusRequest({conversations:[a]}, async () => {
  reads++;
  if (reads === 1) throw Error('offline');
  return new Response(JSON.stringify({rows:[{id:a, execution:{status:200, body:{phase:'running'}}, queue:{status:204, body:null}}]}));
 });
 assert.equal(reads, 2);
 assert.deepEqual(result, [{id:a, execution:{status:200, text:'{"phase":"running"}'}, queue:{status:204, text:''}}]);
});

const ids = n => Array.from({length:n}, (_, i) => `00000000-0000-4000-8000-${String(i).padStart(12, '0')}`);
test('passive observation reaches the last thread through bounded serial batches', async () => {
 const conversations = ids(400);
 const seen = [];
 let pending = 0;
 const read = async (path, options) => {
  assert.equal(options.method, 'GET');
  assert.equal(++pending, 1);
  assert.ok(path.startsWith('/api/v2/conversation-status?ids='));
  const selected = path.split('=')[1].split(',');
  seen.push(selected.length);
  await Promise.resolve();
  pending--;
  return new Response(JSON.stringify({rows:selected.map(id => ({
   id, execution:{status:200, body:{phase:id === conversations.at(-1) ? 'running' : 'completed'}}, queue:{status:204}
  }))}));
 };
 const recent = await sidebarStatusRequest({conversations:conversations.slice(0, 50), overflow:false}, read);
 const rest = await sidebarStatusRequest({conversations:conversations.slice(50), overflow:true}, read);
 assert.deepEqual(seen, Array(8).fill(50));
 assert.deepEqual([...recent,...rest].map(r=>r.id), conversations);
 assert.equal(JSON.parse(rest.at(-1).execution.text).phase, 'running');
});
test('overflow stops on expiry or server failure and never fans out', async () => {
 for (const status of [401,404,429,503]) {
  let reads = 0;
  const rows = await sidebarStatusRequest({conversations:ids(51), overflow:true}, async () => {
   reads++;
   return new Response(null,{status});
  });
  assert.equal(reads, status === 503 ? 2 : 1);
  assert.equal(rows[0].execution.status, status === 401 ? 401 : 0);
 }
});
test('overflow validates the full list and respects cancellation before network access', async () => {
 for (const conversations of [ids(351), [...ids(50), '../x'], [...ids(50),ids(1)[0]]]) {
  await assert.rejects(sidebarStatusRequest({conversations, overflow:true}, () => assert.fail('network')));
 }
 const stop = new AbortController();
 stop.abort();
 await assert.rejects(sidebarStatusRequest({conversations:ids(2), signal:stop.signal, overflow:true}, () => assert.fail('network')), /Cancelled/);
});
