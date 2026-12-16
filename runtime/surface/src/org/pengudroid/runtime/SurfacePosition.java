package org.pengudroid.runtime;

import android.graphics.RenderNode;
import java.util.WeakHashMap;

/** Observe HWUI's final bounds, including transforms applied by parent canvases. */
public final class SurfacePosition implements RenderNode.PositionUpdateListener {
    // The node owns its listener. Do not retain the node or View from the value.
    private static final WeakHashMap<RenderNode, SurfacePosition> listeners = new WeakHashMap<>();
    private final int control;

    private SurfacePosition(int control) {
        this.control = control;
    }

    public static synchronized void watch(RenderNode node, int control) {
        SurfacePosition old = listeners.get(node);
        if (old != null) {
            if (old.control == control) return;
            node.removePositionUpdateListener(old);
        }
        SurfacePosition listener = new SurfacePosition(control);
        node.addPositionUpdateListener(listener);
        listeners.put(node, listener);
    }

    private static native void report(int control, int left, int top, int right, int bottom);

    @Override public void positionChanged(long frame, int left, int top, int right, int bottom) {
        report(control, left, top, right, bottom);
    }

    @Override public void positionLost(long frame) {
        report(control, 0, 0, 0, 0);
    }
}
