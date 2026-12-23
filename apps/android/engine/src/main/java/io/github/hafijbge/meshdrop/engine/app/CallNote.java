package io.github.hafijbge.meshdrop.engine.app;

/** Tells a call that rings from one in progress, by its notification. */
public final class CallNote {
    private CallNote() {}

    /**
     * @param callType Android's own word for it (android.callType): 1 incoming, 2 ongoing, 3 screening; 0 when the app gives none
     * @param fullScreen it may open over the lock screen, as only a ringing call does
     * @param counts it shows a running clock
     * @param actions its number of buttons (answer and decline)
     */
    public static boolean rings(int callType, boolean fullScreen, boolean counts, int actions) {
        if (callType != 0) return callType == 1;
        return !counts && (fullScreen || actions >= 2);
    }
}
