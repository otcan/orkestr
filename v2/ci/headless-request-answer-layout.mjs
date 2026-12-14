import assert from 'node:assert/strict';

// Text in the DOM is not enough: a zero-height transcript can leave its
// acknowledgement behind the composer while a pointer click hits that dock.
export async function answerLayout(page) {
  const layout = await page.evaluate(() => {
    const rect = selector => {
      const {top, bottom, height} = document.querySelector(selector).getBoundingClientRect();
      return {top, bottom, height};
    };
    return {transcript: rect('.native-conversation > .conversation-scroll'),
      banner: rect('.composer-answer-mode'), label: rect('label[for="composer"]'),
      input: rect('#composer'), send: rect('.message-composer [type=submit]')};
  });
  assert.ok(layout.transcript.height >= 80, `request transcript remains readable: ${JSON.stringify(layout)}`);
  assert.ok(layout.banner.bottom <= layout.label.top, 'answer context precedes the composer label');
  assert.ok(layout.label.bottom <= layout.input.top, 'answer label precedes its input');
  assert.ok(layout.send.top < layout.input.bottom && layout.send.bottom > layout.input.top,
    'Send answer stays beside the same composer input');
}

export async function visibleClick(page, selector) {
  await page.$eval(selector, element => element.scrollIntoView({block: 'center', inline: 'nearest'}));
  await page.waitForFunction(target => {
    const element = document.querySelector(target);
    if (!element) return false;
    const rect = element.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0 && element.contains(
      document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2));
  }, {}, selector);
  await page.click(selector);
}
