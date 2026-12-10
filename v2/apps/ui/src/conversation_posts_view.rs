//! Conversation posts in the chat: assistant-side bubbles with a small label
//! badge (for example "Coordinator"), written from outside any run.
use dioxus::prelude::*;
use orkestr_v2_contracts::{ConversationPost, ConversationPosts};
use orkestr_v2_ui::session_scope::SessionScope;
use serde_json::Value;

/// Read interval against a server without the live channel (the execution
/// poll's old cadence); with it, posts are read when they change.
const POLL_MS: u32 = 3000;
const PAGE: u16 = 50;

/// The newest posts of a conversation, oldest first, read again when the
/// live channel reports a change.
/// A server without the route or a failed read keeps the last good list.
pub fn use_conversation_posts(
    id: String,
    session_scope: Signal<SessionScope>,
) -> Signal<Vec<ConversationPost>> {
    let generation = session_scope.read().generation();
    let mut posts = use_signal(Vec::new);
    use_future(move || {
        let id = id.clone();
        async move {
            let path = format!("/api/v2/conversations/{id}/posts?limit={PAGE}");
            let mut since = None;
            loop {
                if !session_scope.read().is_current(generation) {
                    return;
                }
                if let Ok(page) = crate::transport::request::<ConversationPosts>(
                    "GET",
                    &path,
                    Value::Null,
                    "",
                    "",
                )
                .await
                {
                    if page.is_valid()
                        && page.conversation_id.to_string() == id
                        && *posts.peek() != page.posts
                    {
                        posts.set(page.posts);
                    }
                }
                since = Some(crate::live::wait(&path, since, POLL_MS).await.version);
            }
        }
    });
    posts
}

#[component]
pub fn PostBubble(
    conversation: String,
    post: ConversationPost,
    can_reply: bool,
    onexpired: EventHandler<()>,
) -> Element {
    rsx! { article { "data-post-id": "{post.id}", "data-post-author": "{post.author.as_str()}",
        strong { "Assistant" }
        span { class: "post-badge", "{post.label}" }
        if !can_reply {
            crate::copy_button::CopyButton { text: post.text.clone(), label: "Copy message", class: "message-copy" }
        }
        crate::rich_text_view::RichText { text: post.text.clone() }
        if can_reply {
            crate::message_actions_view::MessageMenu { message_id: post.id.to_string(),
                copy: Some(post.text.clone()),
                reply: Some(crate::message_actions_view::ReplyTarget { draft_key: conversation.clone(), composer: "composer".into(),
                    author: orkestr_v2_ui::chat_timeline::QuoteAuthor::Assistant, text: post.text.clone() }),
                onexpired }
        }
    } }
}
