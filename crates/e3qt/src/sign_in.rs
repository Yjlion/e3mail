// SPDX-License-Identifier: MPL-2.0
//! Signing in with a provider, in the browser (ADR 0019).

use e3core::net::oauth::{Provider, SignIn, SignInError, Tokens};

use crate::words;

/// `open` shows the provider's page. The answer comes to a port on this
/// device; the QML engine's own network stays closed (ADR 0009).
pub async fn in_browser(
    provider: Provider,
    hint: &str,
    open: impl FnOnce(String) + Send,
) -> Result<Tokens, SignInError> {
    let signing_in = SignIn::start(provider, hint).await?;
    open(signing_in.url.clone());
    signing_in.finish(&words::signed_in_page()).await
}

/// The address that signed in, if it is another than the one asked for. Not
/// every provider says which one it was.
pub fn other<'a>(tokens: &'a Tokens, addr: &str) -> Option<&'a str> {
    tokens.email.as_deref().filter(|e| !e.eq_ignore_ascii_case(addr.trim()))
}
