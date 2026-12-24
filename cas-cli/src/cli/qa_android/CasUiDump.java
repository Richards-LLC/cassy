import android.app.UiAutomation;
import android.view.accessibility.AccessibilityNodeInfo;
import java.io.File;

/**
 * `uiautomator dump` without its waitForIdle, which never returns on a screen
 * that keeps redrawing. Borrows the device's own uiautomator.jar. Args: output
 * path, display width, display height. Rebuild cas-ui-dump.dex after an edit:
 *
 *   javac -source 8 -target 8 -cp $SDK/platforms/android-34/android.jar -d out CasUiDump.java
 *   $SDK/build-tools/$VERSION/d8 --release --min-api 21 --output . out/CasUiDump.class
 */
public class CasUiDump {
    public static void main(String[] args) throws Exception {
        Class<?> shell = Class.forName("com.android.uiautomator.core.UiAutomationShellWrapper");
        Object wrapper = shell.getDeclaredConstructor().newInstance();
        shell.getMethod("connect").invoke(wrapper);
        try {
            shell.getMethod("setCompressedLayoutHierarchy", boolean.class).invoke(wrapper, false);
            UiAutomation automation = (UiAutomation) shell.getMethod("getUiAutomation").invoke(wrapper);
            AccessibilityNodeInfo root = null;
            for (int i = 0; i < 40 && root == null; i++) {
                root = automation.getRootInActiveWindow();
                if (root == null) Thread.sleep(50);
            }
            if (root == null) throw new IllegalStateException("no active window");
            Class.forName("com.android.uiautomator.core.AccessibilityNodeInfoDumper")
                    .getMethod("dumpWindowToFile", AccessibilityNodeInfo.class, File.class,
                            int.class, int.class, int.class)
                    .invoke(null, root, new File(args[0]), 0,
                            Integer.parseInt(args[1]), Integer.parseInt(args[2]));
        } finally {
            shell.getMethod("disconnect").invoke(wrapper);
        }
        System.exit(0);
    }
}
