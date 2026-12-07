// Wires the start page to the native OrkestrServer plugin (see native/).
import {connect, MESSAGES} from './start.mjs';

const server = window.Capacitor?.Plugins?.OrkestrServer;
const form = document.getElementById('connect');
const status = document.getElementById('status');
const go = document.getElementById('go');

form.addEventListener('submit', async (event) => {
  event.preventDefault();
  go.disabled = true;
  status.textContent = 'Checking…';
  if (!server) {
    status.textContent = 'Open this page inside the Orkestr app.';
    go.disabled = false;
    return;
  }
  const result = await connect({
    check: async (origin) => (await server.check({origin})).result,
    save: (origin) => server.set({origin}),
  }, document.getElementById('origin').value);
  status.textContent = MESSAGES[result];
  go.disabled = result === 'saved';
});
