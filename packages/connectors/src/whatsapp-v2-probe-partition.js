// The private health-probe registration supplies the only eligible group.
// The ordinary relay's account fence is independent of this partition.
export function createV2ProbePartition(groups, registration, plan) {
  if (plan === undefined) return null;
  const fail = () => { throw new Error('v2_probe_partition_invalid'); };
  const chatId = registration?.chatId;
  const threadId = registration?.threadId;
  const match = groups.filter(group => group.chatId === chatId || group.threadId === threadId);
  if (!/^\d+(?:-\d+)?@g\.us$/.test(chatId || '') || !threadId
      || match.length !== 1 || match[0].chatId !== chatId || match[0].threadId !== threadId
      || plan?.chatId !== chatId || plan.threadId !== threadId) fail();

  const active = Date.parse(plan.activeSince);
  const resumed = plan.resumeAfter === undefined ? null : Date.parse(plan.resumeAfter);
  if (!Number.isFinite(active) || (resumed !== null && (!Number.isFinite(resumed) || resumed < active))) fail();

  return Object.freeze({
    group: Object.freeze({...match[0]}),
    active,
    resumed,
    native: resumed === null,
    legacyAllowed(id, createdAt) {
      // The rollback retains the original watermark. Late or bisected
      // probe work cannot be executed again through the ordinary relay.
      return id !== threadId || (resumed !== null && Date.parse(createdAt) > resumed);
    },
  });
}
