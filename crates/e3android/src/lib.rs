// SPDX-License-Identifier: MPL-2.0
//! What the engine asks of Android, through E3System.java
//! (packaging/android): secrets under a key in the Keystore, and whether
//! Android trusts a server's certificate. Empty on other systems.
//!
//! A crate of its own so that it can be checked without an NDK:
//! `cargo clippy -p e3android --target aarch64-linux-android`.
#![cfg(target_os = "android")]
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::{Arc, OnceLock};

use jni::errors::Error;
use jni::objects::{Global, JClass, JClassLoader, JObject, JString, JValue};
use jni::{Env, JavaVM, jni_sig, jni_str};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::verify_server_name;
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{CertificateError, DigitallySignedStruct, SignatureScheme};

struct Android {
    vm: JavaVM,
    context: Global<JObject<'static>>,
    system: Global<JClass<'static>>,
}

static ANDROID: OnceLock<Android> = OnceLock::new();

/// Before anything else here. Later calls do nothing.
///
/// # Safety
/// `vm` is the process's JavaVM, and `context` a reference to the
/// application's Context that is valid during the call.
pub unsafe fn init(vm: *mut c_void, context: *mut c_void) -> Result<(), String> {
    let vm = unsafe { JavaVM::from_raw(vm.cast()) };
    let found = vm.attach_current_thread(|env| -> Result<_, Error> {
        let context = unsafe { JObject::from_raw(env, context.cast()) };
        // A thread that Java did not start finds only the system's classes,
        // so ours is looked up here, through the application's loader.
        let loader = env.call_method(&context, jni_str!("getClassLoader"), jni_sig!(() -> JClassLoader), &[])?.l()?;
        let loader = env.cast_local::<JClassLoader>(loader)?;
        let name = env.new_string("org.e3mail.e3mail.E3System")?;
        let system = loader.load_class(env, name)?;
        Ok((env.new_global_ref(&context)?, env.new_global_ref(system)?))
    });
    let (context, system) = found.map_err(|e| e.to_string())?;
    let _ = ANDROID.set(Android { vm, context, system });
    Ok(())
}

/// Calls E3System. None before `init`, or if it threw, which it does not.
fn ask<T>(f: impl FnOnce(&mut Env<'_>, &Android) -> Result<T, Error>) -> Option<T> {
    let android = ANDROID.get()?;
    let asked = android.vm.attach_current_thread(|env| {
        let out = f(env, android);
        if out.is_err() {
            env.exception_clear();
        }
        out
    });
    asked.inspect_err(|e| tracing::error!("asking Android: {e}")).ok()
}

/// Keeps a secret. False if it was not taken.
pub fn write_secret(name: &str, value: &str) -> bool {
    let kept = ask(|env, a| {
        let (name, value) = (env.new_string(name)?, env.new_string(value)?);
        let args = [JValue::Object(&a.context), JValue::Object(&name), JValue::Object(&value)];
        env.call_static_method(
            &a.system,
            jni_str!("writeSecret"),
            jni_sig!("(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Z"),
            &args,
        )?
        .z()
    });
    kept.unwrap_or(false)
}

pub fn read_secret(name: &str) -> Option<String> {
    ask(|env, a| {
        let name = env.new_string(name)?;
        let args = [JValue::Object(&a.context), JValue::Object(&name)];
        let found = env
            .call_static_method(
                &a.system,
                jni_str!("readSecret"),
                jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;"),
                &args,
            )?
            .l()?;
        text(env, found)
    })?
}

pub fn remove_secret(name: &str) {
    ask(|env, a| {
        let name = env.new_string(name)?;
        let args = [JValue::Object(&a.context), JValue::Object(&name)];
        env.call_static_method(
            &a.system,
            jni_str!("removeSecret"),
            jni_sig!("(Landroid/content/Context;Ljava/lang/String;)V"),
            &args,
        )?
        .v()
    });
}

/// None for null.
fn text(env: &mut Env<'_>, o: JObject<'_>) -> Result<Option<String>, Error> {
    if o.is_null() {
        return Ok(None);
    }
    env.cast_local::<JString>(o)?.try_to_string(env).map(Some)
}

/// Asks Android, whose answer includes what the person or their
/// administrator added to or took from its authorities.
#[derive(Debug)]
pub struct Verifier {
    provider: Arc<CryptoProvider>,
}

impl Verifier {
    pub fn new(provider: Arc<CryptoProvider>) -> Self {
        Self { provider }
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        // Each certificate after its length, the server's own first.
        let mut all = Vec::new();
        for c in std::iter::once(cert).chain(chain) {
            let length = u32::try_from(c.len()).map_err(|_| CertificateError::BadEncoding)?;
            all.extend(length.to_be_bytes());
            all.extend_from_slice(c);
        }
        let problem = ask(|env, a| {
            let (all, host) = (env.byte_array_from_slice(&all)?, env.new_string(name.to_str())?);
            let problem = env
                .call_static_method(
                    &a.system,
                    jni_str!("distrust"),
                    jni_sig!("([BLjava/lang/String;)Ljava/lang/String;"),
                    &[JValue::Object(&all), JValue::Object(&host)],
                )?
                .l()?;
            text(env, problem)
        });
        let refused = match problem {
            // It could not be asked, which is no yes.
            None => return Err(rustls::Error::General("Android did not check the certificate".into())),
            Some(None) => {
                // For this name is not something that Android looks at.
                verify_server_name(&ParsedCertificate::try_from(cert)?, name)?;
                return Ok(ServerCertVerified::assertion());
            }
            Some(Some(problem)) => match problem.as_str() {
                "expired" => CertificateError::Expired,
                "early" => CertificateError::NotValidYet,
                "damaged" => CertificateError::BadEncoding,
                _ => CertificateError::UnknownIssuer,
            },
        };
        Err(refused.into())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}
