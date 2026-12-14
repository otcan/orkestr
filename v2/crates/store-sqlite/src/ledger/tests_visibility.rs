use super::tests_fixture::{ask, Lab};
use crate::WhatsAppChatIdentity;
use orkestr_v2_contracts::{task_center::ThreadListQuery, SidebarKey};

async fn check(lab: &Lab, shown: bool) {
    let owner = lab.case.owner();
    let credential = lab.case.browser();
    let snapshot = lab
        .store()
        .ledger_needs_you(credential, owner)
        .await
        .unwrap();
    let count = u32::from(shown);
    assert_eq!(snapshot.total, u64::from(count));
    assert_eq!(snapshot.items.len(), count as usize);
    assert_eq!(
        snapshot.by_conversation.get(&lab.c.to_string()).copied(),
        shown.then_some(1)
    );
    assert!(!snapshot.truncated);
    let overview = lab
        .store()
        .ledger_overview(credential, owner)
        .await
        .unwrap();
    assert_eq!(overview.open_requests, count);
    assert_eq!(overview.needs_you.len(), count as usize);
    if let Some(item) = snapshot.items.first() {
        assert_eq!(item.request.conversation_id, lab.c.0);
        assert_eq!(item.request.id, overview.needs_you[0].request.id);
    }
    let task_center = lab
        .store()
        .task_center_counters(credential, owner)
        .await
        .unwrap();
    assert_eq!(task_center.counters.needs_you, u64::from(count));
    let threads = lab
        .store()
        .task_center_threads(credential, owner, &ThreadListQuery::default())
        .await
        .unwrap();
    assert_eq!(
        threads
            .rows
            .iter()
            .find(|row| row.conversation.id == lab.c)
            .map(|row| row.counters.needs_you),
        shown.then_some(1)
    );
}

