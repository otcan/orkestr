import assert from 'node:assert/strict';
import { A, C } from './headless-workspace-mock.mjs';
import { providerHandoff } from './headless-provider-handoff.mjs';
import { virtualDesksAndAccountSettings } from './headless-virtual-desks-settings.mjs';
import { credentialsPage } from './headless-credentials.mjs';
import { sitesPage } from './headless-sites.mjs';
import { appsPage } from './headless-apps.mjs';
import { providerSignIn } from './headless-provider-sign-in.mjs';
import { chatModelSettings } from './headless-chat-settings.mjs';

export function controlsScenarios({ page, state, origin, text, waitText, clickText, openDrawer, rowText, choose, screenshot, clickWithin, noHorizontalScroll, until, composerValue, replyTo }) {
  return [
    ['live-map', async () => {
      await clickText('Live map');
      await waitText('Busy synthetic group');
      await waitText('Synthetic running agent');
      await waitText('Delegated to V2');
      await waitText('Research notes');
      const body = () => page.evaluate(() => document.querySelector('.live-map').textContent);
      assert.ok(!(await body()).includes('Quiet synthetic group'), 'Active only hides idle views');
      assert.ok(!(await body()).includes('Synthetic finished agent'), 'Active only hides finished agents');
      await noHorizontalScroll();
      await clickText('All');
      await waitText('Quiet synthetic group');
      await page.evaluate(() => document.querySelectorAll('.live-view details').forEach(d => { d.open = true; }));
      await waitText('Synthetic finished agent');
      await noHorizontalScroll();
      await clickText('Chat');
      await page.waitForSelector('#composer');
    }],
    ['sidebar', async label => {
      await openDrawer(label);
      await page.waitForFunction(() => document.querySelectorAll('.conversation-row').length >= 4, { timeout: 20000 });
      // Newest activity first: the V1 group carries its worker's newer activity.
      const order = await page.$$eval('.conversation-row[data-depth="0"] .conversation-name', n => n.map(x => x.textContent));
      assert.deepEqual(order, ['Synthetic group', 'Research notes', 'Assistant', 'Queued errands']);
      assert.equal(await rowText('Synthetic group', '.choice-time'), '1m');
      assert.equal(await rowText('Assistant', '.choice-time'), '1d');
      // The channel is a small labelled icon, not a row of text badges.
      assert.equal(await page.$('.conversation-sidebar .source-badge, .conversation-sidebar .choice-badges'), null);
      assert.equal(await page.$eval('.conversation-row[data-source=v1] .channel-icon', n => n.getAttribute('aria-label')), 'On V1 · coordinator attached');
      assert.equal(await page.$$eval('.conversation-row[data-source=v2] .channel-icon', n => n.length), 0, 'native chats need no channel icon');
      assert.match(await rowText('Synthetic group', '.group-toggle'), /^1 ▸$/);
      // A parent with sub-chats stays aligned with every other top-level chat:
      // nothing indents it under the chat above.
      // V1 chats show their Orkestr icon from V1; native chats keep initials.
      await page.waitForFunction(() => [...document.querySelectorAll('.conversation-row[data-source=v1] img.avatar-icon')].every(i => i.complete && i.naturalWidth > 0)
        && document.querySelectorAll('.conversation-row[data-source=v1] img.avatar-icon').length >= 1);
      assert.match(await page.$eval('.conversation-row[data-source=v1] img.avatar-icon', i => i.getAttribute('src')), /^\/api\/v2\/thread-icons\/synthetic-group$/);
      assert.equal(await page.$$eval('.conversation-row[data-source=v2] img.avatar-icon', n => n.length), 0);
      const lefts = await page.$$eval('.conversation-row[data-depth="0"] .avatar', n => [...new Set(n.map(a => Math.round(a.getBoundingClientRect().left)))]);
      assert.equal(lefts.length, 1, `top-level avatars misaligned: ${lefts}`);
      assert.equal(await rowText('Research notes', '.work-state'), 'thinking… · 1 worker');
      assert.equal(await rowText('Research notes', '.choice-preview'), 'You: Synthetic research question', 'the preview stays beside the work state');
      // Unread replies until viewed; the open conversation (from Projects) is read.
      assert.equal(await rowText('Synthetic group', '.unread-badge'), '1');
      assert.equal(await rowText('Assistant', '.unread-badge'), null, 'Viewed at load');
      assert.equal(await rowText('Queued errands', '.unread-badge'), null, 'Open conversation');
      assert.equal(await rowText('Assistant', '.choice-preview'), 'Synthetic assistant answer');
      for (const id of [A, C]) assert.ok(state.marks.some(m => m.key === `v2:${id}`), 'Opening marks read on the server');
      // Sub-chats are collapsed under the parent until expanded.
      assert.equal(await page.$$eval('.conversation-row[data-depth="1"]', n => n.length), 0);
      await page.evaluate(() => [...document.querySelectorAll('.group-toggle')][0].click());
      await page.waitForFunction(() => document.querySelector('.conversation-row[data-depth="1"] .conversation-name')?.textContent === 'Synthetic group / Worker 1');
      await screenshot(label, 'sidebar');
      // The header shows live activity of the open conversation.
      await choose('Research notes');
      await page.waitForFunction(() => document.querySelector('.heading-activity')?.textContent === 'thinking… · 1 worker');
      // A linked V1 chat opens read-only with its recent history and badge.
      await openDrawer(label);
      await choose('Synthetic group');
      await page.waitForSelector('.v1-banner');
      await page.waitForSelector('.conversation-heading > img.avatar-icon');
      // V1 messages carry their time and the receipts V1 recorded.
      await page.waitForFunction(() => [...document.querySelectorAll('.v1-thread .chat-messages li')].some(l => l.textContent.includes('Synthetic coordinator reply') && l.querySelector('.message-time')));
      const v1reply = await page.evaluate(() => {
        const li = [...document.querySelectorAll('.v1-thread .chat-messages li')].find(l => l.textContent.includes('Synthetic coordinator reply'));
        const b = li.querySelector('.message-time'); b.click(); return { text: b.textContent, title: b.title };
      });
      assert.equal(v1reply.text, '1 Jul 2025, 16:42 ✓');
      assert.match(v1reply.title, /Tue 1 Jul 2025, 16:42:05 CEST\n✓ Sent to WhatsApp · Tue 1 Jul 2025, 16:42:09 CEST/);
      await page.waitForFunction(() => /✓ Sent to WhatsApp · 1 Jul 2025, 16:42/.test(document.querySelector('.v1-thread .message-time-details')?.textContent ?? ''));
      const v1owner = await page.evaluate(() => [...document.querySelectorAll('.v1-thread .chat-messages li')].find(l => l.textContent.includes('Synthetic owner question on V1')).querySelector('.receipt-mark') !== null);
      assert.equal(v1owner, false, 'owner messages carry no delivery mark');
      await page.waitForFunction(() => document.querySelectorAll('.v1-thread .chat-messages > li').length === 3);
      assert.match(await text('.v1-thread .chat-messages'), /Synthetic member note/);
      assert.equal(await page.$('#composer'), null, 'Linked V1 chats have no V2 composer');
      assert.match(await text('.heading-meta'), /On V1 · coordinator attached/);
      // Owner input into the V1 thread: an unknown first outcome is retried
      // with the same key, and V1 admits the message exactly once.
      await page.waitForSelector('#v1-composer');
      await page.type('#v1-composer', 'Synthetic owner note to V1');
      await clickText('Send');
      assert.equal(await composerValue('#v1-composer'), '', 'Text leaves the composer at once');
      // The unknown first outcome retries by itself with the same key.
      await until(() => state.v1Posts.length >= 2, 'automatic V1 retry');
      await screenshot(label, 'v1-chat-retry');
      assert.equal(state.v1Inputs.length, 1, 'Exactly one V1 input');
      assert.equal(state.v1Posts.length, 2);
      assert.equal(state.v1Posts[0].client_message_id, state.v1Posts[1].client_message_id, 'Retry reuses the key');
      assert.deepEqual({ ...state.v1Posts[0], client_message_id: 'k' },
        { thread: 'synthetic-group', client_message_id: 'k', text: 'Synthetic owner note to V1' });
      // V1 works on it (typing…), then the coordinator's reply appears live.
      await page.waitForSelector('.v1-typing');
      await screenshot(label, 'v1-chat-typing');
      await waitText('Synthetic coordinator answer', 20000);
      await page.waitForFunction(() => !document.querySelector('.v1-typing'));
      assert.equal(await page.evaluate(() => [...document.querySelectorAll('.v1-thread .chat-messages strong')].at(-1).textContent), 'Coordinator');
      await screenshot(label, 'v1-chat');
      // Attach to the V1 chat: V1 upload ids travel with the input; Enter sends.
      const [v1chooser] = await Promise.all([page.waitForFileChooser(), page.click('.v1-composer .tool-button')]);
      await v1chooser.accept(['/tmp/orkestr-v2-synthetic-pixel.png']);
      await page.waitForSelector('.v1-composer .attachment-chip');
      await page.focus('#v1-composer');
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => !document.querySelector('.v1-composer .attachment-chip'));
      const v1post = state.v1Posts.at(-1);
      assert.equal(v1post.text, 'Attached: orkestr-v2-synthetic-pixel.png');
      assert.equal(v1post.attachment_ids.length, 1);
      assert.equal(state.uploads.at(-1).target, 'v1:synthetic-group');
      // Reply in the V1 chat: V1 gets the quote as the relay's reply line.
      await replyTo(label, '.v1-thread .chat-messages > li', 'Synthetic coordinator answer');
      await page.waitForFunction(() => document.querySelector('.v1-thread .composer-quote')?.textContent.includes('Replying to Orkestr'));
      await page.focus('#v1-composer');
      await page.keyboard.type('Synthetic V1 reply');
      await page.keyboard.press('Enter');
      await until(() => state.v1Inputs.some(x => x.text.endsWith('Synthetic V1 reply')), 'V1 reply admitted');
      const v1quoted = state.v1Posts.at(-1);
      assert.equal(v1quoted.text, '[Replying to Orkestr message: "Synthetic coordinator answer"]\n\nSynthetic V1 reply');
      assert.equal(v1quoted.reply_to, undefined, 'V1 receives the line only');
      await page.waitForFunction(() => [...document.querySelectorAll('.v1-thread .chat-messages > li')].some(li =>
        li.querySelector('.reply-quote')?.textContent.includes('Synthetic coordinator answer') && li.querySelector('.rich-text')?.textContent.trim() === 'Synthetic V1 reply'), { timeout: 20000 });
      await screenshot(label, 'v1-reply');
      await noHorizontalScroll();
      // Back to a native conversation.
      await openDrawer(label);
      await choose('Assistant');
      await page.waitForSelector('#composer');
      await screenshot(label, 'chat');
    }],
    ['new-whatsapp-chat', async label => {
      await openDrawer(label);
      await clickText('New WhatsApp chat');
      await page.waitForSelector('#whatsapp-chat-name');
      assert.match(await text('.new-whatsapp-chat'), /your 2 WhatsApp number/);
      await page.type('#whatsapp-chat-name', 'Synthetic WhatsApp chat');
      await page.select('#whatsapp-chat-effort', 'high');
      await page.type('#whatsapp-chat-model', 'gpt-6.2-sol');
      await page.type('#whatsapp-chat-workspace', '/srv/synthetic');
      await screenshot(label, 'new-whatsapp-chat');
      await clickText('Create WhatsApp chat');
      // The first attempt stops at the adapter; Retry continues the same request.
      await waitText('Retry continues from there');
      await screenshot(label, 'new-whatsapp-chat-stopped');
      await clickText('Retry');
      await page.waitForFunction(() => document.querySelector('.heading-title h2')?.textContent === 'Synthetic WhatsApp chat', { timeout: 20000 });
      assert.equal(state.chatPosts.length, 2);
      assert.equal(state.chatPosts[0].client_request_id, state.chatPosts[1].client_request_id, 'Retry keeps the request id');
      assert.deepEqual({ ...state.chatPosts[0], client_request_id: 'k' }, { client_request_id: 'k', name: 'Synthetic WhatsApp chat',
        provider: 'codex', model: 'gpt-6.2-sol', reasoning_effort: 'high', workspace: '/srv/synthetic' });
      await page.waitForSelector('#composer');
      await noHorizontalScroll();
    }],
    ['single-agent-settings', async label => {
      const originalSettings = state.settings;
      state.settings = { ...originalSettings, model: null, default_model: 'gpt-6.2-sol' };
      const requestStart = state.requests.length;
      await openDrawer(label);
      await choose('Assistant');
      await page.waitForFunction(() => document.querySelector('.heading-models')?.textContent === 'gpt-6.2-sol (default) · medium');
      const wraps = await page.$eval('.heading-models', button => {
        button.style.maxWidth = '3.2rem';
        const lineHeight = parseFloat(getComputedStyle(button).lineHeight);
        const visible = button.clientHeight > lineHeight && button.scrollWidth === button.clientWidth;
        button.style.removeProperty('max-width');
        return visible;
      });
      assert.ok(wraps, 'the versioned model label wraps in a narrow heading');
      await page.$eval('.heading-models', button => button.click());
      await page.click('.chat-settings-advanced > summary');
      await page.waitForSelector('.model-summary[aria-label="Model"]');
      assert.doesNotMatch(await text('.model-summary'), /Deep|Fast/);
      assert.equal(await page.$('#fast-model'), null);
      assert.equal(state.requests.slice(requestStart).some(request => request.includes('/fast/settings')), false);
      state.settings = originalSettings;
    }],
    ['chat-model-and-lean-layout', () => chatModelSettings({ page, state, origin })],
    ['chat-settings', async label => {
      state.fastConversation = A;
      await openDrawer(label);
      await choose('Assistant');
      await page.waitForSelector('#composer');
      await virtualDesksAndAccountSettings({page,state,conversation:A,clickText,clickWithin,waitText,screenshot,label});
      // Provider sign-in is shared by the whole server, so it is in Orkestr settings (ORK-789).
      await page.$eval('.global-settings', b => b.click());
      await page.waitForSelector('.orkestr-settings .provider-sign-in');
      await providerSignIn({page,state,clickWithin,waitText,screenshot,label});
      await clickText('Back to chat');
      await page.waitForFunction(() => [...document.querySelectorAll('.conversation-nav button')].some(b => b.textContent.trim() === 'Chat settings'), {timeout:15000});
      // The heading names the chat's model and opens chat settings; a stored Fast configuration adds nothing.
      await page.waitForFunction(() => document.querySelector('.heading-models')?.textContent === 'synthetic-model · medium', {timeout:15000});
      assert.match(await page.$eval('.heading-models', n => n.title), /^codex, model synthetic-model, reasoning effort medium\./);
      await page.$eval('.heading-models', b => b.click());
      await page.waitForSelector('#settings-model');
      assert.equal(new URL(page.url()).hash, `#conversation/${A}/settings`);
      assert.equal(await page.$eval('#settings-model', n => n.value), 'synthetic-model');
      await page.click('.chat-settings-advanced > summary');
      await page.waitForSelector('.model-summary[aria-label="Model"]');
      const facts = () => page.$eval('.model-summary[aria-label="Model"]', n => [...n.querySelectorAll('dd')].map(d => d.textContent));
      assert.deepEqual(await facts(), ['codex', 'synthetic-model', 'medium', 'not reported yet']);
      assert.equal(await page.$('#fast-model'), null);
      await page.select('#settings-effort', 'high');
      await page.$eval('#settings-prefix', n => { n.value = ''; });
      await page.type('#settings-prefix', 'synthetic-new:');
      // Auto-accept (V1) is the default; review before accepting is an opt-in.
      await waitText('Review replies before accepting');
      await clickText('Save thread settings');
      await waitText('Saved (revision 3)');
      assert.deepEqual(state.settingsPuts.at(-1), { expected_revision: 2, provider: 'codex', model: 'synthetic-model', reasoning_effort: 'high',
        honor_no_reply: true, reply_prefix: 'synthetic-new:', reply_footer: null, review_before_accepting: false });
      // The model summary follows the saved effort; there is no Fast form.
      await page.waitForFunction(() => document.querySelector('.model-summary[aria-label="Model"]')?.textContent.includes('high'), {timeout:15000});
      assert.equal(await page.$('#fast-model'), null);
      assert.equal(state.fastSettingsPuts.length, 0);
      // Desktops of the chat: binding and current lease.
      await waitText('synthetic-desk');
      await clickWithin('[aria-label="Available desktops"]', 'Open desktop');
      await page.waitForSelector('[aria-label="Available desktops"] a[target="_blank"]');
      assert.equal(await page.$eval('[aria-label="Available desktops"] a', a => a.href),
        'https://desktop.example.test/desktop-share/synthetic?key=fixture');
      assert.equal(await page.$eval('[aria-label="Available desktops"] a', a => a.rel), 'noopener noreferrer');
      await waitText('The desktop may ask you to approve a viewing challenge.');
      assert.equal(await page.$eval('#desktop-thread', n => n.value), 'synthetic-thread');
      await page.type('#desktop-slugs', ', other-desk');
      await clickText('Save desktops');
      await waitText('Desktops saved (revision 2)');
      assert.deepEqual(state.bindingPuts.at(-1).desktop_slugs, ['synthetic-desk', 'other-desk']);
      await page.waitForFunction(() => document.querySelectorAll('[aria-label="Available desktops"] a').length === 0);
      await waitText('other-desk');
      await screenshot(label, 'chat-settings');
      await noHorizontalScroll();
      // Timers of the chat are listed; Details opens one in place.
      await clickText('Schedules');
      await waitText('Synthetic morning brief');
      // Calendar timer: rule in plain words, next run, last result, silent-run count.
      await waitText('Hourly at :00, Mon\u2013Fri, 08:00\u201319:00 Europe/Berlin');
      await waitText('Wed 21 Oct 14:00 CEST');
      await waitText('Silent: no news');
      await waitText('4 silent runs since the last message');
      await waitText('Silent unless new');
      await waitText('Recent digests (1)');
      await screenshot(label, 'timers');
      await noHorizontalScroll();
      // Details opens the timer in its own card (not in a closed section) with
      // schedule, next run and instruction text, and closes again.
      await clickWithin('.timer-card', 'Details');
      await waitText('Synthetic timer instruction: read the synthetic runbook.');
      await waitText('Next scheduled time:');
      await page.waitForFunction(() => {
        const panel = document.querySelector('.timer-card section[aria-label="Timer details"]');
        const text = document.querySelector('.timer-card .timer-instruction');
        return panel && text && !panel.closest('details:not([open])') && !text.closest('details:not([open])') &&
          panel.getBoundingClientRect().height > 0 && text.getBoundingClientRect().height > 0;
      });
      await screenshot(label, 'timer-details');
      await noHorizontalScroll();
      await clickWithin('.timer-card', 'Hide details');
      await page.waitForFunction(() => !document.querySelector('[aria-label="Timer details"]'));
      // Instruction edits read the exact timer on demand and update it in place.
      const writesBeforeEdit = state.timerCalls.length;
      await clickWithin('.timer-card', 'Edit');
      await page.waitForSelector('form[aria-label="Edit timer"] #timer-text');
      assert.ok((await page.$eval('#timer-text', node => node.value)).startsWith('Synthetic timer instruction:'));
      assert.equal(state.timerCalls.length, writesBeforeEdit, 'opening the editor is read-only');
      await page.$eval('#timer-text', node => { node.value = ''; });
      await page.type('#timer-text', 'Check only the revised synthetic result.');
      await clickText('Save changes');
      await page.waitForFunction(() => !document.querySelector('form[aria-label="Edit timer"]'));
      const edited = state.timerCalls.filter(call => call.route === ':id/schedule').at(-1);
      assert.equal(edited.text, 'Check only the revised synthetic result.');
      assert.equal(edited.expected_revision, 2);
      assert.ok(!('namespace' in edited) && !('generation' in edited), 'reuse the timer and its authority');
      assert.equal(state.timerCalls.filter(call => call.route === 'calendar').length, 0, 'editing creates no timer');
      // Pause the timer for an hour, see it paused, resume it.
      await page.evaluate(() => [...document.querySelectorAll('.timer-card summary')].find(n => n.textContent.startsWith('Pause Synthetic triage')).click());
      await clickWithin('.timer-card', '1 hour');
      await page.waitForFunction(() => document.body.textContent.includes('Paused until Thu 22 Oct 09:00 CEST'));
      const pause = state.timerCalls.find(c => c.route === ':id/pause');
      assert.ok(Number.isSafeInteger(pause.until_ms) && pause.until_ms > Date.now(), 'pause until a future instant');
      assert.deepEqual(Object.keys(pause).sort(), ['method', 'route', 'until_ms'], 'only the end of the pause is sent');
      await clickWithin('.timer-card', 'Resume');
      await page.waitForFunction(() => !document.body.textContent.includes('Paused until'));
      assert.equal(state.timerCalls.filter(c => c.route === ':id/pause').at(-1).until_ms, null);
      // Whole-chat pause and resume.
      await page.evaluate(() => [...document.querySelectorAll('.timer-chatbar summary')][0].click());
      await clickWithin('.timer-chatbar', 'Until I resume');
      await waitText('Timers in this chat are paused');
      await clickText('Resume all');
      await page.waitForFunction(() => !document.body.textContent.includes('Timers in this chat are paused'));
      assert.deepEqual(state.timerCalls.filter(c => c.scope === 'chat').map(c => c.until_ms), [4102444800000, null]);
      // Editor: live plain-words preview, next runs from the server, nothing sent until saved.
      await clickText('New timer');
      await page.waitForSelector('#timer-name');
      await page.type('#timer-name', 'Evening check');
      await page.$eval('#timer-start', n => { n.value = ''; });
      await page.type('#timer-start', '09:00');
      await page.$eval('#timer-end', n => { n.value = ''; });
      await page.type('#timer-end', '20:00');
      await waitText('Hourly at :00, Mon\u2013Fri, 09:00\u201320:00 Europe/Berlin');
      await clickText('Show next runs');
      await waitText('Wed 21 Oct 15:00 CEST');
      await page.type('#timer-text', 'Look for news');
      await screenshot(label, 'timer-editor');
      await noHorizontalScroll();
      await clickText('Create and start');
      await page.waitForFunction(() => document.body.textContent.includes('Saved.'));
      const created = state.timerCalls.find(c => c.route === 'calendar' && c.method === 'POST');
      assert.equal(created.label, 'Evening check');
      assert.equal(created.schedule.start_minute, 540);
      assert.equal(created.schedule.end_minute, 1200);
      assert.equal(created.text, 'Look for news');
      assert.equal(created.policy.silent_mode, 'unless_changed');
      assert.ok(!('next_due_ms' in created) && !('generation' in created), 'no clock or claim from the page');
      await clickText('Chat');
    }],
    ['credentials', label => credentialsPage({ page, state, clickText, waitText, screenshot, label, noHorizontalScroll })],
    ['sites', label => sitesPage({ page, state, label, openDrawer, choose, clickText, waitText, screenshot, noHorizontalScroll })],
    ['apps', label => appsPage({ page, state, label, clickText, waitText, screenshot, noHorizontalScroll })],
    ['provider-handoff', label => providerHandoff({ page, state, label, openDrawer, choose, clickText, waitText, screenshot, noHorizontalScroll })],
    ['v1-manage', async label => {
      await openDrawer(label);
      await choose('Synthetic group');
      await page.waitForSelector('.v1-tabs');
      await page.waitForSelector('#v1-composer');
      await clickWithin('.v1-tabs', 'Settings');
      await page.waitForSelector('#v1-model');
      await page.select('#v1-effort', 'high');
      await clickText('Save model and effort');
      await waitText('Saved in V1.');
      assert.deepEqual(state.v1Calls.find(c => c.area === 'settings' && c.method === 'PUT').input, { model: 'synthetic-model', effort: 'high' });
      await page.click('#v1-participants');
      await page.type('#v1-participants', '10000000001@c.us');
      await clickText('Save WhatsApp options');
      await page.waitForFunction(() => document.querySelectorAll('.settings-status').length >= 2);
      assert.deepEqual(state.v1Calls.find(c => c.area === 'whatsapp' && c.method === 'PUT').input.additional_participant_ids, ['10000000001@c.us']);
      await waitText('synthetic-desk');
      await screenshot(label, 'v1-settings');
      await noHorizontalScroll();
      await page.evaluate(() => [...document.querySelectorAll('.v1-tabs button')].find(b => b.textContent === 'Timers').click());
      await waitText('Synthetic digest');
      await clickText('Pause');
      await page.waitForFunction(() => [...document.querySelectorAll('.v1-timer .source-badge')].some(b => b.textContent === 'paused'));
      await clickText('New timer');
      await page.type('#v1-timer-label', 'Synthetic evening');
      await page.$eval('#v1-timer-time', n => { n.value = ''; });
      await page.type('#v1-timer-time', '19:30');
      await page.type('#v1-timer-prompt', 'Synthetic evening prompt');
      await clickText('Save timer');
      await waitText('Synthetic evening');
      const created = state.v1Calls.find(c => c.area === 'timers' && c.method === 'POST' && !c.timer).input;
      assert.equal(created.time, '19:30'); assert.equal(created.cadence, 'daily'); assert.ok(created.client_request_id);
      await screenshot(label, 'v1-timers');
      await noHorizontalScroll();
      await page.evaluate(() => [...document.querySelectorAll('.v1-tabs button')].find(b => b.textContent === 'Chat').click());
      await page.waitForSelector('#v1-composer');
    }],
  ];
}
