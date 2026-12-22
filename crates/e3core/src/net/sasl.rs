// SPDX-License-Identifier: MPL-2.0
//! The initial responses for signing in, already base64. XOAUTH2 is Google's
//! and Microsoft's; OAUTHBEARER is RFC 7628's.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::mime::encoding::decode_base64;

pub fn plain(user: &str, password: &str) -> String {
    STANDARD.encode(format!("\0{user}\0{password}"))
}

/// How to sign in with an access token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenMechanism {
    XOAuth2,
    OAuthBearer,
}

impl TokenMechanism {
    pub fn name(self) -> &'static str {
        match self {
            TokenMechanism::XOAuth2 => "XOAUTH2",
            TokenMechanism::OAuthBearer => "OAUTHBEARER",
        }
    }

    pub fn initial(self, user: &str, token: &str, host: &str, port: u16) -> String {
        STANDARD.encode(match self {
            TokenMechanism::XOAuth2 => format!("user={user}\x01auth=Bearer {token}\x01\x01"),
            TokenMechanism::OAuthBearer => {
                format!("n,a={user},\x01host={host}\x01port={port}\x01auth=Bearer {token}\x01\x01")
            }
        })
    }

    /// What a client sends to a server's error challenge (a continuation
    /// holding JSON) so that the server ends the exchange with its failure:
    /// a single ^A (RFC 7628 3.2.3), or an empty line.
    pub fn abort(self) -> &'static str {
        match self {
            TokenMechanism::XOAuth2 => "",
            TokenMechanism::OAuthBearer => "AQ==",
        }
    }
}

/// The JSON a server sends in that challenge: "+ <base64>" (IMAP, POP3), or
/// the base64 alone (the text of an SMTP 334).
pub fn challenge_text(continuation: &[u8]) -> String {
    let b64 = continuation.trim_ascii();
    String::from_utf8_lossy(&decode_base64(b64.strip_prefix(b"+").unwrap_or(b64))).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Byte for byte: Google's XOAUTH2 example and RFC 7628's.
    #[test]
    fn examples() {
        let decoded = |m: TokenMechanism, user, token, host, port| {
            String::from_utf8(STANDARD.decode(m.initial(user, token, host, port)).unwrap()).unwrap()
        };
        assert_eq!(
            decoded(
                TokenMechanism::XOAuth2,
                "someuser@example.com",
                "ya29.vF9dft4qmTc2Nvb3RlckBhdHRhdmlzdGEuY29tCg",
                "",
                0
            ),
            "user=someuser@example.com\x01auth=Bearer ya29.vF9dft4qmTc2Nvb3RlckBhdHRhdmlzdGEuY29tCg\x01\x01"
        );
        assert_eq!(
            decoded(
                TokenMechanism::OAuthBearer,
                "user@example.com",
                "vF9dft4qmTc2Nvb3RlckBhbHRhdmlzdGEuY29tCg==",
                "server.example.com",
                143
            ),
            "n,a=user@example.com,\x01host=server.example.com\x01port=143\x01\
             auth=Bearer vF9dft4qmTc2Nvb3RlckBhbHRhdmlzdGEuY29tCg==\x01\x01"
        );
        for challenge in ["+ eyJzdGF0dXMiOiI0MDEifQ==", "eyJzdGF0dXMiOiI0MDEifQ=="] {
            assert_eq!(challenge_text(challenge.as_bytes()), r#"{"status":"401"}"#);
        }
        assert_eq!(plain("u", "p"), STANDARD.encode("\0u\0p"));
    }
}
