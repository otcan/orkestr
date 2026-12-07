// Wires the error page to the native OrkestrServer plugin.
import {RECOVERY, recover, savedOrigin} from './recovery.mjs';

const server = window.Capacitor?.Plugins?.OrkestrServer;
document.getElementById('hint').textContent = RECOVERY.hint;
savedOrigin(server).then((origin) => { document.getElementById('intro').textContent = RECOVERY.intro(origin); });
for (const [id, action] of [['retry', 'retry'], ['change', 'change']]) {
  document.getElementById(id).addEventListener('click', async () => {
    const result = await recover(server, action);
    if (result !== 'done') document.getElementById('status').textContent = result === 'unavailable' ? RECOVERY.unavailable : 'That did not work. Try again.';
  });
}
