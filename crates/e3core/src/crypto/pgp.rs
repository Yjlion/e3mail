// SPDX-License-Identifier: MPL-2.0
//! OpenPGP through Sequoia (ADR 0027), with an in-memory keyring. e3mail never
//! touches the person's GnuPG keyring: an account's keys live in its own
//! database and are loaded here.

use std::collections::BTreeMap;
use std::io::{Read, Write};

use openpgp::cert::prelude::*;
use openpgp::crypto::{KeyPair, SessionKey};
use openpgp::packet::{PKESK, Packet, SKESK};
use openpgp::parse::Parse;
use openpgp::parse::stream::*;
use openpgp::policy::StandardPolicy;
use openpgp::serialize::stream::{Armorer, Encryptor, LiteralWriter, Message, Signer};
use openpgp::serialize::{Serialize, SerializeInto};
use openpgp::types::{Features, KeyFlags, SymmetricAlgorithm};
use openpgp::{Cert, KeyHandle, Profile, armor};
use sequoia_openpgp as openpgp;

/// Compressed data can be a thousand times smaller than what it unpacks to.
/// No mail server takes a message anywhere near this.
const MAX_PLAINTEXT: u64 = 512 * 1024 * 1024;

/// A message with hidden recipients is tried against each of our keys this
/// many times at most; each try costs a public-key operation.
const MAX_HIDDEN_TRIES: usize = 1000;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no key {0}")]
    NoKey(String),
    #[error("the key {0} cannot be encrypted to")]
    CannotEncryptTo(String),
    #[error("the key {0} cannot sign")]
    CannotSign(String),
    /// None of our keys opens it.
    #[error("no key to decrypt this message")]
    NoDecryptionKey,
    #[error("the decrypted message is too large")]
    TooLarge,
    /// Not OpenPGP, damaged, or tampered with.
    #[error("OpenPGP: {0}")]
    OpenPgp(#[source] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        // Our own errors pass through Sequoia's callbacks unchanged.
        e.downcast::<Error>().unwrap_or_else(Error::OpenPgp)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::OpenPgp(e.into())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Decrypted {
    pub data: Vec<u8>,
    /// Was protected by encryption.
    pub encrypted: bool,
    /// Primary fingerprints of the good signatures.
    pub valid_signers: Vec<String>,
    /// Of bad and expired ones. A signature by a key we do not have is in
    /// neither list.
    pub invalid_signers: Vec<String>,
}

/// Upper case, without spaces: how fingerprints are stored and compared.
pub fn normalize_fingerprint(fpr: &str) -> String {
    fpr.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_ascii_uppercase()).collect()
}

/// Keys by the primary key's fingerprint.
#[derive(Default)]
pub struct Pgp {
    certs: BTreeMap<String, Cert>,
}

impl Pgp {
    pub fn new() -> Self {
        Self::default()
    }

    /// An Ed25519 primary for signing and a Curve25519 subkey for encryption,
    /// no expiry, unprotected (the database holding it is what gets
    /// protected). Returns the fingerprint.
    ///
    /// GnuPG 2.4 reads neither version 6 keys nor SEIPDv2, which are
    /// Sequoia's defaults, so the key is made as RFC 4880 has it and does not
    /// say it can take anything newer.
    pub fn generate(&mut self, user_id: &str) -> Result<String> {
        let (cert, _revocation) = CertBuilder::new()
            .set_profile(Profile::RFC4880)?
            .set_features(Features::empty().set_seipdv1())?
            .set_cipher_suite(CipherSuite::Cv25519)
            .set_validity_period(None)
            // The primary signs, since the minimal key Autocrypt sends has no
            // room for a signing subkey.
            .set_primary_key_flags(KeyFlags::empty().set_certification().set_signing())
            .add_subkey(KeyFlags::empty().set_transport_encryption().set_storage_encryption(), None, None)
            .add_userid(user_id)
            .generate()?;
        let fpr = cert.fingerprint().to_hex();
        self.certs.insert(fpr.clone(), cert);
        Ok(fpr)
    }

