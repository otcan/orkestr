// The native modal makes the background inert and contains keyboard focus.
const modal = document.getElementById("owner-task-dialog");
if (modal && !modal.open) {
    modal.addEventListener("cancel", event => {
        event.preventDefault();
        if (modal.dataset.busy !== "true") {
            modal.querySelector("[data-task-cancel]")?.click();
        }
    });
    modal.showModal();
}
return null;
