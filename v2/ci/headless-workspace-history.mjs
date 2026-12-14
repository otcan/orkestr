import assert from 'node:assert/strict';
import { A, B, C, V1_INSTANCE_REF, V1_LINKS, V1_WORKER } from './headless-workspace-mock.mjs';
import { silentReplies } from './headless-silent-replies.mjs';
import { answerLoading } from './headless-answer-loading.mjs';
import { liveAnswer } from './headless-live-answer.mjs';
import { messageRevisions } from './headless-message-revisions.mjs';
import { agentAttachments } from './headless-agent-attachments.mjs';
import { messageRetries } from './headless-message-retries.mjs';
import { messageMenu, readableColumn, runStates, unavailableFiles } from './headless-conversation-pane.mjs';

export function historyScenarios({ page, state, origin, text, waitText, clickText, screenshot, noHorizontalScroll, transcript }) {
  return [
    ['host-metrics', async label => {
      // The heading panel is always visible and opens the host overview.
      await page.waitForFunction(() => document.querySelector('.host-metrics-panel')?.textContent.includes('32%'), { timeout: 20000 });
      await page.waitForFunction(() => document.querySelector('.resource-bar .provider-quota-panel')?.textContent.includes('week 40%'), {timeout:20000});
      assert.equal(await page.$$eval('.provider-quota-item', cards => cards.length), 2);
      assert.equal(await page.$eval('.resource-bar', bar => bar.contains(document.querySelector('.host-metrics-panel')) && bar.contains(document.querySelector('.provider-quota-panel'))), true);
      assert.match(await text('.provider-quota-panel'), /Claude.*week available/s);
      const summaries = await page.$$eval('.provider-quota-item summary', items => items.map(n => n.textContent).join(' '));
      assert.doesNotMatch(summaries, /5h|\?|unknown/);
      assert.equal(await page.$eval('.provider-quota-item', card => card.hasAttribute('open')), false);
      await page.focus('.provider-quota-item summary');
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => document.querySelector('.provider-quota-item')?.open);
      assert.match(await text('.provider-quota-item[open] .quota-detail'), /Observed.*week resets in/s);
      await screenshot(label, 'quota-details');
      await noHorizontalScroll();
      await page.click('.provider-quota-item summary');
      await page.click('.host-metrics-panel');
      await page.waitForFunction(() => location.hash === '#host');
      await waitText('Top consumers');
      await page.waitForFunction(() => document.querySelectorAll('.hd-gauge').length >= 5 && document.querySelectorAll('.thread-bars li').length === 12);
      await waitText('Synthetic V1 UI');
      await waitText('/home');
      await waitText('Synthetic probe');
      assert.equal(await page.$eval('.consumer-row .who a', a => a.getAttribute('href')), '#conversation/00000000-0000-4000-8000-00000000000a');
      await screenshot(label, 'host-overview');
      await noHorizontalScroll();
      // Charts are a deep link of their own, range included; back returns.
      await clickText('Charts');
      await page.waitForFunction(() => document.querySelectorAll('.metric-chart').length >= 9, { timeout: 20000 });
      await clickText('7d');
      await page.waitForFunction(() => location.hash === '#host/details?range=7d');
      await waitText('Collecting… history for this range starts');
      await screenshot(label, 'host-metrics');
      await noHorizontalScroll();
      await page.goBack();
      await page.waitForFunction(() => location.hash === '#host/details?range=1h');
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.waitForFunction(() => location.hash === '#host/details?range=1h' && document.querySelectorAll('.metric-chart').length >= 9, { timeout: 30000 });
      await page.goto(`${origin}/#conversation/00000000-0000-4000-8000-00000000000a/timers`, { waitUntil: 'domcontentloaded' });
      await page.reload({ waitUntil: 'domcontentloaded' });
      await waitText('Saved timer ID', 30000);
      await clickText('Chat');
      await page.waitForFunction(() => location.hash === '#conversation/00000000-0000-4000-8000-00000000000a');
      await page.goBack();
      await page.waitForFunction(() => location.hash.endsWith('/timers'));
      await waitText('Saved timer ID');
      await clickText('Chat');
      await page.waitForSelector('#composer');
    }],
    ['v1-deep-links', async label => {
      const open = ref => page.goto(`${origin}/instance/${V1_INSTANCE_REF}/thread/${ref}`, { waitUntil: 'domcontentloaded' });
      // A thread still on V1 opens its linked entry.
      await open(V1_LINKS.group);
      await page.waitForSelector('.v1-banner', { timeout: 20000 });
      await page.waitForFunction(() => document.querySelector('.heading-title h2')?.textContent === 'Synthetic group');
      // The old V1 fragment gives way to the chat's own deep link.
      await page.waitForFunction(() => /^#v1\/[A-Za-z0-9._:-]+$/.test(location.hash));
      await screenshot(label, 'v1-link-v1');
      // A migrated thread opens its V2 conversation.
      await open(V1_LINKS.migrated);
      await page.waitForFunction(() => document.querySelector('.heading-title h2')?.textContent === 'Research notes', { timeout: 20000 });
      await page.waitForSelector('#composer');
      assert.equal(await page.$('.v1-banner'), null);
      // An unknown link explains itself and keeps the default conversation.
      await open(V1_LINKS.unknown);
      await waitText('This V1 link does not open here');
      await screenshot(label, 'v1-link-unknown');
      await noHorizontalScroll();
    }],
    ['message-formatting', async label => {
      // Agent Markdown, WhatsApp emphasis and the reply context render as
      // elements; markup in message text stays text.
      await page.goto(`${origin}/#v1/${V1_WORKER}`, { waitUntil: 'domcontentloaded' });
      await page.waitForFunction(() => document.querySelectorAll('.v1-thread .chat-messages > li').length === 3, { timeout: 20000 });
      const view = await page.evaluate(() => {
        const scope = document.querySelector('.v1-thread .chat-messages');
        const texts = sel => [...scope.querySelectorAll(sel)].map(n => n.textContent);
        return { strong: texts('.rich-text strong'), em: texts('.rich-text em'), strike: texts('.rich-text s'), heading: texts('.rich-text h4'),
          code: texts('.rich-text pre.rt-code'), bullets: scope.querySelectorAll('.rt-list li').length, cells: texts('.rt-table td'),
          reply: texts('.rt-reply'), links: [...scope.querySelectorAll('.rich-text a')].map(a => [a.getAttribute('href'), a.rel]),
          html: scope.querySelectorAll('b').length, raw: /\*\*|~~|```|\|---/.test(scope.textContent) };
      });
      assert.deepEqual(view.heading, ['Synthetic status']);
      for (const word of ['Synthetic WhatsApp summary', 'Bold item', 'build', 'green']) assert.ok(view.strong.includes(word), word);
      assert.deepEqual(view.em, ['italic']); assert.deepEqual(view.strike, ['strike', 'red']);
      assert.match(view.code[0], /^cargo test --offline/);
      assert.equal(view.bullets, 6); assert.ok(view.cells.includes('rust-v2'));
      assert.match(view.reply[0], /^Replying to Orkestr message from 15:23/);
      assert.deepEqual(view.links[0], ['https://example.invalid/runbook', 'noopener noreferrer nofollow']);
      assert.equal(view.html, 0, 'message markup is never parsed as HTML');
      assert.equal(view.raw, false, 'no literal Markdown markers remain');
      // A V1 answer says it is the final answer; owner and member messages carry no mark.
      assert.deepEqual(await page.$$eval('.v1-thread .chat-messages article', n => n.map(a => [a.dataset.messageKind, a.querySelector('.message-kind')?.textContent ?? ''])),
        [['', ''], ['', ''], ['final', 'Final']]);
      // Every message, and each code block, has its own Copy button.
      await page.evaluate(() => {
        window.__copied = [];
        Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async text => { window.__copied.push(text); } } });
      });
      assert.equal(await page.$$eval('.v1-thread .chat-messages > li .message-copy .copy-button', n => n.length), 3);
      await page.click('.v1-thread .rt-code-block .copy-button');
      await page.waitForFunction(() => document.querySelector('.v1-thread .rt-code-block .copy-button')?.dataset.copyState === 'copied');
      let copied = await page.evaluate(() => window.__copied);
      assert.match(copied[0], /^cargo test --offline --locked -p orkestr-v2-ui/, 'a code block copies its own text');
      assert.ok(!copied[0].includes('```') && !copied[0].includes('Synthetic status'), 'no fences, nothing outside the block');
      assert.equal(await page.$eval('.v1-thread .rt-code-block .copy-button', b => b.textContent.trim()), 'Copied');
      // From the keyboard: focus a message's Copy button and press Enter. It
      // copies the message's original text.
      await page.focus('.v1-thread .chat-messages > li:first-child .message-copy .copy-button');
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => window.__copied.length === 2);
      copied = await page.evaluate(() => window.__copied);
      assert.match(copied[1], /Which check was this\? <b>not html<\/b>$/);
      // Without the Clipboard API (a plain-http host) the fallback still copies.
      await page.evaluate(() => {
        Object.defineProperty(navigator, 'clipboard', { configurable: true, value: undefined });
        document.execCommand = command => { window.__copied.push(`fallback:${document.querySelector('textarea[aria-hidden=true]')?.value}`); return command === 'copy'; };
      });
      await page.click('.v1-thread .chat-messages > li:last-child .message-copy .copy-button');
      await page.waitForFunction(() => window.__copied.length === 3);
      assert.match((await page.evaluate(() => window.__copied))[2], /^fallback:## Synthetic status/);
      assert.equal(await page.$('textarea[aria-hidden=true]'), null, 'the fallback leaves nothing behind');
      await screenshot(label, 'message-formatting');
      await noHorizontalScroll();
    }],
    ['files-panel', async label => {
      // ORK-809: one Files place per chat. The header's Files opens a panel
      // docked beside the chat on a wide pane and a full-height sheet on the
      // phone; the chat (and a connected folder) stays mounted underneath.
      await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.waitForSelector('#composer');
      const panel = () => page.evaluate(() => {
        const aside = document.querySelector('.files-drawer');
        return { shown: !!aside && getComputedStyle(aside).display !== 'none', hash: location.hash,
          toggle: !!document.querySelector('.files-drawer-toggle'), inTranscript: !!document.querySelector('.conversation-scroll .files-section'),
          current: [...document.querySelectorAll('nav[aria-label="Conversation"] button[aria-current=page]')].map(b => b.textContent.trim()),
          sections: aside ? [...aside.querySelectorAll('.files-section h3, .files-more-toggle, .files-private-toggle')].map(n => n.textContent.trim()) : [],
          machinery: /held input|work slot|work window|Latest 100 saved inputs|not supported yet|Thread files/i.test(aside?.innerText ?? '') };
      });
      let view = await panel();
      assert.deepEqual([view.shown, view.toggle, view.inTranscript], [false, false, false], 'closed, no separate composer toggle, nothing in the transcript');
      assert.ok(!(await page.evaluate(() => document.body.textContent)).includes('Result accepted'), 'no acceptance jargon');
      await screenshot(label, 'chat-files-closed');
      await page.click('#conversation-tab-files');
      await page.waitForFunction(() => getComputedStyle(document.querySelector('.files-drawer')).display !== 'none');
      view = await panel();
      assert.equal(view.hash, `#conversation/${A}/files`);
      assert.deepEqual(view.current, ['Files']);
      // 2026-11-26: the owner's own folder first, then this chat's files; the
      // server folder and the private copies wait under More.
      assert.deepEqual(view.sections, ['Your folder', 'In this chat', 'More', 'Server folder', 'Private copies']);
      assert.equal(view.machinery, false, 'no held inputs, work slots, work window or internal names in Files');
      await page.waitForFunction(() => document.activeElement?.classList.contains('files-drawer-close'));
      // In this chat: the files the owner sent in this chat, newest first, each named and downloadable.
      await page.waitForFunction(() => document.querySelectorAll('.files-drawer .chat-files .message-file-card').length >= 2, { timeout: 15000 });
      const cards = await page.$$eval('.files-drawer .chat-files .message-file-card', nodes => nodes.map(n => ({
        from: n.querySelector('.message-file-from')?.textContent, name: n.querySelector('strong')?.textContent,
        download: [...n.querySelectorAll('button')].some(b => b.textContent === 'Download') })));
      const pixel = cards.findIndex(c => c.name === 'orkestr-v2-synthetic-pixel.png');
      assert.ok(pixel > 0, `the picture is listed, after the newer text files: ${JSON.stringify(cards.map(c => c.name))}`);
      assert.ok(cards.every(c => c.from === 'You' && c.download), 'each names its sender and offers Download');
      // Geometry: docked beside the chat (desktop), or a full-height sheet (phone).
      const box = selector => page.$eval(selector, n => { const r = n.getBoundingClientRect(); return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width }; });
      const [aside, pane, transcript, composer] = [await box('.files-drawer'), await box('.conversation-pane'), await box('.conversation-scroll'), await box('.composer-dock')];
      if (label === 'phone') {
        assert.ok(Math.abs(aside.top - pane.top) <= 1 && Math.abs(aside.bottom - pane.bottom) <= 1, `full height: ${JSON.stringify([aside, pane])}`);
        assert.ok(aside.width >= pane.width - 1, 'full width on the phone');
      } else {
        assert.ok(transcript.right <= aside.left + 1 && composer.right <= aside.left + 1, `docked beside the chat: ${JSON.stringify([aside, transcript, composer])}`);
        assert.ok(Math.abs(aside.right - pane.right) <= 1 && aside.width >= 280, 'at the pane edge, readable');
      }
      await screenshot(label, 'chat-files-open');
      await noHorizontalScroll();
      // Server folder, under More: the folder this chat's agent works in,
      // read-only. Chat A works in the shared default folder: the panel says so
      // and lists every chat's files there only when asked.
      assert.equal(await page.$eval('.files-more', n => n.open), false, 'More starts collapsed');
      await page.click('.files-more-toggle');
      await page.waitForFunction(() => document.querySelector('.files-drawer .workspace-show-shared')?.offsetParent);
      assert.equal(await page.$$eval('.files-drawer .workspace-entry', n => n.length), 0, 'the shared workspace is not listed unasked');
      await page.click('.files-drawer .workspace-show-shared');
      await page.waitForFunction(() => document.querySelectorAll('.files-drawer .workspace-entry').length === 4, { timeout: 15000 });
      const folder = await page.evaluate(() => ({
        root: document.querySelector('.workspace-root')?.textContent, kind: document.querySelector('.workspace-root')?.dataset.rootKind,
        note: document.querySelector('.workspace-shared-note')?.textContent ?? '',
        rows: [...document.querySelectorAll('.workspace-entry')].map(n => [n.dataset.kind, n.querySelector('.workspace-entry-name').textContent, n.querySelector('button').disabled]),
        hidden: document.querySelector('.workspace-hidden')?.textContent }));
      assert.deepEqual([folder.root, folder.kind], ['Shared default workspace', 'shared_default']);
      assert.match(folder.note, /Not this chat's own folder/);
      assert.deepEqual(folder.rows, [['dir', 'docs', false], ['file', 'chart.png', false], ['file', 'report.md', false], ['link', 'escape', true]],
        'folders first, newest first; a link outside the folder does not open');
      assert.equal(folder.hidden, '2 protected items hidden (keys, tokens, credentials).');
      // A folder opens in place and a breadcrumb leads back; a file previews with Download.
      await page.click('.workspace-entry[data-kind=dir] button');
      await page.waitForFunction(() => document.querySelector('.workspace-crumbs [aria-current=page]')?.textContent === 'docs');
      await page.click('.workspace-entry button');
      await page.waitForFunction(() => document.querySelector('.workspace-preview-text')?.textContent.includes('Synthetic plan'));
      assert.match(await page.$eval('.workspace-download', a => a.getAttribute('href')), /\/workspace\/file\?path=docs%2Fplan\.md$/);
      await screenshot(label, 'chat-folder-preview');
      await page.click('button.workspace-crumb');
      await page.waitForFunction(() => document.querySelectorAll('.files-drawer .workspace-entry').length === 4 && !document.querySelector('.workspace-preview'));
      await page.click('.workspace-entry:nth-child(2) button');
      await page.waitForFunction(() => { const img = document.querySelector('.workspace-preview-image'); return img?.complete && img.naturalWidth === 1; }, { timeout: 15000 });
      await noHorizontalScroll();
      // Private copies, also under More, stay collapsed until asked for.
      assert.equal(await page.$('.files-drawer [aria-label="Thread files"]'), null);
      await page.click('.files-private-toggle');
      await page.waitForSelector('.files-drawer [aria-label="Thread files"]');
      assert.equal(await page.$eval('.files-private-toggle', n => n.getAttribute('aria-expanded')), 'true');
      await page.click('.files-private-toggle');
      await page.waitForFunction(() => !document.querySelector('.files-drawer [aria-label="Thread files"]'));
      // The drawer header stays sticky as the expanded section scrolls.
      await page.$eval('.files-more-toggle', toggle => toggle.scrollIntoView({ block: 'center' }));
      await page.click('.files-more-toggle');
      // Escape closes Files, back to Chat with focus on the Files destination.
      await page.keyboard.press('Escape');
      await page.waitForFunction(() => getComputedStyle(document.querySelector('.files-drawer')).display === 'none');
      await page.waitForFunction(() => document.activeElement?.id === 'conversation-tab-files');
      assert.equal(await page.evaluate(() => location.hash), `#conversation/${A}`);
      // The Files URL reopens it after a reload; Close returns to Chat.
      await page.goto(`${origin}/#conversation/${A}/files`, { waitUntil: 'domcontentloaded' });
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.waitForFunction(() => { const a = document.querySelector('.files-drawer'); return a && getComputedStyle(a).display !== 'none'; }, { timeout: 15000 });
      await page.click('.files-drawer-close');
      await page.waitForFunction(() => getComputedStyle(document.querySelector('.files-drawer')).display === 'none');
      assert.equal(await page.evaluate(() => location.hash), `#conversation/${A}`);
    }],
    ['readable-column', async label => {
      await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
      await page.reload({ waitUntil: 'domcontentloaded' });
      await readableColumn({ page, label, screenshot });
    }],
    ['run-state', label => runStates({ page, state, conversation: A, label, screenshot })],
    ['unavailable-files', label => unavailableFiles({ page, state, conversation: A, label, screenshot })],
    ['message-menu', label => messageMenu({ page, label, screenshot })],
    ['every-answer-inline', async label => {
      // 25 accepted answers span two pages; all show inline, newest included,
      // as plain messages without paging or acceptance wording.
      await page.goto(`${origin}/#conversation/${C}`, { waitUntil: 'domcontentloaded' });
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.waitForFunction(() => [...document.querySelectorAll('.chat-messages .assistant-message')].some(li => li.textContent.includes('Synthetic answer 25')), { timeout: 20000 });
      const view = await page.evaluate(() => ({
        answers: [...document.querySelectorAll('.chat-messages .assistant-message .accepted-output')].map(n => n.textContent.trim()),
        text: document.querySelector('.conversation-pane').innerText }));
      assert.equal(view.answers.length, 25, 'every accepted answer is inline');
      assert.equal(view.answers[0], 'Synthetic answer 1');
      assert.equal(view.answers.at(-1), 'Synthetic answer 25', 'in order, newest last');
      for (const jargon of ['Reply history pages', 'Accepted reply', 'Reply details', 'Provider output', 'review before accepting', 'Result accepted'])
        assert.ok(!view.text.includes(jargon), `no "${jargon}" in the chat`);
      await page.waitForFunction(() => {
        const el = document.querySelector('.conversation-pane > .conversation-scroll');
        return el.scrollHeight - el.scrollTop - el.clientHeight <= 72;
      });
      await screenshot(label, 'every-answer-inline');
      await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
      await page.reload({ waitUntil: 'domcontentloaded' });
    }],
    ['answer-loading', label => answerLoading({ page, state, origin, conversation: C, returnConversation: A, screenshot, label })],
    ['silent-replies', label => silentReplies({ page, state, origin, conversation: C, returnConversation: A, worker: V1_WORKER, screenshot, label })],
    ['agent-reply-attachment', label => agentAttachments({ page, state, origin, conversation: C, returnConversation: A, screenshot, label })],
    ['message-revisions', label => messageRevisions({ page, state, origin, conversation: B, returnConversation: A, screenshot, label })],
    ['message-retries', label => messageRetries({ page, state, origin, conversation: B, returnConversation: A, screenshot, label })],
    ['live-answer-handover', label => liveAnswer({ page, state, origin, conversation: B, returnConversation: A, screenshot, label })],
    ['live-catch-up', async label => {
      await page.waitForSelector('#composer');
      await page.waitForFunction(() => document.querySelectorAll('.chat-messages .user-message').length > 0);
      // The synthetic stream only sends keep-alives. A message written while it
      // is quiet still shows once the stream is woken (Retry, focus, tab shown).
      const text = `Written while the stream was quiet (${label})`;
      state.messages[A].push({ message_id: `00000000-0000-4000-8000-0000000009${label === 'phone' ? '02' : '01'}`, sequence: state.messages[A].length + 1, actor_kind: 'owner', text });
      await page.evaluate(() => window.dispatchEvent(new Event('orkestr-stream-retry')));
      await page.waitForFunction(t => [...document.querySelectorAll('.chat-messages .user-message')].some(li => li.textContent.includes(t)), { timeout: 8000 }, text);
      // The newest message is in view.
      await page.waitForFunction(() => {
        const el = document.querySelector('.conversation-pane > .conversation-scroll');
        return el.scrollHeight - el.scrollTop - el.clientHeight <= 72;
      });
      assert.equal(await page.$('.connection-bar'), null, 'no reconnect bar while connected');
    }],
  ];
}