    /// Imports the public part of keys from anywhere. Returns the primary
    /// fingerprints that were in the data.
    ///
    /// Secrets in it are ignored: fingerprints are public, so a key from a
    /// mail header could otherwise put a broken secret in place of ours.
    pub fn import(&mut self, data: &[u8]) -> Result<Vec<String>> {
        self.import_with(data, |ours, theirs| ours.merge_public(theirs), Cert::strip_secret_key_material)
    }

    /// Imports keys with their secrets, from the database or a backup.
    pub fn import_secret(&mut self, data: &[u8]) -> Result<Vec<String>> {
        self.import_with(data, |ours, theirs| ours.merge_public_and_secret(theirs), |cert| cert)
    }

    fn import_with(
        &mut self,
        data: &[u8],
        merge: impl Fn(Cert, Cert) -> anyhow::Result<Cert>,
        prepare: impl Fn(Cert) -> Cert,
    ) -> Result<Vec<String>> {
        let mut fprs = Vec::new();
        let mut failed = None;
        // What cannot be read is skipped, as long as something can.
        for cert in CertParser::from_bytes(data)? {
            let cert = match cert {
                Ok(cert) => prepare(cert),
                Err(e) => {
                    failed = Some(e);
                    continue;
                }
            };
            let fpr = cert.fingerprint().to_hex();
            let merged = match self.certs.get(&fpr) {
                Some(known) => merge(known.clone(), cert)?,
                None => cert,
            };
            self.certs.insert(fpr.clone(), merged);
            if !fprs.contains(&fpr) {
                fprs.push(fpr);
            }
        }
        match failed {
            Some(e) if fprs.is_empty() => Err(e.into()),
            _ => Ok(fprs),
        }
    }

    fn cert(&self, fpr: &str) -> Result<&Cert> {
        self.certs.get(&normalize_fingerprint(fpr)).ok_or_else(|| Error::NoKey(fpr.to_owned()))
    }

    /// Without any secret.
    pub fn export_public(&self, fpr: &str) -> Result<Vec<u8>> {
        Ok(self.cert(fpr)?.to_vec()?)
    }

    pub fn export_public_armored(&self, fpr: &str) -> Result<Vec<u8>> {
        Ok(self.cert(fpr)?.armored().to_vec()?)
    }

    pub fn export_secret(&self, fpr: &str) -> Result<Vec<u8>> {
        let cert = self.cert(fpr)?;
        if !cert.is_tsk() {
            return Err(Error::NoKey(fpr.to_owned()));
        }
        Ok(cert.as_tsk().to_vec()?)
    }

    /// The minimal key Autocrypt wants: the primary, one user id (the one
    /// naming `addr`, if any) and the encryption subkey. All of the public
    /// key if it has no such parts.
    pub fn export_autocrypt(&self, fpr: &str, addr: &str) -> Result<Vec<u8>> {
        let policy = StandardPolicy::new();
        let cert = self.cert(fpr)?;
        let addr = addr.to_lowercase();
        let Ok(valid) = cert.with_policy(&policy, None) else { return self.export_public(fpr) };
        let names_addr =
            |u: &ValidUserIDAmalgamation| String::from_utf8_lossy(u.userid().value()).to_lowercase().contains(&addr);
        let uid = valid.userids().find(names_addr).or_else(|| valid.userids().next());
        let subkey = valid
            .keys()
            .subkeys()
            .supported()
            .alive()
            .revoked(false)
            .for_transport_encryption()
            .for_storage_encryption()
            .max_by_key(|k| k.key().creation_time());
        let (Some(uid), Some(subkey)) = (uid, subkey) else { return self.export_public(fpr) };
        let mut out = Vec::new();
        for packet in [
            Packet::from(cert.primary_key().key().clone()),
            uid.userid().clone().into(),
            uid.binding_signature().clone().into(),
            subkey.key().clone().parts_into_public().role_into_subordinate().into(),
            subkey.binding_signature().clone().into(),
        ] {
            packet.serialize(&mut out)?;
        }
        Ok(out)
    }

    pub fn has_key(&self, fpr: &str) -> bool {
        self.cert(fpr).is_ok()
    }

    pub fn has_secret(&self, fpr: &str) -> bool {
        self.cert(fpr).is_ok_and(|c| c.primary_key().key().has_secret())
    }

