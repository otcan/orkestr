use super::*;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::sync::OnceLock;

const TTL_MS: i64 = 15 * 60 * 1000;
const INVALID_TOKEN: ResourceError = ResourceError::Conflict("enrollment_plan_invalid");
const EXPIRED_TOKEN: ResourceError = ResourceError::Conflict("enrollment_plan_expired");

/// A read-only preview can issue a token without writing SQLite. An owner
/// browser session and the issuing Core process are both required to use it.
pub(super) struct PlanToken {
    pub(super) batch_id: Uuid,
    issued_ms: i64,
}

impl PlanToken {
    pub(super) fn new(issued_ms: i64) -> Self {
        Self {
            batch_id: Uuid::new_v4(),
            issued_ms,
        }
    }

    pub(super) fn expires_ms(&self) -> i64 {
        self.issued_ms.saturating_add(TTL_MS)
    }

    pub(super) fn parse(value: &str, now: i64) -> Result<(Self, [u8; 32])> {
        let mut parts = value.split('.');
        let batch_id: Uuid = parts
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or(INVALID_TOKEN)?;
        let issued_ms: i64 = parts
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or(INVALID_TOKEN)?;
        let mut digest = [0; 32];
        let hex = parts
            .next()
            .filter(|v| v.len() == 64 && v.is_ascii())
            .ok_or(INVALID_TOKEN)?;
        for (byte, offset) in digest.iter_mut().zip((0..hex.len()).step_by(2)) {
            *byte = u8::from_str_radix(&hex[offset..offset + 2], 16).map_err(|_| INVALID_TOKEN)?;
        }
        if parts.next().is_some() || batch_id.is_nil() || issued_ms > now {
            return Err(INVALID_TOKEN);
        }
        let token = Self {
            batch_id,
            issued_ms,
        };
        if now >= token.expires_ms() {
            return Err(EXPIRED_TOKEN);
        }
        Ok((token, digest))
    }

    fn mac(
        &self,
        owner: &OwnerId,
        credential: &str,
        request: &EnrollmentPlanRequest,
        items: &[EnrollmentPlanItem],
    ) -> Result<Hmac<Sha256>> {
        static SECRET: OnceLock<[u8; 32]> = OnceLock::new();
        let secret = SECRET.get_or_init(|| {
            let mut secret = [0; 32];
            secret[..16].copy_from_slice(Uuid::new_v4().as_bytes());
            secret[16..].copy_from_slice(Uuid::new_v4().as_bytes());
            secret
        });
        let mut mac = Hmac::<Sha256>::new_from_slice(secret).map_err(unavailable)?;
        let plan = serde_json::to_vec(&(
            owner,
            credential,
            self.batch_id,
            self.issued_ms,
            request,
            items,
        ))
        .map_err(unavailable)?;
        mac.update(&plan);
        Ok(mac)
    }

    pub(super) fn sign(
        &self,
        owner: &OwnerId,
        credential: &str,
        request: &EnrollmentPlanRequest,
        items: &[EnrollmentPlanItem],
    ) -> Result<String> {
        let digest = self
            .mac(owner, credential, request, items)?
            .finalize()
            .into_bytes();
        Ok(format!(
            "{}.{:}.{:x}",
            self.batch_id, self.issued_ms, digest
        ))
    }

    pub(super) fn verify(
        &self,
        owner: &OwnerId,
        credential: &str,
        request: &EnrollmentPlanRequest,
        items: &[EnrollmentPlanItem],
        digest: &[u8; 32],
    ) -> Result<()> {
        self.mac(owner, credential, request, items)?
            .verify_slice(digest)
            .map_err(|_| INVALID_TOKEN)
    }
}

#[test]
fn plans_are_bound_to_the_owner_session_and_content_and_expire_at_fifteen_minutes() {
    let owner = OwnerId(Uuid::new_v4());
    let credential = "synthetic-owner-session";
    let token = PlanToken::new(0);
    let request = EnrollmentPlanRequest::default();
    let item = EnrollmentPlanItem {
        conversation: TaskCenterConversation {
            id: ConversationId(Uuid::new_v4()),
            title: None,
        },
        wave: Some(1),
        action: EnrollmentPlanAction::Enroll,
        reason: "eligible work chat".into(),
    };
    let signed = token
        .sign(&owner, credential, &request, std::slice::from_ref(&item))
        .unwrap();
    let (fresh, signature) = PlanToken::parse(&signed, TTL_MS - 1).unwrap();
    assert!(fresh
        .verify(
            &owner,
            credential,
            &request,
            std::slice::from_ref(&item),
            &signature
        )
        .is_ok());
    for (session, action) in [
        ("other-session", EnrollmentPlanAction::Enroll),
        (credential, EnrollmentPlanAction::Skip),
    ] {
        let changed = EnrollmentPlanItem {
            action,
            ..item.clone()
        };
        assert!(matches!(
            fresh.verify(&owner, session, &request, &[changed], &signature),
            Err(ResourceError::Conflict("enrollment_plan_invalid"))
        ));
    }
    assert!(matches!(
        PlanToken::parse(&signed, TTL_MS),
        Err(ResourceError::Conflict("enrollment_plan_expired"))
    ));
}
