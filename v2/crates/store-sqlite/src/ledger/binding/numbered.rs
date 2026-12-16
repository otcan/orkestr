use super::*;

/// Resolve the adapter's frozen footer evidence through the same owner path.
pub(super) async fn bind(
    tx: &mut Transaction<'_, Sqlite>,
    candidate: &Candidate,
    input: &OwnerInput,
    accepted: i64,
    evidence: &WhatsappLedgerReply,
) -> Result<Link> {
    use super::super::whatsapp_binding::{form, value};
    let words = if input.edit_notice.is_some() {
        body(&input.text)
    } else {
        &evidence.text
    };
    let Some((item, answer)) = form(evidence, words) else {
        return Ok(Link::unbound(
            if natural::delivered_sources(tx, candidate, evidence).await? {
                MessageBinding::Ambiguous
            } else {
                MessageBinding::None
            },
            None,
        ));
    };
    let Some((id, revision)) = resolve(
        tx,
        &candidate.owner,
        &candidate.conversation,
        item.number,
        accepted,
        accepted,
    )
    .await?
    else {
        return Ok(Link::unbound(
            if natural::delivered_sources(tx, candidate, evidence).await? {
                MessageBinding::Ambiguous
            } else {
                MessageBinding::None
            },
            None,
        ));
    };
    let request = load_request(tx, &candidate.owner, id).await?;
    if request.state != RequestState::Open {
        return Ok(Link::unbound(MessageBinding::None, None));
    }
    if revision != item.revision
        || request.revision != revision
        || request
            .expires_ms
            .is_some_and(|expires| expires <= now_ms())
        || !super::super::whatsapp::answerable(&request)
    {
        return Ok(
            if natural::delivered_sources(tx, candidate, evidence).await? {
                Link::unbound(MessageBinding::Ambiguous, Some(id))
            } else {
                Link::unbound(MessageBinding::None, None)
            },
        );
    }
    let source = super::super::request_source::source(tx, &request, &candidate.owner).await?;
    let value = if let Some(source) = source {
        if !natural::source_current(tx, candidate, &request, &source, accepted).await?
            || (input.edit_notice.is_none()
                && !super::super::whatsapp_binding::words_match(&input.text, &evidence.text))
        {
            return Ok(Link::unbound(MessageBinding::Ambiguous, Some(id)));
        }
        natural::value(&request, answer)
    } else {
        value(&request, answer)
    };
    let Some(value) = value else {
        return Ok(Link::unbound(
            if natural::discussion(answer) {
                MessageBinding::None
            } else {
                MessageBinding::Ambiguous
            },
            Some(id),
        ));
    };
    if !super::super::whatsapp_turn::fits(
        input.edit_notice.as_deref().unwrap_or(&input.text),
        item.number,
    ) {
        return Ok(Link::unbound(MessageBinding::None, None));
    }
    let named = Named {
        number: item.number,
        request: id,
        revision,
        quoted: evidence.quoted,
    };
    apply(tx, candidate, named, value).await
}
