package io.github.hafijbge.meshdrop;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.content.SharedPreferences;
import android.net.Uri;
import android.os.Bundle;
import io.github.hafijbge.meshdrop.engine.app.Tr;
import java.util.HashSet;
import java.util.Set;

/**
 * Another app (Harbor Files) asks for the private local address of your paired devices' files. The
 * first time MeshDrop asks you; an app you allowed gets the address straight away after that.
 * Only startActivityForResult callers (their package is known) are answered.
 */
public final class DeviceFilesAccessActivity extends Activity {
    private static final String PREFS = "device-files-access";

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        String caller = getCallingPackage();
        if (caller == null) {
            done(null);
            return;
        }
        SharedPreferences sp = getSharedPreferences(PREFS, MODE_PRIVATE);
        if (sp.getStringSet("allowed", new HashSet<>()).contains(caller)) {
            answer();
            return;
        }
        CharSequence label = caller;
        try {
            label = getPackageManager().getApplicationLabel(getPackageManager().getApplicationInfo(caller, 0));
        } catch (Exception ignored) {
            // the package name then
        }
        new AlertDialog.Builder(this)
                .setTitle(Tr.t("Let {app} open your devices' files?", "app", String.valueOf(label)))
                .setMessage(Tr.t("{app} can then open the files of your paired PCs and phones through Reefora Drop. You can stop it in Reefora Drop's settings.", "app", String.valueOf(label)))
                .setPositiveButton(Tr.t("Allow"), (d, w) -> {
                    Set<String> s = new HashSet<>(sp.getStringSet("allowed", new HashSet<>()));
                    s.add(caller);
                    sp.edit().putStringSet("allowed", s).apply();
                    answer();
                })
                .setNegativeButton(Tr.t("Don't allow"), (d, w) -> done(null))
                .setOnCancelListener(d -> done(null))
                .show();
    }

    private void answer() {
        new Thread(() -> {
            String url = null;
            try {
                Core core = ((MeshApp) getApplication()).core();
                if (!MeshService.running()) MeshService.start(this);
                core.ensureStarted();
                url = core.controller.fsDavUrl(null);
            } catch (Exception ignored) {
                // MeshDrop is not ready: the caller gets "canceled"
            }
            String u = url;
            runOnUiThread(() -> done(u));
        }, "meshdrop-dav-access").start();
    }

    private void done(String url) {
        if (url == null) setResult(RESULT_CANCELED);
        else setResult(RESULT_OK, new Intent().setData(Uri.parse(url)));
        finish();
    }
}
