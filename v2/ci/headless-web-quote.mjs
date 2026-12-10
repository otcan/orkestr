import assert from 'node:assert/strict';

const original = '00000000-0000-4000-8000-000000000101';
const row = `#transcript-message-${original}`;
const preview = '.composer-quote';
const snippet = 'Native synthetic message';

export async function webQuote({ page, state, conversation, label, screenshot, until, noHorizontalScroll }) {
  const viewport = page.viewport();
  // 320px tests the narrow phone layout. Half the desktop CSS viewport
  // tests the reflow available at 200% browser zoom.
  const width = label === 'phone' ? 320 : viewport.width / 2;
  const height = label === 'phone' ? viewport.height : viewport.height / 2;
  const coordinator = label === 'phone';
  await page.setViewport({ ...viewport, width, height });
  try {
    const reply = `${row} button[aria-label="Reply to this message"]`;
    await page.waitForSelector(reply, { visible: true });
    const button = await page.$(reply);
    await button.evaluate(node => node.scrollIntoView({ block: 'center' }));
    if (label === 'phone') {
      assert.equal(await button.evaluate(node => getComputedStyle(node).opacity), '1', 'Reply is visible on the phone without hover');
      await button.tap();
    } else {
      await button.focus();
      await page.keyboard.press('Enter');
    }
    await page.waitForFunction(selector => document.activeElement?.id === 'composer' && document.querySelector(selector), {}, preview);
    assert.match(await page.$eval(`${preview} cite`, node => node.textContent), /Replying to you/);
    assert.match(await page.$eval(preview, node => node.textContent), /Native synthetic message/);
    assert.equal(await page.evaluate(() => window.innerWidth), width);
    await noHorizontalScroll();
    await screenshot(label, 'reply-composer');

    await page.keyboard.type('Synthetic reply');
    await page.waitForFunction(() => Object.keys(sessionStorage).some(key =>
      key.startsWith('orkestr.v2.page.') && sessionStorage.getItem(key).includes('Synthetic reply')));
    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.waitForSelector(preview);
    await page.waitForFunction(() => document.getElementById('composer')?.value === 'Synthetic reply');
    await page.focus('#composer');
    await page.keyboard.press('Escape');
    await page.waitForFunction(selector => !document.querySelector(selector), {}, preview);
    assert.equal(await page.$eval('#composer', node => node.value), 'Synthetic reply');
    await page.$eval(reply, node => node.click());
    await page.waitForSelector(preview);
    await page.click('[aria-label="Cancel reply"]');
    await page.waitForFunction(selector => !document.querySelector(selector), {}, preview);

    await page.$eval(reply, node => node.click());
    await page.waitForSelector(preview);
    await page.focus('#composer');
    const before = state.intakePosts.length;
    if (coordinator) state.coordinatorIntake = conversation;
    await page.keyboard.press('Enter');
    await page.waitForFunction(selector => !document.querySelector(selector), {}, preview);
    await until(() => state.intakePosts.length > before, 'reply admitted');
    const sent = state.intakePosts[before];
    assert.equal(sent.text, 'Synthetic reply');
    assert.equal(sent.owner_input_source, 'web_composer');
    assert.deepEqual(sent.reply_to, { message_id: original });
    if (coordinator) {
      await page.waitForFunction(() => [...document.querySelectorAll('[data-delivery="sent"] .delivery-notice')]
        .some(notice => notice.textContent === 'Sent to the coordinator.'));
    }

    const accepted = state.messages[conversation].at(-1);
    const bubble = `article[data-message-id="${accepted.message_id}"]`;
    await page.evaluate(() => window.dispatchEvent(new Event('orkestr-stream-retry')));
    const jump = `${bubble} button[aria-label="Go to quoted message"]`;
    await page.waitForSelector(jump);
    assert.equal(await page.$eval(`${bubble} .quote-snippet`, node => node.textContent), snippet);
    assert.equal(await page.$eval(`${bubble} .rich-text`, node => node.textContent.trim()), 'Synthetic reply');
    await screenshot(label, 'reply-sent');
    if (label === 'phone') await page.tap(jump);
    else await page.click(jump);
    await page.waitForFunction(selector => document.activeElement?.matches(selector), {}, row);
    assert.ok(await page.$eval(row, node => getComputedStyle(node).outlineStyle !== 'none'));
    await noHorizontalScroll();
    if (coordinator) {
      assert.equal(accepted.origin, 'coordinator_attached');
      assert.ok(!state.windowPosts.some(post => post.input_request_key === sent.client_message_id),
        'A reply accepted by the coordinator does not start execution');
    }
  } finally {
    delete state.coordinatorIntake;
    await page.setViewport(viewport);
    await page.$eval('.conversation-pane > .conversation-scroll', el => {
      el.scrollTop = el.scrollHeight;
      el.dispatchEvent(new Event('scroll'));
    });
  }
}
