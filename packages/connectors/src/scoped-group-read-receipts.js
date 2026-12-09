import {remoteWhatsAppRuntimeBinding} from '../../core/src/thread-remote-runtime-binding.js';
import {isSilentNoReply} from './scoped-group-message-pages.js';

// The V1 relay commits proof only after its local runtime has taken the input
// or produced an answer. The V2 adapter supplies its own proof for delegated
// routes, since V1's remote "delivered" means accepted into an adapter queue.
export function createGroupReadReceiptJournal(db) {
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
