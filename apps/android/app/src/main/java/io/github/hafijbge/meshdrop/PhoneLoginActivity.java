package io.github.hafijbge.meshdrop;

import android.app.Activity;
import android.app.AlertDialog;
import android.app.NotificationManager;
import android.hardware.biometrics.BiometricManager;
import android.hardware.biometrics.BiometricPrompt;
import android.os.Build;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.view.WindowManager;
import android.widget.Toast;
import org.json.JSONObject;

import java.nio.charset.StandardCharsets;
import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.security.PrivateKey;
import java.security.Signature;
import java.security.spec.ECGenParameterSpec;

public final class PhoneLoginActivity extends Activity {
    private final CancellationSignal cancellation = new CancellationSignal();

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        if (android.os.Build.VERSION.SDK_INT < 30 || getSystemService(BiometricManager.class)
                .canAuthenticate(BiometricManager.Authenticators.BIOMETRIC_STRONG) != BiometricManager.BIOMETRIC_SUCCESS) {
            message("Set up a supported fingerprint or strong biometric on the phone first.");
            return;
        }
        if (getIntent().getBooleanExtra("keyring-setup", false)) {
            startKeyringSetup();
            return;
        }
        String pairingCode = getIntent().getStringExtra("pair");
        if (pairingCode != null) {
            new AlertDialog.Builder(this).setTitle("Pair for Ubuntu sign-in?")
                    .setMessage("Only pair with the Ubuntu PC whose Reefora Drop page displayed this code.")
                    .setNegativeButton("Cancel", (dialog, button) -> finish())
                    .setOnCancelListener(dialog -> finish())
                    .setPositiveButton("Pair", (dialog, button) -> begin(pairingCode, null)).show();
            return;
        }
        PhoneLogin.Request pending = PhoneLogin.pending;
        String nonce = getIntent().getStringExtra("nonce");
        String code = PhoneLogin.settings(this).getString("code", null);
        if (pending == null || !pending.nonce.equals(nonce) || code == null) {
            message("This sign-in request expired.");
            return;
        }
        begin(code, pending);
    }

    private void begin(String code, PhoneLogin.Request request) {
        boolean pairing = request == null;
        try {
            byte[] secret = PhoneLogin.decode(code);
            if (secret.length != 32) throw new IllegalArgumentException();
            String alias = "meshdrop-ubuntu-" + PhoneLogin.encode(MessageDigest.getInstance("SHA-256").digest(secret));
            KeyStore store = KeyStore.getInstance("AndroidKeyStore");
            store.load(null);
            if (pairing && !store.containsAlias(alias)) {
                KeyPairGenerator keys = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, "AndroidKeyStore");
                KeyGenParameterSpec.Builder spec = new KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_SIGN)
                        .setAlgorithmParameterSpec(new ECGenParameterSpec("secp256r1"))
                        .setDigests(KeyProperties.DIGEST_SHA256)
                        .setUserAuthenticationRequired(true)
                        .setInvalidatedByBiometricEnrollment(true);
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    spec.setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG);
                } else {
                    // Android 10: -1 = every use needs a biometric prompt (same as timeout 0 on 11+).
                    spec.setUserAuthenticationValidityDurationSeconds(-1);
                }
                keys.initialize(spec.build());
                keys.generateKeyPair();
            }
            Signature signer = Signature.getInstance("SHA256withECDSA");
            signer.initSign((PrivateKey) store.getKey(alias, null));
            String correlation = PhoneLogin.token();
            String nonce = pairing ? correlation : request.nonce;
            String key = PhoneLogin.encode(store.getCertificate(alias).getPublicKey().getEncoded());
            BiometricPrompt.Builder prompt = new BiometricPrompt.Builder(this)
                    .setTitle(pairing ? "Confirm pairing" : "Sign in to " + request.computer)
                    .setNegativeButton("Cancel", getMainExecutor(), (dialog, button) -> finish());
            // Android 10 has no authenticator choice; a CryptoObject prompt there only accepts strong biometrics.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                prompt.setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG);
            }
            prompt.build().authenticate(new BiometricPrompt.CryptoObject(signer), cancellation, getMainExecutor(),
                            new BiometricPrompt.AuthenticationCallback() {
                @Override public void onAuthenticationSucceeded(BiometricPrompt.AuthenticationResult result) {
                    new Thread(() -> send(code, alias, correlation, nonce, key, request, result.getCryptoObject().getSignature()),
                            "meshdrop-ubuntu-approval").start();
                }
                @Override public void onAuthenticationError(int errorCode, CharSequence error) {
                    if (!isFinishing()) message(error.toString());
                }
            });
        } catch (Exception error) {
            message("Fingerprint sign-in could not start. Pair the phone again if its biometrics changed.");
        }
    }

    private void send(String code, String alias, String correlation, String nonce, String key, PhoneLogin.Request request,
                      Signature signer) {
        try {
            boolean pairing = request == null;
            String wrapped = null;
            if (!pairing) {
                try { wrapped = PhoneKeyring.forApproval(this, request.keyring); }
                catch (Exception ignored) { /* Keep ordinary phone sign-in available. */ }
            }
            String signed = PhoneLogin.CONTEXT + nonce + (wrapped == null ? "" : "\nkeyring\n" + wrapped);
            signer.update(signed.getBytes(StandardCharsets.US_ASCII));
            JSONObject data = new JSONObject().put("signature", PhoneLogin.encode(signer.sign()));
            if (wrapped != null) data.put("wrapped", wrapped);
            if (pairing) data.put("key", key);
            else data.put("nonce", nonce);
            JSONObject ack = PhoneLogin.exchange(this, code, pairing ? "pair" : "approve", correlation, data);
            if (!ack.optBoolean("ok")) throw new IllegalStateException("The Ubuntu request expired.");
            if (pairing) {
                if (!alias.equals(PhoneLogin.settings(this).getString("alias", null))) forget(this);
                PhoneLogin.settings(this).edit().putString("code", code).putString("alias", alias).apply();
            }
            getSystemService(NotificationManager.class).cancel(PhoneLogin.NOTE);
            runOnUiThread(() -> message(pairing ? "Phone paired for Ubuntu sign-in." : "Approved. Select your account on the PC."));
        } catch (Exception error) {
            runOnUiThread(() -> message("The Ubuntu PC did not accept the request. Check Wi-Fi and try again."));
        }
    }

    static void forget(android.content.Context context) {
        try { PhoneKeyring.forget(context); } catch (Exception ignored) { }
        var prefs = PhoneLogin.settings(context);
        String alias = prefs.getString("alias", null);
        prefs.edit().clear().apply();
        PhoneLogin.pending = null;
        context.getSystemService(NotificationManager.class).cancel(PhoneLogin.NOTE);
        if (alias != null) try {
            KeyStore store = KeyStore.getInstance("AndroidKeyStore");
            store.load(null);
            store.deleteEntry(alias);
        } catch (Exception ignored) { }
    }

    private void startKeyringSetup() {
        String code = PhoneLogin.settings(this).getString("code", null);
        if (code == null) {
            message("Pair with Ubuntu before setting up keyring unlock.");
            return;
        }
        new Thread(() -> {
            try {
                JSONObject config = PhoneLogin.exchange(this, code, "keyring-config", PhoneLogin.token(), new JSONObject());
                String id = config.getString("keyring");
                String publicKey = config.getString("public");
                String computer = config.getString("pc");
                runOnUiThread(() -> keyringPassword(id, publicKey, computer));
            } catch (Exception error) {
                runOnUiThread(() -> message("Enable keyring unlock on the PC first. Keep both devices on the same Wi-Fi."));
            }
        }, "meshdrop-keyring-setup").start();
    }

    private void keyringPassword(String id, String publicKey, String computer) {
        if (isFinishing()) return;
        android.widget.EditText input = new android.widget.EditText(this);
        input.setInputType(android.text.InputType.TYPE_CLASS_TEXT | android.text.InputType.TYPE_TEXT_VARIATION_PASSWORD);
        input.setImportantForAutofill(android.view.View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS);
        new AlertDialog.Builder(this).setTitle("Unlock the keyring on " + computer)
                .setMessage("Enter the GNOME keyring password once. Its encrypted copy will be saved for this PC.")
                .setView(input).setNegativeButton("Cancel", (dialog, button) -> finish())
                .setOnCancelListener(dialog -> finish())
                .setPositiveButton("Save", (dialog, button) -> {
                    java.nio.ByteBuffer data = StandardCharsets.UTF_8.encode(java.nio.CharBuffer.wrap(input.getText()));
                    input.getText().clear();
                    byte[] password = new byte[data.remaining()];
                    data.get(password);
                    if (data.hasArray()) java.util.Arrays.fill(data.array(), (byte) 0);
                    if (password.length == 0 || password.length > 190) {
                        java.util.Arrays.fill(password, (byte) 0);
                        message("Enter a keyring password of up to 190 UTF-8 bytes.");
                        return;
                    }
                    new Thread(() -> {
                        try {
                            PhoneKeyring.save(this, id, publicKey, password);
                            runOnUiThread(() -> message("Keyring unlock is set up on this phone."));
                        } catch (Exception error) {
                            runOnUiThread(() -> message("Could not save the encrypted keyring password."));
                        } finally {
                            java.util.Arrays.fill(password, (byte) 0);
                        }
                    }, "meshdrop-keyring-save").start();
                }).show();
    }

    private void message(String message) {
        Toast.makeText(this, message, Toast.LENGTH_LONG).show();
        finish();
    }

    @Override protected void onDestroy() {
        cancellation.cancel();
        super.onDestroy();
    }
}