    /// Present, valid, and has a usable encryption (sub)key.
    pub fn can_encrypt_to(&self, fpr: &str) -> bool {
        self.cert(fpr).is_ok_and(|c| encryption_keys(c, &StandardPolicy::new()).next().is_some())
    }

    /// Encrypts to every recipient, and signs with `signer` if there is one.
    /// ASCII-armored.
    pub fn encrypt(&self, plain: &[u8], recipients: &[&str], signer: Option<&str>) -> Result<Vec<u8>> {
        let policy = StandardPolicy::new();
        let mut keys = Vec::new();
        for fpr in recipients {
            let before = keys.len();
            keys.extend(encryption_keys(self.cert(fpr)?, &policy));
            if keys.len() == before {
                return Err(Error::CannotEncryptTo((*fpr).to_owned()));
            }
        }
        let signer = signer.map(|fpr| self.signer(fpr)).transpose()?;
        let mut out = Vec::new();
        let message = Armorer::new(Message::new(&mut out)).build()?;
        let mut message =
            Encryptor::for_recipients(message, keys).symmetric_algo(SymmetricAlgorithm::AES256).build()?;
        if let Some(signer) = signer {
            message = Signer::new(message, signer)?.build()?;
        }
        let mut message = LiteralWriter::new(message).build()?;
        message.write_all(plain)?;
        message.finalize()?;
        Ok(out)
    }

    fn signer(&self, fpr: &str) -> Result<KeyPair> {
        let policy = StandardPolicy::new();
        let key = self
            .cert(fpr)?
            .keys()
            .with_policy(&policy, None)
            .supported()
            .alive()
            .revoked(false)
            .for_signing()
            .unencrypted_secret()
            .next()
            .ok_or_else(|| Error::CannotSign(fpr.to_owned()))?;
        Ok(key.key().clone().into_keypair()?)
    }

    /// Decrypts and verifies: a PGP MESSAGE, encrypted or only signed, or
    /// cleartext-signed text. A bad signature still yields the text; what
    /// cannot be decrypted, or was changed on the way, is an error.
    pub fn decrypt(&self, data: &[u8]) -> Result<Decrypted> {
        let policy = StandardPolicy::new();
        let helper = Helper { pgp: self, found: Decrypted::default() };
        let mut out = Vec::new();
        let mut found = if is_encrypted(data) {
            let mut reader = DecryptorBuilder::from_bytes(data)?.with_policy(&policy, None, helper)?;
            read_limited(&mut reader, &mut out)?;
            reader.into_helper().found
        } else {
            let mut reader = VerifierBuilder::from_bytes(data)?.with_policy(&policy, None, helper)?;
            read_limited(&mut reader, &mut out)?;
            reader.into_helper().found
        };
        found.data = out;
        Ok(found)
    }

    /// A cleartext-signed message (inline PGP), as older clients send.
    pub fn sign_cleartext(&self, text: &[u8], signer: &str) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut message = Signer::new(Message::new(&mut out), self.signer(signer)?)?.cleartext().build()?;
        message.write_all(text)?;
        message.finalize()?;
        Ok(out)
    }

    /// A detached signature (multipart/signed, RFC 3156), ASCII-armored.
    pub fn sign_detached(&self, data: &[u8], signer: &str) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let message = Armorer::new(Message::new(&mut out)).kind(armor::Kind::Signature).build()?;
        let mut message = Signer::new(message, self.signer(signer)?)?.detached().build()?;
        message.write_all(data)?;
        message.finalize()?;
        Ok(out)
    }

    /// Primary fingerprints of the good signatures over `data`. Fails only
    /// when the signature cannot be read at all.
    pub fn verify_detached(&self, data: &[u8], signature: &[u8]) -> Result<Vec<String>> {
        let policy = StandardPolicy::new();
        let helper = Helper { pgp: self, found: Decrypted::default() };
        let mut verifier = DetachedVerifierBuilder::from_bytes(signature)?.with_policy(&policy, None, helper)?;
        verifier.verify_bytes(data)?;
        Ok(verifier.into_helper().found.valid_signers)
    }
}

