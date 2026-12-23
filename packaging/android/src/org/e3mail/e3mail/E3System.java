// SPDX-License-Identifier: MPL-2.0
package org.e3mail.e3mail;

import android.content.Context;
import android.content.SharedPreferences;
import android.net.http.X509TrustManagerExtensions;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import android.util.Log;

import java.io.ByteArrayInputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.Key;
import java.security.KeyStore;
import java.security.cert.CertificateException;
import java.security.cert.CertificateExpiredException;
import java.security.cert.CertificateFactory;
import java.security.cert.CertificateNotYetValidException;
import java.security.cert.X509Certificate;
import java.util.ArrayList;
import java.util.List;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.spec.GCMParameterSpec;
import javax.net.ssl.TrustManager;
import javax.net.ssl.TrustManagerFactory;
import javax.net.ssl.X509TrustManager;

// What the engine asks of Android; called from crates/e3android. Nothing here
// throws.
public final class E3System {
    private static final String TAG = "e3mail";
    private static final String KEY = "e3mail";
    private static final String CIPHER = "AES/GCM/NoPadding";
    private static final int IV_BYTES = 12;

    private E3System() {}

    // Secrets: in the app's own preferences, encrypted with a key that never
    // leaves the Keystore. The name is authenticated with each.

    public static boolean writeSecret(Context ctx, String name, String value) {
        try {
            Cipher cipher = Cipher.getInstance(CIPHER);
            cipher.init(Cipher.ENCRYPT_MODE, key());
            cipher.updateAAD(name.getBytes(StandardCharsets.UTF_8));
            byte[] iv = cipher.getIV();
            byte[] sealed = cipher.doFinal(value.getBytes(StandardCharsets.UTF_8));
            if (iv.length != IV_BYTES)
                return false;
            byte[] all = ByteBuffer.allocate(iv.length + sealed.length).put(iv).put(sealed).array();
            return secrets(ctx).edit().putString(name, Base64.encodeToString(all, Base64.NO_WRAP)).commit();
        } catch (Exception e) {
            Log.w(TAG, "the Keystore does not take a secret: " + e);
            return false;
        }
    }

    // Null if there is none.
    public static String readSecret(Context ctx, String name) {
        try {
            String stored = secrets(ctx).getString(name, null);
            if (stored == null)
                return null;
            byte[] all = Base64.decode(stored, Base64.NO_WRAP);
            Cipher cipher = Cipher.getInstance(CIPHER);
            cipher.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(128, all, 0, IV_BYTES));
            cipher.updateAAD(name.getBytes(StandardCharsets.UTF_8));
            return new String(cipher.doFinal(all, IV_BYTES, all.length - IV_BYTES), StandardCharsets.UTF_8);
        } catch (Exception e) {
            Log.w(TAG, "the Keystore does not open a secret: " + e);
            return null;
        }
    }

    public static void removeSecret(Context ctx, String name) {
        secrets(ctx).edit().remove(name).commit();
    }

    private static SharedPreferences secrets(Context ctx) {
        return ctx.getSharedPreferences("secrets", Context.MODE_PRIVATE);
    }

    private static synchronized Key key() throws Exception {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        Key key = store.getKey(KEY, null);
        if (key != null)
            return key;
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(KEY,
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return generator.generateKey();
    }

    // Why Android does not trust these certificates for a TLS server, or null
    // if it does. Each comes after its length, the server's own first. That
    // it is for this host is left to the caller.
    public static String distrust(byte[] chain, String host) {
        try {
            CertificateFactory factory = CertificateFactory.getInstance("X.509");
            List<X509Certificate> certificates = new ArrayList<>();
            ByteBuffer in = ByteBuffer.wrap(chain);
            while (in.hasRemaining()) {
                byte[] der = new byte[in.getInt()];
                in.get(der);
                certificates.add((X509Certificate) factory.generateCertificate(new ByteArrayInputStream(der)));
            }
            certificates.get(0).checkValidity();
            // The authentication type is ignored, but may not be empty.
            trust().checkServerTrusted(certificates.toArray(new X509Certificate[0]), "RSA", host);
            return null;
        } catch (CertificateExpiredException e) {
            return "expired";
        } catch (CertificateNotYetValidException e) {
            return "early";
        } catch (CertificateException e) {
            for (Throwable t = e; t != null; t = t.getCause()) {
                if (t instanceof CertificateExpiredException)
                    return "expired";
                if (t instanceof CertificateNotYetValidException)
                    return "early";
            }
            Log.i(TAG, "Android does not trust the certificate of a server: " + e);
            return "untrusted";
        } catch (Exception e) {
            Log.w(TAG, "a server's certificate cannot be checked: " + e);
            return "damaged";
        }
    }

    // Android's own, asked for each time: a change to the authorities counts
    // from the next connection on.
    private static X509TrustManagerExtensions trust() throws Exception {
        TrustManagerFactory factory = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
        factory.init((KeyStore) null);
        for (TrustManager m : factory.getTrustManagers()) {
            if (m instanceof X509TrustManager)
                return new X509TrustManagerExtensions((X509TrustManager) m);
        }
        throw new IllegalStateException("no trust manager");
    }
}
