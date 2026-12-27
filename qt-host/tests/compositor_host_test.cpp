/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
// Render the same Android stack with and without the internal compositor.
#include "../src/androidsurface.h"

#include <QGuiApplication>
#include <QOffscreenSurface>
#include <QOpenGLContext>
#include <QOpenGLFramebufferObject>
#include <QQuickRenderControl>
#include <QQuickWindow>
#include <QSGNode>
#include <QTemporaryFile>
#include <cassert>
#include <unistd.h>

class Probe : public AndroidSurfaceItem
{
public:
    using AndroidSurfaceItem::AndroidSurfaceItem;
    int nodes = 0;

    void submit(unsigned id, QRgb color)
    {
        QImage image(16, 16, QImage::Format_ARGB32_Premultiplied);
        image.fill(qPremultiply(color));
        QTemporaryFile file;
        assert(file.open());
        assert(file.write(reinterpret_cast<const char *>(image.bits()), 16 * 16 * 4) == 16 * 16 * 4);
        assert(file.flush());
        GuestFrame frame;
        frame.cpu = true;
        frame.surface = id;
        frame.width = frame.height = 16;
        frame.stride = 64;
        frame.format = 5;
        frame.fds << dup(file.handle());
        applyFrame(frame);
    }

    QSGNode *updatePaintNode(QSGNode *old, UpdatePaintNodeData *data) override
    {
        auto *root = AndroidSurfaceItem::updatePaintNode(old, data);
        nodes = root ? root->childCount() : 0;
        return root;
    }
};

static void exercise(QOpenGLContext &context, bool internal)
{
    qputenv("PENGUDROID_COMPOSITOR", internal ? "internal" : "qt");
    QQuickRenderControl control;
    QQuickWindow window(&control);
    window.setColor(Qt::black);
    window.setGeometry(0, 0, 16, 16);
    control.initialize(&context);
    QOpenGLFramebufferObject target(16, 16, QOpenGLFramebufferObject::CombinedDepthStencil);
    assert(target.isValid());
    window.setRenderTarget(&target);
    Probe item(window.contentItem());
    item.setSize(QSizeF(16, 16));
    auto render = [&](int expected) {
        control.polishItems();
        control.sync();
        control.render();
        assert(item.nodes == expected);
        return target.toImage();
    };
    const auto red = qRgb(255, 0, 0);
    item.submit(1, red);
    assert(render(1).pixel(8, 8) == red);
    item.setSurfaceLayout(2, 1, 0, 0, 8, 8);
    item.setSurfaceOrder(2, 0, 0, 42);
    item.setWindowScene(1, {{0, 255}, {42, 255}});
    item.submit(2, qRgba(0, 0, 255, 128));
    for (int i = 0; i < 6; ++i) {
        // Geometry-only changes must recompose, including after ring wrap.
        const int x = (i % 2) * 8;
        item.setSurfaceLayout(2, 1, x, 0, 8, 8);
        const QImage frame = render(internal ? 1 : 2);
        const QRgb mixed = frame.pixel(x + 4, 4);
        assert(qAbs(qRed(mixed) - 127) <= 1 && qAbs(qBlue(mixed) - 128) <= 1);
        assert(frame.pixel(12 - x, 4) == red && frame.pixel(x + 4, 12) == red);
    }
    item.setWindowScene(1, {{0, 255}});
    item.forgetSurface(2);
    assert(render(1).pixel(12, 4) == red);
    // A SurfaceView below a translucent root must survive both a producer
    // replacement and a change to the inherited alpha with no new buffers.
    item.setSurfaceLayout(3, 1, 0, 0, 16, 16);
    item.setSurfaceOrder(3, -1, 71, 0);
    item.submit(3, qRgb(0, 255, 0));
    item.submit(1, qRgba(255, 0, 0, 128));
    const auto underlay = render(internal ? 1 : 2).pixel(4, 4);
    assert(qAbs(qRed(underlay) - 128) <= 1 && qAbs(qGreen(underlay) - 127) <= 1);
    item.setWindowScene(1, {{0, 128}});
    const auto faded = render(internal ? 1 : 2).pixel(4, 4);
    assert(qRed(faded) < qRed(underlay) && qGreen(faded) < qGreen(underlay));
    item.forgetSurface(3);
    item.forgetSurface(1);
    render(0);
    control.invalidate();
}

int main(int argc, char **argv)
{
    QGuiApplication app(argc, argv);
    QSurfaceFormat format;
    format.setRenderableType(QSurfaceFormat::OpenGLES);
    format.setVersion(2, 0);
    format.setDepthBufferSize(16);
    format.setStencilBufferSize(8);
    QOpenGLContext context;
    context.setFormat(format);
    assert(context.create() && context.isOpenGLES());
    QOffscreenSurface surface;
    surface.setFormat(context.format());
    surface.create();
    assert(context.makeCurrent(&surface));
    exercise(context, false);
    exercise(context, true);
}
