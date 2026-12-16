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

test('focusing a request releases the pin before the scroll event', async t => {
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
});
