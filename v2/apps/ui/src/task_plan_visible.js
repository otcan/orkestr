// Look up per-task metadata when the task enters the panel's scroll viewport.
const row = document.getElementById(await dioxus.recv());
if (!row) return false;
let observer;
const visible = new Promise(resolve => {
    observer = new IntersectionObserver(entries => {
        if (entries.some(entry => entry.isIntersecting)) resolve(true);
    });
    observer.observe(row);
});
try {
    return await Promise.race([visible, dioxus.recv().then(() => false)]);
} finally {
    observer.disconnect();
}
