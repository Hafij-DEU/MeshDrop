package io.github.hafijbge.meshdrop;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import io.github.hafijbge.meshdrop.engine.rust.RustCore;
import java.io.BufferedReader;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URL;
import java.net.URLDecoder;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.util.HashMap;
import java.util.Map;
import org.json.JSONObject;

/**
 * Native loopback OAuth 2.0 flow for Google Drive on Android.
 * Opens the system browser to Google Sign-In, catches the callback on 127.0.0.1:<port>,
 * exchanges the authorization code for an access token, and returns it to the WebView. With the Rust engine on,
 * the core makes the address and asks for the tokens (core-rs/src/drive_auth.rs).
 */
final class AndroidGDriveAuth {
    /** The whole Drive; with ".file" only what MeshDrop put there (no warning from Google, no limit on people). */
    private static final String FULL_SCOPE = "https://www.googleapis.com/auth/drive";
    private static final int CALLBACK_PORT = 47295;

    private AndroidGDriveAuth() {}

    /** `own`: the person's own Google keys {id, secret}; null: the app's. */
    static Map<String, Object> signIn(Activity activity, boolean full, String[] own) throws Exception {
        String clientId = own != null ? own[0] : BuildConfig.GDRIVE_CLIENT_ID;
        String clientSecret = own != null ? own[1] : BuildConfig.GDRIVE_CLIENT_SECRET;
        if (clientId == null || clientId.isEmpty() || clientSecret == null || clientSecret.isEmpty()) {
            throw new IllegalStateException("Google Drive OAuth client is not configured in this build. Use Manual Token in Setup.");
        }
        try (ServerSocket server = new ServerSocket()) {
            server.setReuseAddress(true);
            server.bind(new java.net.InetSocketAddress(InetAddress.getByName("127.0.0.1"), CALLBACK_PORT), 4);
            server.setSoTimeout(180_000);
            String redirectUri = "http://127.0.0.1:" + CALLBACK_PORT + "/oauth/callback";
            // With the core: {url, verifier, state}; the browser must bring `state` back.
            Map<?, ?> page = RustCore.chosen() ? core("driveSignIn", "clientId", clientId, "redirectUri", redirectUri, "full", full) : null;
            String authUrl = page != null ? (String) page.get("url") : "https://accounts.google.com/o/oauth2/v2/auth"
                    + "?client_id=" + enc(clientId)
                    + "&redirect_uri=" + enc(redirectUri)
                    + "&response_type=code"
                    + "&scope=" + enc(full ? FULL_SCOPE : FULL_SCOPE + ".file")
                    + "&access_type=offline"
                    + "&prompt=consent";

            activity.runOnUiThread(() -> {
                Intent i = new Intent(Intent.ACTION_VIEW, Uri.parse(authUrl));
                i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                activity.startActivity(i);
            });

            String code = null;
            String err = null;
            String state = null;
            try (Socket s = server.accept()) {
                s.setSoTimeout(15_000);
                BufferedReader r = new BufferedReader(new InputStreamReader(s.getInputStream(), StandardCharsets.UTF_8));
                String reqLine = r.readLine();
                if (reqLine != null) {
                    String[] parts = reqLine.split(" ");
                    if (parts.length >= 2 && parts[1].contains("?")) {
                        String qs = parts[1].substring(parts[1].indexOf('?') + 1);
                        for (String kv : qs.split("&")) {
                            int eq = kv.indexOf('=');
                            if (eq <= 0) continue;
                            String k = URLDecoder.decode(kv.substring(0, eq), "UTF-8");
                            String v = URLDecoder.decode(kv.substring(eq + 1), "UTF-8");
                            if ("code".equals(k)) code = v;
                            if ("error".equals(k)) err = v;
                            if ("state".equals(k)) state = v;
                        }
                    }
                }
                if (page != null && !page.get("state").equals(state)) code = null; // not the answer to this sign-in
                String html = code != null
                        ? "<html><body style='font-family:sans-serif;text-align:center;padding:40px'><h2>Signed in to Reefora Drop!</h2><p>You can close this tab and return to Reefora Drop.</p></body></html>"
                        : "<html><body style='font-family:sans-serif;text-align:center;padding:40px'><h2>Sign-in cancelled</h2><p>Return to Reefora Drop and try again.</p></body></html>";
                byte[] body = html.getBytes(StandardCharsets.UTF_8);
                String resp = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: " + body.length + "\r\nConnection: close\r\n\r\n";
                OutputStream out = s.getOutputStream();
                out.write(resp.getBytes(StandardCharsets.UTF_8));
                out.write(body);
                out.flush();
            }

            if (err != null) throw new IllegalStateException("Google Sign-In error: " + err);
            if (code == null || code.isEmpty()) throw new IllegalStateException("No authorization code received.");

            // Bring MeshDrop back to front
            activity.runOnUiThread(() -> {
                Intent back = new Intent(activity, MainActivity.class);
                back.addFlags(Intent.FLAG_ACTIVITY_REORDER_TO_FRONT | Intent.FLAG_ACTIVITY_SINGLE_TOP);
                activity.startActivity(back);
            });

            // Exchange authorization code for tokens
            if (page != null) {
                return tokens(core("driveToken", "clientId", clientId, "clientSecret", clientSecret, "code", code, "verifier", page.get("verifier"), "redirectUri", redirectUri), full);
            }
            HttpURLConnection conn = (HttpURLConnection) new URL("https://oauth2.googleapis.com/token").openConnection();
            conn.setRequestMethod("POST");
            conn.setDoOutput(true);
            conn.setConnectTimeout(15_000);
            conn.setReadTimeout(15_000);
            conn.setRequestProperty("Content-Type", "application/x-www-form-urlencoded");
            String form = "code=" + enc(code)
                    + "&client_id=" + enc(clientId)
                    + "&client_secret=" + enc(clientSecret)
                    + "&redirect_uri=" + enc(redirectUri)
                    + "&grant_type=authorization_code";
            try (OutputStream os = conn.getOutputStream()) {
                os.write(form.getBytes(StandardCharsets.UTF_8));
            }
            int status = conn.getResponseCode();
            InputStream is = status >= 200 && status < 300 ? conn.getInputStream() : conn.getErrorStream();
            StringBuilder sb = new StringBuilder();
            if (is != null) {
                try (BufferedReader br = new BufferedReader(new InputStreamReader(is, StandardCharsets.UTF_8))) {
                    for (String line; (line = br.readLine()) != null; ) sb.append(line);
                }
            }
            if (status < 200 || status >= 300) {
                throw new IllegalStateException("Token exchange failed (" + status + "): " + sb);
            }
            JSONObject tok = new JSONObject(sb.toString());
            Map<String, Object> result = new HashMap<>();
            result.put("accessToken", tok.optString("access_token", ""));
            result.put("refreshToken", tok.optString("refresh_token", ""));
            result.put("expiresIn", tok.optInt("expires_in", 3600));
            String scope = tok.optString("scope", "");
            result.put("fullAccess", scope.isEmpty() ? full : java.util.Arrays.asList(scope.split(" ")).contains(FULL_SCOPE));
            return result;
        }
    }

