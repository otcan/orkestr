// Install hint (Settings > This device). Decides which honest instruction to show;
// it never claims an installation happened. The page captures the browser's
// beforeinstallprompt event as window.__orkestrInstall (scripts/pwa_assets.mjs).
export function isIos(userAgent = '', maxTouchPoints = 0) {
  // iPadOS reports a Mac user agent; touch support tells them apart.
  return /iPhone|iPad|iPod/.test(userAgent) || (/Macintosh/.test(userAgent) && maxTouchPoints > 1);
}
export function environment(win) {
  const nav = win.navigator || {};
  let standalone = nav.standalone === true;
  try { standalone = standalone || Boolean(win.matchMedia && win.matchMedia('(display-mode: standalone)').matches); } catch { /* no media queries */ }
  return {standalone, secure: win.isSecureContext === true, prompt: Boolean(win.__orkestrInstall), ios: isIos(nav.userAgent, nav.maxTouchPoints)};
}
// 'installed' | 'insecure' | 'prompt' | 'ios' | 'manual'
export function installState(env) {
  if (env.standalone) return 'installed';
  if (!env.secure) return 'insecure';
  if (env.prompt) return 'prompt';
  if (env.ios) return 'ios';
  return 'manual';
}
// Shows the browser's own install dialog once. 'accepted' only means the person
// confirmed the dialog; the browser then installs on its own schedule.
export async function promptInstall(win) {
  const event = win.__orkestrInstall;
  if (!event || typeof event.prompt !== 'function') return 'unavailable';
  win.__orkestrInstall = null;
  try {
    await event.prompt();
    const choice = await event.userChoice;
    return choice && choice.outcome === 'accepted' ? 'accepted' : 'dismissed';
  } catch { return 'unavailable'; }
}
