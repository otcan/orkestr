// Request context loads asynchronously. The owner may already be typing by
// the next frame, so check the live focus when the callback actually runs.
export function focusRequestContext(id, env = globalThis, block = 'start') {
  env.requestAnimationFrame(() => {
    const target = env.document.getElementById(id);
    const active = env.document.activeElement;
    if (!target || active?.isContentEditable ||
        active?.matches?.('input, textarea, select') ||
        active?.closest?.('.message-composer')) return;
    target.focus({preventScroll: true});
    target.scrollIntoView({block});
  });
}
