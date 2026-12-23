package io.github.hafijbge.meshdrop.engine.app;

import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import org.junit.Test;

public class CallNoteTest {
    @Test
    public void onlyRingingCalls() {
        assertTrue(CallNote.rings(1, false, false, 2));
        assertFalse(CallNote.rings(2, true, true, 1));
        assertTrue(CallNote.rings(0, true, false, 0));
        assertTrue(CallNote.rings(0, false, false, 2));
        assertFalse(CallNote.rings(0, true, true, 2));
        assertFalse(CallNote.rings(0, false, false, 1));
    }
}
