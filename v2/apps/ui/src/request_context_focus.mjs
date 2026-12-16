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
    const transcript = block === 'start' && target.closest('.conversation-scroll');
    if (transcript) {
      // Scrolling into view would also move an overflow:hidden app shell.
      const padding = Number.parseFloat(env.getComputedStyle(transcript).scrollPaddingTop) || 0;
      transcript.scrollTop += target.getBoundingClientRect().top -
        transcript.getBoundingClientRect().top - transcript.clientTop - padding;
    } else {
      target.scrollIntoView({block});
    }
  });
}