/// Every usable encryption key of a certificate. Peers with several (one per
/// device, say) can read the message with any.
fn encryption_keys<'a>(
    cert: &'a Cert,
    policy: &'a StandardPolicy<'a>,
) -> impl Iterator<Item = ValidErasedKeyAmalgamation<'a, openpgp::packet::key::PublicParts>> {
    cert.keys()
        .with_policy(policy, None)
        .supported()
        .alive()
        .revoked(false)
        .for_transport_encryption()
        .for_storage_encryption()
}

/// Whether the outermost packet is one of an encrypted message.
fn is_encrypted(data: &[u8]) -> bool {
    use openpgp::packet::Tag;
    use openpgp::parse::{PacketParser, PacketParserResult};
    match PacketParser::from_bytes(data) {
        Ok(PacketParserResult::Some(pp)) => {
            matches!(pp.packet.tag(), Tag::PKESK | Tag::SKESK | Tag::SEIP | Tag::AED | Tag::SED)
        }
        _ => false,
    }
}

fn read_limited(reader: &mut (impl Read + ?Sized), out: &mut Vec<u8>) -> Result<()> {
    if reader.take(MAX_PLAINTEXT + 1).read_to_end(out)? as u64 > MAX_PLAINTEXT {
        return Err(Error::TooLarge);
    }
    Ok(())
}

struct Helper<'a> {
    pgp: &'a Pgp,
    found: Decrypted,
}

