import assert from 'node:assert/strict';
import test from 'node:test';
import puppeteer from 'puppeteer';
import { request } from './headless-needs-you.mjs';
import { uuid } from './headless-workspace-fixtures.mjs';
import { A, createState, startMock } from './headless-workspace-mock.mjs';

assert.equal(process.env.CI, 'true', 'Run only in isolated CI');
assert.ok(process.env.UI_BUNDLE_DIR, 'UI_BUNDLE_DIR is required');

const question = request(1, A, 'Assistant', 'information', 'What is the sample title?', {
  context: Array.from({ length: 35 }, (_, i) => `Synthetic paragraph ${i + 1}.`).join('\n\n'),
});
question.source = {
  reference: { kind: 'post', id: uuid(921) }, request_revision: 1, text_sha256: 'a'.repeat(64),
};
const state = createState();
state.ledgerItems = [question];
const { server, origin } = await startMock(process.env.UI_BUNDLE_DIR, state);
const viewports = [
  ['desktop', { width: 1280, height: 860 }],
  ['phone', { width: 390, height: 844, isMobile: true, hasTouch: true }],
];
const cases = viewports.flatMap(([label, viewport]) =>
  ['clip', 'hidden'].map(overflow => ({ label, viewport, overflow })));

const layout = page => page.evaluate(() => {
  const app = document.querySelector('.app-heading').getBoundingClientRect();
  const header = document.querySelector('.conversation-heading');
  const { top, bottom } = header.getBoundingClientRect();
  const chat = header.querySelector('[aria-current="page"]').getBoundingClientRect();
  const hit = document.elementFromPoint(chat.x + chat.width / 2, chat.y + chat.height / 2);
  const transcript = document.querySelector('.native-conversation > .conversation-scroll');
  const request = transcript.querySelector('.request-thread-context > a');
  const link = request.getBoundingClientRect();
  return {
    appTop: app.top, appBottom: app.bottom, headerTop: top, headerBottom: bottom,
    headerReceivesPointer: header.contains(hit), transcriptTop: transcript.getBoundingClientRect().top,
    requestLinkVisible: request.contains(document.elementFromPoint(link.x + link.width / 2, link.y + link.height / 2)),
    scrollTop: transcript.scrollTop, maxScroll: transcript.scrollHeight - transcript.clientHeight,
  };
});

let browser;
try {
  browser = await puppeteer.launch({ headless: true, args: ['--no-sandbox'] });
  for (const { label, viewport, overflow } of cases) {
    await test(`request deep link keeps the chat header visible on ${label} with overflow ${overflow}`, async () => {
      const page = await browser.newPage();
      try {
        await page.setViewport(viewport);
        if (overflow === 'hidden') {
          await page.evaluateOnNewDocument(() => {
            // Model a browser that ignores the clip declaration before request focus.
            const clip = /(\.app-shell \{[^}]*?)overflow: clip;/;
            const styles = new MutationObserver(() => {
              const style = Array.from(document.querySelectorAll('style')).find(node => clip.test(node.textContent));
              if (!style) return;
              style.textContent = style.textContent.replace(clip, '$1');
              styles.disconnect();
            });
            styles.observe(document, { childList: true, subtree: true, characterData: true });
          });
        }
        const hash = `#conversation/${A}/request/${question.request.id}`;
        await page.goto(`${origin}/${hash}`, { waitUntil: 'domcontentloaded' });
        await page.waitForSelector('.request-thread-context .request-original-question');
        await page.waitForFunction(() => document.activeElement?.matches('.request-thread-context'));
        await page.waitForFunction(() => document.querySelector('.conversation-heading h2')?.textContent === 'Assistant');
        // Let the transcript's resize observer react to the loaded request.
        await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
        assert.equal(await page.evaluate(() => location.hash), hash);
        assert.equal(await page.$eval('.app-shell', shell => getComputedStyle(shell).overflow), overflow);

        const before = await layout(page);
        assert.ok(before.appTop >= 0 && before.headerTop >= before.appBottom && before.headerReceivesPointer,
          `both headers stay visible after request focus: ${JSON.stringify(before)}`);
        assert.ok(before.transcriptTop >= before.headerBottom, 'the transcript starts below the chat header');
        assert.ok(before.requestLinkVisible, 'the focused request is visible below the chat header');
        assert.ok(before.maxScroll - before.scrollTop > 400, 'the fixture has enough content to scroll');

        await page.$eval('.native-conversation > .conversation-scroll', node => node.scrollBy(0, 400));
        const after = await layout(page);
        assert.ok(after.scrollTop > before.scrollTop + 200, 'the transcript scrolls');
        assert.equal(after.headerTop, before.headerTop, 'the chat header stays in place');
        assert.ok(!after.requestLinkVisible && after.headerReceivesPointer && after.transcriptTop >= after.headerBottom,
          `scrolling transcript content stays below the chat header: ${JSON.stringify(after)}`);
      } finally {
        await page.close();
      }
    });
  }
} finally {
  await browser?.close();
  server.close();
  server.closeAllConnections();
}
