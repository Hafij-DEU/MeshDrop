package io.github.hafijbge.meshdrop.engine.send;

import java.io.IOException;

/** A source that can hand over an open file descriptor (a content URI), for the Rust core. */
public interface FdSource extends Source {
    /** A readable descriptor of a regular file that the caller now owns and closes. */
    int detachFd() throws IOException;
}
