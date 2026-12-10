import {remoteWhatsAppRuntimeBinding} from '../../core/src/thread-remote-runtime-binding.js';
import {isSilentNoReply} from './scoped-group-message-pages.js';
import {progressPhases} from './scoped-group-progress.js';

// The V1 relay commits proof only after its local runtime has taken the input
// or produced an answer. The V2 adapter supplies its own proof for delegated
// routes, since V1's remote "delivered" means accepted into an adapter queue.
function createGroupReadReceiptJournal(db) {
  db.exec(`CREATE TABLE IF NOT EXISTS group_read_receipts (
    id TEXT PRIMARY KEY, chat_id TEXT NOT NULL, thread_id TEXT NOT NULL, message_id TEXT NOT NULL
  )`);
  const insert = db.prepare('INSERT OR IGNORE INTO group_read_receipts VALUES (?,?,?,?)');
  return ({thread, group, input, route, messages, answers}) => {
    if (group.threadId !== route.thread_id) return;
    const binding = thread.binding || {};
    if (binding.read_receipts !== undefined && binding.read_receipts !== true) return;
    if (remoteWhatsAppRuntimeBinding(thread)) return;
    const parent = messages.find(message => message.id === route.message_id && message.role === 'user'
      && message.source === 'whatsapp_group_relay' && !message.remoteMessageId && !message.remoteThreadId);
    if (!parent || parent.state === 'failed' || parent.deliveryState === 'failed') return;
    const dispatched = parent.state === 'completed' && parent.deliveryState === 'delivered'
      && Number.isFinite(Date.parse(parent.deliveredAt));
    const answered = answers.some(answer => answer.parentMessageId === parent.id && answer.role === 'assistant'
      && answer.state === 'completed' && ['final', 'final_answer'].includes(answer.phase)
      && (isSilentNoReply(answer) || String(answer.text || '').trim()));
    if (dispatched || answered) insert.run(input.id, input.chat_id, route.thread_id, route.message_id);
  };
}

export function createGroupReplyReader({db, readPage, eligibleProgress}) {
  const recordReadReceipt = createGroupReadReceiptJournal(db);
  return async function readGroupReplies(group, route, {suppressUpdates = false, receipt} = {}) {
    // Walk older pages until the parent is found, so a long-running turn cannot
    // lose its final answer merely because another turn produced many messages.
    let before = '';
    const answers = new Map();
    const context = new Map();
    for (let pageNumber = 0; pageNumber < 100; pageNumber++) {
      const page = await readPage(group.threadId, {limit: 200, before});
      const messages = page.messages || [];
      for (const message of messages) {
        context.set(message.id, message);
        if (message.role === 'assistant' && message.state === 'completed'
            && (['final_answer', 'final', 'need_input', 'awaiting_input', 'question', 'request_user_input'].includes(message.phase) || eligibleProgress(message, group, suppressUpdates))
            && message.parentMessageId === route.message_id) answers.set(message.id, message);
      }
      if (messages.some(m => m.id === route.message_id) || !page.hasMoreBefore || !messages.length) {
        const ordered = [...answers.values()].sort((a, b) => Number(a.cursor || 0) - Number(b.cursor || 0));
        const finals = ordered.filter(m => ['final_answer', 'final'].includes(m.phase));
        // A final supersedes stale progress and unanswered questions. Live progress
        // keeps the route open; durable reply IDs prevent replays on later polls.
        const updates = ordered.filter(message => eligibleProgress(message, group, suppressUpdates));
        const question = ordered.filter(m => !progressPhases.has(m.phase)).slice(-1);
        const pending = [...updates, ...question].sort((a, b) => Number(a.cursor || 0) - Number(b.cursor || 0));
        const result = {answers: finals.length ? finals : pending, messages: [...context.values()]};
        if (receipt) recordReadReceipt({...receipt, group, route, ...result});
        return result;
      }
      if (!page.oldestCursor || page.oldestCursor === before) break;
      before = page.oldestCursor;
    }
    throw new Error('group_reply_history_incomplete');
  };
}