#[tokio::test]
async fn needs_you_links_only_questions_proven_in_the_accepted_final() {
    let lab = Lab::new().await;
    let named = ask("sample-format", None);
    let named_question = named.question.clone();
    let named = lab.open("open-format", named).await;
    let interim = ask("sample-title", None);
    let interim_question = interim.question.clone();
    let interim = lab.open("open-title", interim).await;
    let sent = ask("sample-order", None);
    let sent_question = sent.question.clone();
    let sent = lab.open("open-order", sent).await;
    sqlx::query("UPDATE ledger_requests SET delivery='sent' WHERE id=?")
        .bind(sent.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let owner = lab.case.owner();
    let credential = lab.case.browser();
    assert!(lab
        .store()
        .ledger_needs_you(credential, owner)
        .await
        .unwrap()
        .items
        .iter()
        .all(|item| item.question_anchor.is_none()));

    lab.case
        .finish_turn_with_parts(
            &lab.c,
            "publish-question",
            &[
                &format!("{} {interim_question}", interim.short_ref),
                &format!(
                    "{} is pending. **{}** {named_question}\n{} {sent_question}",
                    interim.short_ref, named.short_ref, sent.short_ref
                ),
            ],
        )
        .await;
    let replies = lab
        .store()
        .accepted_results_authenticated(credential, &lab.c, 0, 20)
        .await
        .unwrap()
        .results;
    let reply = replies.last().unwrap();
    let snapshot = lab
        .store()
        .ledger_needs_you(credential, owner)
        .await
        .unwrap();
    let question = snapshot
        .items
        .iter()
        .find(|item| item.request.id == named.id)
        .unwrap();
    let anchor = question.question_anchor.as_ref().unwrap();
    assert_eq!(anchor.completion_event_id, reply.completion_event_id);
    assert_eq!(anchor.acceptance_sequence, reply.acceptance_sequence);
    assert!(snapshot
        .items
        .iter()
        .find(|item| item.request.id == interim.id)
        .unwrap()
        .question_anchor
        .is_none());
    assert!(snapshot
        .items
        .iter()
        .find(|item| item.request.id == sent.id)
        .unwrap()
        .question_anchor
        .is_none());

    lab.store()
        .remove_provider_payload(owner, &lab.c, reply.payload_id.as_ref().unwrap())
        .await
        .unwrap();
    assert!(lab
        .store()
        .ledger_needs_you(credential, owner)
        .await
        .unwrap()
        .items
        .iter()
        .all(|item| item.question_anchor.is_none()));
}

#[tokio::test]
async fn needs_you_visibility_tracks_hide_unhide_and_archive() {
    let lab = Lab::new().await;
    lab.open("open", ask("test-question", None)).await;
    check(&lab, true).await;

    let owner = lab.case.owner();
    let credential = lab.case.browser();
    let native = SidebarKey::V2(lab.c.clone());
    for (hidden, shown) in [(true, false), (false, true)] {
        assert!(lab
            .store()
            .set_sidebar_hidden(credential, owner, &native, hidden, None)
            .await
            .unwrap());
        check(&lab, shown).await;
    }

    // The existing conversation stands for a provisioned V1 chat.
    let request = uuid::Uuid::new_v4().to_string();
    lab.store()
        .begin_whatsapp_chat(
            credential,
            owner,
            &WhatsAppChatIdentity {
                request_key: request.clone(),
                conversation_id: lab.c.clone(),
                name: "Synthetic chat".into(),
                v1_thread_id: "synthetic-thread".into(),
                remote_thread_id: lab.c.to_string(),
                workspace: None,
            },
        )
        .await
        .unwrap();
    let linked = SidebarKey::V1("synthetic-thread".into());
    for (hidden, shown) in [(true, false), (false, true)] {
        assert!(lab
            .store()
            .set_sidebar_hidden(credential, owner, &linked, hidden, None)
            .await
            .unwrap());
        check(&lab, shown).await;
    }

    let parent = lab.case.conversation("Synthetic-parent").await;
    sqlx::query("INSERT INTO conversation_lineage
        (owner_id,conversation_id,source_instance,source_thread_id,source_parent_thread_id,recorded_at_ms)
        VALUES(?1,?2,'synthetic-instance','synthetic-thread','synthetic-parent',1),
              (?1,?3,'synthetic-instance','synthetic-parent',NULL,1)")
        .bind(owner.to_string()).bind(lab.c.to_string()).bind(parent.to_string())
        .execute(&lab.store().pool).await.unwrap();
    let parent = SidebarKey::V2(parent);
    for (hidden, shown) in [(true, false), (false, true)] {
        assert!(lab
            .store()
            .set_sidebar_hidden(credential, owner, &parent, hidden, None)
            .await
            .unwrap());
        check(&lab, shown).await;
    }

    let archived = lab
        .store()
        .archive_whatsapp_chat(credential, owner, &request)
        .await
        .unwrap();
    assert!(archived.archived);
    check(&lab, false).await;
    let sidebar = lab
        .store()
        .sidebar_conversations(credential, owner)
        .await
        .unwrap();
    assert!(sidebar.hidden.contains(&native.to_string()));
    lab.finish().await;
}

#[tokio::test]
async fn needs_you_keeps_a_conversation_with_no_recorded_v1_source_or_parent() {
    let lab = Lab::new().await;
    lab.open("open", ask("test-question", None)).await;

    // This legacy registry alias has no lineage, import, or provision in Core.
    // The conversation's durable source and parent are both NULL.
    let owner = lab.case.owner();
    let credential = lab.case.browser();
    let alias = SidebarKey::V1("synthetic-registry-only".into());
    assert!(lab
        .store()
        .set_sidebar_hidden(credential, owner, &alias, true, None)
        .await
        .unwrap());
    check(&lab, true).await;

    let sidebar = lab
        .store()
        .sidebar_conversations(credential, owner)
        .await
        .unwrap();
    assert!(sidebar.hidden.contains(&alias.to_string()));
    assert!(!sidebar
        .hidden
        .contains(&SidebarKey::V2(lab.c.clone()).to_string()));
    lab.finish().await;
}