    /** `own`: the person's own Google keys {id, secret} the sign-in was made with; null: the app's. */
    static Map<String, Object> refresh(String refreshToken, String[] own) throws Exception {
        String clientId = own != null ? own[0] : BuildConfig.GDRIVE_CLIENT_ID;
        String clientSecret = own != null ? own[1] : BuildConfig.GDRIVE_CLIENT_SECRET;
        if (clientId == null || clientId.isEmpty() || clientSecret == null || clientSecret.isEmpty() || refreshToken == null || refreshToken.isEmpty()) {
            throw new IllegalStateException("Cannot refresh Google Drive token.");
        }
        if (RustCore.chosen()) return tokens(core("driveToken", "clientId", clientId, "clientSecret", clientSecret, "refreshToken", refreshToken), false);
        HttpURLConnection conn = (HttpURLConnection) new URL("https://oauth2.googleapis.com/token").openConnection();
        conn.setRequestMethod("POST");
        conn.setDoOutput(true);
        conn.setConnectTimeout(15_000);
        conn.setReadTimeout(15_000);
        conn.setRequestProperty("Content-Type", "application/x-www-form-urlencoded");
        String form = "refresh_token=" + enc(refreshToken)
                + "&client_id=" + enc(clientId)
                + "&client_secret=" + enc(clientSecret)
                + "&grant_type=refresh_token";
        try (OutputStream os = conn.getOutputStream()) {
            os.write(form.getBytes(StandardCharsets.UTF_8));
        }
        int status = conn.getResponseCode();
        InputStream is = status >= 200 && status < 300 ? conn.getInputStream() : conn.getErrorStream();
        StringBuilder sb = new StringBuilder();
        if (is != null) {
            try (BufferedReader br = new BufferedReader(new InputStreamReader(is, StandardCharsets.UTF_8))) {
                for (String line; (line = br.readLine()) != null; ) sb.append(line);
            }
        }
        if (status < 200 || status >= 300) {
            throw new IllegalStateException("Token refresh failed (" + status + ")");
        }
        JSONObject tok = new JSONObject(sb.toString());
        Map<String, Object> result = new HashMap<>();
        result.put("accessToken", tok.optString("access_token", ""));
        result.put("expiresIn", tok.optInt("expires_in", 3600));
        return result;
    }

    private static Map<?, ?> core(String method, Object... kv) throws java.io.IOException {
        return (Map<?, ?>) RustCore.call("drive", RustCore.args("method", method, "args", RustCore.args(kv)));
    }

    /** The core's answer as the WebView knows it; `asked`: the access that was asked for. */
    private static Map<String, Object> tokens(Map<?, ?> t, boolean asked) {
        Map<String, Object> result = new HashMap<>();
        result.put("accessToken", t.get("accessToken"));
        if (t.get("refreshToken") != null) result.put("refreshToken", t.get("refreshToken"));
        result.put("expiresIn", ((Number) t.get("expiresIn")).intValue());
        result.put("fullAccess", t.get("fullAccess") instanceof Boolean ? t.get("fullAccess") : asked);
        return result;
    }

    private static String enc(String s) throws Exception {
        return URLEncoder.encode(s, "UTF-8");
    }
}
