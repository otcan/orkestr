use crate::{
    task_api::{self, BrowserTasks, TaskMeta},
    task_controller::{TaskAccess, ThreadTaskState},
    task_panel::MirroredPlan,
};
use dioxus::prelude::*;

pub fn use_task_meta(task_id: String, enabled: Signal<bool>) -> Signal<Option<TaskMeta>> {
    let access = use_context::<TaskAccess>();
    let thread = try_use_context::<ThreadTaskState>();
    let mut meta = use_signal(|| None);
    use_resource(move || {
        let load = enabled();
        if load {
            let _ = (access.revision)();
            if let Some(thread) = thread {
                let _ = thread.snapshot.read();
            }
        }
        let task_id = task_id.clone();
        let csrf = access.token();
        async move {
            if !load || !access.current() {
                return;
            }
            let result = task_api::meta(&BrowserTasks(&csrf), &task_id).await;
            if access.current() {
                match result {
                    Ok(value) => meta.set(Some(value)),
                    Err(error) => {
                        let _ = access.error(error);
                    }
                }
            }
        }
    });
    meta
}

#[component]
pub fn ObservedPlan(task_id: String, now_ms: i64) -> Element {
    let mut seen = use_signal(|| false);
    let mut wait = use_signal(|| None::<document::Eval>);
    use_drop(move || {
        if let Some(eval) = wait.peek().as_ref() {
            let _ = eval.send(());
        }
    });
    let meta = use_task_meta(task_id.clone(), seen);
    let row_id = format!("owner-task-row-{task_id}");
    rsx! {
        div {
            onmounted: move |_| {
                let eval = document::eval(include_str!("task_plan_visible.js"));
                if eval.send(row_id.clone()).is_ok() {
                    wait.set(Some(eval));
                    spawn(async move {
                        let ready = eval.join::<bool>().await.unwrap_or(false);
                        wait.set(None);
                        if ready { seen.set(true); }
                    });
                }
            },
            if let Some(plan) = meta.read().as_ref().and_then(|meta| meta.agent_plan.clone()) {
                MirroredPlan { plan, now_ms }
            }
        }
    }
}
