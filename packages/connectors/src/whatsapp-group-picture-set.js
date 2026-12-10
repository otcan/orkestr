const ERROR_NAMES = [
  "Error", "TypeError", "ReferenceError", "RangeError", "SyntaxError", "AbortError",
  "TimeoutError", "ProtocolError", "TargetCloseError", "ServerStatusCodeError",
];
const REASONS = new Set([
  "can_set_false", "set_returned_false", "readback_missing", "readback_unknown", "chat_model_missing",
  "not_admin_in_model", "metadata_refresh_unavailable", "set_bridge_unavailable", "no_page",
  "evaluate_invalid_result", "precheck_unknown", "pending_confirmation", "rate_limited",
]);
const ERROR_STAGES = ["evaluate_failed", "metadata_refresh_failed", "chat_lookup_failed", "prepare_failed"];

export const pictureSetErrorName = name => ERROR_NAMES.includes(name) ? name : "other";

export function safePictureSetReason(reason) {
  if (typeof reason !== "string") return null;
  if (REASONS.has(reason)) return reason;
  const [stage, detail, extra] = reason.split(":");
  if (extra !== undefined) return null;
  if (stage === "set_status" && detail?.length === 3 && /^[1-5][0-9]{2}$/.test(detail)) return reason;
  if (ERROR_STAGES.includes(stage) && (ERROR_NAMES.includes(detail) || detail === "other")) return reason;
  return null;
}

export async function setPictureInBrowser(client, chatId, media, { scoped = false } = {}) {
  const evaluate = async () => client.pupPage.evaluate(async (id, value, scoped, errorNames) => {
    let dispatched = false;
    const failed = reason => ({ updated: false, dispatched, reason });
    const errorName = name => errorNames.includes(name) ? name : "other";
    const statusCode = value => (typeof value === "number" || typeof value === "string")
      && String(value).length === 3 && /^[1-5][0-9]{2}$/.test(String(value)) ? String(value) : null;
    const browserWindow = globalThis.window;
    const requireModule = name => browserWindow.require(name);
    try {
      const wid = requireModule("WAWebWidFactory").createWid(id);
      const { Chat, ProfilePicThumb } = requireModule("WAWebCollections");
      const chatModel = () => Chat.get(wid);
      const validModel = chat => chat?.id?._serialized === id && chat.id.isGroup?.() === true;
      if (scoped && !validModel(chatModel())) return failed("chat_model_missing");

      const pictureModel = () => ProfilePicThumb.get(wid) || ProfilePicThumb.find(wid);
      let model = await pictureModel();
      let canSet = model?.canSet();
      if (scoped && canSet === false) {
        // WA Web refreshes participants when opening group info. Recheck the
        // native permission predicate once before dispatching any upload.
        try {
          let backend;
          try { backend = requireModule("WAWebBackendRuntime"); } catch { /* legacy WA Web */ }
          const query = backend?.isWebDiBackendEnabled?.()
            ? backend.runtime(requireModule("WAWebGroupQueryService").GroupQueryService)
            : requireModule("WAWebGroupQueryJob");
          if (typeof query?.queryAndUpdateGroupMetadataById !== "function") {
            return failed("metadata_refresh_unavailable");
          }
          await query.queryAndUpdateGroupMetadataById({ id: wid, request: "enter_group_info" });
        } catch (error) {
          return failed(`metadata_refresh_failed:${errorName(error?.name)}`);
        }
        if (!validModel(chatModel())) return failed("chat_model_missing");
        model = await pictureModel();
        canSet = model?.canSet();
      }
      if (!canSet) {
        const participants = scoped ? chatModel()?.groupMetadata?.participants : null;
        const notAdmin = participants?.iAmRestrictedMember?.() === true && participants.iAmAdmin?.() === false;
        return failed(notAdmin ? "not_admin_in_model" : "can_set_false");
      }

      const bridge = requireModule("WAWebContactProfilePicThumbBridge");
      if (scoped && typeof bridge?.sendSetPicture !== "function") return failed("set_bridge_unavailable");
      const crop = size => browserWindow.WWebJS.cropAndResizeImage(value, {
        asDataUrl: true, mimetype: "image/jpeg", size,
      });
      const thumbnail = await crop(96);
      const profilePic = await crop(640);
      // Cropping yields to other browser work, including metadata updates.
      if (scoped && !validModel(chatModel())) return failed("chat_model_missing");
      if (scoped && !model.canSet()) return failed("can_set_false");
      dispatched = true;
      const result = await bridge.sendSetPicture(wid, thumbnail, profilePic);
      if (result?.status === 200) return { updated: true, dispatched };
      const code = statusCode(result?.status);
      return failed(code ? `set_status:${code}` : "set_returned_false");
    } catch (error) {
      if (!scoped) throw error;
      const name = errorName(error?.name);
      const code = dispatched && name === "ServerStatusCodeError"
        ? statusCode(error.statusCode ?? error.status ?? error.output?.statusCode ?? error.code) : null;
      return failed(code ? `set_status:${code}` : `evaluate_failed:${name}`);
    }
  }, chatId, media, scoped, ERROR_NAMES);

  if (!scoped) return evaluate();
  if (typeof client?.pupPage?.evaluate !== "function") {
    return { updated: false, dispatched: false, reason: "no_page" };
  }
  try {
    const result = await evaluate();
    if (result?.updated === true && result.dispatched === true) return { updated: true, dispatched: true };
    const reason = safePictureSetReason(result?.reason);
    if (result?.updated === false && typeof result.dispatched === "boolean" && reason) {
      return { updated: false, dispatched: result.dispatched, reason };
    }
    return { updated: false, dispatched: true, reason: "evaluate_invalid_result" };
  } catch (error) {
    return { updated: false, dispatched: true, reason: `evaluate_failed:${pictureSetErrorName(error?.name)}` };
  }
}
