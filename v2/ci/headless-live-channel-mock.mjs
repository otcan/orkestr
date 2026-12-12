// Synthetic live channel for the headless workspace mock (docs/v2/live-channel.md):
// the event-stream transport only (a WebSocket upgrade gets the mock's 404,
// so the page falls back to the event stream). The test pushes `changed`
// frames and can stall the channel (no hello, no heartbeat).
export function createLive() {
  return { streams: new Set(), opens: [], openListeners: new Set(), stalled: false, snapshotRevisions: new Map() };
}

const versionedSnapshots = new Set(['/api/v2/ledger/needs-you', '/api/v2/operator-alerts']);

export function snapshotTag(state, path) {
  const revision = state.liveChannel?.snapshotRevisions.get(path) ?? 0;
  return `W/"synthetic-snapshot-${revision}"`;
}

const frame = (res, value) => res.write(`event: ${value.t}\ndata: ${JSON.stringify(value)}\n\n`);

/** Serves `GET /api/v2/live/events` when `state.liveChannel` is set; true when handled. */
export function liveChannelMock(state) {
  return (req, res, url) => {
    const channel = state.liveChannel;
    if (!channel || url.pathname !== '/api/v2/live/events' || req.method !== 'GET') return false;
    const paths = url.searchParams.getAll('w');
    channel.opens.push({ at: Date.now(), paths, resume: url.searchParams.get('resume'),
      fallback_polls: Number(url.searchParams.get('fallback_polls') ?? 0) });
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store, no-transform' });
    res.write(`: ${' '.repeat(2048)}\n\n`);
    const stream = { res, paths, watching: !channel.stalled, send: value => frame(res, value) };
    channel.streams.add(stream);
    if (stream.watching) {
      stream.send({ t: 'hello', v: 1, channel: 'synthetic', transport: 'sse', heartbeat_ms: 400, max_paths: 32 });
      for (const path of paths) {
        const versioned = versionedSnapshots.has(path);
        // A reopened stream observes the latest snapshot even when no stream
        // was connected at the moment that the fixture changed.
        stream.send({ t: 'watching', paths: [{ path, fp: versioned ? snapshotTag(state, path) : '~synthetic' }],
          recent: versioned && channel.snapshotRevisions.has(path) });
      }
    }
    const beat = setInterval(() => { if (!channel.stalled) stream.send({ t: 'hb', at_ms: Date.now() }); }, 400);
    res.once('close', () => { clearInterval(beat); channel.streams.delete(stream); });
    for (const listener of channel.openListeners) listener(stream);
    return true;
  };
}

function subscribed(stream, path) {
  const { res } = stream;
  return stream.watching && stream.paths.includes(path) && res.writable && !res.destroyed && !res.writableEnded;
}

function changedFrame(state, path) {
  if (!versionedSnapshots.has(path)) return { t: 'changed', paths: [{ path, fp: `~${Date.now()}` }] };
  const { snapshotRevisions } = state.liveChannel;
  snapshotRevisions.set(path, (snapshotRevisions.get(path) ?? 0) + 1);
  return { t: 'changed', paths: [{ path, fp: snapshotTag(state, path) }] };
}

/** Publishes a new snapshot and tells every open stream watching `path`. */
export function pushChanged(state, path) {
  const change = changedFrame(state, path);
  let sent = 0;
  for (const stream of state.liveChannel.streams) {
    if (!subscribed(stream, path)) continue;
    stream.send(change);
    sent += 1;
  }
  return sent;
}

/** Waits for a matching SSE subscriber and replays the change on new streams until observed. */
export async function pushChangedAndWait(state, path, step, verify) {
  const { streams, openListeners } = state.liveChannel;
  const { promise, resolve, reject } = Promise.withResolvers();
  const timeoutMs = 10_000;
  const timeout = setTimeout(() => reject(new Error(
    `${step}: no SSE subscriber watching ${path} within ${timeoutMs} ms`,
  )), timeoutMs);
  let change;
  const send = stream => {
    if (!subscribed(stream, path)) return;
    // Every replacement stream sees the same revision for this change.
    change ??= changedFrame(state, path);
    stream.send(change);
    resolve();
  };
  openListeners.add(send);
  try {
    for (const stream of streams) send(stream);
    await promise;
    clearTimeout(timeout);
    await verify();
  } finally {
    clearTimeout(timeout);
    openListeners.delete(send);
  }
}
