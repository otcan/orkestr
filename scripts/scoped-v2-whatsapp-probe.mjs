import fs from 'node:fs';
import path from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {notificationScope} from '../packages/connectors/src/whatsapp-timer-notification-proof.js';
import {createV2ProbePartition} from '../packages/connectors/src/whatsapp-v2-probe-partition.js';
import {connectV2ProbeAdapter, openV2ProbeRoute, v2ProbeDrained} from '../packages/connectors/src/whatsapp-v2-probe-route.js';

function protectedJson(file, {privateFile = false} = {}) {
  const resolved = path.resolve(file);
  for (let entry = resolved; ; entry = path.dirname(entry)) {
    const stat = fs.lstatSync(entry);
    if (stat.isSymbolicLink() || stat.uid !== 0 || (stat.mode & 0o022)
        || (entry === resolved ? !stat.isFile() : !stat.isDirectory())) throw new Error('v2_probe_file_unprotected');
    if (path.dirname(entry) === entry) break;
  }
  if (privateFile && (fs.statSync(resolved).mode & 0o077)) throw new Error('v2_probe_file_unprotected');
  return JSON.parse(fs.readFileSync(resolved, 'utf8'));
}

export async function prepareScopedV2Probe({config, configPath, send}, {
  readProtected = protectedJson, connectAdapter = connectV2ProbeAdapter,
} = {}) {
  if (config.v2Probe === undefined) return {};
  const {v2Probe: plan} = readProtected(configPath);
  const approved = readProtected(plan.probeRegistrationPath);
  if (path.resolve(approved.primaryConfigPath) !== path.resolve(configPath)) throw new Error('v2_probe_config_mismatch');
  const partition = createV2ProbePartition(config.groups, approved, plan);
  if (notificationScope(config)?.threads.get(partition.group.threadId) !== partition.group.chatId)
    throw new Error('v2_probe_timer_scope_missing');
  const legacyAllowed = partition.legacyAllowed;
  try {
    const {token} = readProtected(plan.adapterTokenPath, {privateFile: true});
    const adapter = connectAdapter({port: plan.adapterPort, bearer: token, remoteThreadId: plan.remoteThreadId});
    if (partition.native) {
      return {legacyAllowed, native: openV2ProbeRoute({config, plan, partition, adapter, send})};
    }

    // This executes after the previous single relay has drained and exited. A
    // failed health read keeps only this binding held, preserving other routes.
    const inbox = new DatabaseSync(config.journalPath, {readOnly: true});
    try {
      if (partition.resumed <= Date.now() && await v2ProbeDrained({adapter, inbox, chatId: partition.group.chatId}))
        return {legacyAllowed};
    } finally { inbox.close(); }
  } catch { /* Leave this binding held until the operator reconciles it. */ }
  return {legacyAllowed: id => id !== partition.group.threadId,
    hold: partition.native ? 'v2_probe_route_unavailable' : 'v2_probe_rollback_not_drained'};
}
