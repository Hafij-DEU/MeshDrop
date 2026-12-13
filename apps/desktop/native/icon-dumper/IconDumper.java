// Android Desk's app icon dumper: runs on the phone as the shell user (adb exec-out app_process) and
// writes "ADICONS1", then per app (u16 name length, name, u32 png length, png), then u16 0.
// The PC side (engines.ts parseIconStream, meshdrop-helper android-desk) reads that stream.
import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.drawable.Drawable;
import android.os.Looper;
import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.PrintStream;
import java.lang.reflect.Method;

public final class IconDumper {
    private static final int SIZE = 96;

    /** The app's own icon from its own resources, at a high density (the default icon only as a last resort). */
    private static Drawable load(PackageManager pm, String pkg) throws Exception {
        android.content.pm.ApplicationInfo info = pm.getApplicationInfo(pkg, 0);
        if (info.icon != 0) {
            android.content.res.Resources res = pm.getResourcesForApplication(info);
            for (int density : new int[] {480, 320, 0}) {
                try {
                    Drawable d = density == 0 ? res.getDrawable(info.icon, null) : res.getDrawableForDensity(info.icon, density, null);
                    if (d != null) return d;
                } catch (android.content.res.Resources.NotFoundException missing) {
                    // not at this density: the next one
                }
            }
        }
        return info.loadIcon(pm);
    }

    public static void main(String[] args) throws Exception {
        // the system context of a shell process: enough to read other apps' icons
        Looper.prepareMainLooper();
        Class<?> thread = Class.forName("android.app.ActivityThread");
        Object main = thread.getMethod("systemMain").invoke(null);
        Method get = thread.getMethod("getSystemContext");
        Context context = (Context) get.invoke(main);
        PackageManager pm = context.getPackageManager();

        PrintStream raw = System.out;
        DataOutputStream out = new DataOutputStream(raw);
        out.writeBytes("ADICONS1");
        for (String pkg : args) {
            try {
                Drawable icon = load(pm, pkg);
                Bitmap bitmap = Bitmap.createBitmap(SIZE, SIZE, Bitmap.Config.ARGB_8888);
                Canvas canvas = new Canvas(bitmap);
                icon.setBounds(0, 0, SIZE, SIZE);
                icon.draw(canvas);
                ByteArrayOutputStream png = new ByteArrayOutputStream();
                bitmap.compress(Bitmap.CompressFormat.PNG, 100, png);
                bitmap.recycle();
                byte[] name = pkg.getBytes("UTF-8");
                byte[] data = png.toByteArray();
                if (name.length == 0 || name.length > 512 || data.length == 0 || data.length > 262144) continue;
                out.writeShort(name.length);
                out.write(name);
                out.writeInt(data.length);
                out.write(data);
            } catch (Throwable error) {
                // an app without an icon (or gone): skipped
                if (System.getenv("ICON_DEBUG") != null) System.err.println(pkg + ": " + error);
            }
        }
        out.writeShort(0);
        out.flush();
        System.exit(0);
    }
}
