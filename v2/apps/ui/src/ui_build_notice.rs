use dioxus::prelude::*;

const RECHECK_MS: u32 = 60_000;

#[derive(Clone, Default, PartialEq, Eq)]
struct Update {
    mismatch: Option<String>,
    dismissed: bool,
}

impl Update {
    fn observe(&mut self, loaded: &str, observed: Option<String>) {
        if let Some(version) = observed {
            let mismatch = (version != loaded).then_some(version);
            if mismatch != self.mismatch {
                self.mismatch = mismatch;
                self.dismissed = false;
            }
        }
    }

    fn visible(&self) -> bool {
        self.mismatch.is_some() && !self.dismissed
    }
}

#[component]
pub fn UiBuildNotice() -> Element {
    let mut update = use_signal(Update::default);
    use_future(move || async move {
        let source = include_str!("ui_build_probe.mjs").replace("export ", "");
        let loaded_script = format!(
            "{source}\nconst id = document.querySelector('meta[name=orkestr-ui-build]')?.content; return validBuild(id) ? id : null;"
        );
        let Some(loaded) = document::eval(&loaded_script)
            .join::<Option<String>>()
            .await
            .ok()
            .flatten()
        else {
            return;
        };
        let probe = format!("{source}\nreturn await publishedUiBuild();");
        loop {
            let visible = document::eval("return !document.hidden;")
                .join::<bool>()
                .await;
            if visible.unwrap_or(false) {
                let observed = document::eval(&probe)
                    .join::<Option<String>>()
                    .await
                    .ok()
                    .flatten();
                let mut next = update.peek().clone();
                next.observe(&loaded, observed);
                if next != *update.peek() {
                    update.set(next);
                }
            }
            crate::transport::wait_for_wake(RECHECK_MS).await;
        }
    });
    if !update.read().visible() {
        return rsx! {};
    }
    rsx! {
        style { "{include_str!(\"ui_build_notice.css\")}" }
        aside { class: "ui-build-notice",
            span { role: "status", "New version available" }
            button { r#type: "button", class: "ui-build-reload",
                onclick: move |_| { let _ = document::eval("location.reload(); return null;"); },
                "Reload"
            }
            button { r#type: "button", class: "ui-build-dismiss", "aria-label": "Dismiss new version notice",
                onclick: move |_| update.write().dismissed = true, "×" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Update;

    #[test]
    fn equality_and_errors_are_quiet_and_dismissal_is_scoped_to_one_mismatch() {
        let mut notice = Update::default();
        notice.observe("A", Some("A".into()));
        notice.observe("A", None);
        assert!(!notice.visible());
        notice.observe("A", Some("B".into()));
        assert!(notice.visible());
        notice.dismissed = true;
        notice.observe("A", None);
        notice.observe("A", Some("B".into()));
        assert!(!notice.visible());
        notice.observe("A", Some("C".into()));
        assert!(notice.visible());
        notice.observe("A", Some("A".into()));
        assert!(!notice.visible());
        notice.observe("A", Some("C".into()));
        assert!(notice.visible());
    }
}
