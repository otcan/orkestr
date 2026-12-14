// Read-only list badges: one bounded execution and queue read per listed conversation.
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
async function readOne(path, signal, fetcher, limit = 65536) {
 const controller = new AbortController(), cancel = () => controller.abort();
 signal?.addEventListener('abort', cancel, {once:true});
 if (signal?.aborted) cancel();
 const timer = setTimeout(cancel, 10000);
 let reader;
 try {
  const response = await fetcher(path, {method:'GET', credentials:'same-origin', redirect:'error', cache:'no-store', signal:controller.signal, headers:{}});
  if (response.status !== 200 || !response.body) { await response.body?.cancel(); return {status:response.status, text:''}; }
  reader = response.body.getReader();
  const decoder = new TextDecoder('utf-8', {fatal:true});
  let text = '', bytes = 0;
  for (let reads = 0; reads < 4096; reads++) {
   const {done, value} = await reader.read();
   if (done) return {status:200, text:text + decoder.decode()};
   bytes += value.byteLength;
   if (bytes > limit) return {status:0, text:''};
   text += decoder.decode(value, {stream:true});
  }
  return {status:0, text:''};
 } catch (error) {
  if (signal?.aborted) throw error;
  return {status:0, text:''};
 } finally { clearTimeout(timer); signal?.removeEventListener('abort', cancel); await reader?.cancel().catch(() => {}); }
}
function batchRead(read) {
 const status = Number.isInteger(read?.status) ? read.status : 0;
 const text = status === 200 && read.body !== null && read.body !== undefined ? JSON.stringify(read.body) : '';
 return {status: text.length > 65536 ? 0 : status, text: text.length > 65536 ? '' : text};
}
function batchRows(text, conversations) {
 let rows;
 try { rows = JSON.parse(text).rows; } catch { return null; }
 if (!Array.isArray(rows) || rows.length !== conversations.length || !rows.every((row, i) => row?.id === conversations[i])) return null;
 return rows.map(row => ({id:row.id, execution:batchRead(row.execution), queue:batchRead(row.queue)}));
}
export async function conversationStatusRequest({conversations, signal, batchOnly = false}, fetcher = fetch) {
 if (!Array.isArray(conversations) || conversations.length > 50 || new Set(conversations).size !== conversations.length
  || !conversations.every(id => typeof id === 'string' && uuid.test(id))) throw Error('Invalid conversation list');
 // One request for the whole list. A server without the batch endpoint (404)
 // or an unexpected reply falls back to two reads per conversation. A batch
 // that failed is retried once and never fans out: on an unhealthy server 100
 // sequential reads would only add load, and the next round polls again.
 const path = `/api/v2/conversation-status?ids=${conversations.join(',')}`;
 const failed = read => read.status === 0 || read.status >= 500;
 let batch = await readOne(path, signal, fetcher, 1048576);
 if (failed(batch)) batch = await readOne(path, signal, fetcher, 1048576);
 if (batch.status === 200) {
  const rows = batchRows(batch.text, conversations);
  if (rows) return rows;
 }
 if (batch.status === 401) return conversations.map(id => ({id, execution:{status:401, text:''}, queue:{status:401, text:''}}));
 if (batchOnly || failed(batch)) return conversations.map(id => ({id, execution:{status:0, text:''}, queue:{status:0, text:''}}));
 const results = [];
 for (const id of conversations) {
  const execution = await readOne(`/api/v2/conversations/${id}/execution`, signal, fetcher);
  const queue = await readOne(`/api/v2/conversations/${id}/window/queue`, signal, fetcher);
  results.push({id, execution, queue});
 }
 return results;
}

// Keep the first watch independent of the remaining sidebar entries. One
// overflow round at a time, never a request per thread on older servers.
export async function sidebarStatusRequest({conversations, signal, overflow}, fetcher = fetch) {
 if (!overflow) return conversationStatusRequest({conversations, signal}, fetcher);
 if (!Array.isArray(conversations) || conversations.length > 350 || new Set(conversations).size !== conversations.length
  || !conversations.every(id => typeof id === 'string' && uuid.test(id))) throw Error('Invalid overflow list');
 const rows = [];
 for (let offset = 0; offset < conversations.length; offset += 50) {
  if (signal?.aborted) throw Error('Cancelled');
  const batch = await conversationStatusRequest({
   conversations: conversations.slice(offset, offset + 50), signal, batchOnly: true
  }, fetcher);
  if (batch.some(row => row.execution.status === 401 || row.queue.status === 401)) return batch;
  rows.push(...batch);
  if (batch.every(row => !row.execution.status && !row.queue.status)) break;
 }
 return rows;
}
