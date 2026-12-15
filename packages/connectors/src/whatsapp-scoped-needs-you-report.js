import {needsYouReplyPart} from './whatsapp-scoped-group-formatting.js';

export function scopedNeedsYouDeliveryReport(db, requestIds, chunks, text, ledgerFooter) {
  const receipt = id => JSON.parse(db.prepare('SELECT provider_ids FROM reply_receipts WHERE id=?').get(id)?.provider_ids || '[]');
  const connectorMessageIds = requestIds.flatMap(receipt);
  const part = needsYouReplyPart(chunks, text, ledgerFooter);
  const footer = part === null ? {} : {footerMessageIds: part < 0 ? [] : receipt(requestIds[part])};
  const sentAt = part !== null && part >= 0
    ? db.prepare('SELECT max(sent_at) AS at FROM reply_sent_text WHERE request_id=?').get(requestIds[part])?.at
    : null;
  return {requestIds, connectorMessageIds, ...footer, deliveredAt: sentAt || new Date().toISOString()};
}
