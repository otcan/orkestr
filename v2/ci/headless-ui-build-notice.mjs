import assert from 'node:assert/strict';

export async function uiBuildNotice({ page, proxy, loaded, next }) {
  const notice = '.ui-build-notice';
  const draft = 'Synthetic draft through a UI update';
  await page.bringToFront();
  await page.setViewport({ width: 320, height: 844 });
  await page.waitForSelector('#composer');
  await page.type('#composer', draft);
  const check = async (status, build) => {
    proxy.state.buildProbe = { status, build };
    const response = page.waitForResponse(reply =>
      reply.url() === proxy.origin + '/' && reply.status() === status
      && reply.headers()['x-orkestr-ui-build'] === build);
    const wake = () => page.evaluate(() => window.dispatchEvent(new Event('focus'))).catch(() => {});
    const interval = setInterval(wake, 250);
    try {
      await wake();
      await response;
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    } finally {
      clearInterval(interval);
    }
  };

  await check(200, loaded);
  assert.equal(await page.$(notice), null, 'the loaded build is current');
  await check(503, next);
  assert.equal(await page.$(notice), null, 'an error carrying a different build cannot show a notice');
  proxy.state.active = next;
  await check(200, next);
  await page.waitForSelector(`${notice} [role="status"]`, { visible: true });
  assert.equal(await page.$eval(`${notice} [role="status"]`, el => el.textContent), 'New version available');
  assert.equal(await page.evaluate(() => globalThis.__syntheticUiRelease), 'A', 'the old page stays mounted');
  assert.equal(await page.$eval('#composer', el => el.value), draft);
  assert.equal(await page.evaluate(() => document.activeElement?.id), 'composer');
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));

  await page.click('.global-needs-you');
  await page.waitForSelector('[aria-label="Task Center totals"]', { visible: true });
  await page.waitForSelector(`${notice} [role="status"]`, { visible: true });
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
  await page.click('.back-to-chat');
  await page.waitForFunction(text => document.querySelector('#composer')?.value === text, {}, draft);

  await page.click('[aria-label="Dismiss new version notice"]');
  await page.waitForSelector(notice, { hidden: true });
  await check(200, next);
  assert.equal(await page.$(notice), null, 'dismissal survives another observation of the same build');
  await check(200, loaded);
  await check(200, next);
  await page.waitForSelector(`${notice} .ui-build-reload`, { visible: true });

  proxy.state.buildProbe = null;
  await Promise.all([
    page.waitForNavigation({ waitUntil: 'domcontentloaded' }),
    page.click(`${notice} .ui-build-reload`),
  ]);
  await page.waitForFunction(text => document.querySelector('#composer')?.value === text, {}, draft);
  assert.equal(await page.evaluate(() => globalThis.__syntheticUiRelease), 'B');
  assert.equal(await page.$(notice), null, 'the newly loaded build no longer mismatches');
}
