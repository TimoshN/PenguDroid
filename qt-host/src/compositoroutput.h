/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#pragma once

#include "../../native/compositor/compositor.h"

#include <QSGTexture>

class QQuickWindow;

// Adapter between the existing importers and the native GL compositor. Owned
// by the scene root, never by the GUI thread or a single Android producer.
class CompositorOutput
{
public:
    struct Layer {
        QSGTexture *texture;
        WindowComposition::Quad quad;
        bool cpu;
        WindowComposition::Fence *videoReads;
    };

    QSGTexture *render(QQuickWindow *window, const QSize &size, const std::vector<Layer> &layers);

private:
    WindowComposition::Compositor m_compositor;
    std::vector<WindowComposition::Input> m_inputs;
    QSize m_size;
    std::unique_ptr<QSGTexture> m_wrappers[WindowComposition::Compositor::Slots];
};
