// Coordinator output is posted outside Deep runs. Reading the owner timeline
// must never acknowledge delivery on behalf of the WhatsApp adapter.
export function coordinatorPosts(session, target) {
  const id = target.conversationId;
  let previous = new Set();
  let initialized = false;
  return async (emit, history = 0, pendingSequence = 0) => {
    const response = await session.call("GET", `/api/v2/conversations/${id}/posts?limit=100`);
    const page = response.json;
    if (response.status !== 200 || page?.conversation_id !== id || !Array.isArray(page.posts)) {
      throw new Error("Coordinator posts unavailable");
    }
    const posts = page.posts.filter((post) => post.conversation_id === id && post.id);
    // Keep an overlapping page, including equal-millisecond posts. Never use a
    // timestamp alone as a cursor. Disclose a gap if the entire page rolled.
    if (initialized && previous.size && posts.length === 100 && !posts.some((p) => previous.has(p.id))) {
      emit("Some earlier posts may be missing. Check the conversation history.\n");
    }
    const unseen = posts.filter((post) => post.author === "coordinator" &&
      typeof post.text === "string" && !previous.has(post.id));
    // A coordinator can attach after the terminal opens. A fast reply to the
    // input that switched us to posts is live even with --history 0.
    const firstLive = !initialized && pendingSequence > 0;
    const visible = initialized ? unseen : firstLive
      ? unseen.filter((post) => post.after_sequence >= pendingSequence)
      : history > 0 ? unseen.slice(-history) : [];
    for (const post of visible) {
      const label = post.label || "Coordinator";
      const model = post.model ? ` · ${post.model}` : "";
      const progress = post.request_key?.startsWith("codex-coordinator-status-");
      emit(`\n-- ${label}${model}${initialized || firstLive ? "" : " (earlier)"}\n${post.text.trimEnd()}\n\n`,
        { final_answer: !progress && !label.endsWith(" · Answer part"), after_sequence: post.after_sequence });
    }
    previous = new Set(posts.map((post) => post.id));
    initialized = true;
  };
}
