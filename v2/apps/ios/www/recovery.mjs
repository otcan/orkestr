// The error page (www/error.html): Capacitor shows it when the saved server
// cannot be opened (down, moved, bad TLS). Everything here runs from the
// app's own bundle and the native OrkestrServer plugin, never from the
// server, so recovery works while the server is unreachable.

export const RECOVERY = {
  intro: (origin) => origin ? `Orkestr could not open ${origin}.` : 'Orkestr could not open your server.',
  hint: 'Check that the server is running and that this iPhone can reach it. If the address changed, choose Change server.',
  unavailable: 'Open this page inside the Orkestr app.',
};

/** The saved origin to show, or '' (none, or no native plugin). */
export async function savedOrigin(server) {
  if (!server) return '';
  try {
    return (await server.get()).origin || '';
  } catch {
    return '';
  }
}

/** retry: open the saved server again. change: forget it (and its web data) and go to the start page. */
export async function recover(server, action) {
  if (!server) return 'unavailable';
  try {
    if (action === 'retry') await server.retry();
    else if (action === 'change') await server.clear();
    else return 'invalid';
    return 'done';
  } catch {
    return 'failed';
  }
}
