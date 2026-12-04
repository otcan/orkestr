import fs from 'node:fs';
import {DatabaseSync} from 'node:sqlite';
import {createDeliveryRouteFence} from '../../packages/connectors/src/whatsapp-delivery-route-fence.js';
import {createScopedGroupTransport} from '../../packages/connectors/src/whatsapp-scoped-group-transport.js';
import {createTimerNotificationProofStore} from '../../packages/connectors/src/whatsapp-timer-notification-proof.js';
import {createV2ProbePartition} from '../../packages/connectors/src/whatsapp-v2-probe-partition.js';
import {connectV2ProbeAdapter, createV2ProbeRoute, v2ProbeDrained} from '../../packages/connectors/src/whatsapp-v2-probe-route.js';

const [file, operation] = process.argv.slice(2);
const {config, plan, sinkPath} = JSON.parse(fs.readFileSync(file, 'utf8'));
const partition = createV2ProbePartition(config.groups, config.groups[0], plan);
const fence = createDeliveryRouteFence({dbPath: config.routeControl.dbPath});
const proofs = createTimerNotificationProofStore({path: config.timerNotifications.proofDbPath});
if (!fence.current()) fence.activate({to: config.routeControl.routeId, evidence: {
  routeId: config.routeControl.routeId, checkedAt: new Date().toISOString(), preserveExistingSince: config.activatedAt,
  restrictionCleared: true, authenticated: true, ready: true, identityVerified: true, oldRouteStopped: true,
  legacyRouterDisabled: true, transportJournalsClear: true,
}});
const transport = createScopedGroupTransport({config, token: 'fixture-only', base: {}, routeFence: fence, proofStore: proofs});
const inbox = new DatabaseSync(config.journalPath, {readOnly: true});
const sink = new DatabaseSync(sinkPath);
sink.exec('CREATE TABLE IF NOT EXISTS sends(id INTEGER PRIMARY KEY, chat TEXT NOT NULL, text TEXT NOT NULL)');
const client = {info: {wid: {_serialized: config.ownChatId}}, sendMessage: async (chat, text) => {
  const {lastInsertRowid} = sink.prepare('INSERT INTO sends(chat,text) VALUES(?,?)').run(chat, text);
  return {id: {_serialized: 'fixture-provider-' + lastInsertRowid}};
}};

try {
  if (operation === 'observe') {
    const {chatId} = partition.group;
    const event = {id: {_serialized: 'fixture-wa-inbound', remote: chatId},
      from: chatId, to: config.ownChatId, fromMe: false, author: config.additionalOwnerAuthors.ids[0],
      body: plan.inputText, timestamp: Math.floor(Date.now() / 1000)};
    const untrusted = await transport.observe(client, {...event, id:{_serialized: 'fixture-foreign'}, author: '10000000000@c.us'});
    const accepted = await transport.observe(client, event);
    const replay = await transport.observe(client, event);
    console.log(JSON.stringify({untrusted, accepted, replay}));
  } else {
    const call = connectV2ProbeAdapter({port: plan.adapterPort, bearer: plan.adapterBearer, remoteThreadId: plan.remoteThreadId});
    const route = createV2ProbeRoute({partition, plan, inbox, proofs,
      send: request => transport.sendText(client, request.chatId, request.text, 'main', request),
      adapter: async (method, action, body) => {
        if (operation === 'lose-ack' && action === 'mirror-acks') throw new Error('fixture-lost-ack');
        return call(method, action, body);
      }});
    let result;
    try { result = await route.tick(); }
    catch (error) {
      if (error.message !== 'fixture-lost-ack') throw error;
      result = {lostAck: true};
    }
    const drained = await v2ProbeDrained({adapter:call, inbox, chatId:partition.group.chatId});
    console.log(JSON.stringify({...result, drained, sends: sink.prepare('SELECT count(*) n FROM sends').get().n, fence: fence.current()}));
  }
} finally {
  sink.close();
  inbox.close();
  transport.close();
  proofs.close();
  fence.close();
}
