import assert from 'node:assert/strict';
import { A } from './headless-workspace-mock.mjs';
import { trackerScenario } from './headless-tracker.mjs';
import { webQuote } from './headless-web-quote.mjs';

export function chatScenarios({ page, state, text, waitText, clickText, openDrawer, screenshot, clickWithin, until, composerValue, noHorizontalScroll, transcript }) {
  return [
    ['single-agent', async () => {
      await page.waitForSelector('[aria-label="Agent and workers"] .intelligence-summary');
      const summary = await text('.intelligence-summary');
      assert.match(summary, /Agent/);
      assert.match(summary, /Workers/);
      assert.doesNotMatch(summary, /Fast|Deep/);
      assert.equal(await page.$('[aria-label="Fast reply"]'), null);
      assert.equal(await page.$eval('.intelligence-tools', el => [...el.querySelectorAll('summary')]
        .some(s => s.textContent.includes('Fast'))), false);
    }],
    ['tracker-guided', async label => trackerScenario({page,state,conversation:A,label,screenshot})],
    ['composer-tools', async label => {
      await page.waitForSelector('#composer');
      assert.equal(await page.$('.message-files'),null,'plain messages must not show attachment loading placeholders');
      // Enter sends; Shift+Enter inserts a newline; IME composition never sends.
      const posts = () => Object.keys(state.intake).length;
      const before = posts();
      await page.focus('#composer');
      await page.keyboard.type('Synthetic first line');
      await page.keyboard.down('Shift'); await page.keyboard.press('Enter'); await page.keyboard.up('Shift');
      await page.keyboard.type('second line');
      assert.equal(await page.$eval('#composer', n => n.value), 'Synthetic first line\nsecond line');
      assert.equal(posts(), before, 'Shift+Enter does not send');
      await page.$eval('#composer', n => n.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', isComposing: true, bubbles: true, cancelable: true })));
      await new Promise(r => setTimeout(r, 300));
      assert.equal(posts(), before, 'Enter during IME composition does not send');
      // Attach an image through the file picker and paste long text as a file.
      const file = '/tmp/orkestr-v2-synthetic-pixel.png';
      await import('node:fs/promises').then(fs => fs.writeFile(file, Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==', 'base64')));
      state.holdEncryptedAttachment=true;
      const [chooser] = await Promise.all([page.waitForFileChooser(), page.click('.message-composer .tool-button')]);
      await chooser.accept([file]);
      await page.waitForFunction(()=>document.querySelector('.upload-progress-stage')?.textContent.includes('preparing attachment'));
      assert.equal(await page.$eval('.upload-progress progress',p=>p.value),100,'acknowledged transfer is complete');
      assert.match(await text('.upload-progress-bytes'),/100%.*transferred/);
      assert.equal(await page.$('.attachment-chip'),null,'no attachment before the preparation receipt');
      await screenshot(label,'encrypted-upload-progress');
      assert.equal(typeof state.releaseEncryptedAttachment,'function');
      state.holdEncryptedAttachment=false;state.releaseEncryptedAttachment();

      await page.waitForFunction(() => document.querySelector('.attachment-chip .chip-name')?.textContent === 'orkestr-v2-synthetic-pixel.png');
      assert.match(await text('.attachment-limit'), /1 GB per file/);
      await clickText('Paste text');
      // Above the old 16 MiB limit; exercise the real mounted Rust -> JS path.
      const longText = 'ü'.repeat(9 * 1024 * 1024);
      await page.$eval('.paste-panel textarea', (node, value) => {
        node.value = value;
        node.dispatchEvent(new Event('input', {bubbles: true}));
      }, longText);
      // Typed (not pasted) text keeps a small Attach button (ORK-811).
      await clickWithin('.paste-panel', 'Attach');
      await page.waitForFunction(() => document.querySelectorAll('.attachment-chip').length === 2, {timeout: 90000});
      assert.match(await text('.composer-tools'), /pasted-text-\d{14}-[0-9a-f]{8}\.txt/);
      const uploads = state.uploads.filter(u => u.target === A);
      assert.equal(uploads.at(-2).files[0].media_type, 'image/png');
      assert.equal(uploads.at(-1).encrypted, true, 'native pasted text uses ciphertext chunks, not legacy JSON/base64');
      assert.equal(Buffer.from(uploads.at(-1).files[0].content_base64, 'base64').toString(), longText);
      await screenshot(label, 'composer-attachments');
      await page.focus('#composer');
      await page.keyboard.press('Enter');
      await until(() => state.windowPosts.some(w => w.input_request_key === Object.keys(state.intake).at(-1)), 'work request of the sent message');
      assert.equal(posts(), before + 1, 'Enter sends once');
      const sent = state.messages[A].at(-1).text;
      assert.match(sent, /^Synthetic first line\nsecond line\n\n\[File attached in the Orkestr app/);
      assert.match(sent, /orkestr-v2-synthetic-pixel\.png \(image\/png, \d+ bytes.*local file \/synthetic\/attachments\//);
      assert.equal(await page.$$eval('.attachment-chip', n => n.length), 0, 'Sent attachments leave the composer');
      await page.waitForSelector('.message-file-card button');
      const fileCards=await page.$$('.message-file-card');
      assert.equal(fileCards.length,2,'both message attachments expose scoped file controls');
      await fileCards[0].$eval('button',button=>button.click());
      await page.waitForFunction(()=>document.querySelector('.message-file-card strong')?.textContent==='orkestr-v2-synthetic-pixel.png');
      await clickWithin('.message-file-card','Preview');
      await page.waitForSelector('.message-file-card img');
      assert.match(await page.$eval('.message-file-card img',node=>node.src),/^blob:/);
      await clickWithin('.message-file-card','Close preview');
      assert.equal(await page.$('.message-file-card img'),null);
      assert.ok((await text('.message-file-card')).includes('Download'));
      await screenshot(label,'message-file-preview-controls');
      // Oversized ordinary Send takes the encrypted attachment path automatically.
      const oversized='\r\n'+'界'.repeat(10923)+'  \n';
      const uploadsBefore=state.uploads.length;
      await page.$eval('#composer',(node,value)=>{node.value=value;node.dispatchEvent(new Event('input',{bubbles:true}));},oversized);
      // A textarea normalizes CRLF to LF when its value is set, so the text a user
      // actually has in the box (and the upload must carry) is the LF form.
      const typedValue=await page.$eval('#composer',node=>node.value);
      assert.equal(typedValue,oversized.replace(/\r\n/g,'\n'),'browser textarea newline normalization');
      await page.focus('#composer');
      await page.keyboard.press('Enter');
      await until(()=>posts()===before+2,'oversized draft admitted as one message');
      assert.equal(state.uploads.length,uploadsBefore+1,'one encrypted text upload');
      const auto=state.uploads.at(-1);
      assert.equal(auto.encrypted,true,'automatic text attachment never uses plaintext upload');
      assert.equal(Buffer.from(auto.files[0].content_base64,'base64').toString(),typedValue,'full original UTF-8 content and whitespace');
      assert.match(state.messages[A].at(-1).text,/My full message is in the attached text file/);
      assert.ok(Buffer.byteLength(state.messages[A].at(-1).text)<=32768);
      assert.equal(await page.$eval('#composer',node=>node.value),'');

    }],
    ['drop-attachments', async label => {
      // Files dragged onto the conversation highlight it and attach on drop;
      // a pasted image attaches too. Both use the Attach upload.
      await page.waitForSelector('.message-composer .composer-tools[id]');
      const uploads = state.uploads.length;
      await page.evaluate(() => {
        const dt = new DataTransfer();
        dt.items.add(new File(['first synthetic drop'], 'drop-one.txt', { type: 'text/plain' }));
        dt.items.add(new File(['second synthetic drop'], 'drop-two.md', { type: 'text/markdown' }));
        window.__drop = dt;
        document.querySelector('.conversation-pane').dispatchEvent(new DragEvent('dragenter', { dataTransfer: dt, bubbles: true, cancelable: true }));
        document.querySelector('.chat-transcript').dispatchEvent(new DragEvent('dragover', { dataTransfer: dt, bubbles: true, cancelable: true }));
      });
      assert.ok(await page.$('.conversation-pane.drop-active'), 'drop zone is highlighted');
      await screenshot(label, 'drop-highlight');
      await page.evaluate(() => document.querySelector('.chat-transcript').dispatchEvent(new DragEvent('drop', { dataTransfer: window.__drop, bubbles: true, cancelable: true })));
      await page.waitForFunction(() => document.querySelectorAll('.message-composer .attachment-chip').length === 2);
      assert.equal(await page.$('.conversation-pane.drop-active'), null);
      assert.deepEqual(state.uploads.slice(uploads).flatMap(u=>u.files).map(f => [f.filename, f.media_type]), [['drop-one.txt', 'text/plain'], ['drop-two.md', 'text/markdown']]);
      assert.equal(state.uploads.length, uploads + 2, 'one encrypted session per file');
      await page.evaluate(() => {
        const dt = new DataTransfer();
        dt.items.add(new File([new Uint8Array([137, 80, 78, 71])], 'image.png', { type: 'image/png' }));
        document.querySelector('#composer').dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
      });
      await page.waitForFunction(() => document.querySelectorAll('.message-composer .attachment-chip').length === 3);
      assert.equal(state.uploads.at(-1).files[0].media_type, 'image/png');
      await screenshot(label, 'drop-attached');
      // Over the limit: a clear error and nothing uploaded.
      await page.evaluate(() => {
        const dt = new DataTransfer();
        const size=Object.getOwnPropertyDescriptor(Blob.prototype,'size').get;
        Object.defineProperty(File.prototype,'size',{configurable:true,get(){return this.name==='too-big.bin'?1_000_000_001:size.call(this);}});
        dt.items.add(new File(['synthetic size boundary'], 'too-big.bin'));
        document.querySelector('.conversation-pane').dispatchEvent(new DragEvent('drop', { dataTransfer: dt, bubbles: true, cancelable: true }));
      });
      await waitText('A file must contain 1 to 1,000,000,000 bytes.');
      await page.evaluate(()=>delete File.prototype.size);
      assert.equal(state.uploads.length, uploads + 3);
      while (await page.$('.message-composer .chip-remove')) await page.click('.message-composer .chip-remove');
      // ORK-811: a paste into "Paste text" attaches the text at once as one
      // .txt file and closes the box; an empty paste does nothing.
      await clickText('Paste text');
      await page.waitForSelector('.paste-panel textarea[data-paste-attach="on"]');
      const pastes = state.uploads.length;
      const pasteInto = value => page.$eval('.paste-panel textarea', (box, value) => {
        const dt = new DataTransfer();
        if (value !== null) dt.setData('text/plain', value);
        box.focus();
        return box.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
      }, value);
      assert.equal(await pasteInto(null), true, 'a paste without text is left to the browser');
      assert.equal(await pasteInto(' \n '), true, 'a whitespace-only paste is left to the browser');
      await new Promise(r => setTimeout(r, 600));
      assert.equal(state.uploads.length, pastes, 'an empty paste uploads nothing');
      assert.ok(await page.$('.paste-panel textarea'), 'an empty paste keeps the box open');
      assert.equal(await page.$('.message-composer .attachment-chip'), null, 'an empty paste attaches nothing');
      assert.equal(await pasteInto('Synthetic pasted note'), false, 'a paste with text is attached by the app');
      await page.waitForFunction(() => document.querySelectorAll('.message-composer .attachment-chip').length === 1 && !document.querySelector('.paste-panel'));
      await new Promise(r => setTimeout(r, 600));
      assert.equal(state.uploads.length, pastes + 1, 'one paste, exactly one attachment');
      assert.equal(await page.$$eval('.message-composer .attachment-chip', n => n.length), 1);
      assert.equal(Buffer.from(state.uploads.at(-1).files[0].content_base64, 'base64').toString(), 'Synthetic pasted note');
      assert.match(await text('.message-composer .attachment-chip .chip-name'), /^pasted-text-\d{14}-[0-9a-f]{8}\.txt$/);
      await screenshot(label, 'paste-attached');
      while (await page.$('.message-composer .chip-remove')) await page.click('.message-composer .chip-remove');
    }],
    ['parallel-sends', async label => {
      // Several messages in a row: the composer is never disabled, each message
      // has its own key and state, order holds, and later ones join the running turn.
      await page.waitForSelector('#composer');
      const intakeBefore = state.intakePosts.length, windowBefore = state.windowPosts.length;
      state.windowDelayMs = 600;
      state.intakeLoseNext = true; // the first answer is lost; its retry must not duplicate
      for (const n of [1, 2, 3]) {
        await page.focus('#composer');
        await page.keyboard.type(`Parallel ${n}`);
        assert.equal(await page.$eval('#composer', el => el.disabled), false, 'composer stays enabled');
        assert.equal(await page.$eval('.message-composer button[type=submit]', el => el.disabled), false, 'Send stays enabled');
        await page.keyboard.press('Enter');
        assert.equal(await composerValue('#composer'), '', 'text leaves the composer at once');
      }
      await page.waitForFunction(() => document.querySelectorAll('[data-delivery]').length >= 1);
      await screenshot(label, 'outbox-sending');
      await until(() => state.windowPosts.length >= windowBefore + 3, 'three work requests');
      state.windowDelayMs = 0;
      const mine = state.messages[A].filter(m => /^Parallel \d$/.test(m.text));
      assert.deepEqual(mine.map(m => m.text), ['Parallel 1', 'Parallel 2', 'Parallel 3'], 'one message each, in order');
      const keys = state.intakePosts.slice(intakeBefore).map(p => p.client_message_id);
      assert.equal(new Set(keys).size, 3, 'three distinct idempotency keys');
      assert.equal(keys.length, 4, 'the lost answer was retried once with the same key');
      assert.equal(keys[0], keys[1]);
      const windows = state.windowPosts.slice(windowBefore);
      assert.deepEqual(windows.map(w => w.input_request_key), [...new Set(keys)], 'work starts in send order');
      assert.ok(windows.slice(1).every(w => w.window_id !== null), 'later messages join the running turn');
      // Without a live event stream (synthetic API) sent messages stay as "Sent" bubbles.
      await page.waitForFunction(() => document.querySelectorAll('.outbox-message [data-delivery="sent"]').length >= 3 && !document.querySelector('[data-delivery="sending"], [data-delivery="failed"]'));
    }],
    ['replies', label => webQuote({ page, state, conversation: A, label, screenshot, until, noHorizontalScroll })],
    ['message-times', async label => {
      // Native message: short Berlin time for an older day, full date on hover/tap.
      await page.waitForFunction(() => [...document.querySelectorAll('.chat-messages .user-message')].some(li => li.textContent.includes('Native synthetic message') && li.querySelector('.message-time')), { timeout: 20000 });
      const native = () => page.evaluate(() => {
        const li = [...document.querySelectorAll('.chat-messages .user-message')].find(l => l.textContent.includes('Native synthetic message'));
        const button = li.querySelector('.message-time');
        return { text: button.textContent, title: button.title, details: li.querySelector('.message-time-details')?.textContent ?? null };
      });
      assert.deepEqual(await native(), { text: '1 Jul 2025, 16:42', title: 'Tue 1 Jul 2025, 16:42:05 CEST', details: null });
      await page.evaluate(() => [...document.querySelectorAll('.chat-messages .user-message')].find(l => l.textContent.includes('Native synthetic message')).querySelector('.message-time').click());
      await page.waitForFunction(() => document.querySelector('.message-time-details'));
      assert.equal((await native()).details, 'Tue 1 Jul 2025, 16:42:05 CEST', 'no receipts are invented for owner input');
      await screenshot(label, 'message-times');
    }],
    ['scroll-pin', async () => {
      // Opening a conversation shows the newest message.
      await page.waitForFunction(() => document.querySelectorAll('.archived-messages > li').length >= 50);
      await page.waitForFunction(() => {
        const el = document.querySelector('.conversation-pane > .conversation-scroll');
        return el && el.dataset.pinned === 'true' && el.scrollHeight - el.scrollTop - el.clientHeight <= 72;
      });
      assert.ok((await transcript()).scrollable, 'Synthetic transcript must overflow');
      // Scrolling up releases the pin and offers a jump back.
      await page.$eval('.conversation-pane > .conversation-scroll', el => { el.scrollTop = 0; el.dispatchEvent(new Event('scroll')); });
      await page.waitForFunction(() => document.querySelector('.conversation-pane > .conversation-scroll').dataset.pinned === 'false');
      assert.ok(await page.$eval('.jump-latest', b => getComputedStyle(b).display !== 'none'), 'Jump to latest is offered');
      await page.click('.jump-latest');
      await page.waitForFunction(() => document.querySelector('.conversation-pane > .conversation-scroll').dataset.pinned === 'true');
      assert.ok(await page.$eval('.jump-latest', b => getComputedStyle(b).display === 'none'));
    }],
    ['archived-history', async () => {
      await page.waitForSelector('.archived-history li');
      await page.waitForFunction(() => document.querySelectorAll('.archived-messages > li').length === 50);
      const order = await page.evaluate(() => {
        const archived = document.querySelector('.archived-history');
        const native = [...document.querySelectorAll('.conversation-scroll *')].find(n => n.textContent === 'Native synthetic message');
        return Boolean(archived && native && (archived.compareDocumentPosition(native) & Node.DOCUMENT_POSITION_FOLLOWING));
      });
      assert.ok(order, 'Archived history must render before native messages');
      assert.match(await text('.archived-history > summary'), /50 loaded, more available/);
      await clickText('Load more imported history');
      await page.waitForFunction(() => document.querySelectorAll('.archived-messages > li').length === 60);
      assert.match(await text('.archived-history > summary'), /60 messages/);
    }],
    ['reload-recovery', async label => {
      const draft = () => composerValue('#composer');
      const typeDraft = async value => { await page.focus('#composer'); await page.keyboard.type(value); };
      // An unsent draft survives a full reload.
      await typeDraft('Draft survives reload');
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.waitForFunction(() => document.querySelector('#composer')?.value === 'Draft survives reload');
      // Intake succeeds, work admission stays uncertain: the message shows as
      // failed and retries by itself; a second message waits behind it.
      state.windowMode = 'uncertain';
      const windowBefore = state.windowPosts.length;
      await clickText('Send');
      assert.equal(await draft(), '', 'the composer is free at once');
      await typeDraft('Second while the first retries');
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => document.querySelector('[data-delivery="failed"]'), { timeout: 20000 });
      await screenshot(label, 'outbox-failed');
      await until(() => state.windowPosts.length >= windowBefore + 2, 'automatic retries');
      const first = state.windowPosts.at(-1);
      assert.ok(state.windowPosts.slice(windowBefore).every(w => w.request_key === first.request_key), 'retries resend the same work request');
      const intakes = Object.keys(state.intake).length;
      // A reload keeps both unsent messages (localStorage) and their order.
      await typeDraft('Edit after sending');
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.waitForSelector('[data-delivery]', { timeout: 20000 });
      assert.equal(await draft(), 'Edit after sending', 'newer edits are kept');
      state.windowMode = 'accept';
      await page.evaluate(() => [...document.querySelectorAll('.delivery-retry')][0]?.click());
      const second = () => state.messages[A].find(m => m.text === 'Second while the first retries');
      await until(() => second() && state.windowPosts.some(w => w.input_message_id === second().message_id), 'second message admitted');
      const posts = state.windowPosts.slice(windowBefore);
      assert.ok(posts.filter(w => w.input_message_id === first.input_message_id).every(w => w.request_key === first.request_key), 'the first keeps its request across the reload');
      assert.equal(posts.filter(w => w.input_message_id === second().message_id).length, 1, 'the second is admitted once');
      assert.ok(posts.findIndex(w => w.input_message_id === second().message_id) > posts.findLastIndex(w => w.input_message_id === first.input_message_id), 'order holds');
      assert.equal(Object.keys(state.intake).length, intakes + 1, 'no duplicate messages');
      await page.waitForFunction(() => !document.querySelector('[data-delivery="failed"]') && !document.querySelector('[data-delivery="sending"]'), { timeout: 20000 });
      await page.$eval('#composer', n => { n.value = ''; n.dispatchEvent(new Event('input', { bubbles: true })); });
    }],
    ['conversation-list', async label => {
      await openDrawer(label);
      // One work-state indicator per row (ORK-786): live activity says more than
      // "Working", and a queue position shows when nothing is running.
      await page.waitForFunction(() => [...document.querySelectorAll('.conversation-choice')].some(r =>
        r.querySelector('.conversation-name')?.textContent === 'Queued errands' && r.querySelector('.work-state')?.textContent === 'Queued #2'), { timeout: 20000 });
      const badges = await page.$$eval('.conversation-choice', rows => Object.fromEntries(rows.map(r =>
        [r.querySelector('.conversation-name')?.textContent, [...r.querySelectorAll('.work-state')].map(n => n.textContent)])));
      assert.deepEqual(badges['Research notes'], ['thinking… · 1 worker']);
      assert.deepEqual(badges['Queued errands'], ['Queued #2']);
      for (const [name, states] of Object.entries(badges)) assert.ok(states.length <= 1, `${name}: at most one work state`);
      assert.equal(await page.$('.slot-summary'), null, 'Work slot usage is not part of the chat UI');
      assert.ok(!(await page.evaluate(() => document.querySelector('.conversation-sidebar').textContent)).includes('work slots'));
      await page.evaluate(() => [...document.querySelectorAll('.conversation-choice')].find(b => b.textContent.includes('Research notes')).click());
      await page.waitForFunction(() => document.querySelector('.conversation-heading h2')?.textContent === 'Research notes');
      if (label === 'phone') assert.equal(await page.$eval('.workspace', n => n.dataset.sidebarOpen), 'false', 'Selecting closes the phone drawer');
      await page.waitForSelector('#composer');
    }],
    ['tabs', async () => {
      for (const [tab, expected] of [['Execution details', 'Provider'], ['Projects', 'Create project'], ['Schedules', 'New timer'], ['Memory', 'Optional saved facts'], ['Chat', 'Message']]) {
        await clickText(tab);
        await waitText(expected);
      }
      await clickText('Execution details');
      await waitText('Codex');
      await page.waitForFunction(() => [...document.querySelectorAll('button')].some(b => /^(Stop|Stop unavailable)$/.test(b.textContent.trim())));
      await waitText('Steer running work');
      // The linked V1 thread's workers: retired ones only on request.
      await waitText('Synthetic V1 worker progress');
      assert.ok(!(await page.evaluate(() => document.body.textContent)).includes('Synthetic V1 worker 3'), 'Retired V1 workers start hidden');
      assert.equal(await page.$eval('.v1-workers a', a => a.getAttribute('href')), '#v1/worker-synthetic-group-0001');
      await clickText('Show retired (1)');
      await waitText('Synthetic V1 worker 3 · retired');
      await clickText('Hide retired (1)');
      await clickText('Projects');
      await waitText('Git: not_configured');
      await clickText('Errand project');
      // A listed conversation keeps its directory name; otherwise the project name is shown.
      await page.waitForFunction(() => ['Errand project', 'Queued errands'].includes(document.querySelector('.conversation-heading h2')?.textContent));
      await page.waitForSelector('#composer');
      assert.ok(page.url().endsWith('#conversation/00000000-0000-4000-8000-00000000000c'), 'Project opens its conversation');
    }],
  ];
}
