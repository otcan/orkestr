import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import puppeteer from 'puppeteer';
import { installPin, THRESHOLD } from '../src/scroll_pin.mjs';

function fakeEnv() {
  const observers = [];
  class Observer { constructor(cb) { this.cb = cb; observers.push(this); } observe() {} disconnect() { this.off = true; } }
  return { env: { MutationObserver: Observer, ResizeObserver: Observer }, fire: () => observers.forEach(o => !o.off && o.cb()) };
}
function fakeElement() {
  const listeners = {};
  return { dataset: {}, scrollTop: 0, scrollHeight: 1000, clientHeight: 400,
    querySelector: () => null,
    addEventListener: (name, cb) => { listeners[name] = cb; }, scroll(top) { this.scrollTop = top; listeners.scroll(); } };
}

test('opens at the newest message and follows new ones while at the bottom', () => {
  const { env, fire } = fakeEnv(), el = fakeElement();
  const pin = installPin(el, env);
  assert.equal(el.scrollTop, 1000);
  assert.equal(el.dataset.pinned, 'true');
  el.scrollHeight = 1600; fire();
  assert.equal(el.scrollTop, 1600);
  assert.equal(installPin(el, env), null, 'installs once per element');
  pin.stop();
});

test('scrolling up releases the pin; returning or jumping restores it', () => {
  const { env, fire } = fakeEnv(), el = fakeElement();
  const pin = installPin(el, env);
  el.scroll(100);
  assert.equal(el.dataset.pinned, 'false');
  el.scrollHeight = 1800; fire();
  assert.equal(el.scrollTop, 100, 'new messages do not move a reader who scrolled up');
  el.scroll(el.scrollHeight - el.clientHeight - THRESHOLD + 1);
  assert.equal(el.dataset.pinned, 'true');
  el.scroll(0); pin.bottom();
  assert.equal(el.scrollTop, 1800);
  assert.ok(pin.pinned());
});

test('a request jump releases the pin and returning to the bottom restores it', async t => {
  const browser = await puppeteer.launch({ headless: true, args: ['--no-sandbox'] });
  t.after(() => browser.close());
  const page = await browser.newPage();
  await page.setContent(`
    <div id="transcript" style="height: 400px; overflow: auto">
      <section class="request-thread-context" tabindex="-1">Request context</section>
      <div style="height: 800px">Transcript history</div>
    </div>
  `);
  const source = await readFile(new URL('../src/scroll_pin.mjs', import.meta.url), 'utf8');
  await page.addScriptTag({ content: source.replaceAll('export ', '') });
  const result = await page.evaluate(async () => {
    const transcript = document.getElementById('transcript');
    const request = transcript.firstElementChild;
    const pin = installPin(transcript);
    request.focus({ preventScroll: true });
    request.scrollIntoView({ block: 'start' });
    transcript.append('New message');
    await Promise.resolve();
    return { focused: document.activeElement === request, top: transcript.scrollTop, pinned: pin.pinned() };
  });
  assert.deepEqual(result, { focused: true, top: 0, pinned: false });

  const appendAfterScroll = (top, blur = false) => page.$eval('#transcript', async (transcript, top, blur) => {
    transcript.scrollTop = top === 'bottom' ? transcript.scrollHeight : top;
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    const request = transcript.firstElementChild;
    if (blur) request.blur();
    const message = document.createElement('div');
    message.style.height = '300px';
    transcript.append(message);
    await Promise.resolve();
    return {
      focused: document.activeElement === request,
      pinned: transcript.dataset.pinned === 'true',
      top: transcript.scrollTop,
      distance: transcript.scrollHeight - transcript.scrollTop - transcript.clientHeight,
    };
  }, top, blur);

  const whileFocused = await appendAfterScroll('bottom');
  assert.ok(whileFocused.focused && whileFocused.pinned && whileFocused.distance === 0,
    `new content follows the bottom while the request keeps focus: ${JSON.stringify(whileFocused)}`);

  const readingHistory = await appendAfterScroll(100, true);
  assert.ok(!readingHistory.focused && !readingHistory.pinned && readingHistory.top === 100,
    `leaving focus preserves the reader's scroll position: ${JSON.stringify(readingHistory)}`);

  const afterBlur = await appendAfterScroll('bottom');
  assert.ok(!afterBlur.focused && afterBlur.pinned && afterBlur.distance === 0,
    `auto-follow also resumes after focus leaves: ${JSON.stringify(afterBlur)}`);
});
