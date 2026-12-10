// Synthetic live channel for the headless workspace mock (docs/v2/live-channel.md):
// the event-stream transport only (a WebSocket upgrade gets the mock's 404,
// so the page falls back to the event stream). The test pushes `changed`
// frames and can stall the channel (no hello, no heartbeat).
export function createLive() {
  return { streams: new Set(), opens: [], stalled: false, snapshotRevisions: new Map() };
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
    const stream = { res, paths, send: value => frame(res, value) };
    channel.streams.add(stream);
    if (!channel.stalled) {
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
    req.on('close', () => { clearInterval(beat); channel.streams.delete(stream); });
    return true;
  };
}

/** Tells every open stream watching `path` that its answer changed. */
export function pushChanged(state, path) {
  const { snapshotRevisions, streams } = state.liveChannel;
  const versioned = versionedSnapshots.has(path);
  if (versioned) snapshotRevisions.set(path, (snapshotRevisions.get(path) ?? 0) + 1);
  const fp = versioned ? snapshotTag(state, path) : `~${Date.now()}`;
  let sent = 0;
  for (const stream of streams) {
    if (stream.paths.includes(path)) { stream.send({ t: 'changed', paths: [{ path, fp }] }); sent += 1; }
  }
  return sent;
}