impl VerificationHelper for Helper<'_> {
    fn get_certs(&mut self, ids: &[KeyHandle]) -> openpgp::Result<Vec<Cert>> {
        let wanted = |cert: &&Cert| cert.keys().any(|k| ids.iter().any(|id| id.aliases(k.key().key_handle())));
        Ok(self.pgp.certs.values().filter(wanted).cloned().collect())
    }

    /// Never fails: whom to believe is the caller's decision.
    fn check(&mut self, structure: MessageStructure) -> openpgp::Result<()> {
        let mut add = |valid: bool, cert: &Cert| {
            let fpr = cert.fingerprint().to_hex();
            let list = if valid { &mut self.found.valid_signers } else { &mut self.found.invalid_signers };
            if !list.contains(&fpr) {
                list.push(fpr);
            }
        };
        for layer in structure {
            match layer {
                MessageLayer::Encryption { .. } => self.found.encrypted = true,
                MessageLayer::Compression { .. } => {}
                MessageLayer::SignatureGroup { results } => {
                    for result in results {
                        match result {
                            Ok(good) => add(true, good.ka.cert()),
                            Err(VerificationError::BadKey { ka, .. } | VerificationError::BadSignature { ka, .. }) => {
                                add(false, ka.cert())
                            }
                            Err(VerificationError::UnboundKey { cert, .. }) => add(false, cert),
                            Err(_) => {}
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl DecryptionHelper for Helper<'_> {
    fn decrypt(
        &mut self,
        pkesks: &[PKESK],
        _: &[SKESK],
        algo: Option<SymmetricAlgorithm>,
        decrypt: &mut dyn FnMut(Option<SymmetricAlgorithm>, &SessionKey) -> bool,
    ) -> openpgp::Result<Option<Cert>> {
        // Every secret key we have, whatever its expiry or revocation says:
        // old mail stays readable.
        let mut ours = Vec::new();
        for cert in self.pgp.certs.values().filter(|c| c.is_tsk()) {
            for ka in cert.keys().unencrypted_secret() {
                if ka.key().pk_algo().for_encryption() {
                    ours.push((cert, ka.key().key_handle(), ka.key().clone().into_keypair()?));
                }
            }
        }
        // Those that name one of our keys, then those that name none: Delta
        // Chat hides whom every message is for.
        let (hidden, named): (Vec<_>, Vec<_>) = pkesks.iter().partition(|p| p.recipient().is_none());
        for pkesk in named.into_iter().chain(hidden.into_iter().take(MAX_HIDDEN_TRIES)) {
            for (cert, handle, pair) in &mut ours {
                if pkesk.recipient().is_none_or(|r| r.aliases(&*handle))
                    && pkesk.decrypt(pair, algo).is_some_and(|(algo, key)| decrypt(algo, &key))
                {
                    return Ok(Some(cert.clone()));
                }
            }
        }
        Err(Error::NoDecryptionKey.into())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::{Command, Stdio};

    use super::*;
    use crate::crypto::autocrypt;

    fn with_key(user_id: &str) -> (Pgp, String) {
        let mut pgp = Pgp::new();
        let fpr = pgp.generate(user_id).unwrap();
        (pgp, fpr)
    }

    #[test]
    fn round_trip_between_two_keyrings() {
        let (mut alice, a) = with_key("<alice@x.test>");
        let (mut bob, b) = with_key("<bob@x.test>");
        assert_eq!(a.len(), 40);
        assert!(alice.has_secret(&a));

        // Exchange the minimal Autocrypt keys, as headers would.
        let minimal = bob.export_autocrypt(&b, "bob@x.test").unwrap();
        let header = autocrypt::format("bob@x.test", &minimal, true);
        let parsed = autocrypt::select([header.as_bytes()], "Bob@X.test").unwrap();
        assert!(parsed.prefer_encrypt);
        assert_eq!(alice.import(&parsed.keydata).unwrap(), [b.as_str()]);
        assert!(alice.can_encrypt_to(&b));
        assert!(!alice.has_secret(&b));
        bob.import(&alice.export_autocrypt(&a, "alice@x.test").unwrap()).unwrap();

        let secret = b"Subject: inner\r\n\r\nthe plan\r\n";
        let armored = alice.encrypt(secret, &[&b, &a], Some(&a)).unwrap();
        assert!(armored.starts_with(b"-----BEGIN PGP MESSAGE-----"));
        assert!(!String::from_utf8_lossy(&armored).contains("the plan"));

        let d = bob.decrypt(&armored).unwrap();
        let expected =
            Decrypted { data: secret.to_vec(), encrypted: true, valid_signers: vec![a], invalid_signers: vec![] };
        assert_eq!(d, expected);
        // The sender's copy decrypts for the sender too.
        assert_eq!(alice.decrypt(&armored).unwrap(), expected);
    }

    #[test]
    fn the_autocrypt_key_is_minimal() {
        let (mut pgp, fpr) = with_key("<first@x.test>");
        let cert = pgp.certs[&fpr].clone();
        let mut signer = cert.primary_key().key().clone().parts_into_secret().unwrap().into_keypair().unwrap();
        let uid = openpgp::packet::UserID::from("Second <second@x.test>");
        let template =
            openpgp::packet::signature::SignatureBuilder::new(openpgp::types::SignatureType::PositiveCertification)
                .set_key_flags(KeyFlags::empty().set_certification().set_signing())
                .unwrap();
        let binding = uid.bind(&mut signer, &cert, template).unwrap();
        pgp.certs.insert(fpr.clone(), cert.insert_packets([Packet::from(uid), binding.into()]).unwrap().0);

        let minimal = Cert::from_bytes(&pgp.export_autocrypt(&fpr, "SECOND@x.test").unwrap()).unwrap();
        let uids: Vec<_> = minimal.userids().map(|u| u.userid().to_string()).collect();
        assert_eq!(uids, ["Second <second@x.test>"]);
        assert_eq!(minimal.keys().subkeys().count(), 1);
        assert!(!minimal.is_tsk());
        assert!(!Cert::from_bytes(&pgp.export_public(&fpr).unwrap()).unwrap().is_tsk());
    }

    #[test]
    fn errors_say_what_is_missing() {
        let (mut alice, a) = with_key("<alice@x.test>");
        let (bob, b) = with_key("<bob@x.test>");
        assert!(matches!(alice.encrypt(b"x", &[&b], None), Err(Error::NoKey(f)) if f == b));
        alice.import(&bob.export_public(&b).unwrap()).unwrap();
        assert!(matches!(alice.encrypt(b"x", &[&a], Some(&b)), Err(Error::CannotSign(f)) if f == b));
        assert!(matches!(alice.export_secret(&b), Err(Error::NoKey(_))));

        let armored = alice.encrypt(b"x", &[&b], None).unwrap();
        assert!(matches!(Pgp::new().decrypt(&armored), Err(Error::NoDecryptionKey)));
        assert!(matches!(alice.decrypt(&armored), Err(Error::NoDecryptionKey)));
        assert!(matches!(alice.decrypt(b"not PGP"), Err(Error::OpenPgp(_))));
        assert!(alice.decrypt(b"").is_err());
        assert!(alice.import(b"not a key").is_err());
        assert!(alice.verify_detached(b"x", b"not a signature").is_err());
    }

    #[test]
    fn a_changed_message_is_refused() {
        let (alice, a) = with_key("<alice@x.test>");
        let armored = alice.encrypt(&[b'x'; 2000], &[&a], Some(&a)).unwrap();
        let mut reader = armor::Reader::from_bytes(&armored, None);
        let mut binary = Vec::new();
        reader.read_to_end(&mut binary).unwrap();
        assert!(alice.decrypt(&binary).is_ok());
        for at in [binary.len() - 1, binary.len() - 500, binary.len() / 2] {
            let mut changed = binary.clone();
            changed[at] ^= 1;
            assert!(alice.decrypt(&changed).is_err(), "{at}");
        }
        assert!(alice.decrypt(&binary[..binary.len() - 100]).is_err());
    }

    #[test]
    fn an_unknown_signer_is_not_valid() {
        let (mut alice, a) = with_key("<alice@x.test>");
        let (bob, b) = with_key("<bob@x.test>");
        alice.import(&bob.export_public(&b).unwrap()).unwrap();
        // Bob never learned Alice's key, so her signature cannot count.
        let d = bob.decrypt(&alice.encrypt(b"hello", &[&b], Some(&a)).unwrap()).unwrap();
        assert_eq!(d.data, b"hello");
        assert!(d.valid_signers.is_empty() && d.invalid_signers.is_empty());
    }

    /// A key arriving in a mail header must not touch our secret.
    #[test]
    fn a_public_import_cannot_replace_a_secret() {
        let (mut alice, a) = with_key("<alice@x.test>");
        let ours = alice.export_secret(&a).unwrap();
        // The same public key, with somebody else's secret in it.
        let (other, o) = with_key("<other@x.test>");
        let public = alice.certs[&a].clone().strip_secret_key_material();
        let stolen = other.certs[&o].primary_key().key().clone().parts_into_secret().unwrap();
        let (key, _) = public.primary_key().key().clone().add_secret(stolen.secret().clone());
        let forged = public.insert_packets([Packet::from(key)]).unwrap().0;
        assert!(forged.is_tsk());
        let forged = forged.as_tsk().to_vec().unwrap();

        assert_eq!(alice.import(&forged).unwrap(), [a.as_str()]);
        assert_eq!(alice.export_secret(&a).unwrap(), ours);
        let mut fresh = Pgp::new();
        fresh.import(&ours).unwrap();
        assert!(fresh.has_key(&a) && !fresh.has_secret(&a));
        fresh.import_secret(&ours).unwrap();
        assert!(fresh.has_secret(&a));
        assert_eq!(fresh.export_secret(&a).unwrap(), ours);
    }

    #[test]
    fn signatures_without_encryption() {
        let (alice, a) = with_key("<alice@x.test>");
        let text = b"- dash\nPay 5 EUR\n";
        let signed = String::from_utf8(alice.sign_cleartext(text, &a).unwrap()).unwrap();
        assert!(signed.starts_with("-----BEGIN PGP SIGNED MESSAGE-----") && signed.contains("\n- - dash"));
        let d = alice.decrypt(signed.as_bytes()).unwrap();
        assert_eq!((d.encrypted, &d.valid_signers), (false, &vec![a.clone()]));
        assert!(d.data.starts_with(b"- dash"));
        let d = alice.decrypt(signed.replace("Pay 5", "Pay 500").as_bytes()).unwrap();
        assert_eq!((d.valid_signers, d.invalid_signers), (vec![], vec![a.clone()]));

        let signature = alice.sign_detached(text, &a).unwrap();
        assert!(signature.starts_with(b"-----BEGIN PGP SIGNATURE-----"));
        assert_eq!(alice.verify_detached(text, &signature).unwrap(), [a.as_str()]);
        assert!(alice.verify_detached(b"other", &signature).unwrap().is_empty());
        assert!(Pgp::new().verify_detached(text, &signature).unwrap().is_empty());

        // A signed message that is not encrypted.
        let mut out = Vec::new();
        let message = Signer::new(Message::new(&mut out), alice.signer(&a).unwrap()).unwrap().build().unwrap();
        let mut message = LiteralWriter::new(message).build().unwrap();
        message.write_all(text).unwrap();
        message.finalize().unwrap();
        let d = alice.decrypt(&out).unwrap();
        assert_eq!((d.data.as_slice(), d.encrypted, d.valid_signers), (text.as_slice(), false, vec![a]));
    }

    #[test]
    fn fingerprints_are_normalized() {
        assert_eq!(normalize_fingerprint("ab cd  12"), "ABCD12");
        let (alice, a) = with_key("<alice@x.test>");
        assert!(alice.has_key(&a.to_lowercase()));
    }

    /// GnuPG, in a home of its own. A second OpenPGP implementation must read
    /// what we write, and the other way round. None: not installed, which
    /// E3MAIL_REQUIRE_GPG makes a failure, so CI cannot skip this unseen.
    struct Gpg(tempfile::TempDir);

    impl Gpg {
        fn new() -> Option<Self> {
            let found = Command::new("gpg").arg("--version").output().is_ok_and(|o| o.status.success());
            if !found {
                let required = std::env::var_os("E3MAIL_REQUIRE_GPG").is_some_and(|v| !v.is_empty());
                assert!(!required, "gpg is not installed");
                eprintln!("skipped: gpg is not installed");
                return None;
            }
            let home = tempfile::tempdir().unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            Some(Gpg(home))
        }

        fn home(&self) -> &Path {
            self.0.path()
        }

        /// Returns stdout and stderr. The home directory is given relative to
        /// gpg's working directory: the MSYS gpg that Git for Windows ships
        /// reads "C:\\..." as a relative path.
        fn run(&self, args: &[&str], input: &[u8]) -> (Vec<u8>, String) {
            let mut child = Command::new("gpg")
                .current_dir(self.home())
                .args(["--homedir", ".", "--batch", "--yes", "--trust-model", "always"])
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            // Everything given is far below what a pipe holds.
            child.stdin.take().unwrap().write_all(input).unwrap();
            let out = child.wait_with_output().unwrap();
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            assert!(out.status.success(), "gpg {args:?}: {err}");
            (out.stdout, err)
        }
    }

    impl Drop for Gpg {
        fn drop(&mut self) {
            let _ = Command::new("gpgconf")
                .current_dir(self.home())
                .args(["--homedir", ".", "--kill", "all"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    #[test]
    fn gnupg_reads_us_and_we_read_it() {
        let Some(gpg) = Gpg::new() else { return };
        let (mut us, ours) = with_key("<us@x.test>");
        let (them, theirs) = with_key("<them@x.test>");
        us.import(&them.export_public(&theirs).unwrap()).unwrap();
        gpg.run(&["--import"], &them.export_secret(&theirs).unwrap());
        gpg.run(&["--import"], &us.export_autocrypt(&ours, "us@x.test").unwrap());

        let message = us.encrypt(b"interop body", &[&theirs, &ours], Some(&ours)).unwrap();
        let (out, status) = gpg.run(&["--status-fd", "2", "--decrypt"], &message);
        assert_eq!(out, b"interop body");
        assert!(status.contains("DECRYPTION_OKAY") && status.contains("VALIDSIG"), "{status}");

        // Compressed, as gpg does by default, and in the other ways it can.
        for algo in ["zip", "zlib", "bzip2", "none"] {
            let args = ["--compress-algo", algo, "-u", &theirs, "-r", &ours, "--armor", "--sign", "--encrypt"];
            let (message, _) = gpg.run(&args, &b"back ".repeat(100));
            let d = us.decrypt(&message).unwrap();
            assert_eq!(d.data, b"back ".repeat(100), "{algo}");
            assert_eq!((d.encrypted, d.valid_signers), (true, vec![theirs.clone()]), "{algo}");
        }
    }

    /// multipart/signed, both ways.
    #[test]
    fn gnupg_detached_signatures() {
        let Some(gpg) = Gpg::new() else { return };
        let (mut us, ours) = with_key("<us@x.test>");
        let (them, theirs) = with_key("<them@x.test>");
        gpg.run(&["--import"], &them.export_secret(&theirs).unwrap());
        gpg.run(&["--import"], &us.export_public(&ours).unwrap());
        us.import(&them.export_public(&theirs).unwrap()).unwrap();
        let part = b"Content-Type: text/plain; charset=utf-8\r\n\r\nsigned by gpg\r\n";

        let (signature, _) = gpg.run(&["--armor", "-u", &theirs, "--detach-sign"], part);
        assert_eq!(us.verify_detached(part, &signature).unwrap(), [theirs.as_str()]);
        assert!(us.verify_detached(b"something else", &signature).unwrap().is_empty());

        std::fs::write(gpg.home().join("part.txt"), part).unwrap();
        std::fs::write(gpg.home().join("part.asc"), us.sign_detached(part, &ours).unwrap()).unwrap();
        let (_, status) = gpg.run(&["--status-fd", "2", "--verify", "part.asc", "part.txt"], b"");
        assert!(status.contains("VALIDSIG"), "{status}");
    }

    /// As Delta Chat sends: every session key packet names key id 0, and the
    /// reader tries its own keys.
    #[test]
    fn gnupg_hidden_recipients() {
        let Some(gpg) = Gpg::new() else { return };
        let (us, ours) = with_key("<us@x.test>");
        let (other, others) = with_key("<other@x.test>");
        let (third, _) = with_key("<third@x.test>");
        gpg.run(&["--import"], &us.export_public(&ours).unwrap());
        gpg.run(&["--import"], &other.export_public(&others).unwrap());

        let (one, _) = gpg.run(&["--throw-keyids", "-r", &ours, "--encrypt"], b"for nobody in particular");
        let d = us.decrypt(&one).unwrap();
        assert_eq!((d.data.as_slice(), d.encrypted), (b"for nobody in particular".as_slice(), true));
        assert!(matches!(other.decrypt(&one), Err(Error::NoDecryptionKey)));

        // Ours second, after the sender's own.
        let (two, _) = gpg.run(&["--throw-keyids", "-r", &others, "-r", &ours, "--encrypt"], b"second in line");
        assert_eq!(us.decrypt(&two).unwrap().data, b"second in line");
        assert_eq!(other.decrypt(&two).unwrap().data, b"second in line");
        assert!(matches!(third.decrypt(&two), Err(Error::NoDecryptionKey)));
    }

    /// Inline PGP.
    #[test]
    fn gnupg_clearsigned() {
        let Some(gpg) = Gpg::new() else { return };
        let (them, theirs) = with_key("<them@x.test>");
        gpg.run(&["--import"], &them.export_secret(&theirs).unwrap());
        let (signed, _) = gpg.run(&["-u", &theirs, "--clearsign"], b"- a line with a dash\nPay 5 EUR\n");

        // Without their key: the text, and no valid signer.
        let mut us = Pgp::new();
        let d = us.decrypt(&signed).unwrap();
        assert!(d.valid_signers.is_empty() && !d.encrypted);
        assert!(String::from_utf8_lossy(&d.data).contains("Pay 5 EUR"));

        us.import(&them.export_public(&theirs).unwrap()).unwrap();
        let d = us.decrypt(&signed).unwrap();
        assert_eq!(d.valid_signers, [theirs.as_str()]);
        assert!(d.data.starts_with(b"- a line with a dash"));
        let changed = String::from_utf8(signed).unwrap().replace("Pay 5", "Pay 500");
        assert!(us.decrypt(changed.as_bytes()).unwrap().valid_signers.is_empty());

        // And ours, read by gpg.
        let (_, status) =
            gpg.run(&["--status-fd", "2", "--verify"], &them.sign_cleartext(b"- x\ny\n", &theirs).unwrap());
        assert!(status.contains("VALIDSIG"), "{status}");
    }
}
