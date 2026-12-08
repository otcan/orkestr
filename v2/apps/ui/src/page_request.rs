//! A header button bumps a counter; the workspace opens its page once per bump.
use dioxus::prelude::*;

pub fn use_page_request(requests: Signal<u64>, mut open: impl FnMut() + 'static) {
    let mut seen = use_signal(|| *requests.peek());
    use_effect(move || {
        let requested = requests();
        if requested != *seen.peek() {
            seen.set(requested);
            open();
        }
    });
}
