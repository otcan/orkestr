//! Expose the identity of the static bootstrap, independent of the API build.
use axum::http::HeaderValue;

pub(super) const HEADER: &str = "x-orkestr-ui-build";

pub(super) fn from_bootstrap(data: &[u8]) -> Option<HeaderValue> {
    let html = std::str::from_utf8(data).ok()?;
    let (_, tag) = html.split_once("<meta name=\"orkestr-ui-build\" content=\"")?;
    let (id, _) = tag.split_once("\">")?;
    let hex = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let valid = (id.len() == 64 && hex(id))
        || id
            .split_once('-')
            .is_some_and(|(js, wasm)| js.len() == 16 && wasm.len() == 16 && hex(js) && hex(wasm));
    valid
        .then_some(id)
        .and_then(|id| HeaderValue::from_str(id).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_only_a_valid_bootstrap_build() {
        use crate::static_ui::{respond, Asset, Assets};
        use axum::{
            body::Bytes,
            http::{HeaderMap, Method, StatusCode},
        };
        let id = "0123456789abcdef-abcdef0123456789";
        let html = format!("<meta name=\"orkestr-ui-build\" content=\"{id}\">");
        let assets = Assets::from([(
            "/index.html".into(),
            Asset::new("text/html", Bytes::from(html)),
        )]);
        let bootstrap = respond(
            Method::GET,
            "/".parse().unwrap(),
            &HeaderMap::new(),
            &assets,
        );
        assert_eq!(bootstrap.status(), StatusCode::OK);
        assert_eq!(bootstrap.headers()[HEADER], id);
        let missing = respond(
            Method::GET,
            "/missing".parse().unwrap(),
            &HeaderMap::new(),
            &assets,
        );
        assert!(!missing.headers().contains_key(HEADER));
        assert!(from_bootstrap(b"<meta name=\"orkestr-ui-build\" content=\"invalid\">").is_none());
    }
}
